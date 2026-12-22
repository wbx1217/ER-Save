//! Batch 5 additive service commands: journal inspect, snapshot export,
//! save-location target and game launch target resolution.
//!
//! Every command here is **read-only with respect to the vault**: none of them
//! writes to the index, snapshot rows/blobs, profile selection, settings,
//! `state_version` or events. `export_snapshot` only writes the exported copy
//! (and its transient `.gvtmp` file) into a caller-chosen directory outside the
//! save root, and never modifies the source save or any live save file.
//!
//! API (B5 contract):
//! - [`SnapshotDetails`] / [`AppService::inspect_snapshot`]
//! - [`ExportOutcome`] / [`AppService::export_target_path`] /
//!   [`AppService::export_snapshot`]
//! - [`SaveLocation`] / [`AppService::save_location_target`]
//! - [`AppService::resolve_game_launch_target`] (+ injectable
//!   [`resolve_launch_target_with`] for tests)

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::elden::{self, CharacterSlotInfo};
use crate::storage::{SnapshotRecord, StorageError};

use super::{
    canonical_profile_key, is_valid_save_identity, lock_inner, map_storage, AppService, ErrorKind,
    Inner, ServiceError,
};

// ---------------------------------------------------------------------------
// DTOs (B5 contract; derive-only additions are additive)
// ---------------------------------------------------------------------------

/// Parsed detail view of one snapshot for the journal ("角色与卷宗") modal.
///
/// `filename` / `raw_size` / `stored_size` / `raw_hash` come from the snapshot
/// record; `characters` / `deleted_slot_count` come from re-parsing the fully
/// reconstructed save bytes with `elden::parse_all_characters_with_deleted`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDetails {
    pub snapshot_id: i64,
    pub filename: String,
    pub raw_size: u64,
    pub stored_size: u64,
    pub raw_hash: String,
    pub characters: Vec<CharacterSlotInfo>,
    pub deleted_slot_count: usize,
}

/// Result of a successful [`AppService::export_snapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOutcome {
    /// Final exported `.sl2` file (full path).
    pub path: PathBuf,
    pub filename: String,
    pub raw_hash: String,
    /// True when an existing same-name export copy was replaced
    /// (`overwrite = true`).
    pub overwritten: bool,
}

/// Where the shell should open the "save location" in Explorer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveLocation {
    /// Directory to open (the profile's live save directory, or a fallback
    /// parent when that directory/file is unavailable).
    pub path: PathBuf,
    /// True when the original directory was unavailable and a parent
    /// (`save_root` or one of its ancestors) is opened instead.
    pub fallback: bool,
    /// Chinese explanation of why a fallback directory is opened.
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// inspect_snapshot
// ---------------------------------------------------------------------------

impl AppService {
    /// Read a snapshot's record + fully reconstructed bytes and parse the
    /// character summary for the journal modal.
    ///
    /// Purely read-only: never writes the vault, bumps `state_version` or emits
    /// events. Deleted (recycle-bin) snapshots may be inspected too — the
    /// journal only reads the selected snapshot; export is the operation that
    /// requires an active (non-deleted) snapshot.
    pub fn inspect_snapshot(&self, snapshot_id: i64) -> Result<SnapshotDetails, ServiceError> {
        let inner = lock_inner(&self.inner);
        let record = snapshot_record_for(&inner, snapshot_id, "查看快照详情")?;
        let bytes = snapshot_bytes_for(&inner, snapshot_id, "查看快照详情")?;
        let (characters, deleted_slot_count) = elden::parse_all_characters_with_deleted(&bytes);
        Ok(SnapshotDetails {
            snapshot_id: record.id,
            filename: record.filename,
            raw_size: record.raw_size,
            stored_size: record.stored_size,
            raw_hash: record.raw_hash,
            characters,
            deleted_slot_count,
        })
    }
}

// ---------------------------------------------------------------------------
// export_target_path / export_snapshot
// ---------------------------------------------------------------------------

impl AppService {
    /// Compute and validate the export destination for a snapshot without
    /// creating, modifying or deleting any file.
    ///
    /// Returns `dest_dir.join(record.filename)` after checking that:
    /// - the snapshot exists and is not in the recycle bin (deleted snapshots
    ///   must be restored first);
    /// - `dest_dir` is not empty and is not a file;
    /// - the final target does not equal any live save file (the snapshot's own
    ///   live path, every known profile's live path, and everything current
    ///   discovery sees under `save_root`);
    /// - `dest_dir` is not the save root and does not lie inside it.
    ///
    /// Path comparisons use absolute, canonicalized-where-possible paths and are
    /// case-insensitive on Windows. An existing same-name file in `dest_dir` is
    /// NOT an error here (the shell checks `path.exists()` and asks the user
    /// whether to overwrite); `export_snapshot(.., overwrite = false)` is the
    /// call that rejects it.
    pub fn export_target_path(
        &self,
        snapshot_id: i64,
        dest_dir: &Path,
    ) -> Result<PathBuf, ServiceError> {
        let inner = lock_inner(&self.inner);
        let record = load_export_record(&inner, snapshot_id)?;
        plan_export_target(&inner, &record, dest_dir)
    }

    /// Export one active snapshot as a byte-identical copy into `dest_dir`.
    ///
    /// Synchronous by contract: callers run it on a background thread/executor.
    /// Only the exported copy (and its transient temp file) is written; the
    /// vault, the snapshot, the source save and every live save are untouched.
    ///
    /// Steps: validate target (see [`AppService::export_target_path`]) → reject
    /// same-name file unless `overwrite` → write a unique `.gvtmp` in the same
    /// directory → `sync_all` → read back and verify length + BLAKE3 against the
    /// snapshot's `raw_hash` → publish via `rename` (for `overwrite = true` an
    /// existing export copy is removed first because Windows `rename` refuses to
    /// replace) → any failure removes the temp file and returns a clear Chinese
    /// error.
    pub fn export_snapshot(
        &self,
        snapshot_id: i64,
        dest_dir: &Path,
        overwrite: bool,
    ) -> Result<ExportOutcome, ServiceError> {
        // Hold the service lock for the whole (short) operation so the record,
        // snapshot bytes and live-path set are consistent with each other.
        let inner = lock_inner(&self.inner);
        let record = load_export_record(&inner, snapshot_id)?;
        let final_path = plan_export_target(&inner, &record, dest_dir)?;

        // Make sure the destination directory exists (never creates anything
        // inside the save root: that path was rejected above).
        match fs::metadata(dest_dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(ServiceError::new(
                    ErrorKind::InvalidInput,
                    format!("导出目录不可用（不是文件夹）：{}", dest_dir.display()),
                ))
            }
            Err(_) => {
                fs::create_dir_all(dest_dir).map_err(|e| {
                    ServiceError::new(
                        ErrorKind::Io,
                        format!(
                            "导出失败：无法创建导出目录 {}：{e}；未写入任何文件",
                            dest_dir.display()
                        ),
                    )
                })?;
            }
        }

        // Same-name pre-check (nothing has been written yet).
        match fs::metadata(&final_path) {
            Ok(m) if m.is_dir() => {
                return Err(ServiceError::new(
                    ErrorKind::Conflict,
                    format!(
                        "导出失败：目标位置同名路径是一个文件夹，无法覆盖（{}）；请更换导出目录或先处理该文件夹",
                        final_path.display()
                    ),
                ))
            }
            Ok(_) => {
                if !overwrite {
                    return Err(ServiceError::new(
                        ErrorKind::Conflict,
                        format!(
                            "导出失败：目标目录中同名文件已存在（{}）；如需替换请确认覆盖",
                            final_path.display()
                        ),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "导出失败：无法检查目标文件 {}：{e}；未写入任何文件",
                        final_path.display()
                    ),
                ))
            }
        }

        // Read + fully verify the snapshot bytes (storage re-checks the BLAKE3
        // hash against the index). The source is only ever read.
        let bytes = snapshot_bytes_for(&inner, snapshot_id, "导出")?;
        let bytes_hash = blake3::hash(&bytes).to_hex().to_string();
        if !bytes_hash.eq_ignore_ascii_case(&record.raw_hash) {
            return Err(ServiceError::new(
                ErrorKind::SnapshotCorrupt,
                format!(
                    "导出失败：快照 #{snapshot_id} 的原始数据与记录中的 BLAKE3 不一致，已中止导出，未写入任何文件"
                ),
            ));
        }

        // Unique temp file in the same directory (same volume → rename is atomic).
        let (tmp_path, mut tmp_file) = create_unique_tmp(dest_dir)?;
        // Cleanup guard: removes the temp file on every error/early return, and
        // is disarmed only once the rename has succeeded.
        let mut guard = TmpGuard {
            path: tmp_path.clone(),
            armed: true,
        };

        if let Err(e) = tmp_file.write_all(&bytes).and_then(|_| tmp_file.sync_all()) {
            drop(tmp_file);
            return Err(ServiceError::new(
                ErrorKind::Io,
                format!(
                    "导出失败：写入临时文件 {} 失败：{e}；已清理临时文件，目标文件未改动",
                    tmp_path.display()
                ),
            ));
        }
        drop(tmp_file);

        // Read back from disk and verify the exact bytes + BLAKE3 before publish.
        let readback = match fs::read(&tmp_path) {
            Ok(b) => b,
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "导出失败：回读临时文件 {} 校验失败：{e}；已清理临时文件，目标文件未改动",
                        tmp_path.display()
                    ),
                ))
            }
        };
        let actual_hash = blake3::hash(&readback).to_hex().to_string();
        if readback.len() != bytes.len()
            || readback != bytes
            || !actual_hash.eq_ignore_ascii_case(&record.raw_hash)
        {
            return Err(ServiceError::new(
                ErrorKind::Io,
                format!(
                    "导出失败：临时文件回读校验失败（BLAKE3 不一致：期望 {}，实际 {}），已清理临时文件，目标文件未写入",
                    record.raw_hash, actual_hash
                ),
            ));
        }

        // Re-check the target immediately before publishing (it may have been
        // created/changed by another process while we were writing).
        let target_is_dir = match fs::metadata(&final_path) {
            Ok(m) if m.is_dir() => true,
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "导出失败：无法检查目标文件 {}：{e}；已清理临时文件，目标文件未改动",
                        final_path.display()
                    ),
                ))
            }
        };
        if target_is_dir {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!(
                    "导出失败：目标位置同名路径是一个文件夹，无法覆盖（{}）；已清理临时文件",
                    final_path.display()
                ),
            ));
        }
        let existed_now = fs::metadata(&final_path).is_ok();
        if existed_now && !overwrite {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!(
                    "导出失败：目标目录中同名文件已存在（{}）；如需替换请确认覆盖",
                    final_path.display()
                ),
            ));
        }
        let overwritten = existed_now;
        if existed_now {
            // Windows `rename` does not replace an existing destination, so the
            // existing export copy is removed first (only the export copy; live
            // saves and anything inside the save root were rejected above).
            if let Err(e) = fs::remove_file(&final_path) {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "导出失败：无法替换目标目录中已有的同名文件（{}）：{e}；已清理临时文件，原有同名文件保持不变",
                        final_path.display()
                    ),
                ));
            }
        }
        if let Err(e) = fs::rename(&tmp_path, &final_path) {
            return Err(ServiceError::new(
                ErrorKind::Io,
                format!(
                    "导出失败：无法将临时文件重命名为目标文件 {}：{e}；已清理临时文件{}",
                    final_path.display(),
                    if existed_now {
                        "（原同名文件已被移除，目标位置可能不存在）"
                    } else {
                        "，目标文件未写入"
                    }
                ),
            ));
        }
        // Published: the temp path no longer exists, so do not let the guard
        // try to remove it (it would target the final file).
        guard.armed = false;

        Ok(ExportOutcome {
            path: final_path,
            filename: record.filename,
            raw_hash: record.raw_hash,
            overwritten,
        })
    }
}

// ---------------------------------------------------------------------------
// save_location_target
// ---------------------------------------------------------------------------

impl AppService {
    /// Resolve the directory the shell should open for "打开存档位置".
    ///
    /// - Active profile's live directory (`save_root/<steam_id>`) and its save
    ///   file both usable → `{ path: live_dir, fallback: false, note: None }`.
    /// - Otherwise, when `save_root` is a usable directory → open `save_root`
    ///   with `fallback = true` and a Chinese note (vault-only profiles whose
    ///   original file/directory is gone land here).
    /// - When `save_root` is also unavailable → walk up to its nearest usable
    ///   existing ancestor, with `fallback = true` and a note; if none exists →
    ///   `Err`.
    /// - No active profile → `Err` ("尚未选择档案…").
    ///
    /// Never creates, modifies or opens anything (no Explorer call here).
    pub fn save_location_target(&self) -> Result<SaveLocation, ServiceError> {
        let inner = lock_inner(&self.inner);
        let Some(active) = inner.active.clone() else {
            return Err(ServiceError::new(
                ErrorKind::NotFound,
                "尚未选择档案，无法打开存档位置；请先选择一个档案",
            ));
        };
        let key = canonical_profile_key(&inner, &active);
        let save_root = inner.config.save_root.clone();
        let live_dir = save_root.join(&key.steam_id);
        let live_file = live_dir.join(&key.filename);

        let live_dir_usable = is_usable_dir(&live_dir);
        let live_file_ok = fs::metadata(&live_file)
            .map(|m| m.is_file())
            .unwrap_or(false);
        if live_dir_usable && live_file_ok {
            return Ok(SaveLocation {
                path: live_dir,
                fallback: false,
                note: None,
            });
        }

        if is_usable_dir(&save_root) {
            let note = if live_dir_usable {
                // The save file is gone (vault-only profile) but its directory
                // still exists: per contract, "目录/文件丢失" opens save_root.
                format!(
                    "原存档文件不可用（{}），已打开存档根目录：{}",
                    live_file.display(),
                    save_root.display()
                )
            } else {
                format!(
                    "原存档目录不可用，已打开存档根目录：{}",
                    save_root.display()
                )
            };
            return Ok(SaveLocation {
                path: save_root,
                fallback: true,
                note: Some(note),
            });
        }

        // save_root itself is missing/unusable: fall back to the nearest usable
        // existing ancestor directory, with an explanation.
        let mut cur = save_root.parent();
        while let Some(dir) = cur {
            if is_usable_dir(dir) {
                return Ok(SaveLocation {
                    path: dir.to_path_buf(),
                    fallback: true,
                    note: Some(format!(
                        "原存档目录不可用，且存档根目录 {} 不存在或不可用，已打开可用的上级目录：{}",
                        save_root.display(),
                        dir.display()
                    )),
                });
            }
            cur = dir.parent();
        }

        Err(ServiceError::new(
            ErrorKind::Io,
            format!(
                "无法打开存档位置：原存档目录 {} 与存档根目录 {} 均不存在或不可用",
                live_dir.display(),
                save_root.display()
            ),
        ))
    }
}

// ---------------------------------------------------------------------------
// resolve_game_launch_target
// ---------------------------------------------------------------------------

impl AppService {
    /// Validate the configured game launch path, or fall back to Steam auto
    /// detection (`elden::detect_steam_elden_ring_path`) when it is empty.
    ///
    /// Leading/trailing whitespace and wrapping quotes are stripped. A non-empty
    /// configured path wins over detection. The resolved path must be an
    /// existing regular file; otherwise a clear Chinese error is returned.
    /// Read-only: never launches anything or touches the registry.
    pub fn resolve_game_launch_target(&self, configured: &str) -> Result<String, ServiceError> {
        resolve_launch_target_with(configured, || {
            crate::elden::detect_steam_elden_ring_path()
        })
    }
}

/// Testable core of [`AppService::resolve_game_launch_target`] with injectable
/// auto detection (so tests never depend on the machine's Steam install).
///
/// `detect` is only called when `configured` is empty after cleaning.
pub fn resolve_launch_target_with<F>(configured: &str, detect: F) -> Result<String, ServiceError>
where
    F: FnOnce() -> Option<PathBuf>,
{
    let cleaned = clean_launch_input(configured);
    let candidate: Option<PathBuf> = if cleaned.is_empty() {
        detect()
    } else {
        Some(PathBuf::from(&cleaned))
    };
    let Some(path) = candidate else {
        return Err(ServiceError::new(
            ErrorKind::NotFound,
            "未设置启动路径，也未检测到 Steam 版法环，请先选择启动文件",
        ));
    };
    if !path.is_file() {
        return Err(ServiceError::new(
            ErrorKind::NotFound,
            format!("启动文件不存在：{}", path.display()),
        ));
    }
    Ok(path.to_string_lossy().to_string())
}

/// Trim whitespace and strip wrapping double/single quotes (repeatedly, so
/// `  "C:\path\game.exe"  ` and `" 'path' "` both normalize).
fn clean_launch_input(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let before = s;
        s = s.trim();
        let bytes = s.as_bytes();
        if bytes.len() >= 2 {
            let first = bytes[0];
            let last = bytes[bytes.len() - 1];
            if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
                // ASCII quote bytes are one byte each, so slicing stays on char
                // boundaries.
                s = &s[1..s.len() - 1];
            }
        }
        s = s.trim();
        if s == before {
            break;
        }
    }
    s.to_string()
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Fetch a snapshot record with a clear Chinese message when it is missing.
fn snapshot_record_for(
    inner: &Inner,
    snapshot_id: i64,
    action: &str,
) -> Result<SnapshotRecord, ServiceError> {
    inner.vault.get_snapshot_record(snapshot_id).map_err(|e| match e {
        StorageError::NotFound(_) => ServiceError::new(
            ErrorKind::NotFound,
            format!(
                "{action}失败：快照 #{snapshot_id} 不存在（可能已被彻底删除或自动清理）"
            ),
        ),
        other => map_storage(other, &format!("{action}失败：读取快照 #{snapshot_id} 失败")),
    })
}

/// Read + reconstruct a snapshot's bytes. A missing row/blob becomes a clear
/// Chinese error that keeps the caller's context.
fn snapshot_bytes_for(
    inner: &Inner,
    snapshot_id: i64,
    action: &str,
) -> Result<Vec<u8>, ServiceError> {
    match inner.vault.read_snapshot_bytes(snapshot_id) {
        Ok((_steam_id, _filename, bytes)) => Ok(bytes),
        Err(StorageError::NotFound(_)) => Err(ServiceError::new(
            ErrorKind::NotFound,
            format!(
                "{action}失败：快照 #{snapshot_id} 不存在（可能已被彻底删除或自动清理）"
            ),
        )),
        Err(other) => Err(map_storage(
            other,
            &format!("{action}失败：读取快照 #{snapshot_id} 的数据失败"),
        )),
    }
}

/// Load the record of an exportable snapshot: must exist, must not be deleted
/// (recycle-bin rows must be restored first) and must carry a valid save
/// identity (so a corrupted DB row can never steer the export path).
fn load_export_record(inner: &Inner, snapshot_id: i64) -> Result<SnapshotRecord, ServiceError> {
    let record = snapshot_record_for(inner, snapshot_id, "导出")?;
    if record.deleted {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            format!("导出失败：快照 #{snapshot_id} 已删除（位于回收站），请先恢复后再导出"),
        ));
    }
    if !is_valid_save_identity(&record.steam_id, &record.filename) {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            format!(
                "导出失败：快照 #{snapshot_id} 的存档标识无效（{} / {}），拒绝导出",
                record.steam_id, record.filename
            ),
        ));
    }
    Ok(record)
}

/// Validate `dest_dir` for exporting `record` and return the final target path
/// (`dest_dir.join(record.filename)`). Pure: only reads filesystem metadata and
/// discovery; never writes or creates anything.
fn plan_export_target(
    inner: &Inner,
    record: &SnapshotRecord,
    dest_dir: &Path,
) -> Result<PathBuf, ServiceError> {
    if dest_dir.as_os_str().is_empty() {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            "导出失败：导出目录不能为空",
        ));
    }
    if let Ok(meta) = fs::metadata(dest_dir) {
        if !meta.is_dir() {
            return Err(ServiceError::new(
                ErrorKind::InvalidInput,
                format!("导出目录不可用（不是文件夹）：{}", dest_dir.display()),
            ));
        }
    }

    let save_root = &inner.config.save_root;
    let final_path = dest_dir.join(&record.filename);

    // Normalize once; comparisons are case-insensitive (Windows).
    let final_norm = normalize_for_compare(&final_path);
    let final_key = path_key(&final_norm);
    let dest_norm = normalize_for_compare(dest_dir);
    let root_norm = normalize_for_compare(save_root);
    let root_key = path_key(&root_norm);

    // 1) The final target must never be an existing/known live save path.
    for live in live_save_paths(inner, record) {
        let live_norm = normalize_for_compare(&live);
        if path_key(&live_norm) == final_key {
            return Err(ServiceError::new(
                ErrorKind::InvalidInput,
                format!(
                    "导出失败：导出目标与现有存档文件相同（{}），拒绝覆盖 live 存档；请选择其他导出目录",
                    final_path.display()
                ),
            ));
        }
    }

    // 2) The destination directory must be outside the save root, and so must
    //    the final target (defense in depth, e.g. odd `..` spellings).
    if is_same_or_within(&dest_norm, &root_norm, &root_key)
        || is_same_or_within(&final_norm, &root_norm, &root_key)
    {
        return Err(ServiceError::new(
            ErrorKind::InvalidInput,
            format!(
                "导出失败：导出目录不能位于存档根目录内（{}）；请选择存档根目录之外的文件夹（存档根目录：{}）",
                dest_dir.display(),
                save_root.display()
            ),
        ));
    }

    Ok(final_path)
}

/// Every path that currently represents a live save: the snapshot's own live
/// identity path (even if the file is gone), every known profile (on-disk and
/// vault-only) and everything discovery currently sees under `save_root`.
fn live_save_paths(inner: &Inner, record: &SnapshotRecord) -> Vec<PathBuf> {
    let root = &inner.config.save_root;
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |steam_id: &str, filename: &str| {
        if is_valid_save_identity(steam_id, filename) {
            out.push(root.join(steam_id).join(filename));
        }
    };
    push(&record.steam_id, &record.filename);
    for p in &inner.profiles {
        push(&p.steam_id, &p.filename);
    }
    for p in elden::discover_profiles_in(root) {
        push(&p.steam_id, &p.filename);
    }
    out
}

/// Unique temp file in `dest_dir`: `.gv-export-<pid>-<counter>.gvtmp`, created
/// with `create_new` so an existing file is never clobbered.
fn create_unique_tmp(dest_dir: &Path) -> Result<(PathBuf, fs::File), ServiceError> {
    const MAX_ATTEMPTS: usize = 128;
    for _ in 0..MAX_ATTEMPTS {
        let n = EXPORT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".gv-export-{}-{n}.gvtmp", std::process::id());
        let path = dest_dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "导出失败：无法在导出目录 {} 中创建临时文件：{e}；未写入任何文件",
                        dest_dir.display()
                    ),
                ))
            }
        }
    }
    Err(ServiceError::new(
        ErrorKind::Io,
        format!(
            "导出失败：无法在导出目录 {} 中分配唯一的临时文件名，请稍后重试；未写入任何文件",
            dest_dir.display()
        ),
    ))
}

static EXPORT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removes the temp file when dropped unless disarmed (after a successful
/// rename). Guarantees no `.gvtmp` residue on any early return.
struct TmpGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// True when `path` is an existing directory that can be listed.
fn is_usable_dir(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path).is_ok(),
        _ => false,
    }
}

/// Absolute form of `path` (joins the current directory for relative paths).
fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    }
}

/// Lexically remove `.` and resolve `..` without touching the filesystem.
fn lexical_clean(abs: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// Best-effort absolute normalized path for comparisons: existing paths are
/// canonicalized (resolving symlinks/junctions/short names); for paths that do
/// not exist yet, the deepest existing ancestor is canonicalized and the
/// remaining components are appended lexically (`.`/`..` cleaned first).
fn normalize_for_compare(path: &Path) -> PathBuf {
    let abs = absolutize(path);
    if let Ok(c) = fs::canonicalize(&abs) {
        return c;
    }
    let cleaned = lexical_clean(&abs);
    if let Ok(c) = fs::canonicalize(&cleaned) {
        return c;
    }
    let mut existing = cleaned.as_path();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        let Some(name) = existing.file_name() else {
            break;
        };
        let Some(parent) = existing.parent() else {
            break;
        };
        tail.push(name.to_os_string());
        existing = parent;
        if let Ok(c) = fs::canonicalize(existing) {
            let mut out = c;
            for seg in tail.iter().rev() {
                out.push(seg);
            }
            return out;
        }
    }
    cleaned
}

/// Lowercased, slash-normalized key for case-insensitive Windows path compare.
fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .to_lowercase()
}

/// True when `child` equals `ancestor` or lies strictly below it (component-wise
/// prefix on the normalized key; `ancestor_key` must be `path_key(ancestor)`).
fn is_same_or_within(child: &Path, _ancestor: &Path, ancestor_key: &str) -> bool {
    let c = path_key(child);
    if c == ancestor_key {
        return true;
    }
    let prefix = if ancestor_key.ends_with('\\') {
        ancestor_key.to_string()
    } else {
        format!("{ancestor_key}\\")
    };
    c.starts_with(&prefix)
}

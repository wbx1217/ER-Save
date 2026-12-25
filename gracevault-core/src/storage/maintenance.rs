//! Vault paths, settings, metadata, thumbnails, storage stats, and garbage collection.

use super::blobs::is_jpeg_payload;
use super::schema::{meta_get_conn, meta_set_conn};
use super::{
    take_fail_next_blob_metadata, AppSettings, GcOutcome, Result, StorageError, Vault,
    VaultStorageStats, INDEX_BACKUP_TMP, META_MIGRATION_NOTICE_PENDING, META_UPGRADE_TS,
    TOMBSTONE_FILE,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

impl Vault {
    // ------------------------------------------------------------------
    // Paths / settings / meta / ui_state
    // ------------------------------------------------------------------

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Low-level escape hatch to the underlying SQLite connection.
    ///
    /// Intended only for diagnostics and fault-injection tests (e.g. temporary
    /// triggers). Business code must use the `Vault` methods so transactions,
    /// index backups and the tombstone ledger stay consistent.
    pub fn raw_connection(&self) -> &Connection {
        &self.conn
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs")
    }

    pub fn thumbs_dir(&self) -> PathBuf {
        self.root.join("thumbs")
    }

    /// Path of the durable purge-tombstone ledger.
    pub fn tombstone_path(&self) -> PathBuf {
        self.root.join(TOMBSTONE_FILE)
    }

    pub fn get_settings(&self) -> Result<AppSettings> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'app_settings'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(json) = raw {
            match serde_json::from_str::<AppSettings>(&json) {
                Ok(parsed) => return Ok(parsed),
                Err(e) => self.record_warning(&format!("设置 JSON 无法解析，使用默认设置：{e}")),
            }
        }
        Ok(AppSettings::default())
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)?;
        self.conn.execute(
            "INSERT INTO settings(key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Key/value UI state (last active profile, theme, window state, one-time hints).
    /// Deliberately separate from `AppSettings` so the old Tauri app cannot
    /// overwrite it wholesale and vice versa.
    pub fn get_ui_state(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM ui_state WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    pub fn set_ui_state(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ui_state(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        // L-2: keep the rolling index backup in step with UI state (active profile,
        // theme, window state) so a `.bak` recovery does not roll it back.
        self.refresh_backup_best_effort();
        Ok(())
    }

    pub fn delete_ui_state(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM ui_state WHERE key = ?1", params![key])?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Read a `meta` value (`schema_version`, `upgrade_ts`, `retention_anchor_at`,
    /// `migration_notice_pending`, or any service-owned one-time flag).
    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        meta_get_conn(&self.conn, key)
    }

    /// Persist a `meta` value. Refreshes the index backup (best-effort).
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        meta_set_conn(&self.conn, key, value)?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Migration anchor T0 persisted as `meta.upgrade_ts`.
    pub fn upgrade_ts(&self) -> Result<Option<i64>> {
        Ok(self
            .get_meta(META_UPGRADE_TS)?
            .and_then(|s| s.trim().parse::<i64>().ok()))
    }

    pub fn pending_migration_notice(&self) -> Result<bool> {
        Ok(self.get_meta(META_MIGRATION_NOTICE_PENDING)?.as_deref() == Some("1"))
    }

    /// Mark the one-time post-migration notice as shown.
    pub fn acknowledge_migration_notice(&self) -> Result<()> {
        self.set_meta(META_MIGRATION_NOTICE_PENDING, "0")
    }

    // ------------------------------------------------------------------
    // Thumbnail migration / backfill
    // ------------------------------------------------------------------

    /// Older builds encoded thumbnails as JPEG but saved them as `<id>.webp`
    /// (leftover from the WebP era). Rename genuine JPEG payloads to `.jpg` and
    /// repoint the DB rows. Genuine WebP payloads are left untouched. Idempotent.
    /// Returns the number of renamed thumbnails.
    pub(super) fn migrate_legacy_thumb_extensions(&self) -> Result<usize> {
        let dir = self.thumbs_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Ok(0);
        };
        let mut migrated = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("webp") {
                continue;
            }
            if !is_jpeg_payload(&path) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let new_rel = format!("{stem}.jpg");
            let new_abs = dir.join(&new_rel);
            if new_abs.exists() {
                // Both present: keep the .jpg, drop the stale misleading duplicate.
                let _ = fs::remove_file(&path);
            } else if fs::rename(&path, &new_abs).is_err() {
                continue;
            }
            let _ = self.conn.execute(
                "UPDATE snapshots SET thumb_path = ?1 WHERE thumb_path = ?2",
                params![new_rel, format!("{stem}.webp")],
            );
            migrated += 1;
        }
        Ok(migrated)
    }

    /// One-time backfill of `thumb_size` for rows written before that column existed.
    pub(super) fn backfill_thumb_sizes(&self) -> Result<usize> {
        let rows: Vec<(i64, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, thumb_path FROM snapshots
                 WHERE thumb_path IS NOT NULL AND thumb_size = 0",
            )?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        let mut changed = 0usize;
        for (id, rel) in rows {
            if let Ok(meta) = fs::metadata(self.thumbs_dir().join(&rel)) {
                if meta.len() > 0 {
                    self.conn.execute(
                        "UPDATE snapshots SET thumb_size = ?1 WHERE id = ?2",
                        params![meta.len() as i64, id],
                    )?;
                    changed += 1;
                }
            }
        }
        Ok(changed)
    }


    // ------------------------------------------------------------------
    // Validation / GC / orphan cleanup
    // ------------------------------------------------------------------

    /// Drop snapshot rows whose blob row/file is genuinely missing (or whose delta
    /// base is missing), and clear thumbnail references whose file is gone.
    /// Returns the number of dropped snapshot rows. Warnings explain every drop.
    ///
    /// M-2: only `NotFound` (or a path that is not a regular file) counts as
    /// missing. A permission / transient IO error while stat-ing a payload or
    /// thumbnail aborts the validation with an error **before** any row is deleted
    /// or any backup rewritten — a temporarily unreadable `blobs/` directory can
    /// never wipe the catalogue.
    pub(super) fn validate_blobs(&self) -> Result<usize> {
        let rows: Vec<(i64, String, Option<String>)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, blob_id, thumb_path FROM snapshots ORDER BY id")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        if rows.is_empty() {
            return Ok(0);
        }
        let base_of: HashMap<String, Option<String>> = {
            let mut stmt = self
                .conn
                .prepare("SELECT blob_id, base_blob_id FROM blobs")?;
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = HashMap::new();
            for r in mapped {
                let (bid, base): (String, Option<String>) = r?;
                out.insert(bid, base);
            }
            out
        };
        let blobs_dir = self.blobs_dir();
        let thumbs_dir = self.thumbs_dir();
        let mut file_exists: HashMap<String, bool> = HashMap::new();
        let mut blob_ok = |bid: &str| -> Result<bool> {
            if !base_of.contains_key(bid) {
                return Ok(false); // no `blobs` row at all: catalogue is inconsistent
            }
            if let Some(cached) = file_exists.get(bid) {
                return Ok(*cached);
            }
            let path = blobs_dir.join(format!("{bid}.zst"));
            let meta = if take_fail_next_blob_metadata() {
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "injected transient blob metadata failure",
                ))
            } else {
                fs::metadata(&path)
            };
            let ok = match meta {
                Ok(m) => m.is_file(),
                Err(e) if e.kind() == ErrorKind::NotFound => false,
                Err(e) => {
                    return Err(StorageError::Io(std::io::Error::new(
                        e.kind(),
                        format!(
                            "无法读取存档数据状态 {}：{e}（已中止缺失校验，未删除任何记录、未改写备份）",
                            path.display()
                        ),
                    )));
                }
            };
            file_exists.insert(bid.to_string(), ok);
            Ok(ok)
        };

        let mut drop_rows: Vec<(i64, String, Option<String>)> = Vec::new();
        let mut clear_thumbs: Vec<i64> = Vec::new();
        for (id, blob_id, thumb) in rows {
            let mut ok = blob_ok(&blob_id)?;
            if ok {
                if let Some(base) = base_of.get(&blob_id).cloned().flatten() {
                    ok = blob_ok(&base)?;
                }
            }
            if !ok {
                drop_rows.push((id, blob_id, thumb));
                continue;
            }
            if let Some(t) = &thumb {
                let tpath = thumbs_dir.join(t);
                match fs::metadata(&tpath) {
                    Ok(m) if m.is_file() => {}
                    Ok(_) => clear_thumbs.push(id),
                    Err(e) if e.kind() == ErrorKind::NotFound => clear_thumbs.push(id),
                    Err(e) => {
                        return Err(StorageError::Io(std::io::Error::new(
                            e.kind(),
                            format!(
                                "无法读取缩略图状态 {}：{e}（已中止缺失校验，未删除任何记录、未改写备份）",
                                tpath.display()
                            ),
                        )));
                    }
                }
            }
        }

        if !drop_rows.is_empty() {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            for (id, _, _) in &drop_rows {
                tx.execute("DELETE FROM snapshots WHERE id = ?1", params![id])?;
            }
            tx.commit()?;
            for (id, blob_id, thumb) in &drop_rows {
                if let Some(t) = thumb {
                    let _ = fs::remove_file(self.thumbs_dir().join(t));
                }
                self.record_warning(&format!(
                    "快照 #{id} 的存档数据缺失（blob {blob_id}），已从索引移除"
                ));
            }
        }
        if !clear_thumbs.is_empty() {
            for id in &clear_thumbs {
                self.conn.execute(
                    "UPDATE snapshots SET thumb_path = NULL, thumb_size = 0 WHERE id = ?1",
                    params![id],
                )?;
                self.record_warning(&format!("快照 #{id} 的缩略图文件缺失，已清除引用"));
            }
        }
        Ok(drop_rows.len())
    }

    /// Remove leftover temp files and (unless `preserve_orphans`) blob/thumb files
    /// that have no DB row. Returns the number of files removed.
    pub(super) fn cleanup_orphan_files(&self, preserve_orphans: bool) -> Result<usize> {
        let mut removed = 0usize;
        let dirs = [self.root.clone(), self.blobs_dir(), self.thumbs_dir()];
        for dir in &dirs {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_temp =
                    name.contains(".gvtmp") || name == INDEX_BACKUP_TMP || name.ends_with(".tmp");
                if is_temp && entry.path().is_file() && fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        if preserve_orphans {
            return Ok(removed);
        }
        // Orphan blob files with no `blobs` row.
        let blob_rows: HashSet<String> = {
            let mut stmt = self.conn.prepare("SELECT blob_id FROM blobs")?;
            let mapped = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = HashSet::new();
            for r in mapped {
                out.insert(r?);
            }
            out
        };
        if let Ok(entries) = fs::read_dir(self.blobs_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("zst") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !blob_rows.contains(stem) {
                    if path.is_file() && fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
            // Non-zst stray files in blobs/ (not matching our temp pattern) are left alone.
        }
        // Orphan thumbnail files not referenced by any snapshot row.
        let thumb_rows: HashSet<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT thumb_path FROM snapshots WHERE thumb_path IS NOT NULL")?;
            let mapped = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = HashSet::new();
            for r in mapped {
                out.insert(r?);
            }
            out
        };
        if let Ok(entries) = fs::read_dir(self.thumbs_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !thumb_rows.contains(&name) {
                    let path = entry.path();
                    if path.is_file() && fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Delete blob rows that no snapshot references and that are not the base of
    /// any (still existing) delta blob row; also delete their files. Loops until
    /// stable so chains ("delta -> base keyframe") are collected safely: a keyframe
    /// referenced by a surviving delta is never removed.
    pub fn gc_orphan_blobs(&self) -> Result<GcOutcome> {
        let mut out = GcOutcome::default();
        let mut gc_warnings: Vec<String> = Vec::new();
        loop {
            let orphans: Vec<(String, i64)> = {
                let mut stmt = self.conn.prepare(
                    "SELECT blob_id, stored_size FROM blobs
                     WHERE blob_id NOT IN (SELECT DISTINCT blob_id FROM snapshots)
                       AND blob_id NOT IN (SELECT DISTINCT base_blob_id FROM blobs WHERE base_blob_id IS NOT NULL)",
                )?;
                let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut rows = Vec::new();
                for r in mapped {
                    rows.push(r?);
                }
                rows
            };
            if orphans.is_empty() {
                break;
            }
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            for (bid, _) in &orphans {
                tx.execute("DELETE FROM blobs WHERE blob_id = ?1", params![bid])?;
            }
            tx.commit()?;
            for (bid, sz) in orphans {
                let path = self.blobs_dir().join(format!("{bid}.zst"));
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => {
                        let msg = format!(
                            "无法删除无引用 blob 文件 {}：{e}（下次启动会重试清理）",
                            path.display()
                        );
                        self.record_warning(&msg);
                        gc_warnings.push(msg);
                    }
                }
                out.blobs_removed += 1;
                out.bytes_freed += sz.max(0) as u64;
            }
        }
        if !gc_warnings.is_empty() {
            out.warning = Some(gc_warnings.join("；"));
        }
        Ok(out)
    }


    // ------------------------------------------------------------------
    // Thumbnails / misc
    // ------------------------------------------------------------------

    pub fn get_thumbnail_bytes(&self, snapshot_id: i64) -> Result<Option<Vec<u8>>> {
        let rel: Option<String> = self
            .conn
            .query_row(
                "SELECT thumb_path FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(p) = rel {
            let full = self.thumbs_dir().join(p);
            if full.exists() {
                return Ok(Some(fs::read(full)?));
            }
        }
        Ok(None)
    }

    /// Release unused SQLite page cache memory back to the OS.
    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }

    /// Sum actual disk bytes occupied by `index.db` and active WAL/SHM sidecars.
    pub(super) fn index_files_bytes(&self) -> u64 {
        ["index.db", "index.db-wal", "index.db-shm"]
            .iter()
            .filter_map(|f| fs::metadata(self.root.join(f)).ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .fold(0u64, u64::saturating_add)
    }

    /// Read-only storage statistics across the entire vault: SQLite snapshot
    /// counts + logical raw total, combined with actual on-disk file sizes in
    /// `blobs/`, `thumbs/`, and `index.db` (with WAL/SHM sidecars if present).
    ///
    /// Gracefully treats missing directories or files as `0` bytes. Never
    /// mutates the database or any vault counters.
    pub fn storage_stats(&self) -> Result<VaultStorageStats> {
        let (active_count, recycle_count, restore_point_count, raw_total_bytes): (
            i64,
            i64,
            i64,
            i64,
        ) = self.conn.query_row(
            "SELECT
                 COALESCE(SUM(CASE WHEN deleted = 0 AND category != 'pre_restore' THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN deleted = 1 THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN deleted = 0 AND category = 'pre_restore' THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(raw_size), 0)
             FROM snapshots",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

        let stored_blob_bytes = dir_file_bytes(&self.blobs_dir());
        let thumb_bytes = dir_file_bytes(&self.thumbs_dir());
        let index_bytes = self.index_files_bytes();

        Ok(VaultStorageStats {
            active_count: active_count.max(0) as u64,
            recycle_count: recycle_count.max(0) as u64,
            restore_point_count: restore_point_count.max(0) as u64,
            raw_total_bytes: raw_total_bytes.max(0) as u64,
            stored_blob_bytes,
            thumb_bytes,
            index_bytes,
        })
    }

    /// Total actual disk usage in bytes: every blob row (including those only
    /// referenced by deleted rows / recycle bin), every thumbnail, and the
    /// SQLite files. Deleted rows are deliberately included so the number never
    /// under-reports while the recycle bin still holds data; it is an internal
    /// diagnostic, not a UI figure.
    pub fn total_disk_usage(&self) -> u64 {
        let blob_bytes: i64 = self
            .conn
            .query_row("SELECT COALESCE(SUM(stored_size), 0) FROM blobs", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let thumb_bytes: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(thumb_size), 0) FROM snapshots",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let db_bytes = self.index_files_bytes();
        blob_bytes.max(0) as u64 + thumb_bytes.max(0) as u64 + db_bytes
    }
}

/// Sum lengths of regular files directly inside `dir`; returns `0` if the
/// directory is missing or unreadable.
pub(super) fn dir_file_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .fold(0u64, u64::saturating_add)
}

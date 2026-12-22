//! Batch 3 `AppService` additions (A2/A3):
//! - [`AppService::auto_snapshot`] — real-vault automatic snapshots (`launch` /
//!   `exit` / `auto`) with dedup skip, post-success `max_keep` hard pruning and
//!   the usual bump/events, plus [`AppService::last_auto_at`];
//! - [`AppService::set_profile_readonly`] — real read-only attribute toggle on
//!   the active profile's on-disk save file, verified by attribute readback and
//!   reflected through a refreshed profile list (`ProfilesChanged`).
//!
//! Manual saves (`save_current`), restore points, the 1.5 s manual cooldown and
//! the settings-draft state are deliberately untouched here.

use std::fs;

use crate::auto_backup::AutoBackupKind;
use crate::elden;
use crate::storage::{PruneOutcome, SnapshotRecord};

use super::{
    canonical_profile_key, find_profile, is_commit_uncertain, lock_inner, map_storage,
    profile_lists_same, recompute_profiles_locked, refresh_profiles_locked, same_profile_key,
    target_path_for, uncertain_cause, validate_profile_key, AppService, ErrorKind, Inner,
    ProfileKey, ServiceError, ServiceEvent, SaveProfile,
};

/// Result of [`AppService::auto_snapshot`].
#[derive(Clone, Debug)]
pub enum AutoSnapshotOutcome {
    /// A new automatic snapshot was created (and post-success `max_keep`
    /// pruning ran). `pruned.warning` carries any non-fatal prune/GC warning;
    /// a failed prune never rolls back the created snapshot (check
    /// `pruned.warning` / the service warnings to report it).
    Saved {
        snapshot: SnapshotRecord,
        /// Outcome of `prune_auto_snapshots(max_keep)` that ran right after the
        /// successful creation. If pruning itself failed, this is a default
        /// outcome whose `warning` explains the failure (the snapshot stays).
        pruned: PruneOutcome,
        state_version: u64,
    },
    /// Identical content to the latest active non-`pre_restore` snapshot: no
    /// row/blob was written, no event/version bump. Treated as success by the
    /// worker for timing/retry, but it does NOT update `last_auto_at`.
    SkippedDuplicate,
    /// No active profile (or the supplied key is not the active profile):
    /// quiet skip — not an error, never retried or notified.
    NoProfile,
    /// The active profile's save file does not exist (vault-only profile or the
    /// file disappeared): quiet skip — not an error, never retried or notified.
    NoSaveFile,
}

impl AppService {
    /// Take an automatic-backup snapshot of the current active profile's save.
    ///
    /// - `kind` selects category/title: `Launch` → `"launch"` /
    ///   `进游戏时自动备份`, `Exit` → `"exit"` / `退游戏时自动备份`, `Auto` →
    ///   `"auto"` / `定时备份`. Every automatic snapshot is unstarred.
    /// - Only `AutoBackupKind::Auto` passes `thumb_jpeg` through to storage;
    ///   Launch/Exit ignore it (no thumbnail). A `None`/empty thumbnail is fine
    ///   and never affects success.
    /// - **Dedup:** `create_snapshot(..., skip_if_unchanged = true)` is used
    ///   only here; `manual` / starred / `pre_restore` snapshots are never
    ///   skipped (they use other service/storage paths). A duplicate returns
    ///   [`AutoSnapshotOutcome::SkippedDuplicate`] with no write, no prune, no
    ///   events and no `state_version` bump.
    /// - Missing active profile → `Ok(NoProfile)`; missing save file →
    ///   `Ok(NoSaveFile)` (both quiet, no retry).
    /// - Unstable read / 0 bytes → `Err(CurrentUnreadable)`; storage errors →
    ///   typed `Err` (retryable). Commit-uncertain create errors are
    ///   `Err(OutcomeUncertain)` and emit `SnapshotsChanged` so the shell can
    ///   refresh; the next retry is self-deduping via `skip_if_unchanged`.
    /// - On success: `vault.prune_auto_snapshots(max_keep)` runs immediately
    ///   (hard delete, never recycle bin; only unstarred `auto`/`launch`/`exit`
    ///   beyond `max_keep`). Prune failures are warnings only and do not roll
    ///   back the snapshot. Then `state_version` is bumped and
    ///   `SnapshotsChanged { profile }` is emitted (and `ProfilesChanged` if
    ///   the profile list actually changed, per existing conventions).
    /// - No manual-save cooldown is consulted or updated (auto is not subject
    ///   to the 1.5 s manual cooldown; the service mutex serializes writes).
    pub fn auto_snapshot(
        &self,
        key: &ProfileKey,
        kind: AutoBackupKind,
        thumb_jpeg: Option<&[u8]>,
    ) -> Result<AutoSnapshotOutcome, ServiceError> {
        validate_profile_key(key)?;
        let mut inner = lock_inner(&self.inner);

        // Must target the currently active profile. A stale worker tick or a
        // key for a non-active profile is a quiet "no profile" skip.
        let Some(active) = inner.active.clone() else {
            return Ok(AutoSnapshotOutcome::NoProfile);
        };
        if !same_profile_key(&active, key) {
            return Ok(AutoSnapshotOutcome::NoProfile);
        }
        let canonical = canonical_profile_key(&inner, key);
        let Some(profile) = find_profile(&inner.profiles, &canonical).cloned() else {
            return Ok(AutoSnapshotOutcome::NoProfile);
        };
        if !profile.on_disk {
            // Vault-only identity: no on-disk save to back up.
            return Ok(AutoSnapshotOutcome::NoSaveFile);
        }

        let path = target_path_for(&inner, &canonical);
        match fs::metadata(&path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Ok(AutoSnapshotOutcome::NoSaveFile),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AutoSnapshotOutcome::NoSaveFile)
            }
            // Other metadata errors fall through to the stable read, which
            // reports a retryable read failure (Err) instead of a silent skip.
            Err(_) => {}
        }

        let bytes = match elden::read_save_stable_with(&path, inner.config.read_stable_wait_ms) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "自动备份失败：当前存档为空（0 字节），未创建快照（{}）",
                        path.display()
                    ),
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // File vanished between the metadata check and the read: quiet skip.
                return Ok(AutoSnapshotOutcome::NoSaveFile);
            }
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "自动备份失败：无法稳定读取当前存档，未创建快照（{}）：{e}",
                        path.display()
                    ),
                ))
            }
        };
        let meta = elden::parse_sl2_metadata(&bytes);

        // Only `Auto` carries a thumbnail; Launch/Exit never do.
        let thumb = if kind == AutoBackupKind::Auto {
            thumb_jpeg.filter(|b| !b.is_empty())
        } else {
            None
        };

        let created = match inner.vault.create_snapshot(
            &canonical.steam_id,
            &canonical.filename,
            kind.title(),
            kind.category(),
            false,
            &bytes,
            &meta,
            thumb,
            true, // skip_if_unchanged: dedup only for auto/launch/exit
        ) {
            Ok(Some(record)) => record,
            Ok(None) => {
                // Identical content: no row/blob, no prune, no event, no bump.
                return Ok(AutoSnapshotOutcome::SkippedDuplicate);
            }
            Err(e) if is_commit_uncertain(&e) => {
                // The commit MAY have landed. Tell the shell to refresh so a
                // landed snapshot becomes visible; next retry dedups against it.
                let msg = format!(
                    "自动备份结果不确定：存储层报告提交结果不确定（可能已落盘：快照可能已创建并生效，也可能未生效）；请刷新快照列表或重新打开确认实际状态。原因：{}",
                    uncertain_cause(&e)
                );
                inner.push_warning(msg.clone());
                inner.emit_snapshots_changed(&canonical);
                let _ = refresh_profiles_locked(&mut inner);
                return Err(ServiceError::new(ErrorKind::OutcomeUncertain, msg));
            }
            Err(e) => return Err(map_storage(e, "自动备份失败，未创建快照")),
        };

        // Post-success `max_keep` pruning: hard delete, never the recycle bin.
        // Any failure is a warning only and never rolls back the created row.
        let mut pruned = PruneOutcome::default();
        match inner.vault.get_settings() {
            Ok(settings) => {
                match inner
                    .vault
                    .prune_auto_snapshots(&canonical.steam_id, &canonical.filename, settings.max_keep)
                {
                    Ok(out) => {
                        if let Some(w) = &out.warning {
                            inner.push_warning(format!("自动备份修剪后的收尾警告：{w}"));
                        }
                        pruned = out;
                    }
                    Err(e) if is_commit_uncertain(&e) => {
                        let msg = format!(
                            "自动备份已成功创建，但修剪旧自动快照的结果不确定（可能已落盘部分修剪，也可能未生效；新快照保留、不会回滚）；将在下次自动备份时重试：{}",
                            uncertain_cause(&e)
                        );
                        inner.push_warning(msg.clone());
                        pruned.warning = Some(msg);
                    }
                    Err(e) => {
                        let msg = format!(
                            "自动备份已成功创建，但修剪旧自动快照失败（新快照保留、不会回滚；将在下次自动备份时重试）：{e}"
                        );
                        inner.push_warning(msg.clone());
                        pruned.warning = Some(msg);
                    }
                }
            }
            Err(e) => {
                let msg = format!(
                    "自动备份已成功创建，但读取设置失败，无法按 max_keep 修剪旧自动快照（新快照保留；将在下次自动备份时重试）：{e}"
                );
                inner.push_warning(msg.clone());
                pruned.warning = Some(msg);
            }
        }

        let sv = inner.bump();
        inner.emit_snapshots_changed(&canonical);
        // Same convention as `save_current`: only re-scan profiles when the
        // identity is missing from the cache (normally the active profile is
        // already known, so no ProfilesChanged is emitted for a plain auto save).
        if find_profile(&inner.profiles, &canonical).is_none() {
            let _ = refresh_profiles_locked(&mut inner);
        }

        Ok(AutoSnapshotOutcome::Saved {
            snapshot: created,
            pruned,
            state_version: sv,
        })
    }

    /// Latest automatic snapshot time for a profile: the newest **active
    /// (non-deleted, non-`pre_restore`)** `auto` / `launch` / `exit` row's
    /// `created_at` (UTC seconds; starred automatic rows count too). A
    /// duplicate skip never changes it. Returns `None` when there is no such
    /// row, the key is invalid, or the storage read fails (read-only helper;
    /// never emits events or bumps `state_version`).
    pub fn last_auto_at(&self, key: &ProfileKey) -> Option<i64> {
        if validate_profile_key(key).is_err() {
            return None;
        }
        let inner = lock_inner(&self.inner);
        let key = canonical_profile_key(&inner, key);
        let rows = inner
            .vault
            .list_snapshots(&key.steam_id, &key.filename)
            .ok()?;
        rows.iter()
            .filter(|s| {
                !s.deleted && matches!(s.category.as_str(), "auto" | "launch" | "exit")
            })
            .map(|s| s.created_at)
            .max()
    }

    /// Turn the "只读练 Boss" flag on/off for the **currently active** profile
    /// by setting the real read-only attribute of its on-disk save file.
    ///
    /// - `key` must be the active, known, on-disk profile. Unknown key →
    ///   `NotFound`; a known but non-active key → `Conflict`; the active
    ///   profile is vault-only (`on_disk == false`) or its file disappeared →
    ///   `NotFound` with the readable message `原文件丢失，重建后可设置`.
    /// - Calls the real `elden::set_save_readonly(&path, readonly)`; success is
    ///   only reported after re-reading the file attribute (`metadata`) and
    ///   confirming it equals `readonly`. If setting or readback fails, the
    ///   previous attribute is restored on a best-effort basis, cached profiles
    ///   are refreshed, and a readable `Err` is returned (never a silent
    ///   success).
    /// - On success: profiles are re-scanned (keeping the active selection,
    ///   never touching settings drafts), `state_version` is bumped, one
    ///   `ProfilesChanged` event is emitted, and the updated [`SaveProfile`]
    ///   is returned with `is_readonly` taken from the real attribute readback.
    /// - Does NOT touch snapshots, the recycle bin, settings, or the game.
    pub fn set_profile_readonly(
        &self,
        key: &ProfileKey,
        readonly: bool,
    ) -> Result<SaveProfile, ServiceError> {
        validate_profile_key(key)?;
        let mut inner = lock_inner(&self.inner);
        let canonical = canonical_profile_key(&inner, key);

        let Some(profile) = find_profile(&inner.profiles, &canonical).cloned() else {
            return Err(ServiceError::new(
                ErrorKind::NotFound,
                format!(
                    "无法设置只读：档案「{}」不存在或尚未被发现，请先刷新档案列表后重试",
                    canonical.filename
                ),
            ));
        };
        let is_active = inner
            .active
            .as_ref()
            .map(|a| same_profile_key(a, &canonical))
            .unwrap_or(false);
        if !is_active {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!(
                    "只能对当前选中的档案设置只读：请先切换到「{}（{}）」后再试",
                    profile.display_name, profile.filename
                ),
            ));
        }
        if !profile.on_disk {
            return Err(ServiceError::new(
                ErrorKind::NotFound,
                format!(
                    "无法设置只读：原文件丢失，重建后可设置（{}）",
                    profile.filename
                ),
            ));
        }

        let path = target_path_for(&inner, &canonical);
        let before = match fs::metadata(&path) {
            Ok(m) if m.is_file() => m.permissions().readonly(),
            Ok(_) => {
                let _ = recompute_profiles_locked(&mut inner, true);
                return Err(ServiceError::new(
                    ErrorKind::NotFound,
                    "无法设置只读：原文件丢失，重建后可设置".to_string(),
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The file vanished after the cached scan: refresh so the shell
                // sees the profile becoming vault-only, then report clearly.
                let _ = recompute_profiles_locked(&mut inner, true);
                return Err(ServiceError::new(
                    ErrorKind::NotFound,
                    "无法设置只读：原文件丢失，重建后可设置".to_string(),
                ));
            }
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::Io,
                    format!(
                        "无法设置只读：读取原文件属性失败（{}）：{e}",
                        path.display()
                    ),
                ))
            }
        };

        // Real attribute write.
        let set_result = elden::set_save_readonly(&path, readonly);
        let readback = match &set_result {
            Ok(_) => fs::metadata(&path).map(|m| m.permissions().readonly()),
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "attribute write failed",
            )),
        };

        match (&set_result, readback) {
            (Ok(_), Ok(actual)) if actual == readonly => {
                // Success: refresh profiles from disk (real readback), keep the
                // active selection, bump and emit exactly one ProfilesChanged.
                let prev = inner.profiles.clone();
                let _ = recompute_profiles_locked(&mut inner, false);
                let changed = !profile_lists_same(&prev, &inner.profiles);
                // Belt and braces: ensure the cached profile carries the real
                // attribute value even if the re-scan failed transiently.
                if let Some(p) = inner
                    .profiles
                    .iter_mut()
                    .find(|p| same_profile_key(&ProfileKey::new(p.steam_id.clone(), p.filename.clone()), &canonical))
                {
                    p.is_readonly = actual;
                }
                let _ = changed;
                inner.bump();
                inner.emit(ServiceEvent::ProfilesChanged);
                let updated = find_profile(&inner.profiles, &canonical)
                    .cloned()
                    .ok_or_else(|| {
                        ServiceError::new(
                            ErrorKind::NotFound,
                            "档案在设置只读后消失，请刷新档案列表".to_string(),
                        )
                    })?;
                if !updated.on_disk {
                    return Err(ServiceError::new(
                        ErrorKind::NotFound,
                        "无法设置只读：原文件丢失，重建后可设置".to_string(),
                    ));
                }
                let mut updated = updated;
                updated.is_readonly = actual;
                updated.is_active = true;
                Ok(updated)
            }
            (Ok(_), Ok(actual)) => {
                // The attribute did not take effect: attempt to restore the old
                // value and report an explicit failure (never a silent success).
                let rollback = elden::set_save_readonly(&path, before);
                let mut msg = format!(
                    "设置只读失败：文件属性未按预期生效（期望 {}，读回 {}），已尝试恢复原属性",
                    if readonly { "只读" } else { "可写" },
                    if actual { "只读" } else { "可写" }
                );
                if let Err(re) = rollback {
                    msg.push_str(&format!("；恢复原属性也失败：{re}"));
                }
                inner.push_warning(msg.clone());
                let _ = recompute_profiles_locked(&mut inner, true);
                Err(ServiceError::new(ErrorKind::Io, msg))
            }
            (Ok(_), Err(e)) => {
                let rollback = elden::set_save_readonly(&path, before);
                let mut msg = format!(
                    "设置只读失败：写入后无法回读文件属性（{}）：{e}；已尝试恢复原属性",
                    path.display()
                );
                if let Err(re) = rollback {
                    msg.push_str(&format!("；恢复原属性也失败：{re}"));
                }
                inner.push_warning(msg.clone());
                let _ = recompute_profiles_locked(&mut inner, true);
                Err(ServiceError::new(ErrorKind::Io, msg))
            }
            (Err(e), _) => {
                // The write itself failed: restore the old attribute best-effort.
                let rollback = elden::set_save_readonly(&path, before);
                let mut msg = format!(
                    "设置只读失败：无法修改原存档文件的只读属性（{}）：{e}",
                    path.display()
                );
                if let Err(re) = rollback {
                    msg.push_str(&format!("；恢复原属性也失败：{re}"));
                } else if before != readonly {
                    msg.push_str("；文件属性保持原样");
                }
                inner.push_warning(msg.clone());
                let _ = recompute_profiles_locked(&mut inner, true);
                Err(ServiceError::new(ErrorKind::Io, msg))
            }
        }
    }
}

// Keep `Inner` in scope for the private helper signatures used above.
#[allow(dead_code)]
fn _assert_inner_type(_: &Inner) {}

//! Recycle-bin operations: user delete, undo-delete (toast), rescue, permanent
//! purge and 30-day cleanup.
//!
//! Semantics (spec "撤销、删除与操作后状态"):
//! - Delete is always soft (`deleted = 1, deleted_at = now`), never physical;
//!   works for both normal snapshots and the active restore point.
//! - `undo_delete`: normal row -> undelete; deleted restore point -> promote to
//!   the pinned slot if it is empty, otherwise rescue as a manual snapshot
//!   (`converted_from_restore_point = true`). Never creates a second pin.
//! - `rescue_snapshot`: normal -> undelete; deleted restore point -> ALWAYS
//!   convert to a manual snapshot (`seq_num = 0`), even if the slot is empty.
//! - `purge_snapshot`: only deleted rows; tombstone + physical delete + GC +
//!   both backup generations rewritten; no undo.
//! - `cleanup_expired`: purges `now - deleted_at >= 30 days`; returns count.

use std::collections::HashSet;

use crate::storage::StorageError;

use super::{
    all_known_keys, auto_cleanup_expired, is_commit_uncertain, lock_inner, map_storage,
    refresh_profiles_locked, settle_auto_cleanup, uncertain_cause, AppService, DeleteOutcome,
    ErrorKind, ProfileKey, PurgeOutcome, RescueOutcome, ServiceError, ServiceEvent,
    UndoDeleteOutcome,
};

impl AppService {
    /// Move an active snapshot or the active restore point into the recycle
    /// bin (soft delete). Already-deleted rows are rejected with `Conflict`.
    pub fn delete_snapshot(&self, id: i64) -> Result<DeleteOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let record = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("删除快照失败：读取快照 #{id} 失败")))?;
        if record.deleted {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("快照 #{id} 已在回收站中，无需重复删除"),
            ));
        }
        let was_restore_point = record.category == "pre_restore";
        inner
            .vault
            .soft_delete_snapshot(id)
            .map_err(|e| map_storage(e, &format!("删除快照 #{id} 失败")))?;
        let updated = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, "删除后读取快照失败"))?;
        let key = ProfileKey::new(updated.steam_id.clone(), updated.filename.clone());
        // Deleting the just-saved snapshot permanently invalidates its undo-save
        // token: even if it is later rescued/undeleted, the old save-undo must
        // not hard-delete the restored item (redteam P2-2).
        inner.invalidate_save_token(id, "该快照已被删除");
        // Spec "30 天边界": after a user delete, sweep expired recycle-bin rows.
        // The row just deleted was stamped `deleted_at = now`, so it is kept;
        // only older expired rows (if any) are purged. Best-effort.
        let cleanup = auto_cleanup_expired(&mut inner);
        let sv = inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        Ok(DeleteOutcome {
            snapshot: updated,
            was_restore_point,
            state_version: sv,
        })
    }

    /// Undo a delete from the toast. If the row is already gone (purged/expired)
    /// or not deleted any more, returns `UndoInvalid` and changes nothing.
    pub fn undo_delete(&self, id: i64) -> Result<UndoDeleteOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let record = match inner.vault.get_snapshot_record(id) {
            Ok(r) => r,
            Err(StorageError::NotFound(_)) => {
                return Err(ServiceError::new(
                    ErrorKind::UndoInvalid,
                    format!(
                        "撤销删除失败：快照 #{id} 已不存在（可能已被彻底删除或自动清理），无法撤销"
                    ),
                ))
            }
            Err(e) => return Err(map_storage(e, "撤销删除失败：读取快照失败")),
        };
        if !record.deleted {
            return Err(ServiceError::new(
                ErrorKind::UndoInvalid,
                format!("撤销删除失败：快照 #{id} 当前不在回收站中（可能已恢复），无需撤销"),
            ));
        }
        let key = ProfileKey::new(record.steam_id.clone(), record.filename.clone());
        let mut converted = false;
        if record.category == "pre_restore" {
            let active = inner
                .vault
                .active_restore_point(&record.steam_id, &record.filename)
                .map_err(|e| map_storage(e, "撤销删除失败：读取当前还原点失败"))?;
            match active {
                None => {
                    inner
                        .vault
                        .promote_deleted_restore_point(id)
                        .map_err(|e| map_undo_delete_storage(e, id))?;
                }
                Some(_) => {
                    converted = true;
                    inner
                        .vault
                        .rescue_deleted_restore_point_as_manual(id)
                        .map_err(|e| map_undo_delete_storage(e, id))?;
                }
            }
        } else {
            inner
                .vault
                .undelete_snapshot(id)
                .map_err(|e| map_undo_delete_storage(e, id))?;
        }
        let updated = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, "撤销删除后读取快照失败"))?;
        inner.invalidate_save_token(id, "该快照曾进入回收站");
        let cleanup = auto_cleanup_expired(&mut inner);
        let sv = inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        Ok(UndoDeleteOutcome {
            snapshot: updated,
            converted_from_restore_point: converted,
            state_version: sv,
        })
    }

    /// Recycle-bin "恢复快照": normal row -> undelete back to 全部快照; a deleted
    /// old restore point -> always converted to a manual snapshot (`seq_num = 0`)
    /// regardless of whether the restore-point slot is free. Active rows are
    /// rejected with `Conflict`.
    pub fn rescue_snapshot(&self, id: i64) -> Result<RescueOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let record = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("恢复快照失败：读取快照 #{id} 失败")))?;
        if !record.deleted {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("快照 #{id} 当前不在回收站中，无需恢复"),
            ));
        }
        let key = ProfileKey::new(record.steam_id.clone(), record.filename.clone());
        let mut converted = false;
        if record.category == "pre_restore" {
            converted = true;
            inner
                .vault
                .rescue_deleted_restore_point_as_manual(id)
                .map_err(|e| {
                    map_storage(
                        e,
                        &format!("恢复快照 #{id} 失败：旧还原点转换为普通快照失败"),
                    )
                })?;
        } else {
            inner
                .vault
                .undelete_snapshot(id)
                .map_err(|e| map_storage(e, &format!("恢复快照 #{id} 失败")))?;
        }
        let updated = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, "恢复快照后读取快照失败"))?;
        inner.invalidate_save_token(id, "该快照曾进入回收站");
        let cleanup = auto_cleanup_expired(&mut inner);
        let sv = inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        Ok(RescueOutcome {
            snapshot: updated,
            converted_from_restore_point: converted,
            state_version: sv,
        })
    }

    /// Permanently delete a row that is already in the recycle bin: tombstone
    /// (fsync) -> row/thumbnail delete -> both index backups rewritten -> GC of
    /// unreferenced blobs. Active rows are rejected with `Conflict`.
    pub fn purge_snapshot(&self, id: i64) -> Result<PurgeOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let record = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("彻底删除失败：读取快照 #{id} 失败")))?;
        if !record.deleted {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("只能彻底删除回收站中的快照：快照 #{id} 仍是活跃项，请先删除快照"),
            ));
        }
        let key = ProfileKey::new(record.steam_id.clone(), record.filename.clone());
        let out = match inner.vault.purge_snapshot_permanently(id) {
            Ok(o) => o,
            Err(e) if is_commit_uncertain(&e) => {
                // P2-1: the purge commit may have landed. Never claim it failed
                // or that the row is still in the recycle bin.
                let msg = format!(
                    "彻底删除快照 #{id} 结果不确定：提交结果不确定（可能已落盘：该快照可能已被彻底删除；也可能仍在回收站）。请刷新或重新打开后确认实际状态，再决定是否重试。原因：{}",
                    uncertain_cause(&e)
                );
                inner.push_warning(msg.clone());
                inner.emit(ServiceEvent::Notice {
                    title: "彻底删除结果不确定".to_string(),
                    message: format!(
                        "快照 #{id} 的彻底删除结果不确定（可能已落盘）；请刷新或重新打开后确认。"
                    ),
                    tone: "error".to_string(),
                });
                // The row may really be gone (its vault-only profile with it).
                let _ = refresh_profiles_locked(&mut inner);
                return Err(ServiceError::new(ErrorKind::OutcomeUncertain, msg));
            }
            Err(e) => return Err(map_storage(e, &format!("彻底删除快照 #{id} 失败"))),
        };
        inner.invalidate_save_token(id, "该快照已被彻底删除");
        let mut warnings = Vec::new();
        if let Some(w) = out.warning {
            warnings.push(w.clone());
            inner.push_warning(w);
        }
        // Sweep expired rows as part of this permanent-delete write. Warnings
        // from the sweep are merged into the outcome (and `take_warnings`).
        let cleanup = auto_cleanup_expired(&mut inner);
        warnings.extend(cleanup.warnings.iter().cloned());
        let sv = inner.bump();
        inner.emit_snapshots_changed(&key);
        // The last row of a vault-only profile may just have disappeared; the
        // sweep may also have dropped other expired-only profiles.
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, true);
        Ok(PurgeOutcome {
            purged_id: id,
            blobs_removed: out.blobs_removed as usize,
            bytes_freed: out.bytes_freed,
            warnings,
            state_version: sv,
        })
    }

    /// Purge all deleted rows whose retention window has elapsed
    /// (`now - deleted_at >= 30 * 86400`, UTC seconds). Returns the number of
    /// rows purged. Only bumps `state_version` / emits events when > 0 rows were
    /// removed. Active restore points are never touched (they are not deleted).
    pub fn cleanup_expired(&self) -> Result<usize, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        // Every identity known before the sweep (cached profiles ∪ vault rows).
        let before_keys: Vec<ProfileKey> = all_known_keys(&inner);
        let out = match inner.vault.cleanup_expired_deleted() {
            Ok(o) => o,
            Err(e) if is_commit_uncertain(&e) => {
                // P2-1: the sweep may have purged some expired rows despite the
                // error. Announce a refresh for every known profile and say the
                // outcome is uncertain (never "清理失败/未改动").
                let msg = format!(
                    "清理过期回收站快照结果不确定：提交结果不确定（可能已落盘清理了部分到期项，也可能未生效）；请刷新或重新打开后确认回收站实际状态。原因：{}",
                    uncertain_cause(&e)
                );
                inner.push_warning(msg.clone());
                inner.emit(ServiceEvent::Notice {
                    title: "清理过期快照结果不确定".to_string(),
                    message: "清理过期回收站快照的提交结果不确定（可能已落盘）；请刷新或重新打开后确认回收站状态。".to_string(),
                    tone: "error".to_string(),
                });
                let mut emitted: HashSet<(String, String)> = HashSet::new();
                for key in &before_keys {
                    let k = (key.steam_id.clone(), key.filename.to_ascii_lowercase());
                    if emitted.insert(k) {
                        inner.emit_snapshots_changed(key);
                    }
                }
                let _ = refresh_profiles_locked(&mut inner);
                return Err(ServiceError::new(ErrorKind::OutcomeUncertain, msg));
            }
            Err(e) => return Err(map_storage(e, "清理过期回收站快照失败")),
        };
        let count = out.purged_ids.len();
        if let Some(w) = out.warning {
            inner.push_warning(format!("清理过期快照后的收尾警告：{w}"));
        }
        if count == 0 {
            return Ok(0);
        }
        inner.bump();
        // Emit SnapshotsChanged for every profile that existed before the sweep
        // (any of them may have lost expired deleted rows).
        let mut emitted: HashSet<(String, String)> = HashSet::new();
        for key in &before_keys {
            let k = (key.steam_id.clone(), key.filename.to_ascii_lowercase());
            if emitted.insert(k) {
                inner.emit_snapshots_changed(key);
            }
        }
        // Profiles whose last row expired are dropped from the profile list.
        let _ = refresh_profiles_locked(&mut inner);
        Ok(count)
    }
}

/// Undo-delete errors are toast-invalid when the row vanished or is no longer
/// in the expected state (race / already restored); other storage errors stay
/// typed as storage failures.
fn map_undo_delete_storage(e: StorageError, id: i64) -> ServiceError {
    match e {
        StorageError::NotFound(_) => ServiceError::new(
            ErrorKind::UndoInvalid,
            format!("撤销删除失败：快照 #{id} 已不存在（可能已被彻底删除或自动清理），无法撤销"),
        ),
        StorageError::Conflict(_) => ServiceError::new(
            ErrorKind::UndoInvalid,
            format!(
                "撤销删除失败：快照 #{id} 的状态已变化（可能已恢复或出现新的还原点），请刷新后重试"
            ),
        ),
        other => map_storage(other, &format!("撤销删除快照 #{id} 失败")),
    }
}

//! Save / undo-save / star / note operations.

use crate::elden;
use crate::storage::{self, SnapshotRecord, StorageError};

use super::{
    auto_cleanup_expired, canonical_profile_key, find_profile, is_commit_uncertain, lock_inner,
    map_storage, refresh_profiles_locked, same_profile_key, settle_auto_cleanup, target_path_for,
    uncertain_cause, validate_profile_key, AppService, ErrorKind, ProfileKey, SaveOutcome,
    SaveToken, ServiceError, ServiceEvent, UndoOutcome, MANUAL_SAVE_TITLE,
};

impl AppService {
    /// Save the current on-disk save as a manual snapshot (`手动保存`).
    ///
    /// - Global manual-save cooldown of `manual_save_cooldown_ms` (1500 ms),
    ///   measured with `clock.now_millis()`; inside the window returns
    ///   `RateLimited` and creates nothing.
    /// - Reads the save via the stable reader (`read_stable_wait_ms`); a
    ///   missing/unreadable/unstable/0-byte file returns `CurrentUnreadable` and
    ///   never creates a partial snapshot.
    /// - On success the id is remembered as the single undo token for
    ///   [`AppService::undo_save`].
    pub fn save_current(
        &self,
        key: &ProfileKey,
        starred: bool,
    ) -> Result<SaveOutcome, ServiceError> {
        validate_profile_key(key)?;
        let mut inner = lock_inner(&self.inner);
        let key = canonical_profile_key(&inner, key);

        let cooldown = inner.config.manual_save_cooldown_ms;
        if cooldown > 0 {
            let now_ms = inner.clock.now_millis();
            if let Some(last) = inner.last_manual_save_ms {
                let elapsed = now_ms.saturating_sub(last);
                if elapsed < cooldown as i64 {
                    let remaining = cooldown as i64 - elapsed;
                    return Err(ServiceError::new(
                        ErrorKind::RateLimited,
                        format!(
                            "操作太频繁：保存冷却中，请在约 {:.1} 秒后再试（冷却 {} 毫秒，已过 {} 毫秒）",
                            remaining as f64 / 1000.0,
                            cooldown,
                            elapsed
                        ),
                    ));
                }
            }
        }

        let path = target_path_for(&inner, &key);
        let bytes = match elden::read_save_stable_with(&path, inner.config.read_stable_wait_ms) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "保存失败：当前存档为空（0 字节），未创建快照（{}）",
                        path.display()
                    ),
                ))
            }
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "保存失败：无法稳定读取当前存档，未创建快照（{}）：{e}",
                        path.display()
                    ),
                ))
            }
        };
        let meta = elden::parse_sl2_metadata(&bytes);

        let created = match inner.vault.create_snapshot(
            &key.steam_id,
            &key.filename,
            MANUAL_SAVE_TITLE,
            "manual",
            starred,
            &bytes,
            &meta,
            None,
            false,
        ) {
            Ok(v) => v,
            Err(e) if is_commit_uncertain(&e) => {
                // P2-1: the commit may have landed. Never say "未创建快照";
                // tell the shell to refresh/reopen and confirm the real state.
                let msg = format!(
                    "保存快照结果不确定：存储层报告提交结果不确定（可能已落盘：快照可能已创建并生效，也可能未生效）；请刷新快照列表或重新打开确认实际状态后再决定是否重试。原因：{}",
                    uncertain_cause(&e)
                );
                inner.push_warning(msg.clone());
                inner.emit(ServiceEvent::Notice {
                    title: "保存结果不确定".to_string(),
                    message: "保存快照的提交结果不确定（可能已落盘）；请刷新列表或重新打开确认。"
                        .to_string(),
                    tone: "error".to_string(),
                });
                // A landed snapshot for a vault-only identity may have added a
                // profile: re-scan so the list reflects what is really there.
                let _ = refresh_profiles_locked(&mut inner);
                return Err(ServiceError::new(ErrorKind::OutcomeUncertain, msg));
            }
            Err(e) => return Err(map_storage(e, "保存快照失败，未创建快照")),
        };
        let snapshot = created.ok_or_else(|| {
            ServiceError::new(
                ErrorKind::Storage,
                "保存快照失败：存储层未返回新建快照，未创建快照".to_string(),
            )
        })?;

        // Cooldown starts when the save actually completed.
        inner.last_manual_save_ms = Some(inner.clock.now_millis());
        inner.last_save = Some(SaveToken {
            key: key.clone(),
            id: snapshot.id,
            title: snapshot.title.clone(),
            starred: snapshot.starred,
            invalid_reason: None,
        });

        // Spec "30 天边界": relevant writes also run a best-effort expiry sweep
        // (same lock). The row just created is active, so it is never touched.
        let cleanup = auto_cleanup_expired(&mut inner);
        let sv = inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        // A first save for an identity that is not in the cached list yet (e.g.
        // a file smaller than the discovery threshold, or a file that appeared
        // after the last scan) should still become a selectable profile.
        if find_profile(&inner.profiles, &key).is_none() {
            let _ = refresh_profiles_locked(&mut inner);
        }

        Ok(SaveOutcome {
            snapshot,
            starred,
            state_version: sv,
        })
    }

    /// Undo the most recent manual save: hard-delete exactly that snapshot
    /// (tombstone + physical removal + both backup generations rewritten). It
    /// never passes through the recycle bin and never touches other rows.
    ///
    /// The token binds `(key, id, title, starred)` from the save and is
    /// permanently invalidated by any later state change of that snapshot
    /// (delete / undo-delete / rescue / purge / star / note — even if the field
    /// is later reverted or the row is restored from the recycle bin). If the
    /// token is not the most recent save, the record is gone, or the token was
    /// invalidated, returns `UndoInvalid` and changes nothing.
    pub fn undo_save(
        &self,
        key: &ProfileKey,
        snapshot_id: i64,
    ) -> Result<UndoOutcome, ServiceError> {
        validate_profile_key(key)?;
        let mut inner = lock_inner(&self.inner);
        let key = canonical_profile_key(&inner, key);

        let invalid = |msg: &str| ServiceError::new(ErrorKind::UndoInvalid, msg.to_string());

        let token = match &inner.last_save {
            Some(t) => t.clone(),
            None => {
                return Err(invalid(
                    "撤销保存失败：没有可撤销的保存记录（只能撤销本次最近一次保存）",
                ))
            }
        };
        if token.id != snapshot_id || !same_profile_key(&token.key, &key) {
            return Err(invalid(
                "撤销保存失败：该快照不是本次最近一次保存的快照（只能撤销本次最近一次保存）",
            ));
        }
        // Any state change after the save (delete/rescue/undo-delete/purge, or a
        // star/note edit) permanently invalidates the token — even if the field
        // was later reverted or the row was restored from the recycle bin.
        if let Some(reason) = &token.invalid_reason {
            return Err(invalid(&format!(
                "撤销保存失败：该快照状态已变化（{reason}），无法撤销保存；本次未删除任何内容"
            )));
        }
        let record = match inner.vault.get_snapshot_record(snapshot_id) {
            Ok(r) => r,
            Err(StorageError::NotFound(_)) => {
                return Err(invalid(
                    "撤销保存失败：该快照已不存在（可能已被彻底删除或自动清理）",
                ))
            }
            Err(e) => return Err(map_storage(e, "撤销保存失败：读取快照失败")),
        };
        if record.deleted {
            return Err(invalid(
                "撤销保存失败：该快照已被删除或已进入回收站，无法撤销保存",
            ));
        }
        if record.category != "manual" {
            return Err(invalid("撤销保存失败：该快照已不是手动保存"));
        }
        if record.title != token.title {
            return Err(invalid("撤销保存失败：该快照的标题已变化"));
        }
        if record.starred != token.starred {
            return Err(invalid(
                "撤销保存失败：该快照的收藏状态已变化，无法确认仍是刚保存的那一条",
            ));
        }
        if !record.note.is_empty() {
            return Err(invalid(
                "撤销保存失败：该快照已添加备注，无法确认仍是刚保存的那一条",
            ));
        }
        if !same_profile_key(
            &ProfileKey::new(record.steam_id.clone(), record.filename.clone()),
            &token.key,
        ) {
            return Err(invalid("撤销保存失败：该快照不属于本次保存的档案"));
        }

        // Hard delete = soft delete -> permanent purge. The purge writes the
        // tombstone ledger and rewrites both index backup generations, so the
        // snapshot never sits in the recycle bin and cannot be resurrected.
        if let Err(e) = inner.vault.soft_delete_snapshot(snapshot_id) {
            return Err(match e {
                StorageError::NotFound(_) | StorageError::Conflict(_) => {
                    invalid("撤销保存失败：该快照已不存在或已变化")
                }
                other => map_storage(other, "撤销保存失败：无法删除快照"),
            });
        }
        match inner.vault.purge_snapshot_permanently(snapshot_id) {
            Ok(_outcome) => {
                inner.last_save = None;
                // Expiry sweep after the hard delete (best-effort; the row just
                // removed is gone, older expired rows are purged and announced).
                let cleanup = auto_cleanup_expired(&mut inner);
                let sv = inner.bump();
                inner.emit_snapshots_changed(&key);
                // If this was the only row of a vault-only profile, the
                // identity is no longer known to the vault; keep the list fresh.
                settle_auto_cleanup(&mut inner, Some(&key), &cleanup, true);
                Ok(UndoOutcome {
                    snapshot: Some(record),
                    state_version: sv,
                })
            }
            Err(e) => {
                // The soft delete already committed: the row is in the recycle
                // bin now. Never claim it is untouched; report the real state.
                inner.last_save = None;
                let uncertain = is_commit_uncertain(&e);
                if uncertain {
                    inner.push_warning(format!(
                        "撤销保存：快照 #{snapshot_id} 已移入回收站，随后物理删除结果不确定：{e}"
                    ));
                } else {
                    inner.push_warning(format!(
                        "撤销保存：快照 #{snapshot_id} 已移入回收站，但物理删除失败：{e}"
                    ));
                }
                let cleanup = auto_cleanup_expired(&mut inner);
                inner.bump();
                inner.emit_snapshots_changed(&key);
                settle_auto_cleanup(&mut inner, Some(&key), &cleanup, true);
                let err = if uncertain {
                    // P2-1: the purge commit may have landed. Say the outcome is
                    // uncertain (row may already be gone) instead of asserting
                    // "物理删除失败 / 当前位于回收站".
                    let mut err = ServiceError::new(
                        ErrorKind::OutcomeUncertain,
                        format!(
                            "撤销保存结果不确定：快照 #{snapshot_id} 已移入回收站，但随后物理删除的提交结果不确定（可能已落盘：该快照可能已被彻底删除；也可能仍在回收站）。请刷新或重新打开后确认实际状态；本次保存的撤销已失效，不会自动重试。原因：{}",
                            uncertain_cause(&e)
                        ),
                    );
                    err.warnings =
                        vec![format!("快照 #{snapshot_id} 的最终状态不确定，请刷新确认")];
                    err
                } else {
                    let kind = match &e {
                        StorageError::Io(_) => ErrorKind::Io,
                        _ => ErrorKind::Storage,
                    };
                    let mut err = ServiceError::new(
                        kind,
                        format!(
                            "撤销保存未完成：快照 #{snapshot_id} 已移入回收站（不再位于活跃列表），但物理删除失败：{e}。请在回收站中彻底删除（撤销保存不会自动重试；本次保存的撤销已失效）。"
                        ),
                    );
                    err.warnings = vec![format!("快照 #{snapshot_id} 当前位于回收站")];
                    err
                };
                Err(err)
            }
        }
    }

    /// Toggle the star flag of an active, non-restore-point snapshot. Deleted
    /// rows and restore points are rejected with `Conflict` (restore points are
    /// never starred). Emits `SnapshotsChanged`.
    pub fn toggle_star(&self, id: i64) -> Result<SnapshotRecord, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        let record = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("切换收藏失败：读取快照 #{id} 失败")))?;
        if record.deleted {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("快照 #{id} 已删除，不能切换收藏；请先恢复为普通快照"),
            ));
        }
        if record.category == "pre_restore" {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("快照 #{id} 是还原点，不能收藏"),
            ));
        }
        let starred = inner
            .vault
            .toggle_star(id)
            .map_err(|e| map_storage(e, "切换收藏失败"))?;
        let mut updated = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, "切换收藏后读取快照失败"))?;
        updated.starred = starred;
        // Editing the star of the just-saved snapshot invalidates its undo-save
        // token for good (even if the user toggles it back afterwards).
        let token_star_changed = inner
            .last_save
            .as_ref()
            .map(|t| t.id == id && t.starred != updated.starred)
            .unwrap_or(false);
        if token_star_changed {
            inner.invalidate_save_token(id, "收藏状态已变化");
        }
        let key = ProfileKey::new(updated.steam_id.clone(), updated.filename.clone());
        let cleanup = auto_cleanup_expired(&mut inner);
        inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        Ok(updated)
    }

    /// Set (or clear, with `""`) the user note of a snapshot. The note is
    /// trimmed and limited to 40 Unicode scalar values (`chars().count()`); the
    /// title is never modified. Deleted rows are rejected (`Conflict`); restore
    /// points may be named. Emits `SnapshotsChanged`.
    pub fn set_note(&self, id: i64, note: &str) -> Result<SnapshotRecord, ServiceError> {
        let trimmed = note.trim();
        let count = trimmed.chars().count();
        if count > storage::NOTE_MAX_CHARS {
            return Err(ServiceError::new(
                ErrorKind::InvalidInput,
                format!(
                    "备注最多 {} 个字符（当前 {} 个），未保存",
                    storage::NOTE_MAX_CHARS,
                    count
                ),
            ));
        }
        let mut inner = lock_inner(&self.inner);
        let record = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, &format!("保存备注失败：读取快照 #{id} 失败")))?;
        if record.deleted {
            return Err(ServiceError::new(
                ErrorKind::Conflict,
                format!("快照 #{id} 已删除，不能修改备注；请先恢复为普通快照"),
            ));
        }
        inner
            .vault
            .set_note(id, note)
            .map_err(|e| map_storage(e, "保存备注失败"))?;
        let updated = inner
            .vault
            .get_snapshot_record(id)
            .map_err(|e| map_storage(e, "保存备注后读取快照失败"))?;
        // Editing the note of the just-saved snapshot invalidates its undo-save
        // token for good (a save token always expects an empty note).
        let token_note_changed = inner
            .last_save
            .as_ref()
            .map(|t| t.id == id && !updated.note.is_empty())
            .unwrap_or(false);
        if token_note_changed {
            inner.invalidate_save_token(id, "备注已变化");
        }
        let key = ProfileKey::new(updated.steam_id.clone(), updated.filename.clone());
        let cleanup = auto_cleanup_expired(&mut inner);
        inner.bump();
        inner.emit_snapshots_changed(&key);
        settle_auto_cleanup(&mut inner, Some(&key), &cleanup, false);
        Ok(updated)
    }
}

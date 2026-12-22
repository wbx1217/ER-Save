//! Restore state machine: preview, restore (normal / restore-point / rebuild)
//! and bound undo-restore.
//!
//! Order (contract `b1-service-contract.md` §"还原状态机精确顺序"):
//! 1. confirm validation (`state_version` + `target_exists`) -> `NeedsReconfirm`
//! 2. key / target record / identity / eligibility checks
//! 3. pre-validate target bytes (`read_snapshot_bytes`: decompress + BLAKE3) —
//!    no state change yet
//! 4. target exists: stable-read current save -> create restore point (one
//!    transaction: demote old -> insert new) ; target missing: rebuild, no RP
//! 5. atomic write target (`atomic_write_preserving_readonly`); the rename is
//!    the commit point
//! 6. success: bump state_version, emit `SnapshotsChanged`, return outcome
//! 7. `undo_restore`: bound id must be the current active restore point, else
//!    `UndoStale`; then runs the same machine with that id as target.

use crate::elden;
use crate::storage::{self, SnapshotRecord, StorageError};

use super::{
    auto_cleanup_expired, canonical_profile_key, is_commit_uncertain, key_label, lock_inner,
    map_storage, restore_error_default_not_written, same_profile_key, settle_auto_cleanup,
    target_path_for, uncertain_cause, validate_profile_key, AppService, CurrentSavePreview,
    ErrorKind, Inner, ProfileKey, RestoreConfirm, RestoreDelta, RestoreOutcome, RestorePreview,
    ServiceError, ServiceEvent,
};

impl AppService {
    /// Read-only preview for the restore confirmation page. Never changes state.
    ///
    /// - Missing target file -> `is_rebuild = true` (no new restore point).
    /// - Current save read/parse failures only populate `current_error`; they
    ///   never make the preview itself fail (and the actual restore re-reads and
    ///   aborts before creating any restore point if it is still unreadable).
    /// - Deleted targets are rejected with `Conflict` (restore them first);
    ///   an active restore point is a valid target.
    pub fn preview_restore(
        &self,
        key: &ProfileKey,
        target_id: i64,
    ) -> Result<RestorePreview, ServiceError> {
        let inner = lock_inner(&self.inner);
        preview_restore_locked(&inner, key, target_id)
    }

    /// Run the restore state machine for `target_id` (see module docs).
    ///
    /// `confirm`: when `Some`, the confirmation token must match the current
    /// `state_version` and target-file existence, otherwise `NeedsReconfirm`
    /// with no state change. `None` skips the token check (still re-validates
    /// everything else).
    pub fn restore(
        &self,
        key: &ProfileKey,
        target_id: i64,
        confirm: Option<&RestoreConfirm>,
    ) -> Result<RestoreOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        restore_locked(&mut inner, key, target_id, confirm)
            .map_err(restore_error_default_not_written)
    }

    /// Undo the last restore: the bound id must still be the current active
    /// restore point of this profile, otherwise `UndoStale` (never falls back to
    /// "restore the current pinned one"). On success it runs the same restore
    /// machine with `bound_restore_point_id` as the target, so the new page gets
    /// a new bound id from the returned `new_restore_point`.
    pub fn undo_restore(
        &self,
        key: &ProfileKey,
        bound_restore_point_id: i64,
        confirm: Option<&RestoreConfirm>,
    ) -> Result<RestoreOutcome, ServiceError> {
        let mut inner = lock_inner(&self.inner);
        undo_restore_locked(&mut inner, key, bound_restore_point_id, confirm)
            .map_err(restore_error_default_not_written)
    }
}

fn preview_current_save(
    inner: &Inner,
    path: &std::path::Path,
) -> (Option<CurrentSavePreview>, Option<String>) {
    match elden::read_save_stable_with(path, inner.config.read_stable_wait_ms) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return (
                    None,
                    Some(
                        "当前存档为空（0 字节），无法读取对比；还原时会中止，目标文件与回收站均不变。"
                            .to_string(),
                    ),
                );
            }
            // Metadata parse failures only affect the comparison, never the
            // restore decision; non-BND4 / unparseable saves degrade to `None` fields.
            let (chars, _) = elden::parse_all_characters_with_deleted(&bytes);
            let primary = chars.first();
            let modified_at = std::fs::metadata(path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (
                Some(CurrentSavePreview {
                    char_name: primary.map(|c| c.name.clone()),
                    char_level: primary.map(|c| c.level),
                    playtime_secs: primary.map(|c| c.playtime_secs),
                    location_name: primary.and_then(|c| {
                        if c.location_name.is_empty() {
                            None
                        } else {
                            Some(c.location_name.clone())
                        }
                    }),
                    runes: primary.and_then(|c| c.runes),
                    death_count: primary.and_then(|c| c.death_count),
                    modified_at,
                }),
                None,
            )
        }
        Err(e) => (
            None,
            Some(format!(
                "当前存档读取失败：{e}。还原时会重新尝试保护；失败会中止，目标文件与回收站均不变。"
            )),
        ),
    }
}

fn preview_restore_locked(
    inner: &Inner,
    key: &ProfileKey,
    target_id: i64,
) -> Result<RestorePreview, ServiceError> {
    validate_profile_key(key)?;
    let key = canonical_profile_key(inner, key);

    let target = inner
        .vault
        .get_snapshot_record(target_id)
        .map_err(|e| map_storage(e, &format!("读取目标快照 #{target_id} 失败")))?;
    if !same_profile_key(
        &ProfileKey::new(target.steam_id.clone(), target.filename.clone()),
        &key,
    ) {
        return Err(ServiceError::new(
            ErrorKind::IdentityMismatch,
            format!(
                "快照 #{target_id} 属于档案 {}/{}，与所选档案 {} 不一致，不能用于还原",
                target.steam_id,
                target.filename,
                key_label(&key)
            ),
        ));
    }
    if target.deleted {
        return Err(ServiceError::new(
            ErrorKind::Conflict,
            format!("目标快照 #{target_id} 已在回收站中，不能直接还原；请先恢复为普通快照后再还原"),
        ));
    }

    let target_path = target_path_for(inner, &key);
    let target_exists = target_path.exists();
    let existing_restore_point = inner
        .vault
        .active_restore_point(&target.steam_id, &target.filename)
        .map_err(|e| map_storage(e, "读取现有还原点失败"))?;
    let (current, current_error) = if target_exists {
        preview_current_save(inner, &target_path)
    } else {
        (None, None)
    };

    let delta = if target_exists {
        current.as_ref().map(|cur| {
            let (target_runes, target_deaths) =
                if cur.runes.is_some() || cur.death_count.is_some() {
                    inner
                        .vault
                        .read_snapshot_bytes(target_id)
                        .ok()
                        .map(|(_, _, bytes)| {
                            let (chars, _) = elden::parse_all_characters_with_deleted(&bytes);
                            let p = chars.first();
                            (
                                p.and_then(|c| c.runes),
                                p.and_then(|c| c.death_count),
                            )
                        })
                        .unwrap_or((None, None))
                } else {
                    (None, None)
                };
            RestoreDelta::compute(
                target.char_level,
                target.playtime_secs,
                target_runes,
                target_deaths,
                target.location_name.as_deref(),
                cur,
            )
        })
    } else {
        None
    };

    Ok(RestorePreview {
        target_is_restore_point: target.category == "pre_restore",
        is_rebuild: !target_exists,
        target,
        target_exists,
        existing_restore_point,
        current,
        current_error,
        delta,
        state_version: inner.state_version,
    })
}

fn restore_locked(
    inner: &mut Inner,
    key: &ProfileKey,
    target_id: i64,
    confirm: Option<&RestoreConfirm>,
) -> Result<RestoreOutcome, ServiceError> {
    // --- Step 1: key + confirm validation (before touching anything) -------
    validate_profile_key(key)?;
    let key = canonical_profile_key(inner, key);
    let target_path = target_path_for(inner, &key);

    // Step 1 of the contract: a stale confirmation is answered with
    // `NeedsReconfirm` before any target/eligibility work (no state change).
    let exists_before = target_path.exists();
    if let Some(c) = confirm {
        if c.state_version != inner.state_version || c.target_exists != exists_before {
            return Err(ServiceError::new(
                ErrorKind::NeedsReconfirm,
                format!(
                    "还原确认已失效：{}。请重新确认后再还原（未做任何更改：未创建还原点，目标文件与回收站均未改动）",
                    confirm_mismatch_reason(c, inner.state_version, exists_before)
                ),
            ));
        }
    }

    // --- Step 2: target record + identity + eligibility -------------------
    let target_record = inner.vault.get_snapshot_record(target_id).map_err(|e| {
        let mut err = map_storage(e, &format!("读取目标快照 #{target_id} 失败"));
        if err.kind == ErrorKind::NotFound {
            err.message = format!(
                "目标快照 #{target_id} 不存在或已被清理；未做任何更改（未创建还原点，目标文件与回收站均未改动）"
            );
        }
        err
    })?;
    if !same_profile_key(
        &ProfileKey::new(
            target_record.steam_id.clone(),
            target_record.filename.clone(),
        ),
        &key,
    ) {
        return Err(ServiceError::new(
            ErrorKind::IdentityMismatch,
            format!(
                "目标快照 #{target_id} 属于档案 {}/{}，与所选档案 {} 不一致；未做任何更改（目标文件与回收站均未改动）",
                target_record.steam_id,
                target_record.filename,
                key_label(&key)
            ),
        ));
    }

    if target_record.deleted {
        return Err(ServiceError::new(
            ErrorKind::Conflict,
            format!(
                "目标快照 #{target_id} 已在回收站中，不能直接还原；请先恢复为普通快照后再还原（未做任何更改）"
            ),
        ));
    }
    let target_was_restore_point = target_record.category == "pre_restore";

    // --- Step 3: pre-validate target bytes (no state change) --------------
    let (bytes_sid, bytes_fname, target_bytes) = match inner.vault.read_snapshot_bytes(target_id) {
        Ok(v) => v,
        Err(e) => {
            let (kind, prefix) = match &e {
                StorageError::BlobMissing { .. } => (
                    ErrorKind::BlobMissing,
                    "目标快照数据缺失（blob 文件不存在）".to_string(),
                ),
                StorageError::IntegrityMismatch { .. } => (
                    ErrorKind::SnapshotCorrupt,
                    "目标快照校验失败（BLAKE3 不匹配）".to_string(),
                ),
                StorageError::Zstd(_) => (
                    ErrorKind::SnapshotCorrupt,
                    "目标快照解压失败（数据损坏）".to_string(),
                ),
                StorageError::NotFound(_) => {
                    (ErrorKind::NotFound, "目标快照不存在或已被清理".to_string())
                }
                StorageError::Io(_) => {
                    (ErrorKind::Io, "读取目标快照数据失败（IO 错误）".to_string())
                }
                _ => (ErrorKind::Storage, "读取目标快照数据失败".to_string()),
            };
            return Err(ServiceError::new(
                kind,
                format!("{prefix}，已中止还原；未创建还原点，目标文件与回收站均未改动：{e}"),
            ));
        }
    };
    if !same_profile_key(
        &ProfileKey::new(bytes_sid.clone(), bytes_fname.clone()),
        &key,
    ) {
        return Err(ServiceError::new(
            ErrorKind::IdentityMismatch,
            format!(
                "目标快照数据属于档案 {bytes_sid}/{bytes_fname}，与所选档案 {} 不一致；已中止还原，未做任何更改",
                key_label(&key)
            ),
        ));
    }

    // Re-evaluate existence right before the commit preparation. If it changed
    // since the confirmation token was issued, ask the user to reconfirm. Still
    // no state has changed at this point.
    let target_exists = target_path.exists();
    if let Some(c) = confirm {
        if c.target_exists != target_exists {
            return Err(ServiceError::new(
                ErrorKind::NeedsReconfirm,
                "目标存档的存在状态在确认后发生变化（原存档文件可能被删除或重新出现），请重新确认（未做任何更改：未创建还原点，目标文件与回收站均未改动）",
            ));
        }
    }
    let target_was_missing = !target_exists;

    if target_exists {
        // --- Step 4: stable-read current save; abort before any RP on failure
        let current_bytes = match elden::read_save_stable_with(&target_path, inner.config.read_stable_wait_ms) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "当前存档为空（0 字节），无法保护当前状态，已中止还原；未创建还原点，目标文件与回收站均未改动（{}）",
                        target_path.display()
                    ),
                ))
            }
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::CurrentUnreadable,
                    format!(
                        "当前存档读取失败，无法保护当前状态，已中止还原；未创建还原点，目标文件与回收站均未改动（{}）：{e}",
                        target_path.display()
                    ),
                ))
            }
        };
        // A metadata parse failure only affects the saved comparison fields,
        // never the protection/restore decision.
        let current_meta = elden::parse_sl2_metadata(&current_bytes);

        // Old active restore point (for demoted ids) — read before the transaction.
        let old_active = inner
            .vault
            .active_restore_point(&target_record.steam_id, &target_record.filename)
            .map_err(|e| {
                ServiceError::new(
                    ErrorKind::Storage,
                    format!(
                        "读取当前置顶还原点失败，已中止还原；未创建还原点，目标文件与回收站均未改动：{e}"
                    ),
                )
            })?;

        // One transaction: demote old active RP(s) -> insert new active RP.
        let new_rp = match inner.vault.create_restore_point(
            &target_record.steam_id,
            &target_record.filename,
            &current_bytes,
            &current_meta,
        ) {
            Ok(rp) => rp,
            Err(e) if is_commit_uncertain(&e) => {
                // P2-1: the RP transaction may have landed (new RP created and
                // the old RP demoted) even though storage returned an error.
                // Never claim "未改动/未创建/仍置顶" here; the target save is
                // still untouched because the atomic write was not attempted.
                let msg = format!(
                    "创建新还原点结果不确定：提交结果不确定（可能已落盘：新还原点可能已创建并置顶，原还原点可能已移入已删除；也可能未生效）。目标存档尚未写入（字节保持原样）；请刷新或重新打开后确认还原点与回收站状态，再决定是否重试。原因：{}",
                    uncertain_cause(&e)
                );
                inner.push_warning(format!("还原：{msg}"));
                inner.emit(ServiceEvent::Notice {
                    title: "还原结果不确定".to_string(),
                    message: "创建新还原点的提交结果不确定（可能已落盘）；目标存档尚未写入。请刷新或重新打开后确认还原点状态。".to_string(),
                    tone: "error".to_string(),
                });
                let mut err = ServiceError::new(ErrorKind::OutcomeUncertain, msg);
                err.target_written = Some(false);
                return Err(err);
            }
            Err(e) => {
                return Err(ServiceError::new(
                    ErrorKind::RestorePointFailed,
                    format!(
                        "创建新还原点失败，还原已中止；目标文件与回收站均未改动，原还原点（如有）仍置顶：{e}"
                    ),
                ))
            }
        };
        let new_rp_id = new_rp.id;
        let demoted: Vec<i64> = old_active
            .iter()
            .filter(|rp| rp.id != new_rp_id)
            .map(|rp| rp.id)
            .collect();

        // --- Step 5: atomic write; rename is the commit point ---------------
        match storage::atomic_write_preserving_readonly(&target_path, &target_bytes) {
            Ok(report) => {
                let mut warnings = Vec::new();
                if let Some(w) = report.warning {
                    warnings.push(w);
                }
                let active_rp_id = match inner
                    .vault
                    .active_restore_point(&target_record.steam_id, &target_record.filename)
                {
                    Ok(Some(rp)) if rp.id == new_rp_id => Some(rp.id),
                    Ok(Some(rp)) => {
                        warnings.push(format!(
                            "还原后活跃还原点为 #{}（预期为新建的 #{new_rp_id}），请检查还原点状态",
                            rp.id
                        ));
                        Some(rp.id)
                    }
                    Ok(None) => {
                        warnings.push(format!(
                            "还原后未找到活跃还原点（预期为新建的 #{new_rp_id}），请检查还原点状态"
                        ));
                        None
                    }
                    Err(e) => {
                        warnings.push(format!(
                            "还原成功，但读取活跃还原点失败（预期为新建的 #{new_rp_id}）：{e}"
                        ));
                        Some(new_rp_id)
                    }
                };
                for w in &warnings {
                    inner.push_warning(w.clone());
                }
                // Spec "30 天边界": after a successful restore, purge expired
                // recycle-bin rows (best-effort, never fails the restore). The
                // RP created above and the old RP demoted above were stamped
                // `deleted_at = now`, so this sweep only purges older expired rows.
                let cleanup = auto_cleanup_expired(inner);
                warnings.extend(cleanup.warnings.iter().cloned());
                let sv = inner.bump();
                inner.emit_snapshots_changed(&key);
                // P1 (redteam S1): the restore just rewrote the on-disk file, so
                // refresh the profile cache in the same operation (on_disk /
                // modified_at / is_readonly). Keeps the current active selection
                // when still valid; emits ProfilesChanged only when it changed.
                // Does not bump state_version again.
                settle_auto_cleanup(inner, Some(&key), &cleanup, true);
                Ok(RestoreOutcome {
                    target: target_record,
                    target_was_missing,
                    target_was_restore_point,
                    rebuilt: false,
                    new_restore_point: Some(new_rp),
                    demoted_restore_point_ids: demoted,
                    active_restore_point_id: active_rp_id,
                    warnings,
                    state_version: sv,
                })
            }
            Err(e) => {
                // Rename did NOT commit: target bytes unchanged. The new restore
                // point is already committed and pinned; old restore point(s)
                // have been demoted. Never hide or roll that back.
                let mut message = format!(
                    "目标存档写入失败（rename 前失败）：目标文件字节未改动；当前存档已保存在新还原点 #{new_rp_id} 中并成为置顶，原还原点（如有）已移入已删除（保留 30 天）。原因：{e}"
                );
                if target_was_restore_point {
                    // P2-4: the target itself was the old active RP and is now in
                    // the recycle bin; retrying the same target is a Conflict.
                    // Tell the caller how to get back to it.
                    message.push_str(
                        " 注意：本次被还原的旧还原点本身也已移入已删除；可在回收站中将其恢复为普通快照，或先删除新还原点再对其“撤销删除”以重新置顶。",
                    );
                }
                let mut err = ServiceError::new(ErrorKind::WriteBeforeCommit, message);
                err.target_written = Some(false);
                err.new_restore_point_id = Some(new_rp_id);
                err.demoted_restore_point_ids = demoted.clone();
                inner.push_warning(format!(
                    "还原写入失败：目标未改动，但已创建新还原点 #{new_rp_id}（原还原点已降级）：{e}"
                ));
                // Not a success event (no SnapshotsChanged / no state_version bump),
                // but the partial state must be visible to a polling shell.
                inner.emit(ServiceEvent::Notice {
                    title: "还原未完成".to_string(),
                    message: format!(
                        "目标存档未被改动；当前状态已保存为新还原点 #{new_rp_id}，原还原点（如有）已移入已删除（保留 30 天）。"
                    ),
                    tone: "error".to_string(),
                });
                Err(err)
            }
        }
    } else {
        // --- Rebuild: target file missing. No RP is created or demoted. ------
        match storage::atomic_write_preserving_readonly(&target_path, &target_bytes) {
            Ok(report) => {
                let mut warnings = Vec::new();
                if let Some(w) = report.warning {
                    warnings.push(w);
                }
                let existing_rp = match inner
                    .vault
                    .active_restore_point(&target_record.steam_id, &target_record.filename)
                {
                    Ok(rp) => rp,
                    Err(e) => {
                        warnings.push(format!("重建成功，但读取现有还原点失败：{e}"));
                        None
                    }
                };
                let active_rp_id = existing_rp.map(|rp| rp.id);
                for w in &warnings {
                    inner.push_warning(w.clone());
                }
                // Rebuild also runs the post-write expiry sweep; it creates and
                // demotes no restore points, so existing RPs/recycle rows stay
                // unless they were already expired.
                let cleanup = auto_cleanup_expired(inner);
                warnings.extend(cleanup.warnings.iter().cloned());
                let sv = inner.bump();
                inner.emit_snapshots_changed(&key);
                // P1 (redteam S1): rebuild wrote the missing save file back to
                // disk; refresh the profile cache so on_disk flips to true (and
                // modified_at/is_readonly are current) and emit ProfilesChanged.
                // The active selection is preserved; no extra state_version bump.
                settle_auto_cleanup(inner, Some(&key), &cleanup, true);
                Ok(RestoreOutcome {
                    target: target_record,
                    target_was_missing,
                    target_was_restore_point,
                    rebuilt: true,
                    new_restore_point: None,
                    demoted_restore_point_ids: Vec::new(),
                    active_restore_point_id: active_rp_id,
                    warnings,
                    state_version: sv,
                })
            }
            Err(e) => {
                let mut err = ServiceError::new(
                    ErrorKind::WriteBeforeCommit,
                    format!(
                        "重建存档写入失败（rename 前失败）：目标文件未被创建；未创建新还原点，现有还原点与回收站均未改动。原因：{e}"
                    ),
                );
                err.target_written = Some(false);
                err.new_restore_point_id = None;
                err.demoted_restore_point_ids = Vec::new();
                inner.push_warning(format!(
                    "重建存档写入失败：目标未被创建，未创建新还原点：{e}"
                ));
                inner.emit(ServiceEvent::Notice {
                    title: "重建未完成".to_string(),
                    message: "目标文件未被创建；未创建新还原点，现有还原点与回收站均未改动。"
                        .to_string(),
                    tone: "error".to_string(),
                });
                Err(err)
            }
        }
    }
}

fn confirm_mismatch_reason(c: &RestoreConfirm, current_version: u64, exists_now: bool) -> String {
    if c.state_version != current_version && c.target_exists != exists_now {
        format!(
            "确认基于版本 {} 且目标文件{}，但当前版本为 {} 且目标文件{}",
            c.state_version,
            if c.target_exists {
                "存在"
            } else {
                "不存在"
            },
            current_version,
            if exists_now { "存在" } else { "不存在" }
        )
    } else if c.state_version != current_version {
        format!(
            "确认基于版本 {}，但当前状态版本已变为 {}（可能刚发生了保存/删除/还原/笔记等变更）",
            c.state_version, current_version
        )
    } else {
        format!(
            "确认时目标文件{}，但现在目标文件{}",
            if c.target_exists {
                "存在"
            } else {
                "不存在"
            },
            if exists_now { "存在" } else { "不存在" }
        )
    }
}

fn undo_restore_locked(
    inner: &mut Inner,
    key: &ProfileKey,
    bound_restore_point_id: i64,
    confirm: Option<&RestoreConfirm>,
) -> Result<RestoreOutcome, ServiceError> {
    validate_profile_key(key)?;
    let key = canonical_profile_key(inner, key);

    let stale = |msg: String| ServiceError::new(ErrorKind::UndoStale, msg);

    let record = match inner.vault.get_snapshot_record(bound_restore_point_id) {
        Ok(r) => r,
        Err(StorageError::NotFound(_)) => {
            return Err(stale(format!(
                "还原点已变化，请到回收站选择：绑定的还原点 #{bound_restore_point_id} 已不存在（可能已被替换或彻底删除），未执行任何还原"
            )))
        }
        Err(e) => return Err(map_storage(e, "撤销还原失败：读取绑定的还原点失败")),
    };
    if !same_profile_key(
        &ProfileKey::new(record.steam_id.clone(), record.filename.clone()),
        &key,
    ) || record.category != "pre_restore"
        || record.deleted
    {
        return Err(stale(format!(
            "还原点已变化，请到回收站选择：绑定的快照 #{bound_restore_point_id} 不是当前档案的活跃还原点，未执行任何还原"
        )));
    }
    let active = inner
        .vault
        .active_restore_point(&key.steam_id, &key.filename)
        .map_err(|e| map_storage(e, "撤销还原失败：读取当前活跃还原点失败"))?;
    match active {
        Some(rp) if rp.id == bound_restore_point_id => {}
        _ => {
            return Err(stale(format!(
                "还原点已变化，请到回收站选择：绑定的还原点 #{bound_restore_point_id} 已不是当前置顶还原点（可能已被新的还原替换或删除），未执行任何还原"
            )))
        }
    }

    // Bound id is still the active restore point: run the same restore machine
    // with it as the sole target.
    restore_locked(inner, &key, bound_restore_point_id, confirm)
}

/// Exported for tests/B2 sanity: whether a record is eligible as a restore
/// target (active non-deleted row; active restore point allowed).
pub fn is_restore_target(record: &SnapshotRecord) -> bool {
    !record.deleted
}

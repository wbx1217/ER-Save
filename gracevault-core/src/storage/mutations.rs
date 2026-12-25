//! Metadata mutations (star, note, soft delete/rescue) and physical deletion (purge, cleanup, prune).

use super::schema::{
    demote_duplicate_active_restore_points, LightRow, CREATE_UNIQUE_RP_INDEX_SQL,
};
use super::{
    commit_tx, commit_uncertain_error, probe_snapshot_landed, CleanupOutcome, CommitProbe,
    GcOutcome, PruneOutcome, PurgeOutcome, PurgeTombstone, Result, StorageError, Vault,
    NOTE_MAX_CHARS, PURGE_REASON_EXPIRED, PURGE_REASON_PRUNE, PURGE_REASON_USER, RETENTION_SECS,
    UNIQUE_RP_INDEX,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;

impl Vault {
    // ------------------------------------------------------------------
    // Metadata mutations (each refreshes the index backup best-effort)
    // ------------------------------------------------------------------

    pub fn toggle_star(&self, snapshot_id: i64) -> Result<bool> {
        let row: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT starred, category FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (cur, category) = row.ok_or(StorageError::NotFound(snapshot_id))?;
        // L-3 storage-level defence: restore points can never be starred (the service
        // validates this too). Deleted normal snapshots keep their legacy ability to
        // be starred/unstarred (G16 decision; the service rejects them at its layer).
        if category == "pre_restore" {
            return Err(StorageError::Conflict("还原点不能收藏".to_string()));
        }
        let next = if cur == 0 { 1 } else { 0 };
        self.conn.execute(
            "UPDATE snapshots SET starred = ?1 WHERE id = ?2",
            params![next, snapshot_id],
        )?;
        self.refresh_backup_best_effort();
        Ok(next != 0)
    }

    /// Set the user note. Trims whitespace, max 40 Unicode scalar values
    /// (`chars().count()`); empty is allowed and clears the note. Deleted rows are
    /// rejected. `title` is never touched.
    pub fn set_note(&self, snapshot_id: i64, note: &str) -> Result<()> {
        let trimmed = note.trim();
        let count = trimmed.chars().count();
        if count > NOTE_MAX_CHARS {
            return Err(StorageError::InvalidInput(format!(
                "备注最多 {NOTE_MAX_CHARS} 个字符（当前 {count} 个）"
            )));
        }
        let deleted: Option<i64> = self
            .conn
            .query_row(
                "SELECT deleted FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| r.get(0),
            )
            .optional()?;
        let deleted = deleted.ok_or(StorageError::NotFound(snapshot_id))?;
        if deleted != 0 {
            return Err(StorageError::Conflict(
                "已删除的快照不能修改备注".to_string(),
            ));
        }
        self.conn.execute(
            "UPDATE snapshots SET note = ?1 WHERE id = ?2",
            params![trimmed, snapshot_id],
        )?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Legacy: rename the snapshot title. Empty/whitespace-only is a no-op (old
    /// behaviour). Notes live in `note`, not `title`.
    pub fn rename_snapshot(&self, snapshot_id: i64, title: &str) -> Result<()> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let changed = self.conn.execute(
            "UPDATE snapshots SET title = ?1 WHERE id = ?2",
            params![trimmed, snapshot_id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(snapshot_id));
        }
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// User delete: move an active snapshot/restore point into the recycle bin
    /// (`deleted = 1, deleted_at = now`). Only rows with `deleted = 0` can be
    /// deleted; deleting an active restore point leaves the slot empty.
    pub fn soft_delete_snapshot(&self, snapshot_id: i64) -> Result<()> {
        let now = self.clock.now_secs();
        let changed = self.conn.execute(
            "UPDATE snapshots SET deleted = 1, deleted_at = ?2 WHERE id = ?1 AND deleted = 0",
            params![snapshot_id, now],
        )?;
        if changed == 0 {
            let exists: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Err(StorageError::Conflict(format!(
                    "快照 #{snapshot_id} 已在回收站中"
                )));
            }
            return Err(StorageError::NotFound(snapshot_id));
        }
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Undo a user delete of a **normal** snapshot: `deleted = 0, deleted_at = 0`.
    /// Callers handle restore points separately:
    /// [`Vault::promote_deleted_restore_point`] / [`Vault::rescue_deleted_restore_point_as_manual`].
    /// Idempotent when the row is already active.
    pub fn undelete_snapshot(&self, snapshot_id: i64) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT category, deleted FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (category, deleted) = row.ok_or(StorageError::NotFound(snapshot_id))?;
        if category == "pre_restore" {
            return Err(StorageError::Conflict(
                "还原点不能直接撤销删除；请使用 promote_deleted_restore_point 或 rescue_deleted_restore_point_as_manual".to_string(),
            ));
        }
        if deleted == 1 {
            tx.execute(
                "UPDATE snapshots SET deleted = 0, deleted_at = 0 WHERE id = ?1",
                params![snapshot_id],
            )?;
            tx.commit()?;
            self.refresh_backup_best_effort();
        }
        Ok(())
    }

    /// Legacy alias for [`Vault::undelete_snapshot`].
    pub fn undo_delete_snapshot(&self, snapshot_id: i64) -> Result<()> {
        self.undelete_snapshot(snapshot_id)
    }

    /// Restore a deleted restore point as a normal manual snapshot
    /// (`category = 'manual', deleted = 0, deleted_at = 0, seq_num = 0`).
    /// Works whether or not another active restore point exists.
    pub fn rescue_deleted_restore_point_as_manual(&self, snapshot_id: i64) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT category, deleted FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (category, deleted) = row.ok_or(StorageError::NotFound(snapshot_id))?;
        if category != "pre_restore" {
            return Err(StorageError::Conflict(format!(
                "快照 #{snapshot_id} 不是还原点，不能恢复为普通快照"
            )));
        }
        if deleted == 0 {
            return Err(StorageError::Conflict(format!(
                "还原点 #{snapshot_id} 当前是活跃还原点，无需恢复为普通快照"
            )));
        }
        tx.execute(
            "UPDATE snapshots SET category = 'manual', deleted = 0, deleted_at = 0, seq_num = 0 WHERE id = ?1",
            params![snapshot_id],
        )?;
        tx.commit()?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Restore a deleted restore point as the pinned active restore point. Only
    /// allowed when the profile has no active restore point; otherwise returns
    /// [`StorageError::Conflict`] (use `rescue_deleted_restore_point_as_manual`).
    pub fn promote_deleted_restore_point(&self, snapshot_id: i64) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let row: Option<(String, i64, String, String)> = tx
            .query_row(
                "SELECT category, deleted, steam_id, filename FROM snapshots WHERE id = ?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (category, deleted, steam_id, filename) =
            row.ok_or(StorageError::NotFound(snapshot_id))?;
        if category != "pre_restore" {
            return Err(StorageError::Conflict(format!(
                "快照 #{snapshot_id} 不是还原点，不能恢复为置顶还原点"
            )));
        }
        if deleted == 0 {
            return Err(StorageError::Conflict(format!(
                "还原点 #{snapshot_id} 当前已是活跃还原点"
            )));
        }
        let active_other: i64 = tx.query_row(
            "SELECT COUNT(*) FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND category = 'pre_restore' AND deleted = 0 AND id != ?3",
            params![steam_id, filename, snapshot_id],
            |r| r.get(0),
        )?;
        if active_other > 0 {
            return Err(StorageError::Conflict(format!(
                "档案 {steam_id}/{filename} 已有活跃还原点；请将还原点 #{snapshot_id} 恢复为普通快照"
            )));
        }
        tx.execute(
            "UPDATE snapshots SET deleted = 0, deleted_at = 0 WHERE id = ?1",
            params![snapshot_id],
        )?;
        tx.commit()?;
        self.refresh_backup_best_effort();
        Ok(())
    }

    /// Migration/repair helper: for one profile, keep the newest active restore
    /// point (`created_at DESC, id DESC`) and demote any other active restore
    /// points to the recycle bin at `now`. Returns demoted ids.
    pub fn ensure_unique_active_restore_point(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Vec<i64>> {
        let now = self.clock.now_secs();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let rows: Vec<(i64, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, created_at, filename FROM snapshots
                 WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
                   AND category = 'pre_restore' AND deleted = 0
                 ORDER BY created_at DESC, id DESC",
            )?;
            let mapped = stmt.query_map(params![steam_id, filename], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        let mut demoted = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (id, _created_at, row_filename) in rows {
            if seen.insert(row_filename.to_ascii_lowercase()) {
                continue;
            }
            tx.execute(
                "UPDATE snapshots SET deleted = 1, deleted_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            demoted.push(id);
        }
        tx.commit()?;
        if !demoted.is_empty() {
            self.refresh_backup_best_effort();
        }
        Ok(demoted)
    }

    /// Normalize **all** profiles: demote duplicate active restore points. Used by
    /// tests/recovery tooling; returns demoted ids.
    pub fn normalize_vault(&self) -> Result<Vec<i64>> {
        let now = self.clock.now_secs();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let demoted = demote_duplicate_active_restore_points(&tx, now)?;
        // Re-assert the unique invariant: if the partial unique index was lost
        // (tampering, old image), recreate it now that duplicates are demoted.
        let idx_exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            params![UNIQUE_RP_INDEX],
            |r| r.get(0),
        )?;
        if idx_exists == 0 {
            tx.execute_batch(CREATE_UNIQUE_RP_INDEX_SQL)?;
        }
        tx.commit()?;
        if !demoted.is_empty() {
            self.refresh_backup_best_effort();
        }
        Ok(demoted)
    }

    // ------------------------------------------------------------------
    // Physical deletion: purge / 30-day cleanup / auto prune
    // ------------------------------------------------------------------

    pub(super) fn get_light_row(&self, id: i64) -> Result<Option<LightRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, raw_hash, deleted, deleted_at, thumb_path FROM snapshots WHERE id = ?1",
                params![id],
                |r| {
                    Ok(LightRow {
                        id: r.get(0)?,
                        raw_hash: r.get(1)?,
                        deleted: r.get::<_, i64>(2)? != 0,
                        deleted_at: r.get(3)?,
                        thumb_path: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Physically remove rows: tombstone (fsync) first, then delete rows in one
    /// transaction, remove thumbnails, rewrite both index backups, GC blobs.
    /// Post-commit failures are reported through `warning` (and vault warnings);
    /// pre-commit failures (e.g. tombstone fsync) return `Err` and leave rows.
    pub(super) fn hard_delete_rows(&self, ids: &[i64], reason: &str) -> Result<PurgeOutcome> {
        let mut rows: Vec<LightRow> = Vec::new();
        for &id in ids {
            if let Some(r) = self.get_light_row(id)? {
                rows.push(r);
            }
        }
        if rows.is_empty() {
            return Ok(PurgeOutcome::default());
        }
        let ts = self.clock.now_secs();
        // 1. Durable tombstone ledger BEFORE any physical deletion.
        let entries: Vec<PurgeTombstone> = rows
            .iter()
            .map(|r| PurgeTombstone {
                id: r.id,
                raw_hash: r.raw_hash.clone(),
                ts,
                reason: reason.to_string(),
                deleted_at: Some(r.deleted_at),
            })
            .collect();
        self.append_tombstones(&entries)?;

        // 2. Delete the snapshot rows atomically.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for r in &rows {
            tx.execute("DELETE FROM snapshots WHERE id = ?1", params![r.id])?;
        }
        let mut commit_warning: Option<String> = None;
        if let Err(e) = commit_tx(tx) {
            // Commit ambiguity: probe every row. The DELETE is atomic, so any row
            // still present means it did not land; all absent means it landed
            // despite the error report → treat as success.
            let mut any_present = false;
            let mut probe_unknown = false;
            for r in &rows {
                match probe_snapshot_landed(&self.conn, r.id) {
                    CommitProbe::Landed => any_present = true,
                    CommitProbe::NotLanded => {}
                    CommitProbe::Unknown => probe_unknown = true,
                }
            }
            if probe_unknown {
                // Conservative: leave thumbnails/blobs/backups untouched. The
                // tombstone is already durable, so a landed delete stays dead and
                // an unlanded one is removed on the next open.
                return Err(commit_uncertain_error("彻底删除快照", &e));
            }
            if any_present {
                // Proven not landed (tombstone remains; next open applies it).
                return Err(e.into());
            }
            commit_warning = Some(format!("提交报告失败但删除已落盘，按成功处理：{e}"));
        }

        // 3. Best-effort thumbnail removal.
        let mut warnings: Vec<String> = Vec::new();
        if let Some(w) = commit_warning {
            warnings.push(w);
        }
        for r in &rows {
            if let Some(t) = &r.thumb_path {
                let path = self.thumbs_dir().join(t);
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => {
                        warnings.push(format!(
                            "无法删除缩略图 {}：{e}（下次启动会重试清理）",
                            path.display()
                        ));
                    }
                }
            }
        }

        // 4. Rewrite BOTH backup generations from the cleaned DB so neither can
        //    resurrect the purged rows. Failure is non-fatal: the tombstone ledger
        //    still filters them on recovery.
        if let Err(e) = self.rewrite_index_backups() {
            warnings.push(format!("索引备份重写失败（tombstone 仍会阻止复活）：{e}"));
        }

        // 5. GC blobs no longer referenced (shared blobs / keyframe bases kept).
        let gc = match self.gc_orphan_blobs() {
            Ok(g) => g,
            Err(e) => {
                warnings.push(format!("GC 无引用 blob 失败（下次启动会重试）：{e}"));
                GcOutcome::default()
            }
        };
        if let Some(w) = &gc.warning {
            warnings.push(w.clone());
        }

        for w in &warnings {
            self.record_warning(w);
        }
        Ok(PurgeOutcome {
            purged_ids: rows.iter().map(|r| r.id).collect(),
            blobs_removed: gc.blobs_removed,
            bytes_freed: gc.bytes_freed,
            warning: if warnings.is_empty() {
                None
            } else {
                Some(warnings.join("；"))
            },
        })
    }

    /// Permanently delete one snapshot that is already in the recycle bin
    /// (`deleted = 1`). Active rows are rejected with [`StorageError::Conflict`].
    /// Writes the tombstone + fsync before deleting the row/thumbnail/blob,
    /// rewrites both index backups, GCs unreferenced blobs. Never resurrects.
    pub fn purge_snapshot_permanently(&self, snapshot_id: i64) -> Result<PurgeOutcome> {
        let row = self
            .get_light_row(snapshot_id)?
            .ok_or(StorageError::NotFound(snapshot_id))?;
        if !row.deleted {
            return Err(StorageError::Conflict(format!(
                "快照 #{snapshot_id} 不在回收站中，只能彻底删除已删除项"
            )));
        }
        self.hard_delete_rows(&[snapshot_id], PURGE_REASON_USER)
    }

    /// 30-day cleanup: physically purge deleted rows with
    /// `now - deleted_at >= 30 * 86400` (UTC seconds). A row deleted at `T0` is
    /// kept at `T0 + 30d - 1s` and purged at `T0 + 30d`. Active restore points are
    /// never selected (only `deleted = 1` rows are).
    pub fn cleanup_expired_deleted(&self) -> Result<CleanupOutcome> {
        let now = self.clock.now_secs();
        let cutoff = now - RETENTION_SECS;
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM snapshots WHERE deleted = 1 AND deleted_at <= ?1 ORDER BY deleted_at ASC, id ASC",
            )?;
            let mapped = stmt.query_map(params![cutoff], |r| r.get::<_, i64>(0))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        if ids.is_empty() {
            return Ok(CleanupOutcome::default());
        }
        let out = self.hard_delete_rows(&ids, PURGE_REASON_EXPIRED)?;
        Ok(CleanupOutcome {
            purged_ids: out.purged_ids,
            blobs_removed: out.blobs_removed,
            bytes_freed: out.bytes_freed,
            warning: out.warning,
        })
    }

    /// Automatic `max_keep` pruning for one profile. Only active, unstarred rows
    /// in categories `auto` / `launch` / `exit` are candidates; keep the newest
    /// `max_keep` (`created_at DESC, id DESC`) and **hard-delete** the rest:
    /// they never enter the recycle bin, are tombstoned, both backups rewritten,
    /// blobs GC'd. Manual / starred / restore points / already-deleted rows are
    /// never touched.
    pub fn prune_auto_snapshots(
        &self,
        steam_id: &str,
        filename: &str,
        max_keep: u32,
    ) -> Result<PruneOutcome> {
        let candidates: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM snapshots
                 WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
                   AND deleted = 0 AND starred = 0
                   AND category IN ('auto', 'launch', 'exit')
                 ORDER BY created_at DESC, id DESC",
            )?;
            let mapped = stmt.query_map(params![steam_id, filename], |r| r.get::<_, i64>(0))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        let keep = max_keep as usize;
        let total = candidates.len();
        let remove_ids: Vec<i64> = candidates.into_iter().skip(keep).collect();
        if remove_ids.is_empty() {
            return Ok(PruneOutcome {
                removed_ids: Vec::new(),
                kept: total as u64,
                blobs_removed: 0,
                bytes_freed: 0,
                warning: None,
            });
        }
        let removed_estimate = remove_ids.len();
        let out = self.hard_delete_rows(&remove_ids, PURGE_REASON_PRUNE)?;
        Ok(PruneOutcome {
            removed_ids: out.purged_ids,
            kept: total.saturating_sub(removed_estimate) as u64,
            blobs_removed: out.blobs_removed,
            bytes_freed: out.bytes_freed,
            warning: out.warning,
        })
    }

}

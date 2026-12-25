//! Transactional snapshot creation and reading (keyframes, deltas, profiles).

use super::blobs::{
    atomic_write, atomic_write_preserving_readonly, compress_delta, compress_keyframe,
    decompress_delta, decompress_keyframe,
};
use super::schema::{next_seq_tx, row_to_record, SNAPSHOT_COLS};
use super::{
    commit_tx, commit_uncertain_error, probe_snapshot_landed, CommitProbe, KnownProfile, Result,
    SaveMetadata, SnapshotRecord, StorageError, Vault, WriteReport, BLOB_COUNTER,
    KEYFRAME_INTERVAL, MAX_DELTA_BYTES, MAX_KEYFRAME_RAW_BYTES, RESTORE_POINT_TITLE,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

impl Vault {
    // ------------------------------------------------------------------
    // Snapshot creation (transactional; blob first, then rows, then commit)
    // ------------------------------------------------------------------

    pub(super) fn new_blob_id(&self, raw_hash: &str) -> String {
        let prefix = &raw_hash[..raw_hash.len().min(16)];
        format!(
            "{prefix}_{}_{}",
            self.clock.now_nanos(),
            BLOB_COUNTER.fetch_add(1, Ordering::SeqCst)
        )
    }

    /// Decide whether `raw_bytes` can reuse an existing blob, become a delta off
    /// the latest keyframe, or needs a fresh keyframe; write the blob file and
    /// insert the `blobs` row inside `tx`. On error, any blob file created here is
    /// removed before returning.
    pub(super) fn store_blob_tx(
        &self,
        tx: &Transaction<'_>,
        steam_id: &str,
        filename: &str,
        raw_bytes: &[u8],
        raw_hash: &str,
    ) -> Result<(String, u64, Option<PathBuf>)> {
        // 1. Content-addressed reuse: any blob row with the same raw hash whose
        //    file is actually present on disk.
        let candidates: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT blob_id, stored_size FROM blobs WHERE raw_hash = ?1
                 ORDER BY is_keyframe DESC, stored_size ASC",
            )?;
            let mapped = stmt.query_map(params![raw_hash], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            out
        };
        for (bid, sz) in candidates {
            if self.blobs_dir().join(format!("{bid}.zst")).is_file() {
                return Ok((bid, sz.max(0) as u64, None));
            }
        }

        // 2. Try a delta against the latest keyframe blob of this profile (deleted
        //    rows included: their blobs are still alive until GC).
        let latest_kf: Option<(String, i64)> = tx
            .query_row(
                "SELECT b.blob_id, b.raw_size
                 FROM snapshots s JOIN blobs b ON s.blob_id = b.blob_id
                 WHERE s.steam_id = ?1 AND s.filename = ?2 COLLATE NOCASE AND b.is_keyframe = 1
                 ORDER BY s.created_at DESC, s.id DESC LIMIT 1",
                params![steam_id, filename],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let mut stored_as_delta: Option<(String, Vec<u8>)> = None;
        if let Some((kf_id, kf_raw_size)) = latest_kf {
            let delta_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM blobs WHERE base_blob_id = ?1",
                params![kf_id],
                |r| r.get(0),
            )?;
            if delta_count < KEYFRAME_INTERVAL {
                let kf_path = self.blobs_dir().join(format!("{kf_id}.zst"));
                if let (Ok(kf_compressed), Ok(kf_size)) = (
                    fs::read(&kf_path),
                    usize::try_from(kf_raw_size).map_err(|_| ()),
                ) {
                    if kf_size <= MAX_KEYFRAME_RAW_BYTES {
                        if let Ok(kf_raw) = decompress_keyframe(&kf_compressed, kf_size) {
                            if let Ok(delta_bytes) = compress_delta(&kf_raw, raw_bytes) {
                                if delta_bytes.len() <= MAX_DELTA_BYTES {
                                    stored_as_delta = Some((kf_id, delta_bytes));
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Materialize the blob file under a unique blob id.
        let new_blob_id = self.new_blob_id(raw_hash);
        let blob_path = self.blobs_dir().join(format!("{new_blob_id}.zst"));
        let (data, is_keyframe, base_id): (Vec<u8>, i64, Option<String>) = match stored_as_delta {
            Some((kf_id, delta)) => (delta, 0, Some(kf_id)),
            None => (compress_keyframe(raw_bytes)?, 1, None),
        };
        let stored_size = data.len() as u64;
        atomic_write(&blob_path, &data)?;
        let insert = (|| -> Result<()> {
            tx.execute(
                "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    new_blob_id,
                    is_keyframe,
                    raw_bytes.len() as i64,
                    stored_size as i64,
                    raw_hash,
                    base_id
                ],
            )?;
            Ok(())
        })();
        if let Err(e) = insert {
            let _ = fs::remove_file(&blob_path);
            return Err(e);
        }
        Ok((new_blob_id, stored_size, Some(blob_path)))
    }

    /// Insert the `snapshots` row (+ best-effort thumbnail) inside `tx`. Returns
    /// the record and every file created (blob/thumbnail) so the caller can clean
    /// them up if the commit fails. Errors before returning clean up internally.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_snapshot_tx(
        &self,
        tx: &Transaction<'_>,
        steam_id: &str,
        filename: &str,
        title: &str,
        category: &str,
        starred: bool,
        raw_bytes: &[u8],
        raw_hash: &str,
        meta: &SaveMetadata,
        thumb_jpeg: Option<&[u8]>,
        created_at: i64,
    ) -> Result<(SnapshotRecord, Vec<PathBuf>)> {
        let (blob_id, stored_size, blob_file) =
            match self.store_blob_tx(tx, steam_id, filename, raw_bytes, raw_hash) {
                Ok(v) => v,
                Err(e) => return Err(e),
            };
        let mut created: Vec<PathBuf> = Vec::new();
        if let Some(p) = blob_file {
            created.push(p);
        }
        let cleanup = |created: &Vec<PathBuf>| {
            for f in created {
                let _ = fs::remove_file(f);
            }
        };
        let seq_num: i64 = if category == "pre_restore" {
            0
        } else {
            match next_seq_tx(tx, steam_id, filename) {
                Ok(n) => n,
                Err(e) => {
                    cleanup(&created);
                    return Err(e);
                }
            }
        };
        let insert = tx.execute(
            "INSERT INTO snapshots(
                seq_num, steam_id, filename, title, category, starred, created_at,
                raw_size, stored_size, raw_hash, blob_id, char_name, char_level, playtime_secs,
                location_name, location_aliases, thumb_path, thumb_size, deleted, deleted_at, note
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, NULL, 0, 0, 0, '')",
            params![
                seq_num,
                steam_id,
                filename,
                title,
                category,
                if starred { 1 } else { 0 },
                created_at,
                raw_bytes.len() as i64,
                stored_size as i64,
                raw_hash,
                blob_id,
                meta.char_name,
                meta.char_level,
                meta.playtime_secs,
                meta.location_name,
                meta.location_aliases,
            ],
        );
        if let Err(e) = insert {
            cleanup(&created);
            return Err(e.into());
        }
        let id = tx.last_insert_rowid();

        let mut has_thumb = false;
        if let Some(jpeg) = thumb_jpeg {
            let thumb_rel = format!("{id}.jpg");
            let thumb_full = self.thumbs_dir().join(&thumb_rel);
            match atomic_write(&thumb_full, jpeg) {
                Ok(()) => {
                    created.push(thumb_full);
                    if let Err(e) = tx.execute(
                        "UPDATE snapshots SET thumb_path = ?1, thumb_size = ?2 WHERE id = ?3",
                        params![thumb_rel, jpeg.len() as i64, id],
                    ) {
                        cleanup(&created);
                        return Err(e.into());
                    }
                    has_thumb = true;
                }
                Err(e) => {
                    // A thumbnail failure never fails the snapshot itself.
                    self.record_warning(&format!("快照 #{id} 缩略图写入失败：{e}"));
                }
            }
        }

        let record = SnapshotRecord {
            id,
            seq_num,
            steam_id: steam_id.to_string(),
            filename: filename.to_string(),
            title: title.to_string(),
            category: category.to_string(),
            starred,
            created_at,
            raw_size: raw_bytes.len() as u64,
            stored_size,
            raw_hash: raw_hash.to_string(),
            char_name: meta.char_name.clone(),
            char_level: meta.char_level,
            playtime_secs: meta.playtime_secs,
            location_name: meta.location_name.clone(),
            location_aliases: meta.location_aliases.clone(),
            has_thumb,
            note: String::new(),
            deleted: false,
            deleted_at: 0,
        };
        Ok((record, created))
    }

    /// Create a new snapshot (manual / auto / launch / exit) using the Zstd
    /// refPrefix LDM depth-1 engine.
    ///
    /// - Runs inside one `BEGIN IMMEDIATE` transaction (blob row + counter +
    ///   snapshot row + thumbnail); any failure cleans up created files.
    /// - Returns `Ok(None)` if `skip_if_unchanged` is true and the content hash
    ///   matches the latest active non-`pre_restore` snapshot.
    /// - Never prunes (`max_keep` is applied by the service via
    ///   [`Vault::prune_auto_snapshots`]) and never touches restore points.
    /// - `category == "pre_restore"` is rejected: use [`Vault::create_restore_point`].
    #[allow(clippy::too_many_arguments)]
    pub fn create_snapshot(
        &self,
        steam_id: &str,
        filename: &str,
        title: &str,
        category: &str,
        starred: bool,
        raw_bytes: &[u8],
        meta: &SaveMetadata,
        thumb_jpeg: Option<&[u8]>,
        skip_if_unchanged: bool,
    ) -> Result<Option<SnapshotRecord>> {
        if !matches!(category, "manual" | "auto" | "launch" | "exit") {
            return Err(StorageError::InvalidInput(format!(
                "create_snapshot 不支持类别 '{category}'；还原点请使用 create_restore_point"
            )));
        }
        let raw_hash = blake3::hash(raw_bytes).to_hex().to_string();
        let created_at = self.clock.now_secs();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if skip_if_unchanged {
            let prev: Option<String> = tx
                .query_row(
                    "SELECT raw_hash FROM snapshots
                     WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
                       AND deleted = 0 AND category != 'pre_restore'
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                    params![steam_id, filename],
                    |r| r.get(0),
                )
                .optional()?;
            if prev.as_deref() == Some(raw_hash.as_str()) {
                return Ok(None);
            }
        }
        let (record, files) = match self.insert_snapshot_tx(
            &tx, steam_id, filename, title, category, starred, raw_bytes, &raw_hash, meta,
            thumb_jpeg, created_at,
        ) {
            Ok(v) => v,
            Err(e) => {
                // tx drops => rollback; files were already cleaned by the helper.
                return Err(e);
            }
        };
        match commit_tx(tx) {
            Ok(()) => {}
            Err(e) => {
                // Commit ambiguity: probe whether the row actually landed.
                match probe_snapshot_landed(&self.conn, record.id) {
                    CommitProbe::Landed => {
                        // The commit landed despite reporting an error: report
                        // success so the caller never claims "not created".
                        self.record_warning(&format!(
                            "提交报告失败但快照 #{} 已落盘，按成功处理：{e}",
                            record.id
                        ));
                        self.refresh_backup_best_effort();
                        return Ok(Some(record));
                    }
                    CommitProbe::NotLanded => {
                        // Proven not landed: remove the freshly written files.
                        for f in &files {
                            let _ = fs::remove_file(f);
                        }
                        return Err(e.into());
                    }
                    CommitProbe::Unknown => {
                        // Probe itself failed: keep the files (an orphan is harmless
                        // and swept at startup; deleting a landed row's blob is not)
                        // and return a distinguishable "outcome uncertain" error.
                        return Err(commit_uncertain_error("创建快照", &e));
                    }
                }
            }
        }
        self.refresh_backup_best_effort();
        Ok(Some(record))
    }

    /// Create a new active restore point ("还原前自动保护").
    ///
    /// Semantics:
    /// - Always creates a row (never skipped on identical content), no thumbnail,
    ///   `title = "还原前自动保护"`, `category = "pre_restore"`, `seq_num = 0`.
    /// - In **one** `BEGIN IMMEDIATE` transaction: first demote every currently
    ///   active `pre_restore` of this identity (`deleted = 1, deleted_at = now`),
    ///   then insert the new active one. A failed insert rolls the demotion back.
    /// - `synchronous = FULL` + WAL keeps the committed restore point durable
    ///   before the service renames the save file.
    pub fn create_restore_point(
        &self,
        steam_id: &str,
        filename: &str,
        raw_bytes: &[u8],
        meta: &SaveMetadata,
    ) -> Result<SnapshotRecord> {
        let raw_hash = blake3::hash(raw_bytes).to_hex().to_string();
        let now = self.clock.now_secs();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // 1. Demote old active restore point(s) FIRST so the partial unique index
        //    never sees two active restore points at once.
        tx.execute(
            "UPDATE snapshots SET deleted = 1, deleted_at = ?3
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND category = 'pre_restore' AND deleted = 0",
            params![steam_id, filename, now],
        )?;
        // 2. Insert the new active restore point.
        let (record, files) = match self.insert_snapshot_tx(
            &tx,
            steam_id,
            filename,
            RESTORE_POINT_TITLE,
            "pre_restore",
            false,
            raw_bytes,
            &raw_hash,
            meta,
            None,
            now,
        ) {
            Ok(v) => v,
            Err(e) => {
                // tx drops => rollback restores the old active restore point.
                return Err(e);
            }
        };
        match commit_tx(tx) {
            Ok(()) => {}
            Err(e) => {
                // Commit ambiguity: the restore point (and the demotion of the old
                // one) are in the same transaction, so probe whether the new row
                // actually landed.
                match probe_snapshot_landed(&self.conn, record.id) {
                    CommitProbe::Landed => {
                        self.record_warning(&format!(
                            "提交报告失败但还原点 #{} 已落盘，按成功处理：{e}",
                            record.id
                        ));
                        self.refresh_backup_best_effort();
                        return Ok(record);
                    }
                    CommitProbe::NotLanded => {
                        for f in &files {
                            let _ = fs::remove_file(f);
                        }
                        return Err(e.into());
                    }
                    CommitProbe::Unknown => {
                        return Err(commit_uncertain_error("创建还原点", &e));
                    }
                }
            }
        }
        self.refresh_backup_best_effort();
        Ok(record)
    }

    // ------------------------------------------------------------------
    // Reading snapshots
    // ------------------------------------------------------------------

    /// Reconstruct full original save bytes for `snapshot_id` and verify a 100%
    /// BLAKE3 match. Deleted rows are readable on purpose: restoring the current
    /// active restore point demotes it in the transaction, but the service reads
    /// and validates its bytes before the transaction.
    pub fn read_snapshot_bytes(&self, snapshot_id: i64) -> Result<(String, String, Vec<u8>)> {
        let row: Option<(String, String, String, i64, String, i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT s.steam_id, s.filename, s.raw_hash, b.raw_size, b.blob_id, b.is_keyframe, b.base_blob_id
                 FROM snapshots s
                 JOIN blobs b ON s.blob_id = b.blob_id
                 WHERE s.id = ?1",
                params![snapshot_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;

        let (steam_id, filename, expected_hash, raw_size, blob_id, is_kf, base_blob_id) =
            row.ok_or(StorageError::NotFound(snapshot_id))?;
        if raw_size < 0 {
            return Err(StorageError::BlobMissing {
                snapshot_id,
                blob_id,
            });
        }
        let raw_size = raw_size as usize;

        let blob_path = self.blobs_dir().join(format!("{blob_id}.zst"));
        let blob_data = match fs::read(&blob_path) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(StorageError::BlobMissing {
                    snapshot_id,
                    blob_id,
                });
            }
            Err(e) => return Err(e.into()),
        };
        let reconstructed = if is_kf == 1 {
            decompress_keyframe(&blob_data, raw_size)?
        } else {
            let base_id = base_blob_id
                .ok_or_else(|| StorageError::Zstd("Delta blob missing base_blob_id".to_string()))?;
            let base_raw_size: i64 = self
                .conn
                .query_row(
                    "SELECT raw_size FROM blobs WHERE blob_id = ?1",
                    params![base_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| StorageError::BlobMissing {
                    snapshot_id,
                    blob_id: base_id.clone(),
                })?;
            if base_raw_size < 0 || (base_raw_size as usize) > MAX_KEYFRAME_RAW_BYTES {
                return Err(StorageError::Zstd(
                    "Delta base raw_size out of range".to_string(),
                ));
            }
            let base_path = self.blobs_dir().join(format!("{base_id}.zst"));
            let base_compressed = match fs::read(&base_path) {
                Ok(d) => d,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Err(StorageError::BlobMissing {
                        snapshot_id,
                        blob_id: base_id,
                    });
                }
                Err(e) => return Err(e.into()),
            };
            let base_raw = decompress_keyframe(&base_compressed, base_raw_size as usize)?;
            decompress_delta(&base_raw, &blob_data, raw_size)?
        };

        let actual_hash = blake3::hash(&reconstructed).to_hex().to_string();
        if actual_hash != expected_hash {
            return Err(StorageError::IntegrityMismatch {
                expected: expected_hash,
                actual: actual_hash,
            });
        }

        Ok((steam_id, filename, reconstructed))
    }

    /// Legacy helper: verify filename isolation + BLAKE3 and atomically write the
    /// snapshot bytes to `target_path` preserving read-only. It does **not**
    /// create or demote restore points (the service orchestrates the Batch 1
    /// restore state machine itself).
    pub fn restore_snapshot(&self, snapshot_id: i64, target_path: &Path) -> Result<WriteReport> {
        let (_steam_id, expected_filename, bytes) = self.read_snapshot_bytes(snapshot_id)?;
        let actual_name = target_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !actual_name.eq_ignore_ascii_case(&expected_filename) {
            return Err(StorageError::FilenameMismatch {
                expected: expected_filename,
                actual: actual_name.to_string(),
            });
        }
        atomic_write_preserving_readonly(target_path, &bytes)
    }

    /// Every distinct save identity present in the vault — including identities
    /// that only have deleted rows or restore points, and identities whose file is
    /// gone from disk. Case-insensitive dedup; representative filename is the
    /// lexicographically smallest stored spelling.
    pub fn list_known_profiles(&self) -> Result<Vec<KnownProfile>> {
        let mut stmt = self
            .conn
            .prepare("SELECT steam_id, filename FROM snapshots ORDER BY steam_id, filename, id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut by_key: HashMap<(String, String), String> = HashMap::new();
        for row in rows {
            let (steam_id, filename) = row?;
            let key = (steam_id, filename.to_ascii_lowercase());
            by_key.entry(key).or_insert(filename);
        }
        let mut entries: Vec<((String, String), String)> = by_key.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries
            .into_iter()
            .map(|((steam_id, _lower), filename)| KnownProfile { steam_id, filename })
            .collect())
    }

    pub fn get_snapshot_record(&self, snapshot_id: i64) -> Result<SnapshotRecord> {
        let sql = format!("SELECT {SNAPSHOT_COLS} FROM snapshots WHERE id = ?1");
        let rec = self
            .conn
            .query_row(&sql, params![snapshot_id], row_to_record)
            .optional()?
            .ok_or(StorageError::NotFound(snapshot_id))?;
        Ok(rec)
    }

    pub(super) fn query_records(
        &self,
        sql: &str,
        steam_id: &str,
        filename: &str,
    ) -> Result<Vec<SnapshotRecord>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![steam_id, filename], row_to_record)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Active, non-deleted, non-`pre_restore` snapshots of a profile, newest first.
    /// Filename identity is case-insensitive (matches the restore-point index).
    pub fn list_snapshots(&self, steam_id: &str, filename: &str) -> Result<Vec<SnapshotRecord>> {
        let sql = format!(
            "SELECT {SNAPSHOT_COLS} FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND deleted = 0 AND category != 'pre_restore'
             ORDER BY created_at DESC, id DESC"
        );
        self.query_records(&sql, steam_id, filename)
    }

    /// Active restore point(s) of a profile (normally 0 or 1; newest by
    /// `created_at DESC, id DESC` if a damaged index ever held duplicates).
    pub fn list_restore_points(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Vec<SnapshotRecord>> {
        let sql = format!(
            "SELECT {SNAPSHOT_COLS} FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND deleted = 0 AND category = 'pre_restore'
             ORDER BY created_at DESC, id DESC LIMIT 1"
        );
        self.query_records(&sql, steam_id, filename)
    }

    /// Convenience: the (at most one) active restore point of a profile.
    pub fn active_restore_point(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Option<SnapshotRecord>> {
        Ok(self
            .list_restore_points(steam_id, filename)?
            .into_iter()
            .next())
    }

    /// Every deleted row of a profile (user-deleted snapshots, deleted restore
    /// points, demoted old restore points), ordered by `deleted_at DESC, id DESC`.
    pub fn list_deleted_snapshots(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Vec<SnapshotRecord>> {
        let sql = format!(
            "SELECT {SNAPSHOT_COLS} FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE AND deleted = 1
             ORDER BY deleted_at DESC, id DESC"
        );
        self.query_records(&sql, steam_id, filename)
    }

    /// All rows of a profile, including deleted rows and restore points.
    pub fn list_all_snapshots(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Vec<SnapshotRecord>> {
        let sql = format!(
            "SELECT {SNAPSHOT_COLS} FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
             ORDER BY created_at DESC, id DESC"
        );
        self.query_records(&sql, steam_id, filename)
    }

    /// Latest `created_at` (UTC seconds) among active non-`pre_restore`
    /// automatic snapshots (`auto` / `launch` / `exit`) for a profile.
    pub fn latest_auto_created_at(
        &self,
        steam_id: &str,
        filename: &str,
    ) -> Result<Option<i64>> {
        let ts = self.conn.query_row(
            "SELECT MAX(created_at) FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND deleted = 0 AND category IN ('auto', 'launch', 'exit')",
            params![steam_id, filename],
            |row| row.get::<_, Option<i64>>(0),
        )?;
        Ok(ts)
    }

    /// Returns the BLAKE3 hash of the latest active non-`pre_restore` snapshot.
    pub fn latest_hash(&self, steam_id: &str, filename: &str) -> Result<Option<String>> {
        let hash = self
            .conn
            .query_row(
                "SELECT raw_hash FROM snapshots
                 WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
                   AND deleted = 0 AND category != 'pre_restore'
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                params![steam_id, filename],
                |row| row.get(0),
            )
            .optional()?;
        Ok(hash)
    }

}

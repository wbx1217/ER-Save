//! Vault opening, corruption detection, rolling index backups, warnings, and tombstone ledger.

use super::schema::{
    meta_get_conn, meta_set_conn, migrate_and_prepare, sync_file, table_exists, unique_path_in_dir,
    vacuum_pre_migration_backup,
};
use super::{
    OpenMode, PurgeTombstone, Result, StorageError, Vault, BUSY_TIMEOUT_MS, INDEX_BACKUP,
    INDEX_BACKUP_PREV, INDEX_BACKUP_TMP, META_ORPHAN_BLOBS_PRESERVED, META_SNAPSHOT_ID_FLOOR,
    SCHEMA_VERSION, TOMBSTONE_FILE,
};
use crate::clock::{Clock, SystemClock};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) fn is_corruption_sql_error(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(err, _)
            if matches!(
                err.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            )
    )
}

/// Probe that the catalogue can actually be written before doing anything else.
/// A read-only `index.db` (file attribute / ACL / read-only media) must surface
/// as a permission error and must never be mistaken for corruption or silently
/// opened read-only. The probe table is created inside a savepoint and rolled
/// back immediately, so it leaves no trace.
pub(super) fn ensure_writable(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "SAVEPOINT gv_write_probe;
         CREATE TABLE IF NOT EXISTS _gv_write_probe (x INTEGER);
         ROLLBACK TO gv_write_probe;
         RELEASE gv_write_probe;",
    )?;
    Ok(())
}

/// Any non-temp `.zst` payload in `blobs/` (i.e. data that would be lost if a
/// missing/empty catalogue were treated as a fresh vault and GC'd).
pub(super) fn has_zst_blob_files(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root.join("blobs")) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_string();
        e.path().is_file() && !name.contains(".gvtmp") && name.ends_with(".zst")
    })
}

pub(super) fn tombstone_file_nonempty(root: &Path) -> bool {
    fs::metadata(root.join(TOMBSTONE_FILE))
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

pub(super) fn backup_files_present(root: &Path) -> bool {
    [INDEX_BACKUP, INDEX_BACKUP_PREV]
        .iter()
        .any(|name| root.join(name).exists())
}

pub(super) fn probe_read_only_conn(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(300));
    Some(conn)
}

/// Read-only probe of a backup image. `Some(row_count)` = readable GraceVault
/// catalogue; `Some(i64::MAX)` = a *newer* schema (it must still be tried so
/// `open_internal` can reject it with `UnsupportedSchema` — never downgraded);
/// `None` = damaged/unreadable or no `snapshots` table (do not open it as an
/// empty catalogue: that would let GC delete blob/tombstone evidence).
pub(super) fn probe_backup_row_count(path: &Path) -> Option<i64> {
    let conn = probe_read_only_conn(path)?;
    let uv: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .ok()?;
    if uv > SCHEMA_VERSION {
        return Some(i64::MAX);
    }
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'snapshots'",
            [],
            |r| r.get(0),
        )
        .ok()?;
    if has_table == 0 {
        return None;
    }
    conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .ok()
}

/// Read `user_version` straight from the SQLite header (bytes 60..64, big-endian)
/// without opening a connection. Used to reject a newer schema *before* SQLite
/// creates `-wal`/`-shm` sidecars or touches anything on a read-write open.
/// Returns `None` for a missing/short/non-SQLite file (let normal classification run).
pub(super) fn raw_header_user_version(db: &Path) -> Option<i64> {
    let mut f = fs::File::open(db).ok()?;
    let mut header = [0u8; 100];
    f.read_exact(&mut header).ok()?;
    if &header[0..16] != b"SQLite format 3\0" {
        return None;
    }
    Some(i64::from(i32::from_be_bytes([
        header[60], header[61], header[62], header[63],
    ])))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexProbe {
    /// `index.db` is missing or 0 bytes.
    Missing,
    /// Readable SQLite with `user_version <= SCHEMA_VERSION` but no snapshot rows
    /// (table missing or empty) — could be a fresh vault or a wiped catalogue.
    ValidEmpty,
    HasRows,
    /// Could not determine read-only (busy / permission / WAL-sidecar / corrupt):
    /// let the normal open path classify it (BUSY is reported, corruption recovers).
    Unknown,
}

pub(super) fn probe_index_file(db: &Path) -> IndexProbe {
    match fs::metadata(db) {
        Ok(m) if m.len() > 0 => {}
        Ok(_) => return IndexProbe::Missing,
        Err(e) if e.kind() == ErrorKind::NotFound => return IndexProbe::Missing,
        Err(_) => return IndexProbe::Unknown,
    }
    // Never open (even read-only: SQLite may create -shm/-wal sidecars for a WAL
    // database) a catalogue whose header says it belongs to a newer schema; let
    // `open_internal` reject it with UnsupportedSchema without touching anything.
    if let Some(v) = raw_header_user_version(db) {
        if v > SCHEMA_VERSION {
            return IndexProbe::Unknown;
        }
    }
    let Some(conn) = probe_read_only_conn(db) else {
        return IndexProbe::Unknown;
    };
    let Ok(uv) = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) else {
        return IndexProbe::Unknown;
    };
    // A newer schema is rejected by `open_internal` itself (UnsupportedSchema);
    // do not let detection route around that.
    if uv > SCHEMA_VERSION {
        return IndexProbe::Unknown;
    }
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'snapshots'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return IndexProbe::ValidEmpty;
    }
    match conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get::<_, i64>(0)) {
        Ok(0) => IndexProbe::ValidEmpty,
        Ok(_) => IndexProbe::HasRows,
        Err(_) => IndexProbe::Unknown,
    }
}

/// R1: decide whether `open_recovering` must try backups *before* any normal open
/// (and before any GC/orphan sweep could delete `blobs/`).
pub(super) fn detect_index_needs_recovery(root: &Path) -> Option<String> {
    let db = root.join("index.db");
    match probe_index_file(&db) {
        IndexProbe::Missing => {
            let evidence = backup_files_present(root)
                || has_zst_blob_files(root)
                || tombstone_file_nonempty(root);
            if !evidence {
                return None; // legitimately fresh vault
            }
            let why = match fs::metadata(&db) {
                Ok(m) if m.len() == 0 => "index.db 为 0 字节",
                _ => "index.db 缺失",
            };
            Some(why.to_string())
        }
        IndexProbe::ValidEmpty => {
            // M-1: only actual *recoverable rows* in a rolling backup justify the
            // index-corruption recovery path. A healthy empty catalogue with a stray
            // `.zst` (crash between writing the blob and committing the snapshot, or
            // an orphan left by a failed GC) is NOT corruption: leave it to the
            // normal open's orphan sweep — never quarantine the healthy index, never
            // rename the legitimate empty backup, never write the preserve marker.
            let backup_rows = [INDEX_BACKUP, INDEX_BACKUP_PREV].iter().any(|name| {
                let p = root.join(name);
                p.exists() && probe_backup_row_count(&p).map(|n| n > 0).unwrap_or(false)
            });
            if !backup_rows {
                return None; // legitimately empty vault
            }
            Some("索引数据库无快照记录但备份中仍有可恢复记录".to_string())
        }
        IndexProbe::HasRows | IndexProbe::Unknown => None,
    }
}


impl Vault {
    // ------------------------------------------------------------------
    // Opening / recovery
    // ------------------------------------------------------------------

    /// Open (or create) a vault using the real system clock.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_clock(root, Arc::new(SystemClock))
    }

    /// Open (or create) a vault with an injected [`Clock`].
    pub fn open_with_clock(root: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self> {
        Self::open_internal(root.as_ref(), clock, OpenMode::Normal)
    }

    /// Open, falling back to `index.db.bak` / `index.db.bak.1` only when the
    /// catalogue is truly corrupt. Returns an optional user-facing warning.
    pub fn open_recovering(root: impl AsRef<Path>) -> Result<(Self, Option<String>)> {
        Self::open_recovering_with_clock(root, Arc::new(SystemClock))
    }

    /// `open_recovering` with an injected clock (quarantine names / T0).
    pub fn open_recovering_with_clock(
        root: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
    ) -> Result<(Self, Option<String>)> {
        let root = root.as_ref().to_path_buf();
        // R1: a missing / 0-byte / wiped-snapshot catalogue with surviving backups
        // or payloads must never be opened as a "fresh" vault — the startup orphan
        // sweep + GC would delete the only surviving blobs. Try backups first.
        if let Some(reason) = detect_index_needs_recovery(&root) {
            return Self::recover_broken_index(root, clock, reason);
        }
        match Self::open_internal(&root, clock.clone(), OpenMode::Normal) {
            Ok(v) => {
                // Defensive normalization: a healthy-looking DB could still have
                // lost its unique index / gained duplicate active restore points
                // through external tampering. Demote duplicates before returning.
                match v.normalize_vault() {
                    Ok(demoted) if !demoted.is_empty() => {
                        v.record_warning(&format!(
                            "归一化：降级 {} 个重复的活跃还原点",
                            demoted.len()
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => v.record_warning(&format!("归一化活跃还原点失败：{e}")),
                }
                // Bootstrap the rolling backup on a fresh vault so the first snapshot
                // already has a fallback.
                if !root.join(INDEX_BACKUP).exists() {
                    if let Err(e) = v.backup_index() {
                        v.record_warning(&format!("初始化索引备份失败：{e}"));
                    }
                }
                Ok((v, None))
            }
            Err(e) if e.is_corruption() => Self::recover_broken_index(root, clock, e.to_string()),
            // BUSY / LOCKED / permission / IO errors: report unchanged, do not rename
            // or quarantine a healthy (just unreadable) index.
            Err(e) => Err(e),
        }
    }

    pub(super) fn open_internal(root: &Path, clock: Arc<dyn Clock>, mode: OpenMode) -> Result<Self> {
        let mut preserve_orphans = mode == OpenMode::EmptyRebuild;
        fs::create_dir_all(root)?;
        fs::create_dir_all(root.join("blobs"))?;
        fs::create_dir_all(root.join("thumbs"))?;
        let db_path = root.join("index.db");
        let db_existed = db_path.exists();
        let db_len = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);

        // R1 (defence in depth for plain `open`): never create a fresh catalogue
        // over surviving backups / blob payloads / tombstones. `open_recovering`
        // routes these cases to backup recovery / a preserved empty rebuild instead.
        if mode == OpenMode::Normal && (!db_existed || db_len == 0) {
            let evidence = backup_files_present(root)
                || has_zst_blob_files(root)
                || tombstone_file_nonempty(root);
            if evidence {
                return Err(StorageError::CorruptIndex(format!(
                    "index.db {}，但 vault 中仍有备份或存档数据；拒绝当空库打开（请通过 open_recovering 恢复）",
                    if !db_existed { "缺失" } else { "为空" }
                )));
            }
        }

        // R4 (zero side effects): inspect the SQLite header before opening any
        // connection, so a newer-schema catalogue is rejected without even creating
        // -wal/-shm sidecars. The PRAGMA check below is a second belt.
        if let Some(v) = raw_header_user_version(&db_path) {
            if v > SCHEMA_VERSION {
                return Err(StorageError::UnsupportedSchema {
                    found: v,
                    supported: SCHEMA_VERSION,
                });
            }
        }

        let conn = Connection::open(&db_path)?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;

        // R4: read user_version *first* (read-only). A catalogue written by a newer
        // build is rejected before integrity/PRAGMA/ALTER/purge/migration, so a
        // newer schema is never modified or downgraded.
        let early_user_version: i64 =
            match conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) {
                Ok(v) if v > SCHEMA_VERSION => {
                    return Err(StorageError::UnsupportedSchema {
                        found: v,
                        supported: SCHEMA_VERSION,
                    });
                }
                Ok(v) => v,
                Err(e) if is_corruption_sql_error(&e) => {
                    return Err(StorageError::CorruptIndex(format!("user_version: {e}")));
                }
                Err(e) => return Err(StorageError::Sql(e)),
            };

        // 1. Read-only integrity check *before* any ALTER/PRAGMA write/purge.
        match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)) {
            Ok(s) if s.eq_ignore_ascii_case("ok") => {}
            Ok(s) => return Err(StorageError::CorruptIndex(format!("integrity_check: {s}"))),
            Err(e) if is_corruption_sql_error(&e) => {
                return Err(StorageError::CorruptIndex(format!("integrity_check: {e}")));
            }
            Err(e) => return Err(StorageError::Sql(e)),
        }

        // 2. Connection pragmas. `synchronous = FULL` makes every commit durable
        //    (in particular a restore-point commit before the save-file rename).
        //    NOTE: journal_mode=WAL is switched only *after* the migration commit,
        //    so a failed legacy migration leaves the original journal mode untouched.
        conn.execute_batch(
            "PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA cache_size = -1024; PRAGMA mmap_size = 0; PRAGMA temp_store = MEMORY;",
        )?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        // Permission/IO errors (e.g. a read-only index file) must be reported
        // unchanged instead of flowing into corruption recovery.
        ensure_writable(&conn)?;

        let now = clock.now_secs();
        let snapshots_existed = table_exists(&conn, "snapshots")?;
        let existing_rows: i64 = if snapshots_existed {
            conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))?
        } else {
            0
        };
        let pre_user_version = early_user_version;

        let mut warnings: Vec<String> = Vec::new();
        // Best-effort full backup before any legacy schema/data migration.
        if db_existed && pre_user_version < SCHEMA_VERSION && existing_rows > 0 {
            match vacuum_pre_migration_backup(&conn, root, now) {
                Ok(_path) => {}
                Err(e) => warnings.push(format!(
                    "迁移前索引备份失败（继续迁移；原库在事务提交前保持不变）：{e}"
                )),
            }
        }

        let migration = migrate_and_prepare(&conn, now)?;

        // 3. Switch the (now migrated) catalogue to WAL + full synchronous commits.
        let _journal_mode: String =
            conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch(
            "PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA cache_size = -1024; PRAGMA mmap_size = 0; PRAGMA temp_store = MEMORY;",
        )?;

        let vault = Self {
            root: root.to_path_buf(),
            conn,
            clock,
            warnings: Mutex::new(warnings),
        };

        // R1: persist the "payloads were deliberately preserved" marker for an empty
        // rebuild, and honour it on every later open so the orphan sweep / GC never
        // deletes those recovered payloads.
        if mode == OpenMode::EmptyRebuild {
            preserve_orphans = true;
            if meta_get_conn(&vault.conn, META_ORPHAN_BLOBS_PRESERVED)?.is_none() {
                meta_set_conn(&vault.conn, META_ORPHAN_BLOBS_PRESERVED, &now.to_string())?;
            }
        } else if meta_get_conn(&vault.conn, META_ORPHAN_BLOBS_PRESERVED)?.is_some() {
            preserve_orphans = true;
        }

        // R1 (defence in depth for plain `open`): if the live catalogue has zero
        // snapshot rows but backups still contain rows, never let this normal
        // open's orphan sweep / GC delete the payloads those backups reference.
        // (A stray `.zst` with no backup rows is an ordinary orphan: original
        // orphan-cleanup rules apply, per M-1.)
        if mode == OpenMode::Normal && existing_rows == 0 && !preserve_orphans {
            let backup_rows = [INDEX_BACKUP, INDEX_BACKUP_PREV].iter().any(|name| {
                let p = root.join(name);
                p.exists() && probe_backup_row_count(&p).map(|n| n > 0).unwrap_or(false)
            });
            if backup_rows {
                preserve_orphans = true;
                vault.record_warning(
                    "索引无快照记录但备份中仍有可恢复记录：本次打开保留孤儿文件（建议通过 open_recovering 恢复）",
                );
            }
        }

        let mut changed =
            (migration.ran_data_repair && existing_rows > 0) || !migration.demoted_ids.is_empty();

        // R3: never reuse a snapshot id that already has a tombstone (EmptyRebuild
        // would otherwise reset AUTOINCREMENT to 1). Persists a durable id floor and
        // bumps sqlite_sequence for `snapshots` above the highest tombstone id.
        let (_id_floor, floor_changed) = vault.enforce_snapshot_id_floor()?;
        if floor_changed {
            changed = true;
        }

        // Best-effort legacy thumbnail filename fix (.webp holding JPEG bytes).
        match vault.migrate_legacy_thumb_extensions() {
            Ok(n) if n > 0 => changed = true,
            Ok(_) => {}
            Err(e) => vault.record_warning(&format!("旧缩略图迁移失败：{e}")),
        }
        match vault.backfill_thumb_sizes() {
            Ok(n) if n > 0 => changed = true,
            Ok(_) => {}
            Err(e) => vault.record_warning(&format!("缩略图大小回填失败：{e}")),
        }

        // Tombstones are applied before normalization/GC so a purged row cannot be
        // resurrected by a crash window or a stale backup.
        let tombstoned = vault.apply_tombstones_inner()?;
        if !tombstoned.is_empty() {
            changed = true;
        }

        // After a backup fallback only: drop snapshot rows whose blob data is
        // missing on disk (with warnings). A healthy open keeps the row and lets
        // `read_snapshot_bytes` report `BlobMissing`, so a transient missing file
        // (e.g. AV lock) can never silently delete catalogue entries.
        if mode == OpenMode::AfterBackupRecovery {
            let dropped = vault.validate_blobs()?;
            if dropped > 0 {
                changed = true;
            }
        }

        // Startup sweep: orphan temp files; orphan blob/thumb files unless the
        // index was rebuilt empty (then `blobs/` is the only surviving data).
        match vault.cleanup_orphan_files(preserve_orphans) {
            Ok(_) => {}
            Err(e) => vault.record_warning(&format!("清理孤儿文件失败：{e}")),
        }
        if !preserve_orphans {
            match vault.gc_orphan_blobs() {
                Ok(_) => {}
                Err(e) => vault.record_warning(&format!("GC 无引用 blob 失败：{e}")),
            }
        }

        if changed {
            if let Err(e) = vault.rewrite_index_backups() {
                vault.record_warning(&format!("索引备份刷新失败：{e}"));
            }
        }
        Ok(vault)
    }

    /// Quarantine a broken index, then restore the newest usable backup, then the
    /// previous generation. Only called for true corruption.
    pub(super) fn recover_broken_index(
        root: PathBuf,
        clock: Arc<dyn Clock>,
        reason: String,
    ) -> Result<(Self, Option<String>)> {
        let ts = clock.now_secs();
        let mut moved: Vec<String> = Vec::new();
        let mut quarantine_failed: Option<std::io::Error> = None;
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let src = root.join(name);
            if src.exists() {
                let dst = unique_path_in_dir(&root, &format!("{name}.corrupt-{ts}"));
                match fs::rename(&src, &dst) {
                    Ok(()) => moved.push(dst.to_string_lossy().into_owned()),
                    Err(e) => {
                        if name == "index.db" {
                            quarantine_failed = Some(e);
                        }
                    }
                }
            }
        }
        if let Some(e) = quarantine_failed {
            // Could not move the damaged index aside (permission/IO). Do not
            // overwrite anything; report the IO error as-is.
            return Err(StorageError::Io(e));
        }
        let quarantine = if moved.is_empty() {
            "（无旧索引文件）".to_string()
        } else {
            moved.join("、")
        };

        // Newest backup first, then the previous generation. Each VACUUM INTO image
        // is a standalone database. Candidates are probed read-only first: a
        // damaged or empty image is skipped without ever being opened in recovery
        // mode (opening a 0-byte/empty backup would GC the surviving blobs).
        let external_evidence = has_zst_blob_files(&root) || tombstone_file_nonempty(&root);
        for backup_name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let src = root.join(backup_name);
            if !src.exists() {
                continue;
            }
            let Some(row_count) = probe_backup_row_count(&src) else {
                // Unreadable / damaged / not a GraceVault catalogue: try next gen.
                continue;
            };
            if row_count == 0 && external_evidence {
                // An empty backup must not be opened in recovery mode while blobs or
                // tombstones survive: its orphan sweep/GC would delete the only data.
                continue;
            }
            // Copy the candidate beside index.db, then atomically publish it. The
            // old index.db is never removed before the copy is complete; when we
            // get here the damaged original has already been quarantined.
            let tmp = unique_path_in_dir(&root, "index.db.restore.tmp");
            if fs::copy(&src, &tmp).is_err() {
                let _ = fs::remove_file(&tmp);
                continue;
            }
            let _ = fs::remove_file(root.join("index.db-wal"));
            let _ = fs::remove_file(root.join("index.db-shm"));
            if let Err(e) = fs::rename(&tmp, root.join("index.db")) {
                let _ = fs::remove_file(&tmp);
                return Err(StorageError::Io(e));
            }
            match Self::open_internal(&root, clock.clone(), OpenMode::AfterBackupRecovery) {
                Ok(v) => {
                    // Explicit post-recovery normalization: demote any duplicate
                    // active restore points before rewriting the backup generations.
                    let mut normalize_note = String::new();
                    match v.normalize_vault() {
                        Ok(demoted) if !demoted.is_empty() => {
                            normalize_note = format!(
                                "；恢复后归一化降级了 {} 个重复的活跃还原点",
                                demoted.len()
                            );
                        }
                        Ok(_) => {}
                        Err(e) => v.record_warning(&format!("恢复后归一化活跃还原点失败：{e}")),
                    }
                    // Both generations are rewritten from the recovered, tombstone-
                    // filtered, normalized, blob-validated catalogue, so neither can
                    // still contain a physically purged row.
                    if let Err(e) = v.rewrite_index_backups() {
                        v.record_warning(&format!("恢复后重写索引备份失败：{e}"));
                    }
                    let warnings = v.take_warnings();
                    let mut msg = format!(
                        "索引数据库异常（{reason}），已从 {backup_name} 自动恢复全部备份记录。损坏的旧库：{quarantine}。存档压缩数据未被改动{normalize_note}。"
                    );
                    for w in warnings {
                        msg.push('\n');
                        msg.push_str(&w);
                    }
                    return Ok((v, Some(msg)));
                }
                Err(e) if e.is_corruption() => {
                    // This candidate is damaged too: clean up the copy and try the
                    // next generation.
                    let _ = fs::remove_file(root.join("index.db"));
                    let _ = fs::remove_file(root.join("index.db-wal"));
                    let _ = fs::remove_file(root.join("index.db-shm"));
                    continue;
                }
                Err(e) => {
                    // Non-corruption error (UnsupportedSchema / permission / IO):
                    // keep the just-published candidate index in place — never leave
                    // index.db missing — and propagate the error unchanged.
                    return Err(e);
                }
            }
        }

        // No usable backup. Quarantine the unusable backup images (keep them for
        // forensics, never overwrite them) and rebuild an empty catalogue. Blobs
        // and thumbnails are deliberately preserved: they are the only remaining
        // recoverable data, and the warning tells the user where they are.
        for backup_name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let src = root.join(backup_name);
            if src.exists() {
                let dst = unique_path_in_dir(&root, &format!("{backup_name}.unusable-{ts}"));
                let _ = fs::rename(&src, &dst);
            }
        }
        let _ = fs::remove_file(root.join("index.db"));
        let _ = fs::remove_file(root.join("index.db-wal"));
        let _ = fs::remove_file(root.join("index.db-shm"));

        let v = Self::open_internal(&root, clock.clone(), OpenMode::EmptyRebuild)?;
        if let Err(e) = v.backup_index() {
            v.record_warning(&format!("重建空索引后写入备份失败：{e}"));
        }
        let warnings = v.take_warnings();
        let mut msg = format!(
            "索引数据库不可用（{reason}），滚动备份也不可用，已重建空索引。损坏的旧库：{quarantine}。存档压缩数据仍保留在 blobs 目录（{}），未做任何导出或删除；索引记录已无法自动恢复，可据此人工排查/恢复。",
            v.blobs_dir().display()
        );
        for w in warnings {
            msg.push('\n');
            msg.push_str(&w);
        }
        Ok((v, Some(msg)))
    }

    // ------------------------------------------------------------------
    // Index backups
    // ------------------------------------------------------------------

    /// Write a consistent, self-contained copy of the index using SQLite's
    /// `VACUUM INTO`, rolling the previous primary backup into `.bak.1`.
    /// Returns an error to explicit callers; metadata mutations use a
    /// best-effort wrapper that records warnings instead.
    pub fn backup_index(&self) -> Result<()> {
        let tmp = self.root.join(INDEX_BACKUP_TMP);
        let bak = self.root.join(INDEX_BACKUP);
        let prev = self.root.join(INDEX_BACKUP_PREV);
        let prev_tmp = self.root.join("index.db.bak.1.tmp");
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&prev_tmp);
        self.conn
            .execute("VACUUM INTO ?1", params![tmp.to_string_lossy().to_string()])?;
        // L-1: flush the image before it can be published/renamed.
        sync_file(&tmp)?;
        if bak.exists() {
            // Preserve the current primary as the previous generation via a synced
            // temp copy + atomic replace. `.bak.1` is never deleted first: a crash at
            // any point leaves at least one complete generation (usually both).
            fs::copy(&bak, &prev_tmp)?;
            sync_file(&prev_tmp)?;
            fs::rename(&prev_tmp, &prev)?;
        }
        // If `.bak` is missing but `.bak.1` exists (crash between the two renames
        // above), keep `.bak.1` intact and simply publish the new primary.
        fs::rename(&tmp, &bak)?;
        Ok(())
    }

    /// Rewrite **both** backup generations from the current (already cleaned)
    /// database. Used after hard deletes / 30-day cleanup / pruning and after
    /// backup recovery, so `.bak` and `.bak.1` can never resurrect a purged row.
    pub fn rewrite_index_backups(&self) -> Result<()> {
        let tmp = self.root.join(INDEX_BACKUP_TMP);
        let prev_tmp = self.root.join("index.db.bak.1.tmp");
        let bak = self.root.join(INDEX_BACKUP);
        let prev = self.root.join(INDEX_BACKUP_PREV);
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&prev_tmp);
        self.conn
            .execute("VACUUM INTO ?1", params![tmp.to_string_lossy().to_string()])?;
        sync_file(&tmp)?;
        // Publish the clean image as the newest generation first, then clone it
        // into the previous generation. Any crash in between leaves at least the
        // newest generation clean and the tombstone ledger catches the other.
        fs::rename(&tmp, &bak)?;
        fs::copy(&bak, &prev_tmp)?;
        sync_file(&prev_tmp)?;
        fs::rename(&prev_tmp, &prev)?;
        Ok(())
    }

    pub(super) fn refresh_backup_best_effort(&self) {
        if let Err(e) = self.backup_index() {
            self.record_warning(&format!("索引备份刷新失败：{e}"));
        }
    }

    // ------------------------------------------------------------------
    // Warnings
    // ------------------------------------------------------------------

    pub(super) fn record_warning(&self, msg: &str) {
        eprintln!("[er-save-storage] {msg}");
        let mut guard = self
            .warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() < 256 {
            guard.push(msg.to_string());
        }
    }

    /// Drain warnings collected since the last call (backup failures, dropped
    /// rows, GC errors, missing thumbnails, ...).
    pub fn take_warnings(&self) -> Vec<String> {
        let mut guard = self
            .warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Read warnings without clearing them.
    pub fn peek_warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Most recent warning, if any.
    pub fn last_warning(&self) -> Option<String> {
        self.warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .cloned()
    }


    // ------------------------------------------------------------------
    // Tombstone ledger
    // ------------------------------------------------------------------

    /// Read and parse the purge-tombstone ledger.
    ///
    /// Tolerant by design: the file is split on raw `\n` bytes and each line is
    /// parsed independently, so a torn/partial last line (crash mid-append), an
    /// invalid-UTF-8 fragment or a hand-edited bad line only skips itself and
    /// never hides later valid records. A missing file means "no tombstones".
    pub fn read_tombstones(&self) -> Result<Vec<PurgeTombstone>> {
        let path = self.tombstone_path();
        let raw = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for (i, raw_line) in raw.split(|b| *b == b'\n').enumerate() {
            let mut line = raw_line;
            while let Some((first, rest)) = line.split_first() {
                if first.is_ascii_whitespace() {
                    line = rest;
                } else {
                    break;
                }
            }
            while let Some((last, rest)) = line.split_last() {
                if last.is_ascii_whitespace() {
                    line = rest;
                } else {
                    break;
                }
            }
            if line.is_empty() {
                continue;
            }
            match serde_json::from_slice::<PurgeTombstone>(line) {
                Ok(t) => out.push(t),
                Err(e) => self.record_warning(&format!(
                    "{TOMBSTONE_FILE} 第 {} 行无法解析，已忽略（该行保留在账本中）：{e}",
                    i + 1
                )),
            }
        }
        Ok(out)
    }

    /// Append tombstones to the ledger and `fsync` before returning. Must be
    /// called *before* physical deletion; a failure here aborts the purge.
    ///
    /// R2: a torn previous append (last byte is not `\n`) is first isolated by
    /// writing a newline separator, so a new record can never be concatenated
    /// onto a partial JSON line and then silently ignored. The damaged fragment
    /// stays in the file (forensics); `read_tombstones` skips only that line.
    pub fn append_tombstones(&self, entries: &[PurgeTombstone]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let path = self.tombstone_path();
        let has_content = fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
        let mut need_separator = false;
        if has_content {
            let mut reader = fs::File::open(&path)?;
            match reader.seek(SeekFrom::End(-1)) {
                Ok(_) => {
                    let mut last = [0u8; 1];
                    need_separator = match reader.read_exact(&mut last) {
                        Ok(()) => last[0] != b'\n',
                        Err(_) => true,
                    };
                }
                Err(_) => need_separator = true,
            }
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        if need_separator {
            // Isolate a torn/corrupt tail so the new records start on a fresh line.
            f.write_all(b"\n")?;
        }
        let mut buf = String::new();
        for e in entries {
            buf.push_str(&serde_json::to_string(e)?);
            buf.push('\n');
        }
        f.write_all(buf.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    }

    /// Delete snapshot rows matched by the tombstone ledger (id + raw_hash).
    ///
    /// R3: matching deliberately has **no timestamp condition** (a clock rollback
    /// must not let a genuinely purged stale-backup row escape). Instead ids are
    /// never reused: `enforce_snapshot_id_floor` keeps `sqlite_sequence` (and a
    /// durable meta floor) above every tombstone id on every open, including
    /// EmptyRebuild, so a new snapshot can never collide with an old tombstone.
    /// Does not refresh backups or GC; callers do that. Returns removed ids.
    pub(super) fn apply_tombstones_inner(&self) -> Result<Vec<i64>> {
        let entries = self.read_tombstones()?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut removed: Vec<i64> = Vec::new();
        let mut thumbs: Vec<String> = Vec::new();
        for e in &entries {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT raw_hash, thumb_path FROM snapshots WHERE id = ?1",
                    params![e.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((raw_hash, thumb)) = row {
                if e.raw_hash.is_empty() || e.raw_hash == raw_hash {
                    tx.execute("DELETE FROM snapshots WHERE id = ?1", params![e.id])?;
                    removed.push(e.id);
                    if let Some(t) = thumb {
                        thumbs.push(t);
                    }
                }
            }
        }
        tx.commit()?;
        for t in thumbs {
            let _ = fs::remove_file(self.thumbs_dir().join(t));
        }
        if !removed.is_empty() {
            self.record_warning(&format!(
                "已应用 purge tombstone，移除 {} 条已彻底删除的记录",
                removed.len()
            ));
        }
        Ok(removed)
    }

    /// R3: keep the AUTOINCREMENT sequence and a durable floor for `snapshots`
    /// above every tombstone id, so an EmptyRebuild (fresh `sqlite_sequence`) can
    /// never hand out an id that already has a purge tombstone. Returns
    /// `(floor, changed)`.
    pub(super) fn enforce_snapshot_id_floor(&self) -> Result<(i64, bool)> {
        let entries = self.read_tombstones()?;
        let max_tomb = entries.iter().map(|t| t.id).max().unwrap_or(0);
        let prev_floor: i64 = meta_get_conn(&self.conn, META_SNAPSHOT_ID_FLOOR)?
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let max_row: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM snapshots", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let has_seq_table: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let current_seq: i64 = if has_seq_table > 0 {
            self.conn
                .query_row(
                    "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'snapshots'), 0)",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0)
        } else {
            0
        };
        let desired = max_tomb.max(prev_floor).max(max_row).max(current_seq);
        let mut changed = false;
        if has_seq_table > 0 && desired > current_seq {
            let updated = self.conn.execute(
                "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'snapshots' AND seq < ?1",
                params![desired],
            )?;
            if updated == 0 {
                let exists: i64 = self
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_sequence WHERE name = 'snapshots'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if exists == 0 {
                    self.conn.execute(
                        "INSERT INTO sqlite_sequence(name, seq) VALUES ('snapshots', ?1)",
                        params![desired],
                    )?;
                }
            }
            changed = true;
        }
        if desired > prev_floor {
            meta_set_conn(&self.conn, META_SNAPSHOT_ID_FLOOR, &desired.to_string())?;
            changed = true;
        }
        Ok((desired, changed))
    }

    /// Public entry: apply tombstones, then make backups/GC consistent.
    /// Normally tombstones are applied automatically during `open*`; this is for
    /// callers/tests that append a tombstone to a live vault.
    pub fn apply_purge_tombstones(&self) -> Result<Vec<i64>> {
        let removed = self.apply_tombstones_inner()?;
        if !removed.is_empty() {
            if let Err(e) = self.rewrite_index_backups() {
                self.record_warning(&format!("应用 tombstone 后重写索引备份失败：{e}"));
            }
            if let Err(e) = self.gc_orphan_blobs() {
                self.record_warning(&format!("应用 tombstone 后 GC 失败：{e}"));
            }
        }
        Ok(removed)
    }

}

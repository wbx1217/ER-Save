//! GraceVault storage core (Batch 1).
//!
//! One `Vault` owns a vault directory:
//! - `index.db`      SQLite catalogue (snapshots, blobs, counters, settings, meta, ui_state)
//! - `blobs/`        compressed keyframe / delta payloads (`<blob_id>.zst`)
//! - `thumbs/`       thumbnails (`<snapshot_id>.jpg`)
//! - `index.db.bak`, `index.db.bak.1`   rolling index backups (standalone VACUUM INTO images)
//! - `purge-tombstones.jsonl`           durable append-only ledger of physically purged snapshots
//!
//! Batch 1 design notes:
//! - Time comes only from the injected [`Clock`]; there is no `Utc::now()` in storage.
//! - Every active `pre_restore` slot is unique per `(steam_id, filename COLLATE NOCASE)`
//!   and enforced by a partial unique index. `create_restore_point` demotes old active
//!   restore points *before* inserting the new one inside one `BEGIN IMMEDIATE` transaction.
//! - Physically deleted rows (permanent delete / 30-day cleanup / automatic pruning) are
//!   recorded in the tombstone ledger (fsynced) *before* the row disappears, and both index
//!   backup generations are rewritten from the cleaned database afterwards.
//! - `open_recovering` only falls back to `.bak`/`.bak.1` for true corruption
//!   (`CORRUPT`/`NOTADB`/failed integrity check); BUSY/LOCKED/permission/IO errors are
//!   reported unchanged.

use crate::clock::{Clock, SystemClock};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use zstd_safe::{CCtx, CParameter, DCtx, DParameter};

/// Maximum number of deltas per keyframe before starting a fresh keyframe.
const KEYFRAME_INTERVAL: i64 = 15;
/// If a delta exceeds this threshold (bytes), store as a standalone keyframe instead.
const MAX_DELTA_BYTES: usize = 1_500_000;
/// 2^26 = 64 MiB window covers both base (~28 MiB) + target (~28 MiB) simultaneously.
const ZSTD_WINDOW_LOG: u32 = 26;
/// Safety cap for decompressing a base keyframe while building deltas.
const MAX_KEYFRAME_RAW_BYTES: usize = 256 * 1024 * 1024;

/// Recycle-bin retention: deleted rows become eligible for physical cleanup once
/// `now - deleted_at >= RETENTION_SECS` (UTC seconds).
pub const RETENTION_DAYS: i64 = 30;
pub const RETENTION_SECS: i64 = RETENTION_DAYS * 86_400;

/// Bumped whenever the on-disk catalogue schema changes. Stored both in
/// `PRAGMA user_version` and in the `meta` table (`schema_version`).
pub const SCHEMA_VERSION: i64 = 2;

/// Rolling index backups: newest + one previous generation.
pub const INDEX_BACKUP: &str = "index.db.bak";
pub const INDEX_BACKUP_PREV: &str = "index.db.bak.1";
pub const INDEX_BACKUP_TMP: &str = "index.db.bak.tmp";

/// Durable ledger of physically purged snapshot rows (not part of the SQLite backups).
pub const TOMBSTONE_FILE: &str = "purge-tombstones.jsonl";

/// `meta` table keys.
pub const META_SCHEMA_VERSION: &str = "schema_version";
pub const META_UPGRADE_TS: &str = "upgrade_ts";
pub const META_RETENTION_ANCHOR: &str = "retention_anchor_at";
/// One-time hint marker: `"1"` until the UI/service acknowledges it with
/// [`Vault::acknowledge_migration_notice`].
pub const META_MIGRATION_NOTICE_PENDING: &str = "migration_notice_pending";
/// Highest snapshot id ever handed out or purged. Persisted so a rebuilt / restored
/// catalogue can never reuse an id that already has a tombstone.
pub const META_SNAPSHOT_ID_FLOOR: &str = "snapshot_id_floor";
/// Present once an EmptyRebuild deliberately preserved unindexed blobs/thumbs as the
/// only surviving data: later opens must not run the orphan-file sweep / GC on them.
pub const META_ORPHAN_BLOBS_PRESERVED: &str = "orphan_blobs_preserved_at";

/// Name of the partial unique index enforcing one active restore point per identity.
pub const UNIQUE_RP_INDEX: &str = "idx_snapshots_unique_active_restore_point";

/// `busy_timeout` applied to every connection (milliseconds).
pub const BUSY_TIMEOUT_MS: u64 = 5_000;

/// Tombstone reasons.
pub const PURGE_REASON_USER: &str = "purge";
pub const PURGE_REASON_EXPIRED: &str = "expire";
pub const PURGE_REASON_PRUNE: &str = "prune";

/// Title used for restore-point safety snapshots.
pub const RESTORE_POINT_TITLE: &str = "还原前自动保护";
/// Maximum note length in Unicode scalar values (`chars().count()`).
pub const NOTE_MAX_CHARS: usize = 40;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static BLOB_COUNTER: AtomicU64 = AtomicU64::new(0);
// One-shot, thread-local fault-injection flags for `atomic_write_preserving_readonly`.
// They are always false in production; only the hidden `__test_fail_next_*`
// helpers (used by fault-injection tests) set them. Thread-local so parallel
// tests never consume each other's injected failure.
thread_local! {
    static FAIL_NEXT_READONLY_RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_TMP_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_CLEAR_READONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_BLOB_METADATA: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_COMMIT_REPORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_COMMIT_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Fault-injection hook (tests/diagnostics only): make the next
/// `atomic_write_preserving_readonly` report a failure when restoring the
/// read-only attribute **after** a successful rename. The write must still be
/// `Ok(WriteReport { warning: Some(..) })` and the bytes are committed.
#[doc(hidden)]
pub fn __test_fail_next_readonly_restore() {
    FAIL_NEXT_READONLY_RESTORE.with(|c| c.set(true));
}

/// Fault-injection hook (tests/diagnostics only): make the next
/// `atomic_write_preserving_readonly` fail while writing its temp file
/// (before the destination or its attributes are touched).
#[doc(hidden)]
pub fn __test_fail_next_tmp_write() {
    FAIL_NEXT_TMP_WRITE.with(|c| c.set(true));
}

/// Fault-injection hook (tests/diagnostics only): make the next
/// `atomic_write_preserving_readonly` fail while clearing a read-only
/// destination's attribute (destination bytes untouched; attribute must remain).
#[doc(hidden)]
pub fn __test_fail_next_clear_readonly() {
    FAIL_NEXT_CLEAR_READONLY.with(|c| c.set(true));
}

/// Fault-injection hook (tests/diagnostics only): make the next blob metadata
/// check in recovery validation fail with a transient `PermissionDenied` error
/// (not `NotFound`), to prove validation aborts without dropping rows/backups.
#[doc(hidden)]
pub fn __test_fail_next_blob_metadata_error() {
    FAIL_NEXT_BLOB_METADATA.with(|c| c.set(true));
}

fn take_fail_next_blob_metadata() -> bool {
    FAIL_NEXT_BLOB_METADATA.with(|c| c.replace(false))
}

/// Fault-injection hook (tests/diagnostics only): make the next commit of
/// `create_snapshot` / `create_restore_point` / `hard_delete_rows` *report* an
/// error even though the transaction actually landed (simulates a commit whose
/// acknowledgement was lost). The landed probe must turn this into success.
#[doc(hidden)]
pub fn __test_fail_next_commit_report() {
    FAIL_NEXT_COMMIT_REPORT.with(|c| c.set(true));
}

/// Fault-injection hook (tests/diagnostics only): make the next commit-landed
/// probe fail (return "unknown"), so the caller must stay conservative: keep
/// files and return a distinguishable "outcome uncertain" error.
#[doc(hidden)]
pub fn __test_fail_next_commit_probe() {
    FAIL_NEXT_COMMIT_PROBE.with(|c| c.set(true));
}

fn take_fail_next_commit_report() -> bool {
    FAIL_NEXT_COMMIT_REPORT.with(|c| c.replace(false))
}

fn take_fail_next_commit_probe() -> bool {
    FAIL_NEXT_COMMIT_PROBE.with(|c| c.replace(false))
}

/// Outcome of probing whether a snapshot row exists after a commit reported an
/// error (commit ambiguity). `Unknown` means the probe itself failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitProbe {
    Landed,
    NotLanded,
    Unknown,
}

fn probe_snapshot_landed(conn: &Connection, snapshot_id: i64) -> CommitProbe {
    if take_fail_next_commit_probe() {
        return CommitProbe::Unknown;
    }
    match conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id = ?1)",
        params![snapshot_id],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(n) if n != 0 => CommitProbe::Landed,
        Ok(_) => CommitProbe::NotLanded,
        Err(_) => CommitProbe::Unknown,
    }
}

/// Commit a transaction; the test-only hook above can make a successful commit
/// report an error so the commit-ambiguity handling is exercised deterministically.
fn commit_tx(tx: Transaction<'_>) -> rusqlite::Result<()> {
    let res = tx.commit();
    if res.is_ok() && take_fail_next_commit_report() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
            Some("injected: commit reported failure after landing".to_string()),
        ));
    }
    res
}

/// Error for commit ambiguity where the landed probe itself failed: files are
/// deliberately kept, so the caller must NOT present this as "nothing changed".
fn commit_uncertain_error(context: &str, e: &rusqlite::Error) -> StorageError {
    StorageError::Io(std::io::Error::new(
        ErrorKind::Other,
        format!(
            "提交结果不确定（可能已落盘，请重新打开或刷新后确认；已保守保留相关文件，不会当作未改动处理）：{context}：{e}"
        ),
    ))
}

#[derive(Error, Debug)]
pub enum StorageError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("Zstd error: {0}")]
    Zstd(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Integrity verification failed: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },
    #[error("Snapshot not found: {0}")]
    NotFound(i64),
    #[error("Filename mismatch: snapshot belongs to {expected}, cannot restore to {actual}")]
    FilenameMismatch { expected: String, actual: String },
    /// The catalogue file is genuinely damaged (`CORRUPT` / `NOTADB` / integrity check
    /// failure). Only this class of error makes `open_recovering` fall back to backups.
    #[error("索引数据库损坏：{0}")]
    CorruptIndex(String),
    /// The catalogue was written by a newer build (`user_version > SCHEMA_VERSION`).
    /// Never opened, migrated, downgraded or recovered; the caller must upgrade the app.
    #[error("索引数据库版本过新（found {found}，本程序最高支持 {supported}）：已拒绝打开，未修改任何数据")]
    UnsupportedSchema { found: i64, supported: i64 },
    /// A requested state transition is not allowed in the current state.
    #[error("操作冲突：{0}")]
    Conflict(String),
    /// Caller supplied invalid input (e.g. a note longer than 40 chars).
    #[error("无效输入：{0}")]
    InvalidInput(String),
    /// A snapshot row references a blob whose data is missing on disk.
    #[error("快照数据缺失：snapshot #{snapshot_id}, blob {blob_id}")]
    BlobMissing { snapshot_id: i64, blob_id: String },
    /// Atomic save-file write failed. `readonly_note` states whether the original
    /// read-only attribute was restored (pre-rename failures always restore it or say so).
    #[error("原子写入失败（目标文件字节未改动）：{reason}{readonly_note}")]
    AtomicWriteFailed {
        reason: String,
        readonly_note: String,
    },
}

pub type Result<T> = std::result::Result<T, StorageError>;

impl StorageError {
    /// True only for errors that mean "the SQLite file itself is damaged".
    pub fn is_corruption(&self) -> bool {
        match self {
            StorageError::CorruptIndex(_) => true,
            StorageError::Sql(e) => is_corruption_sql_error(e),
            _ => false,
        }
    }
}

fn is_corruption_sql_error(e: &rusqlite::Error) -> bool {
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
fn ensure_writable(conn: &Connection) -> Result<()> {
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
fn has_zst_blob_files(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root.join("blobs")) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_string();
        e.path().is_file() && !name.contains(".gvtmp") && name.ends_with(".zst")
    })
}

fn tombstone_file_nonempty(root: &Path) -> bool {
    fs::metadata(root.join(TOMBSTONE_FILE))
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

fn backup_files_present(root: &Path) -> bool {
    [INDEX_BACKUP, INDEX_BACKUP_PREV]
        .iter()
        .any(|name| root.join(name).exists())
}

fn probe_read_only_conn(path: &Path) -> Option<Connection> {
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
fn probe_backup_row_count(path: &Path) -> Option<i64> {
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
fn raw_header_user_version(db: &Path) -> Option<i64> {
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
enum IndexProbe {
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

fn probe_index_file(db: &Path) -> IndexProbe {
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
fn detect_index_needs_recovery(root: &Path) -> Option<String> {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotRecord {
    pub id: i64,
    pub seq_num: i64,
    pub steam_id: String,
    pub filename: String,
    pub title: String,
    pub category: String, // "manual" | "auto" | "launch" | "exit" | "pre_restore"
    pub starred: bool,
    pub created_at: i64,
    pub raw_size: u64,
    pub stored_size: u64,
    pub raw_hash: String,
    pub char_name: Option<String>,
    pub char_level: Option<u32>,
    pub playtime_secs: Option<u32>,
    pub location_name: Option<String>,
    pub location_aliases: Option<String>,
    pub has_thumb: bool,
    /// User note (trimmed, at most 40 Unicode scalar values). Empty = no note.
    /// Independent of `title`: display name is `note` if non-empty else `title`.
    #[serde(default)]
    pub note: String,
    /// True while the snapshot sits in the recycle bin (user-deleted or demoted
    /// restore point), or is a deleted restore point waiting for the 30-day cleanup.
    #[serde(default)]
    pub deleted: bool,
    /// UTC seconds when the row entered the recycle bin; 0 while not deleted.
    #[serde(default)]
    pub deleted_at: i64,
}

/// A save identity that exists in the vault but may no longer exist on disk.
/// Derived from existing snapshots on every call — no table, no migration, no
/// second source of truth that could drift from the snapshot rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownProfile {
    pub steam_id: String,
    pub filename: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveMetadata {
    pub char_name: Option<String>,
    pub char_level: Option<u32>,
    pub playtime_secs: Option<u32>,
    pub location_name: Option<String>,
    pub location_aliases: Option<String>,
}

fn default_close_behavior() -> String {
    "ask".to_string()
}
fn default_hotkey_save() -> String {
    "F8".to_string()
}
fn default_hotkey_star_save() -> String {
    "Shift+F8".to_string()
}
fn default_hotkey_restore() -> String {
    "F9".to_string()
}
fn default_hotkey_toggle() -> String {
    "Alt+E".to_string()
}
fn default_true() -> bool {
    true
}
fn default_auto_backup_enabled() -> bool {
    true
}
fn default_interval_minutes() -> u32 {
    10
}
fn default_max_keep() -> u32 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    #[serde(default = "default_auto_backup_enabled")]
    pub auto_backup_enabled: bool,
    #[serde(default = "default_interval_minutes")]
    pub interval_minutes: u32,
    #[serde(default = "default_max_keep")]
    pub max_keep: u32,
    #[serde(default = "default_close_behavior")]
    pub close_behavior: String, // "ask" | "tray" | "exit"
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_hotkey_save")]
    pub hotkey_save: String,
    #[serde(default = "default_hotkey_star_save")]
    pub hotkey_star_save: String,
    #[serde(default = "default_hotkey_restore")]
    pub hotkey_restore: String,
    #[serde(default = "default_hotkey_toggle")]
    pub hotkey_toggle_window: String,
    #[serde(default)]
    pub game_launch_path: String,
    /// Play the short confirmation/notification sound. New installs: on.
    #[serde(default = "default_true")]
    pub sound_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            auto_backup_enabled: true,
            interval_minutes: 10,
            max_keep: 30,
            close_behavior: default_close_behavior(),
            auto_start: false,
            hotkey_save: default_hotkey_save(),
            hotkey_star_save: default_hotkey_star_save(),
            hotkey_restore: default_hotkey_restore(),
            hotkey_toggle_window: default_hotkey_toggle(),
            game_launch_path: String::new(),
            sound_enabled: true,
        }
    }
}

/// Result of `atomic_write_preserving_readonly` (only returned when the rename
/// commit point succeeded and the destination holds the new bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteReport {
    /// Destination path as written.
    pub dest: String,
    /// Number of bytes written (equals `data.len()`).
    pub bytes_written: u64,
    /// True when the destination was read-only before the write (and therefore
    /// read-only is what we tried to keep afterwards).
    pub was_readonly: bool,
    /// Non-fatal post-commit warning (e.g. read-only attribute could not be
    /// restored after the rename). The write itself succeeded; never treat a
    /// `Some(warning)` as a failed restore.
    pub warning: Option<String>,
}

impl WriteReport {
    pub fn has_warning(&self) -> bool {
        self.warning.is_some()
    }
}

impl CleanupOutcome {
    pub fn count(&self) -> usize {
        self.purged_ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.purged_ids.is_empty()
    }
}

impl PurgeOutcome {
    pub fn count(&self) -> usize {
        self.purged_ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.purged_ids.is_empty()
    }
}

impl PruneOutcome {
    pub fn count(&self) -> usize {
        self.removed_ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.removed_ids.is_empty()
    }
}

/// Outcome of `prune_auto_snapshots` (rows are hard-deleted; never recycled).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneOutcome {
    /// Snapshot ids physically removed, newest-first order of the candidates.
    pub removed_ids: Vec<i64>,
    /// Automatic snapshots kept for this profile (unstarred auto/launch/exit).
    pub kept: u64,
    pub blobs_removed: u64,
    pub bytes_freed: u64,
    /// Non-fatal post-commit warning (backup rewrite / GC / thumb cleanup).
    pub warning: Option<String>,
}

/// Outcome of `cleanup_expired_deleted` (30-day retention boundary).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupOutcome {
    pub purged_ids: Vec<i64>,
    pub blobs_removed: u64,
    pub bytes_freed: u64,
    pub warning: Option<String>,
}

/// Outcome of `purge_snapshot_permanently`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeOutcome {
    pub purged_ids: Vec<i64>,
    pub blobs_removed: u64,
    pub bytes_freed: u64,
    pub warning: Option<String>,
}

/// Read-only summary of vault snapshot counts and on-disk storage consumption.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStorageStats {
    /// Active non-deleted, non-`pre_restore` snapshots across all profiles.
    pub active_count: u64,
    /// Deleted snapshots sitting in the recycle bin (`deleted = 1`).
    pub recycle_count: u64,
    /// Active pinned restore points (`deleted = 0 AND category = 'pre_restore'`).
    pub restore_point_count: u64,
    /// Sum of logical uncompressed `raw_size` across all snapshot rows in the vault.
    pub raw_total_bytes: u64,
    /// Actual disk bytes occupied by files in `blobs/`.
    pub stored_blob_bytes: u64,
    /// Actual disk bytes occupied by files in `thumbs/`.
    pub thumb_bytes: u64,
    /// Actual disk bytes occupied by `index.db` (plus active WAL/SHM sidecars if present).
    pub index_bytes: u64,
}

impl VaultStorageStats {
    /// Total actual disk usage across blobs, thumbnails, and the SQLite index.
    pub fn total_disk_bytes(&self) -> u64 {
        self.stored_blob_bytes
            .saturating_add(self.thumb_bytes)
            .saturating_add(self.index_bytes)
    }

    /// Percentage of raw snapshot bytes saved by blob compression/deduplication (`0..=100`).
    /// Returns `0` when `raw_total_bytes == 0` or `stored_blob_bytes >= raw_total_bytes`.
    pub fn savings_percent(&self) -> u8 {
        if self.raw_total_bytes == 0 || self.stored_blob_bytes >= self.raw_total_bytes {
            return 0;
        }
        let saved = self.raw_total_bytes - self.stored_blob_bytes;
        ((saved as u128 * 100) / self.raw_total_bytes as u128).min(100) as u8
    }
}

/// Outcome of `gc_orphan_blobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcOutcome {
    pub blobs_removed: u64,
    pub bytes_freed: u64,
    /// Non-fatal file-removal failures (the DB row is still removed; the next
    /// startup sweep retries the leftover file).
    pub warning: Option<String>,
}

/// One line of `purge-tombstones.jsonl`.
///
/// The JSON is intentionally snake_case (`id`, `raw_hash`, `ts`, `reason`,
/// `deleted_at`) and one object per line. The file is append-only and fsynced
/// before the physical delete; it is never part of the SQLite index backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeTombstone {
    pub id: i64,
    /// BLAKE3 raw hash of the purged snapshot; the row only matches when both
    /// `id` and (non-empty) `raw_hash` agree, so a newly created snapshot that
    /// happens to share the same content/blob is never filtered.
    #[serde(default)]
    pub raw_hash: String,
    /// UTC seconds when the physical purge was confirmed.
    pub ts: i64,
    /// `"purge"` (permanent delete), `"expire"` (30-day cleanup) or `"prune"`.
    pub reason: String,
    /// `deleted_at` the row had when it was purged (diagnostics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
}

/// Compress a standalone keyframe using Zstd with Long Distance Matching.
pub fn compress_keyframe(data: &[u8]) -> Result<Vec<u8>> {
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(15))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::WindowLog(ZSTD_WINDOW_LOG))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let bound = zstd_safe::compress_bound(data.len());
    let mut out = vec![0u8; bound];
    let written = cctx
        .compress2(&mut out, data)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Decompress a standalone keyframe.
pub fn decompress_keyframe(compressed: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    let mut dctx = DCtx::create();
    dctx.set_parameter(DParameter::WindowLogMax(ZSTD_WINDOW_LOG + 1))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let mut out = vec![0u8; expected_size];
    let written = dctx
        .decompress(&mut out, compressed)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Compress `target` as a byte-level Zstd delta referencing `base` via `ref_prefix` + LDM.
pub fn compress_delta(base: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(12))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.set_parameter(CParameter::WindowLog(ZSTD_WINDOW_LOG))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    cctx.ref_prefix(base)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let bound = zstd_safe::compress_bound(target.len());
    let mut out = vec![0u8; bound];
    let written = cctx
        .compress2(&mut out, target)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// Reconstruct `target` from `base` + `delta` via `ref_prefix`.
pub fn decompress_delta(base: &[u8], delta: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    let mut dctx = DCtx::create();
    dctx.set_parameter(DParameter::WindowLogMax(ZSTD_WINDOW_LOG + 1))
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    dctx.ref_prefix(base)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;

    let mut out = vec![0u8; expected_size];
    let written = dctx
        .decompress(&mut out, delta)
        .map_err(|c| StorageError::Zstd(zstd_safe::get_error_name(c).to_string()))?;
    out.truncate(written);
    Ok(out)
}

/// True if the file begins with the JPEG SOI marker (`FF D8 FF`).
fn is_jpeg_payload(path: &Path) -> bool {
    let mut head = [0u8; 3];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map(|_| head == [0xFF, 0xD8, 0xFF])
        .unwrap_or(false)
}

/// Base temp path used for save-file writes. The suffix is *appended*, never
/// substituted (`with_extension` would collapse `.sl2` and `.co2` onto one name).
fn temp_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".gvtmp");
    PathBuf::from(os)
}

/// Unique temp path for one atomic write: `<dest>.gvtmp.<pid>.<counter>`.
/// Two concurrent writers (or a stale temp from a crash) never collide.
fn unique_temp_path_for(dest: &Path) -> PathBuf {
    let base = temp_path_for(dest);
    let mut os = base.into_os_string();
    os.push(format!(
        ".{}.{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    PathBuf::from(os)
}

fn restore_readonly_attr(dest: &Path, readonly: bool) -> std::io::Result<()> {
    let mut perms = fs::metadata(dest)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(dest, perms)
}

/// Atomically write `data` to `dest` while preserving the destination's original
/// read-only attribute, with precise failure semantics:
///
/// 1. Record the original attribute (destination missing = rebuild, not read-only).
/// 2. Write a uniquely named temp file in the same directory, then `sync_all`.
/// 3. If the original destination was read-only, clear read-only on it.
/// 4. `rename(tmp, dest)` — this is the commit point.
/// 5. If the original was read-only, set read-only on the new destination.
///
/// * Any failure **before** the rename leaves the destination bytes untouched; if the
///   read-only attribute had already been cleared it is restored first, and the error
///   text states whether it was restored. The temp file is cleaned up.
/// * A failure to restore read-only **after** a successful rename is a *success*:
///   `Ok(WriteReport { warning: Some(..), .. })`.
/// * A missing destination (rebuild) never inherits/sets read-only.
pub fn atomic_write_preserving_readonly(dest: &Path, data: &[u8]) -> Result<WriteReport> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    // Record the original attribute. A missing destination is a rebuild.
    let original_meta = match fs::metadata(dest) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(StorageError::AtomicWriteFailed {
                reason: format!("无法读取目标 {} 的属性：{e}", dest.display()),
                readonly_note: String::new(),
            });
        }
    };
    let was_readonly = original_meta
        .as_ref()
        .map(|m| m.permissions().readonly())
        .unwrap_or(false);

    let tmp = unique_temp_path_for(dest);
    let write_res = (|| -> std::io::Result<()> {
        if FAIL_NEXT_TMP_WRITE.with(|c| c.replace(false)) {
            return Err(std::io::Error::new(
                ErrorKind::Other,
                "injected tmp write failure",
            ));
        }
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(StorageError::AtomicWriteFailed {
            reason: format!(
                "写入临时文件 {} 失败（目标文件字节未改动）：{e}",
                tmp.display()
            ),
            readonly_note: String::new(),
        });
    }

    if was_readonly {
        let cleared = (|| -> std::io::Result<()> {
            if FAIL_NEXT_CLEAR_READONLY.with(|c| c.replace(false)) {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "injected readonly clear failure",
                ));
            }
            let mut perms = fs::metadata(dest)?.permissions();
            perms.set_readonly(false);
            fs::set_permissions(dest, perms)
        })();
        if let Err(e) = cleared {
            let _ = fs::remove_file(&tmp);
            // Clearing failed, so the original read-only attribute should still be
            // in place; if it is somehow not, try to restore it and say so.
            let note = match fs::metadata(dest) {
                Ok(m) if m.permissions().readonly() => "；目标只读属性保持不变".to_string(),
                _ => match restore_readonly_attr(dest, true) {
                    Ok(()) => "；原只读属性已恢复".to_string(),
                    Err(re) => format!("；警告：原只读属性未能恢复（{re}）"),
                },
            };
            return Err(StorageError::AtomicWriteFailed {
                reason: format!("无法清除目标只读属性（目标文件字节未改动）：{e}"),
                readonly_note: note,
            });
        }
    }

    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        let readonly_note = if was_readonly {
            match restore_readonly_attr(dest, true) {
                Ok(()) => "；原只读属性已恢复".to_string(),
                Err(re) => format!("；警告：目标文件字节未改动，但原只读属性未能恢复（{re}）"),
            }
        } else {
            String::new()
        };
        return Err(StorageError::AtomicWriteFailed {
            reason: format!(
                "重命名临时文件到目标 {} 失败（目标文件字节未改动）：{e}",
                dest.display()
            ),
            readonly_note,
        });
    }

    // Rename succeeded: the write is committed from here on.
    let mut warning = None;
    if was_readonly {
        let restore_result: std::io::Result<()> =
            if FAIL_NEXT_READONLY_RESTORE.with(|c| c.replace(false)) {
                let _ = restore_readonly_attr(dest, true);
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "injected readonly restore failure",
                ))
            } else {
                restore_readonly_attr(dest, true)
            };
        if let Err(e) = restore_result {
            warning = Some(format!(
                "目标文件已成功写入，但只读属性未能恢复（{}）：{e}",
                dest.display()
            ));
        }
    }
    Ok(WriteReport {
        dest: dest.to_string_lossy().into_owned(),
        bytes_written: data.len() as u64,
        was_readonly,
        warning,
    })
}

/// Legacy convenience wrapper: like [`atomic_write_preserving_readonly`] but
/// returns only `Result<()>` (post-commit read-only warnings are logged).
pub fn atomic_write(dest: &Path, data: &[u8]) -> Result<()> {
    let report = atomic_write_preserving_readonly(dest, data)?;
    if let Some(w) = report.warning {
        eprintln!("[gracevault-storage] {w}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Small SQL helpers
// ---------------------------------------------------------------------------

const SNAPSHOT_COLS: &str =
    "id, seq_num, steam_id, filename, title, category, starred, created_at, \
raw_size, stored_size, raw_hash, char_name, char_level, playtime_secs, location_name, \
location_aliases, thumb_path, note, deleted, deleted_at";

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    let thumb: Option<String> = r.get(16)?;
    Ok(SnapshotRecord {
        id: r.get(0)?,
        seq_num: r.get(1)?,
        steam_id: r.get(2)?,
        filename: r.get(3)?,
        title: r.get(4)?,
        category: r.get(5)?,
        starred: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
        raw_size: r.get::<_, i64>(8)? as u64,
        stored_size: r.get::<_, i64>(9)? as u64,
        raw_hash: r.get(10)?,
        char_name: r.get(11)?,
        char_level: r.get(12)?,
        playtime_secs: r.get(13)?,
        location_name: r.get(14)?,
        location_aliases: r.get(15)?,
        has_thumb: thumb.is_some(),
        note: r.get(17)?,
        deleted: r.get::<_, i64>(18)? != 0,
        deleted_at: r.get(19)?,
    })
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Add `column` when missing. `table`, `column` and `decl` are compile-time constants.
fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<bool> {
    let cols = table_columns(conn, table)?;
    if cols.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        return Ok(false);
    }
    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
    Ok(true)
}

fn meta_get_conn(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

fn meta_set_conn(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn unique_path_in_dir(dir: &Path, base: &str) -> PathBuf {
    let mut p = dir.join(base);
    let mut n = 1u32;
    while p.exists() {
        n += 1;
        p = dir.join(format!("{base}-{n}"));
    }
    p
}

/// Write `dir/index.db.pre-migration-<ts>.bak` with `VACUUM INTO` (a consistent
/// standalone image that includes committed WAL contents).
/// Flush a file's contents to disk. Write access is required on Windows for
/// `FlushFileBuffers`, so open read-write without truncating.
fn sync_file(path: &Path) -> Result<()> {
    let f = fs::OpenOptions::new().write(true).open(path)?;
    f.sync_all()?;
    Ok(())
}

fn vacuum_pre_migration_backup(conn: &Connection, root: &Path, ts: i64) -> Result<PathBuf> {
    let base = format!("index.db.pre-migration-{ts}.bak");
    let dest = unique_path_in_dir(root, &base);
    conn.execute(
        "VACUUM INTO ?1",
        params![dest.to_string_lossy().to_string()],
    )?;
    Ok(dest)
}

fn next_seq_tx(conn: &Connection, steam_id: &str, filename: &str) -> Result<i64> {
    let next: i64 = conn.query_row(
        "SELECT COALESCE(MAX(last_seq), 0) + 1 FROM profile_counters
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE",
        params![steam_id, filename],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO profile_counters(steam_id, filename, last_seq) VALUES (?1, ?2, ?3)
         ON CONFLICT(steam_id, filename) DO UPDATE SET last_seq = excluded.last_seq",
        params![steam_id, filename, next],
    )?;
    Ok(next)
}

/// Backfill legacy rows that predate `seq_num`. Runs only inside the one-time
/// migration transaction. `pre_restore` rows keep `seq_num = 0`.
fn backfill_seq_nums_tx(conn: &Connection) -> Result<usize> {
    let legacy: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, steam_id, filename FROM snapshots
             WHERE seq_num = 0 AND category != 'pre_restore'
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };
    let n = legacy.len();
    for (row_id, steam_id, filename) in legacy {
        let next = next_seq_tx(conn, &steam_id, &filename)?;
        conn.execute(
            "UPDATE snapshots SET seq_num = ?1 WHERE id = ?2",
            params![next, row_id],
        )?;
    }
    Ok(n)
}

/// Demote every active `pre_restore` except the newest per
/// `(steam_id, filename NOCASE)` group. Winner order: `created_at DESC, id DESC`.
/// Losers get `deleted = 1, deleted_at = anchor_ts`. Returns demoted ids.
fn demote_duplicate_active_restore_points(conn: &Connection, anchor_ts: i64) -> Result<Vec<i64>> {
    let rows: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, steam_id, filename FROM snapshots
             WHERE category = 'pre_restore' AND deleted = 0
             ORDER BY created_at DESC, id DESC",
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = Vec::new();
        for r in mapped {
            out.push(r?);
        }
        out
    };
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut demoted = Vec::new();
    for (id, steam_id, filename) in rows {
        // SQLite NOCASE folds ASCII only; match that exactly.
        let key = (steam_id, filename.to_ascii_lowercase());
        if seen.insert(key) {
            continue;
        }
        conn.execute(
            "UPDATE snapshots SET deleted = 1, deleted_at = ?2 WHERE id = ?1",
            params![id, anchor_ts],
        )?;
        demoted.push(id);
    }
    Ok(demoted)
}

#[derive(Debug, Default)]
struct MigrationReport {
    /// True when this open executed the one-time data repair + version stamp.
    ran_data_repair: bool,
    /// Ids demoted by the one-time multi-active-RP repair.
    demoted_ids: Vec<i64>,
}

const CREATE_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS blobs (
    blob_id TEXT PRIMARY KEY,
    is_keyframe INTEGER NOT NULL,
    raw_size INTEGER NOT NULL,
    stored_size INTEGER NOT NULL,
    raw_hash TEXT NOT NULL,
    base_blob_id TEXT
);

CREATE TABLE IF NOT EXISTS snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq_num INTEGER NOT NULL DEFAULT 0,
    steam_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    title TEXT NOT NULL,
    category TEXT NOT NULL,
    starred INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    raw_size INTEGER NOT NULL,
    stored_size INTEGER NOT NULL,
    raw_hash TEXT NOT NULL,
    blob_id TEXT NOT NULL,
    char_name TEXT,
    char_level INTEGER,
    playtime_secs INTEGER,
    location_name TEXT,
    location_aliases TEXT,
    thumb_path TEXT,
    thumb_size INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_at INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (blob_id) REFERENCES blobs(blob_id)
);

CREATE TABLE IF NOT EXISTS profile_counters (
    steam_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    last_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (steam_id, filename)
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ui_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

const CREATE_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_snapshots_profile
    ON snapshots(steam_id, filename, deleted, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_snapshots_deleted
    ON snapshots(deleted, deleted_at);
";

const CREATE_UNIQUE_RP_INDEX_SQL: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS idx_snapshots_unique_active_restore_point
    ON snapshots(steam_id, filename COLLATE NOCASE)
    WHERE category = 'pre_restore' AND deleted = 0;
";

/// Create/migrate the schema and repair legacy rows in one `BEGIN IMMEDIATE`
/// transaction. Idempotent: once `user_version` and `meta.upgrade_ts` both say
/// the migration ran, no row is re-anchored or demoted again.
fn migrate_and_prepare(conn: &Connection, now: i64) -> Result<MigrationReport> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(CREATE_TABLES_SQL)?;

    // Additive column migration for databases created by older builds.
    for (col, decl) in [
        ("seq_num", "INTEGER NOT NULL DEFAULT 0"),
        ("deleted", "INTEGER NOT NULL DEFAULT 0"),
        ("deleted_at", "INTEGER NOT NULL DEFAULT 0"),
        ("location_name", "TEXT"),
        ("location_aliases", "TEXT"),
        ("thumb_path", "TEXT"),
        ("thumb_size", "INTEGER NOT NULL DEFAULT 0"),
        ("note", "TEXT NOT NULL DEFAULT ''"),
    ] {
        ensure_column(&tx, "snapshots", col, decl)?;
    }
    for (col, decl) in [
        ("is_keyframe", "INTEGER NOT NULL DEFAULT 1"),
        ("raw_size", "INTEGER NOT NULL DEFAULT 0"),
        ("stored_size", "INTEGER NOT NULL DEFAULT 0"),
        ("raw_hash", "TEXT NOT NULL DEFAULT ''"),
        ("base_blob_id", "TEXT"),
    ] {
        ensure_column(&tx, "blobs", col, decl)?;
    }
    tx.execute_batch(CREATE_INDEXES_SQL)?;

    let pre_version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let existing_rows: i64 = tx.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))?;
    let prev_upgrade_ts: Option<i64> =
        meta_get_conn(&tx, META_UPGRADE_TS)?.and_then(|s| s.trim().parse::<i64>().ok());
    let prev_schema: Option<i64> =
        meta_get_conn(&tx, META_SCHEMA_VERSION)?.and_then(|s| s.trim().parse::<i64>().ok());
    let already_migrated = pre_version >= SCHEMA_VERSION
        && prev_upgrade_ts.is_some()
        && prev_schema.unwrap_or(0) >= SCHEMA_VERSION;

    let mut report = MigrationReport::default();

    if !already_migrated {
        let t0 = now;
        // 1. Old multiple active restore points: keep `created_at DESC, id DESC`
        //    winner per (steam_id, filename NOCASE); demote the rest to the bin at T0.
        report.demoted_ids = demote_duplicate_active_restore_points(&tx, t0)?;
        // 2. Old deleted rows get a fresh 30-day window anchored at T0:
        //    deleted_at = max(old deleted_at, T0).
        tx.execute(
            "UPDATE snapshots SET deleted_at = ?1 WHERE deleted = 1 AND deleted_at < ?1",
            params![t0],
        )?;
        // 3. Active rows never carry a deleted_at.
        tx.execute(
            "UPDATE snapshots SET deleted_at = 0 WHERE deleted = 0 AND deleted_at != 0",
            [],
        )?;
        // 4. Legacy rows without a sequence number get one (non-pre_restore only).
        backfill_seq_nums_tx(&tx)?;
        // 5. Persist the migration anchor + one-time notice marker.
        meta_set_conn(&tx, META_SCHEMA_VERSION, &SCHEMA_VERSION.to_string())?;
        meta_set_conn(&tx, META_UPGRADE_TS, &t0.to_string())?;
        meta_set_conn(&tx, META_RETENTION_ANCHOR, &t0.to_string())?;
        let notice = if existing_rows > 0 { "1" } else { "0" };
        meta_set_conn(&tx, META_MIGRATION_NOTICE_PENDING, notice)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        report.ran_data_repair = true;
    } else {
        // Repair a missing notice marker for a migrated DB (idempotent, no re-anchor).
        if meta_get_conn(&tx, META_MIGRATION_NOTICE_PENDING)?.is_none() {
            meta_set_conn(&tx, META_MIGRATION_NOTICE_PENDING, "0")?;
        }
    }

    // Unique active restore point index: repair any residual duplicates first,
    // then create the partial unique index (idempotent).
    let idx_exists: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
        params![UNIQUE_RP_INDEX],
        |r| r.get(0),
    )?;
    if idx_exists == 0 {
        let anchor = prev_upgrade_ts.unwrap_or(now);
        let extra = demote_duplicate_active_restore_points(&tx, anchor)?;
        if report.demoted_ids.is_empty() {
            report.demoted_ids = extra;
        }
        tx.execute_batch(CREATE_UNIQUE_RP_INDEX_SQL)?;
    }

    tx.commit()?;
    Ok(report)
}

#[derive(Debug, Clone)]
struct LightRow {
    id: i64,
    raw_hash: String,
    deleted: bool,
    deleted_at: i64,
    thumb_path: Option<String>,
}

/// Persistent vault handle. One `Vault` owns one SQLite connection; callers
/// serialize writes externally (service-level writer lock).
pub struct Vault {
    root: PathBuf,
    conn: Connection,
    clock: Arc<dyn Clock>,
    warnings: Mutex<Vec<String>>,
}

/// How `open_internal` is being entered. Blob validation (dropping rows whose
/// payload file is missing) is only performed when the catalogue was just
/// restored from a backup — a healthy open never silently discards rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenMode {
    Normal,
    /// Catalogue was restored from `index.db.bak`/`.bak.1`: apply tombstones,
    /// normalize and validate blob existence (missing rows dropped + warning).
    AfterBackupRecovery,
    /// No usable backup: rebuild an empty catalogue but keep blobs/thumbs on disk
    /// (they are the only remaining data).
    EmptyRebuild,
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

    fn open_internal(root: &Path, clock: Arc<dyn Clock>, mode: OpenMode) -> Result<Self> {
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
        conn.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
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
        conn.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;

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
    fn recover_broken_index(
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

    fn refresh_backup_best_effort(&self) {
        if let Err(e) = self.backup_index() {
            self.record_warning(&format!("索引备份刷新失败：{e}"));
        }
    }

    // ------------------------------------------------------------------
    // Warnings
    // ------------------------------------------------------------------

    fn record_warning(&self, msg: &str) {
        eprintln!("[gracevault-storage] {msg}");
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
    fn migrate_legacy_thumb_extensions(&self) -> Result<usize> {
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
    fn backfill_thumb_sizes(&self) -> Result<usize> {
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
    fn apply_tombstones_inner(&self) -> Result<Vec<i64>> {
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
    fn enforce_snapshot_id_floor(&self) -> Result<(i64, bool)> {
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
    fn validate_blobs(&self) -> Result<usize> {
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
    fn cleanup_orphan_files(&self, preserve_orphans: bool) -> Result<usize> {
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
    // Snapshot creation (transactional; blob first, then rows, then commit)
    // ------------------------------------------------------------------

    fn new_blob_id(&self, raw_hash: &str) -> String {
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
    fn store_blob_tx(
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
    fn insert_snapshot_tx(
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

    fn query_records(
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

    fn get_light_row(&self, id: i64) -> Result<Option<LightRow>> {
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
    fn hard_delete_rows(&self, ids: &[i64], reason: &str) -> Result<PurgeOutcome> {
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
        let index_bytes: u64 = ["index.db", "index.db-wal", "index.db-shm"]
            .iter()
            .filter_map(|f| fs::metadata(self.root.join(f)).ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .fold(0u64, u64::saturating_add);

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
        let db_bytes: u64 = ["index.db", "index.db-wal", "index.db-shm"]
            .iter()
            .filter_map(|f| fs::metadata(self.root.join(f)).ok())
            .map(|m| m.len())
            .sum();
        blob_bytes.max(0) as u64 + thumb_bytes.max(0) as u64 + db_bytes
    }
}

/// Sum lengths of regular files directly inside `dir`; returns `0` if the
/// directory is missing or unreadable.
fn dir_file_bytes(dir: &Path) -> u64 {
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

#[cfg(test)]
mod tests;

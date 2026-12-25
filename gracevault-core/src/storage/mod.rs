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

mod blobs;
mod maintenance;
mod mutations;
mod recovery;
mod schema;
mod snapshots;

pub use blobs::{
    atomic_write, atomic_write_preserving_readonly, compress_delta, compress_keyframe,
    decompress_delta, decompress_keyframe,
};

use crate::clock::Clock;
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use thiserror::Error;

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
            StorageError::Sql(e) => recovery::is_corruption_sql_error(e),
            _ => false,
        }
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
fn default_auto_backup_enabled() -> bool {
    true
}
fn default_interval_minutes() -> u32 {
    10
}
fn default_max_keep() -> u32 {
    30
}

use std::collections::BTreeMap;

/// Normalized key for per-profile launch path overrides (`{steam_id}/{filename_lower}`).
pub fn profile_launch_key(steam_id: &str, filename: &str) -> String {
    format!("{}/{}", steam_id.trim(), filename.trim().to_ascii_lowercase())
}

/// True when `filename` is the vanilla Elden Ring save file (`ER0000.sl2`, case-insensitive).
pub fn is_vanilla_save_filename(filename: &str) -> bool {
    filename.trim().eq_ignore_ascii_case("ER0000.sl2")
}

/// Trim whitespace and repeatedly strip matching outer double/single quotes.
pub fn normalize_launch_path_value(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let before = s;
        s = s.trim();
        let bytes = s.as_bytes();
        if bytes.len() >= 2 {
            let first = bytes[0];
            let last = bytes[bytes.len() - 1];
            if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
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
    /// Per-profile game launch executable/script overrides keyed by
    /// [`profile_launch_key`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profile_launch_paths: BTreeMap<String, String>,
}

impl AppSettings {
    /// Bound launch path explicitly stored for `(steam_id, filename)`.
    pub fn launch_path_for_profile(&self, steam_id: &str, filename: &str) -> Option<&str> {
        let key = profile_launch_key(steam_id, filename);
        self.profile_launch_paths
            .get(&key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Set or clear the launch path override for `(steam_id, filename)`.
    pub fn set_launch_path_for_profile(&mut self, steam_id: &str, filename: &str, path: String) {
        let key = profile_launch_key(steam_id, filename);
        let cleaned = normalize_launch_path_value(&path);
        if cleaned.is_empty() {
            self.profile_launch_paths.remove(&key);
        } else {
            self.profile_launch_paths.insert(key, cleaned);
        }
    }

    /// Launch path displayed for `(steam_id, filename)`, falling back to the
    /// legacy global `game_launch_path` only for vanilla `ER0000.sl2`.
    pub fn display_launch_path_for_profile(&self, steam_id: &str, filename: &str) -> Option<&str> {
        if let Some(p) = self.launch_path_for_profile(steam_id, filename) {
            return Some(p);
        }
        if is_vanilla_save_filename(filename) {
            let global = self.game_launch_path.trim();
            if !global.is_empty() {
                return Some(global);
            }
        }
        None
    }

    /// Resolve the configured launch path string for the active profile.
    ///
    /// Mod saves (anything other than `ER0000.sl2`) never fall back to the
    /// global vanilla path or Steam auto-detection; they return `Err` with an
    /// actionable Chinese message until explicitly bound.
    pub fn resolved_configured_launch_path(
        &self,
        active_profile: Option<(&str, &str)>,
    ) -> std::result::Result<String, String> {
        match active_profile {
            Some((steam_id, filename)) => {
                if let Some(p) = self.launch_path_for_profile(steam_id, filename) {
                    Ok(p.to_string())
                } else if !is_vanilla_save_filename(filename) {
                    Err(format!(
                        "当前存档为 Mod 存档（{filename}），请先为其绑定对应的启动程序"
                    ))
                } else {
                    Ok(self.game_launch_path.clone())
                }
            }
            None => Ok(self.game_launch_path.clone()),
        }
    }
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
            profile_launch_paths: BTreeMap::new(),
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


#[cfg(test)]
mod tests;

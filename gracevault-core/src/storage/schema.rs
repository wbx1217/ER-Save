//! SQLite schema helpers, migrations, and restore-point normalization.

use super::{
    Result, SnapshotRecord, META_MIGRATION_NOTICE_PENDING, META_RETENTION_ANCHOR,
    META_SCHEMA_VERSION, META_UPGRADE_TS, SCHEMA_VERSION, UNIQUE_RP_INDEX,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Small SQL helpers
// ---------------------------------------------------------------------------

pub(super) const SNAPSHOT_COLS: &str =
    "id, seq_num, steam_id, filename, title, category, starred, created_at, \
raw_size, stored_size, raw_hash, char_name, char_level, playtime_secs, location_name, \
location_aliases, thumb_path, note, deleted, deleted_at";

pub(super) fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRecord> {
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

pub(super) fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub(super) fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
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
pub(super) fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<bool> {
    let cols = table_columns(conn, table)?;
    if cols.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        return Ok(false);
    }
    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
    Ok(true)
}

pub(super) fn meta_get_conn(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

pub(super) fn meta_set_conn(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(super) fn unique_path_in_dir(dir: &Path, base: &str) -> PathBuf {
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
pub(super) fn sync_file(path: &Path) -> Result<()> {
    let f = fs::OpenOptions::new().write(true).open(path)?;
    f.sync_all()?;
    Ok(())
}

pub(super) fn vacuum_pre_migration_backup(conn: &Connection, root: &Path, ts: i64) -> Result<PathBuf> {
    let base = format!("index.db.pre-migration-{ts}.bak");
    let dest = unique_path_in_dir(root, &base);
    conn.execute(
        "VACUUM INTO ?1",
        params![dest.to_string_lossy().to_string()],
    )?;
    Ok(dest)
}

pub(super) fn next_seq_tx(conn: &Connection, steam_id: &str, filename: &str) -> Result<i64> {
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
pub(super) fn backfill_seq_nums_tx(conn: &Connection) -> Result<usize> {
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
pub(super) fn demote_duplicate_active_restore_points(conn: &Connection, anchor_ts: i64) -> Result<Vec<i64>> {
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
pub(super) struct MigrationReport {
    /// True when this open executed the one-time data repair + version stamp.
    pub(super) ran_data_repair: bool,
    /// Ids demoted by the one-time multi-active-RP repair.
    pub(super) demoted_ids: Vec<i64>,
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

pub(super) const CREATE_UNIQUE_RP_INDEX_SQL: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS idx_snapshots_unique_active_restore_point
    ON snapshots(steam_id, filename COLLATE NOCASE)
    WHERE category = 'pre_restore' AND deleted = 0;
";

/// Create/migrate the schema and repair legacy rows in one `BEGIN IMMEDIATE`
/// transaction. Idempotent: once `user_version` and `meta.upgrade_ts` both say
/// the migration ran, no row is re-anchored or demoted again.
pub(super) fn migrate_and_prepare(conn: &Connection, now: i64) -> Result<MigrationReport> {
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
pub(super) struct LightRow {
    pub(super) id: i64,
    pub(super) raw_hash: String,
    pub(super) deleted: bool,
    pub(super) deleted_at: i64,
    pub(super) thumb_path: Option<String>,
}

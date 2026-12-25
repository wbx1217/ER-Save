//! Independent Batch 1 migration / compatibility / recovery tests (task-10).
//!
//! Scope: this file only (`migration/gracevault-core/tests/migration_b1.rs`).
//!
//! Rules honoured here:
//! - Purpose-built legacy databases use the pre-B1 schema (no `note`, old
//!   `user_version = 0`) and genuine Zstd keyframes for their blobs, so migrated
//!   rows remain byte-readable.
//! - All clocks are injected (`FakeClock`); no test sleeps or uses OS temp.
//! - Every sandbox is removed on drop (read-only attributes are cleared first).
//! - No real vault / %APPDATA% / registry is touched; the old Tauri app is never
//!   executed (its autostart test writes real HKCU and old rules are retired by
//!   design, see the `old_ten_second...` test at the bottom).

use gracevault_core::clock::{Clock, FakeClock};
use gracevault_core::storage::*;
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const T0: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const SID_A: &str = "76561198000000001";
const SID_B: &str = "76561198000000002";
const FILE: &str = "ER0000.sl2";

// ---------------------------------------------------------------------------
// Sandbox + generic file helpers
// ---------------------------------------------------------------------------

static SANDBOX_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_writable_tree(path: &Path) {
    if let Ok(md) = fs::metadata(path) {
        if md.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    make_writable_tree(&entry.path());
                }
            }
        }
        let mut perms = md.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// Unique directory under `<crate>/target/test-tmp/`; removed on drop.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp");
        fs::create_dir_all(&base).expect("create target/test-tmp");
        let root = base.join(format!(
            "migration_b1_{}_{}_{}",
            tag,
            std::process::id(),
            SANDBOX_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        if root.exists() {
            make_writable_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        fs::create_dir_all(&root).unwrap();
        Sandbox { root }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    /// Create (or reuse) a subdirectory of this sandbox.
    fn dir(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        fs::create_dir_all(&p).unwrap();
        p
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        make_writable_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_all(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), &to).unwrap();
        }
    }
}

fn tree_fingerprint(root: &Path) -> String {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    let mut hasher = blake3::Hasher::new();
    for f in files {
        let rel = f
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(&f).unwrap();
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    hasher.finalize().to_hex().to_string()
}

fn file_fingerprint(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    blake3::hash(&bytes).to_hex().to_string()
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn quarantine_names(root: &Path) -> Vec<String> {
    dir_names(root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.corrupt-") || n.contains(".unusable-"))
        .collect()
}

fn set_readonly(path: &Path, readonly: bool) {
    let mut perms = fs::metadata(path)
        .unwrap_or_else(|e| panic!("metadata {}: {e}", path.display()))
        .permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms).unwrap();
}

/// Minimal Win32 helper used only by the GC-failure test. On current Windows,
/// Rust's `fs::remove_file` may delete read-only files, so a read-only attribute
/// is not a reliable unlink failure. Holding the blob open with `dwShareMode = 0`
/// makes any concurrent `DeleteFileW` fail with a sharing violation while the
/// file remains a real regular `.zst` file on disk.
#[cfg(windows)]
mod win_no_share {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lpfilename: *const u16,
            dwdesiredaccess: u32,
            dwsharemode: u32,
            lpsecurityattributes: *mut c_void,
            dwcreationdisposition: u32,
            dwflagsandattributes: u32,
            htemplatefile: *mut c_void,
        ) -> *mut c_void;
        fn CloseHandle(hobject: *mut c_void) -> i32;
    }

    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;

    pub struct NoShareHandle(*mut c_void);

    impl Drop for NoShareHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub fn open_no_share(path: &Path) -> NoShareHandle {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        const GENERIC_READ: u32 = 0x8000_0000;
        const OPEN_EXISTING: u32 = 3;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                0,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        assert!(
            !handle.is_null() && handle != INVALID_HANDLE_VALUE,
            "CreateFileW(no-share) failed for {}",
            path.display()
        );
        NoShareHandle(handle)
    }
}

fn create_cat(v: &Vault, title: &str, category: &str, raw: &[u8]) -> SnapshotRecord {
    v.create_snapshot(
        SID_A,
        FILE,
        title,
        category,
        false,
        raw,
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap_or_else(|e| panic!("create_snapshot({title}): {e}"))
    .unwrap_or_else(|| panic!("create_snapshot({title}) returned None without skip_if_unchanged"))
}

fn create_manual(v: &Vault, title: &str, raw: &[u8]) -> SnapshotRecord {
    create_cat(v, title, "manual", raw)
}

// ---------------------------------------------------------------------------
// Read-only SQLite inspection helpers (used on backups / closed databases)
// ---------------------------------------------------------------------------

fn open_ro(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap_or_else(|e| panic!("open read-only {}: {e}", db.display()))
}

fn db_user_version(db: &Path) -> i64 {
    open_ro(db)
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn db_journal_mode(db: &Path) -> String {
    open_ro(db)
        .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
        .unwrap()
        .to_ascii_lowercase()
}

fn db_integrity_ok(db: &Path) -> bool {
    let s: String = open_ro(db)
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    s.eq_ignore_ascii_case("ok")
}

fn db_has_col(db: &Path, table: &str, col: &str) -> bool {
    let conn = open_ro(db);
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    cols.iter().any(|c| c.eq_ignore_ascii_case(col))
}

fn db_ids(db: &Path) -> Vec<i64> {
    let conn = open_ro(db);
    let mut stmt = conn
        .prepare("SELECT id FROM snapshots ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, i64>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    rows
}

fn db_has_row(db: &Path, id: i64) -> bool {
    let conn = open_ro(db);
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .unwrap();
    n > 0
}

fn db_snapshot_count(db: &Path) -> i64 {
    open_ro(db)
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap()
}

fn db_i64_for_row(db: &Path, column: &str, id: i64) -> i64 {
    let conn = open_ro(db);
    conn.query_row(
        &format!("SELECT {column} FROM snapshots WHERE id = ?1"),
        params![id],
        |r| r.get(0),
    )
    .unwrap()
}

fn db_text_for_row(db: &Path, column: &str, id: i64) -> Option<String> {
    let conn = open_ro(db);
    conn.query_row(
        &format!("SELECT {column} FROM snapshots WHERE id = ?1"),
        params![id],
        |r| r.get(0),
    )
    .unwrap()
}

fn db_active_rp_ids(db: &Path, steam_id: &str, filename: &str) -> Vec<i64> {
    let conn = open_ro(db);
    let mut stmt = conn
        .prepare(
            "SELECT id FROM snapshots
             WHERE steam_id = ?1 AND filename = ?2 COLLATE NOCASE
               AND category = 'pre_restore' AND deleted = 0
             ORDER BY created_at DESC, id DESC",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![steam_id, filename], |r| r.get::<_, i64>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    rows
}

fn db_tables(db: &Path) -> Vec<String> {
    let conn = open_ro(db);
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    rows
}

fn unique_index_sql(conn: &Connection) -> Option<String> {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
        params![UNIQUE_RP_INDEX],
        |r| r.get(0),
    )
    .optional()
    .unwrap()
}

fn assert_unique_index_sql(sql: &str, ctx: &str) {
    let lower = sql.to_ascii_lowercase();
    assert!(
        lower.contains("unique index"),
        "{ctx}: not a UNIQUE INDEX: {sql}"
    );
    assert!(
        lower.contains("pre_restore"),
        "{ctx}: missing pre_restore predicate: {sql}"
    );
    assert!(
        lower.contains("deleted = 0") || lower.contains("deleted=0"),
        "{ctx}: missing deleted = 0 predicate: {sql}"
    );
    assert!(
        lower.contains("collate nocase"),
        "{ctx}: missing COLLATE NOCASE: {sql}"
    );
}

fn assert_unique_rp_index(db: &Path) {
    let conn = open_ro(db);
    let sql = unique_index_sql(&conn)
        .unwrap_or_else(|| panic!("missing unique restore-point index in {}", db.display()));
    assert_unique_index_sql(&sql, &db.display().to_string());
}

#[allow(dead_code)]
fn settings_json_from_conn(conn: &Connection) -> String {
    conn.query_row(
        "SELECT value FROM settings WHERE key = 'app_settings'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[allow(dead_code)]
fn settings_json_from_db(db: &Path) -> Option<String> {
    open_ro(db)
        .query_row(
            "SELECT value FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap()
}

// ---------------------------------------------------------------------------
// Purpose-built legacy databases (no note column, user_version = 0, real blobs)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct LegacySchema {
    deleted_at: bool,
    thumb_size: bool,
    location: bool,
    blobs_base: bool,
}

/// Seed-like pre-B1 schema: has deleted_at / thumb_size / location columns and
/// blob `base_blob_id`, but no `note`.
const LEGACY_SEED_LIKE: LegacySchema = LegacySchema {
    deleted_at: true,
    thumb_size: true,
    location: true,
    blobs_base: true,
};

/// Oldest schema: no deleted_at, note, thumb_size, location columns or blob base.
const LEGACY_OLDEST: LegacySchema = LegacySchema {
    deleted_at: false,
    thumb_size: false,
    location: false,
    blobs_base: false,
};

struct LegacyDb {
    root: PathBuf,
    conn: Connection,
    schema: LegacySchema,
}

impl LegacyDb {
    fn create(root: &Path, schema: LegacySchema) -> Self {
        fs::create_dir_all(root.join("blobs")).unwrap();
        fs::create_dir_all(root.join("thumbs")).unwrap();
        let conn = Connection::open(root.join("index.db")).unwrap();
        let mut snap_ddl = String::from(
            "id INTEGER PRIMARY KEY AUTOINCREMENT,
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
             thumb_path TEXT,",
        );
        if schema.location {
            snap_ddl.push_str(" location_name TEXT, location_aliases TEXT,");
        }
        if schema.thumb_size {
            snap_ddl.push_str(" thumb_size INTEGER NOT NULL DEFAULT 0,");
        }
        snap_ddl.push_str(" deleted INTEGER NOT NULL DEFAULT 0");
        if schema.deleted_at {
            snap_ddl.push_str(", deleted_at INTEGER NOT NULL DEFAULT 0");
        }
        let blobs_base = if schema.blobs_base {
            ", base_blob_id TEXT"
        } else {
            ""
        };
        let sql = format!(
            "CREATE TABLE blobs (
                blob_id TEXT PRIMARY KEY,
                is_keyframe INTEGER NOT NULL,
                raw_size INTEGER NOT NULL,
                stored_size INTEGER NOT NULL,
                raw_hash TEXT NOT NULL{blobs_base}
             );
             CREATE TABLE snapshots ({snap_ddl});
             CREATE TABLE profile_counters (
                steam_id TEXT NOT NULL, filename TEXT NOT NULL,
                last_seq INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (steam_id, filename)
             );
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);"
        );
        conn.execute_batch(&sql).unwrap();
        LegacyDb {
            root: root.to_path_buf(),
            conn,
            schema,
        }
    }

    /// Add a legacy row with sensible defaults: RP rows use seq 0, other rows
    /// use their id as an existing seq number (so only explicitly `seq_num=0`
    /// rows participate in the legacy backfill), unstarred, no thumbnail.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        id: i64,
        steam: &str,
        filename: &str,
        title: &str,
        category: &str,
        created_at: i64,
        deleted: i64,
        deleted_at: i64,
        raw: &[u8],
    ) -> String {
        let seq_num = if category == "pre_restore" { 0 } else { id };
        self.add_full(
            id, seq_num, steam, filename, title, category, 0, created_at, deleted, deleted_at,
            None, raw,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn add_full(
        &self,
        id: i64,
        seq_num: i64,
        steam: &str,
        filename: &str,
        title: &str,
        category: &str,
        starred: i64,
        created_at: i64,
        deleted: i64,
        deleted_at: i64,
        thumb: Option<&str>,
        raw: &[u8],
    ) -> String {
        let hash = blake3::hash(raw).to_hex().to_string();
        let blob_id = format!("legacyblob{id}");
        // A real Zstd keyframe so `read_snapshot_bytes` works after migration.
        let stored = compress_keyframe(raw).unwrap();
        fs::write(
            self.root.join("blobs").join(format!("{blob_id}.zst")),
            &stored,
        )
        .unwrap();
        if self.schema.blobs_base {
            self.conn
                .execute(
                    "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
                     VALUES (?1, 1, ?2, ?3, ?4, NULL)",
                    params![blob_id, raw.len() as i64, stored.len() as i64, hash],
                )
                .unwrap();
        } else {
            self.conn
                .execute(
                    "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash)
                     VALUES (?1, 1, ?2, ?3, ?4)",
                    params![blob_id, raw.len() as i64, stored.len() as i64, hash],
                )
                .unwrap();
        }

        let mut cols: Vec<&str> = vec![
            "id",
            "seq_num",
            "steam_id",
            "filename",
            "title",
            "category",
            "starred",
            "created_at",
            "raw_size",
            "stored_size",
            "raw_hash",
            "blob_id",
            "char_name",
            "char_level",
            "playtime_secs",
            "thumb_path",
        ];
        let mut vals: Vec<Value> = vec![
            id.into(),
            seq_num.into(),
            steam.to_string().into(),
            filename.to_string().into(),
            title.to_string().into(),
            category.to_string().into(),
            starred.into(),
            created_at.into(),
            (raw.len() as i64).into(),
            (stored.len() as i64).into(),
            hash.clone().into(),
            blob_id.into(),
            Value::Null,
            Value::Null,
            Value::Null,
            thumb
                .map(|t| Value::Text(t.to_string()))
                .unwrap_or(Value::Null),
        ];
        if self.schema.location {
            cols.push("location_name");
            vals.push(Value::Null);
            cols.push("location_aliases");
            vals.push(Value::Null);
        }
        if self.schema.thumb_size {
            cols.push("thumb_size");
            let size: i64 = thumb
                .and_then(|t| fs::metadata(self.root.join("thumbs").join(t)).ok())
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            vals.push(size.into());
        }
        cols.push("deleted");
        vals.push(deleted.into());
        if self.schema.deleted_at {
            cols.push("deleted_at");
            vals.push(deleted_at.into());
        }
        let placeholders: Vec<String> = (1..=vals.len()).map(|i| format!("?{i}")).collect();
        self.conn
            .execute(
                &format!(
                    "INSERT INTO snapshots({}) VALUES ({})",
                    cols.join(", "),
                    placeholders.join(", ")
                ),
                params_from_iter(vals),
            )
            .unwrap();
        hash
    }

    fn set_counter(&self, steam: &str, filename: &str, last_seq: i64) {
        self.conn
            .execute(
                "INSERT INTO profile_counters(steam_id, filename, last_seq) VALUES (?1, ?2, ?3)
                 ON CONFLICT(steam_id, filename) DO UPDATE SET last_seq = excluded.last_seq",
                params![steam, filename, last_seq],
            )
            .unwrap();
    }

    fn finish(self) {
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let _ = self.conn.close();
    }
}

/// Multi-active-RP legacy database: NOCASE grouping with case-variant filenames,
/// equal `created_at` ties resolved by larger id, a created_at winner in another
/// case group, multiple steam ids, old deleted_at=0 / old / future values, a
/// stale deleted_at on an active row, and legacy seq_num=0 backfill.
/// Also verifies the partial unique index rejects a direct second active RP row
/// and that normal `create_restore_point` still works after migration.
#[test]
fn legacy_multi_active_restore_points_converge_by_nocase_and_tie_break() {
    let sb = Sandbox::new("legacy_multi_rp");
    let root = sb.dir("vault");
    {
        let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
        // Steam A / ER0000.sl2: four active RPs across filename case variants.
        // created_at 1000 tie: ids 101, 102, 104 -> 104 ("er0000.SL2") wins.
        db.add(
            101,
            SID_A,
            FILE,
            "旧RP-101",
            "pre_restore",
            1000,
            0,
            0,
            b"legacy-101",
        );
        db.add(
            102,
            SID_A,
            FILE,
            "旧RP-102",
            "pre_restore",
            1000,
            0,
            0,
            b"legacy-102",
        );
        db.add(
            103,
            SID_A,
            FILE,
            "旧RP-103",
            "pre_restore",
            900,
            0,
            0,
            b"legacy-103",
        );
        db.add(
            104,
            SID_A,
            "er0000.SL2",
            "旧RP-104",
            "pre_restore",
            1000,
            0,
            0,
            b"legacy-104",
        );
        // Another filename of the same steam id: tie -> id 112.
        db.add(
            111,
            SID_A,
            "ER0001.sl2",
            "旧RP-111",
            "pre_restore",
            500,
            0,
            0,
            b"legacy-111",
        );
        db.add(
            112,
            SID_A,
            "ER0001.sl2",
            "旧RP-112",
            "pre_restore",
            500,
            0,
            0,
            b"legacy-112",
        );
        // A second steam id, plain and case-variant groups.
        db.add(
            201,
            SID_B,
            FILE,
            "旧RP-201",
            "pre_restore",
            700,
            0,
            0,
            b"legacy-201",
        );
        db.add(
            202,
            SID_B,
            FILE,
            "旧RP-202",
            "pre_restore",
            800,
            0,
            0,
            b"legacy-202",
        );
        db.add(
            203,
            SID_B,
            "ER0001.sl2",
            "旧RP-203",
            "pre_restore",
            300,
            0,
            0,
            b"legacy-203",
        );
        db.add(
            204,
            SID_B,
            "er0001.sl2",
            "旧RP-204",
            "pre_restore",
            400,
            0,
            0,
            b"legacy-204",
        );
        // Ordinary rows: one keeps seq 5, one is unnumbered (seq 0), plus auto.
        db.add_full(
            121,
            5,
            SID_A,
            FILE,
            "旧手动-121",
            "manual",
            0,
            950,
            0,
            0,
            None,
            b"legacy-121",
        );
        db.add_full(
            122,
            0,
            SID_A,
            FILE,
            "旧手动-122",
            "manual",
            0,
            960,
            0,
            0,
            None,
            b"legacy-122",
        );
        // Old deleted rows: deleted_at=0, old (< T0) and future (> T0).
        db.add(
            131,
            SID_A,
            FILE,
            "旧已删-131",
            "manual",
            980,
            1,
            0,
            b"legacy-131",
        );
        db.add(
            132,
            SID_A,
            FILE,
            "旧已删-132",
            "manual",
            990,
            1,
            T0 - 500,
            b"legacy-132",
        );
        db.add(
            133,
            SID_A,
            FILE,
            "旧已删-133",
            "manual",
            995,
            1,
            T0 + 77,
            b"legacy-133",
        );
        db.add(
            134,
            SID_A,
            FILE,
            "旧已删RP-134",
            "pre_restore",
            400,
            1,
            0,
            b"legacy-134",
        );
        // Active row with a stale deleted_at: migration clears it to 0. Also unnumbered.
        db.add_full(
            135,
            0,
            SID_A,
            FILE,
            "旧手动-135",
            "manual",
            0,
            970,
            0,
            999,
            None,
            b"legacy-135",
        );
        // Unnumbered auto row, created_at=985.
        db.add_full(
            136,
            0,
            SID_A,
            FILE,
            "旧自动-136",
            "auto",
            0,
            985,
            0,
            0,
            None,
            b"legacy-136",
        );
        db.set_counter(SID_A, FILE, 6);
        db.finish();
    }
    let uv0 = db_user_version(&root.join("index.db"));
    assert_eq!(uv0, 0);

    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));
    assert_eq!(
        v.get_meta(META_RETENTION_ANCHOR).unwrap(),
        Some(T0.to_string())
    );
    assert!(v.pending_migration_notice().unwrap());
    let idx_sql =
        unique_index_sql(v.raw_connection()).expect("unique RP index must exist after migration");
    assert_unique_index_sql(&idx_sql, "migrated multi-RP legacy index");

    // --- winners: created_at DESC first, then id DESC, grouped NOCASE --------
    let rp_ids = |steam: &str, file: &str| -> Vec<i64> {
        v.list_restore_points(steam, file)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect()
    };
    assert_eq!(
        rp_ids(SID_A, FILE),
        vec![104],
        "tie broken by larger id in NOCASE group"
    );
    assert_eq!(
        rp_ids(SID_A, "er0000.sl2"),
        vec![104],
        "query spelling must not matter"
    );
    assert_eq!(rp_ids(SID_A, "Er0000.SL2"), vec![104]);
    assert_eq!(
        rp_ids(SID_A, "ER0001.sl2"),
        vec![112],
        "tie -> larger id 112"
    );
    assert_eq!(rp_ids(SID_B, FILE), vec![202], "created_at winner 202");
    assert_eq!(
        rp_ids(SID_B, "ER0001.sl2"),
        vec![204],
        "case-variant group, tie -> 204"
    );
    assert_eq!(rp_ids(SID_B, "er0001.SL2"), vec![204]);
    for (id, title) in [
        (104, "旧RP-104"),
        (112, "旧RP-112"),
        (202, "旧RP-202"),
        (204, "旧RP-204"),
    ] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(!r.deleted, "winner {id} must stay active");
        assert_eq!(r.deleted_at, 0);
        assert_eq!(r.category, "pre_restore");
        assert_eq!(r.seq_num, 0, "pre_restore keeps seq 0");
        assert_eq!(r.title, title, "old RP title preserved");
        assert_eq!(r.note, "");
    }
    let losers = [
        (101, "旧RP-101"),
        (102, "旧RP-102"),
        (103, "旧RP-103"),
        (201, "旧RP-201"),
        (203, "旧RP-203"),
    ];
    for (id, title) in losers {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(r.deleted, "loser RP {id} must be demoted");
        assert_eq!(r.deleted_at, T0, "demoted RP {id} anchored at T0");
        assert_eq!(
            r.category, "pre_restore",
            "demotion keeps category pre_restore"
        );
        assert_eq!(r.title, title);
        assert_eq!(r.note, "");
        assert_eq!(r.seq_num, 0);
    }

    // --- old deleted rows: deleted_at = max(old, T0); active stale deleted_at cleared
    for (id, expected) in [(131, T0), (132, T0), (133, T0 + 77), (134, T0)] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(r.deleted, "old deleted row {id} must be preserved");
        assert_eq!(r.deleted_at, expected, "old deleted row {id} anchor");
        assert_eq!(r.note, "");
    }
    let r135 = v.get_snapshot_record(135).unwrap();
    assert!(!r135.deleted);
    assert_eq!(
        r135.deleted_at, 0,
        "active rows never carry deleted_at after migration"
    );
    let r136 = v.get_snapshot_record(136).unwrap();
    assert!(!r136.deleted);
    assert_eq!(r136.deleted_at, 0);

    // --- legacy seq_num backfill for seq_num=0 non-RP rows (created_at, id order)
    assert_eq!(
        v.get_snapshot_record(121).unwrap().seq_num,
        5,
        "existing seq stays"
    );
    assert_eq!(
        v.get_snapshot_record(122).unwrap().seq_num,
        7,
        "first unnumbered row -> counter 6+1"
    );
    assert_eq!(v.get_snapshot_record(135).unwrap().seq_num, 8);
    assert_eq!(v.get_snapshot_record(136).unwrap().seq_num, 9);

    // --- list views -----------------------------------------------------------
    let all_a = v.list_all_snapshots(SID_A, "er0000.sl2").unwrap();
    assert_eq!(
        all_a.len(),
        12,
        "12 rows for steam A / ER0000.sl2 across case variants"
    );
    let mut ids_a: Vec<i64> = all_a.iter().map(|r| r.id).collect();
    ids_a.sort();
    assert_eq!(
        ids_a,
        vec![101, 102, 103, 104, 121, 122, 131, 132, 133, 134, 135, 136]
    );
    let active_a = v.list_snapshots(SID_A, FILE).unwrap();
    assert_eq!(
        active_a.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![136, 135, 122, 121],
        "active list sorted created_at DESC, id DESC"
    );
    for r in &active_a {
        assert!(!r.deleted);
        assert_ne!(r.category, "pre_restore");
    }
    let deleted_a = v.list_deleted_snapshots(SID_A, FILE).unwrap();
    assert_eq!(
        deleted_a
            .iter()
            .map(|r| (r.id, r.deleted_at))
            .collect::<Vec<_>>(),
        vec![
            (133, T0 + 77),
            (134, T0),
            (132, T0),
            (131, T0),
            (103, T0),
            (102, T0),
            (101, T0)
        ],
        "deleted list ordered deleted_at DESC, id DESC; demoted RPs included"
    );
    assert_eq!(
        db_snapshot_count(&root.join("index.db")),
        18,
        "18 legacy rows, none lost"
    );

    // --- .bak and .bak.1 reflect the normalized migrated data -----------------
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(p.is_file(), "{name} missing");
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION, "{name} user_version");
        assert_unique_rp_index(&p);
        assert_eq!(db_snapshot_count(&p), 18, "{name} row count");
        assert_eq!(
            db_active_rp_ids(&p, SID_A, FILE),
            vec![104],
            "{name} A/{FILE} active RP"
        );
        assert_eq!(
            db_active_rp_ids(&p, SID_B, "ER0001.sl2"),
            vec![204],
            "{name} B/ER0001 active RP"
        );
        assert_eq!(db_i64_for_row(&p, "deleted", 101), 1);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 101), T0);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 133), T0 + 77);
        assert_eq!(db_i64_for_row(&p, "deleted", 135), 0);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 135), 0);
    }

    // --- the partial unique index really rejects a second active RP -----------
    let insert_duplicate = |filename: &str| -> rusqlite::Result<usize> {
        v.raw_connection().execute(
            "INSERT INTO snapshots
                (seq_num, steam_id, filename, title, category, starred, created_at, raw_size,
                 stored_size, raw_hash, blob_id, deleted, deleted_at, note)
             VALUES (0, ?1, ?2, '冲突RP', 'pre_restore', 0, ?3, 1, 1, 'conflict-hash', 'legacyblob104', 0, 0, '')",
            params![SID_A, filename, T0 + 1],
        )
    };
    for spelling in ["ER0000.sl2", "ER0000.SL2", "eR0000.sL2"] {
        let err = insert_duplicate(spelling)
            .expect_err("second active restore point must violate the unique index");
        match err {
            rusqlite::Error::SqliteFailure(e, msg) => {
                assert_eq!(
                    e.code,
                    rusqlite::ErrorCode::ConstraintViolation,
                    "spelling {spelling}, msg {msg:?}"
                );
            }
            other => panic!("expected SQLite constraint violation, got {other:?}"),
        }
    }
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![104]
    );
    assert_eq!(
        v.list_all_snapshots(SID_A, FILE).unwrap().len(),
        12,
        "rejected inserts must not add rows"
    );

    // --- normal restore-point creation still works after migration ------------
    fake.advance(10);
    let new_rp = v
        .create_restore_point(
            SID_A,
            "Er0000.sl2",
            b"legacy-104-new-current",
            &SaveMetadata::default(),
        )
        .unwrap();
    assert_eq!(new_rp.category, "pre_restore");
    assert_eq!(new_rp.title, RESTORE_POINT_TITLE);
    assert_eq!(new_rp.seq_num, 0);
    assert!(!new_rp.deleted);
    assert_eq!(new_rp.deleted_at, 0);
    assert_eq!(new_rp.created_at, T0 + 10);
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![new_rp.id]
    );
    let old_winner = v.get_snapshot_record(104).unwrap();
    assert!(
        old_winner.deleted,
        "previous active RP 104 must be demoted by create_restore_point"
    );
    assert_eq!(old_winner.deleted_at, T0 + 10);
    assert_eq!(
        v.get_snapshot_record(101).unwrap().deleted_at,
        T0,
        "older demotions are not re-anchored"
    );
    assert_eq!(v.list_all_snapshots(SID_A, FILE).unwrap().len(), 13);
    assert_eq!(
        v.read_snapshot_bytes(new_rp.id).unwrap().2,
        b"legacy-104-new-current"
    );
    drop(v);

    // Reopen one week later: migration state stays put, the RP created after
    // migration keeps its own deleted_at (not T0), active RP unchanged.
    fake.set(T0 + 10 + 7 * DAY);
    let v2 = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(
        v2.upgrade_ts().unwrap(),
        Some(T0),
        "reopen must not re-anchor upgrade_ts"
    );
    assert_eq!(
        v2.get_meta(META_RETENTION_ANCHOR).unwrap(),
        Some(T0.to_string())
    );
    assert_eq!(v2.get_snapshot_record(101).unwrap().deleted_at, T0);
    assert_eq!(v2.get_snapshot_record(104).unwrap().deleted_at, T0 + 10);
    assert_eq!(
        v2.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![new_rp.id]
    );
    assert_eq!(v2.list_all_snapshots(SID_A, FILE).unwrap().len(), 13);
}

/// Oldest schema (no deleted_at / note / thumb_size / location columns and no
/// blob base_blob_id): additive upgrade adds every column, backfills thumb_size
/// and legacy seq numbers, anchors deleted rows at T0, builds the unique index,
/// writes an old-schema pre-migration backup and clean two-generation backups.
#[test]
fn oldest_schema_without_deleted_at_note_thumb_size_is_upgraded_with_pre_migration_backup() {
    let sb = Sandbox::new("oldest_schema");
    let root = sb.dir("vault");
    {
        let db = LegacyDb::create(&root, LEGACY_OLDEST);
        fs::write(root.join("thumbs").join("7.jpg"), vec![0xABu8; 1234]).unwrap();
        db.add_full(
            1,
            0,
            SID_A,
            FILE,
            "旧标题-1",
            "manual",
            0,
            100,
            0,
            0,
            Some("7.jpg"),
            b"oldest-live-1",
        );
        db.add_full(
            2,
            0,
            SID_A,
            FILE,
            "旧标题-2",
            "manual",
            0,
            200,
            0,
            0,
            None,
            b"oldest-live-2",
        );
        db.add_full(
            3,
            0,
            SID_A,
            FILE,
            "旧保护-3",
            "pre_restore",
            0,
            300,
            0,
            0,
            None,
            b"oldest-rp-3",
        );
        db.add_full(
            4,
            0,
            SID_A,
            FILE,
            "旧保护-4",
            "pre_restore",
            0,
            300,
            0,
            0,
            None,
            b"oldest-rp-4",
        );
        db.add_full(
            5,
            0,
            SID_A,
            "er0000.sl2",
            "旧保护-5",
            "pre_restore",
            0,
            350,
            0,
            0,
            None,
            b"oldest-rp-5",
        );
        db.add_full(
            6,
            6,
            SID_A,
            FILE,
            "旧已删-6",
            "manual",
            0,
            400,
            1,
            0,
            None,
            b"oldest-deleted-6",
        );
        db.add_full(
            7,
            7,
            SID_A,
            FILE,
            "旧已删-7",
            "manual",
            0,
            450,
            1,
            0,
            None,
            b"oldest-deleted-7",
        );
        db.add_full(
            8,
            8,
            SID_A,
            FILE,
            "旧已删RP-8",
            "pre_restore",
            0,
            500,
            1,
            0,
            None,
            b"oldest-deleted-rp-8",
        );
        db.finish();
    }
    let legacy = root.join("index.db");
    for col in [
        "note",
        "deleted_at",
        "thumb_size",
        "location_name",
        "location_aliases",
    ] {
        assert!(
            !db_has_col(&legacy, "snapshots", col),
            "oldest fixture must not have {col}"
        );
    }
    assert!(!db_has_col(&legacy, "blobs", "base_blob_id"));
    assert_eq!(db_user_version(&legacy), 0);
    assert_eq!(db_snapshot_count(&legacy), 8);

    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));
    assert_eq!(
        v.get_meta(META_RETENTION_ANCHOR).unwrap(),
        Some(T0.to_string())
    );
    assert!(v.pending_migration_notice().unwrap());
    let idx_sql = unique_index_sql(v.raw_connection()).expect("unique RP index must exist");
    assert_unique_index_sql(&idx_sql, "oldest schema migrated index");

    // New columns were added to the live schema.
    for col in [
        "note",
        "deleted_at",
        "thumb_size",
        "location_name",
        "location_aliases",
    ] {
        assert!(
            db_has_col(&legacy, "snapshots", col),
            "migration must add snapshots.{col}"
        );
    }
    assert!(
        db_has_col(&legacy, "blobs", "base_blob_id"),
        "migration must add blobs.base_blob_id"
    );

    // Row-level expectations.
    let r1 = v.get_snapshot_record(1).unwrap();
    assert_eq!(r1.title, "旧标题-1");
    assert_eq!(r1.note, "");
    assert!(!r1.deleted);
    assert_eq!(r1.deleted_at, 0);
    assert_eq!(
        r1.seq_num, 1,
        "legacy seq_num=0 backfilled in created_at, id order"
    );
    assert!(r1.has_thumb);
    let r2 = v.get_snapshot_record(2).unwrap();
    assert_eq!(r2.seq_num, 2);
    assert!(!r2.has_thumb);
    for (id, title) in [(3, "旧保护-3"), (4, "旧保护-4")] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(r.deleted, "old duplicate active RP {id} demoted");
        assert_eq!(r.deleted_at, T0);
        assert_eq!(r.category, "pre_restore");
        assert_eq!(r.title, title);
        assert_eq!(r.seq_num, 0);
    }
    let r5 = v.get_snapshot_record(5).unwrap();
    assert!(!r5.deleted, "newest RP 5 stays active");
    assert_eq!(r5.deleted_at, 0);
    assert_eq!(r5.seq_num, 0);
    for (id, title, cat) in [
        (6, "旧已删-6", "manual"),
        (7, "旧已删-7", "manual"),
        (8, "旧已删RP-8", "pre_restore"),
    ] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(
            r.deleted,
            "old deleted row {id} must be preserved (not purged at T0)"
        );
        assert_eq!(
            r.deleted_at, T0,
            "added deleted_at defaults 0 -> anchored at T0"
        );
        assert_eq!(r.title, title);
        assert_eq!(r.category, cat);
        assert_eq!(r.note, "");
    }
    assert_eq!(db_active_rp_ids(&legacy, SID_A, FILE), vec![5]);

    // thumb_size backfilled from the existing 1234-byte file; bytes readable.
    assert_eq!(db_i64_for_row(&legacy, "thumb_size", 1), 1234);
    let thumb = v
        .get_thumbnail_bytes(1)
        .unwrap()
        .expect("old thumbnail must stay readable");
    assert_eq!(thumb, vec![0xABu8; 1234]);
    assert!(v.total_disk_usage() >= 1234);
    assert_eq!(v.read_snapshot_bytes(1).unwrap().2, b"oldest-live-1");
    assert_eq!(v.read_snapshot_bytes(5).unwrap().2, b"oldest-rp-5");
    assert_eq!(
        v.read_snapshot_bytes(8).unwrap().2,
        b"oldest-deleted-rp-8",
        "deleted-row bytes remain readable"
    );

    // List views.
    assert_eq!(
        v.list_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![5]
    );
    assert_eq!(
        v.list_deleted_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![8, 7, 6, 4, 3],
        "all five deleted rows have deleted_at=T0, order by id DESC"
    );
    assert_eq!(db_snapshot_count(&legacy), 8);

    // Pre-migration backup: truly old schema with both active RPs still active.
    let pre_names: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(
        pre_names.len(),
        1,
        "one pre-migration backup: {pre_names:?}"
    );
    let pre = root.join(&pre_names[0]);
    assert!(db_integrity_ok(&pre));
    assert_eq!(db_user_version(&pre), 0);
    for col in ["note", "deleted_at", "thumb_size"] {
        assert!(
            !db_has_col(&pre, "snapshots", col),
            "pre-migration backup must not have {col}"
        );
    }
    assert_eq!(db_snapshot_count(&pre), 8);
    assert_eq!(
        db_active_rp_ids(&pre, SID_A, FILE),
        vec![5, 4, 3],
        "backup preserves the legacy 3 active RPs"
    );
    assert_eq!(
        db_i64_for_row(&pre, "deleted", 6),
        1,
        "backup preserves the old deleted row"
    );

    // Both migrated backups.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION);
        assert!(db_has_col(&p, "snapshots", "note"));
        assert_unique_rp_index(&p);
        assert_eq!(db_snapshot_count(&p), 8);
        assert_eq!(db_active_rp_ids(&p, SID_A, FILE), vec![5]);
        assert_eq!(db_i64_for_row(&p, "deleted", 3), 1);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 3), T0);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 6), T0);
    }

    // Reopen next day: nothing re-anchored or re-demoted; no second pre-migration backup.
    drop(v);
    fake.advance(DAY);
    let v2 = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(v2.upgrade_ts().unwrap(), Some(T0));
    assert_eq!(v2.get_snapshot_record(3).unwrap().deleted_at, T0);
    assert_eq!(v2.get_snapshot_record(6).unwrap().deleted_at, T0);
    assert_eq!(db_active_rp_ids(&legacy, SID_A, FILE), vec![5]);
    let pre_now: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(pre_now, pre_names);
}

/// A trigger-injected failure in the migration transaction rolls everything back:
/// original legacy DB is still usable, has no new columns/meta/index, old rows
/// are not demoted/anchored, and a pre-migration backup exists for forensics.
/// Removing the trigger lets the retry migrate cleanly.
#[test]
fn migration_failure_rolls_back_original_db_and_retry_succeeds() {
    let sb = Sandbox::new("legacy_failure_rollback");
    let root = sb.dir("vault");
    {
        let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
        db.add(
            1,
            SID_A,
            FILE,
            "旧保护-1",
            "pre_restore",
            100,
            0,
            0,
            b"rollback-rp-1",
        );
        db.add(
            2,
            SID_A,
            FILE,
            "旧保护-2",
            "pre_restore",
            200,
            0,
            0,
            b"rollback-rp-2",
        );
        db.add(
            3,
            SID_A,
            FILE,
            "旧已删-3",
            "manual",
            300,
            1,
            0,
            b"rollback-deleted-3",
        );
        db.add(
            4,
            SID_A,
            FILE,
            "旧手动-4",
            "manual",
            400,
            0,
            0,
            b"rollback-live-4",
        );
        db.add(
            5,
            SID_A,
            FILE,
            "旧已删-5",
            "manual",
            500,
            1,
            T0 - 100,
            b"rollback-deleted-5",
        );
        db.finish();
    }
    let legacy = root.join("index.db");
    assert_eq!(
        db_journal_mode(&legacy),
        "delete",
        "legacy fixture starts in the old rollback-journal mode"
    );
    {
        let conn = Connection::open(&legacy).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER inject_migration_fail BEFORE UPDATE ON snapshots
             BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
        )
        .unwrap();
    }

    let fake = FakeClock::new(T0);
    let err = match Vault::open_with_clock(&root, Arc::new(fake.clone())) {
        Ok(_) => panic!("migration must fail while the trigger aborts UPDATEs"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("injected migration failure"),
        "error should surface the injected failure: {err}"
    );
    assert!(
        !err.is_corruption(),
        "a failed migration is not index corruption: {err:?}"
    );

    // The original DB is in its legacy logical state after rollback.
    assert_eq!(db_user_version(&legacy), 0, "user_version must roll back");
    // A failed legacy migration must leave the original journal mode untouched
    // (WAL is switched on only after the migration transaction commits).
    assert_eq!(
        db_journal_mode(&legacy),
        "delete",
        "failed migration must not switch the legacy DB to WAL"
    );
    assert!(
        !root.join("index.db-wal").exists() && !root.join("index.db-shm").exists(),
        "failed migration must not leave WAL sidecars behind"
    );
    // LEGACY_SEED_LIKE already has deleted_at / location_*; `note` is the only
    // additive snapshots column for this variant and it must disappear on rollback
    // (new tables and the unique index are checked below).
    assert!(
        !db_has_col(&legacy, "snapshots", "note"),
        "ADD COLUMN snapshots.note must roll back"
    );
    let tables = db_tables(&legacy);
    assert!(
        !tables.iter().any(|t| t == "meta" || t == "ui_state"),
        "new tables must roll back: {tables:?}"
    );
    assert_eq!(db_snapshot_count(&legacy), 5);
    assert_eq!(
        db_active_rp_ids(&legacy, SID_A, FILE),
        vec![2, 1],
        "legacy active RPs must not be demoted"
    );
    assert_eq!(
        db_i64_for_row(&legacy, "deleted_at", 3),
        0,
        "old deleted row must not be anchored"
    );
    assert_eq!(db_i64_for_row(&legacy, "deleted_at", 5), T0 - 100);
    assert_eq!(db_i64_for_row(&legacy, "deleted", 3), 1);
    let idx_after_fail: i64 = open_ro(&legacy)
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            params![UNIQUE_RP_INDEX],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(idx_after_fail, 0, "unique index creation must roll back");
    assert!(
        !root.join(INDEX_BACKUP).exists(),
        "no migrated rolling backup after a failed migration"
    );
    assert!(!root.join(INDEX_BACKUP_PREV).exists());

    // A consistent old-schema pre-migration backup was written outside the transaction.
    let pre_names: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(
        pre_names.len(),
        1,
        "pre-migration backup survives the failed attempt: {pre_names:?}"
    );
    let pre = root.join(&pre_names[0]);
    assert!(db_integrity_ok(&pre));
    assert_eq!(db_user_version(&pre), 0);
    assert!(!db_has_col(&pre, "snapshots", "note"));
    assert_eq!(db_snapshot_count(&pre), 5);
    assert_eq!(db_active_rp_ids(&pre, SID_A, FILE), vec![2, 1]);

    // Drop the injected failure: the same original DB migrates on retry.
    {
        let conn = Connection::open(&legacy).unwrap();
        conn.execute_batch("DROP TRIGGER inject_migration_fail;")
            .unwrap();
    }
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(v.get_snapshot_record(1).unwrap().deleted_at, T0);
    assert_eq!(v.get_snapshot_record(1).unwrap().deleted, true);
    assert_eq!(v.get_snapshot_record(3).unwrap().deleted_at, T0);
    assert_eq!(v.get_snapshot_record(5).unwrap().deleted_at, T0);
    assert!(!v.get_snapshot_record(4).unwrap().deleted);
    assert_eq!(v.get_snapshot_record(4).unwrap().note, "");
    assert_eq!(db_snapshot_count(&legacy), 5, "retry keeps all legacy rows");
    assert_eq!(
        db_journal_mode(&legacy),
        "wal",
        "a successful migration switches to WAL only after commit"
    );
    assert_eq!(v.read_snapshot_bytes(2).unwrap().2, b"rollback-rp-2");
    assert_eq!(v.read_snapshot_bytes(4).unwrap().2, b"rollback-live-4");

    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity after retry");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION);
        assert_eq!(db_snapshot_count(&p), 5);
        assert_eq!(db_active_rp_ids(&p, SID_A, FILE), vec![2]);
    }
    // Every pre-migration backup that exists must remain an old-schema image.
    let pre_after: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert!(
        pre_after.len() >= 1,
        "at least the failed-attempt backup remains: {pre_after:?}"
    );
    for name in &pre_after {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert_eq!(db_user_version(&p), 0, "{name} keeps legacy user_version");
        assert!(
            !db_has_col(&p, "snapshots", "note"),
            "{name} keeps legacy schema"
        );
    }
}

// ---------------------------------------------------------------------------
// Index backup recovery: legacy backup, primary/previous generation, cleanup
// ---------------------------------------------------------------------------

/// Restoring from a **legacy-schema** rolling backup: the copy of the old index
/// placed at `index.db.bak`/`.bak.1` is itself migrated on recovery (T0 anchor,
/// multi-RP normalization, unique index, old deleted rows), the corrupt live
/// index is quarantined, both backups are rewritten migrated, and the recovered
/// rows then follow the same 30-day boundary from T0.
#[test]
fn recovering_from_legacy_bak_migrates_anchors_old_deletes_and_normalizes_restore_points() {
    let sb = Sandbox::new("recover_legacy_bak");
    let root = sb.dir("vault");
    {
        let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
        // Four active RPs in one NOCASE group; created_at 200 tie -> id 4 wins.
        db.add(
            1,
            SID_A,
            FILE,
            "旧RP-1",
            "pre_restore",
            100,
            0,
            0,
            b"legacy-bak-rp-1",
        );
        db.add(
            2,
            SID_A,
            FILE,
            "旧RP-2",
            "pre_restore",
            100,
            0,
            0,
            b"legacy-bak-rp-2",
        );
        db.add(
            3,
            SID_A,
            "er0000.SL2",
            "旧RP-3",
            "pre_restore",
            200,
            0,
            0,
            b"legacy-bak-rp-3",
        );
        db.add(
            4,
            SID_A,
            FILE,
            "旧RP-4",
            "pre_restore",
            200,
            0,
            0,
            b"legacy-bak-rp-4",
        );
        db.add(
            5,
            SID_A,
            FILE,
            "旧手动-5",
            "manual",
            300,
            0,
            0,
            b"legacy-bak-live-5",
        );
        db.add(
            6,
            SID_A,
            FILE,
            "旧已删-6",
            "manual",
            400,
            1,
            0,
            b"legacy-bak-deleted-6",
        );
        db.add(
            7,
            SID_A,
            FILE,
            "旧已删-7",
            "manual",
            450,
            1,
            T0 - 100,
            b"legacy-bak-deleted-7",
        );
        db.add(
            8,
            SID_A,
            FILE,
            "旧已删-8",
            "manual",
            500,
            1,
            T0 + 50,
            b"legacy-bak-deleted-8",
        );
        db.finish();
    }
    // The old DB is the rolling backup image; the live index is corrupt.
    fs::copy(root.join("index.db"), root.join(INDEX_BACKUP)).unwrap();
    fs::copy(root.join("index.db"), root.join(INDEX_BACKUP_PREV)).unwrap();
    let junk = b"corrupt live index for legacy-backup recovery test".to_vec();
    fs::write(root.join("index.db"), &junk).unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let fake = FakeClock::new(T0);
    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.expect("recovery from a legacy-format backup must warn");
    assert!(
        warning.contains(INDEX_BACKUP),
        "warning should name the recovered backup: {warning}"
    );
    assert!(
        warning.contains("index.db.corrupt-"),
        "warning should mention quarantine: {warning}"
    );
    assert!(quarantine_names(&root).len() >= 1);
    let quarantined: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.corrupt-"))
        .collect();
    assert_eq!(
        fs::read(root.join(&quarantined[0])).unwrap(),
        junk,
        "corrupt index kept for forensics"
    );

    // Recovery ran the legacy migration.
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(
        v.upgrade_ts().unwrap(),
        Some(T0),
        "T0 comes from the recovery clock"
    );
    assert_eq!(
        v.get_meta(META_RETENTION_ANCHOR).unwrap(),
        Some(T0.to_string())
    );
    assert!(v.pending_migration_notice().unwrap());
    let idx_sql = unique_index_sql(v.raw_connection())
        .expect("unique index created during recovery migration");
    assert_unique_index_sql(&idx_sql, "recovered legacy backup index");
    // A pre-migration backup of the legacy image exists too.
    let pre_names: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(
        pre_names.len(),
        1,
        "pre-migration backup written for legacy backup recovery: {pre_names:?}"
    );
    let pre = root.join(&pre_names[0]);
    assert!(db_integrity_ok(&pre));
    assert_eq!(db_user_version(&pre), 0);
    assert!(!db_has_col(&pre, "snapshots", "note"));
    assert_eq!(db_snapshot_count(&pre), 8);
    assert_eq!(
        db_active_rp_ids(&pre, SID_A, FILE),
        vec![4, 3, 2, 1],
        "pre-migration image keeps all four legacy active RPs"
    );

    // Normalized data.
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![4]
    );
    assert_eq!(
        v.list_restore_points(SID_A, "ER0000.SL2")
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![4]
    );
    for id in [1, 2, 3] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(r.deleted, "loser RP {id} demoted by recovery migration");
        assert_eq!(r.deleted_at, T0);
        assert_eq!(r.category, "pre_restore");
    }
    for (id, expected) in [(6, T0), (7, T0), (8, T0 + 50)] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(r.deleted);
        assert_eq!(
            r.deleted_at, expected,
            "old deleted row {id} anchored by recovery migration"
        );
    }
    let live5 = v.get_snapshot_record(5).unwrap();
    assert!(!live5.deleted);
    assert_eq!(live5.note, "");
    assert_eq!(db_snapshot_count(&root.join("index.db")), 8);
    assert_eq!(
        v.list_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![5]
    );
    assert_eq!(
        v.list_deleted_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![8, 7, 6, 3, 2, 1],
        "T0+50 row first, T0 rows by id DESC"
    );

    // Both rolling backups are clean migrated images.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity after recovery");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION, "{name} user_version");
        assert!(db_has_col(&p, "snapshots", "note"));
        assert_unique_rp_index(&p);
        assert_eq!(db_snapshot_count(&p), 8);
        assert_eq!(
            db_active_rp_ids(&p, SID_A, FILE),
            vec![4],
            "{name} normalized RP"
        );
        assert_eq!(db_i64_for_row(&p, "deleted_at", 1), T0);
        assert_eq!(db_i64_for_row(&p, "deleted_at", 8), T0 + 50);
    }

    // 30-day boundary from the recovery T0.
    fake.set(T0 + RETENTION_SECS - 1);
    assert!(
        v.cleanup_expired_deleted().unwrap().is_empty(),
        "T0+30d-1 keeps all anchored rows"
    );
    assert_eq!(db_snapshot_count(&root.join("index.db")), 8);
    fake.set(T0 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(
        out.purged_ids,
        vec![1, 2, 3, 6, 7],
        "all rows anchored at T0 expire exactly at T0+30d"
    );
    assert_eq!(
        db_snapshot_count(&root.join("index.db")),
        3,
        "RP 4, manual 5 and future-deleted 8 remain"
    );
    for id in [1, 2, 3, 6, 7] {
        assert!(matches!(
            v.get_snapshot_record(id),
            Err(StorageError::NotFound(_))
        ));
    }
    assert_eq!(v.get_snapshot_record(8).unwrap().deleted_at, T0 + 50);
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![4]
    );
    assert_eq!(v.read_snapshot_bytes(4).unwrap().2, b"legacy-bak-rp-4");
    assert_eq!(v.read_snapshot_bytes(5).unwrap().2, b"legacy-bak-live-5");
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 5);
    assert!(toms
        .iter()
        .all(|t| t.reason == PURGE_REASON_EXPIRED && t.ts == T0 + RETENTION_SECS));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        for id in [1, 2, 3, 6, 7] {
            assert!(
                !db_has_row(&p, id),
                "{name} must not contain expired row {id}"
            );
        }
        assert!(db_has_row(&p, 4) && db_has_row(&p, 5) && db_has_row(&p, 8));
    }

    // The future-anchored row expires at its own T0+50 deadline; the active RP never does.
    fake.set(T0 + 50 + RETENTION_SECS - 1);
    assert!(v.cleanup_expired_deleted().unwrap().is_empty());
    fake.set(T0 + 50 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![8]);
    assert_eq!(db_snapshot_count(&root.join("index.db")), 2);
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![4]
    );
    assert_eq!(v.read_snapshot_bytes(4).unwrap().2, b"legacy-bak-rp-4");
    assert_eq!(v.read_snapshot_bytes(5).unwrap().2, b"legacy-bak-live-5");
}

/// Primary-backup recovery with every repair the recovery path must perform:
/// - a row purged before the backup copy was taken (tombstone) must not resurrect;
/// - a stale backup missing the unique index with two active RPs (case variant)
///   must be normalized (T0 anchor) and the partial unique index recreated;
/// - rows referencing a missing blob row / missing blob file are dropped with warnings;
/// - healthy rows remain readable; both backups are re-seeded clean; the recovered
///   demoted RP is then cleaned exactly at T0+30d without harming the active RP
///   that shares its raw_hash.
#[test]
fn recovery_from_primary_backup_filters_tombstones_normalizes_restore_points_and_drops_missing_blobs(
) {
    let sb = Sandbox::new("recover_primary_repairs");
    let root = sb.dir("vault");
    let stale_dir = sb.dir("stale");
    let fake = FakeClock::new(T0);
    let meta = SaveMetadata::default();
    let (keep, del, rp, stale_path) = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let keep = v
            .create_snapshot(
                SID_A,
                FILE,
                "保留-正常",
                "manual",
                false,
                b"recovery-keep-bytes",
                &meta,
                None,
                false,
            )
            .unwrap()
            .unwrap();
        let del = v
            .create_snapshot(
                SID_A,
                FILE,
                "待彻底删除",
                "manual",
                false,
                b"recovery-deleted-bytes",
                &meta,
                None,
                false,
            )
            .unwrap()
            .unwrap();
        let rp = v
            .create_restore_point(SID_A, FILE, b"recovery-rp-bytes", &meta)
            .unwrap();
        // Stale snapshot of the rolling backup while all three rows exist.
        let stale_path = stale_dir.join("stale_all.db");
        fs::copy(root.join(INDEX_BACKUP), &stale_path).unwrap();
        assert!(
            db_has_row(&stale_path, keep.id)
                && db_has_row(&stale_path, del.id)
                && db_has_row(&stale_path, rp.id)
        );

        fake.advance(5);
        v.soft_delete_snapshot(del.id).unwrap();
        let out = v.purge_snapshot_permanently(del.id).unwrap();
        assert_eq!(out.purged_ids, vec![del.id]);
        assert!(matches!(
            v.get_snapshot_record(del.id),
            Err(StorageError::NotFound(_))
        ));
        assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == del.id));
        assert!(!db_has_row(&root.join(INDEX_BACKUP), del.id));
        assert_eq!(v.list_all_snapshots(SID_A, FILE).unwrap().len(), 2);
        (keep, del, rp, stale_path)
    };

    // Tamper with the stale backup to recreate the pre-repair damage:
    // 1) drop the unique index (backup from an older build / manual damage),
    // 2) add a second active RP with a case-variant filename and older created_at,
    // 3) add a row whose blob row does not exist at all,
    // 4) add a row whose blob row exists but whose .zst file is missing.
    {
        let conn = Connection::open(&stale_path).unwrap();
        // The bundled SQLite enforces declared FOREIGN KEYs by default on this
        // connection; the tampered image deliberately contains a dangling blob_id
        // (the recovery validator is what must drop that row).
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        conn.execute(&format!("DROP INDEX IF EXISTS {UNIQUE_RP_INDEX}"), [])
            .unwrap();
        conn.execute(
            "INSERT INTO snapshots
                (id, seq_num, steam_id, filename, title, category, starred, created_at, raw_size,
                 stored_size, raw_hash, blob_id, thumb_path, thumb_size, deleted, deleted_at, note)
             SELECT 9002, 0, steam_id, 'er0000.SL2', '还原前自动保护', 'pre_restore', 0,
                    created_at - 10, raw_size, stored_size, raw_hash, blob_id, NULL, 0, 0, 0, ''
             FROM snapshots WHERE id = ?1",
            params![rp.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO snapshots
                (id, seq_num, steam_id, filename, title, category, starred, created_at, raw_size,
                 stored_size, raw_hash, blob_id, deleted, deleted_at, note)
             VALUES (9003, 9003, ?1, ?2, '缺blob行', 'manual', 0, ?3, 11, 11, 'hash_missing_row',
                     'no_such_blob_id', 0, 0, '')",
            params![SID_A, FILE, T0 - 20],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
             VALUES ('blob_missing_file', 1, 12, 12, 'hash_missing_file', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO snapshots
                (id, seq_num, steam_id, filename, title, category, starred, created_at, raw_size,
                 stored_size, raw_hash, blob_id, deleted, deleted_at, note)
             VALUES (9004, 9004, ?1, ?2, '缺blob文件行', 'manual', 0, ?3, 12, 12, 'hash_missing_file',
                     'blob_missing_file', 0, 0, '')",
            params![SID_A, FILE, T0 - 30],
        )
        .unwrap();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    assert!(db_integrity_ok(&stale_path));
    assert_eq!(db_snapshot_count(&stale_path), 6);
    assert!(
        unique_index_sql(&open_ro(&stale_path)).is_none(),
        "stale backup must lack the unique index"
    );

    // Corrupt the live index, install the stale backup as primary, make .bak.1 unusable.
    let junk = b"corrupt live index for primary-backup recovery test".to_vec();
    fs::write(root.join("index.db"), &junk).unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::copy(&stale_path, root.join(INDEX_BACKUP)).unwrap();
    fs::write(
        root.join(INDEX_BACKUP_PREV),
        b"previous-generation backup is corrupt too",
    )
    .unwrap();

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(
        warning.contains(INDEX_BACKUP),
        "should recover from the primary backup: {warning}"
    );
    assert!(
        warning.to_lowercase().contains("tombstone"),
        "warning should mention tombstone filtering: {warning}"
    );
    assert!(
        warning.contains("9003"),
        "warning should mention dropped missing-blob row 9003: {warning}"
    );
    assert!(
        warning.contains("9004"),
        "warning should mention dropped missing-blob row 9004: {warning}"
    );
    assert!(
        warning.contains("index.db.corrupt-"),
        "warning should mention quarantine: {warning}"
    );

    // Corrupt live index quarantined with the junk bytes.
    let quarantined: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.corrupt-"))
        .collect();
    assert!(
        !quarantined.is_empty(),
        "corrupt live index must be kept as .corrupt-*"
    );
    assert_eq!(fs::read(root.join(&quarantined[0])).unwrap(), junk);

    // Tombstoned row did not resurrect.
    assert!(
        matches!(
            v.get_snapshot_record(del.id),
            Err(StorageError::NotFound(_))
        ),
        "tombstoned row must be removed after recovery"
    );
    assert!(v
        .list_all_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != del.id));
    assert!(v
        .list_deleted_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != del.id));

    // Missing-blob rows dropped.
    assert!(matches!(
        v.get_snapshot_record(9003),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.get_snapshot_record(9004),
        Err(StorageError::NotFound(_))
    ));

    // Duplicate active RP normalized: rp (created_at T0) beats 9002 (T0-10);
    // because the unique index was missing, the migration repair anchors 9002 at
    // the persisted upgrade_ts T0 (not at "now").
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp.id]
    );
    assert_eq!(
        v.list_restore_points(SID_A, "ER0000.SL2")
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp.id]
    );
    let dup = v.get_snapshot_record(9002).unwrap();
    assert!(
        dup.deleted,
        "duplicate active RP 9002 must be demoted during recovery"
    );
    assert_eq!(
        dup.deleted_at, T0,
        "recovery normalization anchors to persisted T0"
    );
    assert_eq!(dup.category, "pre_restore");
    assert_unique_index_sql(
        &unique_index_sql(v.raw_connection())
            .expect("unique index must be recreated during recovery"),
        "recovered primary backup index",
    );
    let total_rows: i64 = v
        .raw_connection()
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        total_rows, 3,
        "remaining rows: keep + rp + demoted duplicate 9002"
    );
    assert_eq!(v.list_all_snapshots(SID_A, FILE).unwrap().len(), 3);

    // Healthy rows readable.
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"recovery-keep-bytes"
    );
    assert_eq!(
        v.read_snapshot_bytes(rp.id).unwrap().2,
        b"recovery-rp-bytes"
    );
    assert_eq!(
        v.list_deleted_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![9002]
    );

    // Both rolling backups are clean, migrated, normalized images.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity after recovery");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION, "{name} user_version");
        assert_unique_rp_index(&p);
        let ids = db_ids(&p);
        assert_eq!(ids, vec![keep.id, rp.id, 9002], "{name} rows: {ids:?}");
        assert!(
            !db_has_row(&p, del.id),
            "{name} must not contain the tombstoned row"
        );
        assert!(
            !db_has_row(&p, 9003) && !db_has_row(&p, 9004),
            "{name} must not contain missing-blob rows"
        );
    }
    assert_eq!(
        v.read_tombstones().unwrap().len(),
        1,
        "ledger still holds the del tombstone"
    );

    // 30-day normalization of the recovered demoted RP: kept at T0+30d-1,
    // purged at T0+30d; the active RP shares its raw_hash and must remain intact.
    fake.set(T0 + RETENTION_SECS - 1);
    assert!(
        v.cleanup_expired_deleted().unwrap().is_empty(),
        "recovered demoted RP not yet expired at T0+30d-1"
    );
    assert_eq!(v.get_snapshot_record(9002).unwrap().deleted_at, T0);
    fake.set(T0 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(
        out.purged_ids,
        vec![9002],
        "recovered demoted RP expires exactly at T0+30d"
    );
    assert!(matches!(
        v.get_snapshot_record(9002),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp.id]
    );
    assert_eq!(
        v.read_snapshot_bytes(rp.id).unwrap().2,
        b"recovery-rp-bytes",
        "tombstoning 9002 (same raw_hash) must not affect active RP"
    );
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"recovery-keep-bytes"
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(!db_has_row(&p, 9002), "{name} scrubbed of expired 9002");
        assert!(db_has_row(&p, keep.id) && db_has_row(&p, rp.id));
    }
    drop(v);

    // Healthy reopen: no warning, no new quarantine, data stable.
    let corrupt_before = quarantine_names(&root);
    let (v2, warning2) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning2.is_none(),
        "healthy reopened vault must not warn: {warning2:?}"
    );
    assert_eq!(
        quarantine_names(&root),
        corrupt_before,
        "no new quarantine files on healthy reopen"
    );
    assert_eq!(
        v2.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp.id]
    );
    assert!(matches!(
        v2.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v2.get_snapshot_record(9002),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        v2.read_snapshot_bytes(rp.id).unwrap().2,
        b"recovery-rp-bytes"
    );
    assert_eq!(
        v2.read_snapshot_bytes(keep.id).unwrap().2,
        b"recovery-keep-bytes"
    );
    let total_after: i64 = v2
        .raw_connection()
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total_after, 2);
}

/// `.bak` itself corrupt but `.bak.1` healthy: recovery must try the previous
/// generation, warn naming `index.db.bak.1`, quarantine the corrupt live index,
/// and re-seed both backup generations from the recovered data.
#[test]
fn open_recovering_falls_back_to_previous_generation_only_when_primary_backup_is_corrupt() {
    let sb = Sandbox::new("recover_prev_gen");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let (keep, not_in_prev) = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let keep = create_manual(&v, "上一代保留", b"prev-gen-keep-bytes");
        let not_in_prev = create_manual(&v, "仅最新备份有", b"prev-gen-second-bytes");
        // Second create rotated the first generation into .bak.1 (keep only).
        assert!(db_has_row(&root.join(INDEX_BACKUP), keep.id));
        assert!(db_has_row(&root.join(INDEX_BACKUP), not_in_prev.id));
        assert!(db_has_row(&root.join(INDEX_BACKUP_PREV), keep.id));
        assert!(!db_has_row(&root.join(INDEX_BACKUP_PREV), not_in_prev.id));
        (keep, not_in_prev)
    };

    let junk = b"corrupt live index for previous-generation fallback test".to_vec();
    fs::write(root.join("index.db"), &junk).unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(
        root.join(INDEX_BACKUP),
        b"primary backup so corrupt it is NOT a database",
    )
    .unwrap();

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.expect("fallback to .bak.1 must warn");
    assert!(
        warning.contains(INDEX_BACKUP_PREV),
        "warning must name index.db.bak.1 as the recovery source: {warning}"
    );
    assert!(
        warning.contains("index.db.corrupt-"),
        "warning should name the quarantine: {warning}"
    );
    assert!(quarantine_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    let rec = v
        .get_snapshot_record(keep.id)
        .expect("row from .bak.1 must be recovered");
    assert_eq!(rec.title, "上一代保留");
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"prev-gen-keep-bytes"
    );
    assert!(
        matches!(
            v.get_snapshot_record(not_in_prev.id),
            Err(StorageError::NotFound(_))
        ),
        "the older generation does not contain the newest row; fallback restores exactly .bak.1"
    );
    assert_eq!(db_snapshot_count(&root.join("index.db")), 1);
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(
            db_integrity_ok(&p),
            "{name} must be re-seeded with a clean image"
        );
        assert_eq!(db_user_version(&p), SCHEMA_VERSION);
        assert_unique_rp_index(&p);
        assert_eq!(db_ids(&p), vec![keep.id], "{name} rows");
    }
    drop(v);

    let (v2, warning2) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning2.is_none(),
        "healthy reopen after .bak.1 recovery must not warn: {warning2:?}"
    );
    assert_eq!(
        v2.read_snapshot_bytes(keep.id).unwrap().2,
        b"prev-gen-keep-bytes"
    );
}

// ---------------------------------------------------------------------------
// Tombstone anti-resurrection (purge / expire / prune, stale .bak and .bak.1)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Removal {
    Purge,
    Expire,
    Prune,
}

impl Removal {
    fn reason(self) -> &'static str {
        match self {
            Removal::Purge => PURGE_REASON_USER,
            Removal::Expire => PURGE_REASON_EXPIRED,
            Removal::Prune => PURGE_REASON_PRUNE,
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Removal::Purge => "purge",
            Removal::Expire => "expire",
            Removal::Prune => "prune",
        }
    }
}

/// One stale-backup resurrection trial for a given removal path and backup slot.
fn stale_backup_resurrection_case(kind: Removal, slot: &str) {
    let sb = Sandbox::new(&format!("tomb_{}_{}", kind.tag(), slot.replace('.', "_")));
    let vault_dir = sb.dir("vault");
    let stale_dir = sb.dir("stale");
    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&vault_dir, Arc::new(fake.clone())).unwrap();
    let meta = SaveMetadata::default();
    let victim_raw = format!("tombstone-victim-{}-{}", kind.tag(), slot).into_bytes();
    let keeper_raw = format!("tombstone-keeper-{}-{}", kind.tag(), slot).into_bytes();

    // Create victim + keeper (both rolling generations end up containing victim).
    let (victim, keeper, victim_deleted_at) = match kind {
        Removal::Prune => {
            let victim = v
                .create_snapshot(
                    SID_A,
                    FILE,
                    "旧自动-被剪",
                    "auto",
                    false,
                    &victim_raw,
                    &meta,
                    None,
                    false,
                )
                .unwrap()
                .unwrap();
            fake.advance(1);
            let keeper = v
                .create_snapshot(
                    SID_A,
                    FILE,
                    "新自动-保留",
                    "auto",
                    false,
                    &keeper_raw,
                    &meta,
                    None,
                    false,
                )
                .unwrap()
                .unwrap();
            (victim, keeper, 0)
        }
        Removal::Purge | Removal::Expire => {
            let victim = v
                .create_snapshot(
                    SID_A,
                    FILE,
                    "用户快照-将被清理",
                    "manual",
                    false,
                    &victim_raw,
                    &meta,
                    None,
                    false,
                )
                .unwrap()
                .unwrap();
            fake.advance(1);
            let keeper = v
                .create_snapshot(
                    SID_A,
                    FILE,
                    "用户快照-保留",
                    "manual",
                    false,
                    &keeper_raw,
                    &meta,
                    None,
                    false,
                )
                .unwrap()
                .unwrap();
            fake.advance(9); // victim is soft-deleted at T0+10
            v.soft_delete_snapshot(victim.id).unwrap();
            (victim, keeper, T0 + 10)
        }
    };
    assert_eq!(
        fake.now_secs(),
        if matches!(kind, Removal::Prune) {
            T0 + 1
        } else {
            T0 + 10
        }
    );
    // Force one backup rotation (through the public meta API) so both rolling
    // generations contain victim + keeper for every removal path (after the
    // first create, .bak.1 would otherwise predate the keeper).
    v.set_meta("test_force_backup_rotation", "1").unwrap();

    // Capture both generations while the victim row is still present in them.
    let stale_bak = stale_dir.join("stale.bak");
    let stale_bak1 = stale_dir.join("stale.bak1");
    fs::copy(vault_dir.join(INDEX_BACKUP), &stale_bak).unwrap();
    fs::copy(vault_dir.join(INDEX_BACKUP_PREV), &stale_bak1).unwrap();
    assert!(
        db_has_row(&stale_bak, victim.id),
        "{:?}/{slot}: stale .bak must contain the victim",
        kind
    );
    assert!(
        db_has_row(&stale_bak1, victim.id),
        "{:?}/{slot}: stale .bak.1 must contain the victim",
        kind
    );

    // Remove through the production path under test.
    let removal_ts;
    match kind {
        Removal::Purge => {
            removal_ts = fake.now_secs();
            let out = v.purge_snapshot_permanently(victim.id).unwrap();
            assert_eq!(out.purged_ids, vec![victim.id]);
        }
        Removal::Expire => {
            fake.set(victim_deleted_at + RETENTION_SECS);
            removal_ts = fake.now_secs();
            let out = v.cleanup_expired_deleted().unwrap();
            assert_eq!(
                out.purged_ids,
                vec![victim.id],
                "30-day cleanup must purge the soft-deleted victim"
            );
        }
        Removal::Prune => {
            removal_ts = fake.now_secs();
            let out = v.prune_auto_snapshots(SID_A, FILE, 1).unwrap();
            assert_eq!(
                out.removed_ids,
                vec![victim.id],
                "max_keep=1 removes the older auto snapshot"
            );
            assert_eq!(out.kept, 1);
        }
    }

    // Post-removal state: row gone, never in recycle bin, tombstone written,
    // both rolling backups already scrubbed.
    assert!(matches!(
        v.get_snapshot_record(victim.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.get_snapshot_record(keeper.id).is_ok());
    assert_eq!(v.read_snapshot_bytes(keeper.id).unwrap().2, keeper_raw);
    assert!(
        v.list_deleted_snapshots(SID_A, FILE).unwrap().is_empty(),
        "{:?}: hard-deleted row must not enter recycle bin",
        kind
    );
    let entries = v.read_tombstones().unwrap();
    let entry = entries
        .iter()
        .find(|t| t.id == victim.id)
        .unwrap_or_else(|| panic!("{:?}/{slot}: tombstone entry for removed row missing", kind));
    assert_eq!(entries.len(), 1);
    assert_eq!(entry.raw_hash, victim.raw_hash);
    assert_eq!(
        entry.reason,
        kind.reason(),
        "tombstone reason for {:?}",
        kind
    );
    assert_eq!(entry.ts, removal_ts, "tombstone ts = removal clock");
    assert_eq!(entry.deleted_at, Some(victim_deleted_at));
    assert_eq!(v.tombstone_path(), vault_dir.join(TOMBSTONE_FILE));
    assert!(
        vault_dir.join(TOMBSTONE_FILE).is_file(),
        "ledger must live at vault root/{TOMBSTONE_FILE}"
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(
            !db_has_row(&vault_dir.join(name), victim.id),
            "{name} scrubbed immediately after {:?}",
            kind
        );
        assert!(db_has_row(&vault_dir.join(name), keeper.id));
    }
    drop(v);

    // Corrupt live index and resurrect the old backup generation containing the
    // victim: slot "bak" restores stale .bak, slot "bak.1" forces fallback to a
    // stale .bak.1 by corrupting .bak too.
    fs::write(
        vault_dir.join("index.db"),
        b"corrupted live index for tombstone resurrection test",
    )
    .unwrap();
    let _ = fs::remove_file(vault_dir.join("index.db-wal"));
    let _ = fs::remove_file(vault_dir.join("index.db-shm"));
    let selected;
    if slot == "bak" {
        fs::copy(&stale_bak, vault_dir.join(INDEX_BACKUP)).unwrap();
        selected = INDEX_BACKUP;
    } else {
        fs::write(
            vault_dir.join(INDEX_BACKUP),
            b"primary backup deliberately corrupted",
        )
        .unwrap();
        fs::copy(&stale_bak1, vault_dir.join(INDEX_BACKUP_PREV)).unwrap();
        selected = INDEX_BACKUP_PREV;
    }
    assert!(
        db_has_row(&vault_dir.join(selected), victim.id),
        "{:?}/{slot}: selected stale backup must contain the victim",
        kind
    );

    let (v2, warning) =
        Vault::open_recovering_with_clock(&vault_dir, Arc::new(fake.clone())).unwrap();
    let warning = warning.unwrap_or_else(|| panic!("{:?}/{slot}: expected recovery warning", kind));
    assert!(
        warning.contains(selected),
        "{:?}/{slot}: warning should name {selected}: {warning}",
        kind
    );
    assert!(
        warning.to_lowercase().contains("tombstone"),
        "{:?}/{slot}: warning should mention tombstone filtering: {warning}",
        kind
    );

    // The purged row must not resurrect from either stale backup.
    assert!(
        matches!(
            v2.get_snapshot_record(victim.id),
            Err(StorageError::NotFound(_))
        ),
        "{:?}/{slot}: tombstoned row resurrected from a stale backup",
        kind
    );
    for list in [
        v2.list_all_snapshots(SID_A, FILE).unwrap(),
        v2.list_deleted_snapshots(SID_A, FILE).unwrap(),
        v2.list_snapshots(SID_A, FILE).unwrap(),
    ] {
        assert!(
            list.iter().all(|r| r.id != victim.id),
            "{:?}/{slot}: victim still listed",
            kind
        );
    }
    let remaining: Vec<i64> = v2
        .list_all_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        remaining,
        vec![keeper.id],
        "{:?}/{slot}: only the keeper remains after filtering",
        kind
    );
    assert_eq!(
        v2.read_snapshot_bytes(keeper.id).unwrap().2,
        keeper_raw,
        "{:?}/{slot}: keeper bytes",
        kind
    );
    let toms = v2.read_tombstones().unwrap();
    assert_eq!(toms.len(), 1, "{:?}/{slot}: ledger survives recovery", kind);
    assert_eq!(toms[0].id, victim.id);
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = vault_dir.join(name);
        assert!(db_integrity_ok(&p), "{:?}/{slot}: {name} integrity", kind);
        assert_eq!(db_user_version(&p), SCHEMA_VERSION);
        assert!(
            !db_has_row(&p, victim.id),
            "{:?}/{slot}: {name} still contains the tombstoned row after recovery",
            kind
        );
        assert!(
            db_has_row(&p, keeper.id),
            "{:?}/{slot}: {name} lost the keeper",
            kind
        );
    }
    assert!(
        !quarantine_names(&vault_dir).is_empty(),
        "{:?}/{slot}: corrupt live index must be quarantined",
        kind
    );
    drop(v2);

    // A healthy reopen afterwards is clean and idempotent.
    let (v3, w3) = Vault::open_recovering_with_clock(&vault_dir, Arc::new(fake.clone())).unwrap();
    assert!(
        w3.is_none(),
        "{:?}/{slot}: healthy reopen after recovery must not warn: {w3:?}",
        kind
    );
    assert!(matches!(
        v3.get_snapshot_record(victim.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v3.read_snapshot_bytes(keeper.id).unwrap().2, keeper_raw);
    assert_eq!(db_snapshot_count(&vault_dir.join("index.db")), 1);
}

/// Purged (`purge`), expired (`expire`) and pruned (`prune`) rows must never
/// resurrect from a stale `.bak` or `.bak.1`; the ledger is applied before GC
/// and before the first backup is even trusted.
#[test]
fn tombstone_blocks_resurrection_from_stale_bak_and_bak1_for_purge_expire_and_prune() {
    for kind in [Removal::Purge, Removal::Expire, Removal::Prune] {
        for slot in ["bak", "bak.1"] {
            stale_backup_resurrection_case(kind, slot);
        }
    }
}

/// Shared blob + same raw_hash: purging A must not remove the shared blob while
/// B references it, and restoring a stale `.bak`/`.bak.1` must filter only A
/// (matched by id + raw_hash, not raw_hash alone). A brand-new snapshot created
/// later with identical raw bytes must survive both immediately and after reopen.
#[test]
fn tombstone_blocks_resurrection_with_shared_blob_and_spares_new_same_content() {
    let sb = Sandbox::new("tomb_shared_blob");
    let root = sb.dir("vault");
    let stale_dir = sb.dir("stale");
    let clean_dir = sb.root().join("clean_state");
    let fake = FakeClock::new(T0);
    let raw = b"shared-blob-payload-for-tombstone".to_vec();

    let (a, b, c, shared_blob) = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let a = create_manual(&v, "共享A", &raw);
        let b = create_manual(&v, "共享B", &raw);
        let c = create_manual(&v, "保留C", b"shared-blob-keeper-c");
        assert_ne!(a.id, b.id);
        assert_eq!(a.raw_hash, b.raw_hash);
        assert_eq!(a.raw_hash, blake3::hash(&raw).to_hex().to_string());
        let blob_ids: Vec<String> = {
            let mut stmt = v
                .raw_connection()
                .prepare("SELECT blob_id FROM snapshots WHERE id IN (?1, ?2) ORDER BY id")
                .unwrap();
            stmt.query_map(params![a.id, b.id], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(
            blob_ids[0], blob_ids[1],
            "identical raw content must share one blob"
        );
        let shared_blob = blob_ids[0].clone();
        assert!(v.blobs_dir().join(format!("{shared_blob}.zst")).is_file());

        // Both rolling generations contain A before it is purged.
        fs::copy(root.join(INDEX_BACKUP), stale_dir.join("stale.bak")).unwrap();
        fs::copy(root.join(INDEX_BACKUP_PREV), stale_dir.join("stale.bak1")).unwrap();
        assert!(db_has_row(&stale_dir.join("stale.bak"), a.id));
        assert!(db_has_row(&stale_dir.join("stale.bak1"), a.id));

        fake.advance(5);
        v.soft_delete_snapshot(a.id).unwrap();
        let outcome = v.purge_snapshot_permanently(a.id).unwrap();
        assert_eq!(outcome.purged_ids, vec![a.id]);
        assert!(
            v.blobs_dir().join(format!("{shared_blob}.zst")).is_file(),
            "a blob shared with B must not be GC'd when A is purged"
        );
        assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, raw);
        assert!(matches!(
            v.get_snapshot_record(a.id),
            Err(StorageError::NotFound(_))
        ));
        assert!(!db_has_row(&root.join(INDEX_BACKUP), a.id));
        assert!(!db_has_row(&root.join(INDEX_BACKUP_PREV), a.id));
        let toms = v.read_tombstones().unwrap();
        assert_eq!(toms.len(), 1, "only A is tombstoned");
        assert_eq!(
            (
                toms[0].id,
                toms[0].raw_hash.as_str(),
                toms[0].reason.as_str()
            ),
            (a.id, a.raw_hash.as_str(), PURGE_REASON_USER)
        );
        drop(v);
        // Consistent copy of the clean vault (tombstone ledger + B + C) for both trials.
        copy_dir_all(&root, &clean_dir);
        (a, b, c, shared_blob)
    };

    for slot in ["bak", "bak.1"] {
        let work = sb.root().join(format!("work_{}", slot.replace('.', "_")));
        copy_dir_all(&clean_dir, &work);
        fs::write(
            work.join("index.db"),
            b"corrupted live index for shared-blob tombstone test",
        )
        .unwrap();
        let _ = fs::remove_file(work.join("index.db-wal"));
        let _ = fs::remove_file(work.join("index.db-shm"));
        let selected;
        if slot == "bak" {
            // stale.bak was captured after A, B, C existed -> contains A, B, C.
            fs::copy(stale_dir.join("stale.bak"), work.join(INDEX_BACKUP)).unwrap();
            selected = INDEX_BACKUP;
        } else {
            // stale.bak1 was captured after A, B existed (before C) -> contains A, B.
            fs::write(
                work.join(INDEX_BACKUP),
                b"newest backup deliberately damaged",
            )
            .unwrap();
            fs::copy(stale_dir.join("stale.bak1"), work.join(INDEX_BACKUP_PREV)).unwrap();
            selected = INDEX_BACKUP_PREV;
        }
        assert!(
            db_has_row(&work.join(selected), a.id),
            "slot {slot}: stale source must contain the purged row"
        );
        assert!(db_has_row(&work.join(selected), b.id));
        let c_expected = slot == "bak";

        let (v2, warning) =
            Vault::open_recovering_with_clock(&work, Arc::new(fake.clone())).unwrap();
        let warning = warning.unwrap_or_else(|| panic!("slot {slot}: expected recovery warning"));
        assert!(
            warning.contains(selected),
            "slot {slot}: warning should name {selected}: {warning}"
        );
        assert!(
            warning.to_lowercase().contains("tombstone"),
            "slot {slot}: warning should mention tombstone: {warning}"
        );

        // A (same raw_hash as B) must NOT resurrect, even though the shared blob exists.
        assert!(
            matches!(v2.get_snapshot_record(a.id), Err(StorageError::NotFound(_))),
            "slot {slot}: purged A must not resurrect although its blob is shared and present"
        );
        assert!(v2
            .list_all_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .all(|r| r.id != a.id));
        assert!(v2
            .list_deleted_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .all(|r| r.id != a.id));
        assert!(v2
            .list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .all(|r| r.id != a.id));
        // B (same raw_hash, different id) survives and stays readable.
        let b_rec = v2
            .get_snapshot_record(b.id)
            .expect("B with same raw_hash but other id must survive");
        assert!(!b_rec.deleted);
        assert_eq!(
            v2.read_snapshot_bytes(b.id).unwrap().2,
            raw,
            "slot {slot}: B bytes"
        );
        assert!(
            v2.blobs_dir().join(format!("{shared_blob}.zst")).is_file(),
            "slot {slot}: shared blob kept for B"
        );
        // C is only in the newer stale backup.
        assert_eq!(
            v2.get_snapshot_record(c.id).is_ok(),
            c_expected,
            "slot {slot}: C presence follows the stale source"
        );
        let toms = v2.read_tombstones().unwrap();
        assert_eq!(toms.len(), 1);
        assert_eq!(toms[0].id, a.id, "tombstone targets only A");
        assert_eq!(toms[0].raw_hash, a.raw_hash);
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let p = work.join(name);
            assert!(db_integrity_ok(&p), "slot {slot}: {name} integrity");
            assert!(
                !db_has_row(&p, a.id),
                "slot {slot}: {name} must be scrubbed of A after recovery"
            );
            assert!(db_has_row(&p, b.id), "slot {slot}: {name} keeps B");
        }

        // New snapshot with the same raw bytes gets a new id and must not be
        // filtered by A's (id, raw_hash) tombstone, either now or on reopen.
        let d = create_manual(&v2, "新的同内容", &raw);
        assert_ne!(d.id, a.id);
        assert_eq!(d.raw_hash, a.raw_hash);
        assert!(!v2.get_snapshot_record(d.id).unwrap().deleted);
        assert_eq!(v2.read_snapshot_bytes(d.id).unwrap().2, raw);
        drop(v2);

        let (v3, w3) = Vault::open_recovering_with_clock(&work, Arc::new(fake.clone())).unwrap();
        assert!(
            w3.is_none(),
            "slot {slot}: healthy reopen after recovery must not warn: {w3:?}"
        );
        assert!(
            matches!(v3.get_snapshot_record(a.id), Err(StorageError::NotFound(_))),
            "slot {slot}: A stays gone after reopen"
        );
        assert_eq!(
            v3.read_snapshot_bytes(b.id).unwrap().2,
            raw,
            "slot {slot}: B bytes after reopen"
        );
        assert_eq!(
            v3.read_snapshot_bytes(d.id).unwrap().2,
            raw,
            "slot {slot}: new same-content snapshot survives reopen"
        );
        assert_eq!(v3.get_snapshot_record(d.id).unwrap().raw_hash, a.raw_hash);
        assert!(!db_has_row(&work.join(INDEX_BACKUP), a.id));
        assert!(!db_has_row(&work.join(INDEX_BACKUP_PREV), a.id));
    }
}

/// GC failure path: the victim's blob `.zst` is held open without delete sharing,
/// so GC cannot unlink it. The purge still removes the snapshot row/blob row and
/// tombstones it, but leaves the orphan `.zst` on disk and records a warning.
/// Restoring a stale backup containing the row + blob row must still filter the
/// row via the ledger (even though the blob file really exists); once the handle
/// is released the next open sweeps the orphan file.
#[cfg(windows)]
#[test]
fn tombstone_survives_gc_failure_with_orphan_blob_and_is_cleaned_later() {
    let sb = Sandbox::new("tomb_gc_failure");
    let root = sb.dir("vault");
    let stale_dir = sb.dir("stale");
    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let meta = SaveMetadata::default();
    // Keeper first (keyframe), victim second (delta off the keeper): when the
    // victim is purged its delta blob is unreferenced, so GC really attempts to
    // unlink the held-open file (if the victim were the first keyframe, the
    // keeper's delta would keep that keyframe alive legitimately).
    let keeper = create_manual(&v, "GC失败-保留", b"gc-failure-keeper");
    let victim = v
        .create_snapshot(
            SID_A,
            FILE,
            "GC失败-被删",
            "manual",
            false,
            b"gc-failure-victim-unique",
            &meta,
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let victim_blob: String = v
        .raw_connection()
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![victim.id],
            |r| r.get(0),
        )
        .unwrap();
    let blob_path = v.blobs_dir().join(format!("{victim_blob}.zst"));
    assert!(blob_path.is_file());
    fs::copy(root.join(INDEX_BACKUP), stale_dir.join("stale.bak")).unwrap();
    assert!(db_has_row(&stale_dir.join("stale.bak"), victim.id));

    fake.advance(5);
    v.soft_delete_snapshot(victim.id).unwrap();
    // No sharing (not even delete): GC's remove_file on this blob fails with a
    // sharing violation. The handle stays open through the recovery attempt too.
    let blob_lock = win_no_share::open_no_share(&blob_path);
    let outcome = v.purge_snapshot_permanently(victim.id).unwrap();
    assert_eq!(outcome.purged_ids, vec![victim.id]);
    let vault_warnings = v.take_warnings().join("\n");
    assert!(matches!(
        v.get_snapshot_record(victim.id),
        Err(StorageError::NotFound(_))
    ));
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 1);
    assert_eq!(toms[0].id, victim.id);
    assert_eq!(toms[0].reason, PURGE_REASON_USER);
    assert!(
        blob_path.is_file(),
        "held-open blob file should survive the failed GC unlink"
    );
    let blob_rows: i64 = v
        .raw_connection()
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![victim_blob],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        blob_rows, 0,
        "blob row is removed even when the file cannot be unlinked (orphan file remains)"
    );
    assert!(
        vault_warnings.contains("blob") || vault_warnings.contains("GC"),
        "the GC failure must be surfaced in vault warnings: {vault_warnings}"
    );
    assert_eq!(
        v.read_snapshot_bytes(keeper.id).unwrap().2,
        b"gc-failure-keeper"
    );
    assert!(!db_has_row(&root.join(INDEX_BACKUP), victim.id));
    assert!(!db_has_row(&root.join(INDEX_BACKUP_PREV), victim.id));
    drop(v);

    // Corrupt live index and restore the stale backup that still has victim + its blob row.
    fs::write(
        root.join("index.db"),
        b"corrupted live index for GC-failure tombstone test",
    )
    .unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::copy(stale_dir.join("stale.bak"), root.join(INDEX_BACKUP)).unwrap();
    assert!(db_has_row(&root.join(INDEX_BACKUP), victim.id));

    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains(INDEX_BACKUP), "{warning}");
    assert!(
        warning.to_lowercase().contains("tombstone"),
        "warning should mention tombstone: {warning}"
    );
    assert!(
        matches!(
            v2.get_snapshot_record(victim.id),
            Err(StorageError::NotFound(_))
        ),
        "tombstone must win over an orphan blob file that still exists on disk"
    );
    assert!(v2
        .list_all_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != victim.id));
    assert_eq!(
        v2.read_snapshot_bytes(keeper.id).unwrap().2,
        b"gc-failure-keeper"
    );
    assert!(
        blob_path.is_file(),
        "held-open orphan blob still cannot be deleted during recovery"
    );
    let blob_rows_v2: i64 = v2
        .raw_connection()
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![victim_blob],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        blob_rows_v2, 0,
        "recovery GC also removes the orphan blob row while the file stays on disk"
    );
    assert!(
        !db_has_row(&root.join(INDEX_BACKUP), victim.id),
        "recovery must rewrite .bak without the tombstoned row"
    );
    assert!(
        !db_has_row(&root.join(INDEX_BACKUP_PREV), victim.id),
        "recovery must rewrite .bak.1 without the tombstoned row"
    );
    assert!(v2
        .read_tombstones()
        .unwrap()
        .iter()
        .any(|t| t.id == victim.id));
    drop(v2);

    // Release the handle: the next open must sweep the orphan blob file.
    drop(blob_lock);
    let (v3, warning3) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning3.is_none(),
        "after releasing the handle no warning expected: {warning3:?}"
    );
    assert!(
        !blob_path.exists(),
        "orphan blob file must be swept after the GC failure is cleared"
    );
    assert!(matches!(
        v3.get_snapshot_record(victim.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        v3.read_snapshot_bytes(keeper.id).unwrap().2,
        b"gc-failure-keeper"
    );
}

/// Crash window "tombstone fsynced, row not yet deleted": append the ledger entry
/// through the public API while the live row and rolling backups still contain
/// it. The next normal open must treat it as deleted (row gone, blob GC'd unless
/// shared, both backups re-seeded), leave same-hash sibling rows alone, and be
/// idempotent.
#[test]
fn tombstone_written_before_row_delete_is_applied_on_next_open() {
    let sb = Sandbox::new("tomb_crash_before_delete");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let meta = SaveMetadata::default();
    let a = v
        .create_snapshot(
            SID_A,
            FILE,
            "崩溃窗A",
            "manual",
            false,
            b"crash-window-shared",
            &meta,
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let c = v
        .create_snapshot(
            SID_A,
            FILE,
            "崩溃窗C-同内容",
            "manual",
            false,
            b"crash-window-shared",
            &meta,
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let b = create_manual(&v, "崩溃窗B", b"crash-window-keeper");
    assert_eq!(a.raw_hash, c.raw_hash);
    let shared_blob: String = v
        .raw_connection()
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![a.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        shared_blob,
        v.raw_connection()
            .query_row(
                "SELECT blob_id FROM snapshots WHERE id = ?1",
                params![c.id],
                |r| r.get::<_, String>(0)
            )
            .unwrap()
    );

    fake.advance(5);
    v.soft_delete_snapshot(a.id).unwrap();
    // Simulated crash right after the ledger entry was fsynced and before the row delete.
    v.append_tombstones(&[PurgeTombstone {
        id: a.id,
        raw_hash: a.raw_hash.clone(),
        ts: fake.now_secs(),
        reason: PURGE_REASON_USER.to_string(),
        deleted_at: Some(fake.now_secs()),
    }])
    .unwrap();
    assert!(
        v.get_snapshot_record(a.id).is_ok(),
        "row is still present when the simulated crash happens"
    );
    assert!(
        db_has_row(&root.join(INDEX_BACKUP), a.id),
        "rolling backup still contains the not-yet-deleted row"
    );
    assert_eq!(v.read_tombstones().unwrap().len(), 1);
    drop(v);

    let v2 = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warnings = v2.take_warnings().join("\n");
    assert!(
        warnings.to_lowercase().contains("tombstone"),
        "open must report tombstone application: {warnings}"
    );
    assert!(
        matches!(v2.get_snapshot_record(a.id), Err(StorageError::NotFound(_))),
        "ledger-only crash window must be treated as deleted"
    );
    assert!(v2
        .list_all_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != a.id));
    assert!(v2
        .list_deleted_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != a.id));
    assert_eq!(
        v2.read_snapshot_bytes(c.id).unwrap().2,
        b"crash-window-shared",
        "same-hash sibling C must survive"
    );
    assert_eq!(
        v2.read_snapshot_bytes(b.id).unwrap().2,
        b"crash-window-keeper"
    );
    assert!(
        v2.blobs_dir().join(format!("{shared_blob}.zst")).is_file(),
        "shared blob must remain for C"
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert!(
            !db_has_row(&p, a.id),
            "{name} must be scrubbed after applying the ledger"
        );
        assert!(
            db_has_row(&p, c.id) && db_has_row(&p, b.id),
            "{name} keeps C and B"
        );
    }
    assert_eq!(
        v2.read_tombstones().unwrap().len(),
        1,
        "ledger entry is kept (not part of SQLite backups)"
    );
    drop(v2);

    let (v3, w3) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(w3.is_none(), "second open is clean and idempotent: {w3:?}");
    let w3v = v3.take_warnings();
    assert!(
        w3v.is_empty(),
        "second open must not re-apply the tombstone: {w3v:?}"
    );
    assert!(matches!(
        v3.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v3.get_snapshot_record(c.id).is_ok());
    assert!(v3.get_snapshot_record(b.id).is_ok());
}

/// The purge-tombstone ledger is an append-only JSONL file at the vault root,
/// with snake_case `id/raw_hash/ts/reason/deleted_at` fields; it is not part of
/// either SQLite backup, survives backup loss/recreation, and does not affect
/// surviving rows.
#[test]
fn tombstone_ledger_is_append_only_jsonl_outside_sqlite_backups() {
    let sb = Sandbox::new("tomb_ledger");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let a = create_manual(&v, "账本A", b"ledger-a-bytes");
    let b = create_manual(&v, "账本B", b"ledger-b-bytes");
    let c = create_manual(&v, "账本C", b"ledger-c-bytes");
    let ledger_path = root.join(TOMBSTONE_FILE);
    assert_eq!(v.tombstone_path(), ledger_path);
    assert_eq!(TOMBSTONE_FILE, "purge-tombstones.jsonl");

    fake.advance(1);
    v.soft_delete_snapshot(a.id).unwrap();
    let out = v.purge_snapshot_permanently(a.id).unwrap();
    assert_eq!(out.purged_ids, vec![a.id]);
    assert!(
        ledger_path.is_file(),
        "ledger must exist at vault root after purge"
    );
    let raw1 = fs::read(&ledger_path).unwrap();
    assert!(raw1.ends_with(b"\n"), "JSONL lines are newline-terminated");
    let lines1: Vec<&[u8]> = raw1
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(lines1.len(), 1);
    let entry1: serde_json::Value = serde_json::from_slice(lines1[0]).unwrap();
    assert_eq!(entry1["id"].as_i64(), Some(a.id));
    assert_eq!(entry1["raw_hash"].as_str(), Some(a.raw_hash.as_str()));
    assert_eq!(entry1["ts"].as_i64(), Some(T0 + 1));
    assert_eq!(entry1["reason"].as_str(), Some("purge"));
    assert_eq!(entry1["deleted_at"].as_i64(), Some(T0 + 1));
    let toms1 = v.read_tombstones().unwrap();
    assert_eq!(toms1.len(), 1);
    assert_eq!(toms1[0].id, a.id);
    assert_eq!(toms1[0].raw_hash, a.raw_hash);
    assert_eq!(toms1[0].ts, T0 + 1);
    assert_eq!(toms1[0].reason, "purge");
    assert_eq!(toms1[0].deleted_at, Some(T0 + 1));

    // Second entry: 30-day cleanup appends (never rewrites) the ledger.
    fake.advance(2);
    v.soft_delete_snapshot(b.id).unwrap(); // deleted_at = T0+3
    fake.advance(RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![b.id]);
    let raw2 = fs::read(&ledger_path).unwrap();
    assert!(
        raw2.starts_with(&raw1),
        "ledger must be append-only: earlier bytes stay a prefix"
    );
    let lines2: Vec<&[u8]> = raw2
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(lines2.len(), 2);
    let entry2: serde_json::Value = serde_json::from_slice(lines2[1]).unwrap();
    assert_eq!(entry2["id"].as_i64(), Some(b.id));
    assert_eq!(entry2["raw_hash"].as_str(), Some(b.raw_hash.as_str()));
    assert_eq!(entry2["reason"].as_str(), Some("expire"));
    assert_eq!(entry2["ts"].as_i64(), Some(T0 + 3 + RETENTION_SECS));
    assert_eq!(entry2["deleted_at"].as_i64(), Some(T0 + 3));
    let toms2 = v.read_tombstones().unwrap();
    assert_eq!(toms2.len(), 2);
    assert_eq!(
        toms2
            .iter()
            .map(|t| (t.id, t.reason.as_str()))
            .collect::<Vec<_>>(),
        vec![(a.id, "purge"), (b.id, "expire")]
    );

    // Neither SQLite backup contains tombstone/purge tables, the rows, or ledger JSON.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(p.is_file(), "{name} missing");
        assert!(db_integrity_ok(&p), "{name} integrity");
        let tables = db_tables(&p);
        assert!(
            tables.iter().any(|t| t == "snapshots"),
            "{name} tables: {tables:?}"
        );
        assert!(
            tables.iter().all(|t| {
                let l = t.to_ascii_lowercase();
                !l.contains("tomb") && !l.contains("purge")
            }),
            "{name} must not contain a tombstone/purge table: {tables:?}"
        );
        let conn = open_ro(&p);
        let leaks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE lower(COALESCE(sql, '')) LIKE '%tombstone%' OR lower(COALESCE(sql, '')) LIKE '%purge%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaks, 0, "{name} schema must not embed ledger objects");
        assert!(
            !db_has_row(&p, a.id) && !db_has_row(&p, b.id),
            "{name} must not contain purged rows"
        );
        assert!(db_has_row(&p, c.id), "{name} keeps C");
    }

    // Deleting both rolling backups does not touch the ledger; open_recovering
    // re-seeds .bak from the live clean DB and the ledger is still intact/applied.
    fs::remove_file(root.join(INDEX_BACKUP)).unwrap();
    fs::remove_file(root.join(INDEX_BACKUP_PREV)).unwrap();
    drop(v);
    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning.is_none(),
        "clean DB with missing rolling backups should not warn: {warning:?}"
    );
    assert_eq!(
        fs::read(&ledger_path).unwrap(),
        raw2,
        "ledger bytes survive backup deletion/recreation unchanged"
    );
    assert_eq!(v2.read_tombstones().unwrap().len(), 2);
    assert!(matches!(
        v2.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v2.get_snapshot_record(b.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v2.read_snapshot_bytes(c.id).unwrap().2, b"ledger-c-bytes");
    assert!(
        root.join(INDEX_BACKUP).is_file(),
        "open_recovering bootstraps a missing .bak"
    );
    assert!(
        !db_has_row(&root.join(INDEX_BACKUP), a.id) && !db_has_row(&root.join(INDEX_BACKUP), b.id)
    );
    assert!(db_has_row(&root.join(INDEX_BACKUP), c.id));
}

// ---------------------------------------------------------------------------
// open_recovering only falls back for true corruption; permissions / BUSY
// ---------------------------------------------------------------------------

/// Healthy vault + healthy backups: `open_recovering` must not warn, must not
/// quarantine anything and must not lose data; fresh empty vault bootstraps .bak.
#[test]
fn healthy_open_recovering_reports_no_warning_and_creates_no_quarantine() {
    let sb = Sandbox::new("healthy_recovering");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);

    let (v0, w0) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(w0.is_none(), "fresh vault must open cleanly: {w0:?}");
    assert!(
        root.join(INDEX_BACKUP).is_file(),
        "open_recovering bootstraps the first rolling backup"
    );
    let keep = create_manual(&v0, "健康保留", b"healthy-keep-bytes");
    drop(v0);

    fake.advance(3600);
    let corrupt_before = quarantine_names(&root);
    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning.is_none(),
        "healthy vault must not warn: {warning:?}"
    );
    assert_eq!(
        quarantine_names(&root),
        corrupt_before,
        "healthy open must not create quarantine files"
    );
    assert!(
        corrupt_before.is_empty(),
        "nothing should have been quarantined: {corrupt_before:?}"
    );
    assert_eq!(
        v.upgrade_ts().unwrap(),
        Some(T0),
        "healthy reopen must not move the anchor"
    );
    let rec = v.get_snapshot_record(keep.id).unwrap();
    assert_eq!(rec.title, "健康保留");
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"healthy-keep-bytes"
    );
    assert!(
        v.take_warnings().is_empty(),
        "healthy open should record no warnings"
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(p.is_file(), "{name} should exist");
        assert!(db_integrity_ok(&p));
    }
}

/// Read-only `index.db`: a permission/IO failure is reported unchanged, never
/// classified as corruption: no quarantine, backups untouched, original file and
/// its read-only attribute preserved. Clearing the attribute opens normally.
#[cfg(windows)]
#[test]
fn readonly_index_is_reported_as_error_not_quarantined() {
    let sb = Sandbox::new("readonly_index_recovering");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let keep = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let a = create_manual(&v, "只读测试-1", b"readonly-keep-1");
        let _b = create_manual(&v, "只读测试-2", b"readonly-keep-2");
        a
    };
    let db = root.join("index.db");
    let db_fp_before = blake3::hash(&fs::read(&db).unwrap()).to_hex().to_string();
    let bak_fp_before = blake3::hash(&fs::read(root.join(INDEX_BACKUP)).unwrap())
        .to_hex()
        .to_string();
    let prev_fp_before = blake3::hash(&fs::read(root.join(INDEX_BACKUP_PREV)).unwrap())
        .to_hex()
        .to_string();
    set_readonly(&db, true);
    assert!(fs::metadata(&db).unwrap().permissions().readonly());

    let err = match Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())) {
        Ok(_) => panic!("a read-only index must not open/recover as healthy"),
        Err(e) => e,
    };
    assert!(
        !err.is_corruption(),
        "permission/IO errors must not be classified as corruption: {err:?}"
    );
    assert!(
        matches!(err, StorageError::Sql(_) | StorageError::Io(_)),
        "expected an unchanged SQLite/IO error, got {err:?}"
    );
    assert!(db.exists(), "the read-only index must stay in place");
    assert!(
        quarantine_names(&root).is_empty(),
        "no .corrupt-* / .unusable-* may be created: {:?}",
        quarantine_names(&root)
    );
    assert_eq!(
        blake3::hash(&fs::read(&db).unwrap()).to_hex().to_string(),
        db_fp_before,
        "index.db bytes unchanged"
    );
    assert_eq!(
        blake3::hash(&fs::read(root.join(INDEX_BACKUP)).unwrap())
            .to_hex()
            .to_string(),
        bak_fp_before,
        ".bak untouched"
    );
    assert_eq!(
        blake3::hash(&fs::read(root.join(INDEX_BACKUP_PREV)).unwrap())
            .to_hex()
            .to_string(),
        prev_fp_before,
        ".bak.1 untouched"
    );
    assert!(
        fs::metadata(&db).unwrap().permissions().readonly(),
        "read-only attribute must not be silently changed"
    );

    set_readonly(&db, false);
    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning.is_none(),
        "after restoring write access the vault opens cleanly: {warning:?}"
    );
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"readonly-keep-1"
    );
    assert!(quarantine_names(&root).is_empty());
}

/// BUSY/LOCKED index: a second connection holding `BEGIN IMMEDIATE` makes
/// `open_recovering` wait for `BUSY_TIMEOUT_MS` and then return a Busy/Locked
/// error — it must NOT fall back to backups, rename the healthy index, touch
/// either backup, or create `.corrupt-*`. After the lock is released the same
/// vault opens normally with data intact.
///
/// Note: `BUSY_TIMEOUT_MS` is a fixed 5s constant in B1 (no configurable
/// timeout), so this one test intentionally waits ~5s rather than sleeping
/// arbitrarily; everything else uses the fake clock.
#[test]
fn busy_locked_index_is_reported_not_quarantined_or_replaced() {
    let sb = Sandbox::new("busy_locked_recovering");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let (keep, other) = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let keep = create_manual(&v, "忙锁保留-1", b"busy-keep-bytes-1");
        let other = create_manual(&v, "忙锁保留-2", b"busy-keep-bytes-2");
        (keep, other)
    };
    let db = root.join("index.db");
    let db_fp_before = blake3::hash(&fs::read(&db).unwrap()).to_hex().to_string();
    let bak_fp_before = blake3::hash(&fs::read(root.join(INDEX_BACKUP)).unwrap())
        .to_hex()
        .to_string();
    let prev_fp_before = blake3::hash(&fs::read(root.join(INDEX_BACKUP_PREV)).unwrap())
        .to_hex()
        .to_string();

    let locker = Connection::open(&db).unwrap();
    locker
        .busy_timeout(std::time::Duration::from_millis(0))
        .unwrap();
    locker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let started = std::time::Instant::now();
    let err = match Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())) {
        Ok(_) => panic!("a write-locked index must not be opened/recovered as healthy"),
        Err(e) => e,
    };
    let elapsed = started.elapsed();
    assert!(
        !err.is_corruption(),
        "BUSY/LOCKED must not be classified as corruption: {err:?}"
    );
    let msg = err.to_string().to_ascii_lowercase();
    assert!(
        matches!(err, StorageError::Sql(_)) && (msg.contains("locked") || msg.contains("busy")),
        "expected a SQLite Busy/Locked error, got {err:?} ({elapsed:?})"
    );
    let names = dir_names(&root);
    assert!(
        names
            .iter()
            .all(|n| !n.starts_with("index.db.corrupt-") && !n.contains(".unusable-")),
        "locked-but-healthy index must not be quarantined: {names:?}"
    );
    assert!(db.exists(), "index.db must stay in place");
    assert_eq!(
        blake3::hash(&fs::read(&db).unwrap()).to_hex().to_string(),
        db_fp_before,
        "locked index bytes must be untouched"
    );
    assert_eq!(
        blake3::hash(&fs::read(root.join(INDEX_BACKUP)).unwrap())
            .to_hex()
            .to_string(),
        bak_fp_before,
        ".bak must be untouched while the index is locked"
    );
    assert_eq!(
        blake3::hash(&fs::read(root.join(INDEX_BACKUP_PREV)).unwrap())
            .to_hex()
            .to_string(),
        prev_fp_before,
        ".bak.1 must be untouched while the index is locked"
    );

    locker.execute_batch("ROLLBACK;").unwrap();
    drop(locker);

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning.is_none(),
        "after releasing the lock the vault must open cleanly: {warning:?}"
    );
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));
    assert_eq!(v.get_snapshot_record(keep.id).unwrap().title, "忙锁保留-1");
    assert_eq!(v.get_snapshot_record(other.id).unwrap().title, "忙锁保留-2");
    assert_eq!(
        v.read_snapshot_bytes(keep.id).unwrap().2,
        b"busy-keep-bytes-1"
    );
    assert_eq!(
        v.read_snapshot_bytes(other.id).unwrap().2,
        b"busy-keep-bytes-2"
    );
    assert!(
        quarantine_names(&root).is_empty(),
        "no quarantine after the lock is released: {:?}",
        quarantine_names(&root)
    );
}

// ---------------------------------------------------------------------------
// Legacy thumbnails, old 10s / 5-RP rules
// ---------------------------------------------------------------------------

/// Old `.webp` files that actually hold JPEG bytes are renamed to `.jpg` and
/// their rows repointed; genuine WebP payloads are left untouched; normal `.jpg`
/// thumbs are unchanged; size is backfilled; bytes stay readable; reopen is
/// idempotent and backups carry the updated thumb_path.
#[test]
fn legacy_webp_named_jpeg_thumbnails_are_migrated_and_genuine_webp_preserved() {
    let sb = Sandbox::new("legacy_webp_thumbs");
    let root = sb.dir("vault");
    let jpeg_in_webp = {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
        v.extend_from_slice(&[0x11u8; 60]);
        v
    };
    let genuine_webp = b"RIFF\x24\x00\x00\x00WEBPVP8 fake-webp-payload".to_vec();
    let normal_jpeg = {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xDB];
        v.extend_from_slice(&[0x22u8; 40]);
        v
    };
    {
        let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
        fs::write(root.join("thumbs").join("1.webp"), &jpeg_in_webp).unwrap();
        fs::write(root.join("thumbs").join("2.webp"), &genuine_webp).unwrap();
        fs::write(root.join("thumbs").join("3.jpg"), &normal_jpeg).unwrap();
        db.add_full(
            1,
            1,
            SID_A,
            FILE,
            "旧webp里的JPEG",
            "manual",
            0,
            100,
            0,
            0,
            Some("1.webp"),
            b"webp-row-1",
        );
        db.add_full(
            2,
            2,
            SID_A,
            FILE,
            "真WebP",
            "manual",
            0,
            200,
            0,
            0,
            Some("2.webp"),
            b"webp-row-2",
        );
        db.add_full(
            3,
            3,
            SID_A,
            FILE,
            "普通JPG",
            "manual",
            0,
            300,
            0,
            0,
            Some("3.jpg"),
            b"webp-row-3",
        );
        db.finish();
    }
    assert!(!db_has_col(&root.join("index.db"), "snapshots", "note"));

    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));

    // The misleading JPEG-as-.webp file was renamed; genuine WebP & normal JPEG stay.
    assert_eq!(
        dir_names(&root.join("thumbs")),
        vec!["1.jpg", "2.webp", "3.jpg"]
    );
    assert!(!root.join("thumbs").join("1.webp").exists());
    assert!(!root.join("thumbs").join("2.jpg").exists());
    assert_eq!(v.get_thumbnail_bytes(1).unwrap().unwrap(), jpeg_in_webp);
    assert_eq!(
        v.get_thumbnail_bytes(2).unwrap().unwrap(),
        genuine_webp,
        "genuine WebP must not be corrupted/renamed"
    );
    assert_eq!(v.get_thumbnail_bytes(3).unwrap().unwrap(), normal_jpeg);
    for id in [1, 2, 3] {
        assert!(v.get_snapshot_record(id).unwrap().has_thumb);
        assert!(!v.get_snapshot_record(id).unwrap().deleted);
        assert_eq!(v.get_snapshot_record(id).unwrap().note, "");
    }
    assert_eq!(
        db_text_for_row(&root.join("index.db"), "thumb_path", 1).as_deref(),
        Some("1.jpg")
    );
    assert_eq!(
        db_text_for_row(&root.join("index.db"), "thumb_path", 2).as_deref(),
        Some("2.webp")
    );
    assert_eq!(
        db_text_for_row(&root.join("index.db"), "thumb_path", 3).as_deref(),
        Some("3.jpg")
    );
    assert_eq!(
        db_i64_for_row(&root.join("index.db"), "thumb_size", 1),
        jpeg_in_webp.len() as i64
    );
    assert_eq!(
        db_i64_for_row(&root.join("index.db"), "thumb_size", 2),
        genuine_webp.len() as i64
    );
    assert_eq!(
        db_i64_for_row(&root.join("index.db"), "thumb_size", 3),
        normal_jpeg.len() as i64
    );
    assert!(
        v.total_disk_usage()
            >= (jpeg_in_webp.len() + genuine_webp.len() + normal_jpeg.len()) as u64
    );

    // Both rolling backups carry the updated thumb_path and migrated schema.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert_eq!(db_user_version(&p), SCHEMA_VERSION);
        assert_eq!(
            db_text_for_row(&p, "thumb_path", 1).as_deref(),
            Some("1.jpg"),
            "{name} thumb_path"
        );
        assert_eq!(
            db_text_for_row(&p, "thumb_path", 2).as_deref(),
            Some("2.webp"),
            "{name} genuine webp path"
        );
        assert_eq!(
            db_i64_for_row(&p, "thumb_size", 1),
            jpeg_in_webp.len() as i64
        );
    }
    drop(v);

    // Reopen: idempotent, bytes and paths unchanged.
    fake.advance(DAY);
    let v2 = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert_eq!(
        dir_names(&root.join("thumbs")),
        vec!["1.jpg", "2.webp", "3.jpg"]
    );
    assert_eq!(v2.get_thumbnail_bytes(1).unwrap().unwrap(), jpeg_in_webp);
    assert_eq!(v2.get_thumbnail_bytes(2).unwrap().unwrap(), genuine_webp);
    assert_eq!(
        db_text_for_row(&root.join("index.db"), "thumb_path", 1).as_deref(),
        Some("1.jpg")
    );
    assert_eq!(
        v2.upgrade_ts().unwrap(),
        Some(T0),
        "thumbnail migration must not re-anchor T0"
    );
    assert_eq!(db_snapshot_count(&root.join("index.db")), 3);
}

/// Migration retires the old Tauri rules in data:
/// - "5 active pre_restore" cap: 7 legacy active RPs become 1 active + 6 in the
///   recycle bin (not 5 active, not dropped);
/// - "10 second purge": the 6 demoted rows are still present at T0+10s / T0+1h
///   and only become eligible at T0+30d.
///
/// Note: "the old Tauri executable must not open the upgraded vault" is a
/// process/runbook requirement (stop old process, clear old autostart, isolate
/// old exe; rollback = pre-migration backup). Tests intentionally never run the
/// old exe (its test suite writes HKCU Run); here we record the schema change
/// (`user_version` 0 -> 2, `note`, NOCASE partial unique index, meta anchor) and
/// assert the old 10s/5-RP semantics no longer apply to the migrated rows.
#[test]
fn old_ten_second_grace_and_five_restore_point_rules_are_retired_after_migration() {
    let sb = Sandbox::new("old_rules_retired");
    let root = sb.dir("vault");
    {
        let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
        for i in 1..=7i64 {
            db.add(
                i,
                SID_A,
                FILE,
                &format!("旧保护-{i}"),
                "pre_restore",
                100 * i,
                0,
                0,
                format!("old-rule-rp-{i}").as_bytes(),
            );
        }
        db.add(
            8,
            SID_A,
            FILE,
            "旧手动-8",
            "manual",
            900,
            0,
            0,
            b"old-rule-manual",
        );
        db.finish();
    }
    let legacy = root.join("index.db");
    assert_eq!(db_user_version(&legacy), 0);
    assert_eq!(
        db_active_rp_ids(&legacy, SID_A, FILE),
        vec![7, 6, 5, 4, 3, 2, 1],
        "legacy schema allows 7 active RPs"
    );

    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    // New schema state: old Tauri (user_version=0 reader) no longer matches it.
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(db_user_version(&legacy), 2);
    assert!(db_has_col(&legacy, "snapshots", "note"));
    assert_unique_rp_index(&legacy);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T0));

    // 7 legacy active RPs -> 1 active (newest created_at/id) + 6 demoted; no 5-cap.
    assert_eq!(
        v.list_restore_points(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![7]
    );
    let active7 = v.list_snapshots(SID_A, FILE).unwrap();
    assert_eq!(
        active7.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![8],
        "only the manual row is a normal active snapshot"
    );
    let deleted = v.list_deleted_snapshots(SID_A, FILE).unwrap();
    assert_eq!(
        deleted.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![6, 5, 4, 3, 2, 1],
        "6 demoted RPs in the recycle bin"
    );
    assert!(
        v.list_deleted_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .all(|r| r.deleted_at == T0 && r.category == "pre_restore"),
        "demoted RPs anchored at T0 and keep category pre_restore"
    );
    assert_eq!(
        db_snapshot_count(&legacy),
        8,
        "old 5-cap must not drop rows: all 8 rows still exist"
    );

    // Old 10-second purge rule must be gone: nothing expires at +5s, +10s, +11s, +1h, or T0+30d-1.
    for t in [T0 + 5, T0 + 10, T0 + 11, T0 + 3600, T0 + RETENTION_SECS - 1] {
        fake.set(t);
        let out = v.cleanup_expired_deleted().unwrap();
        assert!(
            out.is_empty(),
            "old 10s/grace rules must not purge at t=T0+{}: {:?}",
            t - T0,
            out.purged_ids
        );
        assert_eq!(
            db_snapshot_count(&legacy),
            8,
            "all rows must still exist at t=T0+{}",
            t - T0
        );
        assert_eq!(
            v.list_restore_points(SID_A, FILE)
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec![7],
            "active RP never auto-expires"
        );
        assert_eq!(
            v.list_deleted_snapshots(SID_A, FILE).unwrap().len(),
            6,
            "the 6 demoted RPs stay in the recycle bin"
        );
    }

    // New 30-day rule: exactly T0+30d purges the 6 demoted RPs (not the active RP, not the manual row).
    fake.set(T0 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(
        db_snapshot_count(&legacy),
        2,
        "only active RP 7 + manual 8 remain"
    );
    let rp7 = v.get_snapshot_record(7).unwrap();
    assert!(!rp7.deleted);
    assert_eq!(rp7.category, "pre_restore");
    assert_eq!(v.read_snapshot_bytes(7).unwrap().2, b"old-rule-rp-7");
    assert_eq!(v.read_snapshot_bytes(8).unwrap().2, b"old-rule-manual");
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 6);
    assert!(toms
        .iter()
        .all(|t| t.reason == PURGE_REASON_EXPIRED && t.ts == T0 + RETENTION_SECS));
    assert_eq!(
        toms.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6]
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p));
        for id in 1..=6 {
            assert!(
                !db_has_row(&p, id),
                "{name} must be scrubbed of expired row {id}"
            );
        }
        assert!(db_has_row(&p, 7) && db_has_row(&p, 8));
    }
    assert!(
        fs::read_to_string(v.tombstone_path())
            .unwrap()
            .lines()
            .count()
            == 6
    );
}

// ---------------------------------------------------------------------------
// Newer-schema guard (UnsupportedSchema): never open, migrate, downgrade or
// quarantine a catalogue written by a newer build.
// ---------------------------------------------------------------------------

fn expect_unsupported<T>(
    result: std::result::Result<T, StorageError>,
    ctx: &str,
    expected_found: i64,
) -> StorageError {
    match result {
        Ok(_) => panic!("{ctx}: a newer-schema vault must be rejected, but it opened"),
        Err(e @ StorageError::UnsupportedSchema { found, supported }) => {
            assert_eq!(found, expected_found, "{ctx}: found version");
            assert_eq!(supported, SCHEMA_VERSION, "{ctx}: supported version");
            assert!(
                !e.is_corruption(),
                "{ctx}: UnsupportedSchema must not be classified as corruption"
            );
            e
        }
        Err(other) => panic!("{ctx}: expected StorageError::UnsupportedSchema, got {other:?}"),
    }
}

/// `user_version = 99` (newer than SCHEMA_VERSION=2) must be rejected by both
/// `open_with_clock` and `open_recovering_with_clock` before any write:
/// - healthy migrated vault: no bytes changed, no quarantine, no re-anchor, no
///   blob deletion, future columns/tables untouched, backups untouched;
/// - legacy old-schema vault: no ALTER/migration at all (no note/meta/index), no
///   pre-migration backup, no demotion/anchor;
/// - recovery from corrupt live index where `.bak` is a newer-schema candidate:
///   rejected with the same error, no fallback to a valid older `.bak.1`, no
///   downgrade, backup files/blobs untouched, candidate stays as index.db.
#[test]
fn newer_schema_version_is_rejected_without_writes_or_downgrade() {
    // ---------------- (a) healthy migrated vault at user_version=99 ----------
    {
        let sb = Sandbox::new("future_schema_healthy");
        let root = sb.dir("vault");
        let fake = FakeClock::new(T0);
        let (keep, del) = {
            let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
            let keep = create_manual(&v, "未来版本-保留", b"future-schema-keep");
            let del = create_manual(&v, "未来版本-已删", b"future-schema-deleted");
            fake.advance(3);
            v.soft_delete_snapshot(del.id).unwrap();
            (keep, del)
        };
        // Pretend a newer build upgraded this catalogue: user_version=99 plus a
        // future column and table that an old build must not touch.
        {
            let conn = Connection::open(root.join("index.db")).unwrap();
            conn.execute_batch(
                "ALTER TABLE snapshots ADD COLUMN future_only TEXT DEFAULT 'future';
                 CREATE TABLE future_table (x INTEGER);
                 INSERT INTO future_table VALUES (42);
                 PRAGMA user_version = 99;",
            )
            .unwrap();
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
        let _ = fs::remove_file(root.join("index.db-wal"));
        let _ = fs::remove_file(root.join("index.db-shm"));

        let db = root.join("index.db");
        let blobs_dir = root.join("blobs");
        let fp_db = file_fingerprint(&db);
        let fp_bak = file_fingerprint(&root.join(INDEX_BACKUP));
        let fp_prev = file_fingerprint(&root.join(INDEX_BACKUP_PREV));
        let blobs_before = tree_fingerprint(&blobs_dir);
        let future_tables_before: Vec<String> = {
            let conn = open_ro(&db);
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'future%' ORDER BY name")
                .unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(future_tables_before, vec!["future_table"]);

        let e1 = expect_unsupported(
            Vault::open_with_clock(&root, Arc::new(fake.clone())),
            "healthy-v99 open",
            99,
        );
        assert!(!e1.is_corruption());
        let e2 = expect_unsupported(
            Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())),
            "healthy-v99 open_recovering",
            99,
        );
        assert!(!e2.is_corruption());

        assert_eq!(
            file_fingerprint(&db),
            fp_db,
            "healthy v99: index.db bytes must be untouched by both rejected opens"
        );
        assert_eq!(
            file_fingerprint(&root.join(INDEX_BACKUP)),
            fp_bak,
            "healthy v99: .bak must be untouched"
        );
        assert_eq!(
            file_fingerprint(&root.join(INDEX_BACKUP_PREV)),
            fp_prev,
            "healthy v99: .bak.1 must be untouched"
        );
        assert_eq!(
            tree_fingerprint(&blobs_dir),
            blobs_before,
            "healthy v99: no blob may be GC'd or rewritten"
        );
        let names = dir_names(&root);
        assert!(
            names.iter().all(|n| !n.contains(".corrupt-")
                && !n.contains(".unusable-")
                && !n.starts_with("index.db.pre-migration-")),
            "healthy v99: nothing may be quarantined or migrated: {names:?}"
        );
        assert_eq!(db_user_version(&db), 99, "user_version must stay 99");
        assert_eq!(db_snapshot_count(&db), 2, "no row may be deleted/added");
        assert_eq!(
            db_i64_for_row(&db, "deleted_at", del.id),
            T0 + 3,
            "deleted_at must not be re-anchored"
        );
        assert_eq!(db_i64_for_row(&db, "deleted", del.id), 1);
        assert_eq!(db_i64_for_row(&db, "deleted", keep.id), 0);
        assert_eq!(
            db_text_for_row(&db, "title", keep.id).as_deref(),
            Some("未来版本-保留")
        );
        assert!(
            db_has_col(&db, "snapshots", "future_only"),
            "future column must be intact"
        );
        let future_tables_after: Vec<String> = {
            let conn = open_ro(&db);
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'future%' ORDER BY name")
                .unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(
            future_tables_after, future_tables_before,
            "future tables must be intact"
        );
    }

    // ---------------- (b) legacy old-schema vault at user_version=99 --------
    {
        let sb = Sandbox::new("future_schema_legacy");
        let root = sb.dir("vault");
        let fake = FakeClock::new(T0);
        {
            let db = LegacyDb::create(&root, LEGACY_SEED_LIKE);
            db.add(
                1,
                SID_A,
                FILE,
                "旧保护-1",
                "pre_restore",
                100,
                0,
                0,
                b"future-legacy-rp-1",
            );
            db.add(
                2,
                SID_A,
                FILE,
                "旧保护-2",
                "pre_restore",
                200,
                0,
                0,
                b"future-legacy-rp-2",
            );
            db.add(
                3,
                SID_A,
                FILE,
                "旧已删-3",
                "manual",
                300,
                1,
                0,
                b"future-legacy-del-3",
            );
            db.finish();
        }
        {
            let conn = Connection::open(root.join("index.db")).unwrap();
            conn.pragma_update(None, "user_version", 99).unwrap();
        }
        let db = root.join("index.db");
        let blobs_dir = root.join("blobs");
        let fp_db = file_fingerprint(&db);
        let blobs_before = tree_fingerprint(&blobs_dir);
        let names_before = dir_names(&root);
        let e1 = expect_unsupported(
            Vault::open_with_clock(&root, Arc::new(fake.clone())),
            "legacy-v99 open",
            99,
        );
        assert!(!e1.is_corruption());
        let e2 = expect_unsupported(
            Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())),
            "legacy-v99 open_recovering",
            99,
        );
        assert!(!e2.is_corruption());
        assert_eq!(
            file_fingerprint(&db),
            fp_db,
            "legacy v99: no ALTER/migration may touch index.db (bytes unchanged)"
        );
        assert_eq!(
            tree_fingerprint(&blobs_dir),
            blobs_before,
            "legacy v99: blobs unchanged"
        );
        assert_eq!(
            db_user_version(&db),
            99,
            "legacy v99: user_version must stay 99"
        );
        assert!(
            !db_has_col(&db, "snapshots", "note"),
            "legacy v99 must be rejected before ADD COLUMN note (legacy schema stays legacy)"
        );
        let tables = db_tables(&db);
        assert!(
            tables.iter().all(|t| t != "meta" && t != "ui_state"),
            "legacy v99: new tables must not be created: {tables:?}"
        );
        let idx_count: i64 = open_ro(&db)
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![UNIQUE_RP_INDEX],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_count, 0, "legacy v99: unique index must not be created");
        assert_eq!(db_snapshot_count(&db), 3, "legacy v99: rows unchanged");
        assert_eq!(
            db_active_rp_ids(&db, SID_A, FILE),
            vec![2, 1],
            "legacy v99: active RPs must not be demoted"
        );
        assert_eq!(
            db_i64_for_row(&db, "deleted_at", 3),
            0,
            "legacy v99: old deleted row must not be anchored at T0"
        );
        let names_after = dir_names(&root);
        assert!(
            names_after.iter().all(|n| !n.contains(".corrupt-")
                && !n.contains(".unusable-")
                && !n.starts_with("index.db.pre-migration-")),
            "legacy v99: no pre-migration backup or quarantine may be created: {names_after:?}"
        );
        assert_eq!(
            names_after, names_before,
            "legacy v99: rejected opens must not add any file (no backup/WAL/quarantine)"
        );
    }

    // ---------------- (c) corrupt live index + newer-schema `.bak` candidate -
    {
        let sb = Sandbox::new("future_schema_bak_candidate");
        let root = sb.dir("vault");
        let fake = FakeClock::new(T0);
        let high = root.join("future_v99_image.db");
        let (keep, _second) = {
            let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
            let keep = create_manual(&v, "高版本备份-保留", b"future-bak-keep");
            let second = create_manual(&v, "高版本备份-第二", b"future-bak-second");
            // Standalone current image, then pretend a newer build wrote it.
            v.raw_connection()
                .execute(
                    "VACUUM INTO ?1",
                    params![high.to_string_lossy().to_string()],
                )
                .unwrap();
            (keep, second)
        };
        {
            let conn = Connection::open(&high).unwrap();
            conn.pragma_update(None, "user_version", 99).unwrap();
        }
        // `.bak` is now the newer-schema candidate; `.bak.1` stays a valid v2
        // backup that contains `keep` (first generation).
        assert!(db_has_row(&root.join(INDEX_BACKUP_PREV), keep.id));
        assert_eq!(
            db_user_version(&root.join(INDEX_BACKUP_PREV)),
            SCHEMA_VERSION
        );
        fs::copy(&high, root.join(INDEX_BACKUP)).unwrap();
        let _ = fs::remove_file(&high);
        let high_fp = file_fingerprint(&root.join(INDEX_BACKUP));
        let good_fp = file_fingerprint(&root.join(INDEX_BACKUP_PREV));
        let blobs_before = tree_fingerprint(&root.join("blobs"));
        let high_junk = b"corrupt live index above a newer-schema backup".to_vec();
        fs::write(root.join("index.db"), &high_junk).unwrap();
        let _ = fs::remove_file(root.join("index.db-wal"));
        let _ = fs::remove_file(root.join("index.db-shm"));

        let e = expect_unsupported(
            Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())),
            "corrupt-live + newer-schema .bak",
            99,
        );
        assert!(!e.is_corruption());
        assert_eq!(
            file_fingerprint(&root.join(INDEX_BACKUP)),
            high_fp,
            "newer-schema .bak candidate must be left byte-identical"
        );
        assert_eq!(
            file_fingerprint(&root.join(INDEX_BACKUP_PREV)),
            good_fp,
            "valid older .bak.1 must not be overwritten or promoted"
        );
        assert_eq!(
            tree_fingerprint(&root.join("blobs")),
            blobs_before,
            "blobs must not be GC'd during the rejected recovery"
        );
        assert_eq!(
            db_user_version(&root.join(INDEX_BACKUP_PREV)),
            SCHEMA_VERSION
        );
        assert!(db_has_row(&root.join(INDEX_BACKUP_PREV), keep.id));
        // The candidate was copied to index.db before rejection and must stay
        // there (never leave the vault without an index.db) and must remain v99.
        let names = dir_names(&root);
        assert!(
            names.iter().all(|n| !n.contains(".unusable-")),
            "no backup may be marked unusable: {names:?}"
        );
        assert!(
            root.join("index.db").is_file(),
            "candidate index must remain in place instead of leaving index.db missing"
        );
        assert_eq!(
            db_user_version(&root.join("index.db")),
            99,
            "index.db must stay the newer schema, never downgraded"
        );
        assert!(
            db_has_row(&root.join("index.db"), keep.id),
            "newer v99 image content untouched"
        );
        // The genuinely corrupt live index was quarantined before the backup attempt.
        let quarantined: Vec<String> = dir_names(&root)
            .into_iter()
            .filter(|n| n.starts_with("index.db.corrupt-"))
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "only the corrupt live index is quarantined: {quarantined:?}"
        );
        assert_eq!(fs::read(root.join(&quarantined[0])).unwrap(), high_junk);
    }
}

// ---------------------------------------------------------------------------
// Red-team R1: missing / zero-byte / wiped index must be recovered from
// backups (never GC surviving blobs); with no usable backup, rebuild empty but
// preserve blobs and never let a new snapshot collide with a tombstone id.
// ---------------------------------------------------------------------------

/// `index.db` missing or 0 bytes while `.bak` is usable: `open_recovering` must
/// restore all rows from `.bak` (not rebuild an empty vault), quarantine a
/// zero-byte live file, leave the upgrade anchor at T0 and never delete or
/// rewrite surviving blobs. Both rolling generations are re-seeded.
#[test]
fn open_recovering_restores_missing_or_zero_byte_index_from_bak_and_preserves_blobs() {
    for mode in ["missing", "zero"] {
        let sb = Sandbox::new(&format!("recover_index_{mode}"));
        let root = sb.dir("vault");
        let fake = FakeClock::new(T0);
        let (keep, second) = {
            let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
            let keep = create_manual(&v, "缺索引保留-1", b"missing-index-keep-1");
            let second = create_manual(&v, "缺索引保留-2", b"missing-index-keep-2");
            (keep, second)
        };
        // `.bak` (newest) has both rows; `.bak.1` has at least `keep`.
        assert!(db_has_row(&root.join(INDEX_BACKUP), keep.id));
        assert!(db_has_row(&root.join(INDEX_BACKUP), second.id));
        assert!(db_has_row(&root.join(INDEX_BACKUP_PREV), keep.id));
        let blob_dir = root.join("blobs");
        let blobs_before = tree_fingerprint(&blob_dir);
        let blob_names_before = dir_names(&blob_dir);
        assert!(!blob_names_before.is_empty());

        let db = root.join("index.db");
        let _ = fs::remove_file(root.join("index.db-wal"));
        let _ = fs::remove_file(root.join("index.db-shm"));
        if mode == "missing" {
            fs::remove_file(&db).unwrap();
            assert!(!db.exists());
        } else {
            fs::write(&db, b"").unwrap();
            assert_eq!(fs::metadata(&db).unwrap().len(), 0);
        }
        fake.advance(10);

        let (v, warning) =
            Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let warning = warning
            .unwrap_or_else(|| panic!("{mode}: missing/empty index must trigger backup recovery"));
        assert!(
            warning.contains(INDEX_BACKUP),
            "{mode}: warning should name the recovered backup: {warning}"
        );
        if mode == "zero" {
            assert!(
                warning.contains("0 字节"),
                "{mode}: warning should describe the zero-byte index: {warning}"
            );
        } else {
            assert!(
                warning.contains("缺失"),
                "{mode}: warning should describe the missing index: {warning}"
            );
        }
        assert_eq!(
            v.upgrade_ts().unwrap(),
            Some(T0),
            "{mode}: recovery must not move the anchor"
        );
        let mut ids: Vec<i64> = v
            .list_all_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![keep.id, second.id],
            "{mode}: both rows must be restored from .bak"
        );
        assert_eq!(
            v.read_snapshot_bytes(keep.id).unwrap().2,
            b"missing-index-keep-1"
        );
        assert_eq!(
            v.read_snapshot_bytes(second.id).unwrap().2,
            b"missing-index-keep-2"
        );
        assert_eq!(
            tree_fingerprint(&blob_dir),
            blobs_before,
            "{mode}: surviving blobs must not be GC'd/rewritten when recovering a missing or empty index"
        );
        assert_eq!(
            dir_names(&blob_dir),
            blob_names_before,
            "{mode}: blob file set must be unchanged"
        );
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let p = root.join(name);
            assert!(db_integrity_ok(&p), "{mode}: {name} integrity");
            assert_eq!(
                db_user_version(&p),
                SCHEMA_VERSION,
                "{mode}: {name} version"
            );
            assert!(
                db_has_row(&p, keep.id) && db_has_row(&p, second.id),
                "{mode}: {name} rows"
            );
        }
        if mode == "zero" {
            assert!(
                quarantine_names(&root)
                    .iter()
                    .any(|n| n.starts_with("index.db.corrupt-")),
                "zero-byte live index should be kept as .corrupt-* forensics"
            );
        }
        drop(v);

        let (v2, warning2) =
            Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
        assert!(
            warning2.is_none(),
            "{mode}: healthy reopen after recovery must not warn: {warning2:?}"
        );
        assert_eq!(v2.list_all_snapshots(SID_A, FILE).unwrap().len(), 2);
        assert_eq!(
            v2.read_snapshot_bytes(second.id).unwrap().2,
            b"missing-index-keep-2"
        );
        assert_eq!(
            tree_fingerprint(&blob_dir),
            blobs_before,
            "{mode}: blobs still untouched after reopen"
        );
    }
}

/// No usable backup at all (index + .bak + .bak.1 deleted, blobs + tombstone
/// ledger survive): `open_recovering` must rebuild an empty catalogue but keep
/// every blob file on disk (no GC), warn about the blobs directory and never
/// claim export/recovery; a snapshot created afterwards gets a fresh id above
/// the tombstoned id, keeps the same raw_hash as the purged row and survives
/// reopens, while the preserved orphan blob is never swept.
#[test]
fn open_recovering_without_usable_backup_rebuilds_empty_preserves_blobs_and_new_ids_survive_tombstone(
) {
    let sb = Sandbox::new("empty_rebuild_preserve");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let (a, b) = {
        let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
        let a = create_manual(&v, "丢失索引-已彻底删除", b"empty-rebuild-victim");
        let b = create_manual(&v, "丢失索引-保留数据", b"empty-rebuild-keeper");
        fake.advance(1);
        v.soft_delete_snapshot(a.id).unwrap();
        v.purge_snapshot_permanently(a.id).unwrap();
        (a, b)
    };
    let _ = b;
    let blob_dir = root.join("blobs");
    let blobs_before = tree_fingerprint(&blob_dir);
    let blob_names_before = dir_names(&blob_dir);
    assert!(
        !blob_names_before.is_empty(),
        "keeper's blob (only surviving payload) must exist before rebuild"
    );
    for name in [
        "index.db",
        "index.db-wal",
        "index.db-shm",
        INDEX_BACKUP,
        INDEX_BACKUP_PREV,
    ] {
        let _ = fs::remove_file(root.join(name));
    }

    fake.set(T0 + 100);
    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.unwrap_or_else(|| panic!("empty rebuild must warn"));
    assert!(
        warning.contains("重建空索引"),
        "warning should explain the empty rebuild: {warning}"
    );
    assert!(
        warning.contains("blobs"),
        "warning should point at the preserved blobs directory: {warning}"
    );
    assert!(
        !warning.contains("可导出恢复") && !warning.contains("导出恢复"),
        "warning must not promise export-based recovery: {warning}"
    );
    assert!(
        v.list_all_snapshots(SID_A, FILE).unwrap().is_empty(),
        "rebuild starts with an empty snapshot catalogue"
    );
    assert!(v.list_known_profiles().unwrap().is_empty());
    assert!(
        v.take_warnings().is_empty(),
        "empty rebuild itself should not record further unexpected warnings"
    );
    assert_eq!(
        tree_fingerprint(&blob_dir),
        blobs_before,
        "empty rebuild must NOT delete or rewrite surviving blobs"
    );
    assert_eq!(
        dir_names(&blob_dir),
        blob_names_before,
        "every surviving blob payload stays on disk"
    );
    assert!(
        root.join(INDEX_BACKUP).is_file(),
        "empty rebuild seeds .bak"
    );
    assert_eq!(db_user_version(&root.join(INDEX_BACKUP)), SCHEMA_VERSION);
    assert_eq!(
        v.read_tombstones().unwrap().len(),
        1,
        "tombstone ledger survives the rebuild"
    );

    // A new snapshot with the same raw content as the purged row: its id must
    // not be reused (id floor) and it must not be filtered by the old tombstone.
    let c = create_manual(&v, "重建后同内容新快照", b"empty-rebuild-victim");
    assert_ne!(
        c.id, a.id,
        "a new snapshot must never reuse a tombstoned snapshot id"
    );
    assert!(
        c.id > a.id,
        "id floor should push new ids above tombstoned ids: new {} old {}",
        c.id,
        a.id
    );
    assert_eq!(
        c.raw_hash, a.raw_hash,
        "test setup: same raw_hash as the tombstoned row"
    );
    assert_eq!(
        v.read_snapshot_bytes(c.id).unwrap().2,
        b"empty-rebuild-victim"
    );
    assert!(!v.get_snapshot_record(c.id).unwrap().deleted);
    assert_eq!(
        v.list_all_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![c.id]
    );
    drop(v);

    fake.set(T0 + 200);
    let (v2, warning2) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        warning2.is_none(),
        "reopen of the rebuilt vault with rows must be clean: {warning2:?}"
    );
    assert!(
        v2.get_snapshot_record(c.id).is_ok(),
        "new snapshot with the old raw_hash must not be filtered by the old tombstone"
    );
    assert_eq!(
        v2.read_snapshot_bytes(c.id).unwrap().2,
        b"empty-rebuild-victim"
    );
    assert!(v2
        .list_all_snapshots(SID_A, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != a.id));
    assert_eq!(v2.read_tombstones().unwrap().len(), 1);
    let names_after = dir_names(&blob_dir);
    for n in &blob_names_before {
        assert!(
            names_after.contains(n),
            "preserved orphan blob {n} must still exist after reopen: {names_after:?}"
        );
    }
    assert_eq!(
        names_after.len(),
        blob_names_before.len() + 1,
        "the new snapshot adds one blob next to the preserved orphan: {names_after:?}"
    );
    drop(v2);

    // Normal open (not recovering) must honour the persisted preserve marker too.
    let v3 = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(v3.get_snapshot_record(c.id).is_ok());
    assert_eq!(
        v3.read_snapshot_bytes(c.id).unwrap().2,
        b"empty-rebuild-victim"
    );
    let names_after_normal = dir_names(&blob_dir);
    for n in &blob_names_before {
        assert!(
            names_after_normal.contains(n),
            "preserved orphan blob {n} must survive a normal open: {names_after_normal:?}"
        );
    }
}

/// Red-team R2: a torn/partial last line in the tombstone ledger (crash during
/// append) must be skipped without hiding earlier or later valid records; the
/// next append must isolate the fragment on its own line (append-only), and the
/// record written after the tear must still block resurrection from a stale backup.
#[test]
fn torn_tombstone_tail_is_isolated_and_does_not_hide_later_purges() {
    let sb = Sandbox::new("torn_tombstone_ledger");
    let root = sb.dir("vault");
    let fake = FakeClock::new(T0);
    let v = Vault::open_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let a = create_manual(&v, "断账本A", b"torn-ledger-a");
    let b = create_manual(&v, "断账本B", b"torn-ledger-b");
    let c = create_manual(&v, "断账本C", b"torn-ledger-c");
    fake.advance(1);
    v.soft_delete_snapshot(a.id).unwrap();
    v.purge_snapshot_permanently(a.id).unwrap();
    let ledger = v.tombstone_path();
    assert_eq!(v.read_tombstones().unwrap().len(), 1);

    // Simulate a crash in the middle of the next append: partial JSON, no newline.
    let torn = b"{\"id\": 424242, \"raw_hash\": \"deadbeef\", \"ts\": 18000000";
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&ledger).unwrap();
        f.write_all(torn).unwrap();
        f.sync_all().unwrap();
    }
    let raw_torn = fs::read(&ledger).unwrap();
    assert!(raw_torn.ends_with(torn));
    let parsed = v.read_tombstones().unwrap();
    assert_eq!(
        parsed.len(),
        1,
        "torn tail is skipped; the earlier valid tombstone is still read"
    );
    assert_eq!(parsed[0].id, a.id);
    let warn_torn = v.take_warnings().join("\n");
    assert!(
        warn_torn.contains(TOMBSTONE_FILE),
        "torn line should be reported as a warning: {warn_torn}"
    );

    // Capture a stale backup that still contains B, then purge B through the API.
    fake.advance(1);
    v.soft_delete_snapshot(b.id).unwrap();
    let stale = sb.root().join("stale_before_b_purge.db");
    fs::copy(root.join(INDEX_BACKUP), &stale).unwrap();
    assert!(
        db_has_row(&stale, b.id),
        "stale backup must contain B before its purge"
    );
    let out = v.purge_snapshot_permanently(b.id).unwrap();
    assert_eq!(out.purged_ids, vec![b.id]);
    let raw_after = fs::read(&ledger).unwrap();
    assert!(
        raw_after.starts_with(&raw_torn),
        "ledger remains append-only; torn fragment kept for forensics"
    );
    let text = String::from_utf8_lossy(&raw_after);
    assert!(
        text.contains("\n{\"id\":"),
        "the new tombstone must start on its own line after the torn tail: {text}"
    );
    let toms = v.read_tombstones().unwrap();
    assert_eq!(
        toms.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![a.id, b.id],
        "the record appended after the torn tail must be parsed (not concatenated onto the fragment)"
    );
    let warnings_after = v.take_warnings().join("\n");
    assert!(
        warnings_after.contains(TOMBSTONE_FILE),
        "torn line warning persists on read: {warnings_after}"
    );
    drop(v);

    // Restore the stale backup: B must be filtered by the valid record following the tear.
    fs::write(
        root.join("index.db"),
        b"corrupt live index for torn tombstone test",
    )
    .unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::copy(&stale, root.join(INDEX_BACKUP)).unwrap();
    fs::write(
        root.join(INDEX_BACKUP_PREV),
        b"previous backup deliberately corrupted",
    )
    .unwrap();
    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(
        warning.to_lowercase().contains("tombstone"),
        "warning should mention tombstone application: {warning}"
    );
    assert!(
        warning.contains(TOMBSTONE_FILE),
        "recovery warning should include the torn-line warning: {warning}"
    );
    assert!(
        matches!(v2.get_snapshot_record(b.id), Err(StorageError::NotFound(_))),
        "B must not resurrect: its tombstone follows a torn tail and must still be applied"
    );
    assert!(matches!(
        v2.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        v2.list_all_snapshots(SID_A, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![c.id],
        "only C remains after filtering both valid tombstones"
    );
    assert_eq!(v2.read_snapshot_bytes(c.id).unwrap().2, b"torn-ledger-c");
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let p = root.join(name);
        assert!(db_integrity_ok(&p), "{name} integrity");
        assert!(
            !db_has_row(&p, a.id) && !db_has_row(&p, b.id),
            "{name} scrubbed of both purged rows"
        );
        assert!(db_has_row(&p, c.id), "{name} keeps C");
    }
    let raw_final = fs::read(&ledger).unwrap();
    assert!(
        raw_final.starts_with(&raw_torn),
        "torn fragment is preserved for forensics"
    );
    assert_eq!(
        v2.read_tombstones()
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        vec![a.id, b.id],
        "both valid tombstones remain readable after recovery"
    );
    drop(v2);
    let (v3, w3) = Vault::open_recovering_with_clock(&root, Arc::new(fake.clone())).unwrap();
    assert!(
        w3.is_none(),
        "healthy reopen after torn-ledger recovery must not warn: {w3:?}"
    );
    assert!(matches!(
        v3.get_snapshot_record(b.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v3.read_snapshot_bytes(c.id).unwrap().2, b"torn-ledger-c");
}

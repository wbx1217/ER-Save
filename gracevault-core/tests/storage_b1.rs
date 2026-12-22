//! Independent Batch 1 storage-safety integration tests (task-11).
//!
//! These tests use only the public `gracevault_core::storage` API (plus direct
//! `rusqlite` access to the vault's on-disk files for assertions and fault
//! injection). They are deliberately separate from the private unit tests in
//! `src/storage/tests.rs`.
//!
//! Sandbox: every test owns `migration/gracevault-core/target/test-tmp/b1-*`
//! and removes it on drop. No real vault, save, settings or registry path is
//! touched. Time is driven exclusively by `FakeClock`; no `sleep` is used.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::clock::FakeClock;
use gracevault_core::storage::{
    atomic_write_preserving_readonly, SaveMetadata, SnapshotRecord, StorageError, Vault,
    INDEX_BACKUP, INDEX_BACKUP_PREV, PURGE_REASON_EXPIRED, PURGE_REASON_PRUNE, PURGE_REASON_USER,
    RESTORE_POINT_TITLE, RETENTION_SECS, TOMBSTONE_FILE, UNIQUE_RP_INDEX,
};
use rusqlite::{params, Connection};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const FILE2: &str = "ER0001.sl2";

// ---------------------------------------------------------------------------
// Sandbox + fixture helpers
// ---------------------------------------------------------------------------

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn clear_readonly_tree(p: &Path) {
    if let Ok(meta) = fs::metadata(p) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(p, perms);
        }
    }
    if p.is_dir() {
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                clear_readonly_tree(&e.path());
            }
        }
    }
}

fn set_readonly(p: &Path, ro: bool) {
    let mut perms = fs::metadata(p).unwrap().permissions();
    perms.set_readonly(ro);
    fs::set_permissions(p, perms).unwrap();
}

fn is_readonly(p: &Path) -> bool {
    fs::metadata(p).unwrap().permissions().readonly()
}

/// Unique scratch directory under the crate's `target/test-tmp` (the OS temp
/// directory is not writable in this environment). Removed on drop.
struct TestRoot {
    path: PathBuf,
}

impl TestRoot {
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp");
        fs::create_dir_all(&base)
            .unwrap_or_else(|e| panic!("create_dir_all {} failed: {e}", base.display()));
        let n = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = base.join(format!("b1-{tag}-{}-{n}", std::process::id()));
        clear_readonly_tree(&path);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("create_dir_all {} failed: {e}", path.display()));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        clear_readonly_tree(&self.path);
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// One fake-clock vault rooted in a `TestRoot`. `vault` is an `Option` so tests
/// can close the handle before tampering with on-disk files.
struct Env {
    vault: Option<Vault>,
    clock: FakeClock,
    root: TestRoot,
}

impl Env {
    fn open(tag: &str, t0: i64) -> Self {
        let root = TestRoot::new(tag);
        let clock = FakeClock::new(t0);
        let vault = Vault::open_with_clock(root.path(), Arc::new(clock.clone())).unwrap();
        Self {
            vault: Some(vault),
            clock,
            root,
        }
    }

    fn vault(&self) -> &Vault {
        self.vault.as_ref().expect("vault is closed")
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn close(&mut self) {
        self.vault = None;
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Close the SQLite handle before TestRoot removes the directory.
        self.vault = None;
    }
}

fn raw(seed: u8) -> Vec<u8> {
    (0..4096u32)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

/// Deterministic incompressible-ish bytes for real keyframe/delta compression.
fn noisy(seed: u32, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut x = seed.wrapping_mul(0x9E37_79B9).wrapping_add(1);
    for b in out.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    out
}

fn create(
    v: &Vault,
    sid: &str,
    file: &str,
    category: &str,
    starred: bool,
    bytes: &[u8],
) -> SnapshotRecord {
    v.create_snapshot(
        sid,
        file,
        "title",
        category,
        starred,
        bytes,
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap()
}

fn create_manual(v: &Vault, bytes: &[u8]) -> SnapshotRecord {
    create(v, SID, FILE, "manual", false, bytes)
}

fn create_rp(v: &Vault, bytes: &[u8]) -> SnapshotRecord {
    v.create_restore_point(SID, FILE, bytes, &SaveMetadata::default())
        .unwrap()
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn dir_entries_with_bytes(dir: &Path) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| {
                    let len = e.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
                    (e.file_name().to_string_lossy().to_string(), len)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn gvtmp_leftovers(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.contains(".gvtmp"))
                    .unwrap_or(false)
                {
                    out.push(p);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

fn scalar<P: rusqlite::Params>(conn: &Connection, sql: &str, p: P) -> i64 {
    conn.query_row(sql, p, |r| r.get(0)).unwrap()
}

fn table_has_snapshot(conn: &Connection, id: i64) -> bool {
    scalar(
        conn,
        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id = ?1)",
        params![id],
    ) != 0
}

/// Query a backup/stale image without ever creating a missing file.
fn backup_has(root: &Path, name: &str, id: i64) -> bool {
    let path = root.join(name);
    assert!(
        path.is_file(),
        "backup image does not exist: {}",
        path.display()
    );
    let conn = Connection::open(&path).unwrap();
    table_has_snapshot(&conn, id)
}

fn blob_id_of(conn: &Connection, snapshot_id: i64) -> String {
    conn.query_row(
        "SELECT blob_id FROM snapshots WHERE id = ?1",
        params![snapshot_id],
        |r| r.get(0),
    )
    .unwrap()
}

/// `(blob_id, is_keyframe, base_blob_id)` of the blob a snapshot references.
fn blob_meta(conn: &Connection, snapshot_id: i64) -> (String, i64, Option<String>) {
    conn.query_row(
        "SELECT b.blob_id, b.is_keyframe, b.base_blob_id
         FROM snapshots s JOIN blobs b ON s.blob_id = b.blob_id
         WHERE s.id = ?1",
        params![snapshot_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}

fn active_rp_count(conn: &Connection) -> i64 {
    scalar(
        conn,
        "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
        [],
    )
}

fn ids(records: &[SnapshotRecord]) -> Vec<i64> {
    let mut v: Vec<i64> = records.iter().map(|r| r.id).collect();
    v.sort_unstable();
    v
}

// ---------------------------------------------------------------------------
// 1. 30-day retention boundary (fake clock, no sleeps)
// ---------------------------------------------------------------------------

#[test]
fn retention_exact_30d_boundary_keeps_29d235959_and_cleans_at_30d() {
    let t0 = 1_800_000_000i64;
    let env = Env::open("retention-exact", t0);
    let t0_row: SnapshotRecord;
    let blob_path: PathBuf;
    {
        let v = env.vault();
        let s = create_manual(v, &raw(1));
        t0_row = s.clone();
        v.soft_delete_snapshot(s.id).unwrap();

        let rec = v.get_snapshot_record(s.id).unwrap();
        assert!(rec.deleted);
        assert_eq!(
            rec.deleted_at, t0,
            "deleted_at must come from the injected clock"
        );

        let blob_id = blob_id_of(v.raw_connection(), s.id);
        blob_path = v.blobs_dir().join(format!("{blob_id}.zst"));
        assert!(blob_path.is_file());

        // Clock rollback must only delay cleanup, never clean early.
        env.clock.set(t0 - 100);
        let out = v.cleanup_expired_deleted().unwrap();
        assert!(
            out.is_empty(),
            "clock rollback must not clean anything: {out:?}"
        );
        assert_eq!(out.count(), 0);
        assert!(v.read_tombstones().unwrap().is_empty());
        assert!(v.get_snapshot_record(s.id).is_ok());

        // 29d 23:59:59 after deletion: still retained.
        env.clock.set(t0 + RETENTION_SECS - 1);
        let out = v.cleanup_expired_deleted().unwrap();
        assert!(
            out.purged_ids.is_empty(),
            "T0+29d23:59:59 must be kept: {out:?}"
        );
        assert_eq!(out.count(), 0);
        assert!(v.read_tombstones().unwrap().is_empty());
        assert!(
            v.get_snapshot_record(s.id).unwrap().deleted,
            "row must still be in the recycle bin one second before the boundary"
        );
        assert_eq!(
            ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
            vec![s.id]
        );

        // Exactly T0+30d: `now - deleted_at >= 30*86400` is inclusive.
        env.clock.set(t0 + RETENTION_SECS);
        let out = v.cleanup_expired_deleted().unwrap();
        assert_eq!(out.purged_ids, vec![s.id]);
        assert_eq!(out.count(), 1);
        assert!(
            out.blobs_removed >= 1,
            "the unshared blob must be GC'd: {out:?}"
        );
        assert!(out.bytes_freed > 0);
        assert!(
            out.warning.is_none(),
            "no post-commit failure expected: {:?}",
            out.warning
        );

        assert!(matches!(
            v.get_snapshot_record(s.id),
            Err(StorageError::NotFound(id)) if id == s.id
        ));
        assert!(matches!(
            v.undelete_snapshot(s.id),
            Err(StorageError::NotFound(_))
        ));
        assert!(v.list_snapshots(SID, FILE).unwrap().is_empty());
        assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
        assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
        assert!(v.list_known_profiles().unwrap().is_empty());
        assert!(
            !blob_path.exists(),
            "unreferenced blob file must be removed"
        );
        assert_eq!(
            scalar(
                v.raw_connection(),
                "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
                params![blob_id]
            ),
            0
        );

        let toms = v.read_tombstones().unwrap();
        assert_eq!(toms.len(), 1);
        let t = &toms[0];
        assert_eq!(t.id, s.id);
        assert_eq!(t.raw_hash, s.raw_hash);
        assert_eq!(t.reason, PURGE_REASON_EXPIRED);
        assert_eq!(t.ts, t0 + RETENTION_SECS);
        assert_eq!(t.deleted_at, Some(t0));
        assert!(v.tombstone_path().is_file());

        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            assert!(
                !backup_has(env.root(), name, s.id),
                "{name} still contains the expired row"
            );
        }

        // A second cleanup is a no-op and does not append to the ledger.
        let again = v.cleanup_expired_deleted().unwrap();
        assert!(again.is_empty());
        assert_eq!(v.read_tombstones().unwrap().len(), 1);
    }
    let _ = t0_row;
}

#[test]
fn retention_cutoff_is_deleted_at_not_created_at_and_includes_equality() {
    let t0 = 1_800_100_000i64;
    let env = Env::open("retention-cutoff", t0);
    let v = env.vault();
    // Both rows are CREATED at T0 (older than 30 days by the time we clean),
    // but they are deleted later; only deleted_at may decide expiry.
    let a = create_manual(v, &raw(11));
    let b = create_manual(v, &raw(12));
    assert_eq!((a.created_at, b.created_at), (t0, t0));
    env.clock.set(t0 + 10);
    v.soft_delete_snapshot(a.id).unwrap();
    env.clock.set(t0 + 20);
    v.soft_delete_snapshot(b.id).unwrap();
    assert_eq!(v.get_snapshot_record(a.id).unwrap().deleted_at, t0 + 10);
    assert_eq!(v.get_snapshot_record(b.id).unwrap().deleted_at, t0 + 20);

    // T0+30d: created 30 days ago, but deleted_at is after the cutoff -> keep both.
    env.clock.set(t0 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert!(
        out.purged_ids.is_empty(),
        "created_at must not drive expiry: {out:?}"
    );
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        ids(&[a.clone(), b.clone()])
    );

    // 1s before A's exact cutoff -> still nothing.
    env.clock.set(t0 + RETENTION_SECS + 9);
    assert!(v.cleanup_expired_deleted().unwrap().is_empty());

    // A's `deleted_at == now - 30d` (exact equality): A expires, B stays.
    env.clock.set(t0 + RETENTION_SECS + 10);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![a.id]);
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v.get_snapshot_record(b.id).unwrap().deleted_at, t0 + 20);
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        vec![b.id]
    );

    // 1s before B's cutoff -> still kept; at its exact cutoff -> purged.
    env.clock.set(t0 + RETENTION_SECS + 19);
    assert!(v.cleanup_expired_deleted().unwrap().is_empty());
    env.clock.set(t0 + RETENTION_SECS + 20);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![b.id]);
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());

    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 2);
    let ta = toms.iter().find(|t| t.id == a.id).unwrap();
    assert_eq!(ta.ts, t0 + RETENTION_SECS + 10);
    assert_eq!(ta.deleted_at, Some(t0 + 10));
    assert_eq!(ta.raw_hash, a.raw_hash);
    let tb = toms.iter().find(|t| t.id == b.id).unwrap();
    assert_eq!(tb.ts, t0 + RETENTION_SECS + 20);
    assert_eq!(tb.deleted_at, Some(t0 + 20));
    assert_eq!(tb.raw_hash, b.raw_hash);
}

#[test]
fn retention_spares_active_restore_point_and_expires_deleted_restore_points_by_deleted_at() {
    let t0 = 1_800_200_000i64;
    let env = Env::open("retention-rp", t0);
    let v = env.vault();

    let rp1 = create_rp(v, &raw(21)); // active at T0
    env.clock.set(t0 + 5);
    let rp2 = create_rp(v, &raw(22)); // demotes rp1 at T0+5
    assert_eq!(v.get_snapshot_record(rp1.id).unwrap().deleted_at, t0 + 5);
    env.clock.set(t0 + 7);
    let rp3 = create_rp(v, &raw(23)); // demotes rp2 at T0+7
    assert_eq!(v.get_snapshot_record(rp2.id).unwrap().deleted_at, t0 + 7);
    env.clock.set(t0 + 8);
    v.soft_delete_snapshot(rp3.id).unwrap(); // old RP user-deleted at T0+8
    env.clock.set(t0 + 9);
    let rp4 = create_rp(v, &raw(24)); // new active pinned RP
    assert_eq!(rp4.created_at, t0 + 9);
    assert!(v
        .list_deleted_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != rp4.id));

    // T0+30d+4: no deleted RP is old enough yet. The active RP is present.
    env.clock.set(t0 + RETENTION_SECS + 4);
    let out = v.cleanup_expired_deleted().unwrap();
    assert!(
        out.is_empty(),
        "no deleted RP has reached 30 days yet: {out:?}"
    );
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp4.id]
    );
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp3.id, rp2.id, rp1.id],
        "deleted rows are listed by deleted_at DESC, id DESC"
    );

    // T0+30d+5: only rp1 (deleted_at == T0+5) is due; active rp4 is never selected.
    env.clock.set(t0 + RETENTION_SECS + 5);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![rp1.id]);
    assert!(out.warning.is_none(), "{:?}", out.warning);
    assert!(matches!(
        v.get_snapshot_record(rp1.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp4.id]
    );
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp3.id, rp2.id]
    );

    // T0+30d+7: rp2 expires (demoted old RP expires by its deleted_at).
    env.clock.set(t0 + RETENTION_SECS + 7);
    assert_eq!(
        v.cleanup_expired_deleted().unwrap().purged_ids,
        vec![rp2.id]
    );
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        vec![rp3.id]
    );
    // T0+30d+8: rp3 expires (user-deleted old RP also expires by deleted_at).
    env.clock.set(t0 + RETENTION_SECS + 8);
    assert_eq!(
        v.cleanup_expired_deleted().unwrap().purged_ids,
        vec![rp3.id]
    );
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());

    // Far in the future: the active pinned RP is still not touched by time cleanup.
    env.clock.set(t0 + 200 * 86_400);
    let out = v.cleanup_expired_deleted().unwrap();
    assert!(
        out.is_empty(),
        "active pinned RP must never be auto-cleaned: {out:?}"
    );
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp4.id]
    );
    assert_eq!(v.read_snapshot_bytes(rp4.id).unwrap().2, raw(24));

    let toms = v.read_tombstones().unwrap();
    let mut tom_ids: Vec<i64> = toms.iter().map(|t| t.id).collect();
    tom_ids.sort_unstable();
    assert_eq!(tom_ids, vec![rp1.id, rp2.id, rp3.id]);
    assert!(toms.iter().all(|t| t.reason == PURGE_REASON_EXPIRED));
    let t1 = toms.iter().find(|t| t.id == rp1.id).unwrap();
    assert_eq!(t1.deleted_at, Some(t0 + 5));
    let t2 = toms.iter().find(|t| t.id == rp2.id).unwrap();
    assert_eq!(t2.deleted_at, Some(t0 + 7));
    let t3 = toms.iter().find(|t| t.id == rp3.id).unwrap();
    assert_eq!(t3.deleted_at, Some(t0 + 8));
}

// ---------------------------------------------------------------------------
// 2. Hard delete / pruning: never enters the recycle bin
// ---------------------------------------------------------------------------

#[test]
fn prune_hard_deletes_oldest_unstarred_auto_and_keeps_exemptions_backups_clean() {
    // All rows share created_at=T0, so the tie-break `created_at DESC, id DESC`
    // is exercised through id ordering.
    let t0 = 1_800_300_000i64;
    let env = Env::open("prune-main", t0);
    let v = env.vault();
    let x = raw(31); // content shared by auto a1 and the manual snapshot

    let a1 = create(v, SID, FILE, "auto", false, &x);
    let mut jpeg = vec![0x41u8; 20_000];
    jpeg[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let a2 = v
        .create_snapshot(
            SID,
            FILE,
            "auto-with-thumb",
            "auto",
            false,
            &raw(32),
            &SaveMetadata::default(),
            Some(&jpeg),
            false,
        )
        .unwrap()
        .unwrap();
    let l1 = create(v, SID, FILE, "launch", false, &raw(33));
    let e1 = create(v, SID, FILE, "exit", false, &raw(34));
    let starred = create(v, SID, FILE, "auto", true, &raw(35));
    let manual = create_manual(v, &x);
    let rp = create_rp(v, &raw(36));
    let d = create(v, SID, FILE, "auto", false, &raw(37));
    v.soft_delete_snapshot(d.id).unwrap();

    let (blob_a1, kf_a1, _) = blob_meta(v.raw_connection(), a1.id);
    let (blob_a2, kf_a2, _) = blob_meta(v.raw_connection(), a2.id);
    assert_eq!(kf_a1, 1, "a1 is the profile's first keyframe");
    assert_eq!(kf_a2, 0, "a2 should be encoded as a delta on a1's keyframe");
    assert_eq!(
        blob_id_of(v.raw_connection(), manual.id),
        blob_a1,
        "manual shares a1's blob"
    );
    let blob_a1_path = v.blobs_dir().join(format!("{blob_a1}.zst"));
    let blob_a2_path = v.blobs_dir().join(format!("{blob_a2}.zst"));
    let a2_thumb = v.thumbs_dir().join(format!("{}.jpg", a2.id));
    assert!(blob_a1_path.is_file() && blob_a2_path.is_file() && a2_thumb.is_file());
    assert_eq!(
        v.get_thumbnail_bytes(a2.id).unwrap().unwrap().len(),
        jpeg.len()
    );

    // Candidates (active, unstarred, auto/launch/exit), newest first by id:
    // e1(4), l1(3), a2(2), a1(1). Keep 2 -> e1, l1; remove a2, a1 (never into bin).
    let out = v.prune_auto_snapshots(SID, FILE, 2).unwrap();
    assert_eq!(out.removed_ids, vec![a2.id, a1.id]);
    assert_eq!(out.kept, 2);
    assert!(
        out.warning.is_none(),
        "no post-commit failure expected: {:?}",
        out.warning
    );
    assert_eq!(
        out.blobs_removed, 1,
        "only a2's own delta blob is unreferenced: {out:?}"
    );

    // Removed rows are physically gone, not in any list.
    for gone in [a1.id, a2.id] {
        assert!(
            matches!(v.get_snapshot_record(gone), Err(StorageError::NotFound(id)) if id == gone)
        );
        assert!(!v
            .list_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .any(|r| r.id == gone));
        assert!(!v
            .list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .any(|r| r.id == gone));
        assert!(!v
            .list_all_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .any(|r| r.id == gone));
        assert!(!table_has_snapshot(v.raw_connection(), gone));
    }
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        vec![d.id],
        "prune must not create recycle-bin rows; the pre-existing deleted auto stays"
    );
    let active_ids = ids(&v.list_snapshots(SID, FILE).unwrap());
    assert_eq!(
        ids(&[manual.clone(), starred.clone(), l1.clone(), e1.clone()]),
        active_ids
    );
    assert_eq!(ids(&v.list_restore_points(SID, FILE).unwrap()), vec![rp.id]);
    assert_eq!(v.get_snapshot_record(d.id).unwrap().deleted_at, t0);

    // a2's thumbnail and own delta blob are physically removed; a1's blob is
    // still referenced by the manual snapshot AND as the base of surviving
    // deltas, so it must remain.
    assert!(!a2_thumb.exists(), "pruned thumbnail file must be deleted");
    assert!(
        !blob_a2_path.exists(),
        "unreferenced delta blob must be GC'd"
    );
    assert_eq!(
        scalar(
            v.raw_connection(),
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![blob_a2]
        ),
        0
    );
    assert!(blob_a1_path.is_file(), "shared/base blob must be kept");
    assert_eq!(v.read_snapshot_bytes(manual.id).unwrap().2, x);

    // Surviving deltas whose keyframe *row* was just pruned still restore.
    assert_eq!(v.read_snapshot_bytes(l1.id).unwrap().2, raw(33));
    assert_eq!(v.read_snapshot_bytes(e1.id).unwrap().2, raw(34));
    assert_eq!(v.read_snapshot_bytes(rp.id).unwrap().2, raw(36));

    // Both backup generations are scrubbed from the hard delete; survivors remain.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(env.root().join(name)).unwrap();
        assert_eq!(
            bak.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok",
            "{name} must stay a healthy image"
        );
        for gone in [a1.id, a2.id] {
            assert!(
                !backup_has(env.root(), name, gone),
                "{name} still contains pruned #{gone}"
            );
        }
        for kept in [manual.id, starred.id, l1.id, e1.id, rp.id, d.id] {
            assert!(
                backup_has(env.root(), name, kept),
                "{name} lost survivor #{kept}"
            );
        }
    }

    // Second pass: keep 1 of [e1, l1] -> l1 removed; e1 still restorable.
    let out2 = v.prune_auto_snapshots(SID, FILE, 1).unwrap();
    assert_eq!(out2.removed_ids, vec![l1.id]);
    assert_eq!(out2.kept, 1);
    assert!(matches!(
        v.get_snapshot_record(l1.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v.read_snapshot_bytes(e1.id).unwrap().2, raw(34));

    // Third pass: max_keep=0 removes the last auto; case-insensitive filename
    // lookup hits the same profile. Manual/starred/RP/deleted are untouched.
    let out3 = v.prune_auto_snapshots(SID, "er0000.sl2", 0).unwrap();
    assert_eq!(out3.removed_ids, vec![e1.id]);
    assert_eq!(out3.kept, 0);
    assert!(matches!(
        v.get_snapshot_record(e1.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        ids(&v.list_snapshots(SID, FILE).unwrap()),
        ids(&[manual.clone(), starred.clone()])
    );
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        vec![d.id]
    );
    assert_eq!(ids(&v.list_restore_points(SID, FILE).unwrap()), vec![rp.id]);
    assert_eq!(
        ids(&v.list_all_snapshots(SID, FILE).unwrap()),
        ids(&[manual.clone(), starred.clone(), rp.clone(), d.clone()])
    );
    assert_eq!(v.read_snapshot_bytes(manual.id).unwrap().2, x);
    assert_eq!(v.read_snapshot_bytes(starred.id).unwrap().2, raw(35));
    assert_eq!(v.read_snapshot_bytes(rp.id).unwrap().2, raw(36));
    assert_eq!(v.read_snapshot_bytes(d.id).unwrap().2, raw(37));

    // Tombstones record every pruned id with the prune reason and raw hash.
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 4);
    let mut tom_ids: Vec<i64> = toms.iter().map(|t| t.id).collect();
    tom_ids.sort_unstable();
    let mut expected = vec![a1.id, a2.id, l1.id, e1.id];
    expected.sort_unstable();
    assert_eq!(tom_ids, expected);
    for t in &toms {
        assert_eq!(t.reason, PURGE_REASON_PRUNE);
        assert_eq!(t.ts, t0);
        let raw_hash = match t.id {
            id if id == a1.id => &a1.raw_hash,
            id if id == a2.id => &a2.raw_hash,
            id if id == l1.id => &l1.raw_hash,
            _ => &e1.raw_hash,
        };
        assert_eq!(&t.raw_hash, raw_hash);
    }
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        for gone in [a1.id, a2.id, l1.id, e1.id] {
            assert!(
                !backup_has(env.root(), name, gone),
                "{name} still contains pruned #{gone}"
            );
        }
        for kept in [manual.id, starred.id, rp.id, d.id] {
            assert!(backup_has(env.root(), name, kept));
        }
    }
}

#[test]
fn prune_max_keep_boundaries_are_case_insensitive_and_profile_scoped() {
    let t0 = 1_800_350_000i64;
    let env = Env::open("prune-boundary", t0);
    let v = env.vault();

    // Another steam_id using the same filename must never be touched by Q's prune.
    let other_auto = create(v, SID, FILE2, "auto", false, &raw(41));
    let other_manual = create(v, SID, FILE2, "manual", false, &raw(42));
    // The same steam_id but another filename must also be isolated.
    let p_auto = create(v, SID2, "ER0002.sl2", "auto", false, &raw(43));
    let p_manual = create(v, SID2, "ER0002.sl2", "manual", false, &raw(44));

    let q1 = create(v, SID2, FILE2, "auto", false, &raw(51));
    env.clock.advance(1);
    let q2 = create(v, SID2, FILE2, "auto", false, &raw(52));
    env.clock.advance(1);
    let q3 = create(v, SID2, FILE2, "auto", false, &raw(53));

    // max_keep >= candidate count (and u32::MAX) are no-ops.
    for keep in [5u32, 3, u32::MAX] {
        let out = v.prune_auto_snapshots(SID2, FILE2, keep).unwrap();
        assert!(
            out.removed_ids.is_empty(),
            "max_keep={keep} must not remove anything: {out:?}"
        );
        assert!(out.warning.is_none());
    }
    let noop = v.prune_auto_snapshots(SID2, FILE2, 5).unwrap();
    assert_eq!(noop.kept, 3);
    assert_eq!(noop.blobs_removed, 0);
    assert!(v.read_tombstones().unwrap().is_empty());

    // NOCASE input + keep 2 -> only the oldest candidate q1 is removed.
    let out = v.prune_auto_snapshots(SID2, "er0001.sl2", 2).unwrap();
    assert_eq!(out.removed_ids, vec![q1.id]);
    assert_eq!(out.kept, 2);
    assert!(matches!(
        v.get_snapshot_record(q1.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.list_deleted_snapshots(SID2, FILE2).unwrap().is_empty());
    assert_eq!(v.read_snapshot_bytes(q2.id).unwrap().2, raw(52));
    assert_eq!(v.read_snapshot_bytes(q3.id).unwrap().2, raw(53));

    // Other profiles are untouched by all of the above.
    for rec in [&other_auto, &other_manual, &p_auto, &p_manual] {
        assert!(
            v.get_snapshot_record(rec.id).is_ok(),
            "profile-scoped prune touched #{}",
            rec.id
        );
        assert_eq!(v.read_snapshot_bytes(rec.id).unwrap().2.len(), 4096);
    }

    // max_keep=0 removes every remaining candidate (newest-first order).
    let out = v.prune_auto_snapshots(SID2, FILE2, 0).unwrap();
    assert_eq!(out.removed_ids, vec![q3.id, q2.id]);
    assert_eq!(out.kept, 0);
    assert!(v.list_all_snapshots(SID2, FILE2).unwrap().is_empty());
    assert!(v.list_deleted_snapshots(SID2, FILE2).unwrap().is_empty());

    // No candidates left: a further prune is a harmless no-op.
    let out = v.prune_auto_snapshots(SID2, FILE2, 1).unwrap();
    assert!(out.is_empty());
    assert_eq!(out.kept, 0);

    let toms = v.read_tombstones().unwrap();
    let mut tom_ids: Vec<i64> = toms.iter().map(|t| t.id).collect();
    tom_ids.sort_unstable();
    assert_eq!(tom_ids, vec![q1.id, q2.id, q3.id]);
    assert!(toms.iter().all(|t| t.reason == PURGE_REASON_PRUNE));

    // The other profiles' rows survived and remain in both backups.
    for rec in [&other_auto, &other_manual, &p_auto, &p_manual] {
        assert!(v.get_snapshot_record(rec.id).is_ok());
        assert!(backup_has(env.root(), INDEX_BACKUP, rec.id));
        assert!(backup_has(env.root(), INDEX_BACKUP_PREV, rec.id));
    }
    for gone in [q1.id, q2.id, q3.id] {
        assert!(!backup_has(env.root(), INDEX_BACKUP, gone));
        assert!(!backup_has(env.root(), INDEX_BACKUP_PREV, gone));
    }
}

#[test]
fn purge_requires_deleted_rows_and_gc_keeps_keyframe_base_until_last_delta_is_purged() {
    let t0 = 1_800_400_000i64;
    let env = Env::open("purge-rp-base", t0);
    let v = env.vault();

    // Profile P: rp1 keyframe; rp2 becomes a delta on rp1's blob.
    let base = noisy(17, 256 * 1024);
    let mut delta_bytes = base.clone();
    for i in 0..64 {
        delta_bytes[1000 + i * 97] ^= 0xA5;
    }
    let rp1 = v
        .create_restore_point(SID, FILE, &base, &SaveMetadata::default())
        .unwrap();
    env.clock.advance(5);
    let rp2 = v
        .create_restore_point(SID, FILE, &delta_bytes, &SaveMetadata::default())
        .unwrap();
    let (b1, kf1, base1) = blob_meta(v.raw_connection(), rp1.id);
    let (b2, kf2, base2) = blob_meta(v.raw_connection(), rp2.id);
    assert_eq!(kf1, 1, "rp1 blob must be the keyframe");
    assert!(base1.is_none());
    assert_eq!(kf2, 0, "rp2 should be a delta");
    assert_eq!(base2.as_deref(), Some(b1.as_str()));
    assert_eq!(v.get_snapshot_record(rp1.id).unwrap().deleted_at, t0 + 5);
    assert_eq!(v.get_snapshot_record(rp2.id).unwrap().deleted_at, 0);
    let b1_path = v.blobs_dir().join(format!("{b1}.zst"));
    let b2_path = v.blobs_dir().join(format!("{b2}.zst"));
    assert!(b1_path.is_file() && b2_path.is_file());
    assert_eq!(v.read_snapshot_bytes(rp2.id).unwrap().2, delta_bytes);

    // A separate active manual snapshot on another profile (must be exempt).
    let m = create(v, SID2, FILE2, "manual", false, &raw(91));
    let m_blob = blob_id_of(v.raw_connection(), m.id);
    let m_blob_path = v.blobs_dir().join(format!("{m_blob}.zst"));
    assert!(m_blob_path.is_file());

    // Active rows cannot be purged: both an active restore point and a manual.
    for active in [m.id, rp2.id] {
        let err = v.purge_snapshot_permanently(active).unwrap_err();
        assert!(
            matches!(err, StorageError::Conflict(_)),
            "active #{active} must be rejected, got {err:?}"
        );
    }
    assert!(v.get_snapshot_record(m.id).is_ok());
    assert!(!v.get_snapshot_record(m.id).unwrap().deleted);
    assert!(!v.get_snapshot_record(rp2.id).unwrap().deleted);
    assert!(
        v.read_tombstones().unwrap().is_empty(),
        "rejected purges must not write tombstones"
    );
    assert!(b1_path.is_file() && b2_path.is_file() && m_blob_path.is_file());
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp2.id]
    );

    // Purge the already-deleted old restore point rp1: its keyframe blob must be
    // kept because rp2's surviving delta references it as base.
    let out = v.purge_snapshot_permanently(rp1.id).unwrap();
    assert_eq!(out.purged_ids, vec![rp1.id]);
    assert_eq!(
        out.blobs_removed, 0,
        "base blob must not be GC'd while rp2's delta exists"
    );
    assert_eq!(out.warning, None);
    assert!(matches!(
        v.get_snapshot_record(rp1.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp2.id]
    );
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    assert!(b1_path.is_file(), "base blob is still the delta base");
    assert!(b2_path.is_file());
    assert_eq!(v.read_snapshot_bytes(rp2.id).unwrap().2, delta_bytes);
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 1);
    assert_eq!(
        (
            toms[0].id,
            toms[0].raw_hash.as_str(),
            toms[0].reason.as_str()
        ),
        (rp1.id, rp1.raw_hash.as_str(), PURGE_REASON_USER)
    );
    assert_eq!(toms[0].deleted_at, Some(t0 + 5));
    assert_eq!(toms[0].ts, t0 + 5);
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(!backup_has(env.root(), name, rp1.id));
        assert!(backup_has(env.root(), name, rp2.id));
        assert!(backup_has(env.root(), name, m.id));
    }

    // Now soft-delete + purge the last delta rp2: loop GC removes the delta and
    // then the base keyframe; the manual's independent blob is untouched.
    env.clock.advance(3);
    v.soft_delete_snapshot(rp2.id).unwrap();
    assert_eq!(v.get_snapshot_record(rp2.id).unwrap().deleted_at, t0 + 8);
    let out2 = v.purge_snapshot_permanently(rp2.id).unwrap();
    assert_eq!(out2.purged_ids, vec![rp2.id]);
    assert_eq!(
        out2.blobs_removed, 2,
        "delta blob then keyframe base must both be loop-GC'd: {out2:?}"
    );
    assert!(out2.warning.is_none(), "{:?}", out2.warning);
    assert!(!b2_path.exists() && !b1_path.exists());
    assert_eq!(
        scalar(
            v.raw_connection(),
            "SELECT COUNT(*) FROM blobs WHERE blob_id IN (?1, ?2)",
            params![b1, b2]
        ),
        0
    );
    assert!(matches!(
        v.get_snapshot_record(rp2.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.list_restore_points(SID, FILE).unwrap().is_empty());
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    assert!(
        m_blob_path.is_file(),
        "manual profile's blob must be untouched"
    );
    assert_eq!(v.read_snapshot_bytes(m.id).unwrap().2, raw(91));
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 2);
    let t2 = toms.iter().find(|t| t.id == rp2.id).unwrap();
    assert_eq!(t2.reason, PURGE_REASON_USER);
    assert_eq!(t2.deleted_at, Some(t0 + 8));
    assert_eq!(t2.raw_hash, rp2.raw_hash);

    // Purging a physically-missing row is NotFound and appends nothing.
    assert!(matches!(
        v.purge_snapshot_permanently(rp2.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v.read_tombstones().unwrap().len(), 2);
    assert!(v.read_tombstones().unwrap().iter().all(|t| t.id != m.id));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(!backup_has(env.root(), name, rp1.id));
        assert!(!backup_has(env.root(), name, rp2.id));
        assert!(backup_has(env.root(), name, m.id));
    }
}

// ---------------------------------------------------------------------------
// 3. Tombstones: stale .bak / .bak.1 with shared blob, same-hash survivor,
//    GC failure, ledger persistence
// ---------------------------------------------------------------------------

#[test]
fn tombstone_blocks_resurrection_from_stale_primary_backup_with_shared_blob() {
    let t0 = 1_800_500_000i64;
    let mut env = Env::open("tombstone-bak", t0);
    let x = raw(42);
    let (a, b, shared_blob, shared_blob_path, stale, ledger_path);
    {
        let v = env.vault();
        let root = env.root().to_path_buf();
        a = create_manual(v, &x);
        b = create_manual(v, &x);
        assert_eq!(a.raw_hash, b.raw_hash);
        assert_ne!(a.id, b.id);
        shared_blob = blob_id_of(v.raw_connection(), a.id);
        assert_eq!(
            blob_id_of(v.raw_connection(), b.id),
            shared_blob,
            "identical bytes must share a blob"
        );
        shared_blob_path = v.blobs_dir().join(format!("{shared_blob}.zst"));
        assert!(shared_blob_path.is_file());

        env.clock.set(t0 + 1);
        v.soft_delete_snapshot(a.id).unwrap();

        // Capture a stale primary backup image that still contains the deleted A
        // (and the surviving same-content B) before the purge scrubs it.
        stale = root.join("stale-primary.db");
        v.raw_connection()
            .execute(
                "VACUUM INTO ?1",
                params![stale.to_string_lossy().to_string()],
            )
            .unwrap();
        {
            let img = Connection::open(&stale).unwrap();
            assert!(table_has_snapshot(&img, a.id) && table_has_snapshot(&img, b.id));
            assert_eq!(
                scalar(
                    &img,
                    "SELECT deleted FROM snapshots WHERE id = ?1",
                    params![a.id]
                ),
                1
            );
            assert_eq!(
                scalar(
                    &img,
                    "SELECT deleted FROM snapshots WHERE id = ?1",
                    params![b.id]
                ),
                0
            );
        }

        env.clock.set(t0 + 2);
        let out = v.purge_snapshot_permanently(a.id).unwrap();
        assert_eq!(out.purged_ids, vec![a.id]);
        assert!(out.warning.is_none(), "{:?}", out.warning);
        assert_eq!(out.blobs_removed, 0, "shared blob is still needed by B");

        // Shared blob and B survive the purge; A is gone from every list.
        assert!(shared_blob_path.is_file());
        assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, x);
        assert!(
            matches!(v.get_snapshot_record(a.id), Err(StorageError::NotFound(id)) if id == a.id)
        );
        assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
        assert!(v
            .list_all_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .all(|r| r.id != a.id));
        assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![b.id]);
        assert!(!table_has_snapshot(v.raw_connection(), a.id));

        // Tombstone ledger exists on disk, is separate JSONL, and records the row.
        ledger_path = v.tombstone_path();
        assert_eq!(ledger_path, root.join(TOMBSTONE_FILE));
        assert!(ledger_path.is_file());
        let raw_ledger = fs::read_to_string(&ledger_path).unwrap();
        assert_eq!(raw_ledger.lines().count(), 1, "{raw_ledger}");
        assert!(raw_ledger.contains("\"id\""), "{raw_ledger}");
        assert!(raw_ledger.contains("\"raw_hash\""), "{raw_ledger}");
        assert!(raw_ledger.contains("\"reason\":\"purge\""), "{raw_ledger}");
        let toms = v.read_tombstones().unwrap();
        assert_eq!(toms.len(), 1);
        assert_eq!(toms[0].id, a.id);
        assert_eq!(toms[0].raw_hash, a.raw_hash);
        assert_eq!(toms[0].reason, PURGE_REASON_USER);
        assert_eq!(toms[0].ts, t0 + 2);
        assert_eq!(toms[0].deleted_at, Some(t0 + 1));

        // Both backup generations were scrubbed; B is in both.
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let conn = Connection::open(root.join(name)).unwrap();
            let tables: i64 = scalar(
                &conn,
                "SELECT COUNT(*) FROM sqlite_master WHERE lower(name) LIKE '%tombstone%' OR lower(name) LIKE '%purge%'",
                [],
            );
            assert_eq!(tables, 0, "tombstone ledger must not live inside {name}");
            assert!(
                !table_has_snapshot(&conn, a.id),
                "{name} still contains purged A"
            );
            assert!(table_has_snapshot(&conn, b.id), "{name} lost B");
        }
    }
    let root = env.root().to_path_buf();
    env.close();

    // Put the stale primary image back in place and corrupt the live index.
    assert!(
        backup_has(&root, "stale-primary.db", a.id),
        "stale image must still contain A"
    );
    fs::copy(&stale, root.join(INDEX_BACKUP)).unwrap();
    fs::write(
        root.join("index.db"),
        b"corrupt live index after stale backup",
    )
    .unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    env.clock.set(t0 + 3);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("recovery from stale primary backup must surface a warning");
    assert!(
        warning.contains("已从 index.db.bak 自动恢复"),
        "must report .bak as source: {warning}"
    );
    assert!(
        !warning.contains("index.db.bak.1"),
        "must have used .bak, not .bak.1: {warning}"
    );
    assert!(
        warning.contains("tombstone"),
        "tombstone filtering must be reported: {warning}"
    );

    // A must not resurrect from the stale backup; B (same raw_hash, different id)
    // must survive because tombstone matching requires id + raw_hash.
    assert!(matches!(v.get_snapshot_record(a.id), Err(StorageError::NotFound(id)) if id == a.id));
    assert!(!table_has_snapshot(v.raw_connection(), a.id));
    for list in [
        v.list_snapshots(SID, FILE).unwrap(),
        v.list_deleted_snapshots(SID, FILE).unwrap(),
        v.list_all_snapshots(SID, FILE).unwrap(),
        v.list_restore_points(SID, FILE).unwrap(),
    ] {
        assert!(
            list.iter().all(|r| r.id != a.id),
            "purged A appeared in a list: {list:?}"
        );
    }
    let rb = v.get_snapshot_record(b.id).unwrap();
    assert_eq!(
        rb.raw_hash, a.raw_hash,
        "B shares the purged row's raw_hash"
    );
    assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, x);
    assert!(
        shared_blob_path.is_file(),
        "shared blob must still exist for B"
    );
    assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![b.id]);

    // Ledger is untouched by recovery: same file, same single row, still applied.
    assert!(ledger_path.is_file());
    assert_eq!(fs::read_to_string(&ledger_path).unwrap().lines().count(), 1);
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 1);
    assert_eq!(
        (toms[0].id, toms[0].raw_hash.as_str()),
        (a.id, a.raw_hash.as_str())
    );
    assert!(dir_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(
            !backup_has(&root, name, a.id),
            "{name} must be re-seeded without A"
        );
        assert!(backup_has(&root, name, b.id), "{name} must keep B");
        let conn = Connection::open(root.join(name)).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    // A new snapshot with the SAME raw_hash but a new id must not be filtered,
    // nor may a row that reuses A's old id with a different raw_hash.
    let c = create_manual(v, &x);
    assert_ne!(c.id, a.id);
    assert_eq!(c.raw_hash, a.raw_hash);
    let y = raw(43);
    let d = create_manual(v, &y);
    assert_ne!(d.raw_hash, a.raw_hash);
    v.raw_connection()
        .execute(
            "UPDATE snapshots SET id = ?1 WHERE id = ?2",
            params![a.id, d.id],
        )
        .unwrap();
    env.close();

    // Normal reopen re-applies tombstones over the live DB. D deliberately
    // reuses A's old id with a different raw_hash, so the row at `a.id` must now
    // be D: tombstone matching requires BOTH id and raw_hash.
    let v2 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    assert!(matches!(v2.get_snapshot_record(d.id), Err(StorageError::NotFound(id)) if id == d.id));
    assert_eq!(
        v2.read_snapshot_bytes(b.id).unwrap().2,
        x,
        "B must survive tombstone re-application"
    );
    assert_eq!(
        v2.read_snapshot_bytes(c.id).unwrap().2,
        x,
        "new same-hash C must survive"
    );
    let reused = v2.get_snapshot_record(a.id).unwrap();
    assert_eq!(reused.id, a.id);
    assert_eq!(
        reused.raw_hash, d.raw_hash,
        "old id must survive when raw_hash differs"
    );
    assert_eq!(v2.read_snapshot_bytes(a.id).unwrap().2, y);
    assert_eq!(
        scalar(
            v2.raw_connection(),
            "SELECT COUNT(*) FROM snapshots WHERE id = ?1 AND raw_hash = ?2",
            params![a.id, a.raw_hash]
        ),
        0,
        "the purged row (same id AND raw_hash) must not come back"
    );
    assert_eq!(v2.read_tombstones().unwrap().len(), 1);
    drop(v2);
}

#[test]
fn tombstone_blocks_resurrection_from_stale_previous_generation_backup() {
    let t0 = 1_800_600_000i64;
    let mut env = Env::open("tombstone-bak1", t0);
    let x = raw(51);
    let (a, b, shared_blob, shared_blob_path, stale, ledger_path);
    {
        let v = env.vault();
        let root = env.root().to_path_buf();
        a = create_manual(v, &x);
        b = create_manual(v, &x);
        assert_eq!(a.raw_hash, b.raw_hash);
        shared_blob = blob_id_of(v.raw_connection(), a.id);
        assert_eq!(blob_id_of(v.raw_connection(), b.id), shared_blob);
        shared_blob_path = v.blobs_dir().join(format!("{shared_blob}.zst"));

        env.clock.set(t0 + 1);
        v.soft_delete_snapshot(a.id).unwrap();
        stale = root.join("stale-prev.db");
        v.raw_connection()
            .execute(
                "VACUUM INTO ?1",
                params![stale.to_string_lossy().to_string()],
            )
            .unwrap();
        env.clock.set(t0 + 2);
        let out = v.purge_snapshot_permanently(a.id).unwrap();
        assert_eq!(out.purged_ids, vec![a.id]);
        assert!(out.warning.is_none(), "{:?}", out.warning);
        assert_eq!(out.blobs_removed, 0);
        ledger_path = v.tombstone_path();
        assert!(ledger_path.is_file());
    }
    let root = env.root().to_path_buf();
    env.close();

    // Live corrupt, newest backup (.bak) corrupt, previous generation stale:
    // recovery must fall back to .bak.1 and apply the tombstone there too.
    fs::write(root.join("index.db"), b"corrupt live index").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(root.join(INDEX_BACKUP), b"garbage newest backup").unwrap();
    fs::copy(&stale, root.join(INDEX_BACKUP_PREV)).unwrap();
    assert!(
        backup_has(&root, INDEX_BACKUP_PREV, a.id),
        "stale .bak.1 must contain A"
    );

    env.clock.set(t0 + 3);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("recovery from stale .bak.1 must surface a warning");
    assert!(
        warning.contains("已从 index.db.bak.1 自动恢复"),
        "must report .bak.1 as source: {warning}"
    );
    assert!(
        warning.contains("tombstone"),
        "tombstone must filter the stale previous generation: {warning}"
    );

    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(!table_has_snapshot(v.raw_connection(), a.id));
    assert!(v
        .list_all_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .all(|r| r.id != a.id));
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    let rb = v.get_snapshot_record(b.id).unwrap();
    assert_eq!(rb.raw_hash, a.raw_hash);
    assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, x);
    assert!(shared_blob_path.is_file());
    assert!(ledger_path.is_file());
    assert_eq!(v.read_tombstones().unwrap().len(), 1);

    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(
            !backup_has(&root, name, a.id),
            "{name} must be rewritten without A"
        );
        assert!(backup_has(&root, name, b.id), "{name} must contain B");
        let conn = Connection::open(root.join(name)).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
    assert!(dir_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    env.close();

    // A later normal open still does not resurrect A.
    let v2 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    assert!(matches!(
        v2.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v2.read_snapshot_bytes(b.id).unwrap().2, x);
    assert_eq!(v2.read_tombstones().unwrap().len(), 1);
    drop(v2);
}

#[cfg(windows)]
#[test]
fn tombstone_persists_and_blocks_resurrection_when_gc_cannot_remove_blob() {
    use std::os::windows::fs::OpenOptionsExt;

    let t0 = 1_800_700_000i64;
    let mut env = Env::open("tombstone-gc-fail", t0);
    let root = env.root().to_path_buf();
    let x = raw(61);
    let (a, blob_id, blob_path, stale);
    {
        let v = env.vault();
        a = create_manual(v, &x);
        blob_id = blob_id_of(v.raw_connection(), a.id);
        blob_path = v.blobs_dir().join(format!("{blob_id}.zst"));
        assert!(blob_path.is_file());

        stale = root.join("stale-gc.db");
        v.raw_connection()
            .execute(
                "VACUUM INTO ?1",
                params![stale.to_string_lossy().to_string()],
            )
            .unwrap();
        assert!(backup_has(&root, "stale-gc.db", a.id));

        env.clock.set(t0 + 1);
        v.soft_delete_snapshot(a.id).unwrap();

        // Hold the real blob file open with FILE_SHARE_READ|FILE_SHARE_WRITE but
        // NOT FILE_SHARE_DELETE: GC's remove_file then fails with a sharing
        // violation, while the blob payload itself stays intact.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&blob_path)
            .unwrap();

        env.clock.set(t0 + 2);
        let out = v.purge_snapshot_permanently(a.id).unwrap();
        assert_eq!(out.purged_ids, vec![a.id]);
        assert!(
            out.blobs_removed >= 1,
            "GC must have attempted the blob row deletion: {out:?}"
        );
        // Row + tombstone are committed even though the blob file could not be removed.
        assert!(matches!(
            v.get_snapshot_record(a.id),
            Err(StorageError::NotFound(_))
        ));
        assert!(!table_has_snapshot(v.raw_connection(), a.id));
        assert!(v.tombstone_path().is_file());
        assert_eq!(v.read_tombstones().unwrap().len(), 1);
        assert!(
            blob_path.is_file(),
            "held handle must prevent physical file removal"
        );
        assert_eq!(
            scalar(
                v.raw_connection(),
                "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
                params![blob_id]
            ),
            0,
            "blob row is dropped; the stubborn orphan file is retried later"
        );
        let warnings = v.take_warnings();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("无法删除无引用 blob 文件") || w.contains("GC")),
            "GC file-removal failure must be logged: {warnings:?}"
        );
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            assert!(
                !backup_has(&root, name, a.id),
                "{name} still contains purged A"
            );
        }
        env.close();

        // Keep `held` alive while recovering from the stale backup: A must not
        // resurrect even though its blob file is still on disk and GC failed.
        fs::copy(&stale, root.join(INDEX_BACKUP)).unwrap();
        fs::write(
            root.join("index.db"),
            b"corrupt live index with gc-failed blob",
        )
        .unwrap();
        let _ = fs::remove_file(root.join("index.db-wal"));
        let _ = fs::remove_file(root.join("index.db-shm"));
        env.clock.set(t0 + 3);
        let (recovered, warning) =
            Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
        env.vault = Some(recovered);
        let v2 = env.vault();
        let warning = warning.expect("recovery warning expected");
        assert!(warning.contains("tombstone"), "{warning}");
        assert!(
            warning.contains("无法删除无引用 blob 文件") || warning.contains("GC"),
            "recovery should report the retried GC failure too: {warning}"
        );
        assert!(matches!(
            v2.get_snapshot_record(a.id),
            Err(StorageError::NotFound(_))
        ));
        assert!(!table_has_snapshot(v2.raw_connection(), a.id));
        assert!(v2.list_known_profiles().unwrap().is_empty());
        assert!(blob_path.is_file(), "handle still held during recovery");
        assert_eq!(
            scalar(
                v2.raw_connection(),
                "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
                params![blob_id]
            ),
            0,
            "the orphan blob row must be removed even while the file deletion fails"
        );
        env.close();
        drop(held);
    }

    // Once the handle is released, the next open retries orphan-file cleanup.
    let v3 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    assert!(
        !blob_path.exists(),
        "orphan blob file must be cleaned on the next open after GC retry"
    );
    assert!(matches!(
        v3.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v3.list_known_profiles().unwrap().is_empty());
    assert_eq!(v3.read_tombstones().unwrap().len(), 1);
    drop(v3);
}

// ---------------------------------------------------------------------------
// 4. atomic_write_preserving_readonly
// ---------------------------------------------------------------------------

#[test]
fn atomic_write_preserves_readonly_writable_and_rebuild_semantics() {
    let root = TestRoot::new("atomic-success");
    let dest = root.path().join("nested").join("saves").join("ER0000.sl2");
    let parent = dest.parent().unwrap().to_path_buf();

    // Rebuild (missing nested destination): creates parents, never sets read-only.
    let r1 = atomic_write_preserving_readonly(&dest, b"first").unwrap();
    assert_eq!(r1.dest.as_str(), dest.to_string_lossy().as_ref());
    assert_eq!(r1.bytes_written, 5);
    assert!(!r1.was_readonly);
    assert!(r1.warning.is_none());
    assert!(!r1.has_warning());
    assert_eq!(fs::read(&dest).unwrap(), b"first");
    assert!(
        !is_readonly(&dest),
        "a rebuilt target must not inherit read-only"
    );
    assert!(
        gvtmp_leftovers(root.path()).is_empty(),
        "{:?}",
        gvtmp_leftovers(root.path())
    );
    assert!(parent.is_dir());

    // Writable target: bytes replaced, stays writable, no warning, no temp residue.
    let r2 = atomic_write_preserving_readonly(&dest, b"second").unwrap();
    assert!(!r2.was_readonly);
    assert_eq!(r2.bytes_written, 6);
    assert!(r2.warning.is_none());
    assert_eq!(fs::read(&dest).unwrap(), b"second");
    assert!(!is_readonly(&dest));
    assert!(gvtmp_leftovers(root.path()).is_empty());

    // Read-only target: bytes replaced, read-only attribute preserved; zero-byte
    // payload is a valid write too.
    set_readonly(&dest, true);
    let r3 = atomic_write_preserving_readonly(&dest, b"").unwrap();
    assert!(r3.was_readonly);
    assert_eq!(r3.bytes_written, 0);
    assert!(r3.warning.is_none());
    assert_eq!(fs::read(&dest).unwrap(), b"");
    assert!(
        is_readonly(&dest),
        "read-only attribute must be preserved after success"
    );
    assert!(gvtmp_leftovers(root.path()).is_empty());

    let r4 = atomic_write_preserving_readonly(&dest, b"third").unwrap();
    assert!(r4.was_readonly);
    assert_eq!(r4.bytes_written, 5);
    assert!(
        r4.warning.is_none(),
        "normal success must not warn: {:?}",
        r4.warning
    );
    assert_eq!(fs::read(&dest).unwrap(), b"third");
    assert!(is_readonly(&dest));
    assert!(gvtmp_leftovers(root.path()).is_empty());

    // Clearing the attribute makes the target writable again; it stays writable.
    set_readonly(&dest, false);
    let r5 = atomic_write_preserving_readonly(&dest, b"fourth").unwrap();
    assert!(!r5.was_readonly);
    assert!(r5.warning.is_none());
    assert_eq!(fs::read(&dest).unwrap(), b"fourth");
    assert!(!is_readonly(&dest));
    assert!(gvtmp_leftovers(root.path()).is_empty());
}

#[cfg(windows)]
#[test]
fn atomic_write_real_rename_failure_restores_readonly_and_keeps_target_bytes() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = TestRoot::new("atomic-rename-fail");
    let dir = root.path();

    // A regular read-only destination (not a directory) is held open with
    // READ|WRITE sharing but no DELETE sharing: clearing read-only succeeds,
    // then rename fails with a sharing/access error. This exercises the real
    // "rename failed after clearing read-only" rollback path.
    let ro = dir.join("ER0000.sl2");
    fs::write(&ro, b"old-readonly-bytes").unwrap();
    set_readonly(&ro, true);
    let held_ro = OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&ro)
        .unwrap();
    let err = atomic_write_preserving_readonly(&ro, b"new-payload").unwrap_err();
    match &err {
        StorageError::AtomicWriteFailed {
            reason,
            readonly_note,
        } => {
            assert!(
                reason.contains("目标文件字节未改动"),
                "reason must state bytes unchanged: {reason}"
            );
            assert!(
                reason.contains("重命名"),
                "expected the rename step to fail: {reason}"
            );
            assert!(
                readonly_note.contains("原只读属性已恢复"),
                "read-only note must confirm the attribute was restored: {readonly_note}"
            );
        }
        other => panic!("expected AtomicWriteFailed, got {other:?}"),
    }
    assert_eq!(
        fs::read(&ro).unwrap(),
        b"old-readonly-bytes",
        "target bytes must be unchanged"
    );
    assert!(
        is_readonly(&ro),
        "original read-only attribute must be restored after rename failure"
    );
    assert!(
        gvtmp_leftovers(dir).is_empty(),
        "failed write must clean its temp file: {:?}",
        gvtmp_leftovers(dir)
    );

    // Releasing the handle lets the retry succeed and preserve read-only.
    drop(held_ro);
    let report = atomic_write_preserving_readonly(&ro, b"new-payload").unwrap();
    assert!(report.was_readonly);
    assert!(report.warning.is_none());
    assert_eq!(report.bytes_written, b"new-payload".len() as u64);
    assert_eq!(fs::read(&ro).unwrap(), b"new-payload");
    assert!(is_readonly(&ro));
    assert!(gvtmp_leftovers(dir).is_empty());

    // Writable target through the same real rename failure: bytes unchanged, no
    // read-only claim, temp cleaned, retry succeeds.
    let rw = dir.join("ER0000.co2");
    fs::write(&rw, b"old-writable-bytes").unwrap();
    let held_rw = OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&rw)
        .unwrap();
    let err2 = atomic_write_preserving_readonly(&rw, b"new-writable").unwrap_err();
    let msg2 = err2.to_string();
    assert!(msg2.contains("目标文件字节未改动"), "{msg2}");
    assert!(
        !msg2.contains("只读"),
        "writable failure must not mention a read-only attribute: {msg2}"
    );
    assert_eq!(fs::read(&rw).unwrap(), b"old-writable-bytes");
    assert!(!is_readonly(&rw));
    assert!(gvtmp_leftovers(dir).is_empty());
    drop(held_rw);
    let report2 = atomic_write_preserving_readonly(&rw, b"new-writable").unwrap();
    assert!(!report2.was_readonly);
    assert!(report2.warning.is_none());
    assert_eq!(fs::read(&rw).unwrap(), b"new-writable");
    assert!(!is_readonly(&rw));
    assert!(gvtmp_leftovers(dir).is_empty());
}

#[test]
fn atomic_write_impossible_parent_fails_cleanly_without_touching_existing_files() {
    let root = TestRoot::new("atomic-invalid-parent");
    let blocker = root.path().join("blocker");
    fs::write(&blocker, b"keep-me").unwrap();
    let dest = blocker.join("ER0000.sl2"); // parent path component is a regular file

    let err = atomic_write_preserving_readonly(&dest, b"payload").unwrap_err();
    assert!(
        matches!(err, StorageError::Io(_)),
        "impossible parent should surface the raw IO error, got {err:?}"
    );
    assert!(
        blocker.is_file(),
        "existing parent-blocking file must remain a regular file"
    );
    assert_eq!(
        fs::read(&blocker).unwrap(),
        b"keep-me",
        "blocking file bytes must be untouched"
    );
    assert!(!is_readonly(&blocker));
    assert!(!dest.exists());
    assert!(
        gvtmp_leftovers(root.path()).is_empty(),
        "no temp file may be created: {:?}",
        gvtmp_leftovers(root.path())
    );

    // Control: a valid rebuild next to the blocker still works.
    let ok = root.path().join("ok.sl2");
    let report = atomic_write_preserving_readonly(&ok, b"payload").unwrap();
    assert_eq!(report.bytes_written, 7);
    assert!(report.warning.is_none());
    assert_eq!(fs::read(&ok).unwrap(), b"payload");
    assert!(!is_readonly(&ok));
    assert!(gvtmp_leftovers(root.path()).is_empty());
}

// ---------------------------------------------------------------------------
// 5. Restore point force/demote, NOCASE identity, partial unique index
// ---------------------------------------------------------------------------

#[test]
fn restore_point_force_demotes_previous_and_unique_index_guards_slot() {
    let t0 = 1_800_800_000i64;
    let env = Env::open("rp-force-index", t0);
    let x = raw(71);
    let manual;
    let rp1;
    let rp2;
    {
        let v = env.vault();
        manual = create_manual(v, &x);
        // Same bytes as the latest normal snapshot: force must still create an RP.
        rp1 = create_rp(v, &x);
        assert_ne!(rp1.id, manual.id);
        assert_eq!(rp1.category, "pre_restore");
        assert_eq!(rp1.title, RESTORE_POINT_TITLE);
        assert_eq!(rp1.seq_num, 0);
        assert!(!rp1.starred);
        assert!(!rp1.has_thumb);
        assert_eq!(rp1.created_at, t0);
        assert_eq!(rp1.raw_hash, manual.raw_hash);
        assert_eq!(
            ids(&v.list_restore_points(SID, FILE).unwrap()),
            vec![rp1.id]
        );
        assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
        assert_eq!(
            ids(&v.list_snapshots(SID, FILE).unwrap()),
            vec![manual.id],
            "normal snapshot untouched"
        );
        assert_eq!(
            scalar(
                v.raw_connection(),
                "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
                params![rp1.raw_hash]
            ),
            1,
            "same-content force must reuse the existing blob instead of duplicating it"
        );

        // The partial unique index exists with the contract's definition.
        let index_sql: String = v
            .raw_connection()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![UNIQUE_RP_INDEX],
                |r| r.get(0),
            )
            .unwrap();
        let norm = index_sql
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(norm.contains("unique index"), "{index_sql}");
        assert!(norm.contains("filename collate nocase"), "{index_sql}");
        assert!(
            norm.contains("where category = 'pre_restore' and deleted = 0"),
            "index must be partial on active restore points: {index_sql}"
        );

        // Direct INSERT of a second active RP must be rejected, including a
        // case-variant filename for the same identity.
        let blob_id = blob_id_of(v.raw_connection(), rp1.id);
        let insert_rp = |filename: &str, steam: &str| -> rusqlite::Result<usize> {
            v.raw_connection().execute(
                "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
                    raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
                 VALUES (0, ?1, ?2, 'dup', 'pre_restore', 0, ?3, 1, 1, 'dup-hash', ?4, 0, 0, '')",
                params![steam, filename, t0 + 1, blob_id.as_str()],
            )
        };
        for fname in [FILE, "er0000.sl2", "ER0000.SL2"] {
            let err =
                insert_rp(fname, SID).expect_err("second active restore point must be rejected");
            assert!(
                matches!(&err, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::ConstraintViolation),
                "expected UNIQUE constraint violation for {fname}: {err:?}"
            );
        }
        assert_eq!(active_rp_count(v.raw_connection()), 1);
        // The partial index must still allow an RP slot for a different identity.
        v.raw_connection()
            .execute_batch("BEGIN IMMEDIATE;")
            .unwrap();
        let inserted_other =
            insert_rp(FILE2, SID).expect("a different filename has its own RP slot");
        assert_eq!(inserted_other, 1);
        v.raw_connection().execute_batch("ROLLBACK;").unwrap();
        assert_eq!(active_rp_count(v.raw_connection()), 1);

        // Second call at a later fake time: demote the old RP first, insert the new.
        env.clock.set(t0 + 10);
        rp2 = create_rp(v, &x);
        assert_eq!(rp2.created_at, t0 + 10);
        let old = v.get_snapshot_record(rp1.id).unwrap();
        assert!(old.deleted);
        assert_eq!(old.deleted_at, t0 + 10);
        assert_eq!(
            ids(&v.list_restore_points(SID, FILE).unwrap()),
            vec![rp2.id]
        );
        assert_eq!(
            ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
            vec![rp1.id]
        );
        assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![manual.id]);
        assert_eq!(active_rp_count(v.raw_connection()), 1);
        // The backup reflects the demotion and the new active RP.
        {
            let bak = Connection::open(env.root().join(INDEX_BACKUP)).unwrap();
            assert_eq!(
                scalar(
                    &bak,
                    "SELECT deleted FROM snapshots WHERE id = ?1",
                    params![rp1.id]
                ),
                1
            );
            assert_eq!(
                scalar(
                    &bak,
                    "SELECT deleted_at FROM snapshots WHERE id = ?1",
                    params![rp1.id]
                ),
                t0 + 10
            );
            assert_eq!(
                scalar(
                    &bak,
                    "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
                    []
                ),
                1
            );
        }
        assert_eq!(
            v.read_snapshot_bytes(rp1.id).unwrap().2,
            x,
            "deleted rows stay readable"
        );
        assert_eq!(v.read_snapshot_bytes(rp2.id).unwrap().2, x);
    }

    // Case-variant filename shares the same NOCASE slot.
    let rp3;
    {
        let v = env.vault();
        env.clock.set(t0 + 20);
        rp3 = v
            .create_restore_point(SID, "er0000.sl2", &raw(72), &SaveMetadata::default())
            .unwrap();
        assert_eq!(rp3.created_at, t0 + 20);
        assert_eq!(rp3.filename, "er0000.sl2");
        assert_eq!(
            ids(&v.list_restore_points(SID, "Er0000.SL2").unwrap()),
            vec![rp3.id]
        );
        assert_eq!(
            ids(&v.list_restore_points(SID, FILE).unwrap()),
            vec![rp3.id]
        );
        let old2 = v.get_snapshot_record(rp2.id).unwrap();
        assert!(old2.deleted);
        assert_eq!(old2.deleted_at, t0 + 20);
        assert_eq!(
            v.list_deleted_snapshots(SID, "ER0000.SL2")
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec![rp2.id, rp1.id],
            "deleted list sorted by deleted_at DESC; case-variant rows share the identity"
        );
        assert_eq!(
            ids(&v.list_all_snapshots(SID, FILE).unwrap()),
            ids(&[manual.clone(), rp1.clone(), rp2.clone(), rp3.clone()])
        );
        assert_eq!(v.read_snapshot_bytes(rp3.id).unwrap().2, raw(72));
        assert_eq!(active_rp_count(v.raw_connection()), 1);
    }
}

#[test]
fn create_snapshot_rejects_pre_restore_without_side_effects_on_existing_rp() {
    let t0 = 1_800_900_000i64;
    let env = Env::open("snapshot-pre-restore", t0);
    let v = env.vault();
    let rp = create_rp(v, &raw(81));

    let all_before = v.list_all_snapshots(SID, FILE).unwrap().len();
    let blob_rows_before = scalar(v.raw_connection(), "SELECT COUNT(*) FROM blobs", []);
    let blob_files_before = dir_names(&v.blobs_dir());
    let backup_before = fs::read(env.root().join(INDEX_BACKUP)).unwrap();

    // `pre_restore` is only reachable via `create_restore_point`; the generic
    // create path must reject it without touching the existing pinned RP.
    let err = v
        .create_snapshot(
            SID,
            FILE,
            "should-not-exist",
            "pre_restore",
            false,
            &raw(82),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap_err();
    assert!(
        matches!(&err, StorageError::InvalidInput(m) if m.contains("pre_restore") || m.contains("create_restore_point")),
        "expected InvalidInput pointing at create_restore_point, got {err:?}"
    );
    assert_eq!(v.list_all_snapshots(SID, FILE).unwrap().len(), all_before);
    let still = v.get_snapshot_record(rp.id).unwrap();
    assert!(
        !still.deleted,
        "existing active RP must not be demoted by a rejected create"
    );
    assert_eq!(still.deleted_at, 0);
    assert_eq!(ids(&v.list_restore_points(SID, FILE).unwrap()), vec![rp.id]);
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    assert_eq!(
        scalar(v.raw_connection(), "SELECT COUNT(*) FROM blobs", []),
        blob_rows_before
    );
    assert_eq!(dir_names(&v.blobs_dir()), blob_files_before);
    assert_eq!(
        fs::read(env.root().join(INDEX_BACKUP)).unwrap(),
        backup_before,
        "rejected create must not touch the backup"
    );
    assert!(v.read_tombstones().unwrap().is_empty());

    // Unknown categories are rejected the same way.
    let bogus = v
        .create_snapshot(
            SID,
            FILE,
            "x",
            "bogus",
            false,
            &raw(83),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap_err();
    assert!(matches!(bogus, StorageError::InvalidInput(_)), "{bogus:?}");
    assert_eq!(ids(&v.list_restore_points(SID, FILE).unwrap()), vec![rp.id]);

    // A normal save still works and leaves the RP alone; a later RP call still
    // demotes the old one normally.
    let m = create_manual(v, &raw(84));
    assert_eq!(ids(&v.list_restore_points(SID, FILE).unwrap()), vec![rp.id]);
    assert_eq!(v.read_snapshot_bytes(m.id).unwrap().2, raw(84));
    env.clock.advance(1);
    let rp2 = create_rp(v, &raw(85));
    assert!(v.get_snapshot_record(rp.id).unwrap().deleted);
    assert_eq!(
        ids(&v.list_restore_points(SID, FILE).unwrap()),
        vec![rp2.id]
    );
}

// ---------------------------------------------------------------------------
// 6. GC / keyframe references / BLAKE3 / missing blob
// ---------------------------------------------------------------------------

#[test]
fn keyframe_delta_chain_survives_keyframe_expiry_and_is_fully_gc_after_last_reference() {
    let t0 = 1_800_950_000i64;
    let env = Env::open("keyframe-gc", t0);
    let v = env.vault();

    let base = noisy(21, 256 * 1024);
    let mut d1 = base.clone();
    for i in 0..64 {
        d1[1000 + i * 97] ^= 0xA5;
    }
    let mut d2 = base.clone();
    for i in 0..64 {
        d2[50_000 + i * 131] ^= 0x5A;
    }

    let s1 = create(v, SID, FILE, "auto", false, &base);
    env.clock.advance(1);
    let s2 = create(v, SID, FILE, "manual", false, &d1);
    env.clock.advance(1);
    let s3 = create(v, SID, FILE, "manual", false, &d2);

    let (b1, kf1, base1) = blob_meta(v.raw_connection(), s1.id);
    let (b2, kf2, base2) = blob_meta(v.raw_connection(), s2.id);
    let (b3, kf3, base3) = blob_meta(v.raw_connection(), s3.id);
    assert_eq!(kf1, 1, "s1 must be a standalone keyframe");
    assert!(base1.is_none());
    assert_eq!(kf2, 0, "s2 must be encoded as a delta");
    assert_eq!(kf3, 0, "s3 must be encoded as a delta");
    assert_eq!(base2.as_deref(), Some(b1.as_str()));
    assert_eq!(base3.as_deref(), Some(b1.as_str()));
    assert!(
        s2.stored_size < s1.stored_size,
        "delta must be smaller than the keyframe: {} vs {}",
        s2.stored_size,
        s1.stored_size
    );
    assert!(s3.stored_size < s1.stored_size);
    let kf_path = v.blobs_dir().join(format!("{b1}.zst"));
    let d1_path = v.blobs_dir().join(format!("{b2}.zst"));
    let d2_path = v.blobs_dir().join(format!("{b3}.zst"));
    assert!(kf_path.is_file() && d1_path.is_file() && d2_path.is_file());

    // Independent BLAKE3 correctness + exact roundtrip.
    for (rec, expected) in [(&s1, &base), (&s2, &d1), (&s3, &d2)] {
        assert_eq!(
            rec.raw_hash,
            blake3::hash(expected).to_hex().to_string(),
            "stored raw_hash must equal BLAKE3 of the payload"
        );
        let (sid, fname, got) = v.read_snapshot_bytes(rec.id).unwrap();
        assert_eq!(sid, SID);
        assert_eq!(fname, FILE);
        assert_eq!(&got, expected);
        assert_eq!(blake3::hash(&got).to_hex().to_string(), rec.raw_hash);
    }

    // Soft-delete the keyframe snapshot and let the 30-day cleanup purge it.
    let del_at = t0 + 10;
    env.clock.set(del_at);
    v.soft_delete_snapshot(s1.id).unwrap();
    env.clock.set(del_at + RETENTION_SECS - 1);
    assert!(v.cleanup_expired_deleted().unwrap().purged_ids.is_empty());
    env.clock.set(del_at + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![s1.id]);
    assert!(
        out.warning.is_none(),
        "cleanup/backup/GC should succeed: {:?}",
        out.warning
    );
    assert!(matches!(v.get_snapshot_record(s1.id), Err(StorageError::NotFound(id)) if id == s1.id));

    // The keyframe blob is still the base of surviving deltas -> it must stay.
    assert!(
        kf_path.is_file(),
        "keyframe base blob must survive keyframe snapshot purge while deltas exist"
    );
    assert_eq!(
        scalar(
            v.raw_connection(),
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![b1]
        ),
        1
    );
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, d1);
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, d2);
    assert_eq!(
        ids(&v.list_snapshots(SID, FILE).unwrap()),
        ids(&[s2.clone(), s3.clone()])
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(!backup_has(env.root(), name, s1.id));
        assert!(backup_has(env.root(), name, s2.id));
        assert!(backup_has(env.root(), name, s3.id));
    }

    // Purge one delta: only its own blob goes; base + other delta remain.
    v.soft_delete_snapshot(s2.id).unwrap();
    let out2 = v.purge_snapshot_permanently(s2.id).unwrap();
    assert_eq!(out2.purged_ids, vec![s2.id]);
    assert_eq!(
        out2.blobs_removed, 1,
        "only s2's delta blob is unreferenced: {out2:?}"
    );
    assert!(!d1_path.exists());
    assert!(kf_path.is_file());
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, d2);

    // Purge the last delta: loop GC removes the delta and then the base keyframe.
    v.soft_delete_snapshot(s3.id).unwrap();
    let out3 = v.purge_snapshot_permanently(s3.id).unwrap();
    assert_eq!(out3.purged_ids, vec![s3.id]);
    assert_eq!(
        out3.blobs_removed, 2,
        "delta blob then base keyframe must both be loop-GC'd: {out3:?}"
    );
    assert!(!d2_path.exists() && !kf_path.exists());
    assert_eq!(
        scalar(v.raw_connection(), "SELECT COUNT(*) FROM blobs", []),
        0
    );
    assert!(
        dir_names(&v.blobs_dir()).is_empty(),
        "no .zst leftovers: {:?}",
        dir_names(&v.blobs_dir())
    );
    assert!(v.list_snapshots(SID, FILE).unwrap().is_empty());
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());

    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 3);
    assert_eq!(
        toms.iter().map(|t| t.reason.as_str()).collect::<Vec<_>>(),
        vec![PURGE_REASON_EXPIRED, PURGE_REASON_USER, PURGE_REASON_USER]
    );
    let mut tom_ids: Vec<i64> = toms.iter().map(|t| t.id).collect();
    tom_ids.sort_unstable();
    let mut expected = vec![s1.id, s2.id, s3.id];
    expected.sort_unstable();
    assert_eq!(tom_ids, expected);
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        for gone in [s1.id, s2.id, s3.id] {
            assert!(
                !backup_has(env.root(), name, gone),
                "{name} still contains #{gone}"
            );
        }
    }
}

#[test]
fn missing_blob_reports_blob_missing_and_healthy_open_keeps_the_row() {
    let t0 = 1_801_000_000i64;
    let mut env = Env::open("missing-blob", t0);
    let root = env.root().to_path_buf();
    let (s, keep, blob_id, blob_path);
    {
        let v = env.vault();
        s = create_manual(v, &raw(91));
        // Keep an independent profile so its keyframe blob is not the base of s
        // (deleting a delta's keyframe would legitimately break the delta too).
        keep = create(v, SID2, FILE2, "manual", false, &raw(92));
        blob_id = blob_id_of(v.raw_connection(), s.id);
        blob_path = v.blobs_dir().join(format!("{blob_id}.zst"));
        fs::remove_file(&blob_path).unwrap();

        match v.read_snapshot_bytes(s.id) {
            Err(StorageError::BlobMissing {
                snapshot_id,
                blob_id: bid,
            }) => {
                assert_eq!(snapshot_id, s.id);
                assert_eq!(bid, blob_id);
            }
            other => panic!("expected BlobMissing, got {other:?}"),
        }
        // A read failure must not silently delete the row from the catalogue.
        assert!(v.get_snapshot_record(s.id).is_ok());
        assert!(v
            .list_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .any(|r| r.id == s.id));
        assert!(backup_has(&root, INDEX_BACKUP, s.id));
        env.close();
    }

    // A healthy open keeps the row (transient missing blob must not drop data).
    let v2 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    let warnings = v2.take_warnings();
    assert!(
        !warnings
            .iter()
            .any(|w| w.contains("缺失") || w.contains("tombstone") || w.contains("GC")),
        "a healthy open must not drop/warn about a missing blob row: {warnings:?}"
    );
    assert!(
        v2.get_snapshot_record(s.id).is_ok(),
        "healthy open must keep the missing-blob row"
    );
    assert!(v2
        .list_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .any(|r| r.id == s.id));
    assert!(matches!(
        v2.read_snapshot_bytes(s.id),
        Err(StorageError::BlobMissing { snapshot_id, blob_id: bid }) if snapshot_id == s.id && bid == blob_id
    ));
    assert_eq!(v2.read_snapshot_bytes(keep.id).unwrap().2, raw(92));
    assert!(backup_has(&root, INDEX_BACKUP, s.id));
    drop(v2);
}

// ---------------------------------------------------------------------------
// 7. Index backup freshness + recovery (.bak, .bak.1, both bad, BUSY, readonly)
// ---------------------------------------------------------------------------

#[test]
fn index_recovery_from_primary_backup_keeps_latest_star_note_and_recycle_metadata() {
    let t0 = 1_801_100_000i64;
    let mut env = Env::open("recover-metadata-bak", t0);
    let root = env.root().to_path_buf();
    let s1;
    let s2;
    {
        let v = env.vault();
        s1 = v
            .create_snapshot(
                SID,
                FILE,
                "原始标题",
                "manual",
                false,
                &raw(101),
                &SaveMetadata::default(),
                None,
                false,
            )
            .unwrap()
            .unwrap();
        s2 = v
            .create_snapshot(
                SID,
                FILE,
                "第二条",
                "auto",
                false,
                &raw(102),
                &SaveMetadata::default(),
                None,
                false,
            )
            .unwrap()
            .unwrap();

        // Star + note automatically refresh `.bak`.
        assert!(v.toggle_star(s1.id).unwrap());
        v.set_note(s1.id, "  最新备注  ").unwrap();
        {
            let bak_path = root.join(INDEX_BACKUP);
            assert!(bak_path.is_file());
            let bak = Connection::open(&bak_path).unwrap();
            let (starred, note, title): (i64, String, String) = bak
                .query_row(
                    "SELECT starred, note, title FROM snapshots WHERE id = ?1",
                    params![s1.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                (starred, note.as_str(), title.as_str()),
                (1, "最新备注", "原始标题")
            );
            assert_eq!(
                bak.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "ok"
            );
        }

        env.clock.set(t0 + 5);
        v.soft_delete_snapshot(s2.id).unwrap();
        // Explicit rotation so both generations hold exactly the latest metadata.
        v.backup_index().unwrap();
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let bak = Connection::open(root.join(name)).unwrap();
            let (starred, note, title): (i64, String, String) = bak
                .query_row(
                    "SELECT starred, note, title FROM snapshots WHERE id = ?1",
                    params![s1.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                (starred, note.as_str(), title.as_str()),
                (1, "最新备注", "原始标题"),
                "{name}"
            );
            let (deleted, deleted_at): (i64, i64) = bak
                .query_row(
                    "SELECT deleted, deleted_at FROM snapshots WHERE id = ?1",
                    params![s2.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!((deleted, deleted_at), (1, t0 + 5), "{name}");
            let integrity: String = bak
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(integrity, "ok", "{name} must be a standalone healthy image");
        }
        env.close();
    }

    // Truncate the live index (real corruption); sidecars are removed.
    let db = root.join("index.db");
    let len = fs::metadata(&db).unwrap().len();
    assert!(len > 0);
    OpenOptions::new()
        .write(true)
        .open(&db)
        .unwrap()
        .set_len(len / 2)
        .unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    env.clock.set(t0 + 10);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("a truncated live index must recover from .bak with a warning");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert!(
        !warning.contains("index.db.bak.1"),
        "should recover from .bak, not .bak.1: {warning}"
    );

    // Latest star/note/delete metadata is intact after recovery.
    let rec = v.get_snapshot_record(s1.id).unwrap();
    assert!(rec.starred);
    assert_eq!(rec.note, "最新备注");
    assert_eq!(rec.title, "原始标题", "note must not overwrite title");
    assert!(!rec.deleted);
    let d2 = v.get_snapshot_record(s2.id).unwrap();
    assert!(d2.deleted);
    assert_eq!(d2.deleted_at, t0 + 5);
    assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![s1.id]);
    assert_eq!(
        ids(&v.list_deleted_snapshots(SID, FILE).unwrap()),
        vec![s2.id]
    );
    assert_eq!(v.read_snapshot_bytes(s1.id).unwrap().2, raw(101));
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, raw(102));

    // Corrupt live index was quarantined; both backup generations are re-seeded.
    let names = dir_names(&root);
    assert!(
        names.iter().any(|n| n.starts_with("index.db.corrupt-")),
        "{names:?}"
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(root.join(name)).unwrap();
        let (starred, note): (i64, String) = bak
            .query_row(
                "SELECT starred, note FROM snapshots WHERE id = ?1",
                params![s1.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((starred, note.as_str()), (1, "最新备注"), "{name}");
        assert!(
            backup_has(&root, name, s2.id),
            "{name} should still contain the deleted s2"
        );
    }
    env.close();

    // A later healthy reopen keeps the recovered metadata.
    let v3 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    let rec = v3.get_snapshot_record(s1.id).unwrap();
    assert!(rec.starred);
    assert_eq!(rec.note, "最新备注");
    assert_eq!(v3.get_snapshot_record(s2.id).unwrap().deleted_at, t0 + 5);
    drop(v3);
}

#[test]
fn index_recovery_falls_back_to_previous_generation_with_latest_metadata() {
    let t0 = 1_801_200_000i64;
    let mut env = Env::open("recover-metadata-bak1", t0);
    let root = env.root().to_path_buf();
    let s;
    {
        let v = env.vault();
        s = create_manual(v, &raw(111));
        v.toggle_star(s.id).unwrap();
        v.set_note(s.id, "回退备注").unwrap();
        // Rotate so the previous generation also carries the latest state.
        v.backup_index().unwrap();
        for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
            let bak = Connection::open(root.join(name)).unwrap();
            let (starred, note): (i64, String) = bak
                .query_row(
                    "SELECT starred, note FROM snapshots WHERE id = ?1",
                    params![s.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!((starred, note.as_str()), (1, "回退备注"), "{name}");
        }
        env.close();
    }

    // Live and newest backup are corrupt; only .bak.1 is usable.
    fs::write(root.join("index.db"), b"garbage live index").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(root.join(INDEX_BACKUP), b"garbage newest backup").unwrap();

    env.clock.set(t0 + 10);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("fallback to .bak.1 must surface a warning");
    assert!(
        warning.contains("已从 index.db.bak.1 自动恢复"),
        "must report .bak.1 as the source: {warning}"
    );
    let rec = v.get_snapshot_record(s.id).unwrap();
    assert!(rec.starred);
    assert_eq!(rec.note, "回退备注");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(111));
    assert!(dir_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));

    // Both generations are re-seeded healthy from the fallback image.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(root.join(name)).unwrap();
        assert_eq!(
            bak.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok",
            "{name}"
        );
        let (starred, note): (i64, String) = bak
            .query_row(
                "SELECT starred, note FROM snapshots WHERE id = ?1",
                params![s.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((starred, note.as_str()), (1, "回退备注"), "{name}");
    }
    env.close();
    let v2 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    assert_eq!(v2.get_snapshot_record(s.id).unwrap().note, "回退备注");
    drop(v2);
}

#[test]
fn index_recovery_with_all_generations_corrupt_rebuilds_empty_vault_and_preserves_payloads() {
    let t0 = 1_801_300_000i64;
    let mut env = Env::open("recover-empty", t0);
    let root = env.root().to_path_buf();
    let (blobs_before, thumbs_before, s1_id);
    {
        let v = env.vault();
        let mut jpeg = vec![0x41u8; 20_000];
        jpeg[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        let s1 = v
            .create_snapshot(
                SID,
                FILE,
                "带缩略图",
                "manual",
                false,
                &raw(121),
                &SaveMetadata::default(),
                Some(&jpeg),
                false,
            )
            .unwrap()
            .unwrap();
        s1_id = s1.id;
        let _s2 = create_manual(v, &raw(122));
        blobs_before = dir_entries_with_bytes(&v.blobs_dir());
        thumbs_before = dir_entries_with_bytes(&v.thumbs_dir());
        assert!(thumbs_before
            .iter()
            .any(|(n, len)| n == &format!("{}.jpg", s1.id) && *len == jpeg.len() as u64));
        assert!(!blobs_before.is_empty());
        env.close();
    }

    // Corrupt the live index and BOTH backup generations.
    fs::write(root.join("index.db"), b"garbage live index").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(root.join(INDEX_BACKUP), b"garbage primary backup").unwrap();
    fs::write(root.join(INDEX_BACKUP_PREV), b"garbage previous backup").unwrap();

    env.clock.set(t0 + 10);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("all-backups-bad recovery must still return a warning");
    assert!(warning.contains("重建空索引"), "{warning}");
    assert!(
        warning.contains("blobs"),
        "warning must point to the preserved blob directory: {warning}"
    );
    assert!(warning.contains("未做任何导出或删除"), "{warning}");

    // Empty catalogue, but the only remaining payloads on disk are preserved.
    assert!(v.list_known_profiles().unwrap().is_empty());
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    assert!(v.get_snapshot_record(s1_id).is_err());
    assert_eq!(
        dir_entries_with_bytes(&v.blobs_dir()),
        blobs_before,
        "blob payloads must survive an empty rebuild"
    );
    assert_eq!(
        dir_entries_with_bytes(&v.thumbs_dir()),
        thumbs_before,
        "thumbnail files must survive an empty rebuild"
    );

    // Bad generations are quarantined for forensics (never overwritten/deleted),
    // and a fresh healthy primary backup is seeded from the empty catalogue.
    let names = dir_names(&root);
    assert!(
        names.iter().any(|n| n.starts_with("index.db.corrupt-")),
        "{names:?}"
    );
    let unusable_count = names.iter().filter(|n| n.contains(".unusable-")).count();
    assert!(
        unusable_count >= 2,
        "both bad backup images must be kept aside: {names:?}"
    );
    {
        let bak = Connection::open(root.join(INDEX_BACKUP)).unwrap();
        assert_eq!(
            bak.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(scalar(&bak, "SELECT COUNT(*) FROM snapshots", []), 0);
    }

    // New saves work in the rebuilt vault.
    let s3 = create_manual(v, &raw(123));
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, raw(123));
    assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![s3.id]);
    env.close();
}

#[test]
fn busy_locked_index_is_not_misquarantined_by_open_recovering() {
    let t0 = 1_801_400_000i64;
    let mut env = Env::open("busy-not-corrupt", t0);
    let root = env.root().to_path_buf();
    let s;
    let bak_before;
    let prev_before;
    {
        s = create_manual(env.vault(), &raw(131));
        bak_before = fs::read(root.join(INDEX_BACKUP)).unwrap();
        prev_before = fs::read(root.join(INDEX_BACKUP_PREV)).unwrap_or_default();
        env.close();
    }

    // Hold a write transaction on a second connection so the open's write probe
    // hits SQLITE_BUSY after busy_timeout instead of seeing a corrupt file.
    let blocker = Connection::open(root.join("index.db")).unwrap();
    blocker
        .busy_timeout(std::time::Duration::from_millis(100))
        .unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
    blocker
        .execute(
            "INSERT INTO ui_state(key, value) VALUES ('busy_probe', '1')",
            [],
        )
        .unwrap();

    env.clock.set(t0 + 10);
    let err = match Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())) {
        Ok(_) => panic!("a BUSY/LOCKED index must not be reported as healthy or recovered"),
        Err(e) => e,
    };
    assert!(
        !err.is_corruption(),
        "BUSY/LOCKED must not be classified as corruption: {err:?}"
    );
    assert!(
        matches!(err, StorageError::Sql(_)),
        "expected the raw SQLite busy/locked error, got {err:?}"
    );

    // Healthy index and both backups were not renamed/quarantined/overwritten.
    let names = dir_names(&root);
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("index.db.corrupt-") || n.contains(".unusable-")),
        "a busy index must not be quarantined: {names:?}"
    );
    assert!(root.join("index.db").is_file());
    assert_eq!(
        fs::read(root.join(INDEX_BACKUP)).unwrap(),
        bak_before,
        "backup must not be overwritten on BUSY"
    );
    if root.join(INDEX_BACKUP_PREV).exists() {
        assert_eq!(
            fs::read(root.join(INDEX_BACKUP_PREV)).unwrap(),
            prev_before,
            "previous backup must not be overwritten on BUSY"
        );
    }

    // Release the lock; the same vault opens cleanly with data intact.
    blocker.execute_batch("ROLLBACK;").unwrap();
    drop(blocker);
    let (v, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(FakeClock::new(t0 + 20))).unwrap();
    assert!(
        warning.is_none(),
        "healthy index after lock release must not report recovery: {warning:?}"
    );
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "title");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(131));
    drop(v);
}

#[cfg(windows)]
#[test]
fn readonly_index_file_error_is_not_misquarantined() {
    let t0 = 1_801_500_000i64;
    let mut env = Env::open("readonly-index", t0);
    let root = env.root().to_path_buf();
    let s;
    let bak_before;
    let prev_before;
    {
        s = create_manual(env.vault(), &raw(141));
        bak_before = fs::read(root.join(INDEX_BACKUP)).unwrap();
        prev_before = fs::read(root.join(INDEX_BACKUP_PREV)).unwrap_or_default();
        env.close();
    }

    let db = root.join("index.db");
    set_readonly(&db, true);
    env.clock.set(t0 + 10);
    let err = match Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())) {
        Ok(_) => panic!("a read-only index must not be opened/recovered as healthy"),
        Err(e) => e,
    };
    assert!(
        !err.is_corruption(),
        "permission/IO errors must not be classified as corruption: {err:?}"
    );
    assert!(
        matches!(err, StorageError::Sql(_) | StorageError::Io(_)),
        "expected an unchanged SQLite/IO permission error, got {err:?}"
    );
    // The healthy-but-unwritable index must not be renamed/quarantined and the
    // good backups must not be overwritten; its attribute stays untouched.
    let names = dir_names(&root);
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("index.db.corrupt-") || n.contains(".unusable-")),
        "a read-only index must not be quarantined: {names:?}"
    );
    assert!(db.is_file());
    assert!(
        is_readonly(&db),
        "index read-only attribute must not be changed by the failed open"
    );
    assert_eq!(fs::read(root.join(INDEX_BACKUP)).unwrap(), bak_before);
    if root.join(INDEX_BACKUP_PREV).exists() {
        assert_eq!(fs::read(root.join(INDEX_BACKUP_PREV)).unwrap(), prev_before);
    }

    // Clearing the attribute lets the same vault open normally with data intact.
    set_readonly(&db, false);
    let (v, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(FakeClock::new(t0 + 20))).unwrap();
    assert!(
        warning.is_none(),
        "healthy index after clearing read-only must not report recovery: {warning:?}"
    );
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "title");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(141));
    drop(v);
}

#[test]
fn recovery_from_backup_drops_missing_blob_row_with_warning_and_keeps_siblings() {
    let t0 = 1_801_600_000i64;
    let mut env = Env::open("recover-missing-blob", t0);
    let root = env.root().to_path_buf();
    let (s1, s2, blob1_path);
    {
        let v = env.vault();
        // s2 first: it becomes the profile keyframe, s1 a delta on top of it.
        // Deleting s1's own delta blob must drop only s1, not its base or s2.
        s2 = create_manual(v, &raw(152));
        s1 = create_manual(v, &raw(151));
        v.set_note(s2.id, "保留者").unwrap();
        let blob1 = blob_id_of(v.raw_connection(), s1.id);
        blob1_path = v.blobs_dir().join(format!("{blob1}.zst"));
        assert!(blob1_path.is_file());
        assert!(backup_has(&root, INDEX_BACKUP, s1.id));
        assert!(backup_has(&root, INDEX_BACKUP, s2.id));
        env.close();
    }

    // Remove s1's payload, then corrupt the live index. Recovery from `.bak`
    // must validate blobs after applying tombstones and drop only the broken row.
    fs::remove_file(&blob1_path).unwrap();
    fs::write(root.join("index.db"), b"garbage live index").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    env.clock.set(t0 + 10);
    let (recovered, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    env.vault = Some(recovered);
    let v = env.vault();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert!(
        warning.contains(&format!("#{}", s1.id)) && warning.contains("缺失"),
        "missing-blob row drop must be reported with the row id: {warning}"
    );
    assert!(matches!(v.get_snapshot_record(s1.id), Err(StorageError::NotFound(id)) if id == s1.id));
    let rec2 = v.get_snapshot_record(s2.id).unwrap();
    assert_eq!(rec2.note, "保留者");
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, raw(152));
    assert_eq!(ids(&v.list_snapshots(SID, FILE).unwrap()), vec![s2.id]);
    assert_eq!(
        scalar(
            v.raw_connection(),
            "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
            params![s1.id]
        ),
        0
    );
    // Both rewritten generations no longer contain the dropped row.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        assert!(
            !backup_has(&root, name, s1.id),
            "{name} still contains dropped #{0}",
            s1.id
        );
        assert!(
            backup_has(&root, name, s2.id),
            "{name} lost healthy #{0}",
            s2.id
        );
    }
    env.close();
    // A later healthy open is stable: only s2 remains.
    let v2 = Vault::open_with_clock(&root, Arc::new(env.clock.clone())).unwrap();
    assert!(v2.get_snapshot_record(s1.id).is_err());
    assert_eq!(v2.get_snapshot_record(s2.id).unwrap().note, "保留者");
    drop(v2);
}

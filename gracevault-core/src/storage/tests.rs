//! Storage unit tests for the Batch 1 contract.
//!
//! All timestamps come from `FakeClock`; every test uses its own temp directory
//! under `std::env::temp_dir()` and cleans it up. No real vault/save/registry is
//! touched.

use super::blobs::{temp_path_for, unique_temp_path_for};
use super::*;
use crate::clock::FakeClock;
use rusqlite::OptionalExtension;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    // Keep test scratch inside the crate's `target/test-tmp` rather than the
    // shared OS temp directory (isolated, cleaned, and never the real vault).
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    fs::create_dir_all(&base)
        .unwrap_or_else(|e| panic!("create_dir_all {} failed: {e}", base.display()));
    let dir = base.join(format!("{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("create_dir_all {} failed: {e}", dir.display()));
    dir
}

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

fn cleanup_dir(root: &Path) {
    clear_readonly_tree(root);
    let _ = fs::remove_dir_all(root);
}

struct Tv {
    root: PathBuf,
    clock: FakeClock,
    vault: Vault,
}

fn open_fake(tag: &str, t0: i64) -> Tv {
    let root = temp_root(tag);
    let clock = FakeClock::new(t0);
    let vault = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();
    Tv { root, clock, vault }
}

fn raw(seed: u8) -> Vec<u8> {
    (0..4096u32)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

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

fn snap(v: &Vault, raw: &[u8]) -> SnapshotRecord {
    v.create_snapshot(
        SID,
        FILE,
        "T",
        "manual",
        false,
        raw,
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap()
}

fn snap_as(v: &Vault, raw: &[u8], category: &str, title: &str, starred: bool) -> SnapshotRecord {
    v.create_snapshot(
        SID,
        FILE,
        title,
        category,
        starred,
        raw,
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap()
}

fn rp(v: &Vault, raw: &[u8]) -> SnapshotRecord {
    v.create_restore_point(SID, FILE, raw, &SaveMetadata::default())
        .unwrap()
}

fn dir_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn gvtmp_leftovers(dir: &Path) -> Vec<String> {
    dir_names(dir)
        .into_iter()
        .filter(|n| n.contains(".gvtmp"))
        .collect()
}

fn backup_exists(root: &Path, id: i64) -> bool {
    let conn = Connection::open(root.join(INDEX_BACKUP)).unwrap();
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id = ?1)",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        != 0
}

fn backup_prev_exists(root: &Path, id: i64) -> bool {
    let conn = Connection::open(root.join(INDEX_BACKUP_PREV)).unwrap();
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id = ?1)",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        != 0
}

// ---------------------------------------------------------------------------
// Compression / keyframe / delta
// ---------------------------------------------------------------------------

#[test]
fn zstd_ref_prefix_delta_achieves_huge_compression_and_exact_roundtrip() {
    // Simulate a 27.6 MB Elden Ring .sl2 file: mostly zeros + 1 active ~2.6 MB slot
    let size = 28_967_888usize;
    let mut base = vec![0u8; size];
    for i in 0..2_600_000 {
        base[0x310 + i] = ((i.wrapping_mul(31) ^ (i >> 5)) & 0xFF) as u8;
    }

    // Simulate 10 minutes of gameplay: mutate ~4 KB scattered inside the active slot
    let mut next = base.clone();
    for i in 0..4096 {
        next[0x310 + i * 517] ^= 0xA5;
    }

    let kf = compress_keyframe(&base).expect("keyframe compress");
    let delta = compress_delta(&base, &next).expect("delta compress");

    assert!(
        delta.len() < 40_000,
        "Expected tiny delta (<40KB), got {} bytes",
        delta.len()
    );

    let kf_back = decompress_keyframe(&kf, size).expect("keyframe decompress");
    assert_eq!(blake3::hash(&kf_back), blake3::hash(&base));

    let next_back = decompress_delta(&kf_back, &delta, size).expect("delta decompress");
    assert_eq!(blake3::hash(&next_back), blake3::hash(&next));
}

// ---------------------------------------------------------------------------
// End-to-end: dedup, restore, seq numbers, settings
// ---------------------------------------------------------------------------

#[test]
fn vault_end_to_end_dedup_restore_and_seq_numbers() {
    let tv = open_fake("e2e", 1_700_000_000);
    let v = &tv.vault;

    let mut base = vec![0u8; 512 * 1024];
    for (i, b) in base.iter_mut().enumerate().take(64 * 1024) {
        *b = (i % 251) as u8;
    }
    let meta = SaveMetadata {
        char_name: Some("Tarnished".into()),
        char_level: Some(150),
        playtime_secs: Some(36000),
        location_name: Some("米凯拉的圣树 · 艾布雷菲尔".into()),
        location_aliases: Some("女武神 玛莲妮亚".into()),
    };

    let s1 = v
        .create_snapshot(SID, FILE, "初始", "manual", true, &base, &meta, None, false)
        .unwrap()
        .unwrap();
    assert_eq!(s1.seq_num, 1);
    assert_eq!(s1.created_at, 1_700_000_000);
    assert_eq!(s1.note, "");
    assert!(!s1.deleted);
    assert_eq!(s1.deleted_at, 0);
    assert_eq!(s1.char_name.as_deref(), Some("Tarnished"));

    let mut v2 = base.clone();
    v2[1024] ^= 0xFF;
    v2[4096] ^= 0x55;
    let s2 = v
        .create_snapshot(SID, FILE, "差分", "auto", false, &v2, &meta, None, true)
        .unwrap()
        .unwrap();
    assert_eq!(s2.seq_num, 2);
    assert!(
        s2.stored_size < s1.stored_size,
        "second snapshot should be a small delta: {} vs {}",
        s2.stored_size,
        s1.stored_size
    );

    // Identical content with skip_if_unchanged is skipped.
    assert!(v
        .create_snapshot(SID, FILE, "重复", "auto", false, &v2, &meta, None, true)
        .unwrap()
        .is_none());

    // Legacy restore helper writes bytes atomically and checks filename isolation.
    let restore_target = tv.root.join("ER0000.sl2");
    let report = v.restore_snapshot(s2.id, &restore_target).unwrap();
    assert_eq!(report.bytes_written, v2.len() as u64);
    assert!(!report.was_readonly);
    assert!(report.warning.is_none());
    assert_eq!(fs::read(&restore_target).unwrap(), v2);
    let wrong_target = tv.root.join("ER0000.co2");
    assert!(matches!(
        v.restore_snapshot(s2.id, &wrong_target),
        Err(StorageError::FilenameMismatch { .. })
    ));

    // Soft delete + undelete + monotonic seq_num (never recycles #2).
    v.soft_delete_snapshot(s2.id).unwrap();
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 1);
    let s3 = snap(&v, &v2);
    assert_eq!(s3.seq_num, 3);
    v.undelete_snapshot(s2.id).unwrap();
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 3);
    assert_eq!(v.list_deleted_snapshots(SID, FILE).unwrap().len(), 0);

    // Settings persistence.
    let custom = AppSettings {
        auto_backup_enabled: false,
        interval_minutes: 25,
        max_keep: 50,
        close_behavior: "tray".into(),
        auto_start: true,
        hotkey_save: "F6".into(),
        hotkey_star_save: "Shift+F6".into(),
        hotkey_restore: "F10".into(),
        hotkey_toggle_window: "Alt+Q".into(),
        game_launch_path: r"D:\ModEngine2\launchmod_eldenring.bat".into(),
        profile_launch_paths: std::collections::BTreeMap::new(),
    };
    v.save_settings(&custom).unwrap();
    let loaded = v.get_settings().unwrap();
    assert_eq!(loaded.interval_minutes, 25);
    assert_eq!(loaded.max_keep, 50);
    assert_eq!(loaded.close_behavior, "tray");
    assert!(loaded.auto_start);
    assert_eq!(
        loaded.game_launch_path,
        r"D:\ModEngine2\launchmod_eldenring.bat"
    );

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Legacy .webp-named thumbnails
// ---------------------------------------------------------------------------

/// Legacy builds saved JPEG bytes as `<id>.webp`. The migration must rename
/// those to `.jpg`, repoint the DB, keep reading working, and leave a genuine
/// WebP payload untouched.
#[test]
fn migrates_legacy_webp_named_thumbnails() {
    let tv = open_fake("thumb_migration", 1_700_000_000);
    let v = &tv.vault;

    let raw_bytes = vec![7u8; 4096];
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46];
    let snap_rec = v
        .create_snapshot(
            SID,
            FILE,
            "带截图",
            "manual",
            false,
            &raw_bytes,
            &SaveMetadata::default(),
            Some(&jpeg),
            false,
        )
        .unwrap()
        .unwrap();
    assert!(snap_rec.has_thumb);

    // New writes must use `.jpg`.
    let jpg_rel = format!("{}.jpg", snap_rec.id);
    assert!(v.thumbs_dir().join(&jpg_rel).exists());

    // Simulate the legacy layout: `.webp` filename holding JPEG bytes.
    let webp_rel = format!("{}.webp", snap_rec.id);
    fs::rename(
        v.thumbs_dir().join(&jpg_rel),
        v.thumbs_dir().join(&webp_rel),
    )
    .unwrap();
    v.conn
        .execute(
            "UPDATE snapshots SET thumb_path = ?1 WHERE id = ?2",
            params![webp_rel, snap_rec.id],
        )
        .unwrap();

    // A genuine WebP payload must be left alone.
    let real_webp = format!("real_{}.webp", snap_rec.id);
    fs::write(
        v.thumbs_dir().join(&real_webp),
        b"RIFF\x24\x00\x00\x00WEBPVP8L",
    )
    .unwrap();

    let migrated = v.migrate_legacy_thumb_extensions().unwrap();
    assert_eq!(migrated, 1);

    assert!(
        v.thumbs_dir().join(&jpg_rel).exists(),
        "legacy file not renamed"
    );
    assert!(
        !v.thumbs_dir().join(&webp_rel).exists(),
        "legacy .webp left behind"
    );
    assert!(
        v.thumbs_dir().join(&real_webp).exists(),
        "genuine WebP was touched"
    );
    assert_eq!(
        v.get_thumbnail_bytes(snap_rec.id).unwrap().as_deref(),
        Some(jpeg.as_slice())
    );

    // Idempotent: a second pass is a no-op.
    assert_eq!(v.migrate_legacy_thumb_extensions().unwrap(), 0);
    assert!(v.thumbs_dir().join(&jpg_rel).exists());

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Index backup / recovery
// ---------------------------------------------------------------------------

#[test]
fn rolling_index_backup_recovers_a_corrupted_index() {
    let tv = open_fake("index_backup_recover", 1_700_000_000);
    let id = snap(&tv.vault, &raw(3)).id;
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    let vault = tv.vault;

    // create_snapshot already refreshed the backup; it must be a standalone,
    // queryable image rather than a copy that depends on live WAL state.
    assert!(root.join(INDEX_BACKUP).exists());
    {
        let image = Connection::open(root.join(INDEX_BACKUP)).unwrap();
        let n: i64 = image
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "backup must contain the committed snapshot row");
    }
    drop(vault);

    // Simulate index corruption: overwrite the live DB with junk, keep blobs intact.
    fs::write(root.join("index.db"), b"not a sqlite database").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (recovered, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery must be reported to the user");
    assert!(
        warning.contains(INDEX_BACKUP),
        "warning should name the restored source: {warning}"
    );
    assert!(
        root.join(INDEX_BACKUP).exists(),
        "recovery re-seeds a known-good backup"
    );
    // Both generations now come from the recovered catalogue.
    assert!(root.join(INDEX_BACKUP_PREV).exists());
    let got = recovered.get_snapshot_record(id).unwrap();
    assert_eq!(got.title, "T");
    assert!(!got.deleted);
    let (_, _, bytes) = recovered.read_snapshot_bytes(id).unwrap();
    assert_eq!(
        bytes,
        raw(3),
        "compressed blob must survive index-only damage"
    );
    assert!(dir_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    drop(recovered);
    cleanup_dir(&root);
}

#[test]
fn recovery_falls_back_to_previous_generation_when_newest_backup_is_corrupt() {
    let tv = open_fake("index_backup_prev", 1_700_000_000);
    let s1 = snap(&tv.vault, &raw(1));
    let s2 = snap(&tv.vault, &raw(2));
    // After the second snapshot: .bak = {s1,s2}, .bak.1 = {s1}.
    assert!(tv.root.join(INDEX_BACKUP).exists());
    assert!(tv.root.join(INDEX_BACKUP_PREV).exists());
    assert!(backup_exists(&tv.root, s1.id) && backup_exists(&tv.root, s2.id));
    assert!(backup_prev_exists(&tv.root, s1.id) && !backup_prev_exists(&tv.root, s2.id));
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    // Live index corrupt, newest backup also corrupt; only .bak.1 is usable.
    fs::write(root.join("index.db"), b"garbage").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(root.join(INDEX_BACKUP), b"also garbage").unwrap();

    let (recovered, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(
        warning.contains(INDEX_BACKUP_PREV),
        "warning should name the previous generation: {warning}"
    );
    assert!(recovered.get_snapshot_record(s1.id).is_ok());
    assert!(matches!(
        recovered.get_snapshot_record(s2.id),
        Err(StorageError::NotFound(_))
    ));
    // Both generations are rewritten from the recovered image: neither resurrects s2.
    assert!(!backup_exists(&root, s2.id));
    assert!(!backup_prev_exists(&root, s2.id));
    assert!(backup_exists(&root, s1.id) && backup_prev_exists(&root, s1.id));
    drop(recovered);
    cleanup_dir(&root);
}

#[test]
fn index_backup_keeps_exactly_two_generations() {
    let tv = open_fake("index_backup_rolling", 1_700_000_000);
    snap(&tv.vault, &raw(1));
    assert!(tv.root.join(INDEX_BACKUP).exists());
    assert!(
        !tv.root.join(INDEX_BACKUP_PREV).exists(),
        "first backup has no previous generation"
    );

    snap(&tv.vault, &raw(2));
    assert!(tv.root.join(INDEX_BACKUP).exists());
    assert!(
        tv.root.join(INDEX_BACKUP_PREV).exists(),
        "second backup rolls the first into .bak.1"
    );
    assert!(
        !tv.root.join(INDEX_BACKUP_TMP).exists(),
        "temp image must be consumed"
    );

    // A third pass must not create unbounded generations.
    snap(&tv.vault, &raw(3));
    let backups: Vec<_> = dir_names(&tv.root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.bak"))
        .collect();
    assert_eq!(
        backups.len(),
        2,
        "exactly two generations expected: {backups:?}"
    );

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn corrupt_index_without_usable_backup_rebuilds_empty_vault_and_preserves_blobs() {
    let tv = open_fake("index_backup_none", 1_700_000_000);
    let s = snap(&tv.vault, &raw(5));
    let blob_id: String = tv
        .vault
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| r.get(0),
        )
        .unwrap();
    let blob_path = tv.vault.blobs_dir().join(format!("{blob_id}.zst"));
    assert!(blob_path.is_file());
    // A stale/orphan blob that is not in any catalogue must also survive an
    // empty rebuild: blobs/ is the only remaining data.
    let orphan = tv.vault.blobs_dir().join("unindexed_orphan.zst");
    fs::write(&orphan, b"orphan-data").unwrap();
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    fs::write(root.join("index.db"), b"not a sqlite database").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    let _ = fs::remove_file(root.join(INDEX_BACKUP));
    let _ = fs::remove_file(root.join(INDEX_BACKUP_PREV));

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.unwrap();
    assert!(
        warning.contains("重建空索引"),
        "must tell the user backups failed: {warning}"
    );
    assert!(
        warning.contains("blobs"),
        "warning should say where the preserved blobs are: {warning}"
    );
    assert!(warning.contains("未做任何导出或删除"), "{warning}");
    assert!(v.list_known_profiles().unwrap().is_empty());
    assert!(
        blob_path.is_file(),
        "existing blob payloads must be preserved"
    );
    assert!(
        orphan.is_file(),
        "unindexed blobs must be preserved on empty rebuild"
    );
    // A fresh primary backup is seeded from the empty catalogue.
    assert!(root.join(INDEX_BACKUP).exists());
    drop(v);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Known profiles
// ---------------------------------------------------------------------------

#[test]
fn known_profiles_include_deleted_and_restore_point_rows_and_dedup_case_insensitively() {
    let tv = open_fake("known_profiles", 1_700_000_000);
    let v = &tv.vault;

    // Same identity twice collapses into one entry.
    snap(v, &raw(1));
    snap_as(v, &raw(2), "auto", "auto", false);
    // Case variants of the filename are the same identity.
    v.create_snapshot(
        SID,
        "ER0000.co2",
        "T",
        "manual",
        false,
        &raw(3),
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap();
    v.create_snapshot(
        SID,
        "er0000.co2",
        "T",
        "manual",
        false,
        &raw(4),
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap();
    v.create_snapshot(
        SID2,
        FILE,
        "T",
        "manual",
        false,
        &raw(5),
        &SaveMetadata::default(),
        None,
        false,
    )
    .unwrap()
    .unwrap();
    // A deleted-only identity must still be discoverable.
    let gone = v
        .create_snapshot(
            SID,
            "GONE.sl2",
            "T",
            "manual",
            false,
            &raw(6),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    v.soft_delete_snapshot(gone.id).unwrap();
    // An identity that only has a restore point (no active normal snapshot).
    v.create_restore_point(SID, "ONLYRP.sl2", &raw(7), &SaveMetadata::default())
        .unwrap();

    let known = v.list_known_profiles().unwrap();
    assert_eq!(
        known,
        vec![
            KnownProfile {
                steam_id: SID2.into(),
                filename: FILE.into()
            },
            KnownProfile {
                steam_id: SID.into(),
                filename: "ER0000.co2".into()
            },
            KnownProfile {
                steam_id: SID.into(),
                filename: FILE.into()
            },
            KnownProfile {
                steam_id: SID.into(),
                filename: "GONE.sl2".into()
            },
            KnownProfile {
                steam_id: SID.into(),
                filename: "ONLYRP.sl2".into()
            },
        ]
    );

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Legacy database migration
// ---------------------------------------------------------------------------

const T_LEGACY: i64 = 1_700_000_000;

fn build_legacy_vault(root: &Path) {
    fs::create_dir_all(root.join("blobs")).unwrap();
    fs::create_dir_all(root.join("thumbs")).unwrap();
    fs::write(root.join("thumbs").join("1.jpg"), vec![0x41u8; 1234]).unwrap();
    let conn = Connection::open(root.join("index.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE blobs (
            blob_id TEXT PRIMARY KEY,
            is_keyframe INTEGER NOT NULL,
            raw_size INTEGER NOT NULL,
            stored_size INTEGER NOT NULL,
            raw_hash TEXT NOT NULL,
            base_blob_id TEXT
        );
        CREATE TABLE snapshots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            seq_num INTEGER NOT NULL DEFAULT 0,
            steam_id TEXT NOT NULL, filename TEXT NOT NULL, title TEXT NOT NULL,
            category TEXT NOT NULL, starred INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL, raw_size INTEGER NOT NULL,
            stored_size INTEGER NOT NULL, raw_hash TEXT NOT NULL,
            blob_id TEXT NOT NULL, char_name TEXT, char_level INTEGER,
            playtime_secs INTEGER, thumb_path TEXT,
            deleted INTEGER NOT NULL DEFAULT 0,
            deleted_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE profile_counters (
            steam_id TEXT NOT NULL, filename TEXT NOT NULL,
            last_seq INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (steam_id, filename)
        );
        CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .unwrap();
    // Insert legacy rows. `bN` blob rows + files exist so blob validation keeps
    // every row; note/location/thumb_size columns do not exist yet.
    let rows: Vec<(i64, i64, &str, &str, &str, i64, Option<&str>, i64, i64)> = vec![
        // id, seq, filename, title, category, created_at, thumb, deleted, deleted_at
        (1, 1, FILE, "旧档", "manual", 1000, Some("1.jpg"), 0, 0),
        (2, 2, FILE, "已删", "manual", 900, None, 1, 0),
        (3, 0, FILE, "还原前自动保护", "pre_restore", 500, None, 0, 0),
        (4, 0, FILE, "还原前自动保护", "pre_restore", 600, None, 0, 0),
        (
            5,
            0,
            "TIE.sl2",
            "还原前自动保护",
            "pre_restore",
            700,
            None,
            0,
            0,
        ),
        (
            6,
            0,
            "TIE.sl2",
            "还原前自动保护",
            "pre_restore",
            700,
            None,
            0,
            0,
        ),
        (
            7,
            0,
            "CASE.sl2",
            "还原前自动保护",
            "pre_restore",
            800,
            None,
            0,
            0,
        ),
        (
            8,
            0,
            "case.sl2",
            "还原前自动保护",
            "pre_restore",
            800,
            None,
            0,
            0,
        ),
        (
            9,
            0,
            FILE,
            "旧RP已删",
            "pre_restore",
            400,
            None,
            1,
            T_LEGACY + 1000,
        ),
        (10, 0, FILE, "无序号", "manual", 1100, None, 0, 0),
    ];
    for (id, seq, fname, title, cat, created, thumb, deleted, deleted_at) in rows {
        let blob_id = format!("b{id}");
        let raw_hash = format!("h{id}");
        conn.execute(
            "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
             VALUES (?1, 1, 100, 10, ?2, NULL)",
            params![blob_id, raw_hash],
        )
        .unwrap();
        fs::write(root.join("blobs").join(format!("{blob_id}.zst")), b"dummy").unwrap();
        conn.execute(
            "INSERT INTO snapshots
                (id, seq_num, steam_id, filename, title, category, starred, created_at,
                 raw_size, stored_size, raw_hash, blob_id, thumb_path, deleted, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 100, 10, ?8, ?9, ?10, ?11, ?12)",
            params![
                id, seq, SID, fname, title, cat, created, raw_hash, blob_id, thumb, deleted,
                deleted_at
            ],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO profile_counters(steam_id, filename, last_seq) VALUES (?1, ?2, 1)",
        params![SID, FILE],
    )
    .unwrap();
}

fn legacy_active_ids(v: &Vault, filename: &str) -> Vec<i64> {
    v.list_restore_points(SID, filename)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect()
}

fn active_ids_for(v: &Vault, steam_id: &str, filename: &str) -> Vec<i64> {
    v.list_restore_points(steam_id, filename)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect()
}

#[test]
fn legacy_database_migrates_once_with_t0_anchor_multi_restore_points_and_note() {
    let root = temp_root("legacy_migration");
    build_legacy_vault(&root);
    let clock = FakeClock::new(T_LEGACY);
    let v = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();

    // --- schema / version / meta ---
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(
        v.get_meta(META_SCHEMA_VERSION).unwrap().as_deref(),
        Some("2")
    );
    assert_eq!(v.upgrade_ts().unwrap(), Some(T_LEGACY));
    assert_eq!(
        v.get_meta(META_RETENTION_ANCHOR).unwrap().as_deref(),
        Some(T_LEGACY.to_string().as_str())
    );
    assert!(v.pending_migration_notice().unwrap());
    let idx_count: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            params![UNIQUE_RP_INDEX],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        idx_count, 1,
        "partial unique restore-point index must exist"
    );
    {
        let idx_sql: String = v
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![UNIQUE_RP_INDEX],
                |r| r.get(0),
            )
            .unwrap();
        assert!(idx_sql.contains("pre_restore"), "{idx_sql}");
        assert!(idx_sql.contains("deleted = 0"), "{idx_sql}");
        assert!(idx_sql.contains("COLLATE NOCASE"), "{idx_sql}");
        assert!(idx_sql.contains("UNIQUE"), "{idx_sql}");
    }

    // --- one-time T0 anchoring ---
    // Legacy deleted row with deleted_at = 0 gets T0; one with an old future
    // timestamp keeps max(old, T0).
    assert_eq!(v.get_snapshot_record(2).unwrap().deleted_at, T_LEGACY);
    assert_eq!(
        v.get_snapshot_record(9).unwrap().deleted_at,
        T_LEGACY + 1000
    );
    assert!(v.get_snapshot_record(9).unwrap().deleted);
    // Active rows never carry deleted_at.
    for id in [1, 4, 6, 8, 10] {
        let r = v.get_snapshot_record(id).unwrap();
        assert!(!r.deleted, "row {id} should be active");
        assert_eq!(r.deleted_at, 0, "row {id} active deleted_at");
    }

    // --- multi active RP repair: winner created_at DESC,id DESC; NOCASE group ---
    assert_eq!(legacy_active_ids(&v, FILE), vec![4]);
    assert_eq!(legacy_active_ids(&v, "TIE.sl2"), vec![6]);
    // Winner is "case.sl2" (id 8, same timestamp as id 7 but higher id). It is
    // visible regardless of the queried filename case (NOCASE identity).
    assert_eq!(legacy_active_ids(&v, "CASE.sl2"), vec![8]);
    assert_eq!(legacy_active_ids(&v, "case.sl2"), vec![8]);
    // The migrated DB rejects a direct second active RP insert (NOCASE filename).
    {
        let blob_b4: String = v
            .conn
            .query_row("SELECT blob_id FROM snapshots WHERE id = 4", [], |r| {
                r.get(0)
            })
            .unwrap();
        let dup_res = v.conn.execute(
            "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
                raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
             VALUES (0, ?1, 'er0000.sl2', 'dup', 'pre_restore', 0, 999, 1, 1, 'hdup', ?2, 0, 0, '')",
            params![SID, blob_b4],
        );
        assert!(
            dup_res.is_err(),
            "migrated DB must reject a second active RP for the same NOCASE identity"
        );
    }
    for loser in [3i64, 5, 7] {
        let r = v.get_snapshot_record(loser).unwrap();
        assert!(r.deleted, "loser {loser} must be demoted");
        assert_eq!(r.deleted_at, T_LEGACY, "loser {loser} anchored at T0");
    }
    assert_eq!(v.get_snapshot_record(4).unwrap().category, "pre_restore");
    assert_eq!(v.get_snapshot_record(4).unwrap().seq_num, 0);

    // --- old title untouched, note defaults to empty ---
    assert_eq!(v.get_snapshot_record(1).unwrap().title, "旧档");
    for id in 1..=10 {
        assert_eq!(v.get_snapshot_record(id).unwrap().note, "");
    }

    // --- legacy seq_num backfill for non-pre_restore rows ---
    assert_eq!(v.get_snapshot_record(1).unwrap().seq_num, 1);
    assert_eq!(v.get_snapshot_record(10).unwrap().seq_num, 2);

    // --- listing semantics after migration ---
    let active = v.list_snapshots(SID, FILE).unwrap();
    assert_eq!(
        active.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![10, 1],
        "active snapshots ordered created_at DESC, id DESC"
    );
    let deleted = v.list_deleted_snapshots(SID, FILE).unwrap();
    assert_eq!(
        deleted.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![9, 3, 2],
        "deleted ordered deleted_at DESC, id DESC"
    );
    assert_eq!(
        v.list_known_profiles()
            .unwrap()
            .into_iter()
            .map(|p| p.filename)
            .collect::<Vec<_>>(),
        vec!["CASE.sl2", FILE, "TIE.sl2"]
    );

    // --- thumbnail size backfilled, disk usage includes deleted rows ---
    let thumb_size: i64 = v
        .conn
        .query_row("SELECT thumb_size FROM snapshots WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(thumb_size, 1234);
    assert!(v.total_disk_usage() >= 1234);

    // --- best-effort pre-migration backup exists and has the old schema ---
    let pre_backups: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(
        pre_backups.len(),
        1,
        "exactly one pre-migration backup: {pre_backups:?}"
    );
    {
        let old = Connection::open(root.join(&pre_backups[0])).unwrap();
        let cols: Vec<String> = {
            let mut stmt = old.prepare("PRAGMA table_info(snapshots)").unwrap();
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .flatten()
                .collect();
            rows
        };
        assert!(
            !cols.iter().any(|c| c == "note"),
            "backup keeps the pre-migration schema"
        );
        let n: i64 = old
            .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 10);
    }

    // --- backups rewritten from migrated DB ---
    assert!(backup_exists(&root, 4));
    assert!(backup_prev_exists(&root, 4));

    drop(v);

    // --- reopen at a later time: migration must NOT run again ---
    clock.set(T_LEGACY + 5000);
    let v2 = Vault::open_with_clock(&root, Arc::new(clock)).unwrap();
    assert_eq!(
        v2.upgrade_ts().unwrap(),
        Some(T_LEGACY),
        "upgrade_ts must stay T0"
    );
    assert_eq!(
        v2.get_snapshot_record(2).unwrap().deleted_at,
        T_LEGACY,
        "old deleted rows must not be re-anchored"
    );
    assert_eq!(
        v2.get_snapshot_record(9).unwrap().deleted_at,
        T_LEGACY + 1000,
        "deleted_at beyond T0 must not be reduced"
    );
    for loser in [3i64, 5, 7] {
        assert_eq!(
            v2.get_snapshot_record(loser).unwrap().deleted_at,
            T_LEGACY,
            "demoted RP {loser} must not be re-anchored on second open"
        );
        assert!(v2.get_snapshot_record(loser).unwrap().deleted);
    }
    assert_eq!(legacy_active_ids(&v2, FILE), vec![4]);
    assert_eq!(legacy_active_ids(&v2, "TIE.sl2"), vec![6]);
    assert_eq!(legacy_active_ids(&v2, "CASE.sl2"), vec![8]);
    assert!(
        v2.pending_migration_notice().unwrap(),
        "notice stays pending until acknowledged"
    );
    let pre_backups_after: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(pre_backups_after.len(), 1, "no second pre-migration backup");
    assert_eq!(v2.list_all_snapshots(SID, FILE).unwrap().len(), 6); // rows 1,2,3,4,9,10
    drop(v2);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Atomic write
// ---------------------------------------------------------------------------

#[test]
fn temp_paths_append_suffix_and_unique_names_differ() {
    let sl2 = temp_path_for(Path::new(r"C:\saves\ER0000.sl2"));
    let co2 = temp_path_for(Path::new(r"C:\saves\ER0000.co2"));
    assert_eq!(sl2, PathBuf::from(r"C:\saves\ER0000.sl2.gvtmp"));
    assert_ne!(
        sl2, co2,
        "different saves in one folder must not share a temp file"
    );
    let u1 = unique_temp_path_for(Path::new(r"C:\saves\ER0000.sl2"));
    let u2 = unique_temp_path_for(Path::new(r"C:\saves\ER0000.sl2"));
    assert_ne!(u1, u2, "consecutive temp names must be unique");
    let s1 = u1.to_string_lossy().to_string();
    assert!(s1.starts_with(r"C:\saves\ER0000.sl2.gvtmp"), "{s1}");
    assert!(s1.contains(&format!(".{}.", std::process::id())), "{s1}");
}

#[test]
fn atomic_write_preserves_readonly_and_rebuild_does_not_set_it() {
    let root = temp_root("atomic_write");
    let dest = root.join("nested").join("ER0000.sl2");

    // Rebuild (destination missing): creates parent dirs, never sets read-only.
    let r1 = atomic_write_preserving_readonly(&dest, b"first").unwrap();
    assert_eq!(r1.bytes_written, 5);
    assert!(!r1.was_readonly);
    assert!(r1.warning.is_none());
    assert_eq!(fs::read(&dest).unwrap(), b"first");
    assert!(!fs::metadata(&dest).unwrap().permissions().readonly());
    assert!(gvtmp_leftovers(dest.parent().unwrap()).is_empty());
    let parent = dest.parent().unwrap().to_path_buf();
    assert!(gvtmp_leftovers(&parent).is_empty());

    // Read-only target: bytes replaced, read-only preserved, no warning, no tmp.
    let mut perms = fs::metadata(&dest).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&dest, perms).unwrap();
    let r2 = atomic_write_preserving_readonly(&dest, b"second").unwrap();
    assert!(r2.was_readonly);
    assert!(r2.warning.is_none());
    assert_eq!(r2.bytes_written, 6);
    assert_eq!(fs::read(&dest).unwrap(), b"second");
    assert!(
        fs::metadata(&dest).unwrap().permissions().readonly(),
        "read-only attribute must be restored after a successful write"
    );
    assert!(
        gvtmp_leftovers(&parent).is_empty(),
        "no temp file may remain after success"
    );

    // A writable target stays writable.
    let mut perms = fs::metadata(&dest).unwrap().permissions();
    perms.set_readonly(false);
    fs::set_permissions(&dest, perms).unwrap();
    let r3 = atomic_write_preserving_readonly(&dest, b"third").unwrap();
    assert!(!r3.was_readonly);
    assert!(!fs::metadata(&dest).unwrap().permissions().readonly());
    assert_eq!(fs::read(&dest).unwrap(), b"third");

    cleanup_dir(&root);
}

#[cfg(windows)]
#[test]
fn atomic_write_failure_before_rename_restores_readonly_and_reports_it() {
    let root = temp_root("atomic_write_fail");
    // A read-only *directory* at the destination path makes rename fail after
    // the read-only attribute has been cleared; the implementation must restore
    // it and explain the state in the error.
    let dest = root.join("ER0000.sl2");
    fs::create_dir_all(&dest).unwrap();
    let mut perms = fs::metadata(&dest).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&dest, perms).unwrap();
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());

    let err = atomic_write_preserving_readonly(&dest, b"payload").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("目标文件字节未改动"),
        "error must state target bytes unchanged: {msg}"
    );
    assert!(
        msg.contains("只读属性已恢复"),
        "error must state the read-only attribute was restored: {msg}"
    );
    assert!(dest.is_dir(), "destination directory must be untouched");
    assert!(
        fs::metadata(&dest).unwrap().permissions().readonly(),
        "read-only attribute must be restored after pre-rename failure"
    );
    assert!(
        gvtmp_leftovers(&root).is_empty(),
        "failed attempt must not leave temp files: {:?}",
        gvtmp_leftovers(&root)
    );

    // Writable directory target: rename fails, no read-only note needed.
    let dest2 = root.join("ER0000.co2");
    fs::create_dir_all(&dest2).unwrap();
    let err2 = atomic_write_preserving_readonly(&dest2, b"payload").unwrap_err();
    let msg2 = err2.to_string();
    assert!(msg2.contains("目标文件字节未改动"), "{msg2}");
    assert!(!msg2.contains("只读"), "{msg2}");
    assert!(gvtmp_leftovers(&root).is_empty());

    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Restore point state machine at the storage layer
// ---------------------------------------------------------------------------

#[test]
fn two_restore_points_demote_old_first_and_unique_index_holds() {
    let tv = open_fake("rp_unique", 2_000_000);
    let v = &tv.vault;

    let manual = snap(v, &raw(1));
    let rp1 = rp(v, &raw(10));
    assert_eq!(rp1.category, "pre_restore");
    assert_eq!(rp1.title, RESTORE_POINT_TITLE);
    assert_eq!(rp1.seq_num, 0);
    assert!(!rp1.starred);
    assert!(!rp1.has_thumb);
    assert!(!rp1.deleted);
    assert_eq!(rp1.deleted_at, 0);
    assert_eq!(rp1.created_at, 2_000_000);
    assert_eq!(rp1.note, "");
    assert!(
        backup_exists(&tv.root, rp1.id),
        "creating a restore point must refresh the index backup"
    );

    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp1.id]
    );
    // Active restore points never show up in the normal snapshot list.
    assert_eq!(
        v.list_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![manual.id]
    );

    // Second restore point at a later time: old active RP moves to the bin.
    tv.clock.advance(10);
    let rp2 = rp(v, &raw(11));
    assert_eq!(rp2.created_at, 2_000_010);
    assert!(backup_exists(&tv.root, rp2.id));
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    let old = v.get_snapshot_record(rp1.id).unwrap();
    assert!(old.deleted);
    assert_eq!(old.deleted_at, 2_000_010);
    assert_eq!(old.category, "pre_restore");
    assert_eq!(old.title, RESTORE_POINT_TITLE);
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp1.id]
    );
    // Bytes of the just-demoted (now deleted) restore point are still readable:
    // the service pre-validates before the restore transaction.
    let (_, _, bytes) = v.read_snapshot_bytes(rp1.id).unwrap();
    assert_eq!(bytes, raw(10));
    // Recycle-bin rows are not normal snapshots.
    assert_eq!(
        v.list_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![manual.id]
    );

    // The partial unique index rejects a second active RP directly (even with a
    // different filename case), but allows another deleted RP row.
    let blob_id: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![rp2.id],
            |r| r.get(0),
        )
        .unwrap();
    let dup = v.conn.execute(
        "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
            raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
         VALUES (0, ?1, 'er0000.sl2', 'dup', 'pre_restore', 0, 1, 1, 1, 'h', ?2, 0, 0, '')",
        params![SID, blob_id],
    );
    assert!(
        dup.is_err(),
        "unique partial index must reject a second active RP with NOCASE filename"
    );
    let deleted_ok = v.conn.execute(
        "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
            raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
         VALUES (0, ?1, 'er0000.sl2', 'old', 'pre_restore', 0, 1, 1, 1, 'h', ?2, 1, 5, '')",
        params![SID, blob_id],
    );
    assert!(
        deleted_ok.is_ok(),
        "deleted restore-point rows are not constrained"
    );

    // Third restore point at the SAME timestamp as rp2: higher id wins.
    let rp3 = rp(v, &raw(12));
    assert_eq!(rp3.created_at, 2_000_010);
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp3.id]
    );
    let deleted = v.list_deleted_snapshots(SID, FILE).unwrap();
    let real_deleted: Vec<i64> = deleted
        .iter()
        .map(|r| r.id)
        .filter(|id| *id == rp1.id || *id == rp2.id)
        .collect();
    assert_eq!(
        real_deleted,
        vec![rp2.id, rp1.id],
        "deleted ordering: deleted_at DESC, id DESC"
    );

    // NOCASE identity: a restore point for the lowercase filename demotes the
    // uppercase-stored active one (same profile).
    tv.clock.advance(5);
    let rp4 = v
        .create_restore_point(SID, "er0000.sl2", &raw(13), &SaveMetadata::default())
        .unwrap();
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp4.id],
        "lowercase filename RP must be found via the uppercase profile query"
    );
    assert!(v.get_snapshot_record(rp3.id).unwrap().deleted);
    assert_eq!(v.get_snapshot_record(rp3.id).unwrap().deleted_at, 2_000_015);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn restore_point_creation_failure_rolls_back_demotion_and_cleans_blob_file() {
    let tv = open_fake("rp_rollback", 2_000_000);
    let v = &tv.vault;
    let rp1 = rp(v, &raw(21));
    assert_eq!(v.list_restore_points(SID, FILE).unwrap().len(), 1);

    // Inject a failure at the exact moment the new RP row is inserted (after the
    // old RP has been demoted inside the same transaction).
    v.conn
        .execute_batch(
            "CREATE TRIGGER fail_rp_insert BEFORE INSERT ON snapshots
             WHEN NEW.category = 'pre_restore'
             BEGIN SELECT RAISE(ABORT, 'injected rp failure'); END;",
        )
        .unwrap();
    let blob_files_before = dir_names(&v.blobs_dir()).len();
    let blobs_before: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();

    let err = v
        .create_restore_point(SID, FILE, &raw(22), &SaveMetadata::default())
        .unwrap_err();
    assert!(err.to_string().contains("injected rp failure"), "{err}");

    // Old restore point is still the single active one and was not demoted.
    let active = v.list_restore_points(SID, FILE).unwrap();
    assert_eq!(
        active.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![rp1.id]
    );
    let old = v.get_snapshot_record(rp1.id).unwrap();
    assert!(!old.deleted);
    assert_eq!(old.deleted_at, 0);
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    // The blob row/file created for the failed attempt was rolled back/cleaned.
    let blobs_after: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs_after, blobs_before);
    assert_eq!(dir_names(&v.blobs_dir()).len(), blob_files_before);

    // Removing the trigger lets the next restore point succeed and demote rp1.
    v.conn
        .execute_batch("DROP TRIGGER fail_rp_insert;")
        .unwrap();
    tv.clock.advance(1);
    let rp2 = rp(v, &raw(22));
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    assert!(v.get_snapshot_record(rp1.id).unwrap().deleted);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn undelete_rescue_and_promote_semantics() {
    let tv = open_fake("undelete_rescue_promote", 2_000_000);
    let v = &tv.vault;

    // --- normal snapshot: soft delete -> undelete ---
    let m = snap(v, &raw(1));
    tv.clock.advance(3);
    v.soft_delete_snapshot(m.id).unwrap();
    assert_eq!(v.get_snapshot_record(m.id).unwrap().deleted_at, 2_000_003);
    // Second delete of an already-deleted row is a conflict, not silently OK.
    assert!(matches!(
        v.soft_delete_snapshot(m.id),
        Err(StorageError::Conflict(_))
    ));
    v.undelete_snapshot(m.id).unwrap();
    let m2 = v.get_snapshot_record(m.id).unwrap();
    assert!(!m2.deleted);
    assert_eq!(m2.deleted_at, 0);
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 1);
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    assert!(matches!(
        v.undelete_snapshot(9_999),
        Err(StorageError::NotFound(_))
    ));

    // --- restore point: delete -> promote (slot empty) ---
    let rp1 = rp(v, &raw(10));
    v.soft_delete_snapshot(rp1.id).unwrap();
    assert!(v.list_restore_points(SID, FILE).unwrap().is_empty());
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp1.id]
    );
    // A deleted RP cannot be undeleted directly as a normal snapshot.
    assert!(matches!(
        v.undelete_snapshot(rp1.id),
        Err(StorageError::Conflict(_))
    ));
    v.promote_deleted_restore_point(rp1.id).unwrap();
    let p = v.get_snapshot_record(rp1.id).unwrap();
    assert!(!p.deleted);
    assert_eq!(p.deleted_at, 0);
    assert_eq!(p.category, "pre_restore");
    assert_eq!(v.list_restore_points(SID, FILE).unwrap().len(), 1);

    // --- delete rp1, create rp2 (active), then promote rp1 must fail ---
    tv.clock.advance(5);
    v.soft_delete_snapshot(rp1.id).unwrap();
    let rp2 = rp(v, &raw(11));
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    assert!(matches!(
        v.promote_deleted_restore_point(rp1.id),
        Err(StorageError::Conflict(_))
    ));
    // Failed promote leaves rp2 active and rp1 deleted.
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    assert!(v.get_snapshot_record(rp1.id).unwrap().deleted);

    // --- rescue the old RP as a normal manual snapshot (seq 0) ---
    v.rescue_deleted_restore_point_as_manual(rp1.id).unwrap();
    let rescued = v.get_snapshot_record(rp1.id).unwrap();
    assert_eq!(rescued.category, "manual");
    assert!(!rescued.deleted);
    assert_eq!(rescued.deleted_at, 0);
    assert_eq!(rescued.seq_num, 0);
    assert!(!rescued.title.is_empty(), "title preserved");
    // Active RP slot is untouched; rescued row appears in the normal list.
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    let normal: Vec<i64> = v
        .list_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    assert!(
        normal.contains(&rp1.id) && normal.contains(&m.id),
        "{normal:?}"
    );

    // Wrong-category calls are rejected.
    assert!(matches!(
        v.rescue_deleted_restore_point_as_manual(m.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        v.promote_deleted_restore_point(m.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        v.promote_deleted_restore_point(rp1.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        v.rescue_deleted_restore_point_as_manual(rp2.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        v.rescue_deleted_restore_point_as_manual(9_999),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.promote_deleted_restore_point(9_999),
        Err(StorageError::NotFound(_))
    ));

    // Rescued manual row can be deleted/undeleted like any normal snapshot.
    v.soft_delete_snapshot(rp1.id).unwrap();
    v.undelete_snapshot(rp1.id).unwrap();
    assert!(!v.get_snapshot_record(rp1.id).unwrap().deleted);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Notes / titles / stars
// ---------------------------------------------------------------------------

#[test]
fn note_validation_trim_chars_and_title_independence() {
    let tv = open_fake("notes", 1_700_000_000);
    let v = &tv.vault;
    let s = snap(v, &raw(1));
    assert_eq!(s.title, "T");

    // Trim then store; title is never overwritten by a note.
    v.set_note(s.id, "  我的备注  ").unwrap();
    let r = v.get_snapshot_record(s.id).unwrap();
    assert_eq!(r.note, "我的备注");
    assert_eq!(r.title, "T");

    // 40 Unicode scalar values are allowed even when the UTF-8 byte length is > 40.
    let forty = "字".repeat(40);
    assert!(forty.len() > 40);
    v.set_note(s.id, &forty).unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, forty);

    // Surrounding whitespace is trimmed BEFORE counting.
    let padded = format!("  {}  ", "a".repeat(40));
    v.set_note(s.id, &padded).unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "a".repeat(40));

    // 41 chars is rejected and leaves the old note untouched.
    let too_long = "字".repeat(41);
    assert!(matches!(
        v.set_note(s.id, &too_long),
        Err(StorageError::InvalidInput(_))
    ));
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "a".repeat(40));

    // Unicode scalar counting also applies to non-BMP emoji (one scalar each).
    let emoji40 = "😀".repeat(40);
    v.set_note(s.id, &emoji40).unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, emoji40);
    assert!(matches!(
        v.set_note(s.id, &"😀".repeat(41)),
        Err(StorageError::InvalidInput(_))
    ));
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, emoji40);

    // Empty / whitespace-only clears the note.
    v.set_note(s.id, "   ").unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "");
    v.set_note(s.id, "").unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "");

    // Rename (legacy title API) does not touch the note and vice versa.
    v.set_note(s.id, "保留").unwrap();
    v.rename_snapshot(s.id, "  新标题 ").unwrap();
    let r = v.get_snapshot_record(s.id).unwrap();
    assert_eq!(r.title, "新标题");
    assert_eq!(r.note, "保留");
    // Empty title is a legacy no-op.
    v.rename_snapshot(s.id, "   ").unwrap();
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "新标题");

    // Deleted rows reject note changes.
    v.soft_delete_snapshot(s.id).unwrap();
    assert!(matches!(
        v.set_note(s.id, "不能改"),
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "保留");
    assert!(matches!(
        v.set_note(9_999, "x"),
        Err(StorageError::NotFound(_))
    ));
    // G16 decision: star/rename keep their legacy behaviour on deleted rows
    // (only notes are rejected); the row stays deleted and the note unchanged.
    assert!(v.toggle_star(s.id).unwrap());
    v.rename_snapshot(s.id, "已删改名").unwrap();
    let d = v.get_snapshot_record(s.id).unwrap();
    assert!(d.starred && d.deleted);
    assert_eq!(d.title, "已删改名");
    assert_eq!(d.note, "保留");

    // Note is reflected in the freshly refreshed primary backup.
    let backup = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
    let (note, deleted): (String, i64) = backup
        .query_row(
            "SELECT note, deleted FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(note, "保留");
    assert_eq!(deleted, 1);
    drop(backup);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Settings / ui_state
// ---------------------------------------------------------------------------

#[test]
fn settings_defaults_and_legacy_json_compat() {
    // New-install defaults (D5/D8).
    let d = AppSettings::default();
    assert!(d.auto_backup_enabled);
    assert_eq!(d.interval_minutes, 10);
    assert_eq!(d.max_keep, 30);
    assert_eq!(d.close_behavior, "ask");
    assert!(!d.auto_start);
    assert_eq!(d.hotkey_save, "F8");
    assert_eq!(d.hotkey_star_save, "Shift+F8");
    assert_eq!(d.hotkey_restore, "F9");
    assert_eq!(d.hotkey_toggle_window, "Alt+E");
    assert_eq!(d.game_launch_path, "");
    let json = serde_json::to_string(&d).unwrap();
    assert!(!json.contains("soundEnabled"), "removed audio field must not serialize: {json}");
    assert!(json.contains("\"hotkeySave\":\"F8\""), "{json}");

    let tv = open_fake("settings", 1_700_000_000);
    let v = &tv.vault;
    assert_eq!(
        serde_json::to_value(v.get_settings().unwrap()).unwrap(),
        serde_json::to_value(&d).unwrap()
    );

    // Old JSON: saved hotkeys / close behaviour / autostart / launch path must be
    // preserved; removed legacy `soundEnabled` field is ignored without error.
    let legacy = r#"{
        "autoBackupEnabled": false,
        "intervalMinutes": 25,
        "maxKeep": 50,
        "closeBehavior": "tray",
        "autoStart": true,
        "hotkeySave": "F6",
        "hotkeyStarSave": "Shift+F6",
        "hotkeyRestore": "F10",
        "hotkeyToggleWindow": "Alt+Q",
        "gameLaunchPath": "D:\\game.bat",
        "soundEnabled": true
    }"#;
    v.conn
        .execute(
            "INSERT INTO settings(key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![legacy],
        )
        .unwrap();
    let loaded = v.get_settings().unwrap();
    assert!(!loaded.auto_backup_enabled);
    assert_eq!(loaded.interval_minutes, 25);
    assert_eq!(loaded.max_keep, 50);
    assert_eq!(loaded.close_behavior, "tray");
    assert!(loaded.auto_start);
    assert_eq!(loaded.hotkey_save, "F6");
    assert_eq!(loaded.hotkey_star_save, "Shift+F6");
    assert_eq!(loaded.hotkey_restore, "F10");
    assert_eq!(loaded.hotkey_toggle_window, "Alt+Q");
    assert_eq!(loaded.game_launch_path, r"D:\game.bat");

    // Very old JSON missing the hotkey fields: only the missing ones get the new
    // defaults; previously stored values (even legacy F5) are never overwritten.
    let older = r#"{
        "autoBackupEnabled": true,
        "intervalMinutes": 5,
        "maxKeep": 10,
        "closeBehavior": "exit",
        "hotkeySave": "F5",
        "hotkeyStarSave": "Shift+F5"
    }"#;
    v.conn
        .execute(
            "UPDATE settings SET value = ?1 WHERE key = 'app_settings'",
            params![older],
        )
        .unwrap();
    let loaded2 = v.get_settings().unwrap();
    assert_eq!(
        loaded2.hotkey_save, "F5",
        "stored legacy hotkey must not be overwritten"
    );
    assert_eq!(loaded2.hotkey_star_save, "Shift+F5");
    assert_eq!(loaded2.hotkey_restore, "F9", "missing field -> new default");
    assert_eq!(loaded2.hotkey_toggle_window, "Alt+E");
    assert_eq!(loaded2.close_behavior, "exit");
    assert!(!loaded2.auto_start, "missing field -> default false");
    assert_eq!(loaded2.game_launch_path, "");

    // Minimal legacy JSON containing removed `soundEnabled: false`: loads cleanly
    // and fills missing fields with defaults.
    v.conn
        .execute(
            "UPDATE settings SET value = ?1 WHERE key = 'app_settings'",
            params![r#"{"autoBackupEnabled":false,"soundEnabled":false}"#],
        )
        .unwrap();
    let loaded3 = v.get_settings().unwrap();
    assert!(!loaded3.auto_backup_enabled);
    assert_eq!(loaded3.interval_minutes, 10);
    assert_eq!(loaded3.max_keep, 30);
    assert_eq!(loaded3.hotkey_save, "F8");
    assert_eq!(loaded3.hotkey_restore, "F9");
    assert_eq!(loaded3.close_behavior, "ask");

    // Round-trip new settings across reopen.
    let mut custom = AppSettings::default();
    custom.auto_start = true;
    custom.hotkey_save = "F7".into();
    v.save_settings(&custom).unwrap();
    drop(tv.vault);
    let clock = tv.clock.clone();
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(clock)).unwrap();
    let loaded4 = v2.get_settings().unwrap();
    assert!(loaded4.auto_start);
    assert_eq!(loaded4.hotkey_save, "F7");
    assert_eq!(loaded4.hotkey_restore, "F9");
    drop(v2);
    cleanup_dir(&tv.root);
}

#[test]
fn ui_state_roundtrip_is_separate_from_settings() {
    let tv = open_fake("ui_state", 1_700_000_000);
    let v = &tv.vault;

    assert_eq!(v.get_ui_state("last_profile").unwrap(), None);
    v.set_ui_state("last_profile", "76561198330954970/ER0000.sl2")
        .unwrap();
    v.set_ui_state("theme", "dark").unwrap();
    v.set_ui_state("last_profile", "76561198000000001/ER0000.sl2")
        .unwrap();
    assert_eq!(
        v.get_ui_state("last_profile").unwrap().as_deref(),
        Some("76561198000000001/ER0000.sl2")
    );
    assert_eq!(v.get_ui_state("theme").unwrap().as_deref(), Some("dark"));
    // UI state never leaks into AppSettings.
    let settings_json = serde_json::to_string(&v.get_settings().unwrap()).unwrap();
    assert!(!settings_json.contains("last_profile"));
    assert!(!settings_json.contains("theme"));
    v.delete_ui_state("theme").unwrap();
    assert_eq!(v.get_ui_state("theme").unwrap(), None);

    drop(tv.vault);
    let clock = tv.clock.clone();
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(clock)).unwrap();
    assert_eq!(
        v2.get_ui_state("last_profile").unwrap().as_deref(),
        Some("76561198000000001/ER0000.sl2")
    );
    assert_eq!(v2.get_ui_state("theme").unwrap(), None);
    drop(v2);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// 30-day retention boundary (fake clock)
// ---------------------------------------------------------------------------

#[test]
fn retention_boundary_30_days_with_fake_clock() {
    let t0 = 1_800_000_000i64;
    let tv = open_fake("retention", t0);
    let v = &tv.vault;

    let a = snap(v, &raw(1));
    let b = snap(v, &raw(2));
    // An independent keyframe on another profile whose blob is unshared, to
    // prove an unreferenced blob is really GC'd at the boundary.
    let u = v
        .create_snapshot(
            SID,
            "U.sl2",
            "T",
            "manual",
            false,
            &raw(9),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    // Shared blob: two snapshots with identical content.
    let c1 = snap(v, &raw(3));
    let c2 = snap(v, &raw(3));

    // Delete a at T0; b at T0+1; c1 at T0.
    v.soft_delete_snapshot(a.id).unwrap();
    v.soft_delete_snapshot(c1.id).unwrap();
    v.soft_delete_snapshot(u.id).unwrap();
    // Clock rollback (T0 - 1) must never make anything eligible for cleanup.
    tv.clock.set(t0 - 1);
    assert!(
        v.cleanup_expired_deleted().unwrap().purged_ids.is_empty(),
        "clock rollback must only delay cleanup"
    );
    assert!(v.read_tombstones().unwrap().is_empty());
    tv.clock.set(t0);
    tv.clock.set(t0 + 1);
    v.soft_delete_snapshot(b.id).unwrap();

    // T0 + 30d - 1s: nothing is eligible yet (29d23:59:59 still kept).
    tv.clock.set(t0 + RETENTION_SECS - 1);
    let out = v.cleanup_expired_deleted().unwrap();
    assert!(
        out.purged_ids.is_empty(),
        "nothing may be purged 1s early: {out:?}"
    );
    assert_eq!(v.list_deleted_snapshots(SID, FILE).unwrap().len(), 3);
    assert_eq!(v.list_deleted_snapshots(SID, "U.sl2").unwrap().len(), 1);
    assert!(v.read_tombstones().unwrap().is_empty());

    // Exact boundary T0 + 30d: rows with deleted_at <= T0 are purged (a, c1);
    // b (deleted_at = T0+1) stays.
    tv.clock.set(t0 + RETENTION_SECS);
    let out = v.cleanup_expired_deleted().unwrap();
    let mut purged = out.purged_ids.clone();
    purged.sort_unstable();
    let mut expected = vec![a.id, c1.id, u.id];
    expected.sort_unstable();
    assert_eq!(
        purged, expected,
        "exact 30d boundary purges only deleted_at <= T0"
    );
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.undelete_snapshot(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.get_snapshot_record(u.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.get_snapshot_record(b.id).unwrap().deleted);
    assert!(v.get_snapshot_record(b.id).unwrap().deleted_at == t0 + 1);

    // Tombstones were written (fsynced) with reason "expire".
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 3);
    assert!(toms
        .iter()
        .all(|t| t.reason == PURGE_REASON_EXPIRED && t.ts == t0 + RETENTION_SECS));
    let ta = toms.iter().find(|t| t.id == a.id).unwrap();
    assert_eq!(ta.raw_hash, a.raw_hash);
    assert_eq!(ta.deleted_at, Some(t0));
    // Raw on-disk format is one JSON object per line with snake_case fields.
    let raw_ledger = fs::read_to_string(v.tombstone_path()).unwrap();
    assert_eq!(raw_ledger.lines().count(), 3);
    assert!(raw_ledger.contains("\"raw_hash\""), "{raw_ledger}");
    assert!(raw_ledger.contains("\"reason\":\"expire\""), "{raw_ledger}");

    // Shared blob for c1/c2 must survive because c2 still references it.
    let c_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![c2.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(v.blobs_dir().join(format!("{c_blob}.zst")).is_file());
    let (_, _, c2_bytes) = v.read_snapshot_bytes(c2.id).unwrap();
    assert_eq!(c2_bytes, raw(3));
    // u's unshared blob is gone from row + disk.
    let u_blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
            params![u.raw_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(u_blob_rows, 0, "unreferenced blob row must be GC'd");
    // a's keyframe blob is still the delta base of b, so it stays for now.
    let a_blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
            params![a.raw_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        a_blob_rows, 1,
        "keyframe base referenced by b's delta must stay"
    );

    // Both backup generations exclude the purged rows, still contain b.
    assert!(!backup_exists(&tv.root, a.id) && !backup_exists(&tv.root, c1.id));
    assert!(!backup_prev_exists(&tv.root, a.id) && !backup_prev_exists(&tv.root, c1.id));
    assert!(backup_exists(&tv.root, b.id) && backup_prev_exists(&tv.root, b.id));

    // Delete c2 too at T0+30d; 30 days after that the shared blob is finally freed.
    v.soft_delete_snapshot(c2.id).unwrap();
    tv.clock.set(t0 + 2 * RETENTION_SECS);
    let out2 = v.cleanup_expired_deleted().unwrap();
    let mut purged2 = out2.purged_ids.clone();
    purged2.sort_unstable();
    let mut expected2 = vec![b.id, c2.id];
    expected2.sort_unstable();
    assert_eq!(purged2, expected2);
    let blobs_left: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs_left, 0, "all blobs unreferenced after last purge");
    assert!(dir_names(&v.blobs_dir()).is_empty());
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());

    // Cleanup with nothing due is a no-op and does not touch the ledger.
    let tom_count = v.read_tombstones().unwrap().len();
    let out3 = v.cleanup_expired_deleted().unwrap();
    assert!(out3.purged_ids.is_empty());
    assert_eq!(v.read_tombstones().unwrap().len(), tom_count);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn active_restore_point_is_never_auto_cleaned_but_deleted_one_expires() {
    let t0 = 1_810_000_000i64;
    let tv = open_fake("rp_retention", t0);
    let v = &tv.vault;
    let r = rp(v, &raw(7));

    // Far beyond 30 days: an active pinned restore point is never auto-cleaned.
    tv.clock.set(t0 + 100 * 86_400);
    let out = v.cleanup_expired_deleted().unwrap();
    assert!(out.purged_ids.is_empty());
    let active = v.list_restore_points(SID, FILE).unwrap();
    assert_eq!(active.iter().map(|x| x.id).collect::<Vec<_>>(), vec![r.id]);

    // Once user-deleted, it is an ordinary deleted row with a fresh 30-day window.
    v.soft_delete_snapshot(r.id).unwrap();
    tv.clock.advance(RETENTION_SECS - 1);
    assert!(v.cleanup_expired_deleted().unwrap().purged_ids.is_empty());
    tv.clock.advance(1);
    let out = v.cleanup_expired_deleted().unwrap();
    assert_eq!(out.purged_ids, vec![r.id]);
    assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == r.id));

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn disk_usage_includes_recycle_bin_rows_until_purged() {
    let tv = open_fake("disk_usage", 2_010_000_000);
    let v = &tv.vault;
    let raw_bytes = raw(9);
    let mut jpeg = vec![0x41u8; 20_000];
    jpeg[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let s = v
        .create_snapshot(
            SID,
            FILE,
            "带图",
            "manual",
            false,
            &raw_bytes,
            &SaveMetadata::default(),
            Some(&jpeg),
            false,
        )
        .unwrap()
        .unwrap();

    // Checkpoint so the WAL file doesn't mask the deltas we're measuring.
    v.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let before = v.total_disk_usage();
    assert!(
        before >= 20_000,
        "thumbnail bytes must be counted: {before}"
    );

    // Recycle-bin rows still occupy real disk space: usage must not drop yet.
    v.soft_delete_snapshot(s.id).unwrap();
    v.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let after_delete = v.total_disk_usage();
    assert!(
        after_delete + 1_000 >= before,
        "recycle-bin rows must still be counted: {before} -> {after_delete}"
    );
    assert!(after_delete >= 20_000);

    // Purging frees the thumbnail + blob bytes.
    v.purge_snapshot_permanently(s.id).unwrap();
    v.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let after_purge = v.total_disk_usage();
    assert!(
        after_purge + 15_000 <= after_delete,
        "purge must free the reported usage: {after_delete} -> {after_purge}"
    );
    assert!(
        !v.thumbs_dir().join(format!("{}.jpg", s.id)).exists(),
        "purge must remove the thumbnail file"
    );

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Automatic pruning (hard delete, never enters recycle bin)
// ---------------------------------------------------------------------------

#[test]
fn auto_prune_hard_deletes_without_recycle_bin() {
    let tv = open_fake("prune", 100_000);
    let v = &tv.vault;
    let t = |tv: &Tv, secs: i64| tv.clock.set(100_000 + secs);

    t(&tv, 10);
    let manual = snap_as(v, &raw(200), "manual", "手动", false);
    t(&tv, 11);
    let a1 = snap_as(v, &raw(1), "auto", "auto1", false);
    t(&tv, 12);
    let a2 = snap_as(v, &raw(2), "auto", "auto2", false);
    t(&tv, 13);
    let a3 = snap_as(v, &raw(3), "auto", "auto3", false);
    t(&tv, 14);
    let starred = snap_as(v, &raw(4), "auto", "starred-auto", true);
    t(&tv, 15);
    let l1 = snap_as(v, &raw(5), "launch", "launch", false);
    t(&tv, 16);
    let e1 = snap_as(v, &raw(6), "exit", "exit", false);
    t(&tv, 17);
    let r = rp(v, &raw(8));
    t(&tv, 18);
    let d1 = snap_as(v, &raw(9), "auto", "deleted-auto", false);
    v.soft_delete_snapshot(d1.id).unwrap();

    // create_snapshot never prunes automatically, even after many auto rows.
    assert_eq!(
        v.list_snapshots(SID, FILE).unwrap().len(),
        7,
        "manual + 3 auto + starred auto + launch + exit (rp excluded, d1 deleted)"
    );

    // Candidates (active, unstarred, auto/launch/exit), newest first:
    // e1(16), l1(15), a3(13), a2(12), a1(11). Keep 2 -> e1, l1; remove a3,a2,a1.
    let out = v.prune_auto_snapshots(SID, FILE, 2).unwrap();
    assert_eq!(out.removed_ids, vec![a3.id, a2.id, a1.id]);
    assert_eq!(out.kept, 2);
    assert!(
        out.warning.is_none(),
        "no post-commit failures expected: {:?}",
        out.warning
    );

    // Removed rows are physically gone and never entered the recycle bin.
    for id in [a1.id, a2.id, a3.id] {
        assert!(matches!(
            v.get_snapshot_record(id),
            Err(StorageError::NotFound(_))
        ));
    }
    let deleted = v.list_deleted_snapshots(SID, FILE).unwrap();
    assert_eq!(
        deleted.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![d1.id],
        "prune must not create recycle-bin rows"
    );
    let active_ids: Vec<i64> = v
        .list_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .map(|x| x.id)
        .collect();
    for kept in [manual.id, starred.id, l1.id, e1.id] {
        assert!(
            active_ids.contains(&kept),
            "kept {kept} missing from {active_ids:?}"
        );
    }
    assert_eq!(active_ids.len(), 4);
    // Restore point untouched.
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        vec![r.id]
    );

    // Tombstones record prune; both backup generations exclude removed rows.
    let toms: Vec<PurgeTombstone> = v
        .read_tombstones()
        .unwrap()
        .into_iter()
        .filter(|t| t.reason == PURGE_REASON_PRUNE)
        .collect();
    assert_eq!(toms.len(), 3);
    let mut tom_ids: Vec<i64> = toms.iter().map(|t| t.id).collect();
    tom_ids.sort_unstable();
    assert_eq!(tom_ids, vec![a1.id, a2.id, a3.id]);
    for id in [a1.id, a2.id, a3.id] {
        assert!(!backup_exists(&tv.root, id) && !backup_prev_exists(&tv.root, id));
    }
    for id in [manual.id, starred.id, l1.id, e1.id, r.id, d1.id] {
        assert!(
            backup_exists(&tv.root, id),
            "kept row {id} missing from .bak"
        );
        assert!(
            backup_prev_exists(&tv.root, id),
            "kept row {id} missing from .bak.1"
        );
    }
    // Unshared blobs of removed rows were GC'd.
    let a3_blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
            params![a3.raw_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a3_blob_rows, 0);

    // max_keep above the candidate count is a no-op; max_keep 0 removes all
    // remaining candidates (e1, l1) without touching manual/starred/deleted/RP.
    let noop = v.prune_auto_snapshots(SID, FILE, 10).unwrap();
    assert!(noop.removed_ids.is_empty());
    assert_eq!(noop.kept, 2);
    let all = v.prune_auto_snapshots(SID, FILE, 0).unwrap();
    assert_eq!(all.removed_ids, vec![e1.id, l1.id]);
    assert_eq!(all.kept, 0);
    let survivors: Vec<i64> = v
        .list_all_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .map(|x| x.id)
        .collect();
    for kept in [manual.id, starred.id, r.id, d1.id] {
        assert!(
            survivors.contains(&kept),
            "survivor {kept} missing: {survivors:?}"
        );
    }
    assert!(matches!(
        v.get_snapshot_record(e1.id),
        Err(StorageError::NotFound(_))
    ));

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Permanent delete + tombstones + stale backups
// ---------------------------------------------------------------------------

#[test]
fn purge_snapshot_permanently_requires_deleted_and_blocks_resurrection_from_stale_backups() {
    let tv = open_fake("purge", 1_900_000_000);
    let v = &tv.vault;
    let keep = snap(v, &raw(1));
    let del = snap(v, &raw(2));
    tv.clock.advance(7);
    v.soft_delete_snapshot(del.id).unwrap();

    // Capture a stale catalogue image that still contains the deleted row: this
    // simulates a crash window / old backup containing the purged row.
    let stale_path = tv.root.join("stale_capture.db");
    v.conn
        .execute(
            "VACUUM INTO ?1",
            params![stale_path.to_string_lossy().to_string()],
        )
        .unwrap();
    {
        let stale = Connection::open(&stale_path).unwrap();
        let n: i64 = stale
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![del.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    // Active rows cannot be purged.
    assert!(matches!(
        v.purge_snapshot_permanently(keep.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        v.purge_snapshot_permanently(9_999),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.read_tombstones().unwrap().is_empty());

    // Purge the deleted row.
    tv.clock.advance(5);
    let out = v.purge_snapshot_permanently(del.id).unwrap();
    assert_eq!(out.purged_ids, vec![del.id]);
    assert!(out.warning.is_none(), "{:?}", out.warning);
    assert!(matches!(
        v.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.purge_snapshot_permanently(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());

    // Tombstone written before deletion (one line, reason purge, raw_hash match).
    let toms = v.read_tombstones().unwrap();
    assert_eq!(toms.len(), 1);
    assert_eq!(toms[0].id, del.id);
    assert_eq!(toms[0].raw_hash, del.raw_hash);
    assert_eq!(toms[0].reason, PURGE_REASON_USER);
    assert_eq!(toms[0].ts, 1_900_000_012);
    assert_eq!(toms[0].deleted_at, Some(1_900_000_007));

    // Both backup generations no longer contain the row, but keep the survivor.
    assert!(!backup_exists(&tv.root, del.id));
    assert!(!backup_prev_exists(&tv.root, del.id));
    assert!(backup_exists(&tv.root, keep.id));
    assert!(backup_prev_exists(&tv.root, keep.id));
    // Unshared blob was GC'd; the keep blob remains.
    let del_blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
            params![del.raw_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(del_blob_rows, 0);

    // Creating further snapshots rotates the backups; the purged row stays gone
    // from both generations after rotation.
    let keep2 = snap(v, &raw(9));
    assert!(backup_exists(&tv.root, keep2.id));
    assert!(!backup_exists(&tv.root, del.id) && !backup_prev_exists(&tv.root, del.id));
    assert!(backup_exists(&tv.root, keep.id) && backup_prev_exists(&tv.root, keep.id));

    // --- Now force the stale backups back in place and corrupt the live index ---
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);
    // Drop stale_capture.db's WAL if any (VACUUM INTO image is standalone).
    fs::copy(&stale_path, root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&stale_path, root.join(INDEX_BACKUP_PREV)).unwrap();
    // Sanity: the stale backup images contain the purged row.
    assert!(backup_exists(&root, del.id) && backup_prev_exists(&root, del.id));
    fs::write(root.join("index.db"), b"corrupt live index").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (recovered, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(
        warning.contains(INDEX_BACKUP),
        "should recover from the (stale) backup first: {warning}"
    );
    assert!(
        warning.contains("tombstone"),
        "recovery should report tombstone filtering: {warning}"
    );
    assert!(
        matches!(
            recovered.get_snapshot_record(del.id),
            Err(StorageError::NotFound(_))
        ),
        "tombstone must prevent the purged row from being resurrected by a stale backup"
    );
    assert!(recovered.get_snapshot_record(keep.id).is_ok());
    // Both generations are rewritten from the filtered image: neither contains del.
    assert!(!backup_exists(&root, del.id) && !backup_prev_exists(&root, del.id));
    assert!(backup_exists(&root, keep.id) && backup_prev_exists(&root, keep.id));
    // A later normal reopen stays clean too.
    drop(recovered);
    let clock2 = FakeClock::new(1_900_000_100);
    let v2 = Vault::open_with_clock(&root, Arc::new(clock2)).unwrap();
    assert!(matches!(
        v2.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v2.read_tombstones().unwrap().iter().any(|t| t.id == del.id));
    drop(v2);
    cleanup_dir(&root);
}

#[test]
fn purge_of_shared_blob_keeps_the_other_snapshot_and_new_identical_content_survives_tombstone() {
    let tv = open_fake("purge_shared", 1_910_000_000);
    let v = &tv.vault;
    let s1 = snap(v, &raw(42));
    let s2 = snap(v, &raw(42)); // identical content -> same blob
    let shared_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s1.id],
            |r| r.get(0),
        )
        .unwrap();

    v.soft_delete_snapshot(s1.id).unwrap();
    let out = v.purge_snapshot_permanently(s1.id).unwrap();
    assert_eq!(out.purged_ids, vec![s1.id]);
    // Shared blob must survive because s2 references it.
    assert!(v.blobs_dir().join(format!("{shared_blob}.zst")).is_file());
    let (_, _, bytes) = v.read_snapshot_bytes(s2.id).unwrap();
    assert_eq!(bytes, raw(42));
    let tom_hashes: Vec<String> = v
        .read_tombstones()
        .unwrap()
        .into_iter()
        .map(|t| t.raw_hash)
        .collect();
    assert_eq!(tom_hashes, vec![s1.raw_hash.clone()]);

    // A new snapshot with the same content (new id) must NOT be filtered by the
    // tombstone whose raw_hash matches: filtering matches id + raw_hash.
    let s3 = snap(v, &raw(42));
    assert_ne!(s3.id, s1.id);
    drop(tv.vault);
    let clock = tv.clock.clone();
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(clock)).unwrap();
    assert!(v2.get_snapshot_record(s2.id).is_ok());
    assert!(
        v2.get_snapshot_record(s3.id).is_ok(),
        "new same-content snapshot must survive tombstone re-apply"
    );
    let (_, _, bytes3) = v2.read_snapshot_bytes(s3.id).unwrap();
    assert_eq!(bytes3, raw(42));
    drop(v2);
    cleanup_dir(&tv.root);
}

#[test]
fn purge_aborts_without_deleting_when_tombstone_cannot_be_written() {
    let tv = open_fake("purge_tombstone_fail", 1_920_000_000);
    let v = &tv.vault;
    let s = snap(v, &raw(1));
    v.soft_delete_snapshot(s.id).unwrap();
    // Make the ledger path unwritable by placing a directory there.
    fs::create_dir_all(v.tombstone_path()).unwrap();
    let err = v.purge_snapshot_permanently(s.id).unwrap_err();
    assert!(!err.to_string().is_empty());
    // The row must still exist (deleted) and its blob must still be present.
    let row = v.get_snapshot_record(s.id).unwrap();
    assert!(row.deleted);
    let blob_id: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(v.blobs_dir().join(format!("{blob_id}.zst")).is_file());

    // Removing the directory lets the purge complete normally.
    fs::remove_dir_all(v.tombstone_path()).unwrap();
    let out = v.purge_snapshot_permanently(s.id).unwrap();
    assert_eq!(out.purged_ids, vec![s.id]);
    assert!(matches!(
        v.get_snapshot_record(s.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v.read_tombstones().unwrap().len(), 1);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn tombstone_is_applied_before_gc_on_open_even_without_prior_row_delete() {
    let tv = open_fake("tombstone_crash_window", 1_930_000_000);
    let v = &tv.vault;
    let s1 = snap(v, &raw(1));
    // Simulate the crash window "tombstone fsynced, row not yet deleted":
    // append a tombstone for a row that is still active, then reopen.
    v.append_tombstones(&[PurgeTombstone {
        id: s1.id,
        raw_hash: s1.raw_hash.clone(),
        ts: 1_930_000_000,
        reason: PURGE_REASON_USER.to_string(),
        deleted_at: Some(1_930_000_000),
    }])
    .unwrap();
    drop(tv.vault);

    let clock = FakeClock::new(1_930_000_010);
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(clock)).unwrap();
    assert!(matches!(
        v2.get_snapshot_record(s1.id),
        Err(StorageError::NotFound(_))
    ));
    let warnings = v2.take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("tombstone")),
        "applying a tombstone on open should be reported: {warnings:?}"
    );
    assert!(!backup_exists(&tv.root, s1.id) && !backup_prev_exists(&tv.root, s1.id));
    assert!(v2.list_known_profiles().unwrap().is_empty());
    // Garbage blobs from the purged row are collected.
    let blobs_left: i64 = v2
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs_left, 0);
    // A fresh snapshot with identical bytes/content (new id) is unaffected.
    let s2 = snap(&v2, &raw(1));
    drop(v2);
    let clock2 = FakeClock::new(1_930_000_020);
    let v3 = Vault::open_with_clock(&tv.root, Arc::new(clock2)).unwrap();
    assert!(v3.get_snapshot_record(s2.id).is_ok());
    assert!(matches!(
        v3.get_snapshot_record(s1.id),
        Err(StorageError::NotFound(_))
    ));
    drop(v3);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Index backup coverage of metadata mutations
// ---------------------------------------------------------------------------

#[test]
fn index_backup_covers_star_note_delete_undelete_rescue_promote_and_restore_points() {
    let tv = open_fake("backup_metadata", 1_940_000_000);
    let v = &tv.vault;
    let s = snap(v, &raw(1));

    let backup_row = |v: &Vault, id: i64| -> (i64, i64, i64, String, String) {
        let backup = Connection::open(v.root().join(INDEX_BACKUP)).unwrap();
        backup
            .query_row(
                "SELECT starred, deleted, deleted_at, note, category FROM snapshots WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap()
    };

    // star
    assert!(v.toggle_star(s.id).unwrap());
    assert_eq!(backup_row(v, s.id).0, 1);
    assert!(!v.toggle_star(s.id).unwrap());
    assert_eq!(backup_row(v, s.id).0, 0);

    // note
    v.set_note(s.id, "备注").unwrap();
    assert_eq!(backup_row(v, s.id).3, "备注");

    // delete / undelete
    tv.clock.advance(5);
    v.soft_delete_snapshot(s.id).unwrap();
    let b = backup_row(v, s.id);
    assert_eq!((b.1, b.2), (1, 1_940_000_005));
    v.undelete_snapshot(s.id).unwrap();
    let b = backup_row(v, s.id);
    assert_eq!((b.1, b.2), (0, 0));

    // restore point creation
    tv.clock.advance(5);
    let r1 = rp(v, &raw(10));
    let b = backup_row(v, r1.id);
    assert_eq!(b.4, "pre_restore");
    assert_eq!(b.1, 0);
    // restore point delete -> backup reflects deleted; promote -> active again
    v.soft_delete_snapshot(r1.id).unwrap();
    assert_eq!(backup_row(v, r1.id).1, 1);
    v.promote_deleted_restore_point(r1.id).unwrap();
    assert_eq!(backup_row(v, r1.id).1, 0);
    // second RP demotes first in backup too
    let r2 = rp(v, &raw(11));
    assert_eq!(backup_row(v, r1.id).1, 1);
    assert_eq!(backup_row(v, r2.id).1, 0);
    // rescue old RP as manual
    v.rescue_deleted_restore_point_as_manual(r1.id).unwrap();
    let b = backup_row(v, r1.id);
    assert_eq!(b.1, 0);
    assert_eq!(b.4, "manual");
    // both generations end up reflecting the latest committed state after the
    // next rotation
    assert_eq!(backup_row(v, r1.id).4, "manual");
    assert!(backup_prev_exists(&tv.root, r2.id) || backup_exists(&tv.root, r2.id));
    // .bak.1 must at least hold a valid snapshot image
    let prev = Connection::open(tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    let prev_count: i64 = prev
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert!(
        prev_count >= 2,
        "prev generation should be a valid image, got {prev_count} rows"
    );
    drop(prev);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Keyframe / delta / GC safety
// ---------------------------------------------------------------------------

#[test]
fn keyframe_delta_roundtrip_tamper_detection_and_keyframe_deletion_safety() {
    let tv = open_fake("keyframe_delta", 1_950_000_000);
    let v = &tv.vault;

    // Incompressible-ish 256 KiB base + two small mutations -> deltas.
    let mut base = vec![0u8; 256 * 1024];
    let mut x: u32 = 0x1234_5678;
    for b in base.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    let mut d1 = base.clone();
    for i in 0..64 {
        d1[1000 + i * 97] ^= 0xA5;
    }
    let mut d2 = base.clone();
    for i in 0..64 {
        d2[50_000 + i * 131] ^= 0x5A;
    }

    let s1 = snap(v, &base);
    tv.clock.advance(1);
    let s2 = snap_as(v, &d1, "auto", "delta1", false);
    tv.clock.advance(1);
    let s3 = snap_as(v, &d2, "auto", "delta2", false);

    // s2/s3 are deltas pointing at s1's keyframe blob.
    let blob_of = |v: &Vault, id: i64| -> (String, i64, Option<String>) {
        v.conn
            .query_row(
                "SELECT b.blob_id, b.is_keyframe, b.base_blob_id
                 FROM snapshots s JOIN blobs b ON s.blob_id = b.blob_id WHERE s.id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    };
    let (kf_blob, kf_kind, kf_base) = blob_of(v, s1.id);
    assert_eq!(kf_kind, 1);
    assert!(kf_base.is_none());
    let (_, d1_kind, d1_base) = blob_of(v, s2.id);
    let (_, d2_kind, d2_base) = blob_of(v, s3.id);
    assert_eq!(d1_kind, 0);
    assert_eq!(d2_kind, 0);
    assert_eq!(d1_base.as_deref(), Some(kf_blob.as_str()));
    assert_eq!(d2_base.as_deref(), Some(kf_blob.as_str()));
    assert!(s2.stored_size < s1.stored_size);
    assert!(s3.stored_size < s1.stored_size);

    // Exact roundtrip + BLAKE3 for all three.
    assert_eq!(v.read_snapshot_bytes(s1.id).unwrap().2, base);
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, d1);
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, d2);

    // BLAKE3 tamper detection: a mismatching stored hash is an IntegrityMismatch.
    v.conn
        .execute(
            "UPDATE snapshots SET raw_hash = 'deadbeef' WHERE id = ?1",
            params![s2.id],
        )
        .unwrap();
    match v.read_snapshot_bytes(s2.id) {
        Err(StorageError::IntegrityMismatch { expected, .. }) => assert_eq!(expected, "deadbeef"),
        other => panic!("expected IntegrityMismatch, got {other:?}"),
    }
    v.conn
        .execute(
            "UPDATE snapshots SET raw_hash = ?1 WHERE id = ?2",
            params![s2.raw_hash, s2.id],
        )
        .unwrap();
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, d1);

    // Delete (soft) + purge the keyframe snapshot. Its blob is still the base of
    // the surviving deltas, so it must NOT be GC'd and both deltas must restore.
    v.soft_delete_snapshot(s1.id).unwrap();
    let out = v.purge_snapshot_permanently(s1.id).unwrap();
    assert_eq!(out.purged_ids, vec![s1.id]);
    assert!(
        v.blobs_dir().join(format!("{kf_blob}.zst")).is_file(),
        "keyframe base blob must be kept while deltas reference it"
    );
    let kf_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![kf_blob],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kf_rows, 1);
    assert_eq!(v.read_snapshot_bytes(s2.id).unwrap().2, d1);
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, d2);
    assert!(!backup_exists(&tv.root, s1.id) && !backup_prev_exists(&tv.root, s1.id));

    // Purge one delta: only its own blob goes; base + other delta remain.
    let d1_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s2.id],
            |r| r.get(0),
        )
        .unwrap();
    v.soft_delete_snapshot(s2.id).unwrap();
    v.purge_snapshot_permanently(s2.id).unwrap();
    assert!(!v.blobs_dir().join(format!("{d1_blob}.zst")).exists());
    assert!(v.blobs_dir().join(format!("{kf_blob}.zst")).is_file());
    assert_eq!(v.read_snapshot_bytes(s3.id).unwrap().2, d2);

    // Purge the last delta: loop GC removes the delta blob and then the base.
    v.soft_delete_snapshot(s3.id).unwrap();
    v.purge_snapshot_permanently(s3.id).unwrap();
    let blobs_left: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        blobs_left, 0,
        "all blobs should be collected after last reference"
    );
    assert!(
        dir_names(&v.blobs_dir()).is_empty(),
        "{:?}",
        dir_names(&v.blobs_dir())
    );
    assert!(matches!(
        v.read_snapshot_bytes(s3.id),
        Err(StorageError::NotFound(_))
    ));

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn snapshot_creation_failure_cleans_up_files_and_rolls_back_counter() {
    let tv = open_fake("snapshot_tx_fail", 1_960_000_000);
    let v = &tv.vault;
    v.conn
        .execute_batch(
            "CREATE TRIGGER fail_snapshot_insert BEFORE INSERT ON snapshots
             WHEN NEW.title = 'FAIL'
             BEGIN SELECT RAISE(ABORT, 'injected snapshot failure'); END;",
        )
        .unwrap();
    let err = v
        .create_snapshot(
            SID,
            FILE,
            "FAIL",
            "manual",
            false,
            &raw(1),
            &SaveMetadata::default(),
            Some(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 1, 2, 3]),
            false,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("injected snapshot failure"),
        "{err}"
    );
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    assert!(
        dir_names(&v.blobs_dir()).is_empty(),
        "blob file must be cleaned: {:?}",
        dir_names(&v.blobs_dir())
    );
    assert!(
        dir_names(&v.thumbs_dir()).is_empty(),
        "thumb file must not remain"
    );
    let blobs: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs, 0);
    let counters: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM profile_counters", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        counters, 0,
        "counter increment must roll back with the transaction"
    );

    v.conn
        .execute_batch("DROP TRIGGER fail_snapshot_insert;")
        .unwrap();
    let s = snap(v, &raw(1));
    assert_eq!(
        s.seq_num, 1,
        "failed attempt must not consume a sequence number"
    );
    assert!(v.list_snapshots(SID, FILE).unwrap().len() == 1);

    // create_snapshot rejects the restore-point category outright.
    let err = v
        .create_snapshot(
            SID,
            FILE,
            "rp",
            "pre_restore",
            false,
            &raw(2),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap_err();
    assert!(matches!(err, StorageError::InvalidInput(_)), "{err:?}");
    assert_eq!(v.list_restore_points(SID, FILE).unwrap().len(), 0);
    assert_eq!(v.list_all_snapshots(SID, FILE).unwrap().len(), 1);

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Missing blobs / orphan cleanup / lock handling
// ---------------------------------------------------------------------------

#[test]
fn healthy_open_keeps_missing_blob_row_but_read_reports_blob_missing() {
    let tv = open_fake("missing_blob", 1_970_000_000);
    let v = &tv.vault;
    let s = snap(v, &raw(1));
    let blob_id: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| r.get(0),
        )
        .unwrap();
    drop(tv.vault);
    fs::remove_file(tv.root.join("blobs").join(format!("{blob_id}.zst"))).unwrap();

    // A healthy (non-recovery) open must not silently drop the catalogue row.
    let clock = FakeClock::new(1_970_000_000);
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(clock)).unwrap();
    assert!(v2.get_snapshot_record(s.id).is_ok());
    match v2.read_snapshot_bytes(s.id) {
        Err(StorageError::BlobMissing {
            snapshot_id,
            blob_id: missing,
        }) => {
            assert_eq!(snapshot_id, s.id);
            assert_eq!(missing, blob_id);
        }
        other => panic!("expected BlobMissing, got {other:?}"),
    }
    // The row stays in the backup as well (nothing was rewritten/deleted).
    assert!(backup_exists(&tv.root, s.id));
    drop(v2);
    cleanup_dir(&tv.root);
}

#[test]
fn startup_cleans_orphan_temp_and_unreferenced_files_but_keeps_referenced_ones() {
    let tv = open_fake("orphan_cleanup", 1_980_000_000);
    let v = &tv.vault;
    let s = snap(v, &raw(1));
    let blob_id: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| r.get(0),
        )
        .unwrap();
    let referenced_blob = v.blobs_dir().join(format!("{blob_id}.zst"));
    let referenced_thumb = v.thumbs_dir().join(format!("{}.jpg", s.id));
    // Create an explicit thumbnail-bearing snapshot too.
    let s_thumb = v
        .create_snapshot(
            SID,
            FILE,
            "带图",
            "manual",
            false,
            &raw(2),
            &SaveMetadata::default(),
            Some(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4]),
            false,
        )
        .unwrap()
        .unwrap();
    let referenced_thumb2 = v.thumbs_dir().join(format!("{}.jpg", s_thumb.id));
    assert!(referenced_thumb2.is_file());
    let _ = &referenced_thumb;
    drop(tv.vault);

    // Plant orphans/temp files in every startup-scanned place.
    let root = &tv.root;
    fs::write(root.join("blobs").join("orphan_no_row.zst"), b"x").unwrap();
    fs::write(root.join("blobs").join("abc.zst.gvtmp.99.1"), b"x").unwrap();
    fs::write(root.join("thumbs").join("999.jpg"), b"x").unwrap();
    fs::write(root.join("thumbs").join("1.jpg.gvtmp.99.2"), b"x").unwrap();
    fs::write(root.join("index.db.bak.tmp"), b"x").unwrap();
    fs::write(root.join("blob.sl2.gvtmp.99.3"), b"x").unwrap();

    let clock = FakeClock::new(1_980_000_000);
    let v2 = Vault::open_with_clock(root, Arc::new(clock)).unwrap();
    // Referenced files survive.
    assert!(referenced_blob.is_file());
    assert!(referenced_thumb2.is_file());
    let kept_blob_files: Vec<String> = dir_names(&v2.blobs_dir());
    assert!(
        kept_blob_files
            .iter()
            .all(|n| !n.contains("gvtmp") && n != "orphan_no_row.zst"),
        "{kept_blob_files:?}"
    );
    assert!(
        !dir_names(&v2.thumbs_dir())
            .iter()
            .any(|n| n == "999.jpg" || n.contains("gvtmp")),
        "{:?}",
        dir_names(&v2.thumbs_dir())
    );
    assert!(!root.join("index.db.bak.tmp").exists());
    assert!(!root.join("blob.sl2.gvtmp.99.3").exists());
    assert!(!dir_names(&v2.blobs_dir())
        .iter()
        .any(|n| n.contains("gvtmp")));
    assert!(!dir_names(root).iter().any(|n| n.contains(".gvtmp")));

    // The catalogue is intact after cleanup.
    assert_eq!(v2.list_snapshots(SID, FILE).unwrap().len(), 2);
    drop(v2);
    cleanup_dir(root);
}

#[test]
fn locked_index_is_not_treated_as_corrupt_by_open_recovering() {
    let tv = open_fake("locked_index", 1_990_000_000);
    let s = snap(&tv.vault, &raw(1));
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    // Hold a write transaction on a second connection (WAL: readers still read,
    // but our `BEGIN IMMEDIATE` migration check must wait then return BUSY).
    let blocker = Connection::open(root.join("index.db")).unwrap();
    blocker.busy_timeout(Duration::from_millis(100)).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
    blocker
        .execute(
            "INSERT INTO ui_state(key, value) VALUES ('lock_probe', '1')",
            [],
        )
        .unwrap();

    let err = match Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())) {
        Ok(_) => panic!("a locked index must not be reported as recovered"),
        Err(e) => e,
    };
    assert!(
        !err.is_corruption(),
        "BUSY/LOCKED must not be classified as corruption: {err:?}"
    );
    // Healthy index was neither renamed nor quarantined; no corrupt markers.
    assert!(root.join("index.db").exists());
    assert!(!dir_names(&root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    assert!(!dir_names(&root).iter().any(|n| n.contains(".unusable-")));

    // Release the lock: the same vault opens normally with data intact.
    blocker.execute_batch("ROLLBACK;").unwrap();
    drop(blocker);
    let (v, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(FakeClock::new(1_990_000_000))).unwrap();
    assert!(
        warning.is_none(),
        "healthy locked-then-released index needs no recovery warning: {warning:?}"
    );
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "T");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(1));
    drop(v);
    cleanup_dir(&root);
}

#[test]
fn recovery_from_a_legacy_backup_runs_migration_and_normalizes_restore_points() {
    let root = temp_root("recovery_legacy_backup");
    build_legacy_vault(&root);
    // The old app's .bak is a pre-B1 legacy image; make it the only backup, then
    // corrupt the live index.
    fs::copy(root.join("index.db"), root.join(INDEX_BACKUP)).unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));
    fs::write(root.join("index.db"), b"not a sqlite database").unwrap();

    let t0 = T_LEGACY + 10_000;
    let clock = FakeClock::new(t0);
    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains(INDEX_BACKUP), "{warning}");
    assert!(
        root.join(format!("index.db.corrupt-{t0}")).exists(),
        "quarantine filename must use the injected clock timestamp"
    );
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(
        v.upgrade_ts().unwrap(),
        Some(t0),
        "migration on a recovered legacy backup anchors at the recovery clock T0"
    );

    // Multi-active restore point repair happens during recovery as well.
    assert_eq!(legacy_active_ids(&v, FILE), vec![4]);
    assert_eq!(legacy_active_ids(&v, "TIE.sl2"), vec![6]);
    assert_eq!(legacy_active_ids(&v, "CASE.sl2"), vec![8]);
    for loser in [3i64, 5, 7] {
        let r = v.get_snapshot_record(loser).unwrap();
        assert!(r.deleted, "loser {loser} demoted during recovery migration");
        assert_eq!(r.deleted_at, t0);
    }
    // Old deleted rows are anchored at max(old, T0); here T0 is later than the
    // old timestamps, so both become T0.
    assert_eq!(v.get_snapshot_record(2).unwrap().deleted_at, t0);
    assert_eq!(v.get_snapshot_record(9).unwrap().deleted_at, t0);
    // All ten legacy rows kept (fake blob rows/files exist).
    assert_eq!(v.list_all_snapshots(SID, FILE).unwrap().len(), 6);
    // Both backup generations were rewritten from the migrated recovered image:
    // winners active, losers deleted (never two active RPs in a backup).
    // Losers still exist as deleted rows in the backups; the winner is the only
    // *active* restore point for each group in both generations.
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(root.join(name)).unwrap();
        let active: Vec<i64> = bak
            .prepare(
                "SELECT id FROM snapshots WHERE category = 'pre_restore' AND deleted = 0 ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .filter_map(|x| x.ok())
            .collect();
        assert_eq!(active, vec![4, 6, 8], "active restore points in {name}");
        let del: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id IN (3,5,7) AND deleted = 1 AND deleted_at = ?1",
                params![t0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(del, 3, "demoted restore points anchored at T0 in {name}");
    }
    {
        let bak = Connection::open(root.join(INDEX_BACKUP)).unwrap();
        let active_rps: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active_rps, 3, "one active RP for each legacy group");
        let uv: i64 = bak
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, SCHEMA_VERSION);
    }

    // T0-anchored deleted rows get a full 30-day window from the recovery T0.
    clock.set(t0 + RETENTION_SECS - 1);
    assert!(v.cleanup_expired_deleted().unwrap().purged_ids.is_empty());
    clock.set(t0 + RETENTION_SECS);
    let mut purged = v.cleanup_expired_deleted().unwrap().purged_ids;
    purged.sort_unstable();
    assert_eq!(
        purged,
        vec![2, 3, 5, 7, 9],
        "rows anchored at T0 expire exactly at T0 + 30d; active RPs stay"
    );
    assert_eq!(legacy_active_ids(&v, FILE), vec![4]);
    assert_eq!(legacy_active_ids(&v, "TIE.sl2"), vec![6]);
    assert_eq!(legacy_active_ids(&v, "CASE.sl2"), vec![8]);

    drop(v);
    cleanup_dir(&root);
}

#[test]
fn recovery_from_backup_drops_rows_whose_blob_is_missing_and_reports_it() {
    let tv = open_fake("recovery_missing_blob", 2_020_000_000);
    let keep = snap(&tv.vault, &raw(1));
    let lost = snap(&tv.vault, &raw(2));
    let lost_blob: String = tv
        .vault
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![lost.id],
            |r| r.get(0),
        )
        .unwrap();
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    // The blob disappears (disk damage); the backup still holds both rows, and
    // the live index is corrupt so recovery takes the backup.
    fs::remove_file(root.join("blobs").join(format!("{lost_blob}.zst"))).unwrap();
    fs::write(root.join("index.db"), b"not a database").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains(INDEX_BACKUP), "{warning}");
    assert!(
        warning.contains(&format!("#{}", lost.id)) && warning.contains("缺失"),
        "missing-blob row drop must be reported in the recovery warning: {warning}"
    );
    assert!(v.get_snapshot_record(keep.id).is_ok());
    assert!(matches!(
        v.get_snapshot_record(lost.id),
        Err(StorageError::NotFound(_))
    ));
    // Rewritten backups exclude the unusable row too.
    assert!(!backup_exists(&root, lost.id) && !backup_prev_exists(&root, lost.id));
    assert!(backup_exists(&root, keep.id) && backup_prev_exists(&root, keep.id));
    let (_, _, bytes) = v.read_snapshot_bytes(keep.id).unwrap();
    assert_eq!(bytes, raw(1));

    drop(v);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Audit gap coverage: G1 force RP, G2 normalize, G3 migration rollback
// ---------------------------------------------------------------------------

#[test]
fn g1_create_restore_point_is_forced_even_with_identical_content_and_reuses_blob() {
    let tv = open_fake("rp_force_same", 2_050_000_000);
    let v = &tv.vault;
    let x = raw(77);

    // Normal snapshot first; the restore point then has the *same* bytes as the
    // latest snapshot. It must still be created (force), never skipped.
    let manual = snap(v, &x);
    let rp1 = rp(v, &x);
    assert_ne!(rp1.id, manual.id);
    assert_eq!(rp1.category, "pre_restore");
    assert_eq!(rp1.title, RESTORE_POINT_TITLE);
    assert_eq!(rp1.seq_num, 0);
    assert_eq!(rp1.raw_hash, manual.raw_hash);
    assert_eq!(v.list_restore_points(SID, FILE).unwrap().len(), 1);
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 1);

    // Same content again: forced second RP, old RP demoted, normal snapshot untouched.
    tv.clock.advance(1);
    let rp2 = rp(v, &x);
    assert_ne!(rp2.id, rp1.id);
    assert_eq!(rp2.raw_hash, rp1.raw_hash);
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id]
    );
    assert!(v.get_snapshot_record(rp1.id).unwrap().deleted);
    assert_eq!(
        v.get_snapshot_record(rp1.id).unwrap().deleted_at,
        2_050_000_001
    );
    assert!(
        !v.get_snapshot_record(manual.id).unwrap().deleted,
        "normal snapshot with identical content must not be touched"
    );
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 1);
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp1.id]
    );
    // Content-addressed blob reuse: identify identical content with ONE blob row.
    let blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE raw_hash = ?1",
            params![rp2.raw_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        blob_rows, 1,
        "identical content must reuse the existing blob"
    );
    // All three rows still read back the exact bytes.
    for id in [manual.id, rp1.id, rp2.id] {
        assert_eq!(v.read_snapshot_bytes(id).unwrap().2, x);
    }

    // `skip_if_unchanged` on a normal save still dedups against the latest
    // non-RP snapshot; a mandatory save (skip=false) is still allowed.
    assert!(v
        .create_snapshot(
            SID,
            FILE,
            "dup",
            "auto",
            false,
            &x,
            &SaveMetadata::default(),
            None,
            true
        )
        .unwrap()
        .is_none());
    let manual2 = snap(v, &x);
    assert_eq!(v.list_snapshots(SID, FILE).unwrap().len(), 2);
    assert!(v
        .list_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .any(|r| r.id == manual2.id));
    assert_eq!(v.list_restore_points(SID, FILE).unwrap().len(), 1);
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id],
        "creating normal snapshots must never touch/deny the active restore point"
    );

    // ST-RP-07: latest-hash dedupe ignores deleted rows and restore points.
    v.soft_delete_snapshot(manual.id).unwrap();
    v.soft_delete_snapshot(manual2.id).unwrap();
    assert_eq!(
        v.latest_hash(SID, FILE).unwrap(),
        None,
        "deleted rows and active restore points are not latest snapshots"
    );
    let after_del = v
        .create_snapshot(
            SID,
            FILE,
            "after-del",
            "auto",
            false,
            &x,
            &SaveMetadata::default(),
            None,
            true,
        )
        .unwrap()
        .expect("identical content must NOT be skipped once all normal snapshots are deleted");
    assert_eq!(after_del.seq_num, 3);
    assert!(
        v.create_snapshot(
            SID,
            FILE,
            "dup",
            "auto",
            false,
            &x,
            &SaveMetadata::default(),
            None,
            true,
        )
        .unwrap()
        .is_none(),
        "an active normal snapshot with the same content restores dedupe"
    );
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp2.id],
        "restore point still untouched after auto-save dedupe checks"
    );

    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn g2_normalize_vault_and_reopen_repair_duplicate_active_restore_points() {
    let tv = open_fake("normalize", 2_060_000_000);
    let v = &tv.vault;
    let rp1 = rp(v, &raw(1)); // created_at T0
    let blob_id: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![rp1.id],
            |r| r.get(0),
        )
        .unwrap();

    let insert_active = |v: &Vault, created_at: i64| -> i64 {
        v.conn
            .execute(
                "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
                    raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
                 VALUES (0, ?1, ?2, 'dup', 'pre_restore', 0, ?3, 1, 1, 'hdup', ?4, 0, 0, '')",
                params![SID, FILE, created_at, blob_id],
            )
            .unwrap();
        v.conn.last_insert_rowid()
    };

    // Simulate a damaged/legacy catalogue that lost the unique index and has
    // three active restore points: one older, one same-time-but-higher-id.
    v.conn
        .execute_batch("DROP INDEX idx_snapshots_unique_active_restore_point;")
        .unwrap();
    let older = insert_active(v, 2_060_000_000 - 50);
    let tie_winner = insert_active(v, 2_060_000_000);
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![tie_winner],
        "query tie-break: created_at DESC, id DESC"
    );

    tv.clock.advance(100);
    let demoted = v.normalize_vault().unwrap();
    assert_eq!(demoted, vec![rp1.id, older]);
    assert_eq!(
        v.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![tie_winner]
    );
    assert!(!v.get_snapshot_record(tie_winner).unwrap().deleted);
    assert_eq!(v.get_snapshot_record(tie_winner).unwrap().deleted_at, 0);
    for loser in [rp1.id, older] {
        let r = v.get_snapshot_record(loser).unwrap();
        assert!(r.deleted, "loser {loser} must be demoted");
        assert_eq!(r.deleted_at, 2_060_000_100);
    }
    // Both generations now reflect the normalized state (normalize refreshes).
    let bak = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
    let active_in_bak: i64 = bak
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_in_bak, 1);
    drop(bak);

    // `ensure_unique_active_restore_point` on an already-normalized profile is a no-op.
    assert!(v
        .ensure_unique_active_restore_point(SID, FILE)
        .unwrap()
        .is_empty());

    // Second damage round: drop the index, add a newer active RP, then reopen
    // through `open_recovering` (healthy DB). The open path must repair the
    // duplicates and recreate the unique index.
    v.conn
        .execute_batch("DROP INDEX idx_snapshots_unique_active_restore_point;")
        .unwrap();
    tv.clock.advance(50);
    let newer = insert_active(v, 2_060_000_050);
    let clock = tv.clock.clone();
    let root = tv.root.clone();
    drop(tv.vault);
    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())).unwrap();
    assert!(
        warning.is_none(),
        "a healthy open that only normalizes needs no recovery warning: {warning:?}"
    );
    assert_eq!(
        v2.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![newer],
        "newest active RP survives reopen"
    );
    let idx_count: i64 = v2
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            params![UNIQUE_RP_INDEX],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(idx_count, 1, "unique index must be recreated on reopen");
    // Old tie winner was demoted by the reopen normalization.
    assert!(v2.get_snapshot_record(tie_winner).unwrap().deleted);
    // Backups were refreshed after the repair and contain one active RP.
    let bak2 = Connection::open(root.join(INDEX_BACKUP)).unwrap();
    let active_in_bak2: i64 = bak2
        .query_row(
            "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_in_bak2, 1);
    drop(bak2);

    drop(v2);
    cleanup_dir(&root);
}

#[test]
fn g3_failed_migration_transaction_rolls_back_and_leaves_original_db_untouched() {
    let root = temp_root("migration_rollback");
    build_legacy_vault(&root);
    // Inject a failure into the first migration UPDATE (RP demotion).
    {
        let conn = Connection::open(root.join("index.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_migration BEFORE UPDATE ON snapshots
             BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
        )
        .unwrap();
    }
    let clock = FakeClock::new(T_LEGACY);
    let err = match Vault::open_with_clock(&root, Arc::new(clock.clone())) {
        Ok(_) => panic!("migration should fail while the trigger aborts UPDATEs"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("injected migration failure"),
        "unexpected error: {err}"
    );

    // The original legacy DB must be untouched: old schema, no meta, user_version 0,
    // data not re-anchored / not demoted.
    {
        let conn = Connection::open(root.join("index.db")).unwrap();
        let uv: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, 0, "user_version must roll back");
        let cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(snapshots)").unwrap();
            stmt.query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .filter_map(|x| x.ok())
                .collect()
        };
        assert!(
            !cols.iter().any(|c| c == "note"),
            "ADD COLUMN must roll back: {cols:?}"
        );
        assert!(!cols.iter().any(|c| c == "location_name"), "{cols:?}");
        let meta_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(meta_exists, 0, "meta table creation must roll back");
        let active_rps: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            active_rps, 6,
            "legacy active RPs must not be demoted after rollback"
        );
        let deleted_at2: i64 = conn
            .query_row("SELECT deleted_at FROM snapshots WHERE id = 2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            deleted_at2, 0,
            "old deleted row must not be re-anchored after rollback"
        );
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 10);
        let idx_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![UNIQUE_RP_INDEX],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_count, 0, "unique index creation must roll back");
        // Redteam: a failed migration must not have switched the legacy DB to WAL.
        let jm: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_ne!(
            jm.to_ascii_lowercase(),
            "wal",
            "failed migration must leave the original journal_mode untouched, got {jm}"
        );
    }
    assert!(
        !root.join("index.db-wal").exists(),
        "failed migration must not leave a -wal sidecar behind"
    );
    // The best-effort pre-migration backup was written outside the transaction.
    let pre: Vec<String> = dir_names(&root)
        .into_iter()
        .filter(|n| n.starts_with("index.db.pre-migration-"))
        .collect();
    assert_eq!(pre.len(), 1, "pre-migration backup should exist: {pre:?}");
    {
        let old = Connection::open(root.join(&pre[0])).unwrap();
        let n: i64 = old
            .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 10);
    }

    // Remove the injected failure: the retry migrates successfully.
    {
        let conn = Connection::open(root.join("index.db")).unwrap();
        conn.execute_batch("DROP TRIGGER fail_migration;").unwrap();
    }
    let v = Vault::open_with_clock(&root, Arc::new(clock)).unwrap();
    assert_eq!(v.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(v.upgrade_ts().unwrap(), Some(T_LEGACY));
    assert_eq!(legacy_active_ids(&v, FILE), vec![4]);
    assert_eq!(v.get_snapshot_record(2).unwrap().deleted_at, T_LEGACY);
    assert_eq!(v.get_snapshot_record(1).unwrap().note, "");
    drop(v);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Audit gap coverage: G5 readonly warning failpoint, G7 GC failure,
// G8 readonly index permission error
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn g5_readonly_restore_failure_after_rename_is_success_with_warning() {
    let root = temp_root("atomic_readonly_warn");
    let dest = root.join("ER0000.sl2");
    atomic_write_preserving_readonly(&dest, b"old").unwrap();
    let mut perms = fs::metadata(&dest).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&dest, perms).unwrap();
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());

    __test_fail_next_readonly_restore();
    let report = atomic_write_preserving_readonly(&dest, b"new").unwrap();
    assert!(report.was_readonly);
    assert_eq!(report.bytes_written, 3);
    let warning = report
        .warning
        .clone()
        .expect("post-rename read-only restore failure must surface as a warning");
    assert!(
        warning.contains("只读属性未能恢复") && warning.contains("已成功写入"),
        "warning must say the write succeeded but read-only was not restored: {warning}"
    );
    assert!(report.has_warning());
    assert_eq!(
        fs::read(&dest).unwrap(),
        b"new",
        "rename already committed the bytes"
    );
    assert!(gvtmp_leftovers(&root).is_empty());

    // The failpoint is one-shot: the next read-only write reports no warning.
    let report2 = atomic_write_preserving_readonly(&dest, b"again").unwrap();
    assert!(report2.warning.is_none(), "{:?}", report2.warning);
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());
    assert_eq!(fs::read(&dest).unwrap(), b"again");
    cleanup_dir(&root);
}

#[cfg(windows)]
#[test]
fn g6_atomic_write_tmp_and_readonly_clear_failures_leave_target_untouched() {
    let root = temp_root("atomic_fail_stages");
    let dest = root.join("ER0000.sl2");
    atomic_write_preserving_readonly(&dest, b"old").unwrap();
    let mut perms = fs::metadata(&dest).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&dest, perms).unwrap();

    // (a) temp-file write failure: happens before touching dest or its attribute.
    __test_fail_next_tmp_write();
    let err = atomic_write_preserving_readonly(&dest, b"new").unwrap_err();
    assert!(
        matches!(err, StorageError::AtomicWriteFailed { .. }),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("目标文件字节未改动"), "{msg}");
    assert!(msg.contains("injected tmp write failure"), "{msg}");
    assert_eq!(fs::read(&dest).unwrap(), b"old");
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());
    assert!(gvtmp_leftovers(&root).is_empty());

    // (b) clearing the read-only attribute fails: dest bytes and attribute stay.
    __test_fail_next_clear_readonly();
    let err = atomic_write_preserving_readonly(&dest, b"new").unwrap_err();
    assert!(
        matches!(err, StorageError::AtomicWriteFailed { .. }),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("目标文件字节未改动"), "{msg}");
    assert!(msg.contains("只读属性保持不变"), "{msg}");
    assert_eq!(fs::read(&dest).unwrap(), b"old");
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());
    assert!(
        gvtmp_leftovers(&root).is_empty(),
        "tmp must be cleaned: {:?}",
        gvtmp_leftovers(&root)
    );

    // Hooks are one-shot; the next write succeeds normally.
    let report = atomic_write_preserving_readonly(&dest, b"new").unwrap();
    assert!(report.warning.is_none());
    assert_eq!(fs::read(&dest).unwrap(), b"new");
    assert!(fs::metadata(&dest).unwrap().permissions().readonly());
    cleanup_dir(&root);
}

#[test]
fn g7_purge_with_gc_failure_still_tombstones_and_never_resurrects() {
    let tv = open_fake("gc_failure", 2_030_000_000);
    let v = &tv.vault;
    let keep = snap(v, &raw(1));
    let del = snap(v, &raw(2));
    let del_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![del.id],
            |r| r.get(0),
        )
        .unwrap();
    let del_blob_path = v.blobs_dir().join(format!("{del_blob}.zst"));
    tv.clock.advance(5);
    v.soft_delete_snapshot(del.id).unwrap();
    // Capture a stale image containing the deleted row before the purge.
    let stale = tv.root.join("stale_gc.db");
    v.conn
        .execute(
            "VACUUM INTO ?1",
            params![stale.to_string_lossy().to_string()],
        )
        .unwrap();
    // Make GC's file removal fail: replace the blob file with a directory of the
    // same name (remove_file on a directory fails on Windows).
    fs::remove_file(&del_blob_path).unwrap();
    fs::create_dir_all(&del_blob_path).unwrap();
    fs::write(del_blob_path.join("blocker.txt"), b"x").unwrap();

    let out = v.purge_snapshot_permanently(del.id).unwrap();
    assert_eq!(out.purged_ids, vec![del.id]);
    let warning = out
        .warning
        .expect("GC failure must be reported as a non-fatal warning");
    assert!(
        warning.contains("GC") || warning.contains("无法删除无引用 blob"),
        "warning should mention GC failure: {warning}"
    );
    // The row is gone and tombstoned even though the blob file could not be removed.
    assert!(matches!(
        v.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == del.id));
    assert!(!backup_exists(&tv.root, del.id) && !backup_prev_exists(&tv.root, del.id));
    // The blob row was dropped from the DB; the stubborn file (directory) remains.
    let del_blob_rows: i64 = v
        .conn
        .query_row(
            "SELECT COUNT(*) FROM blobs WHERE blob_id = ?1",
            params![del_blob],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(del_blob_rows, 0);
    assert!(
        del_blob_path.is_dir(),
        "the unremovable path should still exist as injected"
    );
    // The vault warning log also records the GC failure.
    assert!(v
        .take_warnings()
        .iter()
        .any(|w| w.contains("GC") || w.contains("无法删除无引用 blob")));

    // Stale backup still contains the purged row; corrupt the live index and
    // recover: tombstone must filter the row even though GC failed earlier.
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);
    fs::copy(&stale, root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&stale, root.join(INDEX_BACKUP_PREV)).unwrap();
    assert!(backup_exists(&root, del.id));
    fs::write(root.join("index.db"), b"corrupt").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains("tombstone"), "{warning}");
    assert!(matches!(
        v2.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v2.get_snapshot_record(keep.id).is_ok());
    assert!(!backup_exists(&root, del.id) && !backup_prev_exists(&root, del.id));
    assert!(backup_exists(&root, keep.id) && backup_prev_exists(&root, keep.id));
    // A later normal open still does not resurrect the row.
    drop(v2);
    let v3 = Vault::open_with_clock(&root, Arc::new(FakeClock::new(2_030_000_100))).unwrap();
    assert!(matches!(
        v3.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v3.read_snapshot_bytes(keep.id).unwrap().2, raw(1));
    drop(v3);
    cleanup_dir(&root);
}

#[cfg(windows)]
#[test]
fn g8_readonly_index_file_is_reported_as_error_not_misquarantined() {
    let tv = open_fake("readonly_index", 2_040_000_000);
    let s = snap(&tv.vault, &raw(1));
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    let db = root.join("index.db");
    let mut perms = fs::metadata(&db).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&db, perms).unwrap();

    let result = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone()));
    let err = match result {
        Ok(_) => panic!("a read-only index must not be opened/recovered as healthy"),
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
    // The healthy-but-unwritable index was not renamed/quarantined, and the good
    // backups were not overwritten.
    assert!(db.exists());
    let names = dir_names(&root);
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("index.db.corrupt-") || n.contains(".unusable-")),
        "no quarantine files may be created: {names:?}"
    );
    assert!(root.join(INDEX_BACKUP).exists());
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().readonly(),
        true,
        "index attribute must not be silently changed"
    );

    // Clearing the attribute lets the same vault open normally with data intact.
    let mut perms = fs::metadata(&db).unwrap().permissions();
    perms.set_readonly(false);
    fs::set_permissions(&db, perms).unwrap();
    let (v, warning) =
        Vault::open_recovering_with_clock(&root, Arc::new(FakeClock::new(2_040_000_000))).unwrap();
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "T");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(1));
    drop(v);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Audit gap coverage: G9 notice consume, G10 stale .bak.1, G11 multi-steam T0
// ---------------------------------------------------------------------------

#[test]
fn g9_migration_notice_is_consumed_once_without_touching_settings() {
    let root = temp_root("notice_once");
    build_legacy_vault(&root);
    let clock = FakeClock::new(T_LEGACY);
    let v = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();
    assert!(
        v.pending_migration_notice().unwrap(),
        "legacy migration must leave a notice"
    );
    let settings_before = serde_json::to_value(v.get_settings().unwrap()).unwrap();

    v.acknowledge_migration_notice().unwrap();
    assert!(!v.pending_migration_notice().unwrap());
    assert_eq!(
        v.get_meta(META_MIGRATION_NOTICE_PENDING)
            .unwrap()
            .as_deref(),
        Some("0")
    );
    // Consuming the notice must not write/touch AppSettings.
    assert_eq!(
        serde_json::to_value(v.get_settings().unwrap()).unwrap(),
        settings_before
    );
    // The backup reflects the acknowledgement.
    {
        let bak = Connection::open(root.join(INDEX_BACKUP)).unwrap();
        let flag: Option<String> = bak
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![META_MIGRATION_NOTICE_PENDING],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(flag.as_deref(), Some("0"));
    }
    drop(v);
    // Reopen later: the consumed notice must not come back, and T0 does not move.
    clock.set(T_LEGACY + 3_600);
    let v2 = Vault::open_with_clock(&root, Arc::new(clock)).unwrap();
    assert!(!v2.pending_migration_notice().unwrap());
    assert_eq!(v2.upgrade_ts().unwrap(), Some(T_LEGACY));
    drop(v2);
    cleanup_dir(&root);
}

#[test]
fn g10_stale_previous_generation_backup_is_filtered_by_tombstone() {
    let tv = open_fake("stale_prev_gen", 2_100_000_000);
    let v = &tv.vault;
    let keep = snap(v, &raw(1));
    let del = snap(v, &raw(2));
    tv.clock.advance(3);
    v.soft_delete_snapshot(del.id).unwrap();
    // Stale image containing the deleted row.
    let stale = tv.root.join("stale_prev.db");
    v.conn
        .execute(
            "VACUUM INTO ?1",
            params![stale.to_string_lossy().to_string()],
        )
        .unwrap();
    v.purge_snapshot_permanently(del.id).unwrap();
    // Both gens are clean after the purge.
    assert!(!backup_exists(&tv.root, del.id) && !backup_prev_exists(&tv.root, del.id));
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    // Newest backup corrupt, previous generation stale (contains purged row), live
    // index corrupt -> recovery must fall back to .bak.1 and apply the tombstone.
    fs::write(root.join(INDEX_BACKUP), b"newest backup corrupt").unwrap();
    fs::copy(&stale, root.join(INDEX_BACKUP_PREV)).unwrap();
    assert!(
        backup_prev_exists(&root, del.id),
        "stale .bak.1 should contain del"
    );
    fs::write(root.join("index.db"), b"corrupt live").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(
        warning.contains(INDEX_BACKUP_PREV),
        "should recover from the previous generation: {warning}"
    );
    assert!(
        warning.contains("tombstone"),
        "stale previous-generation backup must be filtered by tombstone: {warning}"
    );
    assert!(matches!(
        v2.get_snapshot_record(del.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v2.get_snapshot_record(keep.id).is_ok());
    // Both generations are rewritten from the filtered image: no del in either.
    assert!(!backup_exists(&root, del.id));
    assert!(!backup_prev_exists(&root, del.id));
    assert!(backup_exists(&root, keep.id) && backup_prev_exists(&root, keep.id));
    // The tombstone ledger lives outside SQLite and survives recovery.
    assert!(root.join(TOMBSTONE_FILE).is_file());
    assert!(v2.read_tombstones().unwrap().iter().any(|t| t.id == del.id));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(root.join(name)).unwrap();
        let tomb_tables: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE lower(name) LIKE '%tombstone%' OR lower(name) LIKE '%purge%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            tomb_tables, 0,
            "tombstone ledger must not be part of {name}"
        );
        let schema_has_note: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('snapshots') WHERE name = 'note'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            schema_has_note, 1,
            "{name} should be a normal migrated schema"
        );
    }
    drop(v2);
    cleanup_dir(&root);
}

#[test]
fn g11_migration_anchors_old_deleted_before_t0_and_handles_multiple_steam_ids() {
    let root = temp_root("legacy_multi_steam");
    fs::create_dir_all(root.join("blobs")).unwrap();
    fs::create_dir_all(root.join("thumbs")).unwrap();
    {
        let conn = Connection::open(root.join("index.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE blobs (
                blob_id TEXT PRIMARY KEY, is_keyframe INTEGER NOT NULL,
                raw_size INTEGER NOT NULL, stored_size INTEGER NOT NULL,
                raw_hash TEXT NOT NULL, base_blob_id TEXT
            );
            CREATE TABLE snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                seq_num INTEGER NOT NULL DEFAULT 0,
                steam_id TEXT NOT NULL, filename TEXT NOT NULL, title TEXT NOT NULL,
                category TEXT NOT NULL, starred INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL, raw_size INTEGER NOT NULL,
                stored_size INTEGER NOT NULL, raw_hash TEXT NOT NULL,
                blob_id TEXT NOT NULL, char_name TEXT, char_level INTEGER,
                playtime_secs INTEGER, thumb_path TEXT,
                deleted INTEGER NOT NULL DEFAULT 0,
                deleted_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE profile_counters (
                steam_id TEXT NOT NULL, filename TEXT NOT NULL,
                last_seq INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (steam_id, filename)
            );",
        )
        .unwrap();
        // id, steam_id, filename, title, category, created_at, deleted, deleted_at
        let rows: Vec<(i64, &str, &str, &str, &str, i64, i64, i64)> = vec![
            (1, SID, FILE, "rp-a-old", "pre_restore", 100, 0, 0),
            (2, SID, FILE, "rp-a-new", "pre_restore", 200, 0, 0),
            (3, SID2, FILE, "rp-b-old", "pre_restore", 300, 0, 0),
            (4, SID2, "er0000.sl2", "rp-b-tie", "pre_restore", 300, 0, 0),
            // Old deleted row whose deleted_at is BEFORE T0: must be lifted to T0.
            (
                5,
                SID,
                FILE,
                "del-before-t0",
                "manual",
                90,
                1,
                T_LEGACY - 100,
            ),
            // Old deleted row whose deleted_at is AFTER T0: stays as it is.
            (
                6,
                SID,
                FILE,
                "del-after-t0",
                "manual",
                90,
                1,
                T_LEGACY + 500,
            ),
        ];
        for (id, sid, fname, title, cat, created, deleted, deleted_at) in rows {
            let blob_id = format!("b{id}");
            let raw_hash = format!("h{id}");
            conn.execute(
                "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
                 VALUES (?1, 1, 10, 10, ?2, NULL)",
                params![blob_id, raw_hash],
            )
            .unwrap();
            fs::write(root.join("blobs").join(format!("{blob_id}.zst")), b"dummy").unwrap();
            conn.execute(
                "INSERT INTO snapshots
                    (id, seq_num, steam_id, filename, title, category, starred, created_at,
                     raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at)
                 VALUES (?1, 0, ?2, ?3, ?4, ?5, 0, ?6, 10, 10, ?7, ?8, ?9, ?10)",
                params![
                    id, sid, fname, title, cat, created, raw_hash, blob_id, deleted, deleted_at
                ],
            )
            .unwrap();
        }
    }
    let clock = FakeClock::new(T_LEGACY);
    let v = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();

    // Per-steam-id convergence: SID keeps id2; SID2 keeps id4 (tie -> higher id).
    assert_eq!(active_ids_for(&v, SID, FILE), vec![2]);
    assert_eq!(active_ids_for(&v, SID2, "er0000.sl2"), vec![4]);
    assert_eq!(active_ids_for(&v, SID2, FILE), vec![4]);
    for loser in [1i64, 3] {
        let r = v.get_snapshot_record(loser).unwrap();
        assert!(r.deleted);
        assert_eq!(r.deleted_at, T_LEGACY);
    }
    assert!(!v.get_snapshot_record(2).unwrap().deleted);
    assert!(!v.get_snapshot_record(4).unwrap().deleted);
    // deleted_at = max(old, T0).
    assert_eq!(v.get_snapshot_record(5).unwrap().deleted_at, T_LEGACY);
    assert_eq!(v.get_snapshot_record(6).unwrap().deleted_at, T_LEGACY + 500);
    // Deleted ordering for SID: after-T0 first, then T0 rows by id DESC.
    assert_eq!(
        v.list_deleted_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![6, 5, 1]
    );
    // At T0+30d: T0-anchored rows expire; the after-T0 row still has 500s left.
    clock.set(T_LEGACY + RETENTION_SECS);
    let mut purged = v.cleanup_expired_deleted().unwrap().purged_ids;
    purged.sort_unstable();
    assert_eq!(purged, vec![1, 3, 5]);
    assert!(v.get_snapshot_record(6).unwrap().deleted);
    assert_eq!(active_ids_for(&v, SID, FILE), vec![2]);
    assert_eq!(active_ids_for(&v, SID2, "er0000.sl2"), vec![4]);
    assert_eq!(active_ids_for(&v, SID2, FILE), vec![4]);
    drop(v);
    cleanup_dir(&root);
}

// ---------------------------------------------------------------------------
// Audit gap coverage: G12 busy_timeout wait, G14 prune keyframe base,
// G15 duplicate RPs + missing blob on recovery
// ---------------------------------------------------------------------------

#[test]
fn g12_busy_timeout_waits_for_a_short_write_lock_then_succeeds() {
    let tv = open_fake("busy_wait", 2_080_000_000);
    let s = snap(&tv.vault, &raw(1));
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    let blocker = Connection::open(root.join("index.db")).unwrap();
    blocker.busy_timeout(Duration::from_millis(100)).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
    blocker
        .execute(
            "INSERT INTO ui_state(key, value) VALUES ('lock_probe', '1')",
            [],
        )
        .unwrap();
    // Hold the write lock for ~400ms, then release it from another thread.
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        let _ = blocker.execute_batch("ROLLBACK;");
    });
    let started = std::time::Instant::now();
    let v = Vault::open_with_clock(&root, Arc::new(clock)).unwrap();
    let elapsed = started.elapsed();
    handle.join().unwrap();
    assert!(
        elapsed >= Duration::from_millis(250),
        "open should have waited for the short lock (elapsed {elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_millis(BUSY_TIMEOUT_MS),
        "open should succeed well before busy_timeout expires (elapsed {elapsed:?})"
    );
    assert_eq!(v.get_snapshot_record(s.id).unwrap().title, "T");
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(1));
    drop(v);
    cleanup_dir(&root);
}

#[test]
fn g14_pruning_the_keyframe_snapshot_keeps_surviving_deltas_restorable() {
    let tv = open_fake("prune_keyframe", 2_090_000_000);
    let v = &tv.vault;
    let base = noisy(7, 256 * 1024);
    let mut d1 = base.clone();
    for i in 0..64 {
        d1[1000 + i * 97] ^= 0xA5;
    }
    let mut d2 = base.clone();
    for i in 0..64 {
        d2[50_000 + i * 131] ^= 0x5A;
    }
    let a1 = snap_as(v, &base, "auto", "auto-keyframe", false);
    tv.clock.advance(1);
    let a2 = snap_as(v, &d1, "auto", "auto-delta1", false);
    tv.clock.advance(1);
    let a3 = snap_as(v, &d2, "auto", "auto-delta2", false);

    let kind_of = |v: &Vault, id: i64| -> (i64, Option<String>) {
        v.conn
            .query_row(
                "SELECT b.is_keyframe, b.base_blob_id FROM snapshots s JOIN blobs b ON s.blob_id = b.blob_id WHERE s.id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    let (kf_kind, kf_base) = kind_of(v, a1.id);
    assert_eq!(kf_kind, 1);
    assert!(kf_base.is_none());
    assert_eq!(kind_of(v, a2.id).0, 0);
    assert_eq!(kind_of(v, a3.id).0, 0);
    let kf_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![a1.id],
            |r| r.get(0),
        )
        .unwrap();

    // max_keep = 2 keeps the newest two (both deltas) and prunes the oldest
    // snapshot, which happens to own the shared keyframe blob.
    let out = v.prune_auto_snapshots(SID, FILE, 2).unwrap();
    assert_eq!(out.removed_ids, vec![a1.id]);
    assert_eq!(out.kept, 2);
    assert!(matches!(
        v.get_snapshot_record(a1.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(
        v.blobs_dir().join(format!("{kf_blob}.zst")).is_file(),
        "pruned keyframe blob must survive while deltas reference it as base"
    );
    assert_eq!(v.read_snapshot_bytes(a2.id).unwrap().2, d1);
    assert_eq!(v.read_snapshot_bytes(a3.id).unwrap().2, d2);

    // max_keep = 1 prunes the older delta; the newest still restores.
    let out2 = v.prune_auto_snapshots(SID, FILE, 1).unwrap();
    assert_eq!(out2.removed_ids, vec![a2.id]);
    assert_eq!(v.read_snapshot_bytes(a3.id).unwrap().2, d2);

    // max_keep = 0 prunes the last delta: now the base keyframe is collected.
    let out3 = v.prune_auto_snapshots(SID, FILE, 0).unwrap();
    assert_eq!(out3.removed_ids, vec![a3.id]);
    let blobs_left: i64 = v
        .conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        blobs_left, 0,
        "base keyframe should be GC'd after the last delta is pruned"
    );
    assert!(dir_names(&v.blobs_dir()).is_empty());

    // After the old keyframe chain is gone, a new snapshot creates a fresh
    // keyframe and the following snapshot becomes a delta against it.
    let nb = noisy(11, 128 * 1024);
    let mut nd = nb.clone();
    for i in 0..32 {
        nd[100 + i * 61] ^= 0xFF;
    }
    let n1 = snap_as(v, &nb, "auto", "new-keyframe", false);
    tv.clock.advance(1);
    let n2 = snap_as(v, &nd, "auto", "new-delta", false);
    let n1_blob: String = v
        .conn
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![n1.id],
            |r| r.get(0),
        )
        .unwrap();
    let (n2_kind, n2_base) = kind_of(v, n2.id);
    assert_eq!(
        n2_kind, 0,
        "second snapshot should be a delta of the new keyframe"
    );
    assert_eq!(n2_base.as_deref(), Some(n1_blob.as_str()));
    assert_eq!(v.read_snapshot_bytes(n1.id).unwrap().2, nb);
    assert_eq!(v.read_snapshot_bytes(n2.id).unwrap().2, nd);
    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn g15_recovery_normalizes_duplicate_restore_points_and_drops_missing_blob_rows() {
    let tv = open_fake("recovery_combo", 2_070_000_000);
    let v = &tv.vault;
    let rp_old = rp(v, &raw(1));
    let raw_hash: String = v
        .conn
        .query_row(
            "SELECT raw_hash FROM snapshots WHERE id = ?1",
            params![rp_old.id],
            |r| r.get(0),
        )
        .unwrap();

    // Break the unique index and add a second (older) active RP with its own blob.
    // rp_old is newer, so normalization keeps rp_old and demotes the duplicate;
    // blob validation then drops the duplicate row entirely (its blob is missing).
    v.conn
        .execute_batch("DROP INDEX idx_snapshots_unique_active_restore_point;")
        .unwrap();
    v.conn
        .execute(
            "INSERT INTO blobs(blob_id, is_keyframe, raw_size, stored_size, raw_hash, base_blob_id)
             VALUES ('bdup', 1, 10, 10, 'hdup', NULL)",
            [],
        )
        .unwrap();
    fs::write(v.blobs_dir().join("bdup.zst"), b"not really zstd").unwrap();
    v.conn
        .execute(
            "INSERT INTO snapshots(seq_num, steam_id, filename, title, category, starred, created_at,
                raw_size, stored_size, raw_hash, blob_id, deleted, deleted_at, note)
             VALUES (0, ?1, ?2, 'dup', 'pre_restore', 0, ?3, 10, 10, 'hdup', 'bdup', 0, 0, '')",
            params![SID, FILE, 2_069_999_900],
        )
        .unwrap();
    let dup_id = v.conn.last_insert_rowid();
    // A normal snapshot created while the duplicate exists -> backup image now
    // contains rp_old, the duplicate active RP and this snapshot.
    let keep = snap(v, &raw(2));
    assert_eq!(raw_hash, rp_old.raw_hash);
    let root = tv.root.clone();
    let clock = tv.clock.clone();
    drop(tv.vault);

    // Damage the duplicate's blob and the live index; recover from .bak.
    fs::remove_file(root.join("blobs").join("bdup.zst")).unwrap();
    fs::write(root.join("index.db"), b"corrupt").unwrap();
    let _ = fs::remove_file(root.join("index.db-wal"));
    let _ = fs::remove_file(root.join("index.db-shm"));

    let (v2, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock)).unwrap();
    let warning = warning.expect("recovery warning expected");
    assert!(warning.contains(INDEX_BACKUP), "{warning}");
    assert!(
        warning.contains(&format!("#{dup_id}")) && warning.contains("缺失"),
        "missing-blob duplicate RP must be dropped with warning: {warning}"
    );
    // The missing-blob row is gone; normalization leaves exactly the older RP active.
    assert!(matches!(
        v2.get_snapshot_record(dup_id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        v2.list_restore_points(SID, FILE)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec![rp_old.id]
    );
    assert!(v2.get_snapshot_record(keep.id).is_ok());
    assert_eq!(v2.read_snapshot_bytes(keep.id).unwrap().2, raw(2));
    // Rewritten backups contain neither the dropped duplicate nor two active RPs.
    assert!(!backup_exists(&root, dup_id) && !backup_prev_exists(&root, dup_id));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let bak = Connection::open(root.join(name)).unwrap();
        let active: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE category = 'pre_restore' AND deleted = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active, 1, "exactly one active RP in {name}");
        let idx: i64 = bak
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![UNIQUE_RP_INDEX],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1, "unique RP index must exist in {name}");
    }
    drop(v2);
    cleanup_dir(&root);
}

#[test]
fn prune_same_timestamp_keeps_higher_ids_and_removes_newest_first() {
    let tv = open_fake("prune_tie", 2_110_000_000);
    let v = &tv.vault;
    // All four auto snapshots share created_at T0; tie-break is id DESC.
    let a1 = snap_as(v, &raw(1), "auto", "a1", false);
    let a2 = snap_as(v, &raw(2), "auto", "a2", false);
    let a3 = snap_as(v, &raw(3), "auto", "a3", false);
    let a4 = snap_as(v, &raw(4), "auto", "a4", false);
    assert_eq!(a1.created_at, a2.created_at);
    assert_eq!(a2.created_at, a3.created_at);
    assert_eq!(a3.created_at, a4.created_at);

    let out = v.prune_auto_snapshots(SID, FILE, 2).unwrap();
    assert_eq!(
        out.removed_ids,
        vec![a2.id, a1.id],
        "keep the two highest ids on a created_at tie; removed ids are newest-first"
    );
    assert_eq!(out.kept, 2);
    let active: Vec<i64> = v
        .list_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(active, vec![a4.id, a3.id]);
    for id in [a1.id, a2.id] {
        assert!(matches!(
            v.get_snapshot_record(id),
            Err(StorageError::NotFound(_))
        ));
    }
    assert!(v.list_deleted_snapshots(SID, FILE).unwrap().is_empty());
    let toms = v.read_tombstones().unwrap();
    let mut ids: Vec<i64> = toms
        .iter()
        .filter(|t| t.reason == PURGE_REASON_PRUNE)
        .map(|t| t.id)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![a1.id, a2.id]);
    drop(tv.vault);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Redteam P0 regressions: R1 (missing/empty index), R2 (torn tombstone tail),
// R3 (id reuse after EmptyRebuild), R4 (newer schema must be rejected).
// ---------------------------------------------------------------------------

fn zst_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = dir_names(&root.join("blobs"))
        .into_iter()
        .filter(|n| n.ends_with(".zst"))
        .collect();
    names.sort();
    names
}

#[test]
fn r1_missing_index_with_backups_recovers_and_preserves_blobs() {
    let tv = open_fake("r1-missing", 2_200_000_000);
    let a = snap(&tv.vault, &raw(1));
    let b = snap_as(&tv.vault, &raw(2), "auto", "b", false);
    tv.vault.backup_index().unwrap();
    let blobs_before = zst_names(&tv.root);
    assert_eq!(blobs_before.len(), 2, "two distinct payloads expected");
    drop(tv.vault);

    // Simulate a crash / deletion that left only the rolling backups.
    for n in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(tv.root.join(n));
    }
    assert!(tv.root.join(INDEX_BACKUP).exists());

    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("missing index with an intact backup must surface a warning");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert!(warning.contains("缺失"), "{warning}");
    let mut ids: Vec<i64> = v
        .list_all_snapshots(SID, FILE)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![a.id, b.id]);
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(1));
    assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, raw(2));
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "blobs must not be GC'd when recovering from a backup"
    );
    assert!(
        !dir_names(&v.root)
            .iter()
            .any(|n| n.starts_with("index.db.corrupt-")),
        "a missing index has nothing to quarantine"
    );
    drop(v);

    // Only the previous generation remains: `.bak.1` must be used.
    for n in ["index.db", "index.db-wal", "index.db-shm", INDEX_BACKUP] {
        let _ = fs::remove_file(tv.root.join(n));
    }
    assert!(tv.root.join(INDEX_BACKUP_PREV).exists());
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("missing index with only .bak.1 must warn");
    assert!(
        warning.contains("已从 index.db.bak.1 自动恢复"),
        "{warning}"
    );
    assert!(v.get_snapshot_record(a.id).is_ok());
    assert!(v.get_snapshot_record(b.id).is_ok());
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_zero_byte_index_recovers_from_backup_and_preserves_blobs() {
    let tv = open_fake("r1-zero", 2_200_000_100);
    let a = snap(&tv.vault, &raw(3));
    let blobs_before = zst_names(&tv.root);
    drop(tv.vault);
    fs::write(tv.root.join("index.db"), b"").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    assert_eq!(fs::metadata(tv.root.join("index.db")).unwrap().len(), 0);

    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("0-byte index with an intact backup must surface a warning");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert!(warning.contains("0 字节"), "{warning}");
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(3));
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "blobs must survive 0-byte recovery"
    );
    assert!(
        dir_names(&tv.root)
            .iter()
            .any(|n| n.starts_with("index.db.corrupt-")),
        "the 0-byte index should be kept as forensic quarantine"
    );
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_valid_empty_index_with_backup_data_recovers_and_keeps_blobs() {
    // Variant A: integrity-ok SQLite file with no `snapshots` table at all.
    let tv = open_fake("r1-empty-schema", 2_200_000_200);
    let a = snap(&tv.vault, &raw(4));
    let blobs_before = zst_names(&tv.root);
    drop(tv.vault);
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    fs::remove_file(tv.root.join("index.db")).unwrap();
    {
        let fresh = Connection::open(tv.root.join("index.db")).unwrap();
        fresh
            .execute_batch(
                "PRAGMA user_version = 2;
                 CREATE TABLE unrelated(x INTEGER);",
            )
            .unwrap();
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("valid-but-empty index with backup rows must warn");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(4));
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);

    // Variant B: a valid v2 catalogue whose `snapshots` table exists but is empty
    // (e.g. a broken earlier recovery created a fresh empty vault); the backup
    // still has the data and blobs are still on disk.
    let other = open_fake("r1-empty-schema-fresh", 2_200_000_201);
    let other_root = other.root.clone();
    drop(other.vault);
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    fs::copy(other_root.join("index.db"), tv.root.join("index.db")).unwrap();
    {
        // Rollback-journal mode so the read-only probe can always inspect it.
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.pragma_update(None, "journal_mode", "DELETE").unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("empty snapshots table with backup rows must warn");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(4));
    assert_eq!(zst_names(&v.root), blobs_before, "blobs must not be swept");
    assert!(dir_names(&tv.root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    drop(v);
    cleanup_dir(&other_root);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_missing_index_without_backups_preserves_blobs_across_opens() {
    let tv = open_fake("r1-no-backup", 2_200_000_300);
    let _a = snap(&tv.vault, &raw(5));
    let blobs_before = zst_names(&tv.root);
    assert!(!blobs_before.is_empty());
    drop(tv.vault);
    for n in [
        "index.db",
        "index.db-wal",
        "index.db-shm",
        INDEX_BACKUP,
        INDEX_BACKUP_PREV,
    ] {
        let _ = fs::remove_file(tv.root.join(n));
    }

    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("missing index without backups must warn (empty rebuild)");
    assert!(warning.contains("重建空索引"), "{warning}");
    assert!(warning.contains("blobs"), "{warning}");
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "EmptyRebuild must not GC the surviving blobs"
    );
    assert!(
        v.get_meta(META_ORPHAN_BLOBS_PRESERVED).unwrap().is_some(),
        "EmptyRebuild must persist the orphan-preservation marker"
    );
    drop(v);

    // A later *normal* startup must also keep the preserved payloads: the marker
    // survives in meta, so the orphan sweep stays disabled and no new warning fires.
    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "a later normal open must not sweep payloads preserved by EmptyRebuild"
    );
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    drop(v);
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(
        warning.is_none(),
        "a preserved empty rebuild must not re-trigger recovery warnings: {warning:?}"
    );
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_plain_open_of_empty_index_with_blobs_preserves_them() {
    let tv = open_fake("r1-plain-empty", 2_200_000_500);
    let a = snap(&tv.vault, &raw(7));
    let blobs_before = zst_names(&tv.root);
    drop(tv.vault);
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    fs::remove_file(tv.root.join("index.db")).unwrap();
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.execute_batch(
            "PRAGMA user_version = 2;
             CREATE TABLE unrelated(x INTEGER);",
        )
        .unwrap();
    }
    // Plain `open` does not recover, but must not delete payloads either.
    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "plain open must not sweep payloads when snapshots are empty but blobs exist"
    );
    assert!(v.take_warnings().iter().any(|w| w.contains("保留孤儿文件")));
    drop(v);
    // `open_recovering` then recovers the rows from the backup.
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("recovery must warn");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(7));
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_candidate_non_corruption_error_keeps_copied_index() {
    let tv = open_fake("r1-noncorrupt-candidate", 2_200_000_400);
    let a = snap(&tv.vault, &raw(6));
    tv.vault.backup_index().unwrap();
    let blobs_before = zst_names(&tv.root);
    drop(tv.vault);
    // Make the primary `.bak` a valid but *newer-schema* image; `.bak.1` remains v2.
    {
        let c = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
        c.pragma_update(None, "user_version", 99i64).unwrap();
    }
    fs::write(tv.root.join("index.db"), b"garbage live index r1").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));

    let err = Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .expect("candidate open returning a non-corruption error must abort recovery");
    assert!(
        matches!(
            err,
            StorageError::UnsupportedSchema {
                found: 99,
                supported: 2
            }
        ),
        "unexpected error: {err:?}"
    );
    assert!(!err.is_corruption());
    // The just-copied candidate index must stay in place: not missing, not unusable,
    // and `.bak.1` must NOT have been silently used as a fallback.
    assert!(
        tv.root.join("index.db").is_file(),
        "index.db must never be left missing after a candidate non-corruption error"
    );
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        let uv: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, 99);
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![a.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "candidate rows must be present in the kept index");
    }
    assert!(tv.root.join(INDEX_BACKUP).is_file());
    assert!(tv.root.join(INDEX_BACKUP_PREV).is_file());
    assert!(
        !dir_names(&tv.root).iter().any(|n| n.contains(".unusable-")),
        "no backup may be quarantined on a non-corruption candidate error"
    );
    assert!(dir_names(&tv.root)
        .iter()
        .any(|n| n.starts_with("index.db.corrupt-")));
    assert_eq!(zst_names(&tv.root), blobs_before, "blobs must be untouched");

    // Nothing was destroyed: restore `.bak` to a v2 image, drop the v99 live copy and
    // recovery from `.bak` still succeeds.
    let _ = fs::remove_file(tv.root.join("index.db"));
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    {
        let c = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
        c.pragma_update(None, "user_version", 2i64).unwrap();
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("recovery from the restored backup must warn");
    assert!(warning.contains("已从 index.db.bak 自动恢复"), "{warning}");
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(6));
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r1_zero_byte_backup_is_skipped_never_treated_as_a_valid_recovery() {
    let tv = open_fake("r1-zero-bak", 2_200_000_450);
    let a = snap(&tv.vault, &raw(8));
    tv.vault.backup_index().unwrap();
    let blobs_before = zst_names(&tv.root);
    drop(tv.vault);

    // 0-byte `.bak` is not a catalogue: skip it and use the valid `.bak.1`.
    fs::write(tv.root.join(INDEX_BACKUP), b"").unwrap();
    fs::write(tv.root.join("index.db"), b"garbage live index zero-bak").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("recovery from .bak.1 must warn");
    assert!(
        warning.contains("已从 index.db.bak.1 自动恢复"),
        "0-byte .bak must be skipped, not used: {warning}"
    );
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(8));
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);

    // 0-byte `.bak` and no `.bak.1`: never treat it as a valid empty recovery —
    // EmptyRebuild must warn and keep the blobs.
    let _ = fs::remove_file(tv.root.join(INDEX_BACKUP_PREV));
    fs::write(tv.root.join(INDEX_BACKUP), b"").unwrap();
    fs::write(tv.root.join("index.db"), b"garbage live index zero-bak 2").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("0-byte backup with no usable fallback must warn");
    assert!(warning.contains("重建空索引"), "{warning}");
    assert!(
        !warning.contains("自动恢复全部备份记录"),
        "a 0-byte backup must never be reported as a successful recovery: {warning}"
    );
    assert_eq!(
        zst_names(&v.root),
        blobs_before,
        "EmptyRebuild after a 0-byte backup must preserve blobs"
    );
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r2_torn_tombstone_tail_is_isolated_and_later_records_apply() {
    let tv = open_fake("r2-torn", 2_300_000_000);
    let a = snap(&tv.vault, &raw(10));
    let b = snap(&tv.vault, &raw(11));
    // Stale image containing both rows (a backup from before the purges).
    let stale = tv.root.join("r2-stale.db");
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.execute(
            "VACUUM INTO ?1",
            params![stale.to_string_lossy().to_string()],
        )
        .unwrap();
    }
    tv.vault.soft_delete_snapshot(a.id).unwrap();
    tv.vault.soft_delete_snapshot(b.id).unwrap();

    // Torn tombstone tail: incomplete JSON, NO trailing newline (crash mid-append).
    let ledger = tv.vault.tombstone_path();
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ledger)
            .unwrap();
        f.write_all(b"{\"id\": 999999, \"raw_hash\": \"tor")
            .unwrap();
        f.flush().unwrap();
    }

    // First purge: the new tombstone must be appended on a fresh line and parse.
    tv.vault.purge_snapshot_permanently(a.id).unwrap();
    let text = String::from_utf8_lossy(&fs::read(&ledger).unwrap()).into_owned();
    assert!(
        text.contains("{\"id\": 999999, \"raw_hash\": \"tor\n"),
        "the torn fragment must be isolated by a newline: {text:?}"
    );
    assert!(
        text.contains(&format!("\"id\":{}", a.id)),
        "new tombstone missing from ledger: {text:?}"
    );
    let toms = tv.vault.read_tombstones().unwrap();
    assert!(
        toms.iter().any(|t| t.id == a.id),
        "the record appended after a torn tail must be readable: {toms:?}"
    );
    assert!(!toms.iter().any(|t| t.id == 999999));
    assert!(
        tv.vault
            .take_warnings()
            .iter()
            .any(|w| w.contains("无法解析")),
        "the damaged fragment should be reported as skipped"
    );
    // Second purge (appended after now-valid tail).
    tv.vault.purge_snapshot_permanently(b.id).unwrap();
    let ids: Vec<i64> = tv
        .vault
        .read_tombstones()
        .unwrap()
        .iter()
        .map(|t| t.id)
        .collect();
    assert!(ids.contains(&a.id) && ids.contains(&b.id), "{ids:?}");
    // The damaged fragment stays in the ledger for forensics.
    assert!(String::from_utf8_lossy(&fs::read(&ledger).unwrap())
        .contains("{\"id\": 999999, \"raw_hash\": \"tor"));
    drop(tv.vault);

    // Restoring the stale image must filter BOTH rows: the tombstone written after
    // the torn tail (a) and the later append (b) must both take effect.
    fs::copy(&stale, tv.root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&stale, tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    fs::write(tv.root.join("index.db"), b"garbage r2 live index").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("recovery from a stale backup must warn");
    assert!(warning.contains("tombstone"), "{warning}");
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        v.get_snapshot_record(b.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r2_bad_tombstone_lines_with_newline_and_invalid_utf8_are_skipped_not_hiding_later_records() {
    let tv = open_fake("r2-lines", 2_300_000_100);
    let a = snap(&tv.vault, &raw(12));
    tv.vault.soft_delete_snapshot(a.id).unwrap();
    let ledger = tv.vault.tombstone_path();
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ledger)
            .unwrap();
        f.write_all(b"{\"id\": 888888, \"raw_hash\": \"broken\"\n")
            .unwrap();
        f.write_all(&[0xFFu8, 0xFE, 0x00, b'\n']).unwrap();
        f.flush().unwrap();
    }
    tv.vault.purge_snapshot_permanently(a.id).unwrap();
    let toms = tv.vault.read_tombstones().unwrap();
    assert!(
        toms.iter().any(|t| t.id == a.id),
        "a valid record after bad lines must parse: {toms:?}"
    );
    assert!(!toms.iter().any(|t| t.id == 888888));
    let raw = fs::read(&ledger).unwrap();
    assert!(
        raw.windows(6).any(|w| w == b"broken"),
        "old malformed line must be preserved"
    );
    assert!(
        raw.windows(3).any(|w| w == [0xFFu8, 0xFE, 0x00]),
        "invalid-UTF-8 fragment must be preserved"
    );

    // Reopen: a ledger with junk lines must not break startup; the row stays purged.
    drop(tv.vault);
    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == a.id));
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r3_empty_rebuild_never_reuses_tombstone_ids_and_new_same_hash_row_survives() {
    let tv = open_fake("r3-rebuild", 2_400_000_000);
    let purged = snap(&tv.vault, &raw(20));
    let keep = snap(&tv.vault, &raw(21));
    tv.vault.soft_delete_snapshot(purged.id).unwrap();
    // Stale backup image containing the (then soft-deleted) row that will be purged.
    let stale = tv.root.join("r3-stale.db");
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.execute(
            "VACUUM INTO ?1",
            params![stale.to_string_lossy().to_string()],
        )
        .unwrap();
    }
    let out = tv.vault.purge_snapshot_permanently(purged.id).unwrap();
    assert_eq!(out.purged_ids, vec![purged.id]);
    let tomb = tv
        .vault
        .read_tombstones()
        .unwrap()
        .into_iter()
        .find(|t| t.id == purged.id)
        .unwrap();
    drop(tv.vault);

    // EmptyRebuild: lose the live index and both backups, keep the blobs.
    for n in [
        "index.db",
        "index.db-wal",
        "index.db-shm",
        INDEX_BACKUP,
        INDEX_BACKUP_PREV,
    ] {
        let _ = fs::remove_file(tv.root.join(n));
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning
        .expect("EmptyRebuild must warn")
        .contains("重建空索引"));
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());

    // The sequence is seeded from the tombstone ledger even though the FakeClock did
    // not advance (new row's created_at == tombstone.ts).
    let seq: i64 = v
        .raw_connection()
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'snapshots'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        seq >= tomb.id,
        "sqlite_sequence must be advanced past tombstone id {} (got {seq})",
        tomb.id
    );
    let floor = v.get_meta(META_SNAPSHOT_ID_FLOOR).unwrap().unwrap();
    assert!(
        floor.parse::<i64>().unwrap() >= tomb.id,
        "durable floor: {floor}"
    );

    // New snapshot with the SAME content/raw_hash as the purged row.
    let fresh = snap(&v, &raw(20));
    assert_eq!(fresh.raw_hash, purged.raw_hash);
    assert!(
        fresh.id > purged.id,
        "id must never be reused: old {}, new {}",
        purged.id,
        fresh.id
    );
    drop(v);

    // Reopen (normal AND recovering): the old tombstone (same raw_hash!) must not
    // delete the new row because its id is above the tombstone id.
    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(
        v.get_snapshot_record(fresh.id).is_ok(),
        "new same-hash snapshot must survive reopen"
    );
    assert_eq!(v.read_snapshot_bytes(fresh.id).unwrap().2, raw(20));
    drop(v);
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning.is_none(), "{warning:?}");
    assert!(v.get_snapshot_record(fresh.id).is_ok());
    drop(v);

    // Now restore the stale image (old purged row id 1 + keep). The old row must
    // still be filtered by the tombstone; nothing is resurrected.
    fs::copy(&stale, tv.root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&stale, tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    fs::write(tv.root.join("index.db"), b"garbage r3 live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning
        .expect("stale-backup recovery must warn")
        .contains("tombstone"));
    assert!(
        matches!(
            v.get_snapshot_record(purged.id),
            Err(StorageError::NotFound(_))
        ),
        "the old purged row must stay dead"
    );
    assert!(
        v.get_snapshot_record(keep.id).is_ok(),
        "unrelated stale row restored"
    );
    assert!(
        !v.list_all_snapshots(SID, FILE)
            .unwrap()
            .iter()
            .any(|r| r.raw_hash == purged.raw_hash),
        "no row with the purged content may remain"
    );
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r3_clock_rollback_still_filters_purged_stale_row_and_empty_rebuild_floor() {
    // Clock rollback / fast create clock: the purged row's created_at is AFTER the
    // tombstone timestamp. A time-based filter would wrongly let it through; the
    // (id, raw_hash) rule + never-reused ids must still filter it.
    let tv = open_fake("r3-rollback", 2_410_000_000);
    let doomed = snap(&tv.vault, &raw(25));
    let keep = snap(&tv.vault, &raw(26));
    tv.vault.soft_delete_snapshot(doomed.id).unwrap();
    let stale = tv.root.join("r3-rollback-stale.db");
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.execute(
            "VACUUM INTO ?1",
            params![stale.to_string_lossy().to_string()],
        )
        .unwrap();
    }
    // Purge while the clock is rolled BACKWARDS relative to the row's created_at.
    tv.clock.set(2_400_000_000);
    tv.vault.purge_snapshot_permanently(doomed.id).unwrap();
    let tomb = tv
        .vault
        .read_tombstones()
        .unwrap()
        .into_iter()
        .find(|t| t.id == doomed.id)
        .unwrap();
    assert!(
        stale_row_created_at(&stale, doomed.id) > tomb.ts,
        "test setup: stale row created_at must be greater than the tombstone ts"
    );
    drop(tv.vault);

    fs::copy(&stale, tv.root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&stale, tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    fs::write(tv.root.join("index.db"), b"garbage r3 rollback live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, _warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(
        matches!(
            v.get_snapshot_record(doomed.id),
            Err(StorageError::NotFound(_))
        ),
        "a clock rollback must not let a genuinely purged stale-backup row escape the tombstone"
    );
    assert!(v.get_snapshot_record(keep.id).is_ok());
    drop(v);
    cleanup_dir(&tv.root);
}

fn stale_row_created_at(db: &Path, id: i64) -> i64 {
    let c = Connection::open(db).unwrap();
    c.query_row(
        "SELECT created_at FROM snapshots WHERE id = ?1",
        params![id],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn r3_recovery_raises_id_floor_above_tombstone_max_on_older_backup() {
    let tv = open_fake("r3-recovery-floor", 2_420_000_000);
    let keep = snap(&tv.vault, &raw(30)); // id 1
    let old_backup = tv.root.join("r3-old.db");
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.execute(
            "VACUUM INTO ?1",
            params![old_backup.to_string_lossy().to_string()],
        )
        .unwrap();
    }
    // Create + purge several later rows: tombstones cover ids beyond the old backup's seq.
    let mut last_purged = 0i64;
    for i in 0..4u8 {
        let s = snap(&tv.vault, &raw(31 + i));
        tv.vault.soft_delete_snapshot(s.id).unwrap();
        tv.vault.purge_snapshot_permanently(s.id).unwrap();
        last_purged = s.id;
    }
    assert!(
        last_purged > keep.id + 1,
        "expected purged ids well above the old backup (keep={}, last={last_purged})",
        keep.id
    );
    drop(tv.vault);

    // Recover from the OLD backup: its sqlite_sequence only knows about `keep.id`,
    // while tombstones cover much higher ids. Floor must be raised regardless.
    fs::copy(&old_backup, tv.root.join(INDEX_BACKUP)).unwrap();
    fs::copy(&old_backup, tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    fs::write(tv.root.join("index.db"), b"garbage r3 floor live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning.is_some());
    assert!(v.get_snapshot_record(keep.id).is_ok());
    let seq: i64 = v
        .raw_connection()
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'snapshots'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        seq >= last_purged,
        "recovered old backup must seed the sequence above tombstone max {last_purged}, got {seq}"
    );
    let fresh = snap(&v, &raw(99));
    assert!(
        fresh.id > last_purged,
        "new id {} must exceed every tombstoned id ({last_purged})",
        fresh.id
    );
    drop(v);
    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(v.get_snapshot_record(fresh.id).is_ok());
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r4_higher_user_version_is_rejected_without_any_modification() {
    let tv = open_fake("r4-higher", 2_500_000_000);
    let s = snap(&tv.vault, &raw(40));
    tv.vault.set_note(s.id, "原始备注").unwrap();
    tv.vault.soft_delete_snapshot(s.id).unwrap();
    let before: (String, i64, i64, i64) = tv
        .vault
        .raw_connection()
        .query_row(
            "SELECT note, deleted, deleted_at, created_at FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    drop(tv.vault);
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.pragma_update(None, "user_version", 77i64).unwrap();
        // Flush the WAL so user_version lives in the main file header, then drop the
        // empty sidecars: the recorded baseline must have no -wal/-shm at all.
        let _: (i64, i64, i64) = c
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
    }
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let db_bytes = fs::read(tv.root.join("index.db")).unwrap();
    let bak_bytes = fs::read(tv.root.join(INDEX_BACKUP)).unwrap();
    let bak1_bytes = fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    let names_before = dir_names(&tv.root);

    let err = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .expect("open must reject a newer schema");
    assert!(
        matches!(
            err,
            StorageError::UnsupportedSchema {
                found: 77,
                supported: 2
            }
        ),
        "unexpected error: {err:?}"
    );
    assert!(!err.is_corruption());
    let err = Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .expect("open_recovering must reject a newer schema");
    assert!(
        matches!(
            err,
            StorageError::UnsupportedSchema {
                found: 77,
                supported: 2
            }
        ),
        "unexpected error: {err:?}"
    );
    assert!(!err.is_corruption());

    // Nothing written, rewritten, quarantined, or even sidecar-created.
    assert_eq!(
        fs::read(tv.root.join("index.db")).unwrap(),
        db_bytes,
        "index.db bytes must be untouched"
    );
    assert_eq!(fs::read(tv.root.join(INDEX_BACKUP)).unwrap(), bak_bytes);
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
        bak1_bytes
    );
    assert_eq!(
        dir_names(&tv.root),
        names_before,
        "no quarantine/unusable/temp/WAL sidecar files may be created"
    );
    assert!(!tv.root.join("index.db-wal").exists());
    assert!(!tv.root.join("index.db-shm").exists());
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        let uv: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, 77, "user_version must not be downgraded to 2");
        let now_state: (String, i64, i64, i64) = c
            .query_row(
                "SELECT note, deleted, deleted_at, created_at FROM snapshots WHERE id = ?1",
                params![s.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(now_state, before, "no re-anchor / downgrade of row state");
    }

    // Clearing back to a supported version lets the same DB open intact.
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        c.pragma_update(None, "user_version", 2i64).unwrap();
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(v.get_snapshot_record(s.id).unwrap().note, "原始备注");
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn r4_higher_version_backup_candidate_is_rejected_not_downgraded() {
    let tv = open_fake("r4-candidate", 2_500_000_100);
    let a = snap(&tv.vault, &raw(41));
    tv.vault.soft_delete_snapshot(a.id).unwrap();
    let before: (i64, i64) = tv
        .vault
        .raw_connection()
        .query_row(
            "SELECT deleted, deleted_at FROM snapshots WHERE id = ?1",
            params![a.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    tv.vault.backup_index().unwrap(); // both generations hold the latest v2 image
    drop(tv.vault);
    // Make only `.bak` a newer-schema image; `.bak.1` stays a valid v2 backup.
    {
        let c = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
        c.pragma_update(None, "user_version", 99i64).unwrap();
    }
    let bak1_before = fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    let bak_and_db_before: (Vec<u8>, Vec<u8>) = (
        fs::read(tv.root.join(INDEX_BACKUP)).unwrap(),
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
    );
    fs::write(tv.root.join("index.db"), b"garbage r4 live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));

    let err = Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .expect("a newer-schema backup candidate must be rejected");
    assert!(
        matches!(
            err,
            StorageError::UnsupportedSchema {
                found: 99,
                supported: 2
            }
        ),
        "unexpected error: {err:?}"
    );
    assert!(!err.is_corruption());
    // No silent fallback to `.bak.1` and no downgrade / re-anchor.
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
        bak1_before,
        ".bak.1 must not be used as fallback"
    );
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP)).unwrap(),
        bak_and_db_before.0
    );
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        let uv: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, 99, "candidate must not be downgraded to 2");
        let state: (i64, i64) = c
            .query_row(
                "SELECT deleted, deleted_at FROM snapshots WHERE id = ?1",
                params![a.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, before, "deleted_at must not be re-anchored");
    }
    let names = dir_names(&tv.root);
    assert!(names.iter().any(|n| n.starts_with("index.db.corrupt-")));
    assert!(
        !names.iter().any(|n| n.contains(".unusable-")),
        "no backup may be quarantined on UnsupportedSchema: {names:?}"
    );
    // The kept v99 index is also rejected by plain open / open_recovering (no writes).
    let err = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .unwrap();
    assert!(matches!(
        err,
        StorageError::UnsupportedSchema { found: 99, .. }
    ));
    let err = Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .unwrap();
    assert!(matches!(
        err,
        StorageError::UnsupportedSchema { found: 99, .. }
    ));
    assert!(!dir_names(&tv.root).iter().any(|n| n.contains(".unusable-")));

    // Nothing was destroyed: with the newer primary removed, `.bak.1` recovery works.
    for n in ["index.db", "index.db-wal", "index.db-shm", INDEX_BACKUP] {
        let _ = fs::remove_file(tv.root.join(n));
    }
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("recovery from .bak.1 must warn");
    assert!(
        warning.contains("已从 index.db.bak.1 自动恢复"),
        "{warning}"
    );
    let rec = v.get_snapshot_record(a.id).unwrap();
    assert_eq!(
        (rec.deleted as i64, rec.deleted_at),
        before,
        "recovered deleted_at must not be re-anchored"
    );
    drop(v);
    cleanup_dir(&tv.root);
}

// ---------------------------------------------------------------------------
// Redteam follow-up: M-1 (orphan-blob false alarm), M-2 (transient metadata
// error must not drop rows), L-1 (backup rotation crash window + fsync),
// L-2 (ui_state backed up), L-3 (toggle_star / next_seq / commit ambiguity).
// ---------------------------------------------------------------------------

#[test]
fn m1_healthy_empty_index_with_orphan_blob_is_not_treated_as_index_corruption() {
    // c10-like: open_recovering bootstraps an empty `.bak` for a fresh vault.
    let root = temp_root("m1-orphan-empty");
    let clock = FakeClock::new(2_600_000_000);
    {
        let _v = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())).unwrap();
    }
    assert!(
        root.join(INDEX_BACKUP).exists(),
        "empty .bak should have been bootstrapped"
    );
    let orphan = root.join("blobs").join("deadbeef_1_0.zst");
    fs::write(&orphan, b"orphan payload").unwrap();

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())).unwrap();
    let names = dir_names(&root);
    assert!(
        warning.is_none(),
        "an orphan blob on a healthy empty vault is not index corruption: {warning:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.contains(".corrupt-") || n.contains(".unusable-")),
        "healthy index / legitimate empty backup must not be quarantined: {names:?}"
    );
    assert!(
        root.join("index.db").is_file(),
        "healthy index must stay in place"
    );
    assert!(
        root.join(INDEX_BACKUP).is_file(),
        "legitimate empty backup must stay in place"
    );
    assert!(
        v.get_meta(META_ORPHAN_BLOBS_PRESERVED).unwrap().is_none(),
        "no permanent preserve marker may be written for a mere orphan blob"
    );
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    assert!(
        !orphan.exists(),
        "the original orphan rule still cleans a stray payload on this normal open"
    );
    assert!(v
        .take_warnings()
        .iter()
        .all(|w| !w.contains("重建空索引") && !w.contains("索引不可用")));
    drop(v);

    // A later normal open also keeps the original orphan rule (clean, no fake warning).
    fs::write(&orphan, b"orphan payload 2").unwrap();
    let v = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();
    assert!(
        !orphan.exists(),
        "normal open cleans the orphan by the original rule"
    );
    assert!(v
        .take_warnings()
        .iter()
        .all(|w| !w.contains("保留孤儿文件") && !w.contains("重建空索引")));
    drop(v);
    cleanup_dir(&root);
}

#[test]
fn m1_plain_fresh_vault_with_orphan_blob_does_not_fake_corruption() {
    // c12-like: plain open (no `.bak` bootstrap) then an orphan `.zst` appears.
    let root = temp_root("m1-orphan-nobak");
    let clock = FakeClock::new(2_600_000_100);
    {
        let _v = Vault::open_with_clock(&root, Arc::new(clock.clone())).unwrap();
    }
    assert!(!root.join(INDEX_BACKUP).exists());
    let orphan = root.join("blobs").join("cafebabe_1_0.zst");
    fs::write(&orphan, b"orphan payload").unwrap();

    let (v, warning) = Vault::open_recovering_with_clock(&root, Arc::new(clock.clone())).unwrap();
    let names = dir_names(&root);
    assert!(
        warning.is_none(),
        "an orphan blob on a fresh vault is not index corruption: {warning:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.contains(".corrupt-") || n.contains(".unusable-")),
        "healthy fresh index must not be quarantined: {names:?}"
    );
    assert!(root.join("index.db").is_file());
    assert!(v.get_meta(META_ORPHAN_BLOBS_PRESERVED).unwrap().is_none());
    assert!(
        !orphan.exists(),
        "orphan cleaned by the ordinary orphan sweep"
    );
    assert!(v.list_all_snapshots(SID, FILE).unwrap().is_empty());
    drop(v);
    cleanup_dir(&root);
}

#[test]
fn m2_transient_blob_metadata_error_aborts_recovery_without_dropping_rows_or_rewriting_backups() {
    let tv = open_fake("m2-validate-io", 2_620_000_000);
    let a = snap(&tv.vault, &raw(50));
    let b = snap(&tv.vault, &raw(51));
    tv.vault.backup_index().unwrap();
    let blobs_before = zst_names(&tv.root);
    let bak_before = fs::read(tv.root.join(INDEX_BACKUP)).unwrap();
    let bak1_before = fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    drop(tv.vault);
    // Corrupt the live index so the next open must recover from `.bak`.
    fs::write(tv.root.join("index.db"), b"garbage m2 live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));

    // Inject a transient (non-NotFound) metadata error during validate_blobs.
    __test_fail_next_blob_metadata_error();
    let err = Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone()))
        .err()
        .expect("a transient metadata error must abort validation/recovery");
    assert!(
        !err.is_corruption(),
        "transient IO error is not corruption: {err:?}"
    );
    assert!(
        matches!(err, StorageError::Io(_)),
        "expected IO error: {err:?}"
    );
    assert!(
        err.to_string().contains("中止缺失校验"),
        "error should explain that validation was aborted: {err}"
    );
    // Neither backup may be rewritten from a partial validation.
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP)).unwrap(),
        bak_before,
        ".bak must not be rewritten on a transient metadata error"
    );
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
        bak1_before,
        ".bak.1 must not be rewritten on a transient metadata error"
    );
    assert_eq!(zst_names(&tv.root), blobs_before, "blobs must not be GC'd");
    // The copied candidate index stays in place with BOTH rows intact (no drop).
    {
        let c = Connection::open(tv.root.join("index.db")).unwrap();
        let ids: Vec<i64> = {
            let mut stmt = c.prepare("SELECT id FROM snapshots ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(
            ids,
            vec![a.id, b.id],
            "no row may be dropped when metadata fails transiently"
        );
    }
    assert!(!dir_names(&tv.root).iter().any(|n| n.contains(".unusable-")));

    // Retry without the injected error: both rows are still fully readable.
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(
        warning.is_none(),
        "the candidate index already has the rows; no recovery warning needed: {warning:?}"
    );
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(50));
    assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, raw(51));
    assert_eq!(zst_names(&v.root), blobs_before);
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn m2_genuinely_missing_blob_still_drops_only_that_row_on_recovery() {
    // Control for M-2: NotFound must still be treated as missing (existing rule),
    // while an unrelated sibling row with a readable blob survives.
    let tv = open_fake("m2-missing-control", 2_620_000_100);
    let a = snap(&tv.vault, &raw(52));
    // Use another profile so `b` is an independent keyframe (not a delta whose base
    // is `a`'s blob — removing a's blob would legitimately orphan that base).
    let b = tv
        .vault
        .create_snapshot(
            SID2,
            FILE,
            "b",
            "manual",
            false,
            &noisy(53, 8192),
            &SaveMetadata::default(),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let blob_a = tv
        .vault
        .raw_connection()
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![a.id],
            |r| r.get::<_, String>(0),
        )
        .unwrap();
    tv.vault.backup_index().unwrap();
    drop(tv.vault);
    fs::remove_file(tv.root.join("blobs").join(format!("{blob_a}.zst"))).unwrap();
    fs::write(tv.root.join("index.db"), b"garbage m2 control live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    let warning = warning.expect("missing blob drop must be reported");
    assert!(
        warning.contains("缺失") || warning.contains("无法"),
        "{warning}"
    );
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v.read_snapshot_bytes(b.id).unwrap().2, noisy(53, 8192));
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn l1_backup_rotation_never_deletes_the_only_surviving_previous_generation() {
    let tv = open_fake("l1-rotation", 2_640_000_000);
    let a = snap(&tv.vault, &raw(60));
    tv.vault.backup_index().unwrap();
    drop(tv.vault);
    // Settle the durable id floor / backups once so the following reopen does not
    // rewrite the backup generations (only the rotation under test runs).
    {
        let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
        drop(v);
    }
    // Simulate the crash window: `.bak` is missing but `.bak.1` survives.
    fs::remove_file(tv.root.join(INDEX_BACKUP)).unwrap();
    assert!(tv.root.join(INDEX_BACKUP_PREV).is_file());
    let prev_before = fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap();

    let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    v.backup_index().unwrap();
    assert!(
        tv.root.join(INDEX_BACKUP).is_file(),
        "new primary must be published"
    );
    assert!(
        tv.root.join(INDEX_BACKUP_PREV).is_file(),
        "the only surviving previous generation must not be deleted when .bak was missing"
    );
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
        prev_before,
        ".bak.1 must be kept intact when .bak was missing"
    );
    assert!(
        !dir_names(&tv.root).iter().any(|n| n.ends_with(".tmp")),
        "no temp files may be left behind: {:?}",
        dir_names(&tv.root)
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let c = Connection::open(tv.root.join(name)).unwrap();
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![a.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{name} should hold the snapshot");
        let integrity: String = c
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok", "{name}");
    }

    // Normal rotation (both generations present) still yields two valid images.
    let b = snap(&v, &raw(61));
    v.backup_index().unwrap();
    assert!(
        !dir_names(&tv.root).iter().any(|n| n.ends_with(".tmp")),
        "no temp files after normal rotation: {:?}",
        dir_names(&tv.root)
    );
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let c = Connection::open(tv.root.join(name)).unwrap();
        let integrity: String = c
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok", "{name}");
    }
    let _ = b;

    // rewrite_index_backups publishes both generations and leaves no temp file.
    v.rewrite_index_backups().unwrap();
    assert!(!dir_names(&tv.root).iter().any(|n| n.ends_with(".tmp")));
    for name in [INDEX_BACKUP, INDEX_BACKUP_PREV] {
        let c = Connection::open(tv.root.join(name)).unwrap();
        let integrity: String = c
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok", "{name}");
    }
    drop(v);

    // Bootstrap path: `open_recovering` on a vault whose `.bak` is missing while
    // `.bak.1` survives must recreate `.bak` without deleting `.bak.1`.
    {
        // Settle the id floor for the second snapshot so the next open does not
        // rewrite backups (only the bootstrap rotation runs).
        let v = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
        drop(v);
    }
    fs::remove_file(tv.root.join(INDEX_BACKUP)).unwrap();
    let prev2 = fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap();
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning.is_none(), "{warning:?}");
    assert!(
        tv.root.join(INDEX_BACKUP).is_file(),
        "bootstrap must publish .bak"
    );
    assert!(
        tv.root.join(INDEX_BACKUP_PREV).is_file(),
        "bootstrap must not delete the surviving .bak.1"
    );
    assert_eq!(
        fs::read(tv.root.join(INDEX_BACKUP_PREV)).unwrap(),
        prev2,
        ".bak.1 must be kept intact by bootstrap when .bak was missing"
    );
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn l2_ui_state_changes_are_backed_up_and_survive_bak_recovery() {
    let tv = open_fake("l2-ui-backup", 2_660_000_000);
    let v = &tv.vault;
    v.set_ui_state("active_profile", "76561198330954970/ER0000.sl2")
        .unwrap();
    v.set_ui_state("theme", "dark").unwrap();
    {
        let bak = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
        let ap: Option<String> = bak
            .query_row(
                "SELECT value FROM ui_state WHERE key = 'active_profile'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        let theme: Option<String> = bak
            .query_row("SELECT value FROM ui_state WHERE key = 'theme'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap();
        assert_eq!(ap.as_deref(), Some("76561198330954970/ER0000.sl2"));
        assert_eq!(theme.as_deref(), Some("dark"));
    }
    v.delete_ui_state("theme").unwrap();
    {
        let bak = Connection::open(tv.root.join(INDEX_BACKUP)).unwrap();
        let ap: Option<String> = bak
            .query_row(
                "SELECT value FROM ui_state WHERE key = 'active_profile'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        let theme: Option<String> = bak
            .query_row("SELECT value FROM ui_state WHERE key = 'theme'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap();
        assert_eq!(
            theme, None,
            "delete_ui_state must be reflected in the refreshed backup"
        );
        assert_eq!(ap.as_deref(), Some("76561198330954970/ER0000.sl2"));
    }
    drop(tv.vault);
    // Recover from `.bak` after live index corruption: active_profile must survive.
    fs::write(tv.root.join("index.db"), b"garbage l2 live").unwrap();
    let _ = fs::remove_file(tv.root.join("index.db-wal"));
    let _ = fs::remove_file(tv.root.join("index.db-shm"));
    let (v, warning) =
        Vault::open_recovering_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(warning.is_some(), "recovery warning expected");
    assert_eq!(
        v.get_ui_state("active_profile").unwrap().as_deref(),
        Some("76561198330954970/ER0000.sl2"),
        "active_profile must survive .bak recovery"
    );
    assert_eq!(v.get_ui_state("theme").unwrap(), None);
    drop(v);
    cleanup_dir(&tv.root);
}

#[test]
fn l3_toggle_star_rejects_restore_points_but_keeps_deleted_legacy_semantics() {
    let tv = open_fake("l3-toggle", 2_680_000_000);
    let v = &tv.vault;
    let r = rp(v, &raw(70));
    assert!(
        matches!(v.toggle_star(r.id), Err(StorageError::Conflict(_))),
        "restore points must be rejected at the storage layer too"
    );
    assert!(!v.get_snapshot_record(r.id).unwrap().starred);
    let s = snap(v, &raw(71));
    v.soft_delete_snapshot(s.id).unwrap();
    assert!(
        v.toggle_star(s.id).unwrap(),
        "deleted normal snapshots keep the legacy G16 storage behaviour"
    );
    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn commit_reported_error_after_landing_is_treated_as_success_for_create_and_purge() {
    let tv = open_fake("commit-ambiguous-ok", 2_700_000_000);
    let v = &tv.vault;

    // create_snapshot: commit reports Err but the row actually landed.
    __test_fail_next_commit_report();
    let a = v
        .create_snapshot(
            SID,
            FILE,
            "commit-ok",
            "manual",
            false,
            &raw(80),
            &SaveMetadata::default(),
            None,
            false,
        )
        .expect("landed create_snapshot must be reported as success")
        .expect("snapshot should exist");
    assert!(v.get_snapshot_record(a.id).is_ok());
    assert_eq!(v.read_snapshot_bytes(a.id).unwrap().2, raw(80));
    assert!(v
        .take_warnings()
        .iter()
        .any(|w| w.contains("已落盘，按成功处理")));
    assert!(
        backup_exists(&tv.root, a.id),
        "backup must be refreshed after the landed commit"
    );

    // create_restore_point: same.
    __test_fail_next_commit_report();
    let r = v
        .create_restore_point(SID, FILE, &raw(81), &SaveMetadata::default())
        .expect("landed create_restore_point must be reported as success");
    assert_eq!(v.active_restore_point(SID, FILE).unwrap().unwrap().id, r.id);
    assert_eq!(v.read_snapshot_bytes(r.id).unwrap().2, raw(81));
    assert!(v
        .take_warnings()
        .iter()
        .any(|w| w.contains("已落盘，按成功处理")));
    assert!(backup_exists(&tv.root, r.id));

    // hard_delete_rows (purge): commit reports Err but the DELETE landed.
    v.soft_delete_snapshot(a.id).unwrap();
    __test_fail_next_commit_report();
    let out = v
        .purge_snapshot_permanently(a.id)
        .expect("landed purge must be reported as success");
    assert_eq!(out.purged_ids, vec![a.id]);
    assert!(matches!(
        v.get_snapshot_record(a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(v
        .take_warnings()
        .iter()
        .any(|w| w.contains("已落盘，按成功处理")));
    // Post-commit work ran: tombstone written and backups exclude the purged row.
    assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == a.id));
    assert!(!backup_exists(&tv.root, a.id));
    drop(tv.vault);
    cleanup_dir(&tv.root);
}

#[test]
fn commit_ambiguity_with_failed_probe_returns_uncertain_error_and_keeps_files() {
    let tv = open_fake("commit-ambiguous-unknown", 2_700_000_100);
    let v = &tv.vault;

    // create_snapshot: commit reports Err and the probe fails; the row actually
    // landed and the files must be conservatively kept + readable.
    __test_fail_next_commit_report();
    __test_fail_next_commit_probe();
    let err = v
        .create_snapshot(
            SID,
            FILE,
            "uncertain",
            "manual",
            false,
            &raw(82),
            &SaveMetadata::default(),
            None,
            false,
        )
        .err()
        .expect("unknown probe must return an error");
    assert!(err.to_string().contains("提交结果不确定"), "{err}");
    assert!(err.to_string().contains("可能已落盘"), "{err}");
    let rows = v.list_snapshots(SID, FILE).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "row actually landed despite the error report"
    );
    let s = &rows[0];
    assert_eq!(v.read_snapshot_bytes(s.id).unwrap().2, raw(82));
    let blob_id: String = v
        .raw_connection()
        .query_row(
            "SELECT blob_id FROM snapshots WHERE id = ?1",
            params![s.id],
            |r| r.get(0),
        )
        .unwrap();
    let blob_path = v.blobs_dir().join(format!("{blob_id}.zst"));
    assert!(blob_path.is_file(), "blob file must be kept on uncertainty");

    // hard_delete_rows: same uncertainty — tombstone written, DELETE landed, but no
    // post-commit thumbnail/blob GC may run.
    v.soft_delete_snapshot(s.id).unwrap();
    __test_fail_next_commit_report();
    __test_fail_next_commit_probe();
    let err = v
        .purge_snapshot_permanently(s.id)
        .err()
        .expect("unknown probe must return an error");
    assert!(err.to_string().contains("提交结果不确定"), "{err}");
    assert!(matches!(
        v.get_snapshot_record(s.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(
        blob_path.is_file(),
        "conservative: blob must not be GC'd when the landed probe failed"
    );
    assert!(v.read_tombstones().unwrap().iter().any(|t| t.id == s.id));

    // create_restore_point with the same ambiguity: Err(uncertain) but row + blob kept.
    __test_fail_next_commit_report();
    __test_fail_next_commit_probe();
    let err = v
        .create_restore_point(SID, FILE, &raw(83), &SaveMetadata::default())
        .err()
        .expect("unknown probe must return an error");
    assert!(err.to_string().contains("提交结果不确定"), "{err}");
    let rp = v
        .active_restore_point(SID, FILE)
        .unwrap()
        .expect("restore point landed");
    assert_eq!(v.read_snapshot_bytes(rp.id).unwrap().2, raw(83));

    // Reopen: the tombstone is durable and the landed rows are readable; nothing
    // was deleted as a side effect of the uncertain reporting.
    drop(tv.vault);
    let v2 = Vault::open_with_clock(&tv.root, Arc::new(tv.clock.clone())).unwrap();
    assert!(matches!(
        v2.get_snapshot_record(s.id),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(v2.read_snapshot_bytes(rp.id).unwrap().2, raw(83));
    drop(v2);
    cleanup_dir(&tv.root);
}

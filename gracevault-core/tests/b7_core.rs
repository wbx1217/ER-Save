//! Batch 7 (B7-1) core integration tests:
//! - Vault storage usage statistics (`VaultStorageStats`, `Vault::storage_stats`,
//!   `AppService::storage_stats`)
//! - Restore preview progress delta (`CurrentSavePreview` runes/death_count,
//!   `RestoreDelta` on `RestorePreview`)
//!
//! Sandboxed under `<crate>/target/test-tmp/b7-core-<tag>-<pid>-<n>` with
//! `FakeClock` and `read_stable_wait_ms = 0`. Never touches real user data.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::clock::FakeClock;
use gracevault_core::service::*;
use gracevault_core::storage::{Vault, VaultStorageStats};

const SID: &str = "76561198330954970";
const FILE: &str = "ER0000.sl2";
const T0: i64 = 2_000_000_000;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn base_tmp() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    fs::create_dir_all(&base).expect("create target/test-tmp");
    base
}

fn clear_readonly_tree(p: &Path) {
    if let Ok(meta) = fs::metadata(p) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(p, perms);
        }
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    clear_readonly_tree(&e.path());
                }
            }
        }
    }
}

/// Compressible >= 1 MiB save payload so `discover_profiles_in` detects it and
/// Zstd achieves high compression savings.
fn compressible_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 1_048_576];
    out[..4].copy_from_slice(b"GVT7");
    out[4..8].copy_from_slice(&seed.to_le_bytes());
    let mut x = seed.wrapping_mul(0x9E37_79B9).wrapping_add(1);
    for b in &mut out[8..2048] {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    out
}

/// Minimal valid JPEG bytes (SOI + payload + EOI) for thumbnail storage tests.
fn fake_jpeg(len: usize) -> Vec<u8> {
    let mut out = vec![0x42u8; len.max(5)];
    out[0] = 0xFF;
    out[1] = 0xD8;
    out[2] = 0xFF;
    let last = out.len() - 2;
    out[last] = 0xFF;
    out[last + 1] = 0xD9;
    out
}

struct Sandbox {
    root: PathBuf,
    vault_dir: PathBuf,
    save_root: PathBuf,
    clock: FakeClock,
    svc: Option<AppService>,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("b7-core-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0);
        let config = ServiceConfig::sandbox(&vault_dir, &save_root);
        let svc = AppService::open_with_clock(config, Arc::new(clock.clone()))
            .expect("open sandbox service");
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            svc: Some(svc),
        }
    }

    fn svc(&self) -> &AppService {
        self.svc.as_ref().expect("service open")
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    fn save_path(&self, key: &ProfileKey) -> PathBuf {
        self.save_root.join(&key.steam_id).join(&key.filename)
    }

    fn write_save(&self, key: &ProfileKey, bytes: &[u8]) {
        let path = self.save_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create save parent");
        }
        fs::write(&path, bytes).expect("write save");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.svc.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn storage_stats_helpers_handle_zero_expansion_and_savings() {
    let empty = VaultStorageStats {
        active_count: 0,
        recycle_count: 0,
        restore_point_count: 0,
        raw_total_bytes: 0,
        stored_blob_bytes: 0,
        thumb_bytes: 0,
        index_bytes: 4096,
    };
    assert_eq!(empty.total_disk_bytes(), 4096);
    assert_eq!(empty.savings_percent(), 0);

    let expanded = VaultStorageStats {
        active_count: 1,
        recycle_count: 0,
        restore_point_count: 0,
        raw_total_bytes: 1_000,
        stored_blob_bytes: 1_200,
        thumb_bytes: 500,
        index_bytes: 4_096,
    };
    assert_eq!(expanded.total_disk_bytes(), 5_796);
    assert_eq!(expanded.savings_percent(), 0);

    let equal = VaultStorageStats {
        raw_total_bytes: 1_000,
        stored_blob_bytes: 1_000,
        ..expanded.clone()
    };
    assert_eq!(equal.savings_percent(), 0);

    let compressed = VaultStorageStats {
        active_count: 3,
        recycle_count: 1,
        restore_point_count: 1,
        raw_total_bytes: 10_000,
        stored_blob_bytes: 2_500,
        thumb_bytes: 1_500,
        index_bytes: 8_000,
    };
    assert_eq!(compressed.total_disk_bytes(), 12_000);
    assert_eq!(compressed.savings_percent(), 75);
}

#[test]
fn storage_stats_tracks_counts_blobs_thumbs_restore_points_deletes_and_purges() {
    let sb = Sandbox::new("stats-lifecycle");
    let key = Sandbox::key();

    // 1. Fresh empty vault: read-only, no state_version bump or events.
    let sv0 = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    assert_eq!(sb.svc().vault_dir(), sb.vault_dir);
    let s0 = sb.svc().storage_stats().expect("empty stats");
    assert_eq!(s0.active_count, 0);
    assert_eq!(s0.recycle_count, 0);
    assert_eq!(s0.restore_point_count, 0);
    assert_eq!(s0.raw_total_bytes, 0);
    assert_eq!(s0.stored_blob_bytes, 0);
    assert_eq!(s0.thumb_bytes, 0);
    assert!(s0.index_bytes > 0, "index.db should occupy non-zero bytes");
    assert_eq!(s0.total_disk_bytes(), s0.index_bytes);
    assert_eq!(s0.savings_percent(), 0);
    assert_eq!(sb.svc().state_version(), sv0);
    assert!(sb.svc().drain_events().is_empty());

    // 2. Write profile and create one manual snapshot + one auto snapshot with thumbnail.
    let save1 = compressible_save(1);
    sb.write_save(&key, &save1);
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).expect("select profile");

    let snap1 = sb
        .svc()
        .save_current(&key, false)
        .expect("manual save 1")
        .snapshot;

    let save2 = compressible_save(2);
    sb.write_save(&key, &save2);
    let thumb = fake_jpeg(2_048);
    let snap2 = match sb
        .svc()
        .auto_snapshot(&key, AutoBackupKind::Auto, Some(&thumb))
        .expect("auto save with thumb")
    {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };

    let sv_after_saves = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let s1 = sb.svc().storage_stats().expect("stats after saves");
    assert_eq!(s1.active_count, 2);
    assert_eq!(s1.recycle_count, 0);
    assert_eq!(s1.restore_point_count, 0);
    assert_eq!(
        s1.raw_total_bytes,
        (save1.len() + save2.len()) as u64
    );
    assert!(s1.stored_blob_bytes > 0);
    assert!(
        s1.stored_blob_bytes < s1.raw_total_bytes,
        "compressible saves must compress smaller than raw bytes"
    );
    assert_eq!(s1.thumb_bytes, thumb.len() as u64);
    assert!(s1.savings_percent() > 0);
    assert_eq!(
        s1.total_disk_bytes(),
        s1.stored_blob_bytes + s1.thumb_bytes + s1.index_bytes
    );
    assert_eq!(sb.svc().state_version(), sv_after_saves);
    assert!(sb.svc().drain_events().is_empty());

    // 3. Restore snap1 -> creates one active restore point (pre_restore).
    sb.svc()
        .restore(&key, snap1.id, None)
        .expect("restore snap1");
    let s2 = sb.svc().storage_stats().expect("stats after restore");
    assert_eq!(s2.active_count, 2);
    assert_eq!(s2.recycle_count, 0);
    assert_eq!(s2.restore_point_count, 1);

    // 4. Soft-delete snap2 -> moves from active to recycle; thumb & blobs stay until purge.
    sb.svc()
        .delete_snapshot(snap2.id)
        .expect("soft delete snap2");
    let s3 = sb.svc().storage_stats().expect("stats after soft delete");
    assert_eq!(s3.active_count, 1);
    assert_eq!(s3.recycle_count, 1);
    assert_eq!(s3.restore_point_count, 1);
    assert_eq!(s3.thumb_bytes, thumb.len() as u64);

    // 5. Permanently purge snap2 -> recycle drops to 0, thumb removed, raw size drops.
    sb.svc()
        .purge_snapshot(snap2.id)
        .expect("purge snap2");
    let s4 = sb.svc().storage_stats().expect("stats after purge");
    assert_eq!(s4.active_count, 1);
    assert_eq!(s4.recycle_count, 0);
    assert_eq!(s4.restore_point_count, 1);
    assert_eq!(s4.thumb_bytes, 0);
    assert!(s4.raw_total_bytes < s3.raw_total_bytes);
}

#[test]
fn storage_stats_handles_missing_blobs_and_thumbs_dirs_gracefully() {
    let mut sb = Sandbox::new("stats-missing-dirs");
    // Drop service so we can open Vault directly and delete optional subdirs.
    let vault_dir = sb.vault_dir.clone();
    sb.svc = None;

    let vault = Vault::open_with_clock(&vault_dir, Arc::new(sb.clock.clone()))
        .expect("open vault directly");
    let _ = fs::remove_dir_all(vault.blobs_dir());
    let _ = fs::remove_dir_all(vault.thumbs_dir());

    let stats = vault
        .storage_stats()
        .expect("storage_stats succeeds even when blobs/ and thumbs/ are missing");
    assert_eq!(stats.active_count, 0);
    assert_eq!(stats.recycle_count, 0);
    assert_eq!(stats.restore_point_count, 0);
    assert_eq!(stats.stored_blob_bytes, 0);
    assert_eq!(stats.thumb_bytes, 0);
    assert!(stats.index_bytes > 0);
}

/// Build a synthetic `ER0000.sl2`-shaped BND4 buffer whose primary character
/// parses cleanly with exact `level`, `playtime_secs`, `runes`, `death_count`,
/// and `area` map byte (`15` = 圣树, `21` = 幽影城).
fn synthetic_bnd4_save(
    name: &str,
    level: u32,
    playtime_secs: u32,
    runes: u32,
    death_count: u32,
    area: u8,
) -> Vec<u8> {
    let mut buf = vec![0u8; 0x19603B0];
    buf[0..4].copy_from_slice(b"BND4");

    // Slot 0 descriptor at entry 0: offset 0x300, size 0x20000.
    let slot0_off = 0x300usize;
    let slot0_sz = 0x20000u64;
    let d0 = 0x40;
    buf[d0 + 0x08..d0 + 0x10].copy_from_slice(&slot0_sz.to_le_bytes());
    buf[d0 + 0x10..d0 + 0x14].copy_from_slice(&(slot0_off as u32).to_le_bytes());

    // MapID m{area:02}_00_00_00 stored reversed at slot0 + 0x14..0x18.
    buf[slot0_off + 0x17] = area;

    // PlayerGameData at slot0 + 0x2000: 8 stats in 1..=99 summing to level + 79.
    let lv_off = slot0_off + 0x2000;
    let total_stats = level + 79;
    let base_stat = total_stats / 8;
    let rem = total_stats % 8;
    for i in 0..8u32 {
        let val = base_stat + u32::from(i < rem);
        let o = lv_off - 44 + (i as usize) * 4;
        buf[o..o + 4].copy_from_slice(&val.to_le_bytes());
    }
    let runes_memory = runes.saturating_add(1_000_000);
    buf[lv_off..lv_off + 4].copy_from_slice(&level.to_le_bytes());
    buf[lv_off + 4..lv_off + 8].copy_from_slice(&runes.to_le_bytes());
    buf[lv_off + 8..lv_off + 12].copy_from_slice(&runes_memory.to_le_bytes());

    // Death signature inside slot_body = data[slot0_off + 0x10 .. slot0_off + slot0_sz]:
    // [deaths: u32][0xFF; 4][?][0x08][>=20 zeros][0x08] at slot_body offset >= 15_000.
    let body_base = slot0_off + 0x10;
    let ff_pos = body_base + 20_000;
    buf[ff_pos - 4..ff_pos].copy_from_slice(&death_count.to_le_bytes());
    buf[ff_pos..ff_pos + 4].copy_from_slice(&[0xFF; 4]);
    buf[ff_pos + 5] = 8;
    buf[ff_pos + 30] = 8;

    // USER_DATA10 descriptor at entry 10.
    let ud10_off = 0x19003A0usize;
    let d10 = 0x40 + 10 * 0x20;
    buf[d10 + 0x10..d10 + 0x14].copy_from_slice(&(ud10_off as u32).to_le_bytes());

    // Slot 0 active flag & summary.
    buf[ud10_off + 0x1964] = 1;
    let s0 = ud10_off + 0x196E;
    let encoded_name: Vec<u8> = name
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    buf[s0..s0 + encoded_name.len()].copy_from_slice(&encoded_name);
    buf[s0 + 0x22..s0 + 0x26].copy_from_slice(&level.to_le_bytes());
    buf[s0 + 0x26..s0 + 0x2A].copy_from_slice(&playtime_secs.to_le_bytes());
    buf[s0 + 0x2A..s0 + 0x2E].copy_from_slice(&runes_memory.to_le_bytes());

    buf
}

#[test]
fn preview_restore_computes_regression_delta_with_runes_deaths_and_location() {
    let sb = Sandbox::new("delta-regression");
    let key = Sandbox::key();

    // Older save A saved as snapshot; live save progresses to B.
    let save_old = synthetic_bnd4_save("Tarnished", 100, 18_000, 20_000, 10, 15);
    let save_new = synthetic_bnd4_save("Tarnished", 150, 36_000, 88_888, 25, 21);

    sb.write_save(&key, &save_old);
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).expect("select profile");
    let snap_old = sb
        .svc()
        .save_current(&key, false)
        .expect("save older snapshot")
        .snapshot;

    sb.write_save(&key, &save_new);

    let sv_before = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let preview = sb
        .svc()
        .preview_restore(&key, snap_old.id)
        .expect("preview restore older snapshot");

    assert!(!preview.is_rebuild);
    assert!(preview.target_exists);
    let cur = preview.current.as_ref().expect("current save parsed");
    assert_eq!(cur.char_name.as_deref(), Some("Tarnished"));
    assert_eq!(cur.char_level, Some(150));
    assert_eq!(cur.playtime_secs, Some(36_000));
    assert_eq!(cur.runes, Some(88_888));
    assert_eq!(cur.death_count, Some(25));

    assert_eq!(
        preview.delta,
        Some(RestoreDelta {
            level_delta: Some(-50),
            playtime_delta_secs: Some(-18_000),
            runes_delta: Some(-68_888),
            death_delta: Some(-15),
            location_changed: true,
            is_regression: true,
        })
    );

    // Preview is strictly read-only.
    assert_eq!(sb.svc().state_version(), sv_before);
    assert!(sb.svc().drain_events().is_empty());
}

#[test]
fn preview_restore_computes_advancement_equal_and_partial_regression_deltas() {
    let sb = Sandbox::new("delta-advance-equal");
    let key = Sandbox::key();

    let save_a = synthetic_bnd4_save("Tarnished", 100, 18_000, 20_000, 10, 15);
    let save_b = synthetic_bnd4_save("Tarnished", 150, 36_000, 88_888, 25, 21);
    let save_playtime_older = synthetic_bnd4_save("Tarnished", 150, 30_000, 90_000, 25, 21);
    let save_level_older = synthetic_bnd4_save("Tarnished", 140, 40_000, 90_000, 25, 21);
    let save_runes_lower_only = synthetic_bnd4_save("Tarnished", 150, 36_000, 10_000, 20, 21);

    sb.write_save(&key, &save_b);
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).expect("select profile");
    let snap_b = sb.svc().save_current(&key, false).expect("save B").snapshot;

    sb.clock.advance_millis(1500);
    sb.write_save(&key, &save_playtime_older);
    let snap_pt_older = sb
        .svc()
        .save_current(&key, false)
        .expect("save pt older")
        .snapshot;

    sb.clock.advance_millis(1500);
    sb.write_save(&key, &save_level_older);
    let snap_lv_older = sb
        .svc()
        .save_current(&key, false)
        .expect("save lv older")
        .snapshot;

    sb.clock.advance_millis(1500);
    sb.write_save(&key, &save_runes_lower_only);
    let snap_runes_lower = sb
        .svc()
        .save_current(&key, false)
        .expect("save runes lower")
        .snapshot;

    // 1. Advancement: live save is older A, target is newer B.
    sb.write_save(&key, &save_a);
    let adv = sb.svc().preview_restore(&key, snap_b.id).expect("advance");
    assert_eq!(
        adv.delta,
        Some(RestoreDelta {
            level_delta: Some(50),
            playtime_delta_secs: Some(18_000),
            runes_delta: Some(68_888),
            death_delta: Some(15),
            location_changed: true,
            is_regression: false,
        })
    );

    // 2. Equal: live save is B, target is B.
    sb.write_save(&key, &save_b);
    let eq = sb.svc().preview_restore(&key, snap_b.id).expect("equal");
    assert_eq!(
        eq.delta,
        Some(RestoreDelta {
            level_delta: Some(0),
            playtime_delta_secs: Some(0),
            runes_delta: Some(0),
            death_delta: Some(0),
            location_changed: false,
            is_regression: false,
        })
    );

    // 3. Playtime-only regression -> is_regression = true.
    let pt_reg = sb
        .svc()
        .preview_restore(&key, snap_pt_older.id)
        .expect("playtime regression");
    assert_eq!(
        pt_reg.delta,
        Some(RestoreDelta {
            level_delta: Some(0),
            playtime_delta_secs: Some(-6_000),
            runes_delta: Some(1_112),
            death_delta: Some(0),
            location_changed: false,
            is_regression: true,
        })
    );

    // 4. Level-only regression -> is_regression = true.
    let lv_reg = sb
        .svc()
        .preview_restore(&key, snap_lv_older.id)
        .expect("level regression");
    assert_eq!(
        lv_reg.delta,
        Some(RestoreDelta {
            level_delta: Some(-10),
            playtime_delta_secs: Some(4_000),
            runes_delta: Some(1_112),
            death_delta: Some(0),
            location_changed: false,
            is_regression: true,
        })
    );

    // 5. Only runes & deaths lower while level & playtime unchanged -> NOT a regression.
    let non_reg = sb
        .svc()
        .preview_restore(&key, snap_runes_lower.id)
        .expect("non-regression rune drop");
    assert_eq!(
        non_reg.delta,
        Some(RestoreDelta {
            level_delta: Some(0),
            playtime_delta_secs: Some(0),
            runes_delta: Some(-78_888),
            death_delta: Some(-5),
            location_changed: false,
            is_regression: false,
        })
    );
}

#[test]
fn preview_restore_degrades_gracefully_for_rebuild_empty_and_unparseable_saves() {
    let sb = Sandbox::new("delta-degrade");
    let key = Sandbox::key();

    let save_valid = synthetic_bnd4_save("Tarnished", 120, 24_000, 50_000, 12, 15);
    sb.write_save(&key, &save_valid);
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).expect("select profile");
    let snap = sb
        .svc()
        .save_current(&key, false)
        .expect("save valid snapshot")
        .snapshot;

    // 1. Rebuild mode (live save missing) -> delta is None.
    fs::remove_file(sb.save_path(&key)).expect("remove live save");
    let rebuild = sb.svc().preview_restore(&key, snap.id).expect("rebuild preview");
    assert!(rebuild.is_rebuild);
    assert!(rebuild.current.is_none());
    assert!(rebuild.delta.is_none());

    // 2. Empty (0-byte) live save -> current is None, current_error is Some, delta is None.
    sb.write_save(&key, &[]);
    let empty = sb.svc().preview_restore(&key, snap.id).expect("empty preview");
    assert!(!empty.is_rebuild);
    assert!(empty.current.is_none());
    assert!(empty.current_error.is_some());
    assert!(empty.delta.is_none());

    // 3. Unparseable live save (non-BND4 bytes) -> no crash, no misleading zero deltas, not regression.
    sb.write_save(&key, &compressible_save(99));
    let unparseable = sb
        .svc()
        .preview_restore(&key, snap.id)
        .expect("unparseable preview");
    assert!(!unparseable.is_rebuild);
    let cur = unparseable.current.as_ref().expect("file was readable");
    assert_eq!(cur.char_level, None);
    assert_eq!(cur.playtime_secs, None);
    assert_eq!(cur.runes, None);
    assert_eq!(cur.death_count, None);
    assert_eq!(
        unparseable.delta,
        Some(RestoreDelta {
            level_delta: None,
            playtime_delta_secs: None,
            runes_delta: None,
            death_delta: None,
            location_changed: false,
            is_regression: false,
        })
    );
}

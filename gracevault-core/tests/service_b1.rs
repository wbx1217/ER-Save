//! Batch 1 `AppService` integration tests.
//!
//! Every test uses its own directory under
//! `<crate>/target/test-tmp/svc2-<tag>-<pid>-<n>` (a service-owned prefix, so
//! other agents' cleanup never collides with it; the OS temp directory is not
//! writable in this environment), a `FakeClock`, `read_stable_wait_ms = 0` and
//! no sleeps. Nothing here touches a real vault, save root or the registry.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::clock::{Clock, FakeClock};
use gracevault_core::service::*;
use gracevault_core::storage::{
    AppSettings, SaveMetadata, SnapshotRecord, StorageError, Vault, SCHEMA_VERSION,
};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const T0: i64 = 2_000_000_000;
const DAY: i64 = 86_400;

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

/// Deterministic pseudo-random payload (used for small save files).
fn small_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 8192];
    let mut x = seed
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(0x85EB_CA6B)
        .wrapping_add(1);
    for b in out.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    out
}

/// A save >= 1_000_000 bytes so `elden::discover_profiles_in` recognizes it as a
/// real on-disk profile. Mostly zeros so zstd compression stays fast.
fn big_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 1_000_256];
    out[..4].copy_from_slice(b"GVT1");
    out[4..8].copy_from_slice(&seed.to_le_bytes());
    let tail = small_save(seed ^ 0xA5A5_5A5A);
    out[8..8 + 512].copy_from_slice(&tail[..512]);
    out
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

struct Sandbox {
    root: PathBuf,
    vault_dir: PathBuf,
    save_root: PathBuf,
    clock: FakeClock,
    config: ServiceConfig,
    svc: Option<AppService>,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        Self::with_config(tag, |_| {})
    }

    fn with_config(tag: &str, tweak: impl FnOnce(&mut ServiceConfig)) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("svc2-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0);
        let mut config = ServiceConfig::sandbox(&vault_dir, &save_root);
        tweak(&mut config);
        let svc = AppService::open_with_clock(config.clone(), Arc::new(clock.clone()))
            .expect("open service");
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            config,
            svc: Some(svc),
        }
    }

    fn svc(&self) -> &AppService {
        self.svc.as_ref().expect("service is open")
    }

    /// The canonical profile used by most tests.
    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    /// A second profile (steam id + filename differ).
    fn key2() -> ProfileKey {
        ProfileKey::new(SID2, "ER0001.sl2")
    }

    fn save_path(&self, key: &ProfileKey) -> PathBuf {
        self.save_root.join(&key.steam_id).join(&key.filename)
    }

    fn write_save(&self, key: &ProfileKey, bytes: &[u8]) -> PathBuf {
        let path = self.save_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create save parent dir");
        }
        if let Ok(m) = fs::metadata(&path) {
            let mut perms = m.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
        }
        fs::write(&path, bytes).expect("write save file");
        path
    }

    fn remove_save(&self, key: &ProfileKey) {
        let _ = fs::remove_file(self.save_path(key));
    }

    fn set_readonly(&self, key: &ProfileKey) {
        let path = self.save_path(key);
        let mut perms = fs::metadata(&path).expect("target exists").permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).expect("set readonly");
    }

    fn is_readonly(&self, key: &ProfileKey) -> bool {
        fs::metadata(self.save_path(key))
            .expect("target exists")
            .permissions()
            .readonly()
    }

    /// Close and reopen the service (same vault/save root/clock) to verify
    /// persistence across restarts.
    fn reopen(&mut self) {
        self.svc = None;
        let svc = AppService::open_with_clock(self.config.clone(), Arc::new(self.clock.clone()))
            .expect("reopen service");
        self.svc = Some(svc);
    }

    fn close(&mut self) {
        self.svc = None;
    }

    /// Short-lived auxiliary `Vault` connection on the same vault, used only to
    /// seed automatic snapshots (`auto`/`launch`/`exit`, which have no B1
    /// service entry point yet) or to apply a storage-level fault injection.
    /// Never used while a service call is in flight.
    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let v = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&v);
        drop(v);
        out
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.svc.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Seed one snapshot directly through a short-lived `Vault` (used for
/// automatic-backup categories and shared-blob scenarios).
fn seed_snapshot(
    sb: &Sandbox,
    key: &ProfileKey,
    title: &str,
    category: &str,
    starred: bool,
    bytes: &[u8],
) -> SnapshotRecord {
    sb.with_vault(|v| {
        v.create_snapshot(
            &key.steam_id,
            &key.filename,
            title,
            category,
            starred,
            bytes,
            &SaveMetadata::default(),
            None,
            false,
        )
        .expect("seed create_snapshot")
        .expect("seed snapshot created")
    })
}

/// Save the current file as a manual snapshot, advancing the fake clock past the
/// 1500 ms cooldown first.
fn save_next(sb: &Sandbox, key: &ProfileKey, seed: u32) -> SaveOutcome {
    sb.clock.advance_millis(1500);
    sb.write_save(key, &small_save(seed));
    sb.svc().save_current(key, false).expect("save_current")
}

/// v1 written + saved as `s1` (T0), then v2 written + saved as `s2` (T0+1s).
/// The on-disk file is left at v2.
fn three_snapshots(sb: &Sandbox, key: &ProfileKey) -> (SnapshotRecord, SnapshotRecord) {
    let v1 = small_save(11);
    let v2 = small_save(22);
    sb.write_save(key, &v1);
    let s1 = sb.svc().save_current(key, false).expect("save s1").snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(key, &v2);
    let s2 = sb.svc().save_current(key, false).expect("save s2").snapshot;
    (s1, s2)
}

/// Fixture for settings pruning: profile `key` gets 1 manual + 8 unstarred
/// auto-family rows (5 auto, 2 launch, 1 exit) + 2 starred auto-family rows;
/// profile `key2` gets 1 manual + 2 unstarred auto rows.
fn seed_auto_fixture(sb: &Sandbox) -> (ProfileKey, ProfileKey) {
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    sb.svc().save_current(&key, false).expect("manual save key");
    for i in 0..5u32 {
        seed_snapshot(sb, &key, "定时备份", "auto", false, &small_save(100 + i));
    }
    for i in 0..2u32 {
        seed_snapshot(
            sb,
            &key,
            "进游戏时自动备份",
            "launch",
            false,
            &small_save(200 + i),
        );
    }
    seed_snapshot(
        sb,
        &key,
        "退游戏时自动备份",
        "exit",
        false,
        &small_save(300),
    );
    seed_snapshot(sb, &key, "定时备份", "auto", true, &small_save(400));
    seed_snapshot(sb, &key, "退游戏时自动备份", "exit", true, &small_save(401));

    let key2 = Sandbox::key2();
    // The manual-save cooldown is global (1500 ms): advance the fake clock.
    sb.clock.advance_millis(1500);
    sb.write_save(&key2, &small_save(2));
    sb.svc()
        .save_current(&key2, false)
        .expect("manual save key2");
    seed_snapshot(sb, &key2, "定时备份", "auto", false, &small_save(501));
    seed_snapshot(sb, &key2, "定时备份", "auto", false, &small_save(502));
    (key, key2)
}

fn has_snapshots_changed(events: &[ServiceEvent], key: &ProfileKey) -> bool {
    events
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { profile } if profile == key))
}

fn has_notice(events: &[ServiceEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, ServiceEvent::Notice { .. }))
}

// ===========================================================================
// Profiles
// ===========================================================================

#[test]
fn profiles_vault_only_include_deleted_and_restore_points() {
    let sb = Sandbox::new("profiles-vault-only");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    // key2: a vault-only identity that only has a deleted row (and no file).
    sb.write_save(&key2, &small_save(7));
    let s = sb.svc().save_current(&key2, false).unwrap();
    sb.svc().delete_snapshot(s.snapshot.id).unwrap();
    sb.remove_save(&key2);

    // key: on-disk save -> snapshot + active restore point, then the file is gone.
    // The manual-save cooldown is global: advance the fake clock past 1500 ms.
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &big_save(1));
    let s1 = sb.svc().save_current(&key, false).unwrap();
    sb.write_save(&key, &big_save(2));
    let restored = sb.svc().restore(&key, s1.snapshot.id, None).unwrap();
    assert!(restored.new_restore_point.is_some());
    sb.remove_save(&key);

    let profiles = sb.svc().refresh_profiles();
    assert_eq!(
        profiles.len(),
        2,
        "both vault-only identities stay listed: {profiles:?}"
    );
    assert!(
        profiles.iter().all(|p| !p.on_disk),
        "files are gone -> vault-only"
    );
    // key2 was saved first (and so became active); refresh must keep that
    // selection even though the on-disk ordering now puts key first.
    let active = sb.svc().active_profile().expect("active profile kept");
    assert_eq!(
        active.steam_id, SID2,
        "refresh keeps the valid selection (vault-only is selectable)"
    );
    assert_eq!(profiles.iter().filter(|p| p.is_active).count(), 1);
    assert!(
        profiles
            .iter()
            .find(|p| p.steam_id == SID2)
            .unwrap()
            .is_active
    );

    let p1 = profiles
        .iter()
        .find(|p| p.steam_id == SID)
        .expect("key profile");
    assert_eq!(p1.filename, FILE);
    let p2 = profiles
        .iter()
        .find(|p| p.steam_id == SID2)
        .expect("key2 profile");
    assert_eq!(p2.filename, "ER0001.sl2");

    // The deleted-only identity is selectable and its recycle-bin data is visible.
    let data2 = sb.svc().snapshot_data(&key2).unwrap();
    assert_eq!(data2.deleted.len(), 1);
    assert!(data2.restore_point.is_none());
    assert!(data2.active.is_empty());

    // The restore-point-only + snapshot identity works too.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.restore_point.is_some());
    assert_eq!(data.active.len(), 1);
    assert!(data.deleted.is_empty());

    let selected = sb.svc().select_profile(&key2).unwrap();
    assert!(selected.is_active);
    assert_eq!(selected.steam_id, SID2);
    assert!(sb
        .svc()
        .select_profile(&ProfileKey::new("76561198000000009", "ER0009.sl2"))
        .is_err());
}

#[test]
fn profiles_discover_on_disk_first_and_dedupe_case() {
    let sb = Sandbox::new("profiles-discover");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    sb.write_save(&key, &big_save(1));
    sb.write_save(&key2, &big_save(2));

    let profiles = sb.svc().refresh_profiles();
    assert_eq!(profiles.len(), 2);
    assert!(
        profiles.iter().all(|p| p.on_disk),
        "big files must be discovered on disk"
    );
    assert!(profiles.iter().all(|p| !p.is_readonly));
    assert_eq!(
        profiles.iter().filter(|p| p.is_active).count(),
        1,
        "exactly one active profile"
    );
    let active = sb
        .svc()
        .active_profile()
        .expect("active profile chosen on open/refresh");
    assert!(active.is_active && active.on_disk);
    assert_eq!(
        active.filename, profiles[0].filename,
        "first usable = newest on-disk profile"
    );

    // A case-variant key resolves to the discovered profile and must not create
    // a second profile or a differently-cased snapshot row.
    let variant = ProfileKey::new(SID, "er0000.sl2");
    let saved = sb.svc().save_current(&variant, false).unwrap();
    assert_eq!(saved.snapshot.filename, FILE);
    assert_eq!(saved.snapshot.steam_id, SID);
    sb.svc().refresh_profiles();
    let profiles2 = sb.svc().profiles();
    assert_eq!(
        profiles2.len(),
        2,
        "case variant must not create a second profile: {profiles2:?}"
    );
    assert!(profiles2.iter().all(|p| p.on_disk));
    let data = sb.svc().snapshot_data(&variant).unwrap();
    assert_eq!(data.active.len(), 1);
    assert_eq!(data.active[0].filename, FILE);
}

#[test]
fn select_profile_persists_and_refresh_does_not_steal() {
    let mut sb = Sandbox::new("profiles-select");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    // Only key2 is on disk and discoverable.
    sb.write_save(&key2, &big_save(2));
    sb.svc().refresh_profiles();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    assert_eq!(
        sb.svc().state_version(),
        0,
        "pure refresh must not bump state_version"
    );

    // key becomes a vault-only profile (small file -> not discovered, then removed).
    sb.write_save(&key, &small_save(1));
    sb.svc().save_current(&key, false).unwrap();
    sb.remove_save(&key);
    let profiles = sb.svc().refresh_profiles();
    assert_eq!(profiles.len(), 2);
    assert!(!profiles.iter().find(|p| p.steam_id == SID).unwrap().on_disk);
    assert!(
        profiles
            .iter()
            .find(|p| p.steam_id == SID2)
            .unwrap()
            .on_disk
    );
    assert_eq!(
        sb.svc().active_profile().unwrap().steam_id,
        SID2,
        "refresh must not steal the choice"
    );

    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let selected = sb.svc().select_profile(&key).unwrap();
    assert!(selected.is_active);
    assert_eq!(selected.steam_id, SID);
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "selecting bumps state_version (invalidates confirms)"
    );
    let evs = sb.svc().drain_events();
    assert!(evs
        .iter()
        .any(|e| matches!(e, ServiceEvent::ProfilesChanged)));
    let active = sb.svc().active_profile().unwrap();
    assert_eq!(active.steam_id, SID);
    assert!(active.is_active);
    let listed = sb.svc().profiles();
    assert_eq!(listed.iter().filter(|p| p.is_active).count(), 1);
    assert!(listed.iter().find(|p| p.steam_id == SID).unwrap().is_active);

    // Selecting the already-active profile is a no-op (no bump, no event).
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let again = sb.svc().select_profile(&key).unwrap();
    assert!(again.is_active);
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());

    // Background refresh after touching the other on-disk file keeps the choice.
    sb.write_save(&key2, &big_save(3));
    let after = sb.svc().refresh_profiles();
    assert_eq!(after.iter().filter(|p| p.is_active).count(), 1);
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "refresh_profiles must not bump state_version"
    );
    assert!(
        !has_notice(&sb.svc().drain_events()),
        "no fallback notice while the chosen profile is still valid"
    );

    // Selection survives a restart and is stored as camelCase JSON in ui_state.
    sb.reopen();
    let active = sb
        .svc()
        .active_profile()
        .expect("active profile after reopen");
    assert_eq!(active.steam_id, SID);
    assert_eq!(active.filename, FILE);
    assert!(active.is_active);
    sb.close();
    sb.with_vault(|v| {
        let raw = v
            .get_ui_state("active_profile")
            .unwrap()
            .expect("active_profile ui_state persisted");
        assert!(
            raw.contains("\"steamId\""),
            "ui_state JSON must use camelCase steamId: {raw}"
        );
        assert!(
            raw.contains("\"filename\""),
            "ui_state JSON must have filename: {raw}"
        );
        assert!(
            raw.contains(FILE),
            "ui_state JSON must contain the filename: {raw}"
        );
    });
}

#[test]
fn active_fallback_notifies_when_selected_profile_disappears() {
    let mut sb = Sandbox::new("profiles-fallback");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    sb.write_save(&key2, &big_save(2));
    sb.svc().refresh_profiles();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);

    sb.write_save(&key, &small_save(1));
    let s = sb.svc().save_current(&key, false).unwrap();
    sb.remove_save(&key);
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);
    let _ = sb.svc().drain_events();

    // Hard-delete key's only snapshot (undo of the save): the vault-only profile
    // disappears and the active selection falls back to the on-disk profile.
    let undone = sb.svc().undo_save(&key, s.snapshot.id).unwrap();
    assert_eq!(undone.snapshot.as_ref().map(|r| r.id), Some(s.snapshot.id));
    let fallback = sb.svc().active_profile().expect("fallback active profile");
    assert_eq!(
        fallback.steam_id, SID2,
        "must fall back to the first usable profile"
    );
    assert_eq!(fallback.filename, "ER0001.sl2");
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key));
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "events: {evs:?}"
    );
    assert!(
        has_notice(&evs),
        "fallback must be announced via Notice: {evs:?}"
    );
    assert!(
        sb.svc().profiles().iter().all(|p| p.steam_id != SID),
        "vault-only profile with no rows must be gone"
    );

    // The fallback choice is persisted.
    sb.reopen();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    assert!(
        sb.svc().snapshot_data(&key).is_err(),
        "profile with no rows/file is unknown now"
    );
}

#[test]
fn open_falls_back_when_stored_active_profile_is_gone() {
    let mut sb = Sandbox::new("open-fallback");
    let key2 = Sandbox::key2();
    sb.write_save(&key2, &big_save(2));
    sb.svc().refresh_profiles();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    sb.close();

    // Simulate a previously persisted selection whose profile no longer exists
    // (no file, no vault rows). The JSON is the contract's ui_state format.
    let stored = format!("{{\"steamId\":\"{SID}\",\"filename\":\"{FILE}\"}}");
    sb.with_vault(|v| v.set_ui_state("active_profile", &stored).unwrap());

    sb.reopen();
    let active = sb
        .svc()
        .active_profile()
        .expect("must fall back to a usable profile");
    assert_eq!(
        active.steam_id, SID2,
        "fallback = first usable (on-disk, newest)"
    );
    assert!(active.is_active);
    let evs = sb.svc().drain_events();
    assert!(has_notice(&evs), "fallback must be announced: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, .. } if title.contains("切换档案"))),
        "events: {evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "initial open must not emit a list-change event: {evs:?}"
    );

    // The fallback choice was persisted.
    sb.close();
    let persisted = sb.with_vault(|v| v.get_ui_state("active_profile").unwrap().unwrap());
    assert!(
        persisted.contains(SID2),
        "ui_state must be updated to the fallback: {persisted}"
    );
    assert!(persisted.contains("ER0001.sl2"), "ui_state: {persisted}");

    // Opening again with a valid stored choice emits no Notice and no events.
    sb.reopen();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    assert!(
        sb.svc().drain_events().is_empty(),
        "no events when the stored choice is valid"
    );
}

/// P2-7 (redteam): `elden::discover_profiles_in` swallows `read_dir` errors. A
/// transiently unreadable save root (or SteamID folder) must NOT be treated as
/// "all on-disk profiles disappeared": keep the cached list + active selection,
/// do not persist a fallback, and report a warning.
#[test]
fn refresh_profiles_keeps_cache_and_active_when_save_root_unreadable() {
    let sb = Sandbox::new("refresh-unreadable-root");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    let key3 = ProfileKey::new(SID, "ER0002.sl2");

    sb.write_save(&key, &big_save(1));
    sb.write_save(&key2, &big_save(2));
    let p0 = sb.svc().refresh_profiles();
    assert_eq!(p0.len(), 2);
    assert!(p0.iter().all(|p| p.on_disk));

    // key3 is vault-only (small file -> saved, then removed from disk).
    sb.clock.advance_millis(1500);
    sb.write_save(&key3, &small_save(3));
    sb.svc().save_current(&key3, false).unwrap();
    sb.remove_save(&key3);
    let p1 = sb.svc().refresh_profiles();
    assert_eq!(p1.len(), 3);
    assert!(p1
        .iter()
        .any(|p| p.steam_id == SID && p.filename == "ER0002.sl2" && !p.on_disk));

    sb.svc().select_profile(&key2).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    let cached_keys: Vec<(String, String, bool, bool)> = sb
        .svc()
        .profiles()
        .iter()
        .map(|p| {
            (
                p.steam_id.clone(),
                p.filename.clone(),
                p.on_disk,
                p.is_active,
            )
        })
        .collect();
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let active_before = sb.with_vault(|v| v.get_ui_state("active_profile").unwrap().unwrap());
    assert!(
        active_before.contains(SID2) && active_before.contains("ER0001.sl2"),
        "ui_state: {active_before}"
    );

    // Simulate a transiently unreadable save root: replace the directory with a
    // regular file (`read_dir` fails with a non-NotFound error, stable on Windows).
    let backup = sb.root.join("EldenRing.saved");
    fs::rename(&sb.save_root, &backup).unwrap();
    fs::write(&sb.save_root, b"not a directory").unwrap();

    let returned = sb.svc().refresh_profiles();
    let after_keys: Vec<(String, String, bool, bool)> = returned
        .iter()
        .map(|p| {
            (
                p.steam_id.clone(),
                p.filename.clone(),
                p.on_disk,
                p.is_active,
            )
        })
        .collect();
    assert_eq!(
        after_keys, cached_keys,
        "unreadable save root must not replace the cached profile list"
    );
    assert_eq!(
        sb.svc().profiles().len(),
        3,
        "cached profiles are preserved"
    );
    let active = sb
        .svc()
        .active_profile()
        .expect("active selection preserved");
    assert_eq!(
        active.steam_id, SID2,
        "a failed scan must not steal the active selection"
    );
    assert_eq!(active.filename, "ER0001.sl2");
    let evs = sb.svc().drain_events();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "failed scan must not emit ProfilesChanged: {evs:?}"
    );
    assert!(
        !has_notice(&evs),
        "failed scan must not emit a fallback Notice: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("刷新档案列表失败") || w.contains("无法完整读取存档目录")),
        "warnings: {warns:?}"
    );
    let persisted = sb.with_vault(|v| v.get_ui_state("active_profile").unwrap().unwrap());
    assert_eq!(
        persisted, active_before,
        "failed scan must not persist a new active profile"
    );

    // A SteamID subfolder that becomes unreadable is also a scan failure (not
    // "that profile disappeared").
    fs::remove_file(&sb.save_root).unwrap();
    fs::rename(&backup, &sb.save_root).unwrap();
    let restored = sb.svc().refresh_profiles();
    assert_eq!(restored.len(), 3, "root readable again -> scan succeeds");
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    let _ = sb.svc().take_warnings();
    let _ = sb.svc().drain_events();

    let sid2_dir = sb.save_root.join(SID2);
    let sid2_backup = sb.root.join("sid2.saved");
    fs::rename(&sid2_dir, &sid2_backup).unwrap();
    fs::write(&sid2_dir, b"not a directory").unwrap();
    let returned = sb.svc().refresh_profiles();
    assert_eq!(
        returned.len(),
        3,
        "unreadable SteamID folder must keep the cache"
    );
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("刷新档案列表失败") || w.contains("无法完整读取存档目录")),
        "warnings: {warns:?}"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged))
            && !has_notice(&evs),
        "events: {evs:?}"
    );
    assert_eq!(
        sb.with_vault(|v| v.get_ui_state("active_profile").unwrap().unwrap()),
        active_before,
        "unreadable SteamID folder must not persist a fallback active"
    );

    // Restore the folder: the next refresh succeeds and keeps the selection.
    fs::remove_file(&sid2_dir).unwrap();
    fs::rename(&sid2_backup, &sid2_dir).unwrap();
    let returned = sb.svc().refresh_profiles();
    assert_eq!(returned.len(), 3);
    assert_eq!(returned.iter().filter(|p| p.is_active).count(), 1);
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    assert!(
        returned
            .iter()
            .find(|p| p.steam_id == SID2)
            .unwrap()
            .on_disk
    );
    assert!(
        !has_notice(&sb.svc().drain_events()),
        "selection stayed valid; no fallback notice"
    );
}

// ===========================================================================
// Save / undo-save
// ===========================================================================

#[test]
fn save_current_cooldown_boundaries_1500ms() {
    let sb = Sandbox::new("save-cooldown");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));

    let first = sb.svc().save_current(&key, false).unwrap();
    assert_eq!(first.snapshot.title, "手动保存");
    assert_eq!(first.snapshot.category, "manual");
    assert!(!first.starred);
    assert!(!first.snapshot.starred);
    assert!(!first.snapshot.deleted);
    assert_eq!(first.state_version, 1);
    assert_eq!(sb.svc().state_version(), 1);
    let evs1 = sb.svc().drain_events();
    assert_eq!(
        evs1.iter()
            .filter(|e| matches!(e, ServiceEvent::SnapshotsChanged { profile } if *profile == key))
            .count(),
        1,
        "one SnapshotsChanged for the first successful save: {evs1:?}"
    );

    // 0 ms later -> RateLimited
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::RateLimited);
    assert!(err.message.contains("频繁"), "message: {}", err.message);

    // 1499 ms -> still RateLimited, nothing created, no event, no bump
    sb.clock.advance_millis(1499);
    let err = sb.svc().save_current(&key, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::RateLimited);
    assert_eq!(sb.svc().state_version(), 1);
    assert!(
        sb.svc().drain_events().is_empty(),
        "rate-limited attempts must not emit SnapshotsChanged"
    );

    // Exactly 1500 ms -> allowed; starred save keeps title "手动保存".
    sb.clock.advance_millis(1);
    let second = sb.svc().save_current(&key, true).unwrap();
    assert!(second.starred);
    assert!(second.snapshot.starred);
    assert_eq!(second.snapshot.title, "手动保存");
    assert_eq!(second.state_version, 2);

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 2);
    assert_eq!(
        data.active[0].id, second.snapshot.id,
        "newest save is first"
    );
    let evs = sb.svc().drain_events();
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, ServiceEvent::SnapshotsChanged { profile } if *profile == key))
            .count(),
        1,
        "one SnapshotsChanged for the second successful save: {evs:?}"
    );
}

#[test]
fn save_current_read_failures_do_not_create_snapshot() {
    let sb = Sandbox::new("save-read-fail");
    let key = Sandbox::key();

    // Missing file -> CurrentUnreadable, no snapshot.
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::CurrentUnreadable);
    assert!(
        err.message.contains("未创建快照"),
        "message: {}",
        err.message
    );

    // Empty file -> CurrentUnreadable, and it did not start the cooldown.
    sb.write_save(&key, b"");
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::CurrentUnreadable);
    assert!(
        err.message.contains("0 字节") || err.message.contains("为空"),
        "message: {}",
        err.message
    );

    // Immediately after the failed attempts a valid save succeeds (no cooldown consumed).
    sb.write_save(&key, &small_save(3));
    let ok = sb.svc().save_current(&key, false).unwrap();
    assert_eq!(ok.state_version, 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 1);
    assert_eq!(data.active[0].raw_size as usize, small_save(3).len());
    assert_eq!(data.active[0].raw_hash, hash(&small_save(3)));

    // Unreadable current save (path is a directory) after the cooldown elapsed.
    sb.clock.advance_millis(1500);
    sb.remove_save(&key);
    fs::create_dir_all(sb.save_path(&key)).unwrap();
    let _ = sb.svc().drain_events();
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::CurrentUnreadable);
    assert_eq!(sb.svc().state_version(), 1);
    assert_eq!(
        sb.svc().snapshot_data(&key).unwrap().active.len(),
        1,
        "failed save must not add rows"
    );
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })));
    let _ = fs::remove_dir_all(sb.save_path(&key));
}

#[test]
fn save_star_and_undo_save_hard_deletes_only_that_snapshot() {
    let sb = Sandbox::new("undo-save");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let saved = sb.svc().save_current(&key, true).unwrap();
    let id = saved.snapshot.id;
    assert!(saved.starred && saved.snapshot.starred);

    // An automatic backup row appears after the save: undo must only remove the
    // saved manual row and leave the other snapshot untouched.
    let auto_row = seed_snapshot(&sb, &key, "定时备份", "auto", false, &small_save(99));
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), 2);

    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let undone = sb.svc().undo_save(&key, id).unwrap();
    assert_eq!(undone.snapshot.as_ref().map(|r| r.id), Some(id));
    let rec = undone.snapshot.as_ref().unwrap();
    assert_eq!(rec.title, "手动保存");
    assert!(rec.starred);
    assert_eq!(undone.state_version, sv + 1);

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 1);
    assert_eq!(
        data.active[0].id, auto_row.id,
        "other snapshots must not be touched"
    );
    assert!(
        data.deleted.is_empty(),
        "undo_save must never put the snapshot into the recycle bin"
    );
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(sb.svc().get_snapshot(auto_row.id).unwrap().id, auto_row.id);

    // Tombstone ledger records the hard-deleted id + raw hash.
    let tomb =
        fs::read_to_string(sb.vault_dir.join("purge-tombstones.jsonl")).expect("tombstone ledger");
    assert!(
        tomb.contains(&format!("\"id\":{id}")),
        "tombstone must record id {id}: {tomb}"
    );
    assert!(
        tomb.contains(&saved.snapshot.raw_hash),
        "tombstone must record the raw hash: {tomb}"
    );

    // Token is consumed: a second undo of the same id is UndoInvalid.
    assert_eq!(
        sb.svc().undo_save(&key, id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
    // Undo with no token at all is UndoInvalid too.
    assert_eq!(
        sb.svc().undo_save(&key, auto_row.id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));

    // The hard delete is not resurrected by reopening the vault.
    let mut sb = sb;
    sb.reopen();
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), 1);
}

#[test]
fn undo_save_rejects_modified_starred_deleted_or_stale_token() {
    let sb = Sandbox::new("undo-save-invalid");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    // 1) Note modified -> UndoInvalid, row stays.
    let s1 = save_next(&sb, &key, 31);
    sb.svc().set_note(s1.snapshot.id, "已命名").unwrap();
    let err = sb.svc().undo_save(&key, s1.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(err.message.contains("备注"), "message: {}", err.message);
    assert!(
        sb.svc().get_snapshot(s1.snapshot.id).is_ok(),
        "failed undo must not delete anything"
    );

    // 2) Star toggled after an unstarred save -> UndoInvalid.
    let s2 = save_next(&sb, &key, 32);
    sb.svc().toggle_star(s2.snapshot.id).unwrap();
    let err = sb.svc().undo_save(&key, s2.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(sb.svc().get_snapshot(s2.snapshot.id).is_ok());

    // 3) Starred save then unstarred -> UndoInvalid (token.starred = true).
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &small_save(33));
    let s3 = sb.svc().save_current(&key, true).unwrap();
    assert!(s3.snapshot.starred);
    sb.svc().toggle_star(s3.snapshot.id).unwrap();
    let err = sb.svc().undo_save(&key, s3.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(sb.svc().get_snapshot(s3.snapshot.id).is_ok());

    // 4) Saved row was manually deleted (now in the recycle bin) -> UndoInvalid.
    let s4 = save_next(&sb, &key, 34);
    sb.svc().delete_snapshot(s4.snapshot.id).unwrap();
    let err = sb.svc().undo_save(&key, s4.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(
        sb.svc().get_snapshot(s4.snapshot.id).unwrap().deleted,
        "deleted row is left in the recycle bin"
    );

    // 5) Stale token: only the most recent save can be undone.
    let s5 = save_next(&sb, &key, 35);
    let s6 = save_next(&sb, &key, 36);
    let err = sb.svc().undo_save(&key, s5.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(sb.svc().get_snapshot(s5.snapshot.id).is_ok());
    let ok = sb.svc().undo_save(&key, s6.snapshot.id).unwrap();
    assert_eq!(ok.snapshot.as_ref().map(|r| r.id), Some(s6.snapshot.id));

    // 6) Wrong profile key -> UndoInvalid; the right key still works afterwards.
    let s7 = save_next(&sb, &key, 37);
    let err = sb.svc().undo_save(&key2, s7.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    let ok = sb.svc().undo_save(&key, s7.snapshot.id).unwrap();
    assert_eq!(ok.snapshot.as_ref().map(|r| r.id), Some(s7.snapshot.id));

    // 7) Title changed through the storage layer -> UndoInvalid.
    let s8 = save_next(&sb, &key, 38);
    sb.with_vault(|v| v.rename_snapshot(s8.snapshot.id, "被改标题").unwrap());
    let err = sb.svc().undo_save(&key, s8.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(err.message.contains("标题"), "message: {}", err.message);
    assert!(sb.svc().get_snapshot(s8.snapshot.id).is_ok());

    // 8) Unknown id -> UndoInvalid.
    let err = sb.svc().undo_save(&key, 987_654).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
}

/// P2-2 (redteam S4): the undo-save token must be invalidated by a state change
/// of the saved snapshot — delete -> rescue / delete -> undo-delete must never
/// let a stale save-undo hard-delete the item the user just restored. Star/note
/// edits also invalidate it permanently (even if reverted).
#[test]
fn undo_save_token_invalidated_by_delete_rescue_undo_delete_and_state_changes() {
    let sb = Sandbox::new("undo-save-token-lifecycle");
    let key = Sandbox::key();

    // (a) save -> delete -> rescue -> old save-undo must NOT hard-delete the rescued item.
    let s1 = save_next(&sb, &key, 1);
    sb.svc().delete_snapshot(s1.snapshot.id).unwrap();
    let rescued = sb.svc().rescue_snapshot(s1.snapshot.id).unwrap();
    assert!(!rescued.snapshot.deleted);
    assert_eq!(rescued.snapshot.category, "manual");
    let err = sb.svc().undo_save(&key, s1.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid, "message: {}", err.message);
    let still = sb
        .svc()
        .get_snapshot(s1.snapshot.id)
        .expect("rescued snapshot must NOT be hard-deleted by a stale save-undo");
    assert!(
        !still.deleted,
        "stale undo_save must not delete the rescued snapshot"
    );
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .active
        .iter()
        .any(|s| s.id == s1.snapshot.id));

    // (b) save -> delete -> undo_delete -> old save-undo must be UndoInvalid and keep the row.
    let s2 = save_next(&sb, &key, 2);
    sb.svc().delete_snapshot(s2.snapshot.id).unwrap();
    let und = sb.svc().undo_delete(s2.snapshot.id).unwrap();
    assert!(!und.snapshot.deleted);
    let err = sb.svc().undo_save(&key, s2.snapshot.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid, "message: {}", err.message);
    assert!(
        sb.svc().get_snapshot(s2.snapshot.id).is_ok(),
        "undo-deleted row must stay"
    );
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .active
        .iter()
        .any(|s| s.id == s2.snapshot.id));

    // (c) save -> delete -> purge -> undo_save is UndoInvalid.
    let s3 = save_next(&sb, &key, 3);
    sb.svc().delete_snapshot(s3.snapshot.id).unwrap();
    sb.svc().purge_snapshot(s3.snapshot.id).unwrap();
    assert_eq!(
        sb.svc().undo_save(&key, s3.snapshot.id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
    assert_eq!(
        sb.svc().get_snapshot(s3.snapshot.id).unwrap_err().kind,
        ErrorKind::NotFound
    );

    // (d) a delete of a DIFFERENT snapshot does not invalidate the current save token.
    let other = save_next(&sb, &key, 4);
    sb.svc().delete_snapshot(s2.snapshot.id).unwrap(); // different id
    let ok = sb.svc().undo_save(&key, other.snapshot.id).unwrap();
    assert_eq!(ok.snapshot.as_ref().map(|r| r.id), Some(other.snapshot.id));
    assert_eq!(
        sb.svc().get_snapshot(other.snapshot.id).unwrap_err().kind,
        ErrorKind::NotFound
    );

    // (e) any state change invalidates the token even if it is later reverted:
    // star toggled back and note set-then-cleared must not resurrect the undo.
    let s5 = save_next(&sb, &key, 5);
    assert!(sb.svc().toggle_star(s5.snapshot.id).unwrap().starred);
    assert!(!sb.svc().toggle_star(s5.snapshot.id).unwrap().starred);
    let err = sb.svc().undo_save(&key, s5.snapshot.id).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::UndoInvalid,
        "star toggle (even reverted) invalidates the save token: {}",
        err.message
    );
    assert!(
        sb.svc().get_snapshot(s5.snapshot.id).is_ok(),
        "row must not be hard-deleted"
    );

    let s6 = save_next(&sb, &key, 6);
    assert_eq!(
        sb.svc().set_note(s6.snapshot.id, "临时备注").unwrap().note,
        "临时备注"
    );
    assert_eq!(sb.svc().set_note(s6.snapshot.id, "").unwrap().note, "");
    let err = sb.svc().undo_save(&key, s6.snapshot.id).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::UndoInvalid,
        "note change (even cleared) invalidates the save token: {}",
        err.message
    );
    assert!(
        sb.svc().get_snapshot(s6.snapshot.id).is_ok(),
        "row must not be hard-deleted"
    );
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .active
        .iter()
        .any(|s| s.id == s6.snapshot.id));
}

/// P2-3 (redteam S3): soft delete committed + physical purge failed. The row is
/// in the recycle bin, the token is cleared, and the error must say to finish
/// from the recycle bin (not "retry later" — retrying undo_save is UndoInvalid).
#[test]
fn undo_save_purge_failure_reports_recycle_bin_and_clears_token() {
    let sb = Sandbox::new("undo-save-purge-fail");
    let key = Sandbox::key();
    let saved = save_next(&sb, &key, 1);
    let id = saved.snapshot.id;

    // Make the tombstone ledger unwritable: the pre-delete append fails, so the
    // soft delete commits but the physical purge fails.
    let tomb_path = sb.vault_dir.join("purge-tombstones.jsonl");
    fs::create_dir_all(&tomb_path).unwrap();
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let err = sb.svc().undo_save(&key, id).unwrap_err();
    assert!(
        matches!(err.kind, ErrorKind::Io | ErrorKind::Storage),
        "kind: {:?}, message: {}",
        err.kind,
        err.message
    );
    assert!(
        err.message.contains("已移入回收站"),
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains("请在回收站中彻底删除"),
        "message must direct the user to the recycle bin: {}",
        err.message
    );
    assert!(
        !err.message.contains("稍后重试"),
        "must not suggest retrying undo_save (the token is cleared): {}",
        err.message
    );
    assert!(
        err.message.contains("不会自动重试"),
        "message: {}",
        err.message
    );
    assert_eq!(err.warnings, vec![format!("快照 #{id} 当前位于回收站")]);
    assert!(err.new_restore_point_id.is_none() && err.demoted_restore_point_ids.is_empty());

    // The soft delete committed: the row is in the recycle bin, not in active.
    let row = sb
        .svc()
        .get_snapshot(id)
        .expect("row still exists in the recycle bin");
    assert!(row.deleted, "soft delete committed");
    assert_eq!(row.deleted_at, sb.clock.now_secs());
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.active.is_empty());
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![id]
    );
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "the committed soft delete is reflected"
    );
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("已移入回收站，但物理删除失败")),
        "warnings: {warns:?}"
    );

    // Token was cleared: retrying undo_save is UndoInvalid (not a purge retry).
    let retry = sb.svc().undo_save(&key, id).unwrap_err();
    assert_eq!(
        retry.kind,
        ErrorKind::UndoInvalid,
        "message: {}",
        retry.message
    );
    assert!(
        sb.svc().get_snapshot(id).unwrap().deleted,
        "retry must not delete the row"
    );

    // The user can finish from the recycle bin once the ledger is usable again.
    fs::remove_dir_all(&tomb_path).unwrap();
    let purged = sb.svc().purge_snapshot(id).unwrap();
    assert_eq!(purged.purged_id, id);
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    // That was the only row of this vault-only profile (the synthetic 8 KB file
    // is below the on-disk discovery threshold), so the profile is dropped too.
    assert_eq!(
        sb.svc().snapshot_data(&key).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(sb.svc().profiles().iter().all(|p| p.steam_id != SID));
}

// ===========================================================================
// Note / star / lookups
// ===========================================================================

#[test]
fn note_boundary_trim_clear_and_restore_point_allowed() {
    let sb = Sandbox::new("note");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let saved = sb.svc().save_current(&key, false).unwrap();
    let id = saved.snapshot.id;

    // 40 Unicode scalars (Chinese, 3 bytes each) pass; 41 are rejected.
    let ok40: String = "备".repeat(40);
    assert_eq!(ok40.chars().count(), 40);
    assert!(ok40.len() > 40, "must count chars, not bytes");
    let note40 = sb.svc().set_note(id, &ok40).unwrap();
    assert_eq!(note40.note, ok40);
    assert_eq!(
        note40.title, "手动保存",
        "note must never overwrite the title"
    );

    let too_long: String = "备".repeat(41);
    let err = sb.svc().set_note(id, &too_long).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(err.message.contains("40"), "message: {}", err.message);
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap().note,
        ok40,
        "rejected note must not overwrite"
    );

    // Trim + clear.
    let trimmed = sb.svc().set_note(id, "  我的备注  ").unwrap();
    assert_eq!(trimmed.note, "我的备注");
    assert_eq!(trimmed.title, "手动保存");
    let cleared = sb.svc().set_note(id, "   ").unwrap();
    assert_eq!(cleared.note, "");
    assert_eq!(cleared.title, "手动保存");

    // Deleted rows cannot be edited (note stays empty).
    sb.svc().delete_snapshot(id).unwrap();
    let err = sb.svc().set_note(id, "回收站里不能改名").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert_eq!(sb.svc().get_snapshot(id).unwrap().note, "");

    // Restore points can be named; title stays "还原前自动保护".
    sb.svc().rescue_snapshot(id).unwrap();
    sb.write_save(&key, &small_save(2));
    let outcome = sb.svc().restore(&key, id, None).unwrap();
    let rp = outcome.new_restore_point.unwrap();
    assert_eq!(rp.title, "还原前自动保护");
    let named = sb.svc().set_note(rp.id, "打Boss前").unwrap();
    assert_eq!(named.note, "打Boss前");
    assert_eq!(named.title, "还原前自动保护");
    assert_eq!(named.category, "pre_restore");
    assert!(!named.deleted);

    // Unknown id -> NotFound; a 41-char note on an unknown id still reports the
    // input error first (validation before lookup).
    assert_eq!(
        sb.svc().set_note(555_555, "x").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().set_note(id, &too_long).unwrap_err().kind,
        ErrorKind::InvalidInput
    );
}

#[test]
fn toggle_star_rejects_restore_point_and_deleted() {
    let sb = Sandbox::new("star");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let s1 = sb.svc().save_current(&key, false).unwrap();
    let id = s1.snapshot.id;

    let starred = sb.svc().toggle_star(id).unwrap();
    assert!(starred.starred);
    let unstarred = sb.svc().toggle_star(id).unwrap();
    assert!(!unstarred.starred);
    assert_eq!(sb.svc().get_snapshot(id).unwrap().starred, false);

    // Restore points are rejected and stay unstarred.
    sb.write_save(&key, &small_save(2));
    let rp = sb
        .svc()
        .restore(&key, id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    let err = sb.svc().toggle_star(rp.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(!sb.svc().get_snapshot(rp.id).unwrap().starred);

    // Deleted rows are rejected.
    sb.svc().delete_snapshot(id).unwrap();
    let err = sb.svc().toggle_star(id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(!sb.svc().get_snapshot(id).unwrap().starred);

    // Unknown id -> NotFound.
    assert_eq!(
        sb.svc().toggle_star(424_242).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[test]
fn snapshot_data_and_get_snapshot_unknown_and_invalid_keys() {
    let sb = Sandbox::new("keys");
    let unknown = ProfileKey::new("76561198000000009", "ER0009.sl2");
    assert_eq!(
        sb.svc().snapshot_data(&unknown).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().get_snapshot(12_345).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().select_profile(&unknown).unwrap_err().kind,
        ErrorKind::NotFound
    );

    // Path traversal / reserved names / trailing dot or space / wildcards are rejected.
    let bad_keys = [
        ProfileKey::new("123", FILE),
        ProfileKey::new("7656119800000000x", FILE),
        ProfileKey::new(SID, "../ER0000.sl2"),
        ProfileKey::new(SID, "sub/ER0000.sl2"),
        ProfileKey::new(SID, "sub\\ER0000.sl2"),
        ProfileKey::new(SID, "ER0000.sl2."),
        ProfileKey::new(SID, "ER0000.sl2 "),
        ProfileKey::new(SID, "CON.sl2"),
        ProfileKey::new(SID, "nul"),
        ProfileKey::new(SID, ""),
        ProfileKey::new(SID, "ER0000.sl2:stream"),
        ProfileKey::new(SID, "ER*.sl2"),
        ProfileKey::new(SID, "ER0000.sl2\0"),
    ];
    for bad in &bad_keys {
        assert_eq!(
            sb.svc().snapshot_data(bad).unwrap_err().kind,
            ErrorKind::InvalidInput,
            "bad key: {bad:?}"
        );
        assert_eq!(
            sb.svc().save_current(bad, false).unwrap_err().kind,
            ErrorKind::InvalidInput,
            "save with bad key: {bad:?}"
        );
        assert_eq!(
            sb.svc().restore(bad, 1, None).unwrap_err().kind,
            ErrorKind::InvalidInput,
            "restore with bad key: {bad:?}"
        );
        assert_eq!(
            sb.svc().undo_restore(bad, 1, None).unwrap_err().kind,
            ErrorKind::InvalidInput,
            "undo_restore with bad key: {bad:?}"
        );
    }

    // A valid identity whose file is missing is not a traversal: save reports
    // CurrentUnreadable and nothing escapes the save root.
    let missing = ProfileKey::new(SID, "ER9999.sl2");
    assert_eq!(
        sb.svc().save_current(&missing, false).unwrap_err().kind,
        ErrorKind::CurrentUnreadable
    );
    assert!(!sb.root.join("ER9999.sl2").exists());
    assert!(!sb.save_root.join("ER9999.sl2").exists());
    // Nothing was written outside the root by the rejected traversal keys.
    assert!(!sb.root.join("evil.sl2").exists());
    assert!(!sb.root.parent().unwrap().join("evil.sl2").exists());
}

// ===========================================================================
// Restore state machine
// ===========================================================================

#[test]
fn restore_normal_creates_rp_demotes_old_and_writes_target() {
    let sb = Sandbox::new("restore-normal");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);
    let v1 = small_save(11);
    let v2 = small_save(22);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // --- preview: read-only, nothing changes
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert_eq!(preview.target.id, s1.id);
    assert_eq!(preview.target.title, "手动保存");
    assert!(preview.target_exists);
    assert!(!preview.target_is_restore_point);
    assert!(!preview.is_rebuild);
    assert!(preview.existing_restore_point.is_none());
    let cur = preview.current.as_ref().expect("current save preview");
    assert!(cur.modified_at > 0);
    assert!(
        cur.char_name.is_none(),
        "synthetic save has no parsable character"
    );
    assert!(cur.char_level.is_none());
    assert!(preview.current_error.is_none());
    assert_eq!(preview.state_version, sv);
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "preview must not bump state_version"
    );
    assert!(
        sb.svc().drain_events().is_empty(),
        "preview must not emit events"
    );

    // --- restore with matching confirm
    let confirm = RestoreConfirm {
        target_exists: preview.target_exists,
        state_version: preview.state_version,
    };
    let out = sb.svc().restore(&key, s1.id, Some(&confirm)).unwrap();
    assert_eq!(out.target.id, s1.id);
    assert!(!out.target_was_missing);
    assert!(!out.target_was_restore_point);
    assert!(!out.rebuilt);
    assert!(out.demoted_restore_point_ids.is_empty());
    assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
    let rp1 = out.new_restore_point.clone().expect("new restore point");
    assert_eq!(rp1.title, "还原前自动保护");
    assert_eq!(rp1.category, "pre_restore");
    assert!(!rp1.deleted);
    assert_eq!(rp1.seq_num, 0);
    assert!(!rp1.starred);
    assert_eq!(
        rp1.raw_hash,
        hash(&v2),
        "RP must hold the pre-restore current save"
    );
    assert_eq!(rp1.raw_size as usize, v2.len());
    assert_eq!(out.active_restore_point_id, Some(rp1.id));
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "target now holds the snapshot bytes"
    );
    assert_eq!(out.target.raw_hash, hash(&v1));

    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key));
    assert!(!evs
        .iter()
        .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")));

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp1.id));
    assert!(
        data.deleted.is_empty(),
        "no old active RP existed -> nothing demoted"
    );
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s2.id, s1.id],
        "active snapshots keep their order; restore does not consume the target"
    );
}

#[test]
fn restore_second_time_demotes_old_rp_and_restore_point_roundtrip() {
    let sb = Sandbox::new("restore-roundtrip");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);
    let v1 = small_save(11);
    let v2 = small_save(22);

    // Restore #1: rp1 holds v2 (current), file becomes v1.
    let r1 = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp1 = r1.new_restore_point.clone().unwrap();
    assert_eq!(rp1.raw_hash, hash(&v2));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);

    // Restore #2 (to s2) while the current file is v1: rp2 holds v1, rp1 is
    // demoted into the recycle bin; only one active restore point remains.
    let preview2 = sb.svc().preview_restore(&key, s2.id).unwrap();
    assert_eq!(
        preview2.existing_restore_point.as_ref().map(|r| r.id),
        Some(rp1.id)
    );
    let confirm2 = RestoreConfirm {
        target_exists: preview2.target_exists,
        state_version: preview2.state_version,
    };
    let r2 = sb.svc().restore(&key, s2.id, Some(&confirm2)).unwrap();
    let rp2 = r2.new_restore_point.clone().unwrap();
    assert_ne!(rp2.id, rp1.id);
    assert_eq!(
        rp2.raw_hash,
        hash(&v1),
        "new RP holds v1 (current at that moment)"
    );
    assert_eq!(r2.demoted_restore_point_ids, vec![rp1.id]);
    assert_eq!(r2.active_restore_point_id, Some(rp2.id));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2.id));
    assert_eq!(data.deleted.len(), 1, "the old RP moved to the recycle bin");
    let demoted = &data.deleted[0];
    assert_eq!(demoted.id, rp1.id);
    assert!(demoted.deleted);
    assert_eq!(demoted.category, "pre_restore");
    assert_eq!(demoted.title, "还原前自动保护");
    assert_eq!(demoted.deleted_at, sb.clock.now_secs());
    assert_eq!(
        data.active
            .iter()
            .filter(|s| s.category == "pre_restore")
            .count(),
        0,
        "restore points never appear in the active list"
    );

    // Restore the active restore point itself: target rp2 (bytes = v1).
    let preview3 = sb.svc().preview_restore(&key, rp2.id).unwrap();
    assert!(preview3.target_is_restore_point);
    assert!(!preview3.is_rebuild);
    assert_eq!(
        preview3.existing_restore_point.as_ref().map(|r| r.id),
        Some(rp2.id)
    );
    let confirm3 = RestoreConfirm {
        target_exists: true,
        state_version: preview3.state_version,
    };
    let r3 = sb.svc().restore(&key, rp2.id, Some(&confirm3)).unwrap();
    assert!(r3.target_was_restore_point);
    let rp3 = r3.new_restore_point.clone().unwrap();
    assert_eq!(
        rp3.raw_hash,
        hash(&v2),
        "new RP holds v2 (current before restoring the RP)"
    );
    assert_eq!(r3.demoted_restore_point_ids, vec![rp2.id]);
    assert_eq!(
        r3.target.id, rp2.id,
        "outcome.target is the pre-validated target record"
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "restoring the RP wrote its bytes v1 back"
    );

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp3.id));
    assert_eq!(data.deleted.len(), 2);
    assert!(data.deleted.iter().any(|r| r.id == rp1.id && r.deleted));
    assert!(data.deleted.iter().any(|r| r.id == rp2.id && r.deleted));
    assert_eq!(data.active.len(), 2, "s1 and s2 stay in the active list");
}

#[test]
fn restore_rebuild_missing_target_keeps_existing_rp_and_no_rp_case() {
    let sb = Sandbox::new("restore-rebuild");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);
    let v2 = small_save(22);

    // Establish an active RP rp1 (content v2); file becomes v1.
    let r = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp1 = r.new_restore_point.clone().unwrap();

    // Delete the current save file -> target is missing -> rebuild.
    sb.remove_save(&key);
    let preview = sb.svc().preview_restore(&key, s2.id).unwrap();
    assert!(preview.is_rebuild);
    assert!(!preview.target_exists);
    assert!(preview.current.is_none());
    assert!(
        preview.current_error.is_none(),
        "no current save -> no read error"
    );
    assert_eq!(
        preview.existing_restore_point.as_ref().map(|x| x.id),
        Some(rp1.id)
    );
    assert_eq!(preview.target_is_restore_point, false);
    let sv = sb.svc().state_version();
    let confirm = RestoreConfirm {
        target_exists: false,
        state_version: preview.state_version,
    };
    let out = sb.svc().restore(&key, s2.id, Some(&confirm)).unwrap();
    assert!(out.rebuilt);
    assert!(out.target_was_missing);
    assert!(!out.target_was_restore_point);
    assert!(
        out.new_restore_point.is_none(),
        "rebuild must not create a restore point"
    );
    assert!(
        out.demoted_restore_point_ids.is_empty(),
        "rebuild must not demote the existing RP"
    );
    assert_eq!(out.active_restore_point_id, Some(rp1.id));
    assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v2,
        "rebuilt file holds the target bytes"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.restore_point.as_ref().map(|x| x.id),
        Some(rp1.id),
        "existing RP stays active"
    );
    assert!(
        data.deleted.is_empty(),
        "rebuild must not touch the recycle bin"
    );
    assert_eq!(data.active.len(), 2);
    assert_eq!(data.restore_point.as_ref().unwrap().deleted, false);

    // A rebuilt profile with NO existing restore point reports active_restore_point_id = None.
    let key2 = Sandbox::key2();
    sb.clock.advance_millis(1500);
    sb.write_save(&key2, &small_save(31));
    let k2s1 = sb.svc().save_current(&key2, false).unwrap().snapshot;
    sb.remove_save(&key2);
    let preview2 = sb.svc().preview_restore(&key2, k2s1.id).unwrap();
    assert!(preview2.is_rebuild);
    assert!(preview2.existing_restore_point.is_none());
    let out2 = sb.svc().restore(&key2, k2s1.id, None).unwrap();
    assert!(out2.rebuilt);
    assert!(out2.new_restore_point.is_none());
    assert_eq!(out2.active_restore_point_id, None);
    assert!(out2.demoted_restore_point_ids.is_empty());
    assert_eq!(fs::read(sb.save_path(&key2)).unwrap(), small_save(31));
    let data2 = sb.svc().snapshot_data(&key2).unwrap();
    assert!(data2.restore_point.is_none());
    assert!(data2.deleted.is_empty());
}

/// P1 (redteam S1, rebuild): after a rebuild writes the save file back, the
/// profile cache must immediately report `on_disk = true`, a real `modified_at`
/// and emit `ProfilesChanged` (no explicit refresh needed) — while keeping the
/// active selection and bumping state_version only once.
#[test]
fn rebuild_success_refreshes_profile_cache_and_emits_profiles_changed() {
    let sb = Sandbox::new("rebuild-profile-refresh");
    let key = Sandbox::key();
    let big1 = big_save(1);
    sb.write_save(&key, &big1);
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;

    let p = sb.svc().refresh_profiles();
    assert_eq!(p.len(), 1);
    assert!(
        p[0].on_disk && p[0].is_active && p[0].modified_at > 0,
        "before: {p:?}"
    );
    assert!(sb.svc().active_profile().unwrap().on_disk);

    // Remove the save file -> refresh shows vault-only; the selection is kept.
    sb.remove_save(&key);
    let p = sb.svc().refresh_profiles();
    assert_eq!(p.len(), 1);
    assert!(
        !p[0].on_disk && p[0].modified_at == 0 && p[0].is_active,
        "vault-only before rebuild: {p:?}"
    );
    assert!(!sb.svc().active_profile().unwrap().on_disk);
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    // S1 scenario: rebuild without any explicit refresh afterwards.
    let out = sb.svc().restore(&key, s1.id, None).unwrap();
    assert!(out.rebuilt && out.target_was_missing);
    assert!(out.new_restore_point.is_none());
    assert!(out.demoted_restore_point_ids.is_empty());
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "profile refresh must not bump state_version again"
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), big1);

    let profiles = sb.svc().profiles();
    assert_eq!(profiles.len(), 1);
    let p = &profiles[0];
    assert!(
        p.on_disk,
        "profile cache must reflect the rebuilt file: {p:?}"
    );
    assert!(
        p.modified_at > 0,
        "modified_at must be refreshed from the rebuilt file: {p:?}"
    );
    assert!(
        !p.is_readonly,
        "rebuild must not inherit/set read-only: {p:?}"
    );
    assert!(p.is_active);
    let active = sb.svc().active_profile().expect("active profile");
    assert!(
        active.on_disk && active.is_active && active.modified_at > 0,
        "active_profile must be fresh: {active:?}"
    );
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "rebuild must emit ProfilesChanged: {evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "events: {evs:?}"
    );

    // With another profile active, a rebuild refreshes the cache but must not steal the selection.
    let key2 = Sandbox::key2();
    sb.clock.advance_millis(1500); // global manual-save cooldown
    sb.write_save(&key2, &big_save(2));
    let _k2 = sb.svc().save_current(&key2, false).unwrap();
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key2).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);

    sb.remove_save(&key);
    let _ = sb.svc().refresh_profiles();
    assert_eq!(
        sb.svc().active_profile().unwrap().steam_id,
        SID2,
        "refresh must not steal the choice"
    );
    let p_key = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(!p_key.on_disk);
    let _ = sb.svc().drain_events();

    let out = sb.svc().restore(&key, s1.id, None).unwrap();
    assert!(out.rebuilt);
    let p_key = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(
        p_key.on_disk && p_key.modified_at > 0 && !p_key.is_readonly,
        "rebuilt profile refreshed: {p_key:?}"
    );
    assert!(!p_key.is_active);
    let active = sb.svc().active_profile().unwrap();
    assert_eq!(
        active.steam_id, SID2,
        "rebuild refresh must not steal the active selection"
    );
    assert!(active.on_disk && active.is_active);
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "on_disk flip must emit ProfilesChanged: {evs:?}"
    );
    assert!(
        !has_notice(&evs),
        "no fallback Notice when the selection stays valid: {evs:?}"
    );
}

#[test]
fn restore_aborts_on_missing_blob_or_corrupt_target_without_rp() {
    let sb = Sandbox::new("restore-target-bad");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2; s1 bytes = v1
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let file_before = fs::read(sb.save_path(&key)).unwrap();

    let assert_no_rp_no_change = |label: &str| {
        assert_eq!(
            fs::read(sb.save_path(&key)).unwrap(),
            file_before,
            "{label}: target bytes changed"
        );
        assert_eq!(
            sb.svc().state_version(),
            sv,
            "{label}: state_version changed"
        );
        let data = sb.svc().snapshot_data(&key).unwrap();
        assert!(
            data.restore_point.is_none(),
            "{label}: restore point was created"
        );
        assert!(data.deleted.is_empty(), "{label}: recycle bin changed");
        assert!(
            !sb.svc()
                .drain_events()
                .iter()
                .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })),
            "{label}: failure emitted a success event"
        );
    };

    // (a) Missing blob -> BlobMissing, no RP created, nothing changed.
    let blobs_dir = sb.vault_dir.join("blobs");
    let mut saved_blobs: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for entry in fs::read_dir(&blobs_dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_file() {
            saved_blobs.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    assert!(!saved_blobs.is_empty(), "expected at least one blob file");
    for (path, _) in &saved_blobs {
        fs::remove_file(path).unwrap();
    }
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::BlobMissing, "message: {}", err.message);
    assert_eq!(err.target_written, Some(false));
    assert_eq!(err.new_restore_point_id, None);
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(
        err.message.contains("未创建还原点"),
        "message: {}",
        err.message
    );
    assert_no_rp_no_change("missing blob");
    // put the blobs back
    for (path, data) in &saved_blobs {
        fs::write(path, data).unwrap();
    }

    // (b) BLAKE3 mismatch (valid compressed blob, wrong raw_hash) -> SnapshotCorrupt.
    sb.with_vault(|v| {
        v.raw_connection()
            .execute(
                &format!(
                    "UPDATE snapshots SET raw_hash = '{}' WHERE id = {}",
                    "0".repeat(64),
                    s1.id
                ),
                [],
            )
            .unwrap();
    });
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::SnapshotCorrupt,
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains("BLAKE3") || err.message.contains("校验"),
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert_eq!(err.new_restore_point_id, None);
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(
        err.message.contains("未创建还原点"),
        "message: {}",
        err.message
    );
    assert_no_rp_no_change("corrupt target");
}

#[test]
fn restore_aborts_on_empty_or_unreadable_current_without_rp() {
    let sb = Sandbox::new("restore-current-bad");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    // (a) 0-byte current save: preview reports current_error, restore aborts before any RP.
    sb.write_save(&key, b"");
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(preview.target_exists);
    assert!(preview.current.is_none());
    let cerr = preview
        .current_error
        .as_ref()
        .expect("current_error for an empty current save");
    assert!(
        cerr.contains("0 字节") || cerr.contains("为空"),
        "current_error: {cerr}"
    );
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::CurrentUnreadable,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert_eq!(err.new_restore_point_id, None);
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(
        err.message.contains("未创建还原点") || err.message.contains("未做任何更改"),
        "message: {}",
        err.message
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        b"",
        "empty current save must be left untouched"
    );
    assert_eq!(sb.svc().state_version(), sv);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(
        data.restore_point.is_none(),
        "no RP may be created from an empty current save"
    );
    assert!(data.deleted.is_empty());
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })));

    // (b) Unreadable current save: the target path is a directory.
    sb.remove_save(&key);
    fs::create_dir_all(sb.save_path(&key)).unwrap();
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(preview.target_exists);
    assert!(preview.current.is_none());
    assert!(
        preview.current_error.is_some(),
        "unreadable current save must be described"
    );
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::CurrentUnreadable,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .restore_point
        .is_none());
    assert!(sb.svc().snapshot_data(&key).unwrap().deleted.is_empty());
    assert_eq!(sb.svc().state_version(), sv);
    let _ = fs::remove_dir_all(sb.save_path(&key));
}

#[test]
fn restore_needs_reconfirm_on_state_or_existence_change() {
    let sb = Sandbox::new("restore-reconfirm");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // file = v2
    let v1 = small_save(11);
    let v2 = small_save(22);
    let no_rp = || {
        let data = sb.svc().snapshot_data(&key).unwrap();
        assert!(
            data.restore_point.is_none(),
            "stale confirm must not create an RP"
        );
        assert!(data.deleted.is_empty());
    };

    // (a) state_version changes (star toggle) -> NeedsReconfirm, nothing changes.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let stale = RestoreConfirm {
        target_exists: preview.target_exists,
        state_version: preview.state_version,
    };
    sb.svc().toggle_star(s2.id).unwrap();
    let sv = sb.svc().state_version();
    let err = sb.svc().restore(&key, s1.id, Some(&stale)).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::NeedsReconfirm,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);
    assert_eq!(sb.svc().state_version(), sv);
    no_rp();

    // (b) target existence changes: the file disappears, the confirm says exists=true.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let confirm_exists = RestoreConfirm {
        target_exists: true,
        state_version: preview.state_version,
    };
    sb.remove_save(&key);
    let err = sb
        .svc()
        .restore(&key, s1.id, Some(&confirm_exists))
        .unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::NeedsReconfirm,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(
        !sb.save_path(&key).exists(),
        "stale confirm must not rebuild the file"
    );
    assert_eq!(sb.svc().state_version(), sv);
    no_rp();

    // (c) file reappears after a rebuild preview: confirm says exists=false.
    let preview_rebuild = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(preview_rebuild.is_rebuild);
    let confirm_missing = RestoreConfirm {
        target_exists: false,
        state_version: preview_rebuild.state_version,
    };
    sb.write_save(&key, &small_save(44));
    let err = sb
        .svc()
        .restore(&key, s1.id, Some(&confirm_missing))
        .unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::NeedsReconfirm,
        "message: {}",
        err.message
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        small_save(44),
        "a file that appeared after a rebuild preview must not be overwritten"
    );
    assert_eq!(sb.svc().state_version(), sv);
    no_rp();

    // (d) fresh preview + matching confirm -> normal restore, protecting the new file.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(preview.target_exists && !preview.is_rebuild);
    let confirm = RestoreConfirm {
        target_exists: true,
        state_version: preview.state_version,
    };
    let out = sb.svc().restore(&key, s1.id, Some(&confirm)).unwrap();
    let rp = out
        .new_restore_point
        .as_ref()
        .expect("fresh confirm succeeds");
    assert_eq!(rp.raw_hash, hash(&small_save(44)));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);
}

/// Selecting another profile bumps `state_version`, so a pending restore
/// confirmation built before the switch becomes stale (`NeedsReconfirm`, no
/// change). Selecting the already-active profile is a no-op and keeps it valid.
#[test]
fn select_profile_invalidates_pending_restore_confirm() {
    let sb = Sandbox::new("select-invalidates-confirm");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    let (s1, _s2) = three_snapshots(&sb, &key);

    sb.clock.advance_millis(1500); // global manual-save cooldown
    sb.write_save(&key2, &small_save(5));
    let _k2 = sb.svc().save_current(&key2, false).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);

    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let confirm = RestoreConfirm {
        target_exists: preview.target_exists,
        state_version: preview.state_version,
    };

    // Selecting the already-active profile is a no-op: version and confirm stay valid.
    let sv = sb.svc().state_version();
    let same = sb.svc().select_profile(&key).unwrap();
    assert!(same.is_active);
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "re-selecting the active profile must not bump"
    );

    // Selecting another profile invalidates the pending confirmation.
    sb.svc().select_profile(&key2).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    let sv = sb.svc().state_version();
    let file_before = fs::read(sb.save_path(&key)).unwrap();
    let err = sb.svc().restore(&key, s1.id, Some(&confirm)).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::NeedsReconfirm,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        file_before,
        "stale confirm must not touch the save"
    );
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "rejected confirm must not bump"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.restore_point.is_none() && data.deleted.is_empty());

    // A fresh preview + confirm taken after the switch works; the restore's
    // profile refresh keeps the user's selection (key2) instead of stealing it.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let out = sb
        .svc()
        .restore(
            &key,
            s1.id,
            Some(&RestoreConfirm {
                target_exists: true,
                state_version: preview.state_version,
            }),
        )
        .unwrap();
    assert!(out.new_restore_point.is_some());
    assert_eq!(
        sb.svc().active_profile().unwrap().steam_id,
        SID2,
        "restore refresh must not steal the selection"
    );
}

#[test]
fn restore_rejects_deleted_target_and_identity_mismatch() {
    let sb = Sandbox::new("restore-reject");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    let (s1, _s2) = three_snapshots(&sb, &key); // key file = v2, s1 bytes = v1

    sb.clock.advance_millis(1500); // global manual-save cooldown
    sb.write_save(&key2, &small_save(5));
    let other = sb.svc().save_current(&key2, false).unwrap().snapshot;
    let sv = sb.svc().state_version();

    // Snapshot belonging to key2 used with key -> IdentityMismatch, nothing changes.
    let err = sb.svc().preview_restore(&key, other.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::IdentityMismatch);
    let err = sb.svc().restore(&key, other.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::IdentityMismatch,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert_eq!(sb.svc().state_version(), sv);
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        small_save(22),
        "key's save must be untouched"
    );
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .restore_point
        .is_none());

    // Deleted target -> Conflict in both preview and restore.
    sb.svc().delete_snapshot(s1.id).unwrap();
    let sv = sb.svc().state_version();
    let err = sb.svc().preview_restore(&key, s1.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict, "message: {}", err.message);
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(22));
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .restore_point
        .is_none());
    assert_eq!(sb.svc().state_version(), sv);

    // After rescuing it, it is a valid target again.
    sb.svc().rescue_snapshot(s1.id).unwrap();
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(!preview.is_rebuild);
    assert!(preview.existing_restore_point.is_none());

    // Unknown target id -> NotFound with target_written = Some(false).
    let sv = sb.svc().state_version();
    let err = sb.svc().preview_restore(&key, 999_999).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    let err = sb.svc().restore(&key, 999_999, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert_eq!(sb.svc().state_version(), sv);
}

#[test]
fn undo_restore_roundtrip_and_undo_stale() {
    let sb = Sandbox::new("undo-restore");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2
    let v1 = small_save(11);
    let v2 = small_save(22);

    // First restore: rp1 holds v2, file = v1.
    let r1 = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp1 = r1.new_restore_point.clone().unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);
    let sv = sb.svc().state_version();

    // A stale confirm token passed to undo_restore is rejected with NeedsReconfirm
    // (no change, rp1 stays the bound active restore point).
    let stale_confirm = RestoreConfirm {
        target_exists: true,
        state_version: sv.saturating_sub(1),
    };
    let err = sb
        .svc()
        .undo_restore(&key, rp1.id, Some(&stale_confirm))
        .unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::NeedsReconfirm,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(err.new_restore_point_id.is_none());
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "stale undo confirm must not touch the save"
    );
    assert_eq!(
        sb.svc()
            .snapshot_data(&key)
            .unwrap()
            .restore_point
            .as_ref()
            .map(|r| r.id),
        Some(rp1.id)
    );
    assert_eq!(sb.svc().state_version(), sv);

    // Undo the restore: target = bound rp1 (v2), current = v1 -> rp2 holds v1, file = v2.
    let preview = sb.svc().preview_restore(&key, rp1.id).unwrap();
    assert!(preview.target_is_restore_point);
    assert_eq!(
        preview.existing_restore_point.as_ref().map(|r| r.id),
        Some(rp1.id)
    );
    let confirm = RestoreConfirm {
        target_exists: preview.target_exists,
        state_version: preview.state_version,
    };
    let u1 = sb.svc().undo_restore(&key, rp1.id, Some(&confirm)).unwrap();
    assert_eq!(u1.target.id, rp1.id);
    assert!(u1.target_was_restore_point);
    assert!(!u1.rebuilt);
    let rp2 = u1
        .new_restore_point
        .clone()
        .expect("undo creates a new RP for the page");
    assert_ne!(rp2.id, rp1.id);
    assert_eq!(
        rp2.raw_hash,
        hash(&v1),
        "rp2 holds the state before the undo (v1)"
    );
    assert_eq!(u1.demoted_restore_point_ids, vec![rp1.id]);
    assert_eq!(u1.active_restore_point_id, Some(rp2.id));
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v2,
        "undo restored the pre-restore state"
    );
    assert_eq!(u1.state_version, sv + 1);

    // Undo again bound to rp2 -> file back to v1, rp3 holds v2; rp2 demoted.
    let u2 = sb.svc().undo_restore(&key, rp2.id, None).unwrap();
    let rp3 = u2.new_restore_point.clone().unwrap();
    assert_eq!(rp3.raw_hash, hash(&v2));
    assert_eq!(u2.demoted_restore_point_ids, vec![rp2.id]);
    assert_eq!(u2.active_restore_point_id, Some(rp3.id));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp3.id));
    assert_eq!(
        data.deleted
            .iter()
            .filter(|r| r.id == rp1.id || r.id == rp2.id)
            .count(),
        2
    );

    // Stale bindings: old rp1, replaced rp2, never-existing id, other profile key.
    let sv = sb.svc().state_version();
    let file_before = fs::read(sb.save_path(&key)).unwrap();
    let _ = sb.svc().drain_events();
    for (bound, k) in [
        (rp1.id, key.clone()),
        (rp2.id, key.clone()),
        (987_654, key.clone()),
        (rp3.id, Sandbox::key2()),
    ] {
        let err = sb.svc().undo_restore(&k, bound, None).unwrap_err();
        assert_eq!(
            err.kind,
            ErrorKind::UndoStale,
            "bound {bound}: {}",
            err.message
        );
        assert_eq!(err.target_written, Some(false));
        assert!(err.new_restore_point_id.is_none());
        assert!(err.demoted_restore_point_ids.is_empty());
        assert!(
            err.message.contains("还原点已变化") || err.message.contains("无法撤销"),
            "message: {}",
            err.message
        );
    }
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        file_before,
        "stale undo must not touch the save file"
    );
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "stale undo must not bump state_version"
    );
    assert_eq!(
        sb.svc()
            .snapshot_data(&key)
            .unwrap()
            .restore_point
            .as_ref()
            .map(|r| r.id),
        Some(rp3.id),
        "stale undo must never fall back to restoring the current pinned restore point"
    );
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })));

    // After purging the demoted rp1, binding it is still UndoStale.
    sb.svc().purge_snapshot(rp1.id).unwrap();
    let sv = sb.svc().state_version();
    let err = sb.svc().undo_restore(&key, rp1.id, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoStale);
    assert_eq!(sb.svc().state_version(), sv);
    assert_eq!(
        sb.svc()
            .snapshot_data(&key)
            .unwrap()
            .restore_point
            .as_ref()
            .map(|r| r.id),
        Some(rp3.id)
    );
}

#[test]
fn restore_readonly_target_preserved_as_readonly() {
    let sb = Sandbox::new("restore-readonly");
    let key = Sandbox::key();

    // s1 from a writable file.
    sb.write_save(&key, &small_save(1));
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert!(!sb.is_readonly(&key));

    // s2 from a read-only file.
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &small_save(2));
    sb.set_readonly(&key);
    let s2 = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert!(
        sb.is_readonly(&key),
        "saving must not change the save file's read-only attribute"
    );

    // Restore into the read-only target: succeeds, preserves read-only, no warning.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    assert!(preview.target_exists);
    let out = sb
        .svc()
        .restore(
            &key,
            s1.id,
            Some(&RestoreConfirm {
                target_exists: true,
                state_version: preview.state_version,
            }),
        )
        .unwrap();
    assert!(
        out.warnings.is_empty(),
        "normal read-only restore is not a warning: {:?}",
        out.warnings
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(1));
    assert!(
        sb.is_readonly(&key),
        "read-only attribute must be preserved after restore"
    );
    let rp = out.new_restore_point.as_ref().unwrap();
    assert_eq!(rp.raw_hash, hash(&small_save(2)));
    assert_eq!(out.active_restore_point_id, Some(rp.id));

    // Restoring again from the read-only target works the same way.
    let preview = sb.svc().preview_restore(&key, s2.id).unwrap();
    let out2 = sb
        .svc()
        .restore(
            &key,
            s2.id,
            Some(&RestoreConfirm {
                target_exists: true,
                state_version: preview.state_version,
            }),
        )
        .unwrap();
    assert!(out2.warnings.is_empty(), "warnings: {:?}", out2.warnings);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(2));
    assert!(sb.is_readonly(&key));
    assert_eq!(out2.demoted_restore_point_ids, vec![rp.id]);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.restore_point.as_ref().unwrap().raw_hash,
        hash(&small_save(1))
    );
}

/// P1 (redteam S1): a successful restore/undo-restore must refresh the profile
/// cache in the same operation (on_disk / modified_at / is_readonly) and emit
/// `ProfilesChanged` when it changed — without stealing the active selection or
/// bumping state_version twice.
#[test]
fn normal_restore_and_undo_restore_refresh_profile_cache_without_stealing_selection() {
    let sb = Sandbox::new("restore-profile-refresh");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    let v1 = big_save(11);
    let v2 = big_save(22);

    sb.write_save(&key, &v1);
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &v2);
    let _s2 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key2, &big_save(2));
    let _k2 = sb.svc().save_current(&key2, false).unwrap().snapshot;

    let profiles = sb.svc().refresh_profiles();
    assert_eq!(profiles.len(), 2);
    assert!(profiles.iter().all(|p| p.on_disk));
    sb.svc().select_profile(&key2).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);

    // Make the restore change a visible profile attribute: the target becomes
    // read-only (the atomic write preserves it). The cached profile still says writable.
    sb.set_readonly(&key);
    assert!(
        !sb.svc()
            .profiles()
            .iter()
            .find(|p| p.steam_id == SID)
            .unwrap()
            .is_readonly,
        "cache is stale before the restore"
    );
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    let out = sb.svc().restore(&key, s1.id, None).unwrap();
    assert!(!out.rebuilt);
    let rp1 = out
        .new_restore_point
        .clone()
        .expect("normal restore creates an RP");
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "profile refresh must not bump state_version again"
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);

    let p_key = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(
        p_key.on_disk,
        "restore keeps the profile on disk: {p_key:?}"
    );
    assert!(
        p_key.is_readonly,
        "cache must reflect the preserved read-only attribute: {p_key:?}"
    );
    assert!(p_key.modified_at > 0);
    assert!(!p_key.is_active);
    let active = sb.svc().active_profile().expect("active profile kept");
    assert_eq!(
        active.steam_id, SID2,
        "normal restore refresh must not steal the active selection"
    );
    assert!(active.is_active && active.on_disk);
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "is_readonly change after restore must emit ProfilesChanged: {evs:?}"
    );
    assert!(
        !has_notice(&evs),
        "selection stayed valid; no fallback notice: {evs:?}"
    );

    // undo_restore: remove the file first so the bound RP is rebuilt (on_disk false -> true).
    clear_readonly_tree(&sb.save_path(&key));
    sb.remove_save(&key);
    let _ = sb.svc().refresh_profiles();
    assert_eq!(
        sb.svc().active_profile().unwrap().steam_id,
        SID2,
        "refresh must not steal the choice"
    );
    let p_key = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(!p_key.on_disk, "file removed -> vault-only: {p_key:?}");
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    let undo = sb.svc().undo_restore(&key, rp1.id, None).unwrap();
    assert!(
        undo.rebuilt && undo.target_was_missing,
        "missing file -> undo_restore rebuilds from the bound RP"
    );
    assert!(undo.target_was_restore_point);
    assert!(undo.new_restore_point.is_none());
    assert!(undo.demoted_restore_point_ids.is_empty());
    assert_eq!(undo.active_restore_point_id, Some(rp1.id));
    assert_eq!(undo.state_version, sv + 1);
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "profile refresh must not bump state_version again"
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v2,
        "undo_restore wrote the bound RP's bytes"
    );

    let p_key = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(
        p_key.on_disk,
        "undo_restore rebuild must refresh on_disk: {p_key:?}"
    );
    assert!(p_key.modified_at > 0);
    assert!(
        !p_key.is_readonly,
        "rebuild must not set read-only: {p_key:?}"
    );
    assert!(!p_key.is_active);
    let active = sb.svc().active_profile().unwrap();
    assert_eq!(
        active.steam_id, SID2,
        "undo_restore refresh must not steal the active selection"
    );
    assert!(active.is_active && active.on_disk);
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "on_disk flip after undo_restore must emit ProfilesChanged: {evs:?}"
    );
    assert!(
        !has_notice(&evs),
        "selection stayed valid; no fallback notice: {evs:?}"
    );
}

/// Failure to restore the read-only attribute AFTER a successful rename is a
/// success + warning (never an error, never "target unchanged"). Uses the
/// storage fault-injection hook (thread-local, one-shot).
#[test]
fn restore_readonly_post_rename_warning_is_success() {
    let sb = Sandbox::new("restore-readonly-warn");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &small_save(2));
    sb.set_readonly(&key);
    let s2 = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert!(sb.is_readonly(&key));

    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let confirm = RestoreConfirm {
        target_exists: true,
        state_version: preview.state_version,
    };
    // Inject: restoring the read-only attribute fails after the rename committed.
    gracevault_core::storage::__test_fail_next_readonly_restore();
    let out = sb.svc().restore(&key, s1.id, Some(&confirm)).unwrap();
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        small_save(1),
        "rename committed: target already holds the snapshot bytes"
    );
    assert_eq!(
        out.warnings.len(),
        1,
        "post-rename read-only failure must be a success + warning: {:?}",
        out.warnings
    );
    let w = &out.warnings[0];
    assert!(w.contains("只读属性未能恢复"), "warning: {w}");
    assert!(
        w.contains("已成功写入"),
        "warning must say the write succeeded: {w}"
    );
    assert_eq!(
        out.state_version,
        sv + 1,
        "rename committed -> successful change bump"
    );
    assert!(!out.rebuilt && !out.target_was_missing);
    let rp = out.new_restore_point.as_ref().expect("new RP committed");
    assert_eq!(rp.raw_hash, hash(&small_save(2)));
    assert_eq!(out.active_restore_point_id, Some(rp.id));
    assert_eq!(rp.title, "还原前自动保护");

    let evs = sb.svc().drain_events();
    assert!(
        has_snapshots_changed(&evs, &key),
        "a successful restore with a warning still emits SnapshotsChanged: {evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "warning must not be reported as an error: {evs:?}"
    );
    assert!(
        sb.is_readonly(&key),
        "real attribute was restored best-effort"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|x| x.contains("只读属性未能恢复")),
        "post-commit warning is also recorded for take_warnings: {warns:?}"
    );

    // One-shot hook: the next read-only restore reports no warning.
    let preview = sb.svc().preview_restore(&key, s2.id).unwrap();
    let out2 = sb
        .svc()
        .restore(
            &key,
            s2.id,
            Some(&RestoreConfirm {
                target_exists: true,
                state_version: preview.state_version,
            }),
        )
        .unwrap();
    assert!(
        out2.warnings.is_empty(),
        "failpoint must be one-shot: {:?}",
        out2.warnings
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(2));
    assert!(sb.is_readonly(&key));
    assert_eq!(out2.demoted_restore_point_ids, vec![rp.id]);
}

/// Failure while clearing a read-only target's attribute happens BEFORE the
/// rename: target bytes AND the read-only attribute stay untouched, while the
/// committed new restore point / demoted old one are reported on the error.
#[test]
fn restore_readonly_clear_failure_is_before_commit_and_keeps_target() {
    let sb = Sandbox::new("restore-readonly-clear-fail");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &small_save(2));
    sb.set_readonly(&key);
    let s2 = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert!(sb.is_readonly(&key));

    // Establish an old active RP (rp_old holds v2); target is read-only and holds v1.
    let r_prev = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp_old = r_prev.new_restore_point.clone().unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(1));
    assert!(sb.is_readonly(&key));

    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    // Inject: clearing the target's read-only attribute fails before rename.
    gracevault_core::storage::__test_fail_next_clear_readonly();
    let err = sb.svc().restore(&key, s2.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::WriteBeforeCommit,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    let new_rp_id = err
        .new_restore_point_id
        .expect("new RP committed before the write failure");
    assert_eq!(err.demoted_restore_point_ids, vec![rp_old.id]);
    assert!(
        err.message.contains("目标文件字节未改动"),
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains("只读属性保持不变") || err.message.contains("只读属性"),
        "message must state the read-only attribute state: {}",
        err.message
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        small_save(1),
        "target bytes untouched"
    );
    assert!(
        sb.is_readonly(&key),
        "read-only attribute must remain when clearing failed"
    );
    let leftovers: Vec<String> = fs::read_dir(sb.save_root.join(SID))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".gvtmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files must be cleaned: {leftovers:?}"
    );

    // The restore-point transaction committed: the error fields + view data agree.
    let data = sb.svc().snapshot_data(&key).unwrap();
    let rp_new = data.restore_point.clone().expect("new RP must be active");
    assert_eq!(rp_new.id, new_rp_id);
    assert_eq!(
        rp_new.raw_hash,
        hash(&small_save(1)),
        "new RP holds current v1"
    );
    assert_eq!(
        data.deleted
            .iter()
            .filter(|r| r.id == rp_old.id && r.deleted)
            .count(),
        1
    );

    // Failed restore: no state_version bump, no success event, error Notice only.
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "failed restore must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "failed restore must not emit a SnapshotsChanged success event: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "partial-state failure should announce an error Notice: {evs:?}"
    );

    // Retry without injection succeeds; the target is still read-only.
    let retry = sb.svc().restore(&key, s2.id, None).unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(2));
    assert!(sb.is_readonly(&key));
    assert_eq!(retry.demoted_restore_point_ids, vec![rp_new.id]);
    assert_eq!(
        retry.new_restore_point.as_ref().unwrap().raw_hash,
        hash(&small_save(1))
    );
}

/// Failure while writing the temp file happens before anything is touched:
/// target unchanged, new RP committed & pinned, old RP demoted, temp cleaned,
/// error carries `new_restore_point_id` / `demoted_restore_point_ids`.
#[test]
fn restore_tmp_write_failure_is_before_commit_and_keeps_target() {
    let sb = Sandbox::new("restore-tmp-write-fail");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // file = v2
    let v1 = small_save(11);
    let v2 = small_save(22);
    // Old active RP: file = v1, rp_old holds v2.
    let r_prev = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp_old = r_prev.new_restore_point.clone().unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    gracevault_core::storage::__test_fail_next_tmp_write();
    let err = sb.svc().restore(&key, s2.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::WriteBeforeCommit,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    let new_rp_id = err
        .new_restore_point_id
        .expect("new RP committed before the write failure");
    assert_eq!(err.demoted_restore_point_ids, vec![rp_old.id]);
    assert!(
        err.message.contains("目标文件字节未改动"),
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains("临时文件") || err.message.contains("写入"),
        "message: {}",
        err.message
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "target bytes unchanged"
    );
    let leftovers: Vec<String> = fs::read_dir(sb.save_root.join(SID))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".gvtmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files must be cleaned: {leftovers:?}"
    );

    let data = sb.svc().snapshot_data(&key).unwrap();
    let rp_new = data.restore_point.clone().expect("new RP must be active");
    assert_eq!(rp_new.id, new_rp_id);
    assert_eq!(rp_new.raw_hash, hash(&v1), "new RP holds current v1");
    assert_eq!(
        data.deleted
            .iter()
            .filter(|r| r.id == rp_old.id && r.deleted)
            .count(),
        1
    );
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "failed restore must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "no success event on failure: {evs:?}"
    );
    assert!(evs
        .iter()
        .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")));

    // Retry succeeds, writing v2 and demoting the RP created by the failed attempt.
    let retry = sb.svc().restore(&key, s2.id, None).unwrap();
    assert_eq!(retry.demoted_restore_point_ids, vec![rp_new.id]);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);
    assert_eq!(
        retry.new_restore_point.as_ref().unwrap().raw_hash,
        hash(&v1)
    );
    assert_eq!(
        retry.active_restore_point_id,
        retry.new_restore_point.as_ref().map(|r| r.id)
    );
}

/// P2-4 (redteam S7): when the target itself is the current active restore
/// point and the write fails before the rename, the target is now in the
/// recycle bin (a retry is `Conflict`). The error message must say so and give
/// the recovery path; delete-new-RP -> undo-delete-old-RP restores the pin.
#[test]
fn restore_active_rp_write_failure_reports_target_and_recovers_via_recycle() {
    let sb = Sandbox::new("restore-rp-write-fail");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2
    let rp1 = sb
        .svc()
        .restore(&key, s1.id, None)
        .unwrap()
        .new_restore_point
        .unwrap(); // rp1 active, holds v2; file = v1
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(11));
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    // Target = the CURRENT ACTIVE restore point; fail the atomic write before rename.
    gracevault_core::storage::__test_fail_next_tmp_write();
    let err = sb.svc().restore(&key, rp1.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::WriteBeforeCommit,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    let new_rp_id = err
        .new_restore_point_id
        .expect("new RP committed before the write failure");
    assert_eq!(
        err.demoted_restore_point_ids,
        vec![rp1.id],
        "the target RP itself was demoted by the committed restore-point transaction"
    );
    assert!(
        err.message.contains("被还原的旧还原点本身也已移入已删除"),
        "message must explain that the target RP is now in the recycle bin: {}",
        err.message
    );
    assert!(
        err.message.contains("撤销删除"),
        "message must give the recovery path: {}",
        err.message
    );
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        small_save(11),
        "target bytes unchanged"
    );

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(new_rp_id));
    assert!(data
        .deleted
        .iter()
        .any(|r| r.id == rp1.id && r.deleted && r.category == "pre_restore"));
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "failed restore must not bump state_version"
    );
    assert!(
        !has_snapshots_changed(&sb.svc().drain_events(), &key),
        "no success event on failure"
    );
    // Retrying the same target is Conflict: it is in the recycle bin now.
    assert_eq!(
        sb.svc().restore(&key, rp1.id, None).unwrap_err().kind,
        ErrorKind::Conflict
    );

    // Recovery (documented in the error): delete the failed attempt's new RP so
    // the slot is empty, then undo-delete the old target RP -> it is promoted
    // back to the pinned restore point.
    let del = sb.svc().delete_snapshot(new_rp_id).unwrap();
    assert!(del.was_restore_point);
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .restore_point
        .is_none());
    let und = sb.svc().undo_delete(rp1.id).unwrap();
    assert!(
        !und.converted_from_restore_point,
        "empty slot -> promote the old target RP"
    );
    assert_eq!(und.snapshot.category, "pre_restore");
    assert!(!und.snapshot.deleted);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.restore_point.as_ref().map(|r| r.id),
        Some(rp1.id),
        "old target RP is pinned again"
    );
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![new_rp_id]
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(11));
}

/// Write-before-commit failure on an existing target: hold the save file open
/// WITHOUT `FILE_SHARE_DELETE`. The stable read still succeeds, the restore-point
/// transaction commits, but the atomic rename fails before the commit point.
#[cfg(windows)]
#[test]
fn restore_write_before_commit_reports_new_rp_and_keeps_target() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;

    let sb = Sandbox::new("restore-write-fail");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // file = v2
    let v1 = small_save(11);
    let v2 = small_save(22);

    // Establish an old active RP: file = v1, rp_old holds v2.
    let r_prev = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp_old = r_prev.new_restore_point.clone().unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);

    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    // Restore to s2 (bytes v2) while the target file is held without share-delete.
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(sb.save_path(&key))
        .expect("open target without share-delete");
    let err = sb.svc().restore(&key, s2.id, None).unwrap_err();
    drop(handle);

    assert_eq!(
        err.kind,
        ErrorKind::WriteBeforeCommit,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    let new_rp_id = err
        .new_restore_point_id
        .expect("the committed new restore point id must be reported on a pre-rename failure");
    assert_eq!(
        err.demoted_restore_point_ids,
        vec![rp_old.id],
        "the old RP was already demoted by the committed restore-point transaction"
    );
    assert_eq!(err.warnings, Vec::<String>::new());
    assert!(
        err.message.contains("目标文件字节未改动"),
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains(&format!("#{new_rp_id}")),
        "message must name the new RP: {}",
        err.message
    );
    assert!(
        err.message.contains("新还原点") && err.message.contains("已移入已删除"),
        "message must state the actual restore-point/recycle-bin state: {}",
        err.message
    );

    // Target bytes are unchanged.
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "target bytes must be untouched before rename"
    );
    // The new RP is committed and active; the old RP is in the recycle bin.
    let data = sb.svc().snapshot_data(&key).unwrap();
    let rp_new = data
        .restore_point
        .clone()
        .expect("new RP must be active after the write failure");
    assert_eq!(rp_new.id, new_rp_id);
    assert_eq!(
        rp_new.raw_hash,
        hash(&v1),
        "new RP holds the current (pre-restore) save"
    );
    assert_eq!(rp_new.title, "还原前自动保护");
    assert_eq!(
        data.deleted
            .iter()
            .filter(|r| r.id == rp_old.id && r.deleted)
            .count(),
        1
    );
    // Contract: a restore that returns Err is not a "successful change": it must
    // NOT bump state_version and must NOT emit a SnapshotsChanged success event.
    // The committed RP state is surfaced through the typed error fields + Notice.
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "failed restore must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "failed restore must not emit a SnapshotsChanged success event: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "partial-state failure should announce an error Notice: {evs:?}"
    );

    // Retry once the lock is released: succeeds, demoting the RP created by the failed attempt.
    let retry = sb.svc().restore(&key, s2.id, None).unwrap();
    assert_eq!(retry.demoted_restore_point_ids, vec![rp_new.id]);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);
    let rp_final = retry.new_restore_point.unwrap();
    assert_eq!(rp_final.raw_hash, hash(&v1));
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp_final.id));
}

#[test]
fn rebuild_write_failure_keeps_existing_rp_and_reports() {
    let sb = Sandbox::new("rebuild-write-fail");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // file = v2
    let r = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp1 = r.new_restore_point.clone().unwrap(); // active RP holds v2; file = v1

    // Make the target's parent unusable: replace the SteamID directory with a
    // regular file. The target file is now missing -> rebuild.
    let sid_dir = sb.save_root.join(SID);
    fs::remove_dir_all(&sid_dir).unwrap();
    fs::write(&sid_dir, b"not a directory").unwrap();

    let preview = sb.svc().preview_restore(&key, s2.id).unwrap();
    assert!(preview.is_rebuild, "target missing -> rebuild");
    assert_eq!(
        preview.existing_restore_point.as_ref().map(|x| x.id),
        Some(rp1.id)
    );
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let confirm = RestoreConfirm {
        target_exists: false,
        state_version: preview.state_version,
    };
    let err = sb.svc().restore(&key, s2.id, Some(&confirm)).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::WriteBeforeCommit,
        "message: {}",
        err.message
    );
    assert_eq!(err.target_written, Some(false));
    assert!(
        err.new_restore_point_id.is_none(),
        "rebuild never creates a restore point"
    );
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(
        err.message.contains("未创建新还原点") || err.message.contains("现有还原点"),
        "message must state that no RP was created and existing RPs are unchanged: {}",
        err.message
    );
    assert!(
        !sb.save_path(&key).exists(),
        "failed rebuild must not create the target"
    );
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "failed rebuild must not bump state_version"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.restore_point.as_ref().map(|r| r.id),
        Some(rp1.id),
        "existing RP must stay active"
    );
    assert!(
        !data.deleted.iter().any(|r| r.id == rp1.id),
        "existing RP must not be demoted"
    );
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })));

    // Remove the blocking file so the sandbox tree cleans up normally.
    let _ = fs::remove_file(&sid_dir);
    let _ = s1;
}

// ===========================================================================
// Delete / recycle
// ===========================================================================

#[test]
fn delete_and_undo_delete_normal_snapshot() {
    let sb = Sandbox::new("delete-undo");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let del = sb.svc().delete_snapshot(s1.id).unwrap();
    assert_eq!(del.snapshot.id, s1.id);
    assert!(del.snapshot.deleted);
    assert_eq!(del.snapshot.deleted_at, sb.clock.now_secs());
    assert!(!del.was_restore_point);
    assert_eq!(del.state_version, sv + 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s2.id]
    );
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s1.id]
    );
    assert!(data.deleted[0].deleted && data.deleted[0].deleted_at > 0);
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));

    // Deleting again -> Conflict; unknown -> NotFound.
    assert_eq!(
        sb.svc().delete_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::Conflict
    );
    assert_eq!(
        sb.svc().delete_snapshot(999_999).unwrap_err().kind,
        ErrorKind::NotFound
    );
    // Soft delete does not touch the on-disk save file.
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(22));

    // Undo -> back in the active list, not deleted.
    let und = sb.svc().undo_delete(s1.id).unwrap();
    assert_eq!(und.snapshot.id, s1.id);
    assert!(!und.snapshot.deleted);
    assert_eq!(und.snapshot.deleted_at, 0);
    assert!(!und.converted_from_restore_point);
    assert_eq!(und.state_version, del.state_version + 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s2.id, s1.id]
    );
    assert!(data.deleted.is_empty());

    // Undo again -> UndoInvalid (already restored).
    assert_eq!(
        sb.svc().undo_delete(s1.id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
    // Undo of a purged row -> UndoInvalid with an explanation.
    sb.svc().delete_snapshot(s1.id).unwrap();
    let purge = sb.svc().purge_snapshot(s1.id).unwrap();
    assert_eq!(purge.purged_id, s1.id);
    let err = sb.svc().undo_delete(s1.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid);
    assert!(err.message.contains("不存在"), "message: {}", err.message);
    // Unknown row -> UndoInvalid.
    assert_eq!(
        sb.svc().undo_delete(888_888).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
}

#[test]
fn delete_restore_point_undo_promotes_when_slot_empty() {
    let sb = Sandbox::new("delete-rp-promote");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2
    let rp = sb
        .svc()
        .restore(&key, s1.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(11));

    let del = sb.svc().delete_snapshot(rp.id).unwrap();
    assert!(del.was_restore_point);
    assert!(del.snapshot.deleted);
    assert_eq!(del.snapshot.category, "pre_restore");
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(
        data.restore_point.is_none(),
        "deleting the RP leaves the pinned slot empty"
    );
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![rp.id]
    );
    assert!(data.active.iter().all(|s| s.category != "pre_restore"));

    // Undo while the slot is empty -> promoted back to the pinned restore point.
    let und = sb.svc().undo_delete(rp.id).unwrap();
    assert!(!und.converted_from_restore_point);
    assert!(!und.snapshot.deleted);
    assert_eq!(und.snapshot.category, "pre_restore");
    assert_eq!(und.snapshot.deleted_at, 0);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp.id));
    assert!(data.deleted.is_empty());
    assert_eq!(
        data.active
            .iter()
            .filter(|s| s.category == "pre_restore")
            .count(),
        0,
        "restore point is never in the active list"
    );

    // The promoted RP is a valid undo-restore binding again (it is the active RP).
    let out = sb.svc().undo_restore(&key, rp.id, None).unwrap();
    assert!(out.target_was_restore_point);
    assert_eq!(out.demoted_restore_point_ids, vec![rp.id]);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(22));
}

#[test]
fn undo_delete_old_rp_converts_to_manual_when_new_rp_exists() {
    let sb = Sandbox::new("undo-delete-old-rp");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key); // file = v2
    let rp1 = sb
        .svc()
        .restore(&key, s1.id, None)
        .unwrap()
        .new_restore_point
        .unwrap(); // file = v1, rp1 holds v2
    sb.svc().delete_snapshot(rp1.id).unwrap();

    // The slot is empty: a new restore creates rp2; rp1 is only a deleted row now.
    let out2 = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp2 = out2.new_restore_point.clone().unwrap();
    assert_ne!(rp2.id, rp1.id);
    assert!(
        out2.demoted_restore_point_ids.is_empty(),
        "deleted rp1 is not an active RP -> nothing demoted"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2.id));
    assert!(data.deleted.iter().any(|r| r.id == rp1.id));
    assert_eq!(
        data.deleted
            .iter()
            .filter(|r| r.category == "pre_restore")
            .count(),
        1
    );

    // Undo the old delete -> slot occupied -> rescue as manual (converted = true),
    // never a second pin.
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let und = sb.svc().undo_delete(rp1.id).unwrap();
    assert!(und.converted_from_restore_point);
    assert_eq!(
        und.snapshot.category, "manual",
        "old RP becomes an ordinary manual snapshot"
    );
    assert_eq!(und.snapshot.seq_num, 0);
    assert!(!und.snapshot.deleted);
    assert_eq!(und.snapshot.deleted_at, 0);
    assert_eq!(und.state_version, sv + 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.restore_point.as_ref().map(|r| r.id),
        Some(rp2.id),
        "only one pinned restore point"
    );
    assert_eq!(
        data.active.iter().filter(|s| s.id == rp1.id).count(),
        1,
        "converted snapshot is in 全部快照"
    );
    assert!(data
        .active
        .iter()
        .any(|s| s.id == rp1.id && s.category == "manual"));
    assert!(!data.deleted.iter().any(|r| r.id == rp1.id));
    assert!(
        data.deleted.is_empty(),
        "rp1 was the only deleted row and is now active as manual"
    );
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));

    // Repeat with rp2: delete -> slot empty -> new rp3 -> undo rp2 -> manual again.
    sb.svc().delete_snapshot(rp2.id).unwrap();
    let out3 = sb.svc().restore(&key, s1.id, None).unwrap();
    let rp3 = out3.new_restore_point.clone().unwrap();
    assert!(out3.demoted_restore_point_ids.is_empty());
    let und2 = sb.svc().undo_delete(rp2.id).unwrap();
    assert!(und2.converted_from_restore_point);
    assert_eq!(und2.snapshot.category, "manual");
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp3.id));
    assert_eq!(
        data.active
            .iter()
            .filter(|s| s.category == "pre_restore")
            .count(),
        0
    );
    assert!(data
        .active
        .iter()
        .any(|s| s.id == rp2.id && s.category == "manual"));
}

#[test]
fn rescue_snapshot_normal_and_old_rp_always_manual() {
    let sb = Sandbox::new("rescue");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key);

    // Normal deleted snapshot: rescue = undelete, converted = false.
    sb.svc().delete_snapshot(s1.id).unwrap();
    let res = sb.svc().rescue_snapshot(s1.id).unwrap();
    assert!(!res.converted_from_restore_point);
    assert!(!res.snapshot.deleted);
    assert_eq!(res.snapshot.category, "manual");
    assert_eq!(res.snapshot.deleted_at, 0);
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .active
        .iter()
        .any(|s| s.id == s1.id));
    // Active row -> Conflict.
    assert_eq!(
        sb.svc().rescue_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::Conflict
    );

    // Old restore point with an EMPTY slot still converts to manual (never promoted).
    let rp = sb
        .svc()
        .restore(&key, s1.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    sb.svc().delete_snapshot(rp.id).unwrap();
    assert!(sb
        .svc()
        .snapshot_data(&key)
        .unwrap()
        .restore_point
        .is_none());
    let res_rp = sb.svc().rescue_snapshot(rp.id).unwrap();
    assert!(
        res_rp.converted_from_restore_point,
        "rescue of a deleted RP is ALWAYS manual"
    );
    assert_eq!(res_rp.snapshot.category, "manual");
    assert_eq!(res_rp.snapshot.seq_num, 0);
    assert!(!res_rp.snapshot.deleted);
    assert_eq!(res_rp.snapshot.deleted_at, 0);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(
        data.restore_point.is_none(),
        "rescue must not fill the pinned restore-point slot"
    );
    assert!(data
        .active
        .iter()
        .any(|s| s.id == rp.id && s.category == "manual"));
    assert!(data.deleted.is_empty());

    // Unknown id -> NotFound.
    assert_eq!(
        sb.svc().rescue_snapshot(777_777).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[test]
fn purge_snapshot_requires_deleted_and_removes_row_tombstone() {
    let sb = Sandbox::new("purge");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);

    // Active row rejected; nothing deleted.
    let err = sb.svc().purge_snapshot(s1.id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(
        sb.svc().get_snapshot(s1.id).is_ok(),
        "active row must not be purged"
    );

    // Delete -> purge.
    sb.svc().delete_snapshot(s1.id).unwrap();
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let out = sb.svc().purge_snapshot(s1.id).unwrap();
    assert_eq!(out.purged_id, s1.id);
    assert_eq!(out.state_version, sv + 1);
    assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.deleted.is_empty());
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s2.id]
    );
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().purge_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().undo_delete(s1.id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );

    // Tombstone records (id, raw_hash); the surviving snapshot stays restorable.
    let tomb =
        fs::read_to_string(sb.vault_dir.join("purge-tombstones.jsonl")).expect("tombstone ledger");
    assert!(
        tomb.contains(&format!("\"id\":{}", s1.id)),
        "tombstone: {tomb}"
    );
    assert!(
        tomb.contains(&s1.raw_hash),
        "tombstone must include the raw hash: {tomb}"
    );
    assert!(
        !tomb.contains(&format!("\"id\":{}", s2.id)),
        "surviving snapshot must not be tombstoned"
    );
    let bytes = sb.with_vault(|v| v.read_snapshot_bytes(s2.id).unwrap().2);
    assert_eq!(bytes, small_save(22));
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));

    // The hard delete is not resurrected by reopening (tombstone + backups rewritten).
    let mut sb = sb;
    sb.reopen();
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), 1);
    assert!(sb.svc().snapshot_data(&key).unwrap().deleted.is_empty());
}

#[test]
fn cleanup_expired_30_day_boundary_and_keeps_active_rp() {
    let sb = Sandbox::new("cleanup-30d");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // s1 T0, s2 T0+1; file = v2
    sb.clock.advance(10);
    let del_time = sb.clock.now_secs();
    sb.svc().delete_snapshot(s1.id).unwrap();
    assert_eq!(sb.svc().get_snapshot(s1.id).unwrap().deleted_at, del_time);

    // Active restore point (must never be auto-cleaned).
    let rp = sb
        .svc()
        .restore(&key, s2.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    assert!(!sb.svc().get_snapshot(rp.id).unwrap().deleted);

    // 30 days - 1 second: still retained.
    sb.clock.set(del_time + 30 * DAY - 1);
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 0);
    assert!(
        sb.svc().get_snapshot(s1.id).unwrap().deleted,
        "29d23:59:59 must still be kept"
    );
    let sv = sb.svc().state_version();

    // Exactly 30 days: purged.
    sb.clock.set(del_time + 30 * DAY);
    let _ = sb.svc().drain_events();
    let purged = sb.svc().cleanup_expired().unwrap();
    assert_eq!(purged, 1);
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(sb.svc().state_version(), sv + 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.deleted.is_empty());
    assert_eq!(
        data.restore_point.as_ref().map(|r| r.id),
        Some(rp.id),
        "active RP is never auto-cleaned"
    );
    assert!(data.active.iter().any(|s| s.id == s2.id));
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));
    let tomb = fs::read_to_string(sb.vault_dir.join("purge-tombstones.jsonl")).unwrap();
    assert!(tomb.contains(&format!("\"id\":{}", s1.id)));

    // Nothing left to clean now.
    let sv = sb.svc().state_version();
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 0);
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "cleanup with 0 removed must not bump state_version"
    );

    // Even far in the future the active RP is kept.
    sb.clock.advance(90 * DAY);
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 0);
    assert_eq!(
        sb.svc()
            .snapshot_data(&key)
            .unwrap()
            .restore_point
            .as_ref()
            .map(|r| r.id),
        Some(rp.id)
    );
    assert!(sb.svc().get_snapshot(rp.id).is_ok());
}

#[test]
fn cleanup_expired_drops_profile_with_only_expired_rows() {
    let sb = Sandbox::new("cleanup-profile");
    let key2 = Sandbox::key2();
    sb.write_save(&key2, &small_save(5));
    let s = sb.svc().save_current(&key2, false).unwrap().snapshot;
    sb.remove_save(&key2);
    sb.svc().delete_snapshot(s.id).unwrap();
    let profiles = sb.svc().refresh_profiles();
    assert!(
        profiles.iter().any(|p| p.steam_id == SID2 && !p.on_disk),
        "deleted-only profile must stay listed: {profiles:?}"
    );
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);

    // Within 30 days cleanup keeps the profile.
    sb.clock.advance(30 * DAY - 1);
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 0);
    assert!(sb.svc().profiles().iter().any(|p| p.steam_id == SID2));

    // At 30 days it is purged; the vault-only profile disappears and the active
    // selection falls back (no profiles left -> None).
    sb.clock.advance(1);
    let _ = sb.svc().drain_events();
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 1);
    assert!(
        sb.svc().profiles().iter().all(|p| p.steam_id != SID2),
        "profile with no remaining rows must disappear: {:?}",
        sb.svc().profiles()
    );
    assert!(sb.svc().active_profile().is_none());
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(
        &evs,
        &ProfileKey::new(SID2, "ER0001.sl2")
    ));
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "events: {evs:?}"
    );
}

// ===========================================================================
// Automatic 30-day expiry triggers (startup + after write operations)
// ===========================================================================

/// Spec "30 天边界" startup trigger: reopening the service alone (no UI cleanup
/// call) purges deleted rows whose `now - deleted_at >= 30d`, keeps active
/// snapshots / active restore points, and drops vault-only profiles that no
/// longer have any rows.
#[test]
fn startup_auto_cleans_expired_deleted_rows() {
    let mut sb = Sandbox::new("startup-cleanup");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    // key: a deleted-only vault-only identity whose row will expire.
    sb.write_save(&key, &small_save(1));
    let k_row = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.svc().delete_snapshot(k_row.id).unwrap(); // deleted_at = T0
    sb.remove_save(&key);
    assert_eq!(sb.svc().get_snapshot(k_row.id).unwrap().deleted_at, T0);

    // key2: one kept manual row + one deleted row that will also expire.
    sb.clock.advance_millis(1500); // global manual-save cooldown
    sb.write_save(&key2, &small_save(2));
    let k2a = sb.svc().save_current(&key2, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key2, &small_save(3));
    let k2b = sb.svc().save_current(&key2, false).unwrap().snapshot;
    sb.svc().delete_snapshot(k2a.id).unwrap();
    let deleted_at = sb.svc().get_snapshot(k2a.id).unwrap().deleted_at;
    sb.remove_save(&key2);

    // Make it explicit which profile was active before closing.
    sb.svc().select_profile(&key2).unwrap();
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID2);
    sb.close();

    // Both deleted rows are now exactly 30 days old: eligible for cleanup.
    sb.clock.set(deleted_at + 30 * DAY);
    sb.reopen();

    // No `cleanup_expired` / other UI call: opening itself swept the expired rows.
    assert_eq!(
        sb.svc().get_snapshot(k_row.id).unwrap_err().kind,
        ErrorKind::NotFound,
        "expired deleted-only row must be purged on open"
    );
    assert_eq!(
        sb.svc().get_snapshot(k2a.id).unwrap_err().kind,
        ErrorKind::NotFound,
        "expired deleted row of key2 must be purged on open"
    );
    // Kept manual row + active selection survive.
    assert_eq!(sb.svc().get_snapshot(k2b.id).unwrap().id, k2b.id);
    let data2 = sb.svc().snapshot_data(&key2).unwrap();
    assert_eq!(
        data2.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![k2b.id]
    );
    assert!(data2.deleted.is_empty());
    // The deleted-only identity disappeared from profiles; key2 is still active.
    assert!(
        sb.svc().profiles().iter().all(|p| p.steam_id != SID),
        "profile with only expired rows must disappear: {:?}",
        sb.svc().profiles()
    );
    let active = sb
        .svc()
        .active_profile()
        .expect("active profile survives cleanup");
    assert_eq!(active.steam_id, SID2);
    assert_eq!(
        sb.svc().snapshot_data(&key).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(sb.svc().snapshot_data(&key2).unwrap().deleted.is_empty());

    // Startup sweep is observable: warning + Notice + SnapshotsChanged, and
    // ProfilesChanged because a vault-only identity vanished.
    let warnings = sb.svc().take_warnings();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("启动清理") && w.contains('2')),
        "warnings must report 2 purged rows: {warnings:?}"
    );
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(has_snapshots_changed(&evs, &key2), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, .. } if title.contains("清理"))),
        "events: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "dropping a vault-only profile must emit ProfilesChanged: {evs:?}"
    );
    // A new session starts at state_version 0; the startup sweep does not bump it.
    assert_eq!(sb.svc().state_version(), 0);
    // Tombstones recorded both ids so the purge cannot be resurrected from backups.
    let tomb = fs::read_to_string(sb.vault_dir.join("purge-tombstones.jsonl")).unwrap();
    assert!(
        tomb.contains(&format!("\"id\":{}", k_row.id)),
        "tombstone: {tomb}"
    );
    assert!(
        tomb.contains(&format!("\"id\":{}", k2a.id)),
        "tombstone: {tomb}"
    );

    // A second reopen is a no-op: nothing expired left, no cleanup warning/events.
    sb.reopen();
    assert!(sb.svc().take_warnings().is_empty(), "nothing left to clean");
    assert!(
        sb.svc().drain_events().is_empty(),
        "no cleanup events on the second open"
    );
}

/// Delete is a cleanup trigger: an old expired deleted row is purged, while the
/// row deleted by this very operation stays in the recycle bin (it is stamped
/// `deleted_at = now`). The main delete still succeeds with a single bump.
#[test]
fn delete_snapshot_auto_cleans_expired_but_keeps_new_delete() {
    let sb = Sandbox::new("delete-auto-cleanup");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    let (s1, s2) = three_snapshots(&sb, &key); // s1 T0, s2 T0+1; file = v2; clock T0+1

    // key2: a deleted-only vault-only identity; its only row will expire too.
    sb.clock.advance_millis(1500);
    sb.write_save(&key2, &small_save(5));
    let k2_row = sb.svc().save_current(&key2, false).unwrap().snapshot;
    sb.remove_save(&key2);
    sb.svc().delete_snapshot(k2_row.id).unwrap();
    let k2_deleted_at = sb.svc().get_snapshot(k2_row.id).unwrap().deleted_at;

    // Old deleted row of key (deleted_at = T0+1).
    sb.svc().delete_snapshot(s1.id).unwrap();
    let t_old = sb.svc().get_snapshot(s1.id).unwrap().deleted_at;
    assert_eq!(t_old, sb.clock.now_secs());

    // Advance so both old deleted rows are expired.
    sb.clock.set(t_old.max(k2_deleted_at) + 30 * DAY);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let before_profiles = sb.svc().profiles();
    assert!(
        before_profiles.iter().any(|p| p.steam_id == SID2),
        "key2 listed before cleanup"
    );

    // Deleting s2 is the write that triggers the sweep.
    let del = sb.svc().delete_snapshot(s2.id).unwrap();
    assert!(del.snapshot.deleted);
    assert_eq!(del.snapshot.id, s2.id);
    assert_eq!(
        del.snapshot.deleted_at,
        sb.clock.now_secs(),
        "new delete is stamped now"
    );
    assert!(!del.was_restore_point);
    assert_eq!(
        del.state_version,
        sv + 1,
        "main delete succeeds with a single bump"
    );
    assert_eq!(sb.svc().state_version(), sv + 1);

    // Old expired rows are purged; the row just deleted is kept.
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        sb.svc().get_snapshot(k2_row.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(
        sb.svc().get_snapshot(s2.id).unwrap().deleted,
        "the just-deleted row must remain in the recycle bin"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.active.is_empty());
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s2.id]
    );

    // The deleted-only identity key2 disappeared from the profile list.
    assert!(
        sb.svc().profiles().iter().all(|p| p.steam_id != SID2),
        "key2 lost its last row and must be dropped: {:?}",
        sb.svc().profiles()
    );

    // Events: main profile + the other purged profile + ProfilesChanged; no error Notice.
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        has_snapshots_changed(&evs, &key2),
        "cleanup events for the other purged profile: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "events: {evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "events: {evs:?}"
    );

    // Undo of the new delete still works; undo of the purged old row is invalid.
    let und = sb.svc().undo_delete(s2.id).unwrap();
    assert_eq!(und.snapshot.id, s2.id);
    assert!(!und.snapshot.deleted);
    assert_eq!(
        sb.svc().undo_delete(s1.id).unwrap_err().kind,
        ErrorKind::UndoInvalid
    );
}

/// Restore is a cleanup trigger: an old expired deleted row is purged, while the
/// restore point created by this restore and the old active restore point
/// demoted by it (both stamped `deleted_at = now`) are kept.
#[test]
fn restore_auto_cleans_expired_but_keeps_new_demoted_rp() {
    let sb = Sandbox::new("restore-auto-cleanup");
    let key = Sandbox::key();
    let v1 = small_save(11);
    let v2 = small_save(22);
    let v3 = small_save(33);

    // v1 -> s1, v2 -> s2, v3 -> s3; file = v3.
    sb.write_save(&key, &v1);
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &v2);
    let s2 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &v3);
    let s3 = sb.svc().save_current(&key, false).unwrap().snapshot;

    // Restore #1 to s1: rp1 holds v3; file becomes v1.
    let rp1 = sb
        .svc()
        .restore(&key, s1.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v1);
    // An old deleted row that will expire: s2 deleted now.
    sb.svc().delete_snapshot(s2.id).unwrap();
    let t_old = sb.svc().get_snapshot(s2.id).unwrap().deleted_at;

    // Advance past 30 days.
    sb.clock.set(t_old + 30 * DAY);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // Restore #2 to s3 (bytes v3): current file is v1 -> rp2 holds v1; old
    // active rp1 is demoted at `now`; s2 is expired and swept by this restore.
    let out = sb.svc().restore(&key, s3.id, None).unwrap();
    assert!(!out.rebuilt && !out.target_was_missing);
    assert!(
        out.warnings.is_empty(),
        "a successful sweep adds no warnings to the restore outcome: {:?}",
        out.warnings
    );
    let rp2 = out.new_restore_point.clone().unwrap();
    assert_eq!(
        rp2.raw_hash,
        hash(&v1),
        "rp2 holds the current (pre-restore) v1"
    );
    assert_eq!(out.demoted_restore_point_ids, vec![rp1.id]);
    assert_eq!(out.active_restore_point_id, Some(rp2.id));
    assert_eq!(
        out.state_version,
        sv + 1,
        "restore succeeds with a single bump"
    );
    assert_eq!(sb.svc().state_version(), sv + 1);
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v3);

    // Expired old row purged; the newly demoted RP kept; the new RP pinned.
    assert_eq!(
        sb.svc().get_snapshot(s2.id).unwrap_err().kind,
        ErrorKind::NotFound,
        "expired row swept by restore"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2.id));
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![rp1.id],
        "only the freshly demoted RP remains in the recycle bin"
    );
    let demoted = &data.deleted[0];
    assert!(demoted.deleted && demoted.category == "pre_restore");
    assert_eq!(
        demoted.deleted_at,
        sb.clock.now_secs(),
        "demoted RP is stamped now, never expired"
    );
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![s3.id, s1.id]
    );
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "events: {evs:?}"
    );

    // The freshly demoted RP is still a valid undo binding: undo_restore works,
    // and its own sweep keeps both rp1 and the newly demoted rp2.
    let undo = sb.svc().undo_restore(&key, rp2.id, None).unwrap();
    assert_eq!(undo.demoted_restore_point_ids, vec![rp2.id]);
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        v1,
        "undo_restore brought back v1"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.deleted.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![rp2.id, rp1.id],
        "rp1 (kept) + rp2 (freshly demoted); nothing else expired"
    );
    assert_eq!(data.restore_point.as_ref().unwrap().raw_hash, hash(&v3));
}

/// If the automatic sweep fails (tombstone ledger unwritable), the main write
/// still succeeds with its normal result; the failure is only a warning and the
/// expired row is left for a later retry.
#[test]
fn auto_cleanup_failure_does_not_fail_main_operation() {
    let sb = Sandbox::new("auto-cleanup-failure");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // s1 T0, s2 T0+1; clock T0+1

    // An old deleted row that will be expired by the time we delete s2.
    sb.svc().delete_snapshot(s1.id).unwrap();
    let t_old = sb.svc().get_snapshot(s1.id).unwrap().deleted_at;
    sb.clock.set(t_old + 30 * DAY);

    // Make the tombstone ledger unwritable: a directory at its path makes the
    // pre-delete tombstone append fail, so the sweep errors before deleting.
    let tomb_path = sb.vault_dir.join("purge-tombstones.jsonl");
    fs::create_dir_all(&tomb_path).unwrap();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // Main delete must still succeed; the expired row simply stays for retry.
    let del = sb.svc().delete_snapshot(s2.id).unwrap();
    assert!(del.snapshot.deleted);
    assert_eq!(del.snapshot.id, s2.id);
    assert_eq!(
        del.state_version,
        sv + 1,
        "cleanup failure must not fail or extra-bump the main op"
    );
    assert_eq!(sb.svc().state_version(), sv + 1);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(
        data.deleted.iter().any(|r| r.id == s1.id && r.deleted),
        "failed sweep leaves the expired row"
    );
    assert!(
        data.deleted.iter().any(|r| r.id == s2.id && r.deleted),
        "main delete committed"
    );
    let evs = sb.svc().drain_events();
    assert!(
        has_snapshots_changed(&evs, &key),
        "main op still emits its event: {evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { tone, .. } if tone == "error")),
        "a failed background sweep is a warning, not an error Notice: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("自动清理过期回收站快照失败") && w.contains("不影响本次操作")),
        "warnings: {warns:?}"
    );

    // Once the ledger is usable again the explicit cleanup (or the next write)
    // purges the expired row; the newly deleted row is kept.
    fs::remove_dir_all(&tomb_path).unwrap();
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 1);
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(
        sb.svc().get_snapshot(s2.id).unwrap().deleted,
        "the newly deleted row stays"
    );
}

// ===========================================================================
// Settings
// ===========================================================================

#[test]
fn settings_validate_boundaries_and_defaults() {
    let sb = Sandbox::new("settings-validate");

    // Contract defaults.
    let s = sb.svc().settings().unwrap();
    assert_eq!(s.interval_minutes, 10);
    assert_eq!(s.max_keep, 30);
    assert_eq!(s.close_behavior, "ask");
    assert_eq!(s.hotkey_save, "F8");
    assert_eq!(s.hotkey_star_save, "Shift+F8");
    assert_eq!(s.hotkey_restore, "F9");
    assert_eq!(s.hotkey_toggle_window, "Alt+E");
    assert!(s.auto_backup_enabled);
    assert!(s.sound_enabled);
    assert!(!s.auto_start);
    assert_eq!(s.game_launch_path, "");
    assert!(sb.svc().validate_settings(&s).is_empty());
    assert_eq!(
        sb.svc().validate(&s),
        sb.svc().validate_settings(&s),
        "validate alias"
    );

    // Boundaries that pass.
    let mut ok = AppSettings::default();
    ok.interval_minutes = 1;
    ok.max_keep = 1;
    ok.close_behavior = "tray".into();
    assert!(
        sb.svc().validate_settings(&ok).is_empty(),
        "{:?}",
        sb.svc().validate_settings(&ok)
    );
    ok.interval_minutes = 180;
    ok.max_keep = 500;
    ok.close_behavior = "exit".into();
    ok.sound_enabled = false;
    ok.game_launch_path = r"C:\Games\Elden Ring\Game\eldenring.exe".into();
    assert!(
        sb.svc().validate_settings(&ok).is_empty(),
        "{:?}",
        sb.svc().validate_settings(&ok)
    );

    // interval out of range.
    let mut bad = AppSettings::default();
    bad.interval_minutes = 0;
    assert!(
        sb.svc()
            .validate_settings(&bad)
            .iter()
            .any(|e| e.contains("间隔")),
        "0 minutes must fail"
    );
    bad.interval_minutes = 181;
    assert!(
        sb.svc()
            .validate_settings(&bad)
            .iter()
            .any(|e| e.contains("间隔")),
        "181 minutes must fail"
    );

    // max_keep out of range.
    let mut bad = AppSettings::default();
    bad.max_keep = 0;
    assert!(
        sb.svc()
            .validate_settings(&bad)
            .iter()
            .any(|e| e.contains("保留")),
        "max_keep 0 must fail"
    );
    bad.max_keep = 501;
    assert!(
        sb.svc()
            .validate_settings(&bad)
            .iter()
            .any(|e| e.contains("保留")),
        "max_keep 501 must fail"
    );

    // close_behavior enum.
    let mut bad = AppSettings::default();
    bad.close_behavior = "minimize".into();
    assert!(sb
        .svc()
        .validate_settings(&bad)
        .iter()
        .any(|e| e.contains("关闭行为")));

    // Hotkeys: whitespace-only is empty.
    let mut bad = AppSettings::default();
    bad.hotkey_save = "   ".into();
    assert!(sb
        .svc()
        .validate_settings(&bad)
        .iter()
        .any(|e| e.contains("不能为空")));

    // Duplicate hotkeys ignoring case and whitespace.
    let mut bad = AppSettings::default();
    bad.hotkey_star_save = " f8 ".into();
    let errs = sb.svc().validate_settings(&bad);
    assert!(
        errs.iter().any(|e| e.contains("重复")),
        "F8 vs ' f8 ': {errs:?}"
    );
    let mut bad = AppSettings::default();
    bad.hotkey_toggle_window = "shift + f8".into();
    let errs = sb.svc().validate_settings(&bad);
    assert!(
        errs.iter().any(|e| e.contains("重复")),
        "Shift+F8 vs 'shift + f8': {errs:?}"
    );
    let mut bad = AppSettings::default();
    bad.hotkey_restore = "alt + e".into();
    assert!(
        sb.svc()
            .validate_settings(&bad)
            .iter()
            .any(|e| e.contains("重复")),
        "Alt+E vs 'alt + e'"
    );

    // All four equal -> all 6 pairs reported.
    let mut bad = AppSettings::default();
    bad.hotkey_save = "F7".into();
    bad.hotkey_star_save = "f7".into();
    bad.hotkey_restore = " F7 ".into();
    bad.hotkey_toggle_window = "F7".into();
    let errs = sb.svc().validate_settings(&bad);
    assert_eq!(
        errs.iter().filter(|e| e.contains("重复")).count(),
        6,
        "errs: {errs:?}"
    );

    // sound_enabled / game_launch_path are unrestricted for validation.
    let mut ok = AppSettings::default();
    ok.sound_enabled = false;
    ok.game_launch_path = String::new();
    assert!(sb.svc().validate_settings(&ok).is_empty());
    ok.game_launch_path = r"D:\Games\eldenring.exe".into();
    assert!(sb.svc().validate_settings(&ok).is_empty());
}

#[test]
fn preview_settings_prune_counts_excludes_manual_and_starred() {
    let sb = Sandbox::new("settings-preview");
    let (key, key2) = seed_auto_fixture(&sb);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    let mut draft = AppSettings::default();
    draft.max_keep = 3;
    let preview = sb.svc().preview_settings(&draft);
    assert!(preview.errors.is_empty(), "errors: {:?}", preview.errors);
    assert_eq!(
        preview.total_prune, 5,
        "key: 8 unstarred auto-family - keep 3 = 5; key2: 2 - 3 = 0"
    );
    assert_eq!(preview.prune_counts.len(), 1);
    assert_eq!(preview.prune_counts[0].0, key);
    assert_eq!(preview.prune_counts[0].1, 5);

    draft.max_keep = 6;
    let preview = sb.svc().preview_settings(&draft);
    assert_eq!(preview.total_prune, 2, "8 - 6 = 2");
    draft.max_keep = 8;
    assert_eq!(
        sb.svc().preview_settings(&draft).total_prune,
        0,
        "8 - 8 = 0"
    );
    draft.max_keep = 2;
    let preview = sb.svc().preview_settings(&draft);
    assert_eq!(preview.total_prune, 6, "key: 8 - 2 = 6; key2: 2 - 2 = 0");
    assert_eq!(preview.prune_counts.len(), 1);
    draft.max_keep = 1;
    let preview = sb.svc().preview_settings(&draft);
    assert_eq!(preview.total_prune, 8, "key: 8 - 1 = 7; key2: 2 - 1 = 1");
    assert_eq!(preview.prune_counts.len(), 2);
    assert!(preview
        .prune_counts
        .iter()
        .any(|(k, n)| *k == key2 && *n == 1));

    // preview alias + invalid draft still returns counts alongside errors.
    assert_eq!(sb.svc().preview(&draft).total_prune, preview.total_prune);
    draft.max_keep = 0;
    let preview_bad = sb.svc().preview_settings(&draft);
    assert!(!preview_bad.errors.is_empty());

    // Preview is read-only: settings, state_version and events untouched.
    assert_eq!(sb.svc().settings().unwrap().max_keep, 30);
    assert_eq!(sb.svc().state_version(), sv);
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SettingsChanged)));
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), 11);
}

#[test]
fn apply_settings_requires_prune_confirmation_and_prunes_after_confirm() {
    let sb = Sandbox::new("settings-apply");
    let (key, key2) = seed_auto_fixture(&sb);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let before = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        before.active.len(),
        11,
        "1 manual + 8 unstarred + 2 starred"
    );
    let manual_ids: Vec<i64> = before
        .active
        .iter()
        .filter(|s| s.category == "manual")
        .map(|s| s.id)
        .collect();
    let starred_ids: Vec<i64> = before
        .active
        .iter()
        .filter(|s| s.starred)
        .map(|s| s.id)
        .collect();
    assert_eq!(manual_ids.len(), 1);
    assert_eq!(starred_ids.len(), 2);
    let unstarred_before: Vec<i64> = before
        .active
        .iter()
        .filter(|s| !s.starred && matches!(s.category.as_str(), "auto" | "launch" | "exit"))
        .map(|s| s.id)
        .collect();
    assert_eq!(unstarred_before.len(), 8);

    let mut draft = AppSettings::default();
    draft.max_keep = 3;
    draft.interval_minutes = 5;
    draft.sound_enabled = false;

    // Unconfirmed -> PruneConfirmationRequired, nothing saved, nothing deleted.
    let err = sb.svc().apply_settings(&draft, false).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::PruneConfirmationRequired,
        "message: {}",
        err.message
    );
    assert!(
        err.message.contains('5') && err.message.contains("永久删除"),
        "message: {}",
        err.message
    );
    assert_eq!(sb.svc().settings().unwrap().max_keep, 30);
    assert_eq!(sb.svc().settings().unwrap().interval_minutes, 10);
    assert_eq!(
        sb.svc().snapshot_data(&key).unwrap().active.len(),
        before.active.len()
    );
    assert_eq!(sb.svc().state_version(), sv);
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SettingsChanged)));
    assert!(
        !sb.vault_dir.join("purge-tombstones.jsonl").exists(),
        "no hard delete may happen before confirmation"
    );

    // Confirmed -> settings saved, then 5 hard deletes.
    let out = sb.svc().apply_settings(&draft, true).unwrap();
    assert_eq!(out.settings.max_keep, 3);
    assert_eq!(out.settings.interval_minutes, 5);
    assert!(!out.settings.sound_enabled);
    assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
    assert_eq!(out.pruned.len(), 1);
    assert_eq!(out.pruned[0].key, key);
    assert_eq!(out.pruned[0].removed, 5);
    assert_eq!(out.state_version, sv + 1);
    let saved = sb.svc().settings().unwrap();
    assert_eq!(saved.max_keep, 3);
    assert_eq!(saved.interval_minutes, 5);
    assert!(!saved.sound_enabled);

    let after = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(after.active.len(), before.active.len() - 5);
    assert!(
        after.deleted.is_empty(),
        "pruned autos are hard-deleted, never enter the recycle bin"
    );
    for id in &manual_ids {
        assert!(
            after.active.iter().any(|s| s.id == *id),
            "manual snapshot must never be pruned"
        );
    }
    for id in &starred_ids {
        assert!(
            after.active.iter().any(|s| s.id == *id),
            "starred snapshot must never be pruned"
        );
    }
    let remaining_unstarred: Vec<i64> = after
        .active
        .iter()
        .filter(|s| !s.starred && matches!(s.category.as_str(), "auto" | "launch" | "exit"))
        .map(|s| s.id)
        .collect();
    assert_eq!(
        remaining_unstarred,
        unstarred_before[..3].to_vec(),
        "newest max_keep autos are kept"
    );
    for id in &unstarred_before[3..] {
        assert_eq!(
            sb.svc().get_snapshot(*id).unwrap_err().kind,
            ErrorKind::NotFound,
            "auto {id} should be gone"
        );
    }
    let tomb =
        fs::read_to_string(sb.vault_dir.join("purge-tombstones.jsonl")).expect("tombstone ledger");
    for id in &unstarred_before[3..] {
        assert!(
            tomb.contains(&format!("\"id\":{id}")),
            "missing tombstone for pruned id {id}: {tomb}"
        );
    }
    assert_eq!(
        sb.svc().snapshot_data(&key2).unwrap().active.len(),
        3,
        "key2 (2 autos <= max_keep 3) is untouched"
    );

    let evs = sb.svc().drain_events();
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::SettingsChanged)),
        "events: {evs:?}"
    );
    assert!(
        has_snapshots_changed(&evs, &key),
        "pruning emits SnapshotsChanged for the profile: {evs:?}"
    );

    // After pruning, the same draft no longer needs confirmation.
    let preview = sb.svc().preview_settings(&saved);
    assert_eq!(
        preview.total_prune, 0,
        "after pruning nothing exceeds max_keep"
    );
    let again = sb.svc().apply_settings(&saved, false).unwrap();
    assert!(again.pruned.is_empty());
    assert_eq!(sb.svc().settings().unwrap().max_keep, 3);
}

#[test]
fn apply_settings_invalid_does_not_save() {
    let sb = Sandbox::new("settings-invalid");
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let mut draft = AppSettings::default();
    draft.interval_minutes = 0;
    let err = sb.svc().apply_settings(&draft, true).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::SettingsInvalid,
        "message: {}",
        err.message
    );
    assert!(err.message.contains("间隔"), "message: {}", err.message);
    assert_eq!(sb.svc().settings().unwrap().interval_minutes, 10);
    assert_eq!(sb.svc().state_version(), sv);
    assert!(!sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SettingsChanged)));

    // Duplicate hotkeys.
    let mut draft = AppSettings::default();
    draft.hotkey_restore = "f8".into();
    let err = sb.svc().apply_settings(&draft, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::SettingsInvalid);
    assert!(err.message.contains("重复"), "message: {}", err.message);
    // max_keep out of range.
    let mut draft = AppSettings::default();
    draft.max_keep = 501;
    assert_eq!(
        sb.svc().apply_settings(&draft, true).unwrap_err().kind,
        ErrorKind::SettingsInvalid
    );
    // close_behavior invalid.
    let mut draft = AppSettings::default();
    draft.close_behavior = "nope".into();
    assert_eq!(
        sb.svc().apply_settings(&draft, true).unwrap_err().kind,
        ErrorKind::SettingsInvalid
    );

    // Nothing was saved by any of the invalid attempts.
    let s = sb.svc().settings().unwrap();
    assert_eq!(s.interval_minutes, 10);
    assert_eq!(s.max_keep, 30);
    assert_eq!(s.hotkey_restore, "F9");
    assert_eq!(s.close_behavior, "ask");
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());
}

#[test]
fn apply_settings_prune_failure_keeps_new_settings_with_warning() {
    let sb = Sandbox::new("settings-prune-fail");
    let (key, _key2) = seed_auto_fixture(&sb);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // Make the tombstone ledger unwritable: a directory at its path makes the
    // pre-delete tombstone append fail, so pruning errors before deleting any row.
    let tomb_path = sb.vault_dir.join("purge-tombstones.jsonl");
    fs::create_dir_all(&tomb_path).unwrap();

    let mut draft = AppSettings::default();
    draft.max_keep = 3;
    draft.interval_minutes = 7;
    let out = sb.svc().apply_settings(&draft, true).unwrap();
    assert_eq!(out.settings.max_keep, 3);
    assert_eq!(out.settings.interval_minutes, 7);
    assert!(
        out.pruned.is_empty(),
        "no rows could be pruned: {:?}",
        out.pruned
    );
    assert!(
        !out.warnings.is_empty(),
        "prune failure must surface as a warning"
    );
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("修剪旧自动快照失败")),
        "warnings: {:?}",
        out.warnings
    );
    assert!(
        out.warnings.iter().any(|w| w.contains("新设置已保存")),
        "warnings must say the new settings stayed: {:?}",
        out.warnings
    );
    assert_eq!(out.state_version, sv + 1);

    // New settings stay in effect (NOT rolled back).
    let saved = sb.svc().settings().unwrap();
    assert_eq!(saved.max_keep, 3);
    assert_eq!(saved.interval_minutes, 7);
    // Autos are all still there because the hard delete never happened.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 11, "failed prune must not delete rows");
    assert!(data.deleted.is_empty());
    assert!(sb
        .svc()
        .drain_events()
        .iter()
        .any(|e| matches!(e, ServiceEvent::SettingsChanged)));

    // Warnings are also observable through take_warnings.
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|w| w.contains("修剪旧自动快照失败")),
        "take_warnings: {warns:?}"
    );

    // Once the ledger path is usable again, applying the same draft prunes (total_prune is still 5).
    fs::remove_dir_all(&tomb_path).unwrap();
    let preview = sb.svc().preview_settings(&saved);
    assert_eq!(preview.total_prune, 5);
    let retry = sb.svc().apply_settings(&saved, true).unwrap();
    assert_eq!(retry.pruned.len(), 1);
    assert_eq!(retry.pruned[0].removed, 5);
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 6, "5 autos pruned after retry");
    assert!(data.deleted.is_empty());
}

#[test]
fn apply_settings_without_prune_saves_and_emits() {
    let sb = Sandbox::new("settings-apply-no-prune");
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    let mut draft = AppSettings::default();
    draft.interval_minutes = 15;
    draft.max_keep = 50;
    draft.close_behavior = "tray".into();
    draft.hotkey_save = "F7".into();
    draft.auto_backup_enabled = false;
    draft.auto_start = true;
    draft.sound_enabled = false;
    draft.game_launch_path = r"D:\Games\eldenring.exe".into();
    assert!(
        sb.svc().validate_settings(&draft).is_empty(),
        "{:?}",
        sb.svc().validate_settings(&draft)
    );

    let out = sb.svc().apply_settings(&draft, false).unwrap();
    assert!(out.pruned.is_empty());
    assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
    assert_eq!(out.state_version, sv + 1);
    let evs = sb.svc().drain_events();
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::SettingsChanged)),
        "events: {evs:?}"
    );
    assert!(!evs
        .iter()
        .any(|e| matches!(e, ServiceEvent::SnapshotsChanged { .. })));

    let s = sb.svc().settings().unwrap();
    assert_eq!(s.interval_minutes, 15);
    assert_eq!(s.max_keep, 50);
    assert_eq!(s.close_behavior, "tray");
    assert_eq!(s.hotkey_save, "F7");
    assert!(!s.auto_backup_enabled);
    assert!(s.auto_start);
    assert!(!s.sound_enabled);
    assert_eq!(s.game_launch_path, r"D:\Games\eldenring.exe");

    // Persisted across reopen.
    let mut sb = sb;
    sb.reopen();
    let s = sb.svc().settings().unwrap();
    assert_eq!(s.interval_minutes, 15);
    assert_eq!(s.max_keep, 50);
    assert_eq!(s.close_behavior, "tray");
    assert_eq!(s.hotkey_save, "F7");
    assert_eq!(s.game_launch_path, r"D:\Games\eldenring.exe");
    assert!(!s.sound_enabled);
}

// ===========================================================================
// Migration notice / warnings / threading
// ===========================================================================

#[test]
fn open_recovering_warning_is_exposed_and_data_survives() {
    let mut sb = Sandbox::new("open-recovering");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let saved = sb.svc().save_current(&key, false).unwrap();
    sb.close();

    // Corrupt the live index (and drop sidecars) so open_recovering must fall
    // back to the rolling index backup. Blobs are untouched.
    for name in ["index.db", "index.db-wal", "index.db-shm"] {
        let p = sb.vault_dir.join(name);
        if p.exists() {
            fs::remove_file(&p).unwrap();
        }
    }
    fs::write(
        sb.vault_dir.join("index.db"),
        b"not a sqlite database at all",
    )
    .unwrap();

    // Reopen through AppService (which uses Vault::open_recovering_with_clock).
    sb.reopen();
    let warnings = sb.svc().take_warnings();
    assert!(
        !warnings.is_empty(),
        "recovery warning must be exposed by take_warnings"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("索引数据库异常") || w.contains("自动恢复") || w.contains("损坏")),
        "warnings: {warnings:?}"
    );
    // The vault data was recovered from the backup: snapshot + bytes intact.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![saved.snapshot.id]
    );
    let bytes = sb.with_vault(|v| v.read_snapshot_bytes(saved.snapshot.id).unwrap().2);
    assert_eq!(bytes, small_save(1));
    assert_eq!(
        sb.svc().state_version(),
        0,
        "opening a recovered vault starts at version 0"
    );
    assert!(sb.svc().migration_notice().is_none());
    assert!(
        sb.svc().drain_events().is_empty(),
        "initial open emits no change events: {:?}",
        sb.svc().drain_events()
    );
}

/// R4: a vault written by a newer build (`user_version > SCHEMA_VERSION`) must
/// be rejected as `UnsupportedSchema` — never opened, migrated, downgraded,
/// quarantined or overwritten — and the service passes that dedicated kind
/// through so B2 can tell the user to upgrade the app.
#[test]
fn open_rejects_newer_schema_as_unsupported_without_modifying_vault() {
    fn snapshot_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            let mut entries: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect();
            entries.sort();
            for p in entries {
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, fs::read(&p).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out
    }

    let mut sb = Sandbox::new("unsupported-schema");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let saved = sb.svc().save_current(&key, false).unwrap();
    sb.close();

    // Simulate a catalogue written by a future build: keep all vault data,
    // bump only `PRAGMA user_version` above SCHEMA_VERSION.
    let future_version = SCHEMA_VERSION + 50;
    let db_path = sb.vault_dir.join("index.db");
    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw open for user_version");
        conn.pragma_update(None, "user_version", future_version)
            .expect("bump user_version");
    }
    let raw_user_version = |path: &Path| -> i64 {
        let conn = rusqlite::Connection::open(path).expect("raw open");
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    };
    let raw_snapshot_count = |path: &Path| -> i64 {
        let conn = rusqlite::Connection::open(path).expect("raw open");
        conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(raw_user_version(&db_path), future_version);
    assert_eq!(raw_snapshot_count(&db_path), 1);

    // Snapshot the whole vault tree (files + bytes); no sidecar connections are
    // kept open from here on.
    let before = snapshot_tree(&sb.vault_dir);
    let db_before = fs::read(&db_path).unwrap();
    assert!(before.iter().any(|(p, _)| p == "index.db"));
    assert!(
        before.iter().any(|(p, _)| p == INDEX_BACKUP_NAME),
        "existing backup generation present"
    );

    // Storage level: open_recovering reports UnsupportedSchema as-is (not
    // corruption -> no backup fallback, no quarantine).
    let clock: Arc<dyn Clock> = Arc::new(sb.clock.clone());
    match Vault::open_recovering_with_clock(&sb.vault_dir, Arc::new(sb.clock.clone())) {
        Err(StorageError::UnsupportedSchema { found, supported }) => {
            assert_eq!(found, future_version);
            assert_eq!(supported, SCHEMA_VERSION);
        }
        Ok(_) => panic!("storage must refuse a newer-schema vault"),
        Err(other) => panic!("storage must return UnsupportedSchema, got {other:?}"),
    }

    // Service `open_with_clock`: dedicated kind + upgrade hint, no data touched.
    let err = AppService::open_with_clock(sb.config.clone(), clock.clone())
        .expect_err("opening a newer-schema vault must fail");
    assert_eq!(
        err.kind,
        ErrorKind::UnsupportedSchema,
        "message: {}",
        err.message
    );
    assert!(err.message.contains("更新版本"), "message: {}", err.message);
    assert!(
        err.message.contains("升级"),
        "B2 hint must tell the user to upgrade: {}",
        err.message
    );
    assert!(
        err.message.contains(&future_version.to_string()),
        "message must name the found version: {}",
        err.message
    );
    assert!(
        err.message.contains(&SCHEMA_VERSION.to_string()),
        "message must name the supported version: {}",
        err.message
    );
    assert!(
        err.message.contains("未修改任何数据"),
        "message: {}",
        err.message
    );
    assert!(err.message.contains("拒绝打开"), "message: {}", err.message);
    assert_eq!(err.target_written, None);
    assert!(err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(err.warnings.is_empty());

    // Service `open` (SystemClock) must pass the same kind through.
    let err = AppService::open(sb.config.clone()).expect_err("open must fail");
    assert_eq!(
        err.kind,
        ErrorKind::UnsupportedSchema,
        "message: {}",
        err.message
    );
    assert!(err.message.contains("升级"), "message: {}", err.message);

    // Nothing was written, renamed, quarantined, migrated or downgraded.
    let after = snapshot_tree(&sb.vault_dir);
    let names_before: Vec<&str> = before.iter().map(|(p, _)| p.as_str()).collect();
    let names_after: Vec<&str> = after.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        names_after, names_before,
        "failed open must not add/remove vault files (no quarantine, no tombstone, no temp)"
    );
    for ((p1, b1), (p2, b2)) in before.iter().zip(after.iter()) {
        assert_eq!(p1, p2);
        assert_eq!(b1, b2, "vault file {p1} was modified by the rejected open");
    }
    assert_eq!(
        fs::read(&db_path).unwrap(),
        db_before,
        "index.db bytes must be untouched by the rejected open"
    );
    assert_eq!(
        raw_user_version(&db_path),
        future_version,
        "user_version must not be downgraded"
    );
    assert_eq!(
        raw_snapshot_count(&db_path),
        1,
        "existing rows must stay intact"
    );
    assert!(
        after.iter().all(|(p, _)| !p.contains("corrupt")
            && !p.contains("unusable")
            && !p.contains("quarantine")),
        "no quarantine/corrupt file may be created: {names_after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|(p, _)| p.ends_with("purge-tombstones.jsonl")),
        "the rejected open must not tombstone/delete anything: {names_after:?}"
    );

    // Sanity: once the catalogue is compatible again (future-build simulation
    // undone), the same vault opens and all data is intact — proving the error
    // was only the version gate, not a damaged vault.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw open for restore");
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)
            .expect("restore user_version");
    }
    sb.svc = Some(
        AppService::open_with_clock(sb.config.clone(), Arc::new(sb.clock.clone()))
            .expect("same vault opens once the schema version is compatible"),
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![saved.snapshot.id]
    );
    let bytes = sb.with_vault(|v| v.read_snapshot_bytes(saved.snapshot.id).unwrap().2);
    assert_eq!(bytes, small_save(1));
}

/// File name of the primary rolling index backup (kept in sync with storage).
const INDEX_BACKUP_NAME: &str = "index.db.bak";

#[test]
fn migration_notice_ack_and_warnings_merge() {
    let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = base_tmp().join(format!("svc2-migration-notice-{}-{n}", std::process::id()));
    if root.exists() {
        let _ = fs::remove_dir_all(&root);
    }
    let vault_dir = root.join("vault");
    let save_root = root.join("EldenRing");
    fs::create_dir_all(&vault_dir).unwrap();
    fs::create_dir_all(&save_root).unwrap();
    let clock = FakeClock::new(T0);
    {
        let v = Vault::open_with_clock(&vault_dir, Arc::new(clock.clone())).unwrap();
        v.set_meta("migration_notice_pending", "1").unwrap();
        // A corrupt settings row makes the storage layer record a warning on read.
        v.raw_connection()
            .execute(
                "INSERT INTO settings(key, value) VALUES ('app_settings', '{not json') \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [],
            )
            .unwrap();
    }

    let mut cfg = ServiceConfig::sandbox(&vault_dir, &save_root);
    cfg.read_stable_wait_ms = 0;
    let mut sb = Sandbox {
        root,
        vault_dir,
        save_root,
        clock,
        config: cfg.clone(),
        svc: None,
    };
    let svc = AppService::open_with_clock(cfg, Arc::new(sb.clock.clone())).unwrap();
    sb.svc = Some(svc);

    let notice = sb
        .svc()
        .migration_notice()
        .expect("pending migration notice must be shown");
    assert!(notice.contains("迁移"), "notice: {notice}");
    assert!(
        notice.contains("旧版"),
        "notice must mention the old Tauri app: {notice}"
    );
    assert!(
        notice.contains("备份"),
        "notice must mention the pre-upgrade backup: {notice}"
    );

    // Reading settings triggers the storage warning; take_warnings merges it.
    let settings = sb.svc().settings().unwrap();
    assert_eq!(
        settings.hotkey_save, "F8",
        "corrupt settings JSON falls back to defaults"
    );
    let warnings = sb.svc().take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("设置 JSON 无法解析")),
        "warnings: {warnings:?}"
    );
    assert!(sb.svc().take_warnings().is_empty(), "take_warnings drains");

    // Acknowledge -> cleared in memory and persisted.
    sb.svc().acknowledge_migration_notice().unwrap();
    assert!(sb.svc().migration_notice().is_none());
    assert!(
        sb.svc().drain_events().is_empty(),
        "local hint acknowledgement is not a data mutation"
    );

    sb.reopen();
    assert!(
        sb.svc().migration_notice().is_none(),
        "ack must persist across reopen"
    );
    assert!(
        !sb.svc()
            .take_warnings()
            .iter()
            .any(|w| w.contains("设置 JSON 无法解析")),
        "the drained warning must not reappear after reopen"
    );
}

#[test]
fn service_is_clone_send_sync_and_thread_safe_writes() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<AppService>();

    let sb = Sandbox::with_config("threads", |c| c.manual_save_cooldown_ms = 0);
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));

    // Clone into several threads: the service lock serializes every write.
    let mut handles = Vec::new();
    for _ in 0..4u32 {
        let svc = sb.svc().clone();
        let k = key.clone();
        handles.push(std::thread::spawn(move || svc.save_current(&k, false)));
    }
    let mut ok = 0;
    for h in handles {
        if h.join().expect("thread panicked").is_ok() {
            ok += 1;
        }
    }
    assert_eq!(
        ok, 4,
        "all concurrent saves must succeed (serialized by the service lock)"
    );

    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 4);
    assert_eq!(sb.svc().state_version(), 4, "one bump per successful save");
    // drain_events also works through a cloned handle (`&self`).
    let svc2 = sb.svc().clone();
    let evs = svc2.drain_events();
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, ServiceEvent::SnapshotsChanged { profile } if *profile == key))
            .count(),
        4,
        "events: {evs:?}"
    );
    assert!(svc2.drain_events().is_empty());
}

// ===========================================================================
// P2-7 regression (redteam S8/S9): missing save root is "empty", not "broken"
// ===========================================================================

/// P2-7 regression (redteam S8): a vault-only identity must survive the ENTIRE
/// save root being absent. `NotFound` on the root is a legitimately empty
/// on-disk set, not a scan failure: known profiles are still merged from the
/// vault (US-05), selection / snapshot_data / rebuild keep working, and no
/// "刷新档案列表失败" warning is produced.
#[test]
fn vault_only_profiles_survive_missing_save_root_and_can_rebuild() {
    let mut sb = Sandbox::new("missing-root-vault-only");
    let key = Sandbox::key();
    let v1 = big_save(11);
    let v2 = big_save(22);
    sb.write_save(&key, &v1);
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &v2);
    let s2 = sb.svc().save_current(&key, false).unwrap().snapshot;

    // Rows of every kind for this identity: active manual (s2), deleted manual
    // (s1), active restore point (rp2) and deleted restore point (rp1).
    sb.svc().delete_snapshot(s1.id).unwrap();
    let rp1 = sb
        .svc()
        .restore(&key, s2.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    sb.svc().delete_snapshot(rp1.id).unwrap();
    let rp2 = sb
        .svc()
        .restore(&key, s2.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();

    // File gone -> refresh shows vault-only; the selection is kept.
    sb.remove_save(&key);
    let p = sb.svc().refresh_profiles();
    assert_eq!(p.len(), 1);
    assert!(!p[0].on_disk && p[0].is_active);
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);
    sb.close();

    // Remove the ENTIRE save root (not just the file), then reopen.
    fs::remove_dir_all(&sb.save_root).unwrap();
    assert!(!sb.save_root.exists());
    sb.reopen();
    let warns = sb.svc().take_warnings();
    assert!(
        !warns
            .iter()
            .any(|w| w.contains("刷新档案列表失败") || w.contains("无法完整读取存档目录")),
        "missing save root must not be reported as a scan failure: {warns:?}"
    );

    // US-05: the vault-only identity is still listed and selected.
    let profiles = sb.svc().profiles();
    assert_eq!(
        profiles.len(),
        1,
        "vault-only profile must still be listed: {profiles:?}"
    );
    let p = &profiles[0];
    assert_eq!(p.steam_id, SID);
    assert_eq!(p.filename, FILE);
    assert!(!p.on_disk && p.modified_at == 0 && p.is_active);
    let active = sb
        .svc()
        .active_profile()
        .expect("stored vault-only active kept");
    assert_eq!(active.steam_id, SID);
    assert!(!active.on_disk);
    assert!(
        sb.svc().drain_events().is_empty(),
        "no fallback notice when the stored choice is still valid"
    );

    // snapshot_data works for the vault-only profile (active + deleted + RPs).
    let data = sb
        .svc()
        .snapshot_data(&key)
        .expect("vault-only profile data readable");
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp2.id));
    assert!(data.active.iter().any(|s| s.id == s2.id));
    let mut del_ids: Vec<i64> = data.deleted.iter().map(|s| s.id).collect();
    del_ids.sort();
    let mut expected_del = vec![s1.id, rp1.id];
    expected_del.sort();
    assert_eq!(del_ids, expected_del, "deleted rows survive a missing root");

    // The profile is selectable even though its file and root do not exist.
    let selected = sb
        .svc()
        .select_profile(&key)
        .expect("vault-only profile selectable");
    assert!(selected.is_active && !selected.on_disk);
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);

    // Rebuild from a vault snapshot recreates the save root + file.
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let out = sb
        .svc()
        .restore(&key, s2.id, None)
        .expect("rebuild works with missing root");
    assert!(out.rebuilt && out.target_was_missing);
    assert!(out.new_restore_point.is_none());
    assert_eq!(
        out.active_restore_point_id,
        Some(rp2.id),
        "existing active RP is kept"
    );
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(sb.svc().state_version(), sv + 1);
    assert!(
        sb.save_path(&key).exists(),
        "rebuild recreated the save root + file"
    );
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), v2);

    let p = sb
        .svc()
        .profiles()
        .into_iter()
        .find(|p| p.steam_id == SID)
        .unwrap();
    assert!(
        p.on_disk && p.modified_at > 0 && p.is_active,
        "rebuilt profile is refreshed: {p:?}"
    );
    let active = sb.svc().active_profile().unwrap();
    assert!(active.on_disk && active.is_active);
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::ProfilesChanged)),
        "on_disk flip after rebuild emits ProfilesChanged: {evs:?}"
    );
    // The rebuilt file is a full-size save: discovered on the next scan too.
    let after = sb.svc().refresh_profiles();
    assert!(after.iter().find(|p| p.steam_id == SID).unwrap().on_disk);
}

/// P2-7 regression (redteam S9): a fresh install / never-started game has no
/// `EldenRing` root. Open must be clean: no warning, empty profiles, no active
/// selection, no events — US-01's clean empty state.
#[test]
fn missing_save_root_on_empty_vault_opens_clean_without_warning() {
    let mut sb = Sandbox::new("missing-root-empty");
    sb.close();
    fs::remove_dir_all(&sb.save_root).unwrap();
    assert!(!sb.save_root.exists());

    sb.reopen();
    let warns = sb.svc().take_warnings();
    assert!(
        warns.is_empty(),
        "fresh install with no save root must open without warnings: {warns:?}"
    );
    assert!(
        sb.svc().profiles().is_empty(),
        "profiles: {:?}",
        sb.svc().profiles()
    );
    assert!(sb.svc().active_profile().is_none());
    assert!(
        sb.svc().drain_events().is_empty(),
        "no events on clean empty open"
    );
    assert_eq!(sb.svc().state_version(), 0);

    // Refresh is equally clean: no invented profiles, warnings or events.
    let p = sb.svc().refresh_profiles();
    assert!(p.is_empty());
    assert!(
        sb.svc().take_warnings().is_empty(),
        "refresh with missing root must not warn"
    );
    assert!(
        sb.svc().drain_events().is_empty(),
        "no events on clean empty refresh"
    );
    assert_eq!(sb.svc().state_version(), 0);

    // Opening the same state again is still clean.
    sb.reopen();
    assert!(sb.svc().take_warnings().is_empty());
    assert!(sb.svc().profiles().is_empty());
    assert!(sb.svc().active_profile().is_none());
}

// ===========================================================================
// P2-1: commit outcome uncertain (failpoints: commit report lost + probe fails)
// ===========================================================================

/// Simulate a commit whose acknowledgement was lost AND whose "did it land?"
/// probe then fails: storage commits the write, reports an error, cannot tell
/// whether it landed, and returns its distinguishable "提交结果不确定" error.
fn inject_commit_uncertain() {
    gracevault_core::storage::__test_fail_next_commit_report();
    gracevault_core::storage::__test_fail_next_commit_probe();
}

/// A commit-uncertain message must say the outcome is uncertain and ask for a
/// refresh/reopen; it must NOT assert "未改动 / 未创建 / 仍置顶 / 物理删除失败".
fn assert_uncertain_message(msg: &str) {
    assert!(msg.contains("提交结果不确定"), "message: {msg}");
    assert!(msg.contains("可能已落盘"), "message: {msg}");
    assert!(
        msg.contains("请刷新") || msg.contains("请重新打开") || msg.contains("重新打开或刷新"),
        "message must ask the user to refresh/reopen: {msg}"
    );
    for forbidden in [
        "未改动",
        "未创建",
        "仍置顶",
        "均未改动",
        "未做任何更改",
        "物理删除失败",
    ] {
        assert!(
            !msg.contains(forbidden),
            "commit-uncertain message must not assert {forbidden:?}: {msg}"
        );
    }
}

/// P2-1: restore's restore-point transaction actually landed, but storage could
/// not tell (commit report lost + probe failed). The service must report
/// `OutcomeUncertain` without claiming "未改动/未创建/仍置顶"; after a refresh
/// the landed RP (and demoted old RP) must be visible, and a retry must work.
#[test]
fn commit_uncertain_restore_reports_uncertain_and_landed_rp_is_visible() {
    let sb = Sandbox::new("commit-uncertain-restore");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key); // file = v2
                                               // Existing active RP, so the landed transaction also demotes it.
    let rp1 = sb
        .svc()
        .restore(&key, s2.id, None)
        .unwrap()
        .new_restore_point
        .unwrap();
    assert_eq!(
        sb.svc()
            .snapshot_data(&key)
            .unwrap()
            .restore_point
            .as_ref()
            .map(|r| r.id),
        Some(rp1.id)
    );
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();
    let file_before = fs::read(sb.save_path(&key)).unwrap();
    assert_eq!(file_before, small_save(22));

    inject_commit_uncertain();
    let err = sb.svc().restore(&key, s1.id, None).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUncertain,
        "message: {}",
        err.message
    );
    assert_uncertain_message(&err.message);
    assert_eq!(
        err.target_written,
        Some(false),
        "the atomic write was never attempted"
    );
    assert!(
        err.new_restore_point_id.is_none(),
        "RP id unknown -> field stays None"
    );
    assert!(
        err.demoted_restore_point_ids.is_empty(),
        "demotions unknown -> field stays empty"
    );
    assert!(err.warnings.is_empty());
    assert_eq!(
        fs::read(sb.save_path(&key)).unwrap(),
        file_before,
        "target bytes are unchanged (write never attempted)"
    );
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "an uncertain outcome must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "no success event on an uncertain outcome: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, tone, .. }
            if title == "还原结果不确定" && tone == "error")),
        "an error Notice asks the shell to refresh: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|w| w.contains("创建新还原点结果不确定")),
        "warnings: {warns:?}"
    );
    assert!(
        warns.iter().all(|w| !w.contains("未改动")),
        "warnings must not claim 未改动: {warns:?}"
    );

    // The commit actually landed: after a refresh the new RP (holding v2) is
    // pinned and the old RP is in the recycle bin, even though an error was returned.
    let data = sb.svc().snapshot_data(&key).unwrap();
    let rp2 = data
        .restore_point
        .clone()
        .expect("landed RP must be visible after refresh");
    assert_ne!(rp2.id, rp1.id);
    assert_eq!(rp2.category, "pre_restore");
    assert_eq!(
        rp2.raw_hash,
        hash(&small_save(22)),
        "new RP holds the pre-restore current save"
    );
    assert!(
        data.deleted
            .iter()
            .any(|r| r.id == rp1.id && r.deleted && r.category == "pre_restore"),
        "old RP was demoted by the landed transaction: {:?}",
        data.deleted
    );
    assert!(
        data.active.iter().any(|s| s.id == s1.id),
        "target s1 is still active (write never happened)"
    );
    assert!(data.active.iter().any(|s| s.id == s2.id));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), file_before);

    // A retry after refreshing works normally: demotes rp2, creates rp3, writes v1.
    let out = sb
        .svc()
        .restore(&key, s1.id, None)
        .expect("retry after refresh succeeds");
    let rp3 = out
        .new_restore_point
        .as_ref()
        .expect("retry creates a new RP");
    assert_eq!(out.demoted_restore_point_ids, vec![rp2.id]);
    assert_eq!(out.active_restore_point_id, Some(rp3.id));
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(11));
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "only the successful retry bumps"
    );
}

/// P2-1: `save_current` commit landed but storage reports "提交结果不确定".
/// The error must not say "未创建快照"; after refresh the landed snapshot is
/// visible; no undo-save token was issued (undo_save is UndoInvalid, row stays).
#[test]
fn commit_uncertain_save_reports_uncertain_and_landed_snapshot_is_visible() {
    let sb = Sandbox::new("commit-uncertain-save");
    let key = Sandbox::key();
    let bytes = big_save(5);
    sb.write_save(&key, &bytes);
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();

    inject_commit_uncertain();
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUncertain,
        "message: {}",
        err.message
    );
    assert_uncertain_message(&err.message);
    assert!(err.target_written.is_none() && err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(err.warnings.is_empty());
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "an uncertain save must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "no success event on an uncertain outcome: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, tone, .. }
            if title == "保存结果不确定" && tone == "error")),
        "an error Notice asks the shell to refresh: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|w| w.contains("保存快照结果不确定")),
        "warnings: {warns:?}"
    );
    assert!(
        warns
            .iter()
            .all(|w| !w.contains("未创建") && !w.contains("未改动")),
        "warnings: {warns:?}"
    );

    // The snapshot actually landed: visible after refresh, though the service
    // returned an error and handed out no undo-save token.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.len(),
        1,
        "landed snapshot is visible: {:?}",
        data.active
    );
    let snap = &data.active[0];
    assert_eq!(snap.title, "手动保存");
    assert_eq!(snap.category, "manual");
    assert_eq!(snap.raw_hash, hash(&bytes));
    assert!(data.deleted.is_empty());
    assert!(
        sb.svc()
            .profiles()
            .iter()
            .any(|p| p.steam_id == SID && p.on_disk),
        "profile cache was refreshed after the uncertain save"
    );
    let err = sb.svc().undo_save(&key, snap.id).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::UndoInvalid,
        "no token was issued for an uncertain save: {}",
        err.message
    );
    assert!(
        sb.svc().get_snapshot(snap.id).is_ok(),
        "undo_save must not delete the landed snapshot"
    );
    // A later save works normally (the cooldown was not started by the uncertain save).
    let next = save_next(&sb, &key, 6);
    assert!(next.snapshot.id > snap.id);
}

/// P2-1: `undo_save`'s purge commit landed but storage reports "提交结果不确定".
/// The soft delete is known to have committed; the error must say the purge
/// outcome is uncertain (not "物理删除失败 / 当前位于回收站"); after refresh the
/// row is gone; the stale token cannot be retried (UndoInvalid).
#[test]
fn commit_uncertain_undo_save_reports_uncertain_and_landed_purge_is_visible() {
    let sb = Sandbox::new("commit-uncertain-undo-save");
    let key = Sandbox::key();
    let saved = save_next(&sb, &key, 1);
    let id = saved.snapshot.id;
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();

    inject_commit_uncertain();
    let err = sb.svc().undo_save(&key, id).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUncertain,
        "message: {}",
        err.message
    );
    assert_uncertain_message(&err.message);
    assert!(
        err.message.contains("已移入回收站"),
        "the soft delete definitely committed: {}",
        err.message
    );
    assert!(
        err.message.contains("不会自动重试"),
        "message: {}",
        err.message
    );
    assert_eq!(
        err.warnings,
        vec![format!("快照 #{id} 的最终状态不确定，请刷新确认")]
    );
    assert!(err.target_written.is_none() && err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert_eq!(
        sb.svc().state_version(),
        sv + 1,
        "the committed soft delete bumps once"
    );
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "events: {evs:?}");
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|w| w.contains("随后物理删除结果不确定")),
        "warnings: {warns:?}"
    );

    // The purge actually landed: the row is gone after refresh, and the stale
    // token cannot be retried (UndoInvalid, not a second delete).
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap_err().kind,
        ErrorKind::NotFound,
        "landed purge is visible after refresh"
    );
    let err = sb.svc().undo_save(&key, id).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UndoInvalid, "message: {}", err.message);
    // That was the only row of this vault-only profile -> dropped after refresh.
    assert!(sb.svc().snapshot_data(&key).is_err());
    assert!(sb.svc().profiles().iter().all(|p| p.steam_id != SID));
}

/// P2-1: `purge_snapshot` commit landed but storage reports "提交结果不确定".
/// The error must not say it failed; after refresh the row is gone.
#[test]
fn commit_uncertain_purge_reports_uncertain_and_landed_delete_is_visible() {
    let sb = Sandbox::new("commit-uncertain-purge");
    let key = Sandbox::key();
    let saved = save_next(&sb, &key, 1);
    let id = saved.snapshot.id;
    sb.svc().delete_snapshot(id).unwrap();
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();

    inject_commit_uncertain();
    let err = sb.svc().purge_snapshot(id).unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUncertain,
        "message: {}",
        err.message
    );
    assert_uncertain_message(&err.message);
    assert!(err.target_written.is_none() && err.new_restore_point_id.is_none());
    assert!(err.demoted_restore_point_ids.is_empty());
    assert!(err.warnings.is_empty());
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "an uncertain purge must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        !has_snapshots_changed(&evs, &key),
        "no success event: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, tone, .. }
            if title == "彻底删除结果不确定" && tone == "error")),
        "events: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("彻底删除快照") && w.contains("结果不确定")),
        "warnings: {warns:?}"
    );

    // The purge actually landed: after refresh the row is gone (and the profile
    // with it, since it was a vault-only profile with a single row).
    assert_eq!(
        sb.svc().get_snapshot(id).unwrap_err().kind,
        ErrorKind::NotFound,
        "landed purge is visible after refresh"
    );
    assert!(sb.svc().snapshot_data(&key).is_err());
    assert!(sb.svc().profiles().iter().all(|p| p.steam_id != SID));
}

/// P2-1: `apply_settings` pruning commit landed but storage reports
/// "提交结果不确定". Settings stay saved; the outcome warning must say the
/// prune is uncertain (never "修剪失败"); after refresh the landed prune is
/// visible and the shell got a SnapshotsChanged refresh hint.
#[test]
fn commit_uncertain_prune_reports_uncertain_and_landed_prune_is_visible() {
    let sb = Sandbox::new("commit-uncertain-prune");
    let (key, key2) = seed_auto_fixture(&sb);
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), 11);

    let mut draft = AppSettings::default();
    draft.max_keep = 3;
    draft.interval_minutes = 7;
    inject_commit_uncertain();
    let out = sb.svc().apply_settings(&draft, true).unwrap();
    assert_eq!(
        out.settings.max_keep, 3,
        "settings are saved before pruning"
    );
    assert_eq!(out.settings.interval_minutes, 7);
    assert!(
        out.pruned.is_empty(),
        "removed count is unknown for an uncertain prune: {:?}",
        out.pruned
    );
    assert_eq!(out.state_version, sv + 1);
    assert_eq!(sb.svc().state_version(), sv + 1);
    let w = out
        .warnings
        .iter()
        .find(|w| w.contains("修剪旧自动快照结果不确定"))
        .unwrap_or_else(|| panic!("missing uncertain-prune warning: {:?}", out.warnings));
    assert_uncertain_message(w);
    assert!(w.contains("新设置已保存"), "warning: {w}");
    let warns = sb.svc().take_warnings();
    assert!(
        warns.iter().any(|x| x.contains("修剪旧自动快照结果不确定")),
        "take_warnings: {warns:?}"
    );

    // The prune actually landed: after refresh the 5 unstarred auto-family rows
    // are gone; settings stay saved; manual/starred rows remain.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(
        data.active.len(),
        6,
        "5 unstarred autos were actually pruned"
    );
    assert!(
        data.deleted.is_empty(),
        "pruned rows are hard-deleted (not in the recycle bin)"
    );
    assert_eq!(data.active.iter().filter(|s| s.starred).count(), 2);
    assert_eq!(
        data.active
            .iter()
            .filter(|s| s.category == "manual")
            .count(),
        1
    );
    assert_eq!(sb.svc().settings().unwrap().max_keep, 3);
    let evs = sb.svc().drain_events();
    assert!(evs
        .iter()
        .any(|e| matches!(e, ServiceEvent::SettingsChanged)));
    assert!(
        has_snapshots_changed(&evs, &key),
        "uncertain prune emits SnapshotsChanged so the shell refreshes: {evs:?}"
    );
    // The other profile (2 autos <= max_keep 3) was not in the prune plan.
    let d2 = sb.svc().snapshot_data(&key2).unwrap();
    assert_eq!(d2.active.len(), 3);
    assert!(d2.deleted.is_empty());
}

/// P2-1: explicit `cleanup_expired` commit landed but storage reports
/// "提交结果不确定". The error must not claim failure; after refresh the
/// expired row is gone and the shell got a refresh hint.
#[test]
fn commit_uncertain_cleanup_reports_uncertain_and_landed_cleanup_is_visible() {
    let sb = Sandbox::new("commit-uncertain-cleanup");
    let key = Sandbox::key();
    let (s1, s2) = three_snapshots(&sb, &key);
    sb.clock.advance(10);
    let del_time = sb.clock.now_secs();
    sb.svc().delete_snapshot(s1.id).unwrap();
    sb.clock.set(del_time + 30 * DAY);
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();

    inject_commit_uncertain();
    let err = sb.svc().cleanup_expired().unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUncertain,
        "message: {}",
        err.message
    );
    assert_uncertain_message(&err.message);
    assert_eq!(
        sb.svc().state_version(),
        sv,
        "an uncertain cleanup must not bump state_version"
    );
    let evs = sb.svc().drain_events();
    assert!(
        has_snapshots_changed(&evs, &key),
        "uncertain cleanup announces possible changes: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, ServiceEvent::Notice { title, tone, .. }
            if title == "清理过期快照结果不确定" && tone == "error")),
        "events: {evs:?}"
    );
    let warns = sb.svc().take_warnings();
    assert!(
        warns
            .iter()
            .any(|w| w.contains("清理过期回收站快照结果不确定")),
        "warnings: {warns:?}"
    );

    // The cleanup actually landed: after refresh s1 is gone; s2 + profile stay.
    assert_eq!(
        sb.svc().get_snapshot(s1.id).unwrap_err().kind,
        ErrorKind::NotFound,
        "landed cleanup is visible after refresh"
    );
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.deleted.is_empty());
    assert!(data.active.iter().any(|s| s.id == s2.id));
    assert_eq!(sb.svc().cleanup_expired().unwrap(), 0);
}

// ===========================================================================
// B2 additive: UI state (ui_state / set_ui_state / delete_ui_state) and
// thumbnail_bytes. UI-only helpers: no state_version bump, no events.
// ===========================================================================

/// Read a `ui_state` value straight from the rolling index backup (`.bak`) to
/// prove `set_ui_state` / `delete_ui_state` refresh it (storage L-2).
fn read_ui_state_from_bak(sb: &Sandbox, key: &str) -> Option<String> {
    let conn = rusqlite::Connection::open(sb.vault_dir.join(INDEX_BACKUP_NAME))
        .expect("open index.db.bak");
    conn.query_row(
        "SELECT value FROM ui_state WHERE key = ?1",
        [key],
        |r| r.get::<_, String>(0),
    )
    .ok()
}

/// B2 additive `ui_state` roundtrip: get/set/update/delete, verbatim values,
/// key validation, reserved `active_profile` guard. UI-state writes must not
/// bump `state_version`, emit events, warn, touch settings, or invalidate a
/// pending restore confirmation.
#[test]
fn ui_state_roundtrip_validation_no_events_and_no_confirm_invalidation() {
    let sb = Sandbox::new("ui-state-roundtrip");
    let key = Sandbox::key();
    let (s1, _s2) = three_snapshots(&sb, &key);

    // A restore confirmation taken before UI-state writes must stay valid.
    let preview = sb.svc().preview_restore(&key, s1.id).unwrap();
    let confirm = RestoreConfirm {
        target_exists: preview.target_exists,
        state_version: preview.state_version,
    };
    let sv = sb.svc().state_version();
    let settings_before = sb.svc().settings().unwrap();
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();

    // Unknown key -> None; set/read/update roundtrip; values are stored verbatim.
    assert_eq!(sb.svc().ui_state("theme").unwrap(), None);
    sb.svc().set_ui_state("theme", "dark").unwrap();
    assert_eq!(sb.svc().ui_state("theme").unwrap().as_deref(), Some("dark"));
    sb.svc().set_ui_state("theme", "深色 · 主题").unwrap();
    assert_eq!(sb.svc().ui_state("theme").unwrap().as_deref(), Some("深色 · 主题"));
    let window_json = r#"{"x":10,"y":20,"w":1280,"h":800,"maximized":false}"#;
    sb.svc().set_ui_state("window_state", window_json).unwrap();
    assert_eq!(sb.svc().ui_state("window_state").unwrap().as_deref(), Some(window_json));
    sb.svc().set_ui_state("empty_value", "").unwrap();
    assert_eq!(sb.svc().ui_state("empty_value").unwrap().as_deref(), Some(""));

    // 128-char key accepted; 129 rejected.
    let key128 = "k".repeat(128);
    sb.svc().set_ui_state(&key128, "ok").unwrap();
    assert_eq!(sb.svc().ui_state(&key128).unwrap().as_deref(), Some("ok"));
    sb.svc().delete_ui_state(&key128).unwrap();
    assert_eq!(sb.svc().ui_state(&key128).unwrap(), None);

    // Invalid keys: empty / whitespace-only / control chars; all three methods reject.
    for bad in ["", "   ", "\t\n", "bad\nkey", "nul\0key"] {
        let e = sb.svc().set_ui_state(bad, "x").unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "bad key {bad:?}: {}", e.message);
        assert!(e.message.contains("key"), "message: {}", e.message);
        assert_eq!(sb.svc().ui_state(bad).unwrap_err().kind, ErrorKind::InvalidInput);
        assert_eq!(sb.svc().delete_ui_state(bad).unwrap_err().kind, ErrorKind::InvalidInput);
    }
    let too_long = "k".repeat(129);
    let e = sb.svc().set_ui_state(&too_long, "x").unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    assert!(e.message.contains("过长"), "message: {}", e.message);
    assert_eq!(sb.svc().ui_state(&too_long).unwrap_err().kind, ErrorKind::InvalidInput);
    assert_eq!(sb.svc().delete_ui_state(&too_long).unwrap_err().kind, ErrorKind::InvalidInput);

    // Reserved active_profile key: readable, but writes/deletes are rejected.
    let active_raw = sb
        .svc()
        .ui_state("active_profile")
        .unwrap()
        .expect("first save persisted active_profile");
    assert!(active_raw.contains(SID), "active_profile ui_state: {active_raw}");
    let e = sb.svc().set_ui_state("active_profile", "{}").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "message: {}", e.message);
    assert!(e.message.contains("select_profile"), "message: {}", e.message);
    let e = sb.svc().delete_ui_state("active_profile").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "message: {}", e.message);
    assert_eq!(
        sb.svc().ui_state("active_profile").unwrap().as_deref(),
        Some(active_raw.as_str())
    );
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);

    // Delete removes the row; deleting again / deleting an unknown key is Ok.
    sb.svc().delete_ui_state("theme").unwrap();
    assert_eq!(sb.svc().ui_state("theme").unwrap(), None);
    sb.svc().delete_ui_state("theme").unwrap();
    sb.svc().delete_ui_state("never_set").unwrap();
    assert_eq!(sb.svc().ui_state("empty_value").unwrap().as_deref(), Some(""));

    // UI-state operations neither bump state_version nor emit events/warnings.
    assert_eq!(sb.svc().state_version(), sv, "ui_state writes must not bump state_version");
    let evs = sb.svc().drain_events();
    assert!(evs.is_empty(), "ui_state writes must emit no events: {evs:?}");
    assert!(sb.svc().take_warnings().is_empty(), "successful ui_state writes must not warn");
    let settings_after = sb.svc().settings().unwrap();
    assert_eq!(settings_after.max_keep, settings_before.max_keep);
    assert_eq!(settings_after.interval_minutes, settings_before.interval_minutes);
    assert_eq!(settings_after.close_behavior, settings_before.close_behavior);
    assert_eq!(settings_after.hotkey_save, settings_before.hotkey_save);

    // Because state_version did not change, the confirmation taken before the
    // UI-state writes is still valid and the restore succeeds.
    let out = sb
        .svc()
        .restore(&key, s1.id, Some(&confirm))
        .expect("ui_state writes must not invalidate a pending restore confirm");
    assert!(out.new_restore_point.is_some());
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), small_save(11));
    assert_eq!(sb.svc().ui_state("window_state").unwrap().as_deref(), Some(window_json));
}

/// B2 additive UI state persists across AppService restart, and `set_ui_state` /
/// `delete_ui_state` refresh the rolling index backup (`.bak`). Settings stay
/// separate; the reserved `active_profile` selection is preserved.
#[test]
fn ui_state_persists_across_reopen_and_refreshes_index_backup() {
    let mut sb = Sandbox::new("ui-state-persist");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let _saved = sb.svc().save_current(&key, false).unwrap();
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let sv = sb.svc().state_version();
    let window_json = r#"{"x":10,"y":20,"w":1280,"h":800,"maximized":false}"#;

    sb.svc().set_ui_state("theme", "dark").unwrap();
    sb.svc().set_ui_state("window_state", window_json).unwrap();
    sb.svc().set_ui_state("hint.snapshot_drag", "seen").unwrap();
    assert_eq!(sb.svc().state_version(), sv, "ui_state writes must not bump state_version");
    assert!(sb.svc().drain_events().is_empty(), "ui_state writes must not emit events");
    assert!(sb.svc().take_warnings().is_empty(), "successful ui_state writes must not warn");

    // Storage refreshed the rolling index backup on set.
    assert_eq!(read_ui_state_from_bak(&sb, "theme").as_deref(), Some("dark"));
    assert_eq!(read_ui_state_from_bak(&sb, "window_state").as_deref(), Some(window_json));
    assert_eq!(read_ui_state_from_bak(&sb, "hint.snapshot_drag").as_deref(), Some("seen"));

    // Restart: values persist; the active selection is still `key`.
    sb.reopen();
    assert_eq!(sb.svc().ui_state("theme").unwrap().as_deref(), Some("dark"));
    assert_eq!(sb.svc().ui_state("window_state").unwrap().as_deref(), Some(window_json));
    assert_eq!(sb.svc().ui_state("hint.snapshot_drag").unwrap().as_deref(), Some("seen"));
    assert_eq!(sb.svc().ui_state("never_set").unwrap(), None);
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);
    assert_eq!(sb.svc().state_version(), 0, "fresh open starts at state_version 0");
    let _ = sb.svc().drain_events();

    // Delete persists across a restart too, and refreshes `.bak`.
    sb.svc().delete_ui_state("hint.snapshot_drag").unwrap();
    assert_eq!(read_ui_state_from_bak(&sb, "hint.snapshot_drag"), None);
    assert_eq!(read_ui_state_from_bak(&sb, "theme").as_deref(), Some("dark"));
    assert_eq!(sb.svc().state_version(), 0, "ui_state delete must not bump state_version");
    assert!(sb.svc().drain_events().is_empty(), "ui_state delete must emit no events");
    assert!(sb.svc().take_warnings().is_empty(), "successful ui_state delete must not warn");
    sb.reopen();
    assert_eq!(sb.svc().ui_state("hint.snapshot_drag").unwrap(), None);
    assert_eq!(sb.svc().ui_state("theme").unwrap().as_deref(), Some("dark"));
    assert_eq!(sb.svc().ui_state("window_state").unwrap().as_deref(), Some(window_json));

    // The reserved active_profile key is readable (JSON) and still points at key.
    let raw = sb.svc().ui_state("active_profile").unwrap().expect("active_profile persisted");
    assert!(raw.contains(SID) && raw.contains(FILE), "active_profile: {raw}");
    assert_eq!(sb.svc().active_profile().unwrap().steam_id, SID);
    // ...and the guard still holds after a restart.
    assert_eq!(sb.svc().set_ui_state("active_profile", "x").unwrap_err().kind, ErrorKind::Conflict);
    assert_eq!(sb.svc().delete_ui_state("active_profile").unwrap_err().kind, ErrorKind::Conflict);
}

/// B2 additive `thumbnail_bytes`: Some(exact JPEG bytes) for a snapshot created
/// with a thumbnail; Ok(None) for manual saves / restore points / unknown or
/// negative ids; deleted rows keep their thumbnail until purged. Read-only: no
/// state_version bump, no events, no warnings, profile list untouched.
#[test]
fn thumbnail_bytes_none_some_unknown_and_no_state_change() {
    let mut sb = Sandbox::new("thumbnail-bytes");
    let key = Sandbox::key();
    sb.write_save(&key, &small_save(1));
    let manual = sb.svc().save_current(&key, false).unwrap().snapshot;
    let sv = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();

    // Manual saves carry no thumbnail; unknown/negative ids are also Ok(None).
    assert_eq!(sb.svc().thumbnail_bytes(manual.id).unwrap(), None, "manual save has no thumbnail");
    assert_eq!(sb.svc().thumbnail_bytes(987_654).unwrap(), None, "unknown id -> Ok(None)");
    assert_eq!(sb.svc().thumbnail_bytes(0).unwrap(), None);
    assert_eq!(sb.svc().thumbnail_bytes(-5).unwrap(), None);

    // A snapshot created with a JPEG thumbnail (auto category has no B1 service
    // entry point, so seed it through the shared vault).
    let mut jpeg = vec![0x41u8; 20_000];
    jpeg[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let with_thumb = sb.with_vault(|v| {
        v.create_snapshot(
            &SID,
            FILE,
            "带缩略图",
            "auto",
            false,
            &small_save(77),
            &SaveMetadata::default(),
            Some(&jpeg),
            false,
        )
        .expect("seed create_snapshot")
        .expect("seed snapshot")
    });
    assert!(with_thumb.has_thumb);
    assert_eq!(
        sb.svc().thumbnail_bytes(with_thumb.id).unwrap().as_deref(),
        Some(jpeg.as_slice())
    );
    // The bytes are an owned copy: mutating the returned Vec does not corrupt the vault.
    let mut got = sb.svc().thumbnail_bytes(with_thumb.id).unwrap().unwrap();
    got[0] = 0x00;
    assert_eq!(
        sb.svc().thumbnail_bytes(with_thumb.id).unwrap().as_deref(),
        Some(jpeg.as_slice()),
        "thumbnail_bytes returns a fresh copy"
    );

    // A restore point (created by restore) has no thumbnail either.
    let rp = sb.svc().restore(&key, manual.id, None).unwrap().new_restore_point.unwrap();
    assert_eq!(sb.svc().thumbnail_bytes(rp.id).unwrap(), None, "restore point has no thumbnail");

    // Read-only: after the restore's single bump, thumbnail reads change nothing.
    let sv_after_restore = sb.svc().state_version();
    assert_eq!(sv_after_restore, sv + 1, "only the restore bumped state_version");
    let _ = sb.svc().drain_events();
    let _ = sb.svc().take_warnings();
    let profiles_before: Vec<(String, String, bool, u64)> = sb
        .svc()
        .profiles()
        .iter()
        .map(|p| (p.steam_id.clone(), p.filename.clone(), p.on_disk, p.modified_at))
        .collect();
    assert_eq!(
        sb.svc().thumbnail_bytes(with_thumb.id).unwrap().as_deref(),
        Some(jpeg.as_slice())
    );
    assert_eq!(sb.svc().thumbnail_bytes(manual.id).unwrap(), None);
    assert_eq!(sb.svc().state_version(), sv_after_restore, "thumbnail_bytes must not bump state_version");
    assert!(sb.svc().drain_events().is_empty(), "thumbnail_bytes must emit no events");
    assert!(sb.svc().take_warnings().is_empty(), "thumbnail_bytes must not warn");
    let profiles_after: Vec<(String, String, bool, u64)> = sb
        .svc()
        .profiles()
        .iter()
        .map(|p| (p.steam_id.clone(), p.filename.clone(), p.on_disk, p.modified_at))
        .collect();
    assert_eq!(profiles_after, profiles_before, "thumbnail_bytes must not change the profile list");

    // Deleted rows in the recycle bin keep their thumbnail until permanently purged.
    sb.svc().delete_snapshot(with_thumb.id).unwrap();
    assert_eq!(
        sb.svc().thumbnail_bytes(with_thumb.id).unwrap().as_deref(),
        Some(jpeg.as_slice()),
        "recycle-bin row still has its thumbnail"
    );
    sb.svc().purge_snapshot(with_thumb.id).unwrap();
    assert_eq!(sb.svc().thumbnail_bytes(with_thumb.id).unwrap(), None, "purged row has no thumbnail");

    // Still readable after a service restart while the row exists.
    let with_thumb2 = sb.with_vault(|v| {
        v.create_snapshot(
            &SID,
            FILE,
            "带缩略图2",
            "auto",
            false,
            &small_save(78),
            &SaveMetadata::default(),
            Some(&jpeg),
            false,
        )
        .expect("seed create_snapshot")
        .expect("seed snapshot")
    });
    sb.reopen();
    assert_eq!(
        sb.svc().thumbnail_bytes(with_thumb2.id).unwrap().as_deref(),
        Some(jpeg.as_slice())
    );
    assert_eq!(sb.svc().thumbnail_bytes(987_654).unwrap(), None);
    assert_eq!(sb.svc().thumbnail_bytes(with_thumb.id).unwrap(), None, "purged id stays None after restart");
}

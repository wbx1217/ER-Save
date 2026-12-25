//! Batch 5 core command tests (`service::b5`): journal inspect, snapshot export,
//! save-location target and game launch target resolution.
//!
//! Everything is sandboxed: each test gets its own directory under
//! `<crate>/target/test-tmp/b5-core-<tag>-<pid>-<n>`, a `FakeClock`,
//! `read_stable_wait_ms = 0` and no sleeps. Nothing here touches the real vault,
//! the real save root, the registry, Steam or a real game executable.
//!
//! Covered:
//! - inspect: synthetic BND4 with 2 active + 1 deleted slot (characters, deleted
//!   count, record fields, read-only), deleted snapshots inspectable, unknown id;
//! - export: byte-identical copy + tmp cleanup, same-name refusal / confirmed
//!   overwrite, rejected destinations inside the save root, rejected live-save
//!   targets, deleted / unknown snapshots, invalid dest dirs, failure cleanup
//!   (target occupied by a directory, read-only same-name copy on Windows),
//!   vault-only snapshot export, Windows case-insensitive path checks;
//! - save_location_target: live directory, fallback to save_root on missing
//!   directory or missing file, fallback to an ancestor when save_root is gone,
//!   no active profile;
//! - resolve_game_launch_target: configured path wins (quotes/whitespace
//!   stripped, detection not called), nonexistent path/dir rejected, empty
//!   configured falls back to injectable detection via
//!   `resolve_launch_target_with` (no dependency on the machine's Steam state).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::clock::FakeClock;
use gracevault_core::elden;
use gracevault_core::service::*;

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

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Deterministic pseudo-random 8 KiB payload (small enough that export tests
/// are fast; not a real save, so the character parser yields an empty list).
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

/// Synthetic minimal `ER0000.sl2`-shaped BND4 buffer (same layout as the
/// `elden::tests` fixture) with two active slots and one deleted slot:
/// - slot 0 "Tarnished", level 150, 36 000 s, full PlayerGameData
///   (stats / runes / Moonveil+10 / Shard of Alexander / Haligtree map);
/// - slot 1 "Moonlit", level 80, 72 000 s, summary only;
/// - slot 2 "OldHero", inactive → counted in `deleted_slot_count`.
fn synthetic_save() -> Vec<u8> {
    let mut buf = vec![0u8; 0x19603B0];
    buf[0..4].copy_from_slice(b"BND4");

    // Slot 0: USER_DATA0 block at 0x300, size 0x20000.
    let slot0_off = 0x300usize;
    let slot0_sz = 0x20000u64;
    let d0 = 0x40;
    buf[d0 + 0x08..d0 + 0x10].copy_from_slice(&slot0_sz.to_le_bytes());
    buf[d0 + 0x10..d0 + 0x14].copy_from_slice(&(slot0_off as u32).to_le_bytes());
    // MapID m15_00_00_00 (Haligtree / Malenia) at slot0 + 0x14..0x18 reversed.
    buf[slot0_off + 0x17] = 15;

    // PlayerGameData at slot0 + 0x2000: stats sum 229 = level 150 + 79.
    let lv_off = slot0_off + 0x2000;
    let stats = [60u32, 25, 35, 50, 20, 10, 19, 10];
    for (i, &val) in stats.iter().enumerate() {
        let o = lv_off - 44 + i * 4;
        buf[o..o + 4].copy_from_slice(&val.to_le_bytes());
    }
    buf[lv_off..lv_off + 4].copy_from_slice(&150u32.to_le_bytes());
    buf[lv_off + 4..lv_off + 8].copy_from_slice(&88_888u32.to_le_bytes()); // current runes
    buf[lv_off + 8..lv_off + 12].copy_from_slice(&9_999_999u32.to_le_bytes()); // runes memory
    buf[lv_off + 0x298..lv_off + 0x29C].copy_from_slice(&9_020_010u32.to_le_bytes()); // Moonveil +10
    buf[lv_off + 0x2D8..lv_off + 0x2DC].copy_from_slice(&1231u32.to_le_bytes()); // Shard of Alexander

    // USER_DATA10 descriptor (entry 10) + summary base.
    let ud10_off = 0x19003A0usize;
    let d10 = 0x40 + 10 * 0x20;
    buf[d10 + 0x10..d10 + 0x14].copy_from_slice(&(ud10_off as u32).to_le_bytes());
    // Active flags: slot 0 and 1 active, slot 2 deleted (name still present).
    buf[ud10_off + 0x1964] = 1;
    buf[ud10_off + 0x1964 + 1] = 1;
    buf[ud10_off + 0x1964 + 2] = 0;

    let s0 = ud10_off + 0x196E;
    let put_name = |buf: &mut Vec<u8>, at: usize, name: &str| {
        let enc: Vec<u8> = name
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        buf[at..at + enc.len()].copy_from_slice(&enc);
    };
    put_name(&mut buf, s0, "Tarnished");
    buf[s0 + 0x22..s0 + 0x26].copy_from_slice(&150u32.to_le_bytes());
    buf[s0 + 0x26..s0 + 0x2A].copy_from_slice(&36_000u32.to_le_bytes());
    buf[s0 + 0x2A..s0 + 0x2E].copy_from_slice(&9_999_999u32.to_le_bytes());

    let s1 = s0 + 0x24C;
    put_name(&mut buf, s1, "Moonlit");
    buf[s1 + 0x22..s1 + 0x26].copy_from_slice(&80u32.to_le_bytes());
    buf[s1 + 0x26..s1 + 0x2A].copy_from_slice(&72_000u32.to_le_bytes());

    let s2 = s0 + 2 * 0x24C;
    put_name(&mut buf, s2, "OldHero");

    buf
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
        let root = base_tmp().join(format!("b5-core-{tag}-{}-{n}", std::process::id()));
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
        let svc = AppService::open_with_clock(config.clone(), Arc::new(clock.clone()))
            .expect("open service");
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            svc: Some(svc),
        }
    }

    fn svc(&self) -> &AppService {
        self.svc.as_ref().expect("service is open")
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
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

    fn exports_dir(&self) -> PathBuf {
        self.root.join("exports")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.svc.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Write `bytes` to the profile's live save file and create a manual snapshot
/// through the real service flow; make sure that profile is the active one.
fn save_snapshot(sb: &Sandbox, key: &ProfileKey, bytes: &[u8]) -> SaveOutcome {
    sb.write_save(key, bytes);
    sb.clock.advance_millis(1500);
    let out = sb.svc().save_current(key, false).expect("save_current");
    let is_active = sb
        .svc()
        .active_profile()
        .map(|p| p.steam_id == key.steam_id && p.filename.eq_ignore_ascii_case(&key.filename))
        .unwrap_or(false);
    if !is_active {
        sb.svc().select_profile(key).expect("select_profile");
    }
    out
}

/// Hash every file under the vault except SQLite's reader-side `-shm` sidecar
/// (which SQLite may touch on pure reads); used to prove inspect/export never
/// modify the vault (index, WAL, backups, blobs, thumbnails, meta).
fn vault_fingerprint(sb: &Sandbox) -> Vec<(String, String)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .to_string();
                let bytes = fs::read(&p).unwrap_or_default();
                out.push((rel, hash(&bytes)));
            }
        }
    }
    let mut out = Vec::new();
    walk(&sb.vault_dir, &sb.vault_dir, &mut out);
    out.retain(|(rel, _)| !rel.ends_with("-shm"));
    out.sort();
    out
}

fn list_dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

/// True when `dir` contains no `.gvtmp` residue.
fn no_tmp_files(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".gvtmp")),
        Err(_) => true,
    }
}

// ===========================================================================
// inspect_snapshot
// ===========================================================================

#[test]
fn inspect_snapshot_parses_multi_character_save_without_modifying_vault() {
    let sb = Sandbox::new("inspect-multi");
    let bytes = synthetic_save();
    let saved = save_snapshot(&sb, &Sandbox::key(), &bytes);
    let id = saved.snapshot.id;
    let record = sb.svc().get_snapshot(id).expect("record");
    let version_before = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let vault_before = vault_fingerprint(&sb);

    let details = sb.svc().inspect_snapshot(id).expect("inspect");

    // Record-derived fields.
    assert_eq!(details.snapshot_id, id);
    assert_eq!(details.filename, FILE);
    assert_eq!(details.raw_size, record.raw_size);
    assert_eq!(details.raw_size, bytes.len() as u64);
    assert_eq!(details.stored_size, record.stored_size);
    assert!(details.stored_size > 0);
    assert_eq!(details.raw_hash, record.raw_hash);
    assert_eq!(details.raw_hash, hash(&bytes));

    // Parsed characters: two active slots sorted by playtime desc, one deleted.
    assert_eq!(details.deleted_slot_count, 1);
    let names: Vec<&str> = details.characters.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Moonlit", "Tarnished"]);
    assert_eq!(details.characters.len(), 2);

    let moonlit = &details.characters[0];
    assert_eq!(moonlit.slot_index, 2);
    assert_eq!(moonlit.level, 80);
    assert_eq!(moonlit.playtime_secs, 72_000);
    assert_eq!(moonlit.runes_memory, 0);

    let tarnished = &details.characters[1];
    assert_eq!(tarnished.slot_index, 1);
    assert_eq!(tarnished.level, 150);
    assert_eq!(tarnished.playtime_secs, 36_000);
    assert_eq!(tarnished.runes, Some(88_888));
    assert_eq!(tarnished.runes_memory, 9_999_999);
    let stats = tarnished.stats.as_ref().expect("stats parsed");
    assert_eq!((stats.vigor, stats.strength), (60, 50));
    assert_eq!(tarnished.equipment.talismans, vec!["亚历山大的碎片"]);
    assert_eq!(tarnished.equipment.weapons.len(), 1);
    assert!(tarnished.equipment.weapons[0].name.contains("玛莲妮亚"));
    assert!(tarnished.location_name.contains("圣树"));
    assert!(tarnished.location_aliases.contains("女武神"));

    // Exactly the output of the shared parser (schema and values).
    let (direct_chars, direct_deleted) = elden::parse_all_characters_with_deleted(&bytes);
    assert_eq!(direct_deleted, details.deleted_slot_count);
    assert_eq!(
        serde_json::to_value(&direct_chars).unwrap(),
        serde_json::to_value(&details.characters).unwrap()
    );

    // Read-only: no state bump, no events, no vault/index/blob byte changes,
    // snapshot record unchanged.
    assert_eq!(sb.svc().state_version(), version_before);
    assert!(sb.svc().drain_events().is_empty());
    assert_eq!(vault_fingerprint(&sb), vault_before);
    assert_eq!(sb.svc().get_snapshot(id).unwrap().raw_hash, record.raw_hash);
}

#[test]
fn inspect_snapshot_allows_deleted_and_errors_on_unknown() {
    let sb = Sandbox::new("inspect-deleted");
    let bytes = small_save(7);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    sb.svc().delete_snapshot(id).expect("delete");

    // Deleted (recycle-bin) rows are still inspectable for the journal modal.
    let details = sb.svc().inspect_snapshot(id).expect("inspect deleted");
    assert_eq!(details.snapshot_id, id);
    assert_eq!(details.filename, FILE);
    assert_eq!(details.raw_size, bytes.len() as u64);
    assert_eq!(details.raw_hash, hash(&bytes));
    // Not BND4-shaped → parser yields an empty list, still a successful inspect.
    assert!(details.characters.is_empty());
    assert_eq!(details.deleted_slot_count, 0);

    let err = sb.svc().inspect_snapshot(9_999_999).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(err.message.contains("不存在"), "{}", err.message);
}

// ===========================================================================
// export_snapshot / export_target_path
// ===========================================================================

#[test]
fn export_snapshot_writes_identical_bytes_and_leaves_no_tmp() {
    let sb = Sandbox::new("export-ok");
    let bytes = small_save(41);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let record = sb.svc().get_snapshot(id).expect("record");
    let live_before = fs::read(sb.save_path(&Sandbox::key())).unwrap();
    let version_before = sb.svc().state_version();
    let _ = sb.svc().drain_events();
    let vault_before = vault_fingerprint(&sb);

    let exports = sb.exports_dir();

    // export_target_path is pure: no directory/file is created.
    let target = sb.svc().export_target_path(id, &exports).expect("target");
    assert_eq!(target, exports.join(FILE));
    assert!(!exports.exists());

    let out = sb
        .svc()
        .export_snapshot(id, &exports, false)
        .expect("export");
    assert_eq!(out.path, exports.join(FILE));
    assert_eq!(out.filename, FILE);
    assert_eq!(out.raw_hash, record.raw_hash);
    assert!(!out.overwritten);

    // Exported copy is byte-identical, BLAKE3 matches, no temp residue.
    let exported = fs::read(&out.path).expect("read export");
    assert_eq!(exported, bytes);
    assert_eq!(hash(&exported), record.raw_hash);
    assert!(no_tmp_files(&exports));
    assert_eq!(list_dir_names(&exports), vec![FILE.to_string()]);

    // Source save, snapshot and vault untouched; no events / state bump.
    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), live_before);
    assert_eq!(sb.svc().state_version(), version_before);
    assert!(sb.svc().drain_events().is_empty());
    assert_eq!(vault_fingerprint(&sb), vault_before);
    assert_eq!(sb.svc().get_snapshot(id).unwrap().raw_hash, record.raw_hash);
    assert_eq!(sb.svc().inspect_snapshot(id).unwrap().raw_hash, record.raw_hash);
}

#[test]
fn export_same_name_requires_overwrite_and_replaces_export_copy() {
    let sb = Sandbox::new("export-overwrite");
    let bytes = small_save(42);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let exports = sb.exports_dir();
    fs::create_dir_all(&exports).unwrap();
    let target = exports.join(FILE);
    fs::write(&target, b"old export copy").unwrap();

    // target_path still returns the path: the app checks `exists()` and asks the
    // user to confirm overwrite.
    assert_eq!(sb.svc().export_target_path(id, &exports).unwrap(), target);

    // overwrite = false → Conflict, message contains the confirm marker.
    let err = sb.svc().export_snapshot(id, &exports, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(err.message.contains("同名文件已存在"), "{}", err.message);
    assert_eq!(fs::read(&target).unwrap(), b"old export copy");
    assert!(no_tmp_files(&exports));
    assert_eq!(list_dir_names(&exports), vec![FILE.to_string()]);

    // overwrite = true → replaces the export copy only.
    let out = sb
        .svc()
        .export_snapshot(id, &exports, true)
        .expect("overwrite");
    assert!(out.overwritten);
    assert_eq!(out.path, target);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert!(no_tmp_files(&exports));
    assert_eq!(list_dir_names(&exports), vec![FILE.to_string()]);
    // The live save is unchanged.
    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), bytes);

    // overwrite = true with no existing same-name file → overwritten = false.
    fs::remove_file(&target).unwrap();
    let out2 = sb
        .svc()
        .export_snapshot(id, &exports, true)
        .expect("fresh export");
    assert!(!out2.overwritten);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert!(no_tmp_files(&exports));
}

#[test]
fn export_rejects_destinations_inside_save_root() {
    let sb = Sandbox::new("export-inside-root");
    let bytes = small_save(43);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let root = sb.save_root.clone();
    let sid_dir = root.join(&Sandbox::key().steam_id);

    let inside_cases = [
        root.clone(),
        root.join("exports"),
        root.join("nested").join("deeper"),
        sid_dir.join("nested"),
        root.join("..").join("EldenRing").join("exports"),
    ];
    for dest in &inside_cases {
        let e = sb.svc().export_target_path(id, dest).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "dest {}", dest.display());
        assert!(e.message.contains("存档根目录内"), "{}", e.message);
        let e2 = sb.svc().export_snapshot(id, dest, true).unwrap_err();
        assert_eq!(e2.kind, ErrorKind::InvalidInput, "dest {}", dest.display());
        assert!(e2.message.contains("存档根目录内"), "{}", e2.message);
    }

    // Nothing was created inside the save root, no temp residue anywhere.
    assert!(!root.join("exports").exists());
    assert!(!root.join("nested").exists());
    assert!(!sid_dir.join("nested").exists());
    assert!(no_tmp_files(&root));
    assert!(no_tmp_files(&sid_dir));
    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), bytes);

    // A sibling whose name merely shares the "EldenRing" prefix is NOT inside.
    let sibling = sb.root.join("EldenRing-exports");
    let target = sb.svc().export_target_path(id, &sibling).expect("sibling");
    assert_eq!(target, sibling.join(FILE));
    let out = sb.svc().export_snapshot(id, &sibling, false).expect("sibling export");
    assert_eq!(fs::read(&out.path).unwrap(), bytes);
    assert!(no_tmp_files(&sibling));
}

#[test]
fn export_rejects_target_equal_to_live_save() {
    let sb = Sandbox::new("export-live-target");
    let bytes = small_save(44);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let live_dir = sb.save_root.join(&Sandbox::key().steam_id);
    let live_file = live_dir.join(FILE);

    // dest_dir = the profile's own live directory → target == live save file.
    let err = sb.svc().export_target_path(id, &live_dir).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(
        err.message.contains("现有存档文件") && err.message.contains("live 存档"),
        "{}",
        err.message
    );
    let err2 = sb.svc().export_snapshot(id, &live_dir, true).unwrap_err();
    assert_eq!(err2.kind, ErrorKind::InvalidInput);
    assert!(err2.message.contains("现有存档文件"), "{}", err2.message);

    // Live save, snapshot and directory contents untouched; no tmp residue.
    assert_eq!(fs::read(&live_file).unwrap(), bytes);
    assert_eq!(list_dir_names(&live_dir), vec![FILE.to_string()]);
    assert!(no_tmp_files(&live_dir));
    assert_eq!(sb.svc().get_snapshot(id).unwrap().raw_hash, hash(&bytes));
}

#[test]
fn export_rejects_deleted_and_unknown_snapshots() {
    let sb = Sandbox::new("export-deleted");
    let bytes = small_save(45);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    sb.svc().delete_snapshot(id).expect("delete");
    let exports = sb.exports_dir();

    // Deleted snapshot: clear Chinese error telling the user to restore first.
    let e = sb.svc().export_target_path(id, &exports).unwrap_err();
    assert!(
        matches!(e.kind, ErrorKind::InvalidInput | ErrorKind::NotFound),
        "{:?}",
        e.kind
    );
    assert!(e.message.contains("已删除"), "{}", e.message);
    assert!(e.message.contains("恢复"), "{}", e.message);
    let e2 = sb.svc().export_snapshot(id, &exports, true).unwrap_err();
    assert!(
        matches!(e2.kind, ErrorKind::InvalidInput | ErrorKind::NotFound),
        "{:?}",
        e2.kind
    );
    assert!(e2.message.contains("恢复"), "{}", e2.message);
    assert!(!exports.exists());

    // Unknown snapshot id.
    let e3 = sb.svc().export_target_path(9_876_543, &exports).unwrap_err();
    assert_eq!(e3.kind, ErrorKind::NotFound);
    assert!(e3.message.contains("不存在"), "{}", e3.message);
    let e4 = sb
        .svc()
        .export_snapshot(9_876_543, &exports, false)
        .unwrap_err();
    assert_eq!(e4.kind, ErrorKind::NotFound);
    assert!(e4.message.contains("不存在"), "{}", e4.message);

    // Nothing was written; the deleted row is still safely in the recycle bin.
    assert!(!exports.exists());
    assert!(sb.svc().get_snapshot(id).unwrap().deleted);
    assert_eq!(sb.svc().inspect_snapshot(id).unwrap().raw_hash, hash(&bytes));
}

#[test]
fn export_target_path_rejects_invalid_dest_dir_and_never_writes() {
    let sb = Sandbox::new("export-target-validate");
    let bytes = small_save(46);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;

    // Empty dest_dir.
    let e = sb.svc().export_target_path(id, Path::new("")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    assert!(e.message.contains("导出目录不能为空"), "{}", e.message);
    let e = sb.svc().export_snapshot(id, Path::new(""), false).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);

    // dest_dir is an existing regular file.
    let blocker = sb.root.join("not-a-dir.txt");
    fs::write(&blocker, b"x").unwrap();
    let e = sb.svc().export_target_path(id, &blocker).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    assert!(e.message.contains("不是文件夹"), "{}", e.message);
    let e2 = sb.svc().export_snapshot(id, &blocker, false).unwrap_err();
    assert_eq!(e2.kind, ErrorKind::InvalidInput);
    assert_eq!(fs::read(&blocker).unwrap(), b"x");

    // A not-yet-existing nested directory is valid for target_path and stays
    // uncreated; export_snapshot creates it and writes the copy.
    let planned = sb.exports_dir().join("nested").join("deeper");
    let target = sb.svc().export_target_path(id, &planned).expect("planned target");
    assert_eq!(target, planned.join(FILE));
    assert!(!sb.exports_dir().exists());

    let out = sb
        .svc()
        .export_snapshot(id, &planned, false)
        .expect("nested export");
    assert_eq!(out.path, planned.join(FILE));
    assert_eq!(fs::read(&out.path).unwrap(), bytes);
    assert!(no_tmp_files(&planned));
    assert_eq!(list_dir_names(&planned), vec![FILE.to_string()]);
}

#[test]
fn export_failure_when_target_is_a_directory_leaves_no_tmp() {
    let sb = Sandbox::new("export-fail-dir");
    let bytes = small_save(47);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let exports = sb.exports_dir();
    fs::create_dir_all(&exports).unwrap();
    // Occupy the target file name with a directory containing data.
    let target_dir = exports.join(FILE);
    fs::create_dir_all(target_dir.join("keep")).unwrap();
    fs::write(target_dir.join("keep").join("x.txt"), b"keep").unwrap();

    for overwrite in [false, true] {
        let e = sb.svc().export_snapshot(id, &exports, overwrite).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{}", e.message);
        assert!(e.message.contains("文件夹"), "{}", e.message);
        assert!(no_tmp_files(&exports));
        assert_eq!(
            fs::read(target_dir.join("keep").join("x.txt")).unwrap(),
            b"keep"
        );
    }
    assert_eq!(list_dir_names(&exports), vec![FILE.to_string()]);
    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), bytes);
}

#[cfg(windows)]
#[test]
fn export_overwrite_locked_target_fails_after_tmp_and_cleans_up() {
    use std::os::windows::fs::OpenOptionsExt;

    let sb = Sandbox::new("export-fail-locked");
    let bytes = small_save(48);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let exports = sb.exports_dir();
    fs::create_dir_all(&exports).unwrap();
    let target = exports.join(FILE);
    fs::write(&target, b"old locked export").unwrap();

    // Hold the existing export copy open without sharing delete
    // (FILE_SHARE_READ | FILE_SHARE_WRITE only): the temp file can still be
    // created/written/verified in the same directory and the old copy can be
    // read, but removing the existing copy fails (sharing violation) → any
    // failure after the tmp was written must clean it up, keep the old copy and
    // leave the live save untouched.
    let holder = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&target)
        .expect("open target without delete sharing");

    let e = sb.svc().export_snapshot(id, &exports, true).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Io, "{}", e.message);
    assert!(
        e.message.contains("无法替换") && e.message.contains("已清理临时文件"),
        "{}",
        e.message
    );
    assert!(no_tmp_files(&exports));
    assert_eq!(list_dir_names(&exports), vec![FILE.to_string()]);
    assert_eq!(fs::read(&target).unwrap(), b"old locked export");
    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), bytes);

    drop(holder);
    // Once the handle is released the same overwrite succeeds cleanly.
    let out = sb.svc().export_snapshot(id, &exports, true).expect("retry");
    assert!(out.overwritten);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert!(no_tmp_files(&exports));
}

#[test]
fn export_works_for_vault_only_snapshot_after_live_save_removed() {
    let sb = Sandbox::new("export-vault-only");
    let bytes = small_save(53);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let live_dir = sb.save_root.join(&Sandbox::key().steam_id);
    fs::remove_file(sb.save_path(&Sandbox::key())).unwrap();
    sb.svc().refresh_profiles();
    assert!(
        sb.svc().profiles().iter().all(|p| !p.on_disk),
        "profile should now be vault-only"
    );
    assert_eq!(sb.svc().active_profile().expect("active").steam_id, SID);

    let exports = sb.exports_dir();
    let out = sb
        .svc()
        .export_snapshot(id, &exports, false)
        .expect("vault-only export");
    assert_eq!(out.path, exports.join(FILE));
    assert_eq!(fs::read(&out.path).unwrap(), bytes);
    assert!(no_tmp_files(&exports));
    assert_eq!(sb.svc().get_snapshot(id).unwrap().id, id);

    // The identity's live path is protected even though the file is gone and
    // its directory is empty.
    let e = sb.svc().export_target_path(id, &live_dir).unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    assert!(e.message.contains("现有存档文件"), "{}", e.message);
    assert!(!live_dir.join(FILE).exists());
}

#[cfg(windows)]
#[test]
fn export_path_checks_are_case_insensitive_on_windows() {
    let sb = Sandbox::new("export-case");
    let bytes = small_save(52);
    let id = save_snapshot(&sb, &Sandbox::key(), &bytes).snapshot.id;
    let exports = sb.exports_dir();
    fs::create_dir_all(&exports).unwrap();
    fs::write(exports.join(FILE), b"old copy").unwrap();

    // Upper-cased destination spelling resolves to the same existing folder:
    // same-name detection must still trigger.
    let upper_exports = sb.root.join("EXPORTS");
    let e = sb.svc().export_snapshot(id, &upper_exports, false).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{}", e.message);
    assert!(e.message.contains("同名文件已存在"), "{}", e.message);
    assert_eq!(fs::read(exports.join(FILE)).unwrap(), b"old copy");
    assert!(no_tmp_files(&exports));

    // Upper-cased save-root spelling is still inside the save root / equal to
    // the live save target.
    let upper_root = PathBuf::from(sb.save_root.to_string_lossy().to_uppercase());
    let e = sb
        .svc()
        .export_target_path(id, &upper_root.join(&Sandbox::key().steam_id))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput, "{}", e.message);
    assert!(e.message.contains("现有存档文件"), "{}", e.message);

    let e = sb
        .svc()
        .export_target_path(id, &upper_root.join("somewhere-else"))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput, "{}", e.message);
    assert!(e.message.contains("存档根目录内"), "{}", e.message);

    assert_eq!(fs::read(sb.save_path(&Sandbox::key())).unwrap(), bytes);
}

// ===========================================================================
// save_location_target
// ===========================================================================

#[test]
fn save_location_prefers_live_directory_when_save_exists() {
    let sb = Sandbox::new("loc-normal");
    let bytes = small_save(50);
    let _ = save_snapshot(&sb, &Sandbox::key(), &bytes);

    let loc = sb.svc().save_location_target().expect("location");
    let live_dir = sb.save_root.join(&Sandbox::key().steam_id);
    assert_eq!(loc.path, live_dir);
    assert!(!loc.fallback);
    assert!(loc.note.is_none());
    assert!(loc.path.is_dir());
    assert!(loc.path.join(FILE).is_file());
}

#[test]
fn save_location_falls_back_to_save_root_when_live_dir_or_file_missing() {
    let sb = Sandbox::new("loc-fallback");
    let bytes = small_save(51);
    let _ = save_snapshot(&sb, &Sandbox::key(), &bytes);
    let live_dir = sb.save_root.join(&Sandbox::key().steam_id);
    assert_eq!(sb.svc().save_location_target().unwrap().path, live_dir);

    // 1) Directory + file removed (vault-only identity) → save_root fallback.
    fs::remove_file(sb.save_path(&Sandbox::key())).unwrap();
    fs::remove_dir_all(&live_dir).unwrap();
    let loc = sb.svc().save_location_target().expect("fallback root");
    assert_eq!(loc.path, sb.save_root);
    assert!(loc.fallback);
    let note = loc.note.expect("fallback note");
    assert!(note.contains("原存档目录不可用"), "{note}");
    assert!(
        note.contains(&sb.save_root.display().to_string()),
        "{note}"
    );
    assert!(!live_dir.exists(), "fallback must not create directories");

    // 2) Save file missing while its directory still exists (directory/file
    //    loss both fall back per contract) → save_root fallback with note.
    fs::create_dir_all(&live_dir).unwrap();
    let loc = sb.svc().save_location_target().expect("fallback file");
    assert_eq!(loc.path, sb.save_root);
    assert!(loc.fallback);
    let note = loc.note.expect("file-missing note");
    assert!(note.contains("原存档文件不可用"), "{note}");
    assert!(note.contains(FILE), "{note}");

    // 3) save_root itself gone → nearest usable existing ancestor, with note.
    fs::remove_dir_all(&live_dir).unwrap();
    let root = sb.root.clone();
    fs::remove_dir_all(&sb.save_root).unwrap();
    let loc = sb.svc().save_location_target().expect("fallback ancestor");
    assert_eq!(loc.path, root);
    assert!(loc.fallback);
    let note = loc.note.expect("ancestor note");
    assert!(note.contains("存档根目录"), "{note}");
    assert!(
        note.contains(&sb.save_root.display().to_string()),
        "{note}"
    );
    assert!(!sb.save_root.exists(), "fallback must not create directories");
}

#[test]
fn save_location_errors_without_active_profile() {
    let sb = Sandbox::new("loc-none");
    assert!(sb.svc().active_profile().is_none());
    let e = sb.svc().save_location_target().unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(e.message.contains("尚未选择档案"), "{}", e.message);
}

// ===========================================================================
// resolve_game_launch_target / resolve_launch_target_with
// ===========================================================================

#[test]
fn launch_target_prefers_configured_existing_file_and_strips_quotes() {
    let sb = Sandbox::new("launch-configured");
    let exe = sb.root.join("fake game dir").join("fake_game.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, b"MZ fake launcher").unwrap();
    let exe_s = exe.to_string_lossy().to_string();

    // Configured path wins; detection must not even be called.
    let got = sb
        .svc()
        .resolve_game_launch_target(&exe_s)
        .expect("configured path");
    assert_eq!(got, exe_s);
    let got = resolve_launch_target_with(&format!("  \"{exe_s}\"  "), || {
        panic!("detect must not be called when configured is non-empty")
    })
    .expect("double-quoted");
    assert_eq!(got, exe_s);
    let got = resolve_launch_target_with(&format!("\t'{exe_s}'\n"), || {
        panic!("detect must not be called when configured is non-empty")
    })
    .expect("single-quoted");
    assert_eq!(got, exe_s);
    let got = resolve_launch_target_with(&format!("  {exe_s}\r\n"), || {
        panic!("detect must not be called when configured is non-empty")
    })
    .expect("whitespace trimmed");
    assert_eq!(got, exe_s);

    // Nonexistent configured path → clear Chinese Err, detection not used.
    let missing = sb.root.join("missing-game.exe");
    let missing_s = missing.to_string_lossy().to_string();
    let e = sb.svc().resolve_game_launch_target(&missing_s).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(e.message.contains("启动文件不存在："), "{}", e.message);
    assert!(e.message.contains(&missing_s), "{}", e.message);
    let e = resolve_launch_target_with(&format!("\"{missing_s}\""), || {
        panic!("detect must not be called when configured is non-empty")
    })
    .unwrap_err();
    assert!(e.message.contains("启动文件不存在："), "{}", e.message);
    assert!(e.message.contains(&missing_s), "{}", e.message);

    // A directory is not a launch file.
    let dir_s = sb.root.to_string_lossy().to_string();
    let e = sb.svc().resolve_game_launch_target(&dir_s).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(e.message.contains("启动文件不存在："), "{}", e.message);
}

#[test]
fn launch_target_empty_uses_detection_and_reports_when_none() {
    let sb = Sandbox::new("launch-empty");
    let detected = sb
        .root
        .join("detected game")
        .join("start_protected_game.exe");
    fs::create_dir_all(detected.parent().unwrap()).unwrap();
    fs::write(&detected, b"MZ fake detected").unwrap();
    let detected_s = detected.to_string_lossy().to_string();

    // Empty / whitespace / empty-quote configured → detection result is used.
    for blank in ["", "   ", "\t\n", "\"\"", "  ''  "] {
        let got = resolve_launch_target_with(blank, || Some(detected.clone()))
            .unwrap_or_else(|e| panic!("blank input {blank:?}: {}", e.message));
        assert_eq!(got, detected_s, "blank input {blank:?}");
    }

    // Detection finds nothing → exact Chinese error.
    for blank in ["", "   ", "\"\""] {
        let e = resolve_launch_target_with(blank, || None).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert_eq!(
            e.message,
            "未设置启动路径，也未检测到 Steam 版法环，请先选择启动文件"
        );
    }

    // A detected path that is not an existing file is still rejected.
    let ghost = sb.root.join("ghost.exe");
    let e = resolve_launch_target_with("", || Some(ghost.clone())).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(e.message.contains("启动文件不存在："), "{}", e.message);
    assert!(
        e.message.contains(&ghost.to_string_lossy().to_string()),
        "{}",
        e.message
    );
    let e = resolve_launch_target_with("   ", || Some(sb.root.clone())).unwrap_err();
    assert!(e.message.contains("启动文件不存在："), "{}", e.message);

    // The public method with empty configured must never panic: it either
    // returns an existing detected file or the explicit "not configured / not
    // detected" error — never depends on this machine's Steam state for a pass.
    match sb.svc().resolve_game_launch_target("   ") {
        Ok(path) => assert!(Path::new(&path).is_file(), "detected path is a file: {path}"),
        Err(e) => assert!(
            e.message.contains("未设置启动路径，也未检测到 Steam 版法环")
                || e.message.contains("启动文件不存在："),
            "{}",
            e.message
        ),
    }
}

#[test]
fn per_profile_launch_paths_isolate_mod_and_vanilla_and_persist() {
    let mut sb = Sandbox::new("per-profile-launch");
    let vanilla = ProfileKey::new(SID, "ER0000.sl2");
    let coop = ProfileKey::new(SID, "ER0000.co2");
    let coop_upper = ProfileKey::new(SID, "ER0000.CO2");

    // Vanilla falls back to global game_launch_path (empty -> auto-detect).
    let initial = sb.svc().settings().unwrap();
    assert_eq!(
        initial
            .resolved_configured_launch_path(Some((&vanilla.steam_id, &vanilla.filename)))
            .unwrap(),
        ""
    );
    // Mod save (.co2) without binding must NEVER fall back to vanilla.
    let err = initial
        .resolved_configured_launch_path(Some((&coop.steam_id, &coop.filename)))
        .unwrap_err();
    assert!(err.contains("Mod 存档"), "unexpected error: {err}");

    // Bind separate launchers with quotes/whitespace normalization.
    let saved = sb
        .svc()
        .set_profile_launch_path(&coop, "  \"D:\\Coop\\ersc_launcher.exe\"  ")
        .unwrap();
    assert_eq!(
        saved.launch_path_for_profile(&coop_upper.steam_id, &coop_upper.filename),
        Some(r"D:\Coop\ersc_launcher.exe")
    );
    assert_eq!(
        saved
            .resolved_configured_launch_path(Some((&coop_upper.steam_id, &coop_upper.filename)))
            .unwrap(),
        r"D:\Coop\ersc_launcher.exe"
    );
    assert_eq!(
        saved
            .resolved_configured_launch_path(Some((&vanilla.steam_id, &vanilla.filename)))
            .unwrap(),
        ""
    );

    // Bind vanilla explicitly, verify independence and persistence across reopen.
    let saved = sb
        .svc()
        .set_profile_launch_path(&vanilla, r"C:\Steam\EldenRing\Game\start_protected_game.exe")
        .unwrap();
    assert_eq!(
        saved.display_launch_path_for_profile(&vanilla.steam_id, &vanilla.filename),
        Some(r"C:\Steam\EldenRing\Game\start_protected_game.exe")
    );
    assert_eq!(
        saved.display_launch_path_for_profile(&coop.steam_id, &coop.filename),
        Some(r"D:\Coop\ersc_launcher.exe")
    );

    // Reopen service from disk.
    sb.svc.take();
    let reopened = AppService::open_with_clock(
        ServiceConfig::sandbox(&sb.vault_dir, &sb.save_root),
        Arc::new(sb.clock.clone()),
    )
    .expect("reopen service");
    let persisted = reopened.settings().unwrap();
    assert_eq!(
        persisted
            .resolved_configured_launch_path(Some((&vanilla.steam_id, &vanilla.filename)))
            .unwrap(),
        r"C:\Steam\EldenRing\Game\start_protected_game.exe"
    );
    assert_eq!(
        persisted
            .resolved_configured_launch_path(Some((&coop.steam_id, &coop.filename)))
            .unwrap(),
        r"D:\Coop\ersc_launcher.exe"
    );

    // Clearing vanilla also clears legacy global path; Mod stays bound.
    let mut legacy = persisted.clone();
    legacy.game_launch_path = r"C:\Old\eldenring.exe".to_string();
    reopened.apply_settings(&legacy, false).unwrap();
    let cleared_vanilla = reopened.set_profile_launch_path(&vanilla, "   ").unwrap();
    assert_eq!(cleared_vanilla.game_launch_path, "");
    assert_eq!(
        cleared_vanilla.launch_path_for_profile(&coop.steam_id, &coop.filename),
        Some(r"D:\Coop\ersc_launcher.exe")
    );

    // Clearing .co2 returns it to unbound Mod error state.
    let cleared_coop = reopened.set_profile_launch_path(&coop, "").unwrap();
    assert!(cleared_coop
        .resolved_configured_launch_path(Some((&coop.steam_id, &coop.filename)))
        .is_err());
}

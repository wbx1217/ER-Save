//! Batch 5 headless controller tests (`gracevault_app::model`): settings game
//! launch path draft/dirty/save, the US-55 journal state machine, US-56 export
//! state (overwrite confirmation / success / failure), US-57 save-location
//! feedback and US-58 launch gating/results.
//!
//! Pure Rust, no GPUI window, no native dialogs, no ShellExecute, no registry,
//! no real vault/save root: every test builds an isolated sandbox under
//! `<crate>/target/test-tmp/b5-model-<tag>-<pid>-<n>` with `FakeClock` and
//! `ServiceConfig::sandbox`. External effects are injected as plain `Result`s
//! so nothing touches the real OS.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gracevault_app::model::*;
use gracevault_core::clock::FakeClock;
use gracevault_core::elden::{
    CharacterEquipment, CharacterSlotInfo, CharacterStats, EquipmentSlot,
};
use gracevault_core::service::{ExportOutcome, SaveLocation, SnapshotDetails};
use gracevault_core::storage::{SaveMetadata, Vault};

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

/// A save >= 1_000_000 bytes so `elden::discover_profiles_in` recognizes it as
/// an on-disk profile.
fn big_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 1_000_256];
    out[..4].copy_from_slice(b"GVT1");
    out[4..8].copy_from_slice(&seed.to_le_bytes());
    let tail = small_save(seed ^ 0xA5A5_5A5A);
    out[8..8 + 512].copy_from_slice(&tail[..512]);
    out
}

struct Harness {
    root: PathBuf,
    vault_dir: PathBuf,
    save_root: PathBuf,
    clock: FakeClock,
    config: ServiceConfig,
    model: Option<AppModel>,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("b5-model-{tag}-{}-{n}", std::process::id()));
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
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            config,
            model: None,
        }
    }

    fn with_profile(tag: &str) -> Self {
        let mut h = Self::new(tag);
        h.write_big();
        h.open();
        h
    }

    #[allow(dead_code)]
    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    fn open(&mut self) -> &mut AppModel {
        if self.model.is_none() {
            let m = AppModel::open(self.config.clone(), Arc::new(self.clock.clone()))
                .expect("AppModel::open");
            self.model = Some(m);
        }
        self.model.as_mut().unwrap()
    }

    fn m(&self) -> &AppModel {
        self.model.as_ref().expect("model is open")
    }

    fn mm(&mut self) -> &mut AppModel {
        self.model.as_mut().expect("model is open")
    }

    fn save_path(&self) -> PathBuf {
        self.save_root.join(SID).join(FILE)
    }

    fn write_big(&self) {
        let path = self.save_path();
        fs::create_dir_all(path.parent().unwrap()).expect("create save parent");
        fs::write(&path, big_save(1)).expect("write save");
    }

    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let v = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&v);
        drop(v);
        out
    }

    fn seed_snapshot(&self, title: &str, seed: u32) -> SnapshotRecord {
        let bytes = small_save(seed);
        self.with_vault(|v| {
            v.create_snapshot(
                SID,
                FILE,
                title,
                "manual",
                false,
                &bytes,
                &SaveMetadata::default(),
                None,
                false,
            )
            .expect("seed create_snapshot")
            .expect("seed snapshot created")
        })
    }

    fn soft_delete(&self, id: i64) {
        self.with_vault(|v| v.soft_delete_snapshot(id).expect("seed soft delete"));
    }

    fn refresh(&mut self) {
        self.mm().refresh();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.model.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// Fixtures (pure data — no real save parsing / no OS)
// ---------------------------------------------------------------------------

fn char_fixture(slot: usize, name: &str, level: u32, playtime: u32) -> CharacterSlotInfo {
    CharacterSlotInfo {
        slot_index: slot,
        name: name.to_string(),
        level,
        playtime_secs: playtime,
        death_count: Some(12),
        runes: Some(3456),
        runes_memory: 7890,
        stats: Some(CharacterStats {
            vigor: 40,
            mind: 20,
            endurance: 30,
            strength: 25,
            dexterity: 22,
            intelligence: 18,
            faith: 16,
            arcane: 10,
        }),
        equipment: CharacterEquipment {
            weapons: vec![EquipmentSlot {
                slot: "右手 1".to_string(),
                name: "名刀月隐 +10".to_string(),
            }],
            armor: vec![EquipmentSlot {
                slot: "头".to_string(),
                name: "双贤辉石头罩".to_string(),
            }],
            talismans: vec!["亚历山大的碎片".to_string()],
        },
        map_id: "m60_42_36_00".to_string(),
        location_name: "宁姆格福".to_string(),
        location_aliases: String::new(),
    }
}

fn details_fixture(
    snapshot_id: i64,
    filename: &str,
    characters: Vec<CharacterSlotInfo>,
    deleted_slot_count: usize,
) -> SnapshotDetails {
    SnapshotDetails {
        snapshot_id,
        filename: filename.to_string(),
        raw_size: 2_000_000,
        stored_size: 500_000,
        raw_hash: "ab".repeat(32),
        characters,
        deleted_slot_count,
    }
}

// ===========================================================================
// Settings: game launch path draft / dirty / save (US-58 + full settings)
// ===========================================================================

#[test]
fn game_path_normalization_trims_and_strips_one_quote_pair() {
    assert_eq!(normalize_game_launch_path("  C:\\Games\\eldenring.exe  "), "C:\\Games\\eldenring.exe");
    assert_eq!(
        normalize_game_launch_path("  \"D:\\ModEngine2\\launchmod_eldenring.bat\" "),
        "D:\\ModEngine2\\launchmod_eldenring.bat"
    );
    assert_eq!(
        normalize_game_launch_path("'C:\\Program Files\\Game\\start.bat'"),
        "C:\\Program Files\\Game\\start.bat"
    );
    assert_eq!(normalize_game_launch_path("\"  C:\\a b\\x.exe  \""), "C:\\a b\\x.exe");
    assert_eq!(normalize_game_launch_path("   "), "");
    assert_eq!(normalize_game_launch_path(""), "");
    // Mismatched / non-surrounding quotes are kept verbatim (except trim).
    assert_eq!(normalize_game_launch_path("\"C:\\a.exe'"), "\"C:\\a.exe'");
    assert_eq!(normalize_game_launch_path("C:\\a\"b.exe"), "C:\\a\"b.exe");
    assert_eq!(normalize_game_launch_path("D:\\游戏\\启动.bat"), "D:\\游戏\\启动.bat");
}

#[test]
fn settings_game_path_initial_dirty_capture_lock_and_save() {
    let mut h = Harness::with_profile("settings-game-path");
    assert!(h.mm().open_settings());
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert_eq!(m.initial_game_launch_path, "");
        assert_eq!(m.draft.game_launch_path, "");
        assert!(!m.is_dirty());
        assert!(m.dirty_fields().is_empty());
    }

    // Quoted + padded input: normalized into the draft, only the game path is dirty.
    assert!(h
        .mm()
        .set_game_launch_path_draft("  \"D:\\ModEngine2\\launchmod_eldenring.bat\"  ".to_string()));
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert_eq!(m.draft.game_launch_path, "D:\\ModEngine2\\launchmod_eldenring.bat");
        assert!(m.is_dirty());
        assert_eq!(m.dirty_fields(), vec![SettingsField::GameLaunchPath]);
        assert_eq!(SettingsField::GameLaunchPath.label(), "游戏启动路径");
        // No other draft field changed.
        assert_eq!(m.draft.close_behavior, "ask");
        assert_eq!(m.draft.hotkey_save, "F8");
    }

    // Empty is allowed and dirty when the initial value was non-empty.
    assert!(h.mm().set_game_launch_path_draft("   ".to_string()));
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert_eq!(m.draft.game_launch_path, "");
        assert!(!m.is_dirty(), "empty equals the initial empty value");
        assert!(m.dirty_fields().is_empty());
    }
    assert!(h
        .mm()
        .set_game_launch_path_draft("'C:\\Program Files\\Elden Ring\\Game\\eldenring.exe'".to_string()));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().draft.game_launch_path,
        "C:\\Program Files\\Elden Ring\\Game\\eldenring.exe"
    );

    // While a hotkey row is capturing, the draft (including the game path) is locked.
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Save));
    assert!(!h.mm().set_game_launch_path_draft("D:\\blocked.exe".to_string()));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().draft.game_launch_path,
        "C:\\Program Files\\Elden Ring\\Game\\eldenring.exe"
    );
    assert!(h.mm().cancel_hotkey_capture());

    // Save persists the game path through the normal atomic settings flow.
    let outcome = h.mm().save_settings();
    assert!(outcome.is_saved(), "save_settings should commit: {outcome:?}");
    assert!(h.m().state.settings_modal.is_none());
    assert_eq!(
        h.m().state.settings.game_launch_path,
        "C:\\Program Files\\Elden Ring\\Game\\eldenring.exe"
    );
    assert_eq!(
        h.m().service().settings().unwrap().game_launch_path,
        "C:\\Program Files\\Elden Ring\\Game\\eldenring.exe"
    );

    // Reopening snapshots the saved value as initial; emptying it dirties only GameLaunchPath.
    assert!(h.mm().open_settings());
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert_eq!(
            m.initial_game_launch_path,
            "C:\\Program Files\\Elden Ring\\Game\\eldenring.exe"
        );
        assert_eq!(m.draft.game_launch_path, m.initial_game_launch_path);
        assert!(!m.is_dirty());
    }
    assert!(h.mm().set_game_launch_path_draft(String::new()));
    let m = h.m().state.settings_modal.as_ref().expect("modal");
    assert!(m.is_dirty());
    assert_eq!(m.dirty_fields(), vec![SettingsField::GameLaunchPath]);
    let outcome = h.mm().save_settings();
    assert!(outcome.is_saved(), "saving an empty path should commit: {outcome:?}");
    assert_eq!(h.m().service().settings().unwrap().game_launch_path, "");
}

// ===========================================================================
// US-55 journal
// ===========================================================================

#[test]
fn journal_without_snapshots_shows_info_and_does_not_open() {
    let mut h = Harness::with_profile("journal-empty-profile");
    assert!(h.mm().open_journal().is_none());
    assert!(h.m().state.journal.is_none());
    let toast = h.m().state.toast.as_ref().expect("info toast");
    assert_eq!(toast.text, "暂无可查看的存档，请先保存或还原一次");
    assert_eq!(toast.tone, ToastTone::Info);
    assert!(!h.m().has_blocking_dialog_for_global_action());
}

#[test]
fn journal_opens_loading_then_finish_sorts_by_playtime_and_selects_longest() {
    let mut h = Harness::with_profile("journal-findings");
    let older = h.seed_snapshot("旧快照", 11);
    let newer = h.seed_snapshot("新快照", 22);
    h.mm().reload();
    assert_eq!(h.m().state.selected_id(), Some(newer.id));

    let job = h.mm().open_journal().expect("journal job");
    assert_eq!(job.snapshot_id, newer.id);
    {
        let j = h.m().state.journal.as_ref().expect("journal modal");
        assert!(j.loading);
        assert!(j.details.is_none());
        assert!(j.error.is_none());
        assert_eq!(j.snapshot_id, newer.id);
        assert_eq!(j.filename, FILE);
        assert_eq!(j.snapshot_created_at, newer.created_at);
        assert_eq!(j.selected_character, 0);
        assert_eq!(j.token, job.token);
    }
    assert!(h.m().has_blocking_dialog_for_global_action());
    // Opening again while the modal is up is a no-op.
    assert!(h.mm().open_journal().is_none());

    let chars = vec![
        char_fixture(2, "乙", 80, 100),
        char_fixture(3, "丙", 90, 500),
        char_fixture(1, "甲", 70, 500),
        char_fixture(4, "丁", 150, 900),
    ];
    let details = details_fixture(newer.id, FILE, chars, 3);
    let finish = h.mm().finish_journal(&job, Ok(details));
    assert_eq!(finish, JournalFinish::Loaded);
    {
        let j = h.m().state.journal.as_ref().expect("journal modal");
        assert!(!j.loading);
        assert!(j.error.is_none());
        let d = j.details.as_ref().expect("details");
        let names: Vec<&str> = d.characters.iter().map(|c| c.name.as_str()).collect();
        // Playtime DESC, tie -> smaller slot index first.
        assert_eq!(names, vec!["丁", "甲", "丙", "乙"]);
        assert_eq!(d.characters[0].slot_index, 4);
        assert_eq!(d.characters[1].slot_index, 1);
        assert_eq!(d.characters[2].slot_index, 3);
        assert_eq!(j.selected_character, 0, "default = longest playtime");
        assert_eq!(d.deleted_slot_count, 3);
        assert_eq!(d.raw_hash, "ab".repeat(32));
    }
    assert_eq!(h.m().journal_selected_character().map(|c| c.name.as_str()), Some("丁"));

    // Switch rail; out-of-range indices are ignored.
    assert!(h.mm().journal_select_character(1));
    assert_eq!(h.m().state.journal.as_ref().unwrap().selected_character, 1);
    assert_eq!(h.m().journal_selected_character().map(|c| c.name.as_str()), Some("甲"));
    assert!(!h.mm().journal_select_character(4));
    assert!(!h.mm().journal_select_character(usize::MAX));
    assert_eq!(h.m().state.journal.as_ref().unwrap().selected_character, 1);
    // Selecting the current index is accepted and keeps it selected.
    assert!(h.mm().journal_select_character(1));

    // Closing clears the modal; a late result for the old token is ignored.
    assert!(h.mm().close_journal());
    assert!(h.m().state.journal.is_none());
    assert!(!h.mm().close_journal());
    let late = details_fixture(newer.id, FILE, vec![char_fixture(1, "迟", 1, 1)], 0);
    assert_eq!(h.mm().finish_journal(&job, Ok(late)), JournalFinish::Ignored);
    assert!(h.m().state.journal.is_none());
    assert!(!h.m().has_blocking_dialog_for_global_action());
    let _ = older;
}

#[test]
fn journal_selected_deleted_falls_back_to_newest_visible_and_blocks_stacking() {
    let mut h = Harness::with_profile("journal-fallback");
    let older = h.seed_snapshot("旧快照", 31);
    let newer = h.seed_snapshot("新快照", 32);
    h.mm().reload();

    // Selected snapshot = older -> journal targets older.
    assert!(h.mm().select(older.id));
    let job = h.mm().open_journal().expect("journal job");
    assert_eq!(job.snapshot_id, older.id);
    // Stacking / global actions are blocked while the journal is open.
    assert!(h.m().has_blocking_dialog_for_global_action());
    assert!(h.m().f9_confirm_blocked());
    assert!(!h.mm().open_settings());
    assert!(!h.mm().open_shortcut_help());
    assert!(!h.mm().open_close_confirm());
    assert!(h.mm().begin_restore_confirm_for_latest().is_none());
    assert!(h.mm().begin_export_select().is_none(), "export must not start behind the journal");
    // Export candidate itself is still readable (pure lookup), but the flow is gated.
    assert!(h.m().export_candidate().is_some());
    assert!(h.mm().close_journal());

    // Delete the older snapshot, select it from the recycle bin: journal falls
    // back to the newest non-deleted visible snapshot.
    h.soft_delete(older.id);
    h.refresh();
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert!(h.mm().select(older.id), "deleted row selectable in recycle bin");
    assert!(h.m().is_deleted(older.id));
    let job = h.mm().open_journal().expect("journal job fallback");
    assert_eq!(job.snapshot_id, newer.id, "deleted selection falls back to newest visible");
    {
        let j = h.m().state.journal.as_ref().expect("journal modal");
        assert_eq!(j.snapshot_id, newer.id);
        assert!(j.loading);
        assert_ne!(j.snapshot_id, older.id);
    }
    assert!(h.mm().close_journal());
}

#[test]
fn journal_failure_then_retry_and_empty_details() {
    let mut h = Harness::with_profile("journal-error");
    let snap = h.seed_snapshot("快照", 41);
    h.mm().reload();
    let job = h.mm().open_journal().expect("journal job");
    assert_eq!(job.snapshot_id, snap.id);

    let finish = h
        .mm()
        .finish_journal(&job, Err(ServiceError::new(ErrorKind::SnapshotCorrupt, "解析卷宗失败")));
    assert_eq!(finish, JournalFinish::Failed);
    {
        let j = h.m().state.journal.as_ref().expect("journal still open");
        assert!(!j.loading);
        assert!(j.details.is_none());
        let err = j.error.as_ref().expect("error text");
        assert!(err.contains("解析卷宗失败"), "error: {err}");
        assert!(err.contains("无法读取角色详情"));
    }
    // Still modal / blocking while the error page is shown; retry is available.
    assert!(h.m().has_blocking_dialog_for_global_action());
    let retry = h.mm().journal_retry().expect("retry job");
    assert_ne!(retry.token, job.token);
    assert_eq!(retry.snapshot_id, snap.id);
    {
        let j = h.m().state.journal.as_ref().expect("journal modal");
        assert!(j.loading);
        assert!(j.error.is_none());
        assert!(j.details.is_none());
    }
    // A late result from the failed attempt's token is ignored.
    assert_eq!(
        h.mm().finish_journal(
            &job,
            Ok(details_fixture(snap.id, FILE, vec![char_fixture(1, "迟", 1, 1)], 0))
        ),
        JournalFinish::Ignored
    );
    // Retry succeeds with zero parseable characters -> empty state.
    let finish = h.mm().finish_journal(
        &retry,
        Ok(details_fixture(snap.id, FILE, Vec::new(), 2)),
    );
    assert_eq!(finish, JournalFinish::Empty);
    {
        let j = h.m().state.journal.as_ref().expect("journal modal");
        assert!(!j.loading);
        assert!(j.error.is_none());
        let d = j.details.as_ref().expect("details present");
        assert!(d.characters.is_empty());
        assert_eq!(d.deleted_slot_count, 2);
        assert_eq!(j.selected_character, 0);
    }
    assert!(!h.mm().journal_select_character(0));
    // Empty details are not retryable; only errors show 重试.
    assert!(h.mm().journal_retry().is_none());
    assert!(h.mm().close_journal());
}

// ===========================================================================
// US-56 export
// ===========================================================================

#[test]
fn export_same_name_confirm_cancel_then_overwrite_success() {
    let mut h = Harness::with_profile("export-confirm");
    let snap = h.seed_snapshot("导出测试", 51);
    h.mm().reload();
    assert_eq!(h.m().state.selected_id(), Some(snap.id));

    let pick = h.mm().begin_export_select().expect("export pick");
    assert_eq!(pick.snapshot_id, snap.id);
    assert_eq!(pick.raw_hash, snap.raw_hash);
    assert!(h.m().state.export_selecting);
    assert!(h.m().has_blocking_dialog_for_global_action());

    let dest = h.root.join("exports");
    let target = dest.join(FILE);

    // Target exists -> NeedsConfirm, no job started yet.
    let start = h.mm().begin_export_target(&pick, dest.clone(), target.clone(), true);
    assert_eq!(start, ExportStart::NeedsConfirm);
    assert!(!h.m().state.export_selecting);
    let confirm = h.m().state.export_confirm.clone().expect("confirm modal");
    assert_eq!(confirm.snapshot_id, snap.id);
    assert_eq!(confirm.filename, FILE);
    assert_eq!(confirm.dest, dest);
    assert_eq!(confirm.path, target);
    assert!(h.m().has_blocking_dialog_for_global_action());
    // The confirm is an overlay: other flows cannot start behind it.
    assert!(h.mm().open_journal().is_none());
    assert!(!h.mm().open_settings());
    assert!(h.mm().begin_export_select().is_none());

    // Cancel: no job, no state, explicit "已取消导出" from the app is not needed here.
    assert!(h.mm().cancel_export_confirm());
    assert!(h.m().state.export_confirm.is_none());
    assert!(h.m().state.export_busy.is_none());
    assert!(!h.m().has_blocking_dialog_for_global_action());
    assert!(!h.mm().cancel_export_confirm());

    // Again, this time confirm overwrite -> job with overwrite = true.
    let pick = h.mm().begin_export_select().expect("export pick again");
    assert_eq!(
        h.mm().begin_export_target(&pick, dest.clone(), target.clone(), true),
        ExportStart::NeedsConfirm
    );
    let job = h.mm().confirm_export_overwrite().expect("overwrite job");
    assert!(job.overwrite);
    assert_eq!(job.snapshot_id, snap.id);
    assert_eq!(job.dest, dest);
    assert_eq!(job.target_path, target);
    assert!(h.m().state.export_confirm.is_none());
    assert!(h.m().state.export_busy.is_some());
    assert!(h.m().has_blocking_dialog_for_global_action());
    // Second confirm does nothing; concurrent export picks are rejected.
    assert!(h.mm().confirm_export_overwrite().is_none());
    assert!(h.mm().begin_export_select().is_none());

    // Finish with a fake core outcome.
    let outcome = ExportOutcome {
        path: target.clone(),
        filename: FILE.to_string(),
        raw_hash: snap.raw_hash.clone(),
        overwritten: true,
    };
    let finish = h.mm().finish_export(&job, Ok(outcome));
    assert_eq!(
        finish,
        ExportFinish::Success {
            path: target.clone(),
            filename: FILE.to_string(),
            overwritten: true,
        }
    );
    assert!(h.m().state.export_busy.is_none());
    assert_eq!(h.m().state.last_export_dir, Some(dest.clone()));
    let last = h.m().state.last_export.as_ref().expect("last export");
    assert_eq!(last.path, target);
    assert!(last.overwritten);
    let toast = h.m().state.toast.as_ref().expect("success toast");
    assert!(toast.text.starts_with("导出成功："), "toast: {}", toast.text);
    assert!(toast.text.contains(&target.display().to_string()));
    assert_eq!(toast.tone, ToastTone::Success);
    assert!(!h.m().has_blocking_dialog_for_global_action());
    // Stale finish is ignored.
    let stale = ExportOutcome {
        path: target.clone(),
        filename: FILE.to_string(),
        raw_hash: snap.raw_hash.clone(),
        overwritten: true,
    };
    assert_eq!(h.mm().finish_export(&job, Ok(stale)), ExportFinish::Ignored);
}

#[test]
fn export_without_existing_target_starts_and_failure_keeps_detail() {
    let mut h = Harness::with_profile("export-fail");
    let snap = h.seed_snapshot("导出失败测试", 61);
    h.mm().reload();
    let pick = h.mm().begin_export_select().expect("export pick");
    let dest = h.root.join("exports2");
    let target = dest.join(FILE);

    let start = h.mm().begin_export_target(&pick, dest.clone(), target.clone(), false);
    let job = match start {
        ExportStart::Started(job) => job,
        other => panic!("expected Started, got {other:?}"),
    };
    assert!(!job.overwrite, "existing target absent -> overwrite=false");
    assert!(h.m().state.export_busy.is_some());

    // A stale job token cannot finish the current job.
    let mut wrong = job.clone();
    wrong.token = job.token.wrapping_add(999);
    assert_eq!(h.mm().finish_export(&wrong, Err(ServiceError::new(ErrorKind::Io, "x"))), ExportFinish::Ignored);
    assert!(h.m().state.export_busy.is_some());

    let finish = h
        .mm()
        .finish_export(&job, Err(ServiceError::new(ErrorKind::Io, "磁盘已满")));
    assert_eq!(finish, ExportFinish::Failed("磁盘已满".to_string()));
    assert!(h.m().state.export_busy.is_none());
    assert!(h.m().state.last_export_dir.is_none(), "failure never remembers a dir");
    assert!(h.m().state.last_export.is_none());
    assert_eq!(h.m().state.last_error.as_deref(), Some("磁盘已满"));
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert!(toast.text.contains("导出失败：磁盘已满"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);
    // Detail selection is preserved; the same snapshot can be retried.
    assert_eq!(h.m().state.selected_id(), Some(snap.id));
    assert!(!h.m().has_blocking_dialog_for_global_action());
    assert!(h.m().export_candidate().is_some());
    let _ = target;
}

#[test]
fn export_deleted_snapshot_is_not_offered_and_export_gate_reports_busy() {
    let mut h = Harness::with_profile("export-deleted");
    let snap = h.seed_snapshot("将删除", 71);
    let kept = h.seed_snapshot("保留", 72);
    h.mm().reload();
    h.soft_delete(snap.id);
    h.refresh();
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert!(h.mm().select(snap.id));
    assert!(h.m().is_deleted(snap.id));
    assert!(h.m().export_candidate().is_none(), "deleted snapshots are not exportable");
    assert!(h.mm().begin_export_select().is_none());
    assert!(h.m().state.export_busy.is_none());
    assert!(!h.m().state.export_selecting);
    let toast = h.m().state.toast.as_ref().expect("deleted export notice");
    assert!(toast.text.contains("已删除的存档不能导出"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Info);

    // Busy write gate: a non-idle `busy` rejects export before any picker opens.
    h.mm().set_view(ViewKind::All);
    let first_id = h.m().state.output.items[0].id();
    let _ = kept;
    assert!(h.mm().select(first_id));
    h.mm().state.busy = Busy::Saving;
    assert!(h.mm().begin_export_select().is_none());
    assert!(!h.m().state.export_selecting);
    let toast = h.m().state.toast.as_ref().expect("busy notice");
    assert!(toast.text.contains("请稍候再导出"), "toast: {}", toast.text);
    h.mm().state.busy = Busy::Idle;
    assert!(h.mm().begin_export_select().is_some());
}

#[test]
fn export_target_unavailable_when_snapshot_deleted_after_pick() {
    let mut h = Harness::with_profile("export-race");
    let snap = h.seed_snapshot("竞态", 81);
    h.mm().reload();
    let pick = h.mm().begin_export_select().expect("pick");
    h.soft_delete(snap.id);
    h.refresh();
    let dest = h.root.join("exports3");
    let target = dest.join(FILE);
    let start = h.mm().begin_export_target(&pick, dest, target, false);
    assert_eq!(start, ExportStart::Unavailable);
    assert!(h.m().state.export_busy.is_none());
    assert!(!h.m().state.export_selecting);
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert!(toast.text.contains("存档已不可导出"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);
}

// ===========================================================================
// US-57 save location feedback
// ===========================================================================

#[test]
fn save_location_feedback_opened_fallback_and_failed() {
    let mut h = Harness::with_profile("location-feedback");
    let loc = SaveLocation {
        path: PathBuf::from(r"C:\Users\player\AppData\Roaming\EldenRing\76561198330954970"),
        fallback: false,
        note: None,
    };
    let finish = h.mm().finish_open_save_location(&loc, Ok(()));
    assert_eq!(finish, SaveLocationFinish::Opened);
    let toast = h.m().state.toast.as_ref().expect("toast");
    assert_eq!(toast.text, "已打开存档位置");
    assert_eq!(toast.tone, ToastTone::Info);

    // Fallback opens the parent and surfaces the core note in an Info toast.
    let fallback = SaveLocation {
        path: PathBuf::from(r"C:\Users\player\AppData\Roaming\EldenRing"),
        fallback: true,
        note: Some("原存档目录不存在，已打开上层目录".to_string()),
    };
    let finish = h.mm().finish_open_save_location(&fallback, Ok(()));
    assert_eq!(finish, SaveLocationFinish::OpenedFallback);
    let toast = h.m().state.toast.as_ref().expect("toast");
    assert!(toast.text.contains("原存档目录不存在，已打开上层目录"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Info);

    // Explorer failure -> Error toast + last_error.
    let finish = h
        .mm()
        .finish_open_save_location(&loc, Err("Explorer 无法启动".to_string()));
    assert_eq!(finish, SaveLocationFinish::Failed);
    let toast = h.m().state.toast.as_ref().expect("toast");
    assert!(toast.text.contains("无法打开存档位置：Explorer 无法启动"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);
    assert_eq!(
        h.m().state.last_error.as_deref(),
        Some("无法打开存档位置：Explorer 无法启动")
    );
}

// ===========================================================================
// US-58 start game
// ===========================================================================

#[test]
fn start_game_gates_running_and_launch_in_progress() {
    let mut h = Harness::with_profile("launch-gate");
    // Game already running -> error, no launch armed, never asks the resolver.
    assert!(h.mm().set_game_running(true));
    let plan = h.mm().begin_game_launch_with(|_| panic!("resolver must not run while game is running"));
    assert!(plan.is_none());
    assert!(!h.m().state.launch.launching);
    assert_eq!(h.m().state.launch.error.as_deref(), Some("游戏已在运行中"));
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert_eq!(toast.text, "游戏已在运行中");
    assert_eq!(toast.tone, ToastTone::Error);
    assert!(h.mm().set_game_running(false));

    // Normal launch: plan carries configured path/target/readonly; double start ignored.
    let plan = h
        .mm()
        .begin_game_launch_with(|configured| {
            assert_eq!(configured, "");
            Ok(r"C:\FakeGame\eldenring.exe".to_string())
        })
        .expect("launch plan");
    assert_eq!(plan.configured_path, "");
    assert_eq!(plan.target, r"C:\FakeGame\eldenring.exe");
    assert!(!plan.readonly);
    assert!(h.m().state.launch.launching);
    assert!(h.m().state.launch.error.is_none());
    assert!(h.mm().begin_game_launch_with(|_| panic!("must ignore while launching")).is_none());

    // A stale plan cannot complete a newer launch (token mismatch after finish).
    let finish = h.mm().finish_game_launch(&plan, Ok(()));
    assert_eq!(
        finish,
        GameLaunchFinish::Launched {
            target: r"C:\FakeGame\eldenring.exe".to_string(),
            readonly: false,
        }
    );
    assert!(!h.m().state.launch.launching);
    assert!(h.m().state.launch.error.is_none());
    assert_eq!(
        h.mm().finish_game_launch(&plan, Ok(())),
        GameLaunchFinish::Ignored,
        "already completed plan is ignored"
    );
}

#[test]
fn start_game_readonly_flag_resolve_failure_and_execute_failure() {
    let mut h = Harness::with_profile("launch-results");
    h.mm().state.active_profile.as_mut().unwrap().is_readonly = true;

    let plan = h
        .mm()
        .begin_game_launch_with(|_| Ok(r"D:\ModEngine2\launchmod_eldenring.bat".to_string()))
        .expect("plan");
    assert!(plan.readonly, "readonly comes from the active profile");
    let finish = h.mm().finish_game_launch(&plan, Ok(()));
    assert_eq!(
        finish,
        GameLaunchFinish::Launched {
            target: r"D:\ModEngine2\launchmod_eldenring.bat".to_string(),
            readonly: true,
        }
    );

    // Resolver failure (invalid / missing path): error toast, window stays visible.
    let plan = h.mm().begin_game_launch_with(|_| {
        Err(ServiceError::new(
            ErrorKind::NotFound,
            "未找到游戏启动文件，请检查路径或在设置中重新浏览",
        ))
    });
    assert!(plan.is_none());
    assert!(!h.m().state.launch.launching);
    assert!(h.m().state.launch.error.as_deref().unwrap().contains("未找到游戏启动文件"));
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert!(toast.text.contains("未找到游戏启动文件"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);

    // ShellExecute failure: Failed + error toast, not Launched (so the app does not hide).
    let plan = h
        .mm()
        .begin_game_launch_with(|_| Ok(r"C:\FakeGame\eldenring.exe".to_string()))
        .expect("plan");
    let finish = h
        .mm()
        .finish_game_launch(&plan, Err("ShellExecute 返回错误码 2".to_string()));
    assert_eq!(
        finish,
        GameLaunchFinish::Failed("ShellExecute 返回错误码 2".to_string())
    );
    assert!(!h.m().state.launch.launching);
    assert_eq!(
        h.m().state.launch.error.as_deref(),
        Some("ShellExecute 返回错误码 2")
    );
    let toast = h.m().state.toast.as_ref().expect("error toast");
    assert!(toast.text.contains("无法启动游戏：ShellExecute 返回错误码 2"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);
    // While busy, launching is rejected with an Info-level feedback path.
    h.mm().state.busy = Busy::Saving;
    assert!(h.mm().begin_game_launch_with(|_| Ok("x".into())).is_none());
    h.mm().state.busy = Busy::Idle;
}

#[test]
fn multi_profile_launch_paths_stay_isolated_in_app_model() {
    let mut h = Harness::with_profile("multi-profile-launch");
    let vanilla_key = ProfileKey::new(SID, "ER0000.sl2");
    let coop_key = ProfileKey::new(SID, "ER0000.co2");
    let coop_path = h.save_root.join(SID).join("ER0000.co2");
    fs::create_dir_all(coop_path.parent().unwrap()).unwrap();
    fs::write(&coop_path, big_save(2)).unwrap();
    assert!(h.mm().refresh());
    assert_eq!(h.m().state.profiles.len(), 2);

    // Switch to .co2 (unbound Mod save): must reject launch and flag needs_binding.
    assert!(h.mm().choose_profile(&coop_key));
    assert!(h.m().active_profile_needs_launch_binding());
    let plan = h
        .mm()
        .begin_game_launch_with(|_| panic!("unbound Mod save must not invoke resolver"));
    assert!(plan.is_none());
    let toast = h.m().state.toast.as_ref().expect("mod warning toast");
    assert!(toast.text.contains("Mod 存档"), "toast: {}", toast.text);
    assert_eq!(toast.tone, ToastTone::Error);

    // Bind launcher directly to .co2 via Profile Switcher action.
    h.mm()
        .save_profile_launch_path(&coop_key, r"D:\Coop\ersc_launcher.exe".to_string())
        .unwrap();
    assert!(!h.m().active_profile_needs_launch_binding());
    let coop_plan = h
        .mm()
        .begin_game_launch_with(|configured| {
            assert_eq!(configured, r"D:\Coop\ersc_launcher.exe");
            Ok(configured.to_string())
        })
        .expect("coop launch plan");
    h.mm().finish_game_launch(&coop_plan, Ok(()));

    // Switch back to vanilla ER0000.sl2: still independent (auto-detect "").
    assert!(h.mm().choose_profile(&vanilla_key));
    assert!(!h.m().active_profile_needs_launch_binding());
    let vanilla_plan = h
        .mm()
        .begin_game_launch_with(|configured| {
            assert_eq!(configured, "");
            Ok(r"C:\Steam\EldenRing\Game\start_protected_game.exe".to_string())
        })
        .expect("vanilla launch plan");
    assert_eq!(
        vanilla_plan.target,
        r"C:\Steam\EldenRing\Game\start_protected_game.exe"
    );
    h.mm().finish_game_launch(&vanilla_plan, Ok(()));
}

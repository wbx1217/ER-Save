//! Batch 3 headless controller tests (`gracevault_app::model`): settings v1
//! draft/validation/save/cancel/prune, profile menu + switching, read-only
//! (练 Boss) immediate real-attribute command, automatic-backup status copy +
//! worker UI helpers and the empty-state / failure copy helpers.
//!
//! Pure Rust, no GPUI window, no sleeps: every test builds an isolated sandbox
//! under `<crate>/target/test-tmp/b3-model-<tag>-<pid>-<n>` with `FakeClock`
//! and `ServiceConfig::sandbox` (read wait 0). Nothing touches a real vault,
//! save root or the registry. Sandboxes (including read-only attributes) are
//! removed on drop.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::TimeZone as _;
use gracevault_app::model::*;
use gracevault_core::clock::FakeClock;
use gracevault_core::storage::{SaveMetadata, Vault};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const FILE2: &str = "ER0001.sl2";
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

/// Deterministic pseudo-random payload (small save).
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
        let root = base_tmp().join(format!("b3-model-{tag}-{}-{n}", std::process::id()));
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

    /// Sandbox with one on-disk profile and an open model; no snapshots yet.
    fn with_profile(tag: &str) -> Self {
        let mut h = Self::new(tag);
        h.write_big(&Self::key(), 1);
        h.open();
        h
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    fn key2() -> ProfileKey {
        ProfileKey::new(SID2, FILE2)
    }

    fn open(&mut self) -> &mut AppModel {
        if self.model.is_none() {
            let m = AppModel::open(self.config.clone(), Arc::new(self.clock.clone()))
                .expect("AppModel::open");
            self.model = Some(m);
        }
        self.model.as_mut().unwrap()
    }

    fn reopen(&mut self) {
        self.model = None;
        let _ = self.open();
    }

    fn m(&self) -> &AppModel {
        self.model.as_ref().expect("model is open")
    }

    fn mm(&mut self) -> &mut AppModel {
        self.model.as_mut().expect("model is open")
    }

    fn save_path(&self, key: &ProfileKey) -> PathBuf {
        self.save_root.join(&key.steam_id).join(&key.filename)
    }

    fn write_save(&self, key: &ProfileKey, bytes: &[u8]) -> PathBuf {
        let path = self.save_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create save parent");
        }
        if let Ok(meta) = fs::metadata(&path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
        }
        fs::write(&path, bytes).expect("write save");
        path
    }

    fn write_big(&self, key: &ProfileKey, seed: u32) {
        self.write_save(key, &big_save(seed));
    }

    fn remove_save(&self, key: &ProfileKey) {
        let _ = fs::remove_file(self.save_path(key));
    }

    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let v = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&v);
        drop(v);
        out
    }

    fn seed_snapshot(
        &self,
        key: &ProfileKey,
        title: &str,
        category: &str,
        starred: bool,
        bytes: &[u8],
        thumb: Option<&[u8]>,
    ) -> SnapshotRecord {
        self.with_vault(|v| {
            v.create_snapshot(
                &key.steam_id,
                &key.filename,
                title,
                category,
                starred,
                bytes,
                &SaveMetadata::default(),
                thumb,
                false,
            )
            .expect("seed create_snapshot")
            .expect("seed snapshot created")
        })
    }

    /// Save the current on-disk save of `key` (which must be the active
    /// profile) through the model. Advances the fake clock past the manual
    /// cooldown first. Writes a >= 1 MB save so the profile stays discoverable
    /// on disk after the save (a smaller file would drop to vault-only on the
    /// post-save profile re-scan). Returns the new snapshot id (selected).
    fn model_save_on(&mut self, key: &ProfileKey, seed: u32, starred: bool) -> i64 {
        self.clock.advance_millis(1500);
        self.write_save(key, &big_save(seed));
        let job = self.mm().begin_save(starred).expect("begin_save");
        let result = self.m().service().save_current(&job.key, job.starred);
        assert!(
            self.mm().finish_save(job, result),
            "finish_save should succeed"
        );
        self.m().selected_id().expect("selected after save")
    }

    fn model_save(&mut self, seed: u32, starred: bool) -> i64 {
        self.model_save_on(&Self::key(), seed, starred)
    }

    fn toast(&self) -> &ToastState {
        self.m().state.toast.as_ref().expect("toast")
    }

    fn active_ids(&self) -> Vec<i64> {
        self.m()
            .state
            .view_inputs
            .active
            .iter()
            .map(|s| s.id)
            .collect()
    }

    fn deleted_ids(&self) -> Vec<i64> {
        self.m()
            .state
            .view_inputs
            .deleted
            .iter()
            .map(|s| s.id)
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.model.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ===========================================================================
// Settings v1 (US-44/49/50/60): draft, validation, save, cancel, prune
// ===========================================================================

#[test]
fn settings_v1_draft_dirty_discard_and_step_clamp() {
    let mut h = Harness::with_profile("settings-dirty");
    assert!(h.mm().open_settings());
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert!(m.draft.auto_backup_enabled);
        assert!(m.initial_auto_backup);
        assert_eq!(m.draft.interval_minutes, 10);
        assert_eq!(m.initial_interval_minutes, 10);
        assert_eq!(m.draft.max_keep, 30);
        assert_eq!(m.initial_max_keep, 30);
        assert!(m.initial_sound);
        assert!(!m.is_dirty());
        assert!(m.dirty_fields().is_empty());
        assert!(m.errors.is_empty());
        assert!(m.preview.is_some());
        assert!(m.confirm_prune.is_none());
        assert!(!m.confirm_discard);
    }

    // Each new editable field marks the draft dirty with its own field tag.
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.m().is_settings_dirty());
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields(),
        vec![SettingsField::AutoBackup]
    );
    // Closing a dirty draft asks first; cancelling the prompt keeps the modal.
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(h.mm().cancel_discard_settings());
    assert!(!h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(h.m().state.settings_modal.is_some());
    // Explicit discard closes and persists nothing.
    assert!(h.mm().force_close_settings());
    assert!(h.m().state.settings_modal.is_none());
    assert!(h.m().state.settings.auto_backup_enabled);
    assert!(h.m().service().settings().unwrap().auto_backup_enabled);
    assert!(h.m().state.toast.is_none(), "discard shows no save toast");

    // Text round-trip: changing and returning to the initial value is clean.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_interval_text("15"));
    assert!(h.m().is_settings_dirty());
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().draft.interval_minutes,
        15
    );
    assert!(h.mm().set_interval_text("10"));
    assert!(!h.m().is_settings_dirty());
    assert!(h.mm().set_max_keep_text("31"));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields(),
        vec![SettingsField::MaxKeep]
    );
    assert!(h.mm().set_max_keep_text("30"));
    assert!(!h.m().is_settings_dirty());
    assert!(h.mm().set_sound_draft(false));
    assert!(h.mm().set_sound_draft(true));
    assert!(!h.m().is_settings_dirty());

    // Step buttons clamp to the validated ranges.
    assert_eq!(h.mm().step_interval_draft(1), Some(11));
    assert_eq!(h.mm().step_interval_draft(-100), Some(1));
    assert_eq!(h.mm().step_interval_draft(-1), Some(1));
    assert_eq!(h.mm().step_interval_draft(500), Some(180));
    assert_eq!(h.mm().step_max_keep_draft(1), Some(31));
    assert_eq!(h.mm().step_max_keep_draft(-1000), Some(1));
    assert_eq!(h.mm().step_max_keep_draft(1000), Some(500));
    assert!(h.m().is_settings_dirty());
    assert!(h.m().state.settings_modal.as_ref().unwrap().errors.is_empty());

    // Discard keeps the persisted values at their defaults.
    assert!(!h.mm().close_settings());
    assert!(h.mm().force_close_settings());
    let cur = h.m().service().settings().unwrap();
    assert!(cur.auto_backup_enabled);
    assert_eq!(cur.interval_minutes, 10);
    assert_eq!(cur.max_keep, 30);
    assert!(cur.sound_enabled);
}

#[test]
fn settings_v1_invalid_draft_reports_per_item_core_errors() {
    let mut h = Harness::with_profile("settings-invalid");
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.mm().set_interval_text("181"));
    assert!(h.mm().set_max_keep_text("0"));

    let out = h.mm().save_settings();
    let err = match out {
        SettingsSaveOutcome::Failed(e) => e,
        other => panic!("expected Failed, got {other:?}"),
    };
    assert_eq!(err.kind, ErrorKind::SettingsInvalid);
    assert_eq!(h.m().state.busy, Busy::Idle);
    let modal = h.m().state.settings_modal.as_ref().expect("modal stays open");
    assert!(!modal.busy);
    assert_eq!(modal.errors.len(), 2, "errors: {:?}", modal.errors);
    assert!(
        modal
            .errors
            .iter()
            .any(|e| e.contains("自动备份间隔") && e.contains("181")),
        "errors: {:?}",
        modal.errors
    );
    assert!(
        modal
            .errors
            .iter()
            .any(|e| e.contains("最多保留") && e.contains("0")),
        "errors: {:?}",
        modal.errors
    );
    // Hidden B4/B5 fields have valid untouched values -> no errors for them.
    assert!(
        modal
            .errors
            .iter()
            .all(|e| !e.contains("快捷键") && !e.contains("关闭行为")),
        "errors: {:?}",
        modal.errors
    );
    // Draft preserved, persisted settings untouched, inline errors (no toast).
    assert!(!modal.draft.auto_backup_enabled);
    assert_eq!(modal.draft.interval_minutes, 181);
    assert_eq!(modal.draft.max_keep, 0);
    assert!(modal.confirm_prune.is_none());
    assert!(h.m().state.settings.auto_backup_enabled);
    assert_eq!(h.m().state.settings.interval_minutes, 10);
    assert_eq!(h.m().state.settings.max_keep, 30);
    let cur = h.m().service().settings().unwrap();
    assert!(cur.auto_backup_enabled);
    assert_eq!(cur.interval_minutes, 10);
    assert_eq!(cur.max_keep, 30);
    assert!(h.m().state.toast.is_none(), "inline errors, no toast");
    assert_eq!(h.m().state.last_error.as_deref(), Some(err.message.as_str()));

    // Empty / non-numeric text becomes 0 and core reports the rule (no
    // bespoke UI validation wording).
    assert!(h.mm().set_interval_text("abc"));
    assert!(h.mm().set_max_keep_text(""));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Failed(_)));
    let modal = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(modal.errors.len(), 2, "errors: {:?}", modal.errors);
    assert!(
        modal
            .errors
            .iter()
            .any(|e| e.contains("自动备份间隔") && e.contains("当前 0")),
        "errors: {:?}",
        modal.errors
    );
    assert!(
        modal
            .errors
            .iter()
            .any(|e| e.contains("最多保留") && e.contains("当前 0")),
        "errors: {:?}",
        modal.errors
    );
    assert_eq!(modal.draft.interval_minutes, 0);
    assert_eq!(modal.draft.max_keep, 0);

    // Fixing both fields clears the errors and saves (boundary values).
    assert!(h.mm().set_interval_text("1"));
    assert!(h.mm().set_max_keep_text("500"));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Saved(_)), "out come: {out:?}");
    assert!(h.m().state.settings_modal.is_none());
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.interval_minutes, 1);
    assert_eq!(cur.max_keep, 500);
    assert!(!cur.auto_backup_enabled);
}

#[test]
fn settings_v1_save_persists_editable_fields_and_hidden_untouched() {
    let mut h = Harness::with_profile("settings-save");
    // Non-default hidden B4/B5 fields must be carried through untouched.
    let base = AppSettings {
        close_behavior: "tray".to_string(),
        auto_start: false,
        hotkey_save: "F7".to_string(),
        hotkey_star_save: "Shift+F7".to_string(),
        hotkey_restore: "F10".to_string(),
        hotkey_toggle_window: "Alt+G".to_string(),
        game_launch_path: "C:\\Games\\eldenring.exe".to_string(),
        ..AppSettings::default()
    };
    h.m().service().apply_settings(&base, false).expect("seed base");
    assert!(h.mm().open_settings());
    {
        let m = h.m().state.settings_modal.as_ref().unwrap();
        assert_eq!(m.draft.close_behavior, "tray");
        assert_eq!(m.draft.hotkey_save, "F7");
        assert_eq!(m.draft.game_launch_path, "C:\\Games\\eldenring.exe");
        assert!(!m.is_dirty());
    }
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.mm().set_interval_text("5"));
    assert!(h.mm().set_max_keep_text("12"));
    assert!(h.mm().set_sound_draft(false));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields().len(),
        4
    );

    let out = h.mm().save_settings();
    let saved = match out {
        SettingsSaveOutcome::Saved(o) => o,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert!(!saved.settings.auto_backup_enabled);
    assert_eq!(saved.settings.interval_minutes, 5);
    assert_eq!(saved.settings.max_keep, 12);
    assert!(!saved.settings.sound_enabled);
    assert!(saved.pruned.is_empty());
    assert!(saved.warnings.is_empty());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.settings_modal.is_none());
    assert_eq!(h.m().state.last_error, None);
    let t = h.toast().clone();
    assert_eq!(t.text, "设置已保存");
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    assert_eq!(t.tone, ToastTone::Success);
    assert!(h.m().state.banner.is_none(), "no warnings -> no banner");

    let cur = h.m().service().settings().unwrap();
    assert!(!cur.auto_backup_enabled);
    assert_eq!(cur.interval_minutes, 5);
    assert_eq!(cur.max_keep, 12);
    assert!(!cur.sound_enabled);
    // Hidden fields unchanged.
    assert_eq!(cur.close_behavior, "tray");
    assert_eq!(cur.auto_start, false);
    assert_eq!(cur.hotkey_save, "F7");
    assert_eq!(cur.hotkey_star_save, "Shift+F7");
    assert_eq!(cur.hotkey_restore, "F10");
    assert_eq!(cur.hotkey_toggle_window, "Alt+G");
    assert_eq!(cur.game_launch_path, "C:\\Games\\eldenring.exe");

    // Persisted across reopen; status line reflects the disabled switch.
    h.reopen();
    assert_eq!(h.m().state.settings.interval_minutes, 5);
    assert_eq!(h.m().state.settings.max_keep, 12);
    assert!(!h.m().state.settings.auto_backup_enabled);
    assert!(!h.m().state.settings.sound_enabled);
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::Disabled);
    assert_eq!(h.m().state.auto_status_text(), "自动备份已关闭");
    assert_eq!(h.m().state.auto_backup_view().text, "自动备份已关闭");
    assert!(!h.m().state.auto_backup_view().enabled);

    // Reopening the modal reads the persisted values as the clean baseline.
    assert!(h.mm().open_settings());
    let m = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(m.draft.interval_minutes, 5);
    assert_eq!(m.initial_interval_minutes, 5);
    assert_eq!(m.draft.max_keep, 12);
    assert_eq!(m.initial_max_keep, 12);
    assert!(!m.draft.auto_backup_enabled);
    assert!(!m.initial_auto_backup);
    assert!(!m.is_dirty());
}

#[test]
fn settings_v1_prune_confirm_and_cancel_with_new_fields() {
    let mut h = Harness::with_profile("settings-prune");
    // Current settings: max_keep = 3 (no automatic rows yet, nothing pruned).
    let base = AppSettings {
        max_keep: 3,
        ..AppSettings::default()
    };
    h.m().service().apply_settings(&base, false).expect("set max_keep=3");
    for i in 0..5u32 {
        h.seed_snapshot(
            &Harness::key(),
            "定时备份",
            "auto",
            false,
            &small_save(100 + i),
            None,
        );
    }
    assert!(h.mm().reload());
    assert_eq!(h.active_ids().len(), 5);

    assert!(h.mm().open_settings());
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .preview
            .as_ref()
            .map(|p| p.total_prune),
        Some(2)
    );
    // Changing interval alone still triggers the prune confirmation, because
    // saving would immediately hard-delete 2 rows (US-50).
    assert!(h.mm().set_interval_text("7"));
    let out = h.mm().save_settings();
    let preview = match out {
        SettingsSaveOutcome::NeedsPruneConfirm(p) => p,
        other => panic!("expected NeedsPruneConfirm, got {other:?}"),
    };
    assert_eq!(preview.total_prune, 2);
    assert!(preview.errors.is_empty());
    {
        let modal = h.m().state.settings_modal.as_ref().expect("modal stays open");
        assert!(modal.confirm_prune.is_some());
        assert_eq!(modal.confirm_prune.as_ref().unwrap().total_prune, 2);
        assert!(modal.is_dirty());
        assert_eq!(modal.draft.interval_minutes, 7);
        assert_eq!(h.m().state.busy, Busy::Idle);
        assert!(h.m().state.toast.is_none(), "nothing saved -> no toast");
    }
    // Nothing saved or pruned before confirmation.
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.interval_minutes, 10);
    assert_eq!(cur.max_keep, 3);
    assert_eq!(h.active_ids().len(), 5);
    assert!(h.deleted_ids().is_empty());

    // Cancel the prune prompt: back to the settings draft, still dirty.
    assert!(h.mm().cancel_settings_prune());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_prune.is_none());
    assert!(h.m().state.settings_modal.as_ref().unwrap().is_dirty());
    assert_eq!(h.active_ids().len(), 5);

    // Saving again asks again; confirming applies both the draft and prune.
    assert!(h.mm().save_settings().needs_prune_confirm());
    let out = h.mm().confirm_settings_prune();
    let saved = match out {
        SettingsSaveOutcome::Saved(o) => o,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(saved.pruned.len(), 1);
    assert_eq!(saved.pruned[0].removed, 2);
    assert_eq!(saved.pruned[0].key, Harness::key());
    assert!(saved.warnings.is_empty());
    assert_eq!(h.m().state.busy, Busy::Idle);
    assert!(h.m().state.settings_modal.is_none());
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.max_keep, 3);
    assert_eq!(cur.interval_minutes, 7);
    assert_eq!(h.m().state.settings.max_keep, 3);
    assert_eq!(h.m().state.settings.interval_minutes, 7);
    let t = h.toast().clone();
    assert_eq!(t.text, "设置已保存，并清理 2 条旧自动快照");
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);
    // 2 unstarred auto rows were hard-deleted (never moved to the recycle bin).
    assert_eq!(h.active_ids().len(), 3);
    assert!(h.deleted_ids().is_empty());
    let autos = h
        .m()
        .state
        .view_inputs
        .active
        .iter()
        .filter(|s| s.category == "auto")
        .count();
    assert_eq!(autos, 3);
    assert_eq!(h.m().state.output.counts.sidebar.all, 3);
    assert_eq!(h.m().state.banner, None);
}

#[test]
fn settings_v1_auto_disable_and_enable_update_status_and_clear_retry_mirror() {
    let mut h = Harness::with_profile("settings-auto-status");
    // Mirror a retrying worker (as app.rs would after a failure report).
    assert!(h.mm().set_auto_retrying(true));
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::Retrying);
    assert_eq!(h.m().state.auto_status_text(), "自动备份重试中");
    assert!(h.mm().mark_auto_failure_notified());
    assert!(h.m().state.auto.failure_notified);

    // Turning the master switch off via the settings modal immediately clears
    // the retry mirror/notice; the engine's next tick drops due/retry too.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    assert!(!h.m().state.auto.retrying);
    assert!(!h.m().state.auto.failure_notified);
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::Disabled);
    assert_eq!(h.m().state.auto_status_text(), "自动备份已关闭");
    assert_eq!(h.m().state.auto_backup_view().status, AutoBackupStatus::Disabled);

    // Re-enabling does not resurrect the old retry/notice streak.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(true));
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    assert!(!h.m().state.auto.retrying);
    assert!(!h.m().state.auto.failure_notified);
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::EnabledNoAuto);
    assert_eq!(
        h.m().state.auto_status_text(),
        "自动备份已开启 · 尚无自动备份"
    );
}

// ===========================================================================
// Profile menu / switching (US-03/04/05/06/53)
// ===========================================================================

#[test]
fn profile_menu_open_close_toggle_and_empty_profile_list() {
    let mut h = Harness::new("menu-empty");
    h.open();
    assert!(h.m().state.profiles.is_empty());
    assert!(!h.m().state.profile_menu.open);

    assert!(h.mm().open_profile_menu());
    assert!(h.m().state.profile_menu.open);
    assert!(!h.mm().open_profile_menu(), "already open -> no-op");
    assert!(!h.mm().toggle_profile_menu(), "toggle closes");
    assert!(!h.m().state.profile_menu.open);
    assert!(h.mm().toggle_profile_menu(), "toggle opens");
    assert!(h.m().state.profile_menu.open);
    assert!(h.mm().close_profile_menu());
    assert!(!h.mm().close_profile_menu(), "already closed -> no-op");

    // No profile: the read-only command is unavailable and explains why.
    assert_eq!(h.m().state.readonly_blocked_reason(), Some("尚未选择档案"));
    assert!(!h.m().state.can_toggle_readonly());
    assert!(h.mm().toggle_readonly().is_none());
    assert_eq!(
        h.m().state.profile_menu.readonly_error.as_deref(),
        Some("尚未选择档案")
    );
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("尚未选择档案"));
    assert!(!h.m().state.profile_menu.readonly_busy);

    // Choosing a non-existent profile from an empty list: menu closes, error
    // toast, active remains none.
    assert!(h.mm().open_profile_menu());
    assert!(!h.mm().choose_profile(&Harness::key()));
    assert!(!h.m().state.profile_menu.open);
    assert!(h.m().state.active_profile.is_none());
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert_eq!(h.m().state.busy, Busy::Idle);
}

#[test]
fn profile_menu_choose_switches_and_same_profile_is_a_noop() {
    let mut h = Harness::new("menu-switch");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert_eq!(h.m().state.profiles.len(), 2);
    // No active profile yet: choosing the first one switches to it.
    assert!(h.mm().select_profile(&Harness::key()));
    let s1 = h.model_save(1, false);

    // Switch via the menu panel.
    assert!(h.mm().open_profile_menu());
    assert!(h.mm().choose_profile(&Harness::key2()));
    assert!(!h.m().state.profile_menu.open, "panel closes after choosing");
    assert_eq!(h.m().state.active_key(), Some(Harness::key2()));
    assert_eq!(h.m().state.profiles.len(), 2);
    assert_eq!(h.m().state.active_profile.as_ref().unwrap().filename, FILE2);
    assert_eq!(h.m().state.view.kind, ViewKind::All);
    assert_eq!(h.m().state.view.filter, TypeFilter::All);
    assert_eq!(h.m().state.view.query, "");
    assert_eq!(h.m().state.view.page, 0);
    assert!(h.m().state.output.is_empty());
    assert_eq!(h.m().state.output.selected_id, None);
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    assert_eq!(h.m().state.toast, None, "nothing open -> silent switch");

    // Save on profile 2, then switch back: profile 1's own data is restored.
    let s2 = h.model_save_on(&Harness::key2(), 2, false);
    assert_eq!(h.active_ids(), vec![s2]);
    h.mm().open_profile_menu();
    assert!(h.mm().choose_profile(&Harness::key()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.active_ids(), vec![s1]);
    assert_eq!(h.m().state.output.selected_id, Some(s1));

    // Choosing the already-active profile closes the panel, keeps the view
    // and emits no toast/explanation.
    assert!(h.mm().open_profile_menu());
    assert!(h.mm().choose_profile(&Harness::key()));
    assert!(!h.m().state.profile_menu.open);
    assert_eq!(h.m().state.output.selected_id, Some(s1));
    assert_eq!(h.m().state.toast, None);

    // Unknown key: error toast, panel closed, active profile unchanged.
    let bogus = ProfileKey::new("76561198000000009", "ER9999.sl2");
    assert!(h.mm().open_profile_menu());
    assert!(!h.mm().choose_profile(&bogus));
    assert!(!h.m().state.profile_menu.open);
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(
        h.toast().text.contains("不存在") || h.toast().text.contains("未"),
        "toast: {}",
        h.toast().text
    );
    assert_eq!(h.m().state.busy, Busy::Idle);
    let _ = s2;
}

#[test]
fn select_profile_closes_confirm_and_note_with_explanation() {
    let mut h = Harness::new("switch-explain");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert!(h.mm().select_profile(&Harness::key()));
    let s1 = h.model_save(1, false);

    // 1) Restore confirmation open -> switch closes it and explains.
    let _pending = h.mm().begin_restore_preview(s1).expect("preview job");
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));
    assert!(h.mm().select_profile(&Harness::key2()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key2()));
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Info);
    assert!(t.text.contains("已切换档案"), "toast: {}", t.text);
    assert!(t.text.contains("还原确认已关闭"), "toast: {}", t.text);
    assert_eq!(t.action, None);

    // 2) Note editor open -> switch (through the menu) closes it and explains.
    assert!(h.mm().select_profile(&Harness::key()));
    let s1b = h.model_save(2, false);
    assert!(h.mm().begin_note_edit(s1b));
    h.mm().open_profile_menu();
    assert!(h.mm().choose_profile(&Harness::key2()));
    assert!(h.m().state.note_editing.is_none());
    assert!(h.m().state.note_error.is_none());
    assert_eq!(h.m().state.active_key(), Some(Harness::key2()));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Info);
    assert!(t.text.contains("已切换档案"), "toast: {}", t.text);
    assert!(t.text.contains("备注编辑已关闭"), "toast: {}", t.text);

    // 3) Both open -> both named in the explanation, both closed.
    assert!(h.mm().select_profile(&Harness::key()));
    let s1c = h.model_save(3, false);
    let _pending = h.mm().begin_restore_preview(s1c).expect("preview job");
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));
    assert!(h.mm().begin_note_edit(s1c));
    assert!(h.mm().select_profile(&Harness::key2()));
    assert!(h.m().state.note_editing.is_none());
    assert!(matches!(h.m().state.inspector, Inspector::Detail));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Info);
    assert!(
        t.text.contains("备注编辑与还原确认已关闭"),
        "toast: {}",
        t.text
    );

    // 4) Nothing open -> silent switch (toast cleared, no explanation).
    assert!(h.mm().select_profile(&Harness::key()));
    assert_eq!(h.m().state.toast, None);
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
}

#[test]
fn select_profile_is_refused_while_busy_or_readonly_in_flight() {
    let mut h = Harness::new("switch-blocked");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert!(h.mm().select_profile(&Harness::key()));

    // A user write in flight blocks switching (no silent target change).
    let save_job = h.mm().begin_save(false).expect("begin_save");
    assert_eq!(h.m().state.busy, Busy::Saving);
    assert!(!h.mm().choose_profile(&Harness::key2()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert!(!h.m().state.profile_menu.open, "panel closes either way");
    assert_eq!(h.toast().tone, ToastTone::Error);
    assert!(h.toast().text.contains("正在执行其他操作"), "toast: {}", h.toast().text);
    let result = h.m().service().save_current(&save_job.key, save_job.starred);
    assert!(h.mm().finish_save(save_job, result));
    assert_eq!(h.m().state.busy, Busy::Idle);

    // An in-flight read-only command also blocks switching until it finishes.
    assert!(h.mm().open_profile_menu());
    let ro = h.mm().toggle_readonly().expect("readonly job");
    assert!(h.m().state.profile_menu.readonly_busy);
    assert!(!h.mm().select_profile(&Harness::key2()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert!(h.toast().text.contains("正在设置只读"), "toast: {}", h.toast().text);
    let res = h
        .m()
        .service()
        .set_profile_readonly(&ro.key, ro.desired);
    assert!(h.mm().finish_toggle_readonly(ro, res));
    assert!(!h.m().state.profile_menu.readonly_busy);

    // After it finishes switching works again.
    assert!(h.mm().choose_profile(&Harness::key2()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key2()));
}

#[test]
fn refresh_keeps_note_search_selection_and_open_menu() {
    let mut h = Harness::with_profile("refresh-keep");
    let s1 = h.model_save(1, false);
    let _s2 = h.model_save(2, false);
    assert!(h.mm().set_query("手动"));
    assert!(h.mm().select(s1));
    assert!(h.mm().begin_note_edit(s1));
    assert!(h.mm().open_profile_menu());
    let before_sel = h.m().selected_id();
    assert_eq!(before_sel, Some(s1));

    // Background refresh (3 s worker tick): same profile -> nothing is stolen.
    assert!(h.mm().refresh());
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));
    assert_eq!(h.m().state.view.query, "手动");
    assert_eq!(h.m().selected_id(), before_sel);
    assert_eq!(h.m().state.note_editing, Some(s1));
    assert!(h.m().state.profile_menu.open);
    assert!(h.m().state.busy.is_idle());
}

// ===========================================================================
// Read-only 练 Boss (US-54): real attribute, immediate command, vault-only
// ===========================================================================

#[test]
fn readonly_toggle_success_uses_real_attribute_and_ignores_settings_draft() {
    let mut h = Harness::with_profile("readonly-ok");
    let path = h.save_path(&Harness::key());
    assert!(!fs::metadata(&path).unwrap().permissions().readonly());

    // Opening settings closes the profile panel; the draft is a separate
    // concern and must never be touched by the read-only command.
    assert!(h.mm().open_profile_menu());
    assert!(h.m().state.profile_menu.open);
    assert!(h.mm().open_settings());
    assert!(!h.m().state.profile_menu.open, "settings closes the panel");
    assert!(h.mm().set_sound_draft(false));
    let draft_before = h.m().state.settings_modal.as_ref().unwrap().draft.clone();
    assert!(h.m().is_settings_dirty());

    let job = h.mm().toggle_readonly().expect("readonly job");
    assert_eq!(job.key, Harness::key());
    assert!(job.desired, "file is writable -> desired readonly");
    assert!(h.m().state.profile_menu.readonly_busy);
    assert!(h.m().state.readonly_blocked_reason().is_some());
    assert!(!h.m().state.can_toggle_readonly());

    // The app runs the real service call on the executor; finish on the model.
    let out = h
        .m()
        .service()
        .set_profile_readonly(&job.key, job.desired)
        .expect("service set_profile_readonly on");
    assert!(out.is_readonly);
    assert!(h.mm().finish_toggle_readonly(job, Ok(out)));
    assert!(!h.m().state.profile_menu.readonly_busy);
    assert!(h.m().state.can_toggle_readonly());

    // Real OS attribute + model readback in profiles and the active profile.
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert!(h.m().state.active_profile.as_ref().unwrap().is_readonly);
    assert_eq!(h.m().state.profiles[0].is_readonly, true);
    assert_eq!(h.m().state.profile_menu.readonly_error, None);
    assert_eq!(h.m().state.last_error, None);
    let t = h.toast().clone();
    assert_eq!(t.text, "已开启只读练 Boss");
    assert_eq!(t.tone, ToastTone::Success);
    assert_eq!(t.action, None);

    // The settings draft and persisted settings are untouched; still dirty/open.
    let modal = h.m().state.settings_modal.as_ref().expect("settings still open");
    assert!(!modal.draft.sound_enabled, "draft preserved");
    assert_eq!(modal.draft.auto_backup_enabled, draft_before.auto_backup_enabled);
    assert_eq!(modal.draft.interval_minutes, draft_before.interval_minutes);
    assert_eq!(modal.draft.max_keep, draft_before.max_keep);
    assert!(modal.is_dirty());
    assert!(h.m().state.settings.sound_enabled, "persisted still old value");
    assert!(h.m().state.is_settings_dirty());

    // Cancelling settings does not roll back the read-only attribute.
    assert!(!h.mm().close_settings());
    assert!(h.mm().force_close_settings());
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert!(h.m().state.active_profile.as_ref().unwrap().is_readonly);

    // Toggle back off: real attribute false + readback again.
    let job = h.mm().toggle_readonly().expect("readonly job off");
    assert!(!job.desired);
    let out = h
        .m()
        .service()
        .set_profile_readonly(&job.key, job.desired)
        .expect("service set_profile_readonly off");
    assert!(!out.is_readonly);
    assert!(h.mm().finish_toggle_readonly(job, Ok(out)));
    assert!(!fs::metadata(&path).unwrap().permissions().readonly());
    assert!(!h.m().state.active_profile.as_ref().unwrap().is_readonly);
    assert_eq!(h.m().state.profiles[0].is_readonly, false);
    assert_eq!(h.toast().text, "已关闭只读练 Boss");
    assert_eq!(h.toast().tone, ToastTone::Success);

    // A stale token is ignored (never flips UI state from an old command).
    h.mm().open_profile_menu();
    let job = h.mm().toggle_readonly().expect("job for stale test");
    assert!(h.m().state.profile_menu.readonly_busy);
    let stale = ReadonlyJob {
        token: job.token.wrapping_add(999),
        key: job.key.clone(),
        desired: job.desired,
    };
    assert!(!h.m().state.profile_menu.readonly_busy || true);
    assert!(!h.mm().finish_toggle_readonly(
        stale,
        Err(ServiceError::new(ErrorKind::Io, "stale result"))
    ));
    assert!(h.m().state.profile_menu.readonly_busy, "original job still pending");
    let out = h
        .m()
        .service()
        .set_profile_readonly(&job.key, job.desired)
        .expect("real job result");
    assert!(out.is_readonly);
    assert!(h.mm().finish_toggle_readonly(job, Ok(out)));
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
}

#[test]
fn readonly_vault_only_is_disabled_with_exact_copy_and_keeps_draft() {
    let mut h = Harness::with_profile("readonly-vault-only");
    let s = h.model_save(1, false);
    // Remove the on-disk save: the identity stays selectable from the vault.
    h.remove_save(&Harness::key());
    assert!(h.mm().refresh());
    assert!(h.m().state.active_profile.is_some());
    assert!(!h.m().state.active_profile.as_ref().unwrap().on_disk);
    assert!(h.m().state.profiles.iter().any(|p| p.filename == FILE && !p.on_disk));
    assert_eq!(h.active_ids(), vec![s], "vault-only profile still shows its rows");
    assert_eq!(h.m().state.profile_status_text(), "仅存于备份");
    assert_eq!(
        h.m().state.readonly_blocked_reason(),
        Some("原文件丢失，重建后可设置")
    );
    assert!(!h.m().state.can_toggle_readonly());
    assert_eq!(
        h.m().state.active_profile.as_ref().unwrap().is_readonly,
        false
    );

    // The panel can be opened and explains why the toggle is disabled; the
    // command itself is rejected without calling the service.
    assert!(h.mm().open_profile_menu());
    assert!(h.mm().toggle_readonly().is_none());
    assert_eq!(
        h.m().state.profile_menu.readonly_error.as_deref(),
        Some("原文件丢失，重建后可设置")
    );
    assert!(!h.m().state.profile_menu.readonly_busy);
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.text, "原文件丢失，重建后可设置");
    assert!(!h.save_path(&Harness::key()).exists());

    // An open settings draft is unaffected by the rejected immediate command.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_sound_draft(false));
    assert!(!h.m().state.profile_menu.open, "settings closes the panel");
    assert!(h.mm().toggle_readonly().is_none());
    let modal = h.m().state.settings_modal.as_ref().expect("settings still open");
    assert!(!modal.draft.sound_enabled);
    assert_eq!(
        h.m().state.profile_menu.readonly_error.as_deref(),
        Some("原文件丢失，重建后可设置")
    );
    // Discarding the draft does not touch the read-only state or error.
    assert!(h.mm().force_close_settings());
    assert_eq!(
        h.m().state.readonly_blocked_reason(),
        Some("原文件丢失，重建后可设置")
    );
    let _ = s;
}

#[test]
fn readonly_failure_reports_error_and_reads_back_real_state() {
    let mut h = Harness::with_profile("readonly-fail");
    let s = h.model_save(1, false);
    let path = h.save_path(&Harness::key());
    assert!(h.mm().open_profile_menu());
    let job = h.mm().toggle_readonly().expect("readonly job");
    assert!(job.desired);

    // The file disappears between the command start and the real service
    // call: the service returns Err and must not be reported as success.
    h.remove_save(&Harness::key());
    let result = h.m().service().set_profile_readonly(&job.key, job.desired);
    assert!(result.is_err(), "missing file must fail");
    let msg = result.as_ref().err().unwrap().message.clone();
    assert!(msg.contains("原文件丢失，重建后可设置"), "err: {msg}");
    assert!(!h.mm().finish_toggle_readonly(job, result));
    assert!(!h.m().state.profile_menu.readonly_busy);
    assert_eq!(
        h.m().state.profile_menu.readonly_error.as_deref(),
        Some(msg.as_str())
    );
    assert_eq!(h.m().state.last_error.as_deref(), Some(msg.as_str()));
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.text, msg);

    // Real state read back: the profile is still selectable from the vault and
    // now honestly reports on_disk=false / is_readonly=false.
    assert!(h.m().state.active_profile.is_some());
    let active = h.m().state.active_profile.as_ref().unwrap();
    assert!(!active.on_disk);
    assert!(!active.is_readonly);
    assert_eq!(h.active_ids(), vec![s]);
    assert!(!path.exists());
    assert_eq!(
        h.m().state.readonly_blocked_reason(),
        Some("原文件丢失，重建后可设置")
    );
}

// ===========================================================================
// Automatic-backup status (US-07/44/51) + worker UI helpers
// ===========================================================================

#[test]
fn auto_status_texts_follow_us07_and_last_auto_from_vault_rows() {
    let mut h = Harness::with_profile("auto-status");
    assert!(h.m().state.settings.auto_backup_enabled, "default on");
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::EnabledNoAuto);
    assert_eq!(
        h.m().state.auto_status_text(),
        "自动备份已开启 · 尚无自动备份"
    );
    assert_eq!(h.m().state.last_auto_at(), None);

    // Sidebar readiness line follows the real probe mirror (US-07).
    assert_eq!(h.m().state.profile_status_text(), "已就绪 · 游戏未运行");
    assert!(h.mm().set_game_running(true));
    assert!(h.m().state.game_running());
    assert_eq!(h.m().state.profile_status_text(), "已就绪 · 游戏运行中");
    assert!(!h.mm().set_game_running(true), "same value -> no change");
    assert!(h.mm().set_game_running(false), "true -> false reports a change");
    assert_eq!(h.m().state.profile_status_text(), "已就绪 · 游戏未运行");

    // Seed automatic rows at distinct times plus a manual row that is newer.
    h.clock.set(T0 + 100);
    h.seed_snapshot(
        &Harness::key(),
        "进游戏时自动备份",
        "launch",
        false,
        &small_save(11),
        None,
    );
    h.clock.set(T0 + 160);
    h.seed_snapshot(&Harness::key(), "定时备份", "auto", false, &small_save(12), None);
    h.clock.set(T0 + 220);
    h.seed_snapshot(
        &Harness::key(),
        "退游戏时自动备份",
        "exit",
        false,
        &small_save(13),
        None,
    );
    h.clock.set(T0 + 300);
    h.seed_snapshot(&Harness::key(), "手动保存", "manual", false, &small_save(14), None);
    assert!(h.mm().reload());

    // last automatic = newest active auto/launch/exit (manual is ignored).
    assert_eq!(h.m().state.last_auto_at(), Some(T0 + 220));
    assert_eq!(
        h.m().state.auto_status(),
        AutoBackupStatus::EnabledLast(T0 + 220)
    );
    assert_eq!(
        h.m().state.auto_status_text(),
        format!("自动备份已开启 · 上次 {}", format_hhmm(T0 + 220))
    );
    // The HH:MM suffix is rendered in the machine's local time zone (never a
    // hard-coded zone), and the "no automatic backup yet" wording is gone.
    assert!(h
        .m()
        .state
        .auto_status_text()
        .ends_with(&format_hhmm(T0 + 220)));
    assert!(!h.m().state.auto_status_text().contains("尚无自动备份"));
    let view = h.m().state.auto_backup_view();
    assert_eq!(view.last_auto, Some(T0 + 220));
    assert_eq!(view.status, AutoBackupStatus::EnabledLast(T0 + 220));
    assert!(!view.retrying);
    assert!(view.enabled);
    assert!(view.has_profile);
    assert!(!view.has_auto_attempt_in_flight);

    // A starred auto row still counts as the latest automatic snapshot.
    h.clock.set(T0 + 260);
    h.seed_snapshot(&Harness::key(), "定时备份", "auto", true, &small_save(15), None);
    assert!(h.mm().reload());
    assert_eq!(h.m().state.last_auto_at(), Some(T0 + 260));
    assert_eq!(
        h.m().state.auto_status_text(),
        format!("自动备份已开启 · 上次 {}", format_hhmm(T0 + 260))
    );

    // Retrying: exact copy, but the last automatic time stays available.
    assert!(h.mm().set_auto_retrying(true));
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::Retrying);
    assert_eq!(h.m().state.auto_status_text(), "自动备份重试中");
    let view = h.m().state.auto_backup_view();
    assert_eq!(view.text, "自动备份重试中");
    assert_eq!(view.status, AutoBackupStatus::Retrying);
    assert_eq!(view.last_auto, Some(T0 + 260), "last time preserved while retrying");
    assert!(view.retrying);
    // Recovery clears retry and shows the last time again.
    assert!(h.mm().set_auto_retrying(false));
    assert_eq!(
        h.m().state.auto_status_text(),
        format!("自动备份已开启 · 上次 {}", format_hhmm(T0 + 260))
    );

    // Disabled via the real settings modal -> exact Disabled copy.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_backup_draft(false));
    assert!(h.mm().save_settings().is_saved());
    assert_eq!(h.m().state.auto_status(), AutoBackupStatus::Disabled);
    assert_eq!(h.m().state.auto_status_text(), "自动备份已关闭");
    assert!(h.m().state.last_auto_at().is_some(), "rows remain; status is about the switch");
}

#[test]
fn auto_status_ignores_deleted_rows_and_keeps_last_while_retrying() {
    let mut h = Harness::with_profile("auto-deleted");
    h.clock.set(T0 + 100);
    let first = h
        .seed_snapshot(&Harness::key(), "定时备份", "auto", false, &small_save(21), None)
        .id;
    h.clock.set(T0 + 200);
    let second = h
        .seed_snapshot(&Harness::key(), "定时备份", "auto", false, &small_save(22), None)
        .id;
    assert!(h.mm().reload());
    assert_eq!(h.m().state.last_auto_at(), Some(T0 + 200));
    assert!(h
        .m()
        .state
        .auto_status_text()
        .ends_with(&format_hhmm(T0 + 200)));

    // Deleting the newest auto (it moves to the recycle bin) makes the status
    // fall back to the latest *active* automatic row.
    assert!(h.mm().delete_snapshot(second));
    assert_eq!(h.m().state.last_auto_at(), Some(T0 + 100));
    assert_eq!(
        h.m().state.auto_status(),
        AutoBackupStatus::EnabledLast(T0 + 100)
    );
    assert!(h.m().state.view_inputs.deleted.iter().any(|s| s.id == second));
    assert_eq!(h.deleted_ids(), vec![second]);

    // Retrying keeps the last automatic time in the view model.
    assert!(h.mm().set_auto_retrying(true));
    let view = h.m().state.auto_backup_view();
    assert_eq!(view.status, AutoBackupStatus::Retrying);
    assert_eq!(view.text, "自动备份重试中");
    assert_eq!(view.last_auto, Some(T0 + 100));
    assert!(view.retrying);
    // Condition reversed / recovery -> normal status with the last time.
    assert!(h.mm().set_auto_retrying(false));
    assert_eq!(
        h.m().state.auto_status_text(),
        format!("自动备份已开启 · 上次 {}", format_hhmm(T0 + 100))
    );
    let _ = first;
}

#[test]
fn sidebar_profile_status_never_fakes_readiness() {
    // No profiles: never shows a ready/green line, even if a probe says running.
    let mut h = Harness::new("status-empty");
    h.open();
    assert_eq!(h.m().state.profile_status_text(), "未就绪");
    assert!(h.mm().set_game_running(true));
    assert!(h.m().state.game_running());
    assert_eq!(h.m().state.profile_status_text(), "未就绪");
    assert_eq!(h.m().state.auto_status_text(), "自动备份已开启 · 尚无自动备份");
    assert_eq!(h.m().state.readonly_blocked_reason(), Some("尚未选择档案"));

    // Ready on-disk profile: shows readiness + game state.
    let mut h = Harness::with_profile("status-ready");
    assert_eq!(h.m().state.profile_status_text(), "已就绪 · 游戏未运行");
    assert!(h.mm().set_game_running(true));
    assert_eq!(h.m().state.profile_status_text(), "已就绪 · 游戏运行中");
    assert!(h.m().state.auto_backup_view().game_running);

    // Losing the save file (vault-only): honest B2 wording, not "已就绪".
    let s = h.model_save(1, false);
    h.remove_save(&Harness::key());
    assert!(h.mm().refresh());
    assert!(h.m().state.profile_status_text() == "仅存于备份");
    assert!(h.m().state.game_running(), "probe mirror stays true");
    assert_eq!(h.active_ids(), vec![s]);
    assert_eq!(
        h.m().state.readonly_blocked_reason(),
        Some("原文件丢失，重建后可设置")
    );
}

#[test]
fn worker_helpers_attempts_retry_and_single_failure_notification() {
    let mut h = Harness::with_profile("worker-helpers");
    assert!(!h.m().state.game_running());
    assert!(h.mm().set_game_running(true));
    assert!(h.m().state.game_running());
    assert!(!h.mm().set_game_running(true));
    assert!(h.mm().set_game_running(false), "true -> false reports a change");

    // begin/end attempt: single-flight, kind mirrored on the state.
    assert!(h.mm().begin_auto_attempt("launch"));
    assert!(h.m().state.auto.attempt_in_flight);
    assert_eq!(h.m().state.auto.inflight_kind.as_deref(), Some("launch"));
    assert!(!h.mm().begin_auto_attempt("auto"), "no overlapping attempt");
    assert_eq!(h.mm().end_auto_attempt().as_deref(), Some("launch"));
    assert!(!h.m().state.auto.attempt_in_flight);
    assert_eq!(h.mm().end_auto_attempt(), None);

    // A user write in flight blocks auto attempts; after it finishes they work.
    let job = h.mm().begin_save(false).expect("begin_save");
    assert_eq!(h.m().state.busy, Busy::Saving);
    assert!(!h.mm().begin_auto_attempt("auto"), "busy write -> no auto attempt");
    assert!(!h.m().state.auto.attempt_in_flight);
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    assert!(h.mm().begin_auto_attempt("auto"));
    assert_eq!(h.mm().end_auto_attempt().as_deref(), Some("auto"));

    // One failure notification per continuous failure streak.
    assert!(h.mm().mark_auto_failure_notified(), "first failure notifies");
    assert!(!h.mm().mark_auto_failure_notified(), "same streak -> silent");
    let text = h.mm().show_auto_failure_toast("读取不稳定");
    assert!(text.contains("自动备份失败"), "text: {text}");
    assert!(text.contains("读取不稳定"), "text: {text}");
    assert!(text.contains("30 秒"), "text: {text}");
    let t = h.toast().clone();
    assert_eq!(t.tone, ToastTone::Error);
    assert_eq!(t.text, text);
    assert_eq!(t.action, None);
    assert_eq!(t.duration_ms, TOAST_DURATION_MS);

    // Retry mirror keeps the dedupe while the streak continues; recovery clears
    // retry and the dedupe so the next streak can notify again.
    assert!(h.mm().set_auto_retrying(true));
    assert_eq!(h.m().state.auto_status_text(), "自动备份重试中");
    assert!(!h.mm().mark_auto_failure_notified());
    assert!(h.mm().set_auto_retrying(false));
    assert!(!h.m().state.auto.retrying);
    assert!(!h.m().state.auto.failure_notified);
    assert_ne!(h.m().state.auto_status_text(), "自动备份重试中");
    assert!(h.m().state.auto_status_text().starts_with("自动备份已开启"));

    assert!(h.mm().set_auto_retrying(true));
    assert!(h.mm().mark_auto_failure_notified(), "new streak notifies again");
    assert!(h.mm().reset_auto_failure_notified(), "explicit reset reports had-flag");
    assert!(!h.m().state.auto.failure_notified);
    assert!(h.mm().mark_auto_failure_notified());
    assert!(h.mm().reset_auto_failure_notified());
    assert!(
        !h.mm().reset_auto_failure_notified(),
        "a second reset has nothing left to clear"
    );
    assert!(h.mm().set_auto_retrying(false));
    assert!(h.m().state.auto_status_text().starts_with("自动备份已开启"));
}

#[test]
fn apply_background_profiles_skips_idle_ticks_and_applies_real_changes() {
    let mut h = Harness::with_profile("bg-profile-diff");
    let rev0 = h.m().state.revision;

    // Identical scan from background worker must not bump revision or trigger redraw.
    let profiles = h.m().service().refresh_profiles();
    let active = h.m().service().active_profile();
    assert!(
        !h.mm().apply_background_profiles(profiles, active),
        "unchanged background scan should report false"
    );
    assert_eq!(h.m().state.revision, rev0);

    // Toggle read-only on disk via service, then feed the new background scan.
    let key = h.m().active_key().expect("active key");
    h.m()
        .service()
        .set_profile_readonly(&key, true)
        .expect("set readonly");
    let profiles2 = h.m().service().refresh_profiles();
    let active2 = h.m().service().active_profile();
    assert!(
        h.mm().apply_background_profiles(profiles2, active2),
        "readonly state change must be applied and reported"
    );
    assert!(h.m().state.revision > rev0);
    assert!(
        h.m()
            .state
            .active_profile
            .as_ref()
            .expect("active")
            .is_readonly
    );
}

#[test]
fn save_refreshes_readonly_attribute_from_disk() {
    let mut h = Harness::with_profile("readonly-after-save");
    let path = h.save_path(&Harness::key());
    h.clock.advance_millis(1500);
    // Keep the save >= 1 MB so the post-save profile re-scan still treats it as
    // an on-disk profile (and therefore reads back the real attribute).
    h.write_save(&Harness::key(), &big_save(77));
    // The attribute changes on disk after the model was opened; the model's
    // cached profile is stale until the next real refresh.
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).unwrap();
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    assert!(!h.m().state.active_profile.as_ref().unwrap().is_readonly);

    // A successful manual save re-reads profiles from disk (US-54 "保存/还原/
    // 切换后重新从真实属性回读").
    let job = h.mm().begin_save(false).expect("begin_save");
    let result = h.m().service().save_current(&job.key, job.starred);
    assert!(h.mm().finish_save(job, result));
    assert!(
        h.m().state.active_profile.as_ref().unwrap().is_readonly,
        "active profile re-read the real read-only attribute"
    );
    assert!(h.m().state.profiles[0].is_readonly);
    assert!(fs::metadata(&path).unwrap().permissions().readonly());

    // Cleanup the attribute explicitly (Drop also clears it).
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(false);
    fs::set_permissions(&path, perms).unwrap();
}

// ===========================================================================
// Copy helpers / US-07 constants / empty state (US-01)
// ===========================================================================

#[test]
fn copy_helpers_and_us07_constants() {
    assert_eq!(AUTO_BACKUP_FAILURE_TITLE, "自动备份失败");
    assert_eq!(AutoBackupStatus::Disabled.text(), "自动备份已关闭");
    assert_eq!(
        AutoBackupStatus::EnabledNoAuto.text(),
        "自动备份已开启 · 尚无自动备份"
    );
    assert_eq!(AutoBackupStatus::Retrying.text(), "自动备份重试中");
    let ts = T0 + 12 * 3600 + 34 * 60;
    let expect_hhmm = chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .expect("local time")
        .format("%H:%M")
        .to_string();
    assert_eq!(format_hhmm(ts), expect_hhmm);
    assert_eq!(
        AutoBackupStatus::EnabledLast(ts).text(),
        format!("自动备份已开启 · 上次 {expect_hhmm}")
    );
    assert_eq!(format_hhmm(i64::MAX), "--:--");
    assert!(AutoBackupStatus::Disabled.is_enabled() == false);
    assert!(AutoBackupStatus::EnabledNoAuto.is_enabled());
    assert!(AutoBackupStatus::Retrying.is_retrying());
    assert_eq!(AutoBackupStatus::EnabledLast(ts).text().matches("上次").count(), 1);

    assert_eq!(GameStatus::Running.label(), "游戏运行中");
    assert_eq!(GameStatus::NotRunning.label(), "游戏未运行");
    assert!(GameStatus::from_running(true).is_running());
    assert!(!GameStatus::from_running(false).is_running());
    assert_eq!(GameStatus::default(), GameStatus::NotRunning);

    // US-01 empty-state copy: F8 + automatic backup on by default; honest when
    // the user has switched it off.
    let on = empty_no_snapshots_body(true);
    assert!(on.contains("按 F8"), "on: {on}");
    assert!(on.contains("自动备份"), "on: {on}");
    assert!(on.contains("默认已开启"), "on: {on}");
    assert!(on.contains("游戏启动") && on.contains("定时"), "on: {on}");
    let off = empty_no_snapshots_body(false);
    assert!(off.contains("按 F8"), "off: {off}");
    assert!(off.contains("自动备份当前已关闭"), "off: {off}");
    assert!(!off.contains("默认已开启"), "off: {off}");

    // Single non-blocking failure copy names the cause + 30 s retry.
    let fail = auto_failure_message("读取不稳定");
    assert!(fail.contains("读取不稳定"), "fail: {fail}");
    assert!(fail.contains("30 秒"), "fail: {fail}");
    assert!(fail.contains("重试"), "fail: {fail}");
    assert!(fail.contains("关闭自动备份"), "fail: {fail}");

    // Empty profile allowed list etc. stay untouched by the helpers.
    assert_eq!(category_label("auto"), "定时备份");
    assert_eq!(category_label("launch"), "进游戏时自动备份");
    assert_eq!(category_label("exit"), "退游戏时自动备份");
}

//! Batch 4 headless controller tests (`gracevault_app::model`): settings v2
//! (close behaviour / auto-start / four hotkeys + capture), the US-59 close
//! confirmation, F9 / tray targets, shortcut help and persistent integration
//! warnings.
//!
//! Pure Rust, no GPUI window, no sleeps, no registry: every test builds an
//! isolated sandbox under `<crate>/target/test-tmp/b4-model-<tag>-<pid>-<n>`
//! with `FakeClock` and `ServiceConfig::sandbox`. Nothing touches a real vault,
//! save root, settings file or the Windows registry. Sandboxes (including
//! read-only attributes) are removed on drop.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gracevault_app::model::*;
use gracevault_core::clock::FakeClock;
use gracevault_core::desktop;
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
        let root = base_tmp().join(format!("b4-model-{tag}-{}-{n}", std::process::id()));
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
        note: &str,
        category: &str,
        starred: bool,
        seed: u32,
    ) -> SnapshotRecord {
        let bytes = small_save(seed);
        let rec = self.with_vault(|v| {
            v.create_snapshot(
                &key.steam_id,
                &key.filename,
                title,
                category,
                starred,
                &bytes,
                &SaveMetadata::default(),
                None,
                false,
            )
            .expect("seed create_snapshot")
            .expect("seed snapshot created")
        });
        if !note.is_empty() {
            // `create_snapshot` has no note parameter; set it through the
            // storage API used by the app's note editor.
            self.with_vault(|v| v.set_note(rec.id, note).expect("seed set note"));
        }
        rec
    }

    fn seed_rp(&self, key: &ProfileKey, seed: u32) -> SnapshotRecord {
        let bytes = small_save(seed);
        self.with_vault(|v| {
            v.create_restore_point(
                &key.steam_id,
                &key.filename,
                &bytes,
                &SaveMetadata::default(),
            )
            .expect("seed create_restore_point")
        })
    }

    fn soft_delete(&self, id: i64) {
        self.with_vault(|v| v.soft_delete_snapshot(id).expect("seed soft delete"));
    }

    fn refresh(&mut self) {
        h_mm(self).refresh();
    }

    /// Save the current on-disk save of `key` through the model (advancing the
    /// fake clock past the manual cooldown first). Returns the new snapshot id.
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
}

fn h_mm(h: &mut Harness) -> &mut AppModel {
    h.model.as_mut().expect("model is open")
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.model.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ===========================================================================
// Settings v2 — initial values / dirty tracking / drafts
// ===========================================================================

#[test]
fn settings_v2_initial_values_defaults_and_dirty_fields() {
    let mut h = Harness::with_profile("v2-initial");
    assert!(h.mm().open_settings());
    {
        let m = h.m().state.settings_modal.as_ref().expect("modal");
        assert_eq!(m.initial_close_behavior, "ask");
        assert_eq!(m.draft.close_behavior, "ask");
        assert!(!m.initial_auto_start);
        assert!(!m.draft.auto_start);
        assert_eq!(m.initial_hotkey_save, "F8");
        assert_eq!(m.initial_hotkey_star_save, "Shift+F8");
        assert_eq!(m.initial_hotkey_restore, "F9");
        assert_eq!(m.initial_hotkey_toggle_window, "Alt+E");
        assert_eq!(m.draft.hotkey_save, "F8");
        assert_eq!(m.draft.hotkey_star_save, "Shift+F8");
        assert_eq!(m.draft.hotkey_restore, "F9");
        assert_eq!(m.draft.hotkey_toggle_window, "Alt+E");
        assert!(!m.is_dirty());
        assert!(m.dirty_fields().is_empty());
    }
    assert_eq!(
        h.m().hotkey_bindings(),
        [
            "F8".to_string(),
            "Shift+F8".to_string(),
            "F9".to_string(),
            "Alt+E".to_string()
        ]
    );
    assert!(!h.m().is_settings_capturing());

    // Each v2 field marks the draft dirty with its own field tag.
    assert!(h.mm().set_close_behavior_draft("tray"));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields(),
        vec![SettingsField::CloseBehavior]
    );
    assert!(h.mm().set_auto_start_draft(true));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields(),
        vec![SettingsField::CloseBehavior, SettingsField::AutoStart]
    );
    assert!(h.mm().set_hotkey_draft(HotkeyField::Save, "F7"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::StarSave, "Ctrl+F7"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "F10"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::ToggleWindow, "Alt+G"));
    assert_eq!(
        h.m().state.settings_modal.as_ref().unwrap().dirty_fields(),
        vec![
            SettingsField::CloseBehavior,
            SettingsField::AutoStart,
            SettingsField::HotkeySave,
            SettingsField::HotkeyStarSave,
            SettingsField::HotkeyRestore,
            SettingsField::HotkeyToggleWindow,
        ]
    );
    // Reverting every value returns to clean (no discard prompt).
    assert!(h.mm().set_close_behavior_draft("ask"));
    assert!(h.mm().set_auto_start_draft(false));
    assert!(h.mm().set_hotkey_draft(HotkeyField::Save, "F8"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::StarSave, "Shift+F8"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "F9"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::ToggleWindow, "Alt+E"));
    assert!(!h.m().is_settings_dirty());
    assert!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .dirty_fields()
            .is_empty()
    );
    // Nothing was persisted by editing the draft.
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.close_behavior, "ask");
    assert!(!cur.auto_start);
    assert_eq!(cur.hotkey_save, "F8");
}

#[test]
fn settings_v2_open_reflects_non_default_persisted_values() {
    let mut h = Harness::with_profile("v2-nondefault");
    let base = AppSettings {
        close_behavior: "exit".to_string(),
        auto_start: true,
        hotkey_save: "F7".to_string(),
        hotkey_star_save: "Ctrl+Shift+F7".to_string(),
        hotkey_restore: "F10".to_string(),
        hotkey_toggle_window: "Alt+G".to_string(),
        ..AppSettings::default()
    };
    h.m()
        .service()
        .apply_settings(&base, false)
        .expect("seed settings");
    assert!(h.mm().open_settings());
    let m = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(m.initial_close_behavior, "exit");
    assert_eq!(m.initial_auto_start, true);
    assert_eq!(m.initial_hotkey_save, "F7");
    assert_eq!(m.initial_hotkey_star_save, "Ctrl+Shift+F7");
    assert_eq!(m.initial_hotkey_restore, "F10");
    assert_eq!(m.initial_hotkey_toggle_window, "Alt+G");
    assert!(!m.is_dirty());
    assert_eq!(
        h.m().hotkey_bindings(),
        [
            "F7".to_string(),
            "Ctrl+Shift+F7".to_string(),
            "F10".to_string(),
            "Alt+G".to_string()
        ]
    );
}

// ===========================================================================
// Settings v2 — validation / save / discard / prune
// ===========================================================================

#[test]
fn settings_v2_close_behavior_and_auto_start_validate_and_persist() {
    let mut h = Harness::with_profile("v2-save-close");
    assert!(h.mm().open_settings());
    // Invalid close behaviour is rejected by the core preview with a readable
    // message; draft intact, nothing persisted.
    assert!(h.mm().set_close_behavior_draft("bogus"));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Failed(_)));
    let modal = h
        .m()
        .state
        .settings_modal
        .as_ref()
        .expect("modal stays open");
    assert!(
        modal.errors.iter().any(|e| e.contains("关闭行为")),
        "{:?}",
        modal.errors
    );
    assert_eq!(modal.draft.close_behavior, "bogus");
    assert_eq!(h.m().state.settings.close_behavior, "ask");
    assert_eq!(h.m().service().settings().unwrap().close_behavior, "ask");

    // Valid values save atomically and update state.settings.
    assert!(h.mm().set_close_behavior_draft("tray"));
    assert!(h.mm().set_auto_start_draft(true));
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    assert!(h.m().state.settings_modal.is_none());
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.close_behavior, "tray");
    assert!(cur.auto_start);
    assert_eq!(h.m().state.settings.close_behavior, "tray");
    assert!(h.m().state.settings.auto_start);
    // Other fields stay untouched.
    assert_eq!(cur.interval_minutes, 10);
    assert_eq!(cur.max_keep, 30);
    assert_eq!(cur.hotkey_save, "F8");
    assert_eq!(
        h.m().state.toast.as_ref().map(|t| t.text.as_str()),
        Some("设置已保存")
    );
}

#[test]
fn settings_v2_hotkey_capture_success_canonicalizes_and_clears_capture() {
    let mut h = Harness::with_profile("v2-capture-ok");
    assert!(h.mm().open_settings());
    assert!(h.mm().begin_hotkey_capture(HotkeyField::StarSave));
    assert!(h.m().is_settings_capturing());
    assert_eq!(h.m().state.hotkey_capture, Some(HotkeyField::StarSave));

    // Lowercase / spaces / modifier order are normalized through the core
    // parser's Display form.
    let res = h
        .mm()
        .apply_hotkey_capture(HotkeyField::StarSave, "  ctrl + alt + f11 ");
    assert!(res.is_ok(), "res: {res:?}");
    assert!(!h.m().is_settings_capturing());
    assert!(h.m().state.hotkey_capture_error.is_none());
    {
        let m = h.m().state.settings_modal.as_ref().unwrap();
        assert_eq!(m.draft.hotkey_star_save, "Ctrl+Alt+F11");
        assert_eq!(m.dirty_fields(), vec![SettingsField::HotkeyStarSave]);
        assert!(m.errors.is_empty());
    }
    // Not persisted until 保存.
    assert_eq!(
        h.m().service().settings().unwrap().hotkey_star_save,
        "Shift+F8"
    );

    // Modify a second field and save: both bindings persist.
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Save));
    assert!(h.mm().apply_hotkey_capture(HotkeyField::Save, "F7").is_ok());
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.hotkey_save, "F7");
    assert_eq!(cur.hotkey_star_save, "Ctrl+Alt+F11");
    assert_eq!(cur.hotkey_restore, "F9");
    assert_eq!(cur.hotkey_toggle_window, "Alt+E");
    assert_eq!(
        h.m().hotkey_bindings(),
        [
            "F7".to_string(),
            "Ctrl+Alt+F11".to_string(),
            "F9".to_string(),
            "Alt+E".to_string()
        ]
    );
}

#[test]
fn settings_v2_hotkey_capture_rejects_duplicate_reserved_and_invalid() {
    let mut h = Harness::with_profile("v2-capture-reject");
    assert!(h.mm().open_settings());
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Restore));
    let before = h.m().state.settings_modal.as_ref().unwrap().draft.clone();

    // Duplicate of another action (F8 = 保存当前存档).
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, "F8")
        .expect_err("duplicate must be rejected");
    assert!(err.contains("重复"), "err: {err}");
    assert_eq!(h.m().state.hotkey_capture, Some(HotkeyField::Restore));
    assert_eq!(
        h.m().state.hotkey_capture_error.as_deref(),
        Some(err.as_str())
    );
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_restore,
        "F9"
    );
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_save,
        before.hotkey_save
    );

    // Duplicate with different case/whitespace/modifier order is still a dup.
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, " alt + e ")
        .expect_err("duplicate of toggle window");
    assert!(err.contains("重复"), "err: {err}");
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_restore,
        "F9"
    );

    // Reserved system key.
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, "Escape")
        .expect_err("reserved key must be rejected");
    assert!(err.contains("保留"), "err: {err}");
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, "Alt+F4")
        .expect_err("Alt+F4 must be rejected");
    assert!(err.contains("保留"), "err: {err}");
    // Unparseable input.
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, "Ctrl+")
        .expect_err("invalid combination must be rejected");
    assert!(err.contains("无效"), "err: {err}");
    // Empty capture.
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Restore, "   ")
        .expect_err("empty binding must be rejected");
    assert!(err.contains("不能为空"), "err: {err}");
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_restore,
        "F9"
    );
    assert_eq!(h.m().state.hotkey_capture, Some(HotkeyField::Restore));

    // A valid replacement clears the error + capture and updates only this field.
    assert!(
        h.mm()
            .apply_hotkey_capture(HotkeyField::Restore, "F10")
            .is_ok()
    );
    assert!(!h.m().is_settings_capturing());
    assert!(h.m().state.hotkey_capture_error.is_none());
    let m = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(m.draft.hotkey_restore, "F10");
    assert_eq!(m.draft.hotkey_save, before.hotkey_save);
    assert_eq!(m.draft.hotkey_star_save, before.hotkey_star_save);
    assert_eq!(m.draft.hotkey_toggle_window, before.hotkey_toggle_window);
}

#[test]
fn settings_v2_hotkey_capture_cancel_keeps_draft_and_guards_flow() {
    let mut h = Harness::with_profile("v2-capture-cancel");
    // No modal: capture/apply cannot start.
    assert!(!h.mm().begin_hotkey_capture(HotkeyField::Save));
    assert!(!h.mm().cancel_hotkey_capture());
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Save, "F7")
        .expect_err("no settings modal");
    assert!(err.contains("设置未打开"), "err: {err}");
    assert!(h.m().state.hotkey_capture_error.is_some());
    assert!(
        h.mm().cancel_hotkey_capture(),
        "stale capture error is cleared"
    );

    assert!(h.mm().open_settings());
    // Apply without beginning a capture is refused and does not change the draft.
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::Save, "F7")
        .expect_err("capture must be active");
    assert!(err.contains("修改"), "err: {err}");
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_save,
        "F8"
    );
    assert!(h.mm().cancel_hotkey_capture());

    // Capture for one field cannot be applied to another.
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Save));
    // While capturing, every other draft edit is refused (the UI also disables
    // those controls; the model is the backstop).
    assert!(!h.mm().set_auto_backup_draft(false));
    assert!(!h.mm().set_close_behavior_draft("exit"));
    assert!(!h.mm().set_auto_start_draft(true));
    assert!(!h.mm().set_interval_draft(5));
    assert!(!h.mm().set_max_keep_draft(5));
    assert!(!h.mm().set_hotkey_draft(HotkeyField::Restore, "F10"));
    {
        let m = h.m().state.settings_modal.as_ref().unwrap();
        assert!(m.draft.auto_backup_enabled);
        assert_eq!(m.draft.close_behavior, "ask");
        assert!(!m.draft.auto_start);
        assert_eq!(m.draft.interval_minutes, 10);
        assert_eq!(m.draft.max_keep, 30);
        assert_eq!(m.draft.hotkey_restore, "F9");
    }
    assert!(h.m().state.hotkey_capture_error.is_none());
    let err = h
        .mm()
        .apply_hotkey_capture(HotkeyField::StarSave, "F12")
        .expect_err("wrong field");
    assert!(err.contains("其他快捷键"), "err: {err}");
    assert_eq!(h.m().state.hotkey_capture, Some(HotkeyField::Save));
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_star_save,
        "Shift+F8"
    );

    // Cancel keeps the draft untouched, clears capture + error, modal stays open.
    assert!(h.mm().cancel_hotkey_capture());
    assert!(!h.m().is_settings_capturing());
    assert!(h.m().state.hotkey_capture_error.is_none());
    assert!(h.m().state.settings_modal.is_some());
    let m = h.m().state.settings_modal.as_ref().unwrap();
    assert_eq!(m.draft.hotkey_save, "F8");
    assert!(!m.is_dirty());
    // Cancelling again is a no-op.
    assert!(!h.mm().cancel_hotkey_capture());
    // A second begin on a clean modal works (begin resets old state).
    assert!(h.mm().begin_hotkey_capture(HotkeyField::ToggleWindow));
    assert!(
        h.mm()
            .apply_hotkey_capture(HotkeyField::ToggleWindow, "Alt+G")
            .is_ok()
    );
    assert_eq!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .draft
            .hotkey_toggle_window,
        "Alt+G"
    );
}

#[test]
fn settings_v2_save_refuses_while_capturing_and_close_cancels_capture() {
    let mut h = Harness::with_profile("v2-capture-save");
    assert!(h.mm().open_settings());
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Restore));

    // 保存 while capturing: Failed, readable inline error, nothing persisted,
    // capture row stays open.
    let out = h.mm().save_settings();
    let err = match out {
        SettingsSaveOutcome::Failed(e) => e,
        other => panic!("expected Failed, got {other:?}"),
    };
    assert_eq!(err.kind, ErrorKind::SettingsInvalid);
    assert!(
        err.message.contains("请先完成快捷键捕获或按 Esc 取消"),
        "{}",
        err.message
    );
    {
        let m = h
            .m()
            .state
            .settings_modal
            .as_ref()
            .expect("modal stays open");
        assert_eq!(
            m.errors,
            vec!["请先完成快捷键捕获或按 Esc 取消".to_string()]
        );
    }
    assert!(h.m().is_settings_capturing());
    assert_eq!(h.m().service().settings().unwrap().hotkey_restore, "F9");

    // Esc / 关闭 while capturing only cancels the capture row; modal stays open.
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.is_some());
    assert!(!h.m().is_settings_capturing());
    assert!(h.m().state.hotkey_capture_error.is_none());

    // After a valid capture the save proceeds normally.
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Restore));
    assert!(
        h.mm()
            .apply_hotkey_capture(HotkeyField::Restore, "F10")
            .is_ok()
    );
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    assert_eq!(h.m().service().settings().unwrap().hotkey_restore, "F10");
    assert!(h.m().state.settings_modal.is_none());
    assert!(!h.m().is_settings_capturing());
}

#[test]
fn settings_v2_direct_invalid_hotkey_drafts_rejected_on_save() {
    let mut h = Harness::with_profile("v2-save-invalid-hotkey");
    assert!(h.mm().open_settings());

    // Reserved key: core preview_settings would only check empty/duplicate, so
    // the model's validate_hotkeys merge must catch it.
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "Escape"));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Failed(_)));
    {
        let m = h.m().state.settings_modal.as_ref().unwrap();
        assert!(
            m.errors
                .iter()
                .any(|e| e.contains("保留") && e.contains("还原")),
            "errors: {:?}",
            m.errors
        );
        assert_eq!(m.draft.hotkey_restore, "Escape");
    }
    assert_eq!(h.m().service().settings().unwrap().hotkey_restore, "F9");
    assert_eq!(h.m().state.busy, Busy::Idle);

    // Duplicate: exactly one readable duplicate error (not the core preview's
    // different wording on top).
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "F8"));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Failed(_)));
    {
        let m = h.m().state.settings_modal.as_ref().unwrap();
        let dups: Vec<_> = m.errors.iter().filter(|e| e.contains("重复")).collect();
        assert_eq!(dups.len(), 1, "errors: {:?}", m.errors);
        assert!(dups[0].contains("F8"), "{:?}", dups[0]);
    }
    assert_eq!(h.m().service().settings().unwrap().hotkey_restore, "F9");

    // Garbage string.
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "请按快捷键"));
    let out = h.mm().save_settings();
    assert!(matches!(out, SettingsSaveOutcome::Failed(_)));
    let m = h.m().state.settings_modal.as_ref().unwrap();
    assert!(
        m.errors.iter().any(|e| e.contains("无效")),
        "errors: {:?}",
        m.errors
    );

    // Fixing the binding clears the errors and saves.
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "F10"));
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    assert_eq!(h.m().service().settings().unwrap().hotkey_restore, "F10");
}

#[test]
fn settings_v2_discard_prompt_covers_new_fields() {
    let mut h = Harness::with_profile("v2-discard");
    assert!(h.mm().open_settings());
    assert!(h.mm().set_auto_start_draft(true));
    assert!(h.m().is_settings_dirty());

    // Closing a dirty v2 draft asks first.
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(h.mm().cancel_discard_settings());
    assert!(h.m().state.settings_modal.is_some());
    assert!(!h.m().state.settings_modal.as_ref().unwrap().confirm_discard);

    // Reverting the only change clears dirty and the discard prompt.
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(h.mm().set_auto_start_draft(false));
    assert!(!h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(!h.m().is_settings_dirty());

    // A hotkey-only change also triggers the discard prompt and 放弃 closes
    // without persisting.
    assert!(h.mm().set_hotkey_draft(HotkeyField::Save, "F7"));
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(h.mm().force_close_settings());
    assert!(h.m().state.settings_modal.is_none());
    assert_eq!(h.m().service().settings().unwrap().hotkey_save, "F8");
    assert!(h.m().state.toast.is_none(), "discard shows no save toast");
}

#[test]
fn settings_v2_prune_confirmation_carries_new_fields() {
    let mut h = Harness::with_profile("v2-prune");
    // Three unstarred auto snapshots; max_keep=1 would prune two.
    h.seed_snapshot(&Harness::key(), "自动 1", "", "auto", false, 11);
    h.clock.advance(10);
    h.seed_snapshot(&Harness::key(), "自动 2", "", "auto", false, 12);
    h.clock.advance(10);
    h.seed_snapshot(&Harness::key(), "自动 3", "", "auto", false, 13);
    h.refresh();
    assert_eq!(h.m().state.view_inputs.active.len(), 3);

    assert!(h.mm().open_settings());
    assert!(h.mm().set_max_keep_draft(1));
    assert!(h.mm().set_close_behavior_draft("exit"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::Save, "F7"));

    // First 保存 only asks for the prune confirmation: nothing persisted yet.
    let out = h.mm().save_settings();
    let preview = match out {
        SettingsSaveOutcome::NeedsPruneConfirm(p) => p,
        other => panic!("expected NeedsPruneConfirm, got {other:?}"),
    };
    assert_eq!(preview.total_prune, 2);
    assert!(h.m().state.settings_modal.is_some());
    assert!(
        h.m()
            .state
            .settings_modal
            .as_ref()
            .unwrap()
            .confirm_prune
            .is_some()
    );
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.max_keep, 30);
    assert_eq!(cur.close_behavior, "ask");
    assert_eq!(cur.hotkey_save, "F8");

    // Confirm: settings (incl. new v2 fields) are saved, old auto rows pruned.
    let out = h.mm().confirm_settings_prune();
    assert!(out.is_saved(), "outcome: {out:?}");
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.max_keep, 1);
    assert_eq!(cur.close_behavior, "exit");
    assert_eq!(cur.hotkey_save, "F7");
    assert_eq!(h.m().state.settings.close_behavior, "exit");
    assert_eq!(h.m().state.settings.hotkey_save, "F7");
    assert!(h.m().state.settings_modal.is_none());
    assert_eq!(h.m().state.view_inputs.active.len(), 1);
    assert!(h.m().state.auto.retrying == false);
}

// ===========================================================================
// US-59 close confirmation
// ===========================================================================

#[test]
fn close_confirm_open_idempotent_toggle_cancel_preserves_state() {
    let mut h = Harness::with_profile("close-open");
    let _id = h.model_save(21, false);
    let selected_before = h.m().selected_id();
    h.mm().show_notice("后台任务完成", ToastTone::Info);
    let toast_before = h.m().state.toast.clone();
    let view_before = h.m().state.view.query.clone();
    assert!(h.m().state.close_confirm.is_none());
    assert!(!h.m().is_close_confirm_open());
    assert!(h.mm().close_choice_action(CloseChoice::Cancel).is_none());

    assert!(h.mm().open_close_confirm());
    assert!(h.m().is_close_confirm_open());
    assert_eq!(
        h.m().state.close_confirm,
        Some(CloseConfirmState { remember: false })
    );
    // Other state is preserved (selection, toast, view, no modal flags added).
    assert_eq!(h.m().selected_id(), selected_before);
    assert_eq!(h.m().state.toast, toast_before);
    assert_eq!(h.m().state.view.query, view_before);

    // Opening again is idempotent and does not reset the checkbox.
    assert!(h.mm().toggle_close_remember());
    assert_eq!(
        h.m().state.close_confirm,
        Some(CloseConfirmState { remember: true })
    );
    assert!(!h.mm().open_close_confirm());
    assert_eq!(
        h.m().state.close_confirm,
        Some(CloseConfirmState { remember: true })
    );
    assert!(h.mm().toggle_close_remember());
    assert_eq!(
        h.m().state.close_confirm,
        Some(CloseConfirmState { remember: false })
    );

    // Cancel clears the dialog and leaves everything else alone.
    assert!(h.mm().cancel_close_confirm());
    assert!(!h.m().is_close_confirm_open());
    assert!(!h.mm().cancel_close_confirm());
    assert!(!h.mm().toggle_close_remember());
    assert_eq!(h.m().state.toast, toast_before);
    assert_eq!(h.m().selected_id(), selected_before);
}

#[test]
fn close_confirm_choice_action_matrix() {
    let mut h = Harness::with_profile("close-choice");
    // Not open -> no resolution.
    assert!(h.mm().close_choice_action(CloseChoice::Exit).is_none());

    assert!(h.mm().open_close_confirm());
    // Cancel: stay in the window (Ask means "do not re-open"), never persist.
    let r = h
        .mm()
        .close_choice_action(CloseChoice::Cancel)
        .expect("open");
    assert_eq!(r.action, CloseDecision::Ask);
    assert_eq!(r.persist_behavior, None);
    assert!(r.stays_open());

    // remember=false: tray/exit act but do NOT persist the behaviour.
    let r = h
        .mm()
        .close_choice_action(CloseChoice::MinimizeToTray)
        .expect("open");
    assert_eq!(r.action, CloseDecision::HideToTray);
    assert_eq!(r.persist_behavior, None);
    assert!(r.hides_to_tray());
    let r = h.mm().close_choice_action(CloseChoice::Exit).expect("open");
    assert_eq!(r.action, CloseDecision::Exit);
    assert_eq!(r.persist_behavior, None);
    assert!(r.should_exit());

    // remember=true: tray/exit also persist the matching behaviour; Cancel still
    // never persists.
    assert!(h.mm().toggle_close_remember());
    let r = h
        .mm()
        .close_choice_action(CloseChoice::MinimizeToTray)
        .expect("open");
    assert_eq!(r.action, CloseDecision::HideToTray);
    assert_eq!(r.persist_behavior, Some(CloseBehavior::Tray));
    let r = h.mm().close_choice_action(CloseChoice::Exit).expect("open");
    assert_eq!(r.action, CloseDecision::Exit);
    assert_eq!(r.persist_behavior, Some(CloseBehavior::Exit));
    let r = h
        .mm()
        .close_choice_action(CloseChoice::Cancel)
        .expect("open");
    assert_eq!(r.action, CloseDecision::Ask);
    assert_eq!(r.persist_behavior, None);

    // The model itself never writes settings/registry from close_choice_action.
    let cur = h.m().service().settings().unwrap();
    assert_eq!(cur.close_behavior, "ask");
    assert!(!cur.auto_start);
}

#[test]
fn close_confirm_refuses_to_stack_on_other_overlays() {
    let mut h = Harness::with_profile("close-guard");

    // Settings modal open -> no close confirm on top of it.
    assert!(h.mm().open_settings());
    assert!(!h.mm().open_close_confirm());
    assert!(h.m().state.close_confirm.is_none());
    assert!(h.mm().force_close_settings());

    // Shortcut help open -> refused; still refused while help overlays settings.
    assert!(h.mm().open_shortcut_help());
    assert!(!h.mm().open_close_confirm());
    assert!(h.mm().close_shortcut_help());

    // Profile menu open -> refused.
    assert!(h.mm().toggle_profile_menu());
    assert!(!h.mm().open_close_confirm());
    assert!(h.mm().close_profile_menu());

    // Hotkey capture is inside settings; close confirm cannot stack there.
    assert!(h.mm().open_settings());
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Save));
    assert!(!h.mm().open_close_confirm());
    assert!(h.mm().cancel_hotkey_capture());
    assert!(h.mm().force_close_settings());

    // With everything closed it opens normally.
    assert!(h.mm().open_close_confirm());
    assert!(h.mm().cancel_close_confirm());
}

// ===========================================================================
// US-63 F9 target / hint
// ===========================================================================

#[test]
fn latest_target_ignores_view_filter_search_and_excludes_deleted_and_restore_points() {
    let mut h = Harness::with_profile("latest-excl");
    h.clock.set(T0 + 100);
    let old = h.seed_snapshot(&Harness::key(), "旧手动", "", "manual", false, 31);
    h.clock.advance(10);
    let auto = h.seed_snapshot(&Harness::key(), "最新自动", "", "auto", true, 32);
    h.clock.advance(10);
    let rp = h.seed_rp(&Harness::key(), 33); // newest row, but pre_restore
    h.clock.advance(10);
    let deleted = h.seed_snapshot(&Harness::key(), "已删除", "", "manual", false, 34);
    h.soft_delete(deleted.id);
    h.refresh();

    assert_eq!(rp.category, "pre_restore");
    let latest = h.m().latest_visible_restore_target().expect("a target");
    assert_eq!(latest.id, auto.id, "latest visible non-deleted non-RP row");
    assert_eq!(latest.title, "最新自动");
    assert!(latest.id != old.id && latest.id != rp.id && latest.id != deleted.id);

    // View/filter/search never change the F9 target: recycle bin, Starred tab,
    // a query that matches nothing, and manual-only filter all still yield `auto`.
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert_eq!(h.m().latest_visible_restore_target().unwrap().id, auto.id);
    assert!(h.mm().set_view(ViewKind::All));
    assert!(h.mm().set_type_filter(TypeFilter::Manual));
    assert_eq!(h.m().latest_visible_restore_target().unwrap().id, auto.id);
    assert!(h.mm().set_query("完全不匹配的搜索词"));
    assert!(h.m().state.output.items.is_empty(), "search hides all rows");
    assert_eq!(h.m().latest_visible_restore_target().unwrap().id, auto.id);
    assert!(h.mm().set_type_filter(TypeFilter::Auto));
    assert_eq!(h.m().latest_visible_restore_target().unwrap().id, auto.id);
}

#[test]
fn latest_target_tie_breaks_on_id_and_is_none_without_visible_rows() {
    let mut h = Harness::with_profile("latest-tie");
    assert!(
        h.m().latest_visible_restore_target().is_none(),
        "no snapshots"
    );

    // Same created_at: higher id wins.
    h.seed_snapshot(&Harness::key(), "同刻 A", "", "manual", false, 41);
    h.seed_snapshot(&Harness::key(), "同刻 B", "", "manual", false, 42);
    h.refresh();
    let latest = h.m().latest_visible_restore_target().expect("target");
    assert_eq!(latest.title, "同刻 B");

    // Only a restore point + a deleted row -> no visible target.
    let mut only_rp = Harness::with_profile("latest-rp-only");
    only_rp.seed_rp(&Harness::key(), 43);
    only_rp.clock.advance(5);
    let del = only_rp.seed_snapshot(&Harness::key(), "已删除", "", "manual", false, 44);
    only_rp.soft_delete(del.id);
    only_rp.refresh();
    assert!(only_rp.m().latest_visible_restore_target().is_none());

    // No active profile at all -> None.
    let mut empty = Harness::new("latest-no-profile");
    empty.open();
    assert!(empty.m().state.active_profile.is_none());
    assert!(empty.m().latest_visible_restore_target().is_none());
}

#[test]
fn f9_first_hint_toast_subtitle_clear_and_replacement() {
    let mut h = Harness::with_profile("f9-hint");
    let text = h.mm().show_f9_first_hint("2026-12-21 10:00 · 最新自动");
    assert_eq!(text, "再按一次 F9 确认还原");
    let toast = h.m().state.toast.clone().expect("hint toast");
    assert_eq!(toast.text, "再按一次 F9 确认还原");
    assert_eq!(toast.tone, ToastTone::Info);
    assert_eq!(toast.action, None, "hint must not carry an action");
    assert_eq!(toast.duration_ms, TOAST_DURATION_MS);
    assert_eq!(
        toast.subtitle.as_deref(),
        Some("目标：2026-12-21 10:00 · 最新自动")
    );
    // No dialog is opened and the previous inspector/selection is untouched.
    assert!(h.m().state.settings_modal.is_none());
    assert!(h.m().state.close_confirm.is_none());
    assert!(h.m().state.lightbox.is_none());

    // Empty label -> no subtitle.
    let _ = h.mm().show_f9_first_hint("   ");
    assert_eq!(h.m().state.toast.as_ref().unwrap().subtitle, None);

    // clear_f9_hint removes the hint only while it is still the visible toast.
    assert!(h.mm().clear_f9_hint());
    assert!(h.m().state.toast.is_none());
    assert!(!h.mm().clear_f9_hint());

    let _ = h.mm().show_f9_first_hint("目标 A");
    let hint_token = h.m().state.toast.as_ref().unwrap().token;
    // A newer toast replaces the hint; clear_f9_hint must not remove it.
    h.mm().show_notice("保存成功", ToastTone::Success);
    let notice = h.m().state.toast.clone().expect("notice");
    assert_ne!(notice.token, hint_token);
    assert_eq!(notice.text, "保存成功");
    assert_eq!(notice.subtitle, None);
    assert!(!h.mm().clear_f9_hint(), "old hint token no longer matches");
    assert_eq!(
        h.m().state.toast.as_ref().map(|t| t.text.as_str()),
        Some("保存成功")
    );
}

#[test]
fn f9_hint_then_second_press_opens_confirm_without_writing_save() {
    let mut h = Harness::with_profile("f9-confirm");
    let id = h.model_save(51, false);
    let before = fs::read(h.save_path(&Harness::key())).expect("save exists");
    h.clock.advance(5);
    // A newer auto snapshot exists, but F9's target is still the newest visible.
    let auto = h.seed_snapshot(&Harness::key(), "自动备份", "", "auto", false, 52);
    h.refresh();
    assert_eq!(h.m().latest_visible_restore_target().unwrap().id, auto.id);

    // First press: hint only, no inspector change.
    let _ = h.mm().show_f9_first_hint("自动备份");
    assert!(h.m().state.inspector.is_detail());
    assert!(h.m().state.toast.is_some());

    // Second press (app funnels this through begin_restore_confirm_for_latest):
    let job = h
        .mm()
        .begin_restore_confirm_for_latest()
        .expect("preview job for latest target");
    assert_eq!(job.target_id, auto.id);
    assert_eq!(job.key, Harness::key());
    // Preview is read-only; still Confirm loading until finish_restore_preview.
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));
    assert_eq!(h.m().state.busy, Busy::Idle);
    let result = h.m().service().preview_restore(&job.key, job.target_id);
    assert!(
        h.mm().finish_restore_preview(job, result),
        "preview succeeds"
    );
    let confirm = h.m().confirm_state().expect("confirm page");
    assert_eq!(confirm.target_id, auto.id);
    assert!(!confirm.loading);
    assert!(confirm.confirm.is_some(), "ready to confirm");
    // Nothing was written: the live save is byte-identical.
    let after = fs::read(h.save_path(&Harness::key())).expect("save exists");
    assert_eq!(
        before, after,
        "opening the confirm page must not write the save"
    );

    // On the confirm page (non-detail inspector) a global F9 needs bringing the
    // window to front only: the helper refuses to replace it.
    assert!(h.m().f9_confirm_blocked());
    assert!(h.m().has_blocking_dialog_for_global_action());
    assert!(h.mm().begin_restore_confirm_for_latest().is_none());
    assert_eq!(h.m().confirm_state().unwrap().target_id, auto.id);

    // Cancel returns to Detail; clear_f9_hint is a no-op for the old hint (the
    // second press replaced it via preview start / app handling).
    assert!(h.mm().cancel_confirm());
    assert!(h.m().state.inspector.is_detail());
    let _ = id;
}

// ===========================================================================
// US-62 tray recent items
// ===========================================================================

#[test]
fn tray_recent_items_newest_three_note_star_and_exclusions() {
    let mut h = Harness::with_profile("tray-recent");
    h.clock.set(T0 + 100);
    let _t1 = h.seed_snapshot(&Harness::key(), "旧一", "", "manual", false, 61);
    h.clock.advance(10);
    let starred = h.seed_snapshot(&Harness::key(), "旧二", "", "manual", true, 62);
    h.clock.advance(10);
    let noted = h.seed_snapshot(&Harness::key(), "原题", "今日备注", "launch", false, 63);
    h.clock.advance(10);
    let rp = h.seed_rp(&Harness::key(), 64);
    h.clock.advance(10);
    let deleted = h.seed_snapshot(&Harness::key(), "已删除", "", "manual", false, 65);
    h.soft_delete(deleted.id);
    h.clock.advance(10);
    let newest = h.seed_snapshot(&Harness::key(), "最新手动", "", "exit", false, 66);
    h.refresh();

    let items = h.m().tray_recent_items();
    assert_eq!(items.len(), 3, "at most recent 3");
    let ids: Vec<i64> = items.iter().map(|i| i.snapshot_id).collect();
    assert_eq!(ids, vec![newest.id, noted.id, starred.id]);
    assert!(items.iter().all(|i| i.enabled));
    assert!(
        items
            .iter()
            .all(|i| i.profile_key == (SID.to_string(), FILE.to_string()))
    );

    // Title prefers a non-empty note; starred gets the ★ prefix; time is HH:MM.
    let hhmm = |secs: i64| desktop::format_hhmm_utc(secs);
    assert_eq!(
        items[0].label,
        format!("{} · 最新手动", hhmm(newest.created_at))
    );
    assert_eq!(
        items[1].label,
        format!("{} · 今日备注", hhmm(noted.created_at))
    );
    assert_eq!(
        items[2].label,
        format!("★ {} · 旧二", hhmm(starred.created_at))
    );
    assert!(!items.iter().any(|i| i.snapshot_id == deleted.id));
    assert!(!items.iter().any(|i| i.snapshot_id == rp.id));

    // Tray list is independent of the current view/filter/search.
    assert!(h.mm().set_view(ViewKind::Recycle));
    assert!(h.mm().set_query("不匹配"));
    assert_eq!(
        h.m()
            .tray_recent_items()
            .iter()
            .map(|i| i.snapshot_id)
            .collect::<Vec<_>>(),
        ids
    );

    // build_tray_view on the same inputs agrees, and save/star stay possible
    // for an on-disk profile (US-62) and follow hotkeys + visibility.
    let (active, rows) = h.m().tray_view_inputs();
    let view = desktop::build_tray_view(active.as_ref(), &rows, desktop::TRAY_RECENT_LIMIT);
    assert!(view.can_save && view.can_star_save && view.can_recent);
    assert_eq!(view.recent.len(), 3);
    assert_eq!(view.recent[0].snapshot_id, newest.id);
    let view = view.with_main_visible(true).with_hotkeys("F8", "Shift+F8");
    assert_eq!(view.show_label, "隐藏主窗口");
    assert_eq!(view.save_label, "保存当前存档（F8）");
    assert_eq!(view.star_save_label, "收藏保存（Shift+F8）");
}

#[test]
fn tray_recent_items_save_gate_and_current_profile_only() {
    // Empty profile (no snapshots): recent empty, save still allowed on disk.
    let empty = Harness::with_profile("tray-empty");
    assert!(empty.m().tray_recent_items().is_empty());
    let (active, rows) = empty.m().tray_view_inputs();
    let view = desktop::build_tray_view(active.as_ref(), &rows, desktop::TRAY_RECENT_LIMIT);
    assert!(view.recent.is_empty());
    assert!(!view.can_recent);
    assert!(
        view.can_save && view.can_star_save,
        "first save must be possible"
    );

    // Two profiles: recent items only ever come from the active profile.
    let mut h = Harness::new("tray-profiles");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert!(h.mm().select_profile(&Harness::key()));
    h.clock.set(T0 + 200);
    let k1 = h.seed_snapshot(&Harness::key(), "档案一", "", "manual", false, 71);
    h.clock.advance(10);
    let k2 = h.seed_snapshot(&Harness::key2(), "档案二", "", "manual", false, 72);
    h.refresh();
    let items = h.m().tray_recent_items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].snapshot_id, k1.id);
    assert!(items.iter().all(|i| i.profile_key.0 == SID));

    assert!(h.mm().select_profile(&Harness::key2()));
    let items = h.m().tray_recent_items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].snapshot_id, k2.id);
    assert!(items.iter().all(|i| i.profile_key.0 == SID2));
    assert!(items[0].label.ends_with("· 档案二"), "{}", items[0].label);

    // Vault-only active profile (live save removed): recent rows remain, but
    // save/star-save are disabled because there is nothing on disk to read.
    h.remove_save(&Harness::key2());
    h.refresh();
    assert!(
        !h.m()
            .state
            .active_profile
            .as_ref()
            .map(|p| p.on_disk)
            .unwrap_or(false),
        "profile should now be vault-only"
    );
    let (active, rows) = h.m().tray_view_inputs();
    let view = desktop::build_tray_view(active.as_ref(), &rows, desktop::TRAY_RECENT_LIMIT);
    assert!(!view.can_save && !view.can_star_save);
    assert_eq!(view.recent.len(), 1);
    assert_eq!(view.recent[0].snapshot_id, k2.id);
}

// ===========================================================================
// Shortcut help
// ===========================================================================

#[test]
fn shortcut_help_open_close_and_guards() {
    let mut h = Harness::with_profile("help-open");
    assert!(!h.m().state.shortcut_help_open);
    assert!(h.m().state.hotkey_capture.is_none());
    assert!(!h.mm().close_shortcut_help());

    // From the main window (non-input, non-modal) it opens and closes.
    assert!(h.mm().open_shortcut_help());
    assert!(h.m().state.shortcut_help_open);
    assert!(!h.mm().open_shortcut_help(), "already open");
    assert!(h.mm().close_shortcut_help());
    assert!(!h.m().state.shortcut_help_open);

    // Allowed on top of the settings modal (its 快捷键帮助 button).
    assert!(h.mm().open_settings());
    assert!(h.mm().open_shortcut_help());
    assert!(h.m().state.shortcut_help_open);
    // Still a settings overlay underneath: closing help returns to settings.
    assert!(h.mm().close_shortcut_help());
    assert!(h.m().state.settings_modal.is_some());
    assert!(!h.m().state.shortcut_help_open);

    // Blocked while capturing a hotkey or while a nested prune/discard prompt is
    // up (they own the modal).
    assert!(h.mm().begin_hotkey_capture(HotkeyField::Save));
    assert!(!h.mm().open_shortcut_help());
    assert!(h.mm().cancel_hotkey_capture());
    assert!(h.mm().set_auto_start_draft(true));
    assert!(!h.mm().close_settings());
    assert!(h.m().state.settings_modal.as_ref().unwrap().confirm_discard);
    assert!(!h.mm().open_shortcut_help(), "discard prompt blocks help");
    assert!(h.mm().cancel_discard_settings());
    assert!(h.mm().force_close_settings());

    // Blocked while a note editor is open or the inspector is not Detail.
    let id = h.model_save(81, false);
    assert!(h.mm().begin_note_edit(id));
    assert!(!h.mm().open_shortcut_help());
    assert!(h.mm().cancel_note_edit());

    let _ = h.mm().show_f9_first_hint("目标");
    let job = h.mm().begin_restore_confirm_for_latest().expect("preview");
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));
    assert!(!h.mm().open_shortcut_help(), "confirm page is modal-like");
    // Clean up: cancel confirm, then help opens again.
    assert!(h.mm().cancel_confirm());
    let _ = job;
    assert!(h.mm().open_shortcut_help());
    assert!(h.mm().close_shortcut_help());

    // Blocked by the close confirmation dialog too.
    assert!(h.mm().open_close_confirm());
    assert!(!h.mm().open_shortcut_help());
    assert!(h.mm().cancel_close_confirm());
    assert!(h.mm().open_shortcut_help());
    assert!(h.mm().close_shortcut_help());
}

#[test]
fn shortcut_help_lines_and_bindings_follow_saved_settings() {
    let mut h = Harness::with_profile("help-lines");
    let lines = h.m().shortcut_help_lines();
    let joined = lines.join("\n");
    assert!(joined.contains("保存当前存档：F8"), "{joined}");
    assert!(joined.contains("保存并收藏：Shift+F8"), "{joined}");
    assert!(joined.contains("还原（3 秒内按两次）：F9"), "{joined}");
    assert!(joined.contains("显示/隐藏窗口：Alt+E"), "{joined}");
    assert!(joined.contains("3 秒内连按两次"), "{joined}");
    assert!(joined.contains("不直接写盘"), "{joined}");
    assert!(joined.contains("按 ?"), "{joined}");
    assert!(
        joined.contains("输入框") && joined.contains("非模态"),
        "{joined}"
    );

    // After saving new bindings the help text follows the persisted settings.
    assert!(h.mm().open_settings());
    assert!(h.mm().set_hotkey_draft(HotkeyField::Save, "F7"));
    assert!(h.mm().set_hotkey_draft(HotkeyField::Restore, "F10"));
    // While the draft is unsaved the help still shows the persisted bindings.
    assert!(h.mm().open_shortcut_help());
    let draft_help = h.m().shortcut_help_lines().join("\n");
    assert!(draft_help.contains("保存当前存档：F8"), "{draft_help}");
    assert!(h.mm().close_shortcut_help());
    let out = h.mm().save_settings();
    assert!(out.is_saved(), "outcome: {out:?}");
    let saved_help = h.m().shortcut_help_lines().join("\n");
    assert!(saved_help.contains("保存当前存档：F7"), "{saved_help}");
    assert!(
        saved_help.contains("还原（3 秒内按两次）：F10"),
        "{saved_help}"
    );
    assert!(saved_help.contains("3 秒内连按两次 F10"), "{saved_help}");
    assert_eq!(
        h.m().hotkey_bindings(),
        [
            "F7".to_string(),
            "Shift+F8".to_string(),
            "F10".to_string(),
            "Alt+E".to_string()
        ]
    );
}

// ===========================================================================
// Persistent integration warnings / auto-start echo
// ===========================================================================

#[test]
fn integration_warnings_persist_dedupe_dismiss_without_touching_banner() {
    let mut h = Harness::with_profile("warnings");
    assert!(h.m().state.integration_warnings.is_empty());
    let banner = Banner {
        tone: BannerTone::Warning,
        title: "运行提示".to_string(),
        message: "旧的启动提示".to_string(),
    };
    h.mm().state.banner = Some(banner.clone());

    let w1 = "全局热键注册失败：F8 已被其他程序占用。请在设置中更换快捷键；其它功能仍可使用。";
    let w2 = "系统托盘创建失败：无法添加托盘图标。窗口内操作不受影响。";
    assert!(h.mm().set_integration_warnings(vec![
        format!("  {w1}  "),
        "   ".to_string(),
        String::new(),
        w2.to_string(),
    ]));
    assert_eq!(
        h.m().state.integration_warnings,
        vec![w1.to_string(), w2.to_string()]
    );
    assert_eq!(
        h.m().state.banner,
        Some(banner.clone()),
        "normal banner untouched"
    );
    assert!(
        !h.mm()
            .set_integration_warnings(vec![w1.to_string(), w2.to_string()])
    );

    // add_integration_warning trims + dedupes; empty is ignored.
    assert!(!h.mm().add_integration_warning("  "));
    assert!(!h.mm().add_integration_warning(w1));
    assert!(
        h.mm()
            .add_integration_warning(" 自动备份重试提示写入失败（不影响备份） ")
    );
    assert_eq!(h.m().state.integration_warnings.len(), 3);

    // Dismiss clears only the integration warnings; the normal banner stays.
    assert!(h.mm().dismiss_integration_warnings());
    assert!(h.m().state.integration_warnings.is_empty());
    assert_eq!(h.m().state.banner, Some(banner));
    assert!(!h.mm().dismiss_integration_warnings());

    // Replacing with an empty list clears; non-empty replaces (not appends).
    assert!(h.mm().set_integration_warnings(vec!["A".to_string()]));
    assert!(h.mm().set_integration_warnings(vec!["B".to_string()]));
    assert_eq!(h.m().state.integration_warnings, vec!["B".to_string()]);
    assert!(h.mm().set_integration_warnings(Vec::new()));
    assert!(h.m().state.integration_warnings.is_empty());
}

#[test]
fn sync_actual_echo_updates_only_in_memory_settings() {
    let mut h = Harness::with_profile("sync-actual");
    assert!(!h.m().state.settings.auto_start);
    assert_eq!(h.m().state.settings.close_behavior, "ask");

    // Registry echo at startup: only state.settings changes (no DB write).
    assert!(h.mm().sync_auto_start_actual(true));
    assert!(h.m().state.settings.auto_start);
    assert!(
        !h.mm().sync_auto_start_actual(true),
        "same value -> no change"
    );
    assert!(
        !h.m().service().settings().unwrap().auto_start,
        "not persisted"
    );

    // 以后都这样 echo: only close_behavior changes (no DB write).
    assert!(h.mm().sync_close_behavior_actual("tray"));
    assert_eq!(h.m().state.settings.close_behavior, "tray");
    assert!(!h.mm().sync_close_behavior_actual("tray"));
    assert_eq!(h.m().service().settings().unwrap().close_behavior, "ask");

    // Other settings fields are never modified by either echo.
    assert!(h.m().state.settings.auto_backup_enabled);
    assert_eq!(h.m().state.settings.hotkey_save, "F8");

    // The echo is UI state only: nothing is persisted and the fields are not
    // touched by other edits. (The app persists the actual registry/close
    // choice through `set_auto_start_only` / `set_close_behavior_only` first;
    // opening settings later re-reads that persisted truth from the service.)
    let cur = h.m().service().settings().unwrap();
    assert!(!cur.auto_start);
    assert_eq!(cur.close_behavior, "ask");
    assert_eq!(h.m().state.settings.hotkey_save, "F8");
    assert_eq!(h.m().state.settings.interval_minutes, 10);
}

// ===========================================================================
// Tray recent / F9 target -> restore confirm (profile switch, US-82 guard)
// ===========================================================================

#[test]
fn open_restore_confirm_for_snapshot_switches_profile_and_guards_dialogs() {
    let mut h = Harness::new("recent-confirm");
    h.write_big(&Harness::key(), 1);
    h.write_big(&Harness::key2(), 2);
    h.open();
    assert!(h.mm().select_profile(&Harness::key()));
    let key2 = Harness::key2();
    let id1 = h.model_save(11, false);
    // Make a real (service) snapshot for profile 2, then switch the model back
    // to profile 1 so the tray-recent flow has to switch profiles itself.
    assert!(h.mm().select_profile(&key2));
    let target = h.model_save_on(&key2, 12, false);
    assert_eq!(h.m().state.active_key(), Some(key2.clone()));
    assert!(h.mm().select_profile(&Harness::key()));
    assert_eq!(h.m().state.active_key(), Some(Harness::key()));

    // US-82: a note editor blocks replacement; the helper returns None and the
    // editor stays open.
    assert!(h.mm().begin_note_edit(id1));
    assert!(
        h.mm()
            .open_restore_confirm_for_snapshot(target, &key2)
            .is_none()
    );
    assert!(h.m().state.note_editing.is_some());
    assert!(h.m().state.inspector.is_detail());
    assert!(h.mm().cancel_note_edit());

    // A dialog (settings) also blocks: only brings front (model refuses).
    assert!(h.mm().open_settings());
    assert!(
        h.mm()
            .open_restore_confirm_for_snapshot(target, &key2)
            .is_none()
    );
    assert!(h.m().state.settings_modal.is_some());
    assert!(h.mm().force_close_settings());

    // No blocking dialog: switch to the target's profile and start the normal
    // read-only preview (no write).
    let live2_before = fs::read(h.save_path(&key2)).expect("live save 2");
    let job = h
        .mm()
        .open_restore_confirm_for_snapshot(target, &key2)
        .expect("preview job");
    assert_eq!(job.target_id, target);
    assert_eq!(job.key, key2);
    assert_eq!(h.m().state.active_key(), Some(key2.clone()));
    assert!(matches!(h.m().state.inspector, Inspector::Confirm(_)));

    let result = h.m().service().preview_restore(&job.key, job.target_id);
    assert!(
        h.mm().finish_restore_preview(job, result),
        "preview succeeds"
    );
    let confirm = h.m().confirm_state().expect("confirm page");
    assert_eq!(confirm.target_id, target);
    assert!(confirm.confirm.is_some());
    let live2_after = fs::read(h.save_path(&key2)).expect("live save 2");
    assert_eq!(
        live2_before, live2_after,
        "confirm page never writes the live save"
    );
    assert!(h.mm().cancel_confirm());
}

#[test]
fn f9_quick_restore_writes_target_creates_restore_point_and_guards_busy_or_deleted() {
    let mut h = Harness::with_profile("f9-quick");
    let key = Harness::key();
    let target_id = h.model_save(71, false);
    let target_bytes = fs::read(h.save_path(&key)).expect("target bytes");

    // Mutate the live save so we can verify quick-restore overwrites it and
    // preserves the previous live bytes in a new pre_restore safety point.
    h.write_save(&key, &[99u8; 4096]);
    let mutated_bytes = fs::read(h.save_path(&key)).expect("mutated bytes");
    assert_ne!(target_bytes, mutated_bytes);

    // Blocked while a modal dialog owns focus.
    assert!(h.mm().open_settings());
    assert!(
        h.mm()
            .begin_quick_restore_for_snapshot(target_id, &key)
            .is_none()
    );
    assert!(h.mm().force_close_settings());

    // Start in-game silent quick restore: sets Busy::Restoring without opening
    // the confirmation preview page.
    let job = h
        .mm()
        .begin_quick_restore_for_snapshot(target_id, &key)
        .expect("quick restore job");
    assert_eq!(job.target_id, target_id);
    assert!(job.confirm.is_none());
    assert!(h.m().is_busy());
    // Refuses a concurrent second quick restore while busy.
    assert!(
        h.mm()
            .begin_quick_restore_for_snapshot(target_id, &key)
            .is_none()
    );

    let result = h
        .m()
        .service()
        .restore(&job.key, job.target_id, job.confirm.as_ref());
    assert!(matches!(
        h.mm().finish_restore(job, result),
        gracevault_app::model::RestoreFinish::Success
    ));
    assert!(!h.m().is_busy());
    assert_eq!(
        fs::read(h.save_path(&key)).expect("restored bytes"),
        target_bytes
    );
    // Automatic pre_restore safety snapshot must have been created.
    let success = h.m().success_state().expect("success state");
    assert!(success.bound_rp_id.is_some());
    // While inspector holds Success, global hotkeys are blocked until returned to Detail.
    assert!(h.m().has_blocking_dialog_for_global_action());
    assert!(h.mm().success_done());
    assert!(!h.m().has_blocking_dialog_for_global_action());

    // Deleted target is rejected.
    let del_id = h.model_save(105, false);
    assert!(h.mm().delete_snapshot(del_id));
    assert!(
        h.mm()
            .begin_quick_restore_for_snapshot(del_id, &key)
            .is_none()
    );
}

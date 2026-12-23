//! GPUI shell for Batch 2. Business state lives in `model::AppModel`; this
//! file owns GPUI concerns: input entities, focus handles, keyboard routing,
//! background jobs, toast timers, theme polling, image cache and sound.

use crate::ui;
use gracevault_app::b5_platform;
use gracevault_app::desktop;
use gracevault_app::model::{
    AppModel, AppSettings, AppState, Busy, CloseChoice, ContextMenuAction, ExportFinish, ExportJob,
    ExportStart, GameLaunchFinish, HotkeyField, Inspector, JournalFinish, JournalJob, PreviewJob,
    ProfileKey, RestoreFinish, RestoreJob, RestoreMode, SaveJob, SettingsSaveOutcome, ToastAction,
    ToastTone,
};
use gracevault_app::platform::{self, Chime};
use gracevault_app::theme::{self, Palette, ThemeChoice};
use gracevault_core::auto_backup::{
    detect_game_running, AutoAction, AutoAttemptResult, AutoBackupEngine, AutoBackupKind,
    AutoTickInputs,
};
use gracevault_core::desktop::{
    build_tray_view, CloseBehavior, CloseContext, CloseDecision, F9Outcome, F9Target, F9Timer,
    HotkeyAction, TrayView,
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct FocusHandles {
    pub root: FocusHandle,
    pub inspector_trap: FocusHandle,
    pub overlay_trap: FocusHandle,
    pub restore_btn: FocusHandle,
    pub rename_btn: FocusHandle,
    pub preview_btn: FocusHandle,
    pub purge_btn: FocusHandle,
    pub result_title: FocusHandle,
    pub nav_settings: FocusHandle,
    pub cancel: FocusHandle,
    pub confirm_ok: FocusHandle,
    pub view_rp: FocusHandle,
    pub undo_restore: FocusHandle,
    pub done: FocusHandle,
    pub error_retry: FocusHandle,
    pub error_back: FocusHandle,
    pub error_recycle: FocusHandle,
    pub error_title: FocusHandle,
    pub lightbox_close: FocusHandle,
    pub purge_cancel: FocusHandle,
    pub purge_ok: FocusHandle,
    pub settings_close: FocusHandle,
    pub settings_toggle: FocusHandle,
    pub settings_save: FocusHandle,
    pub settings_cancel: FocusHandle,
    pub prune_cancel: FocusHandle,
    pub prune_ok: FocusHandle,
    pub discard_cancel: FocusHandle,
    pub discard_ok: FocusHandle,
    pub profile_card: FocusHandle,
    pub profile_first: FocusHandle,
    pub close_cancel: FocusHandle,
    pub shortcut_help_close: FocusHandle,
    pub journal_close: FocusHandle,
    pub export_cancel: FocusHandle,
    pub export_ok: FocusHandle,
}

#[derive(Clone, Copy)]
enum FocusAfter {
    RestoreOrRoot,
    RenameOrRoot,
    PreviewOrRoot,
    NavSettings,
    CancelConfirm,
    ResultTitle,
    ErrorTitle,
    PurgeCancel,
    PurgeTrigger,
    SettingsToggle,
    LightboxClose,
    JournalClose,
    ExportCancel,
    #[allow(dead_code)]
    Root,
}

pub struct GraceApp {
    pub model: AppModel,
    pub theme_choice: ThemeChoice,
    pub system_dark: bool,
    pub search_input: Entity<InputState>,
    pub note_input: Entity<InputState>,
    /// B5: settings `游戏启动路径` text field (bound to the settings draft).
    pub game_path_input: Entity<InputState>,
    pub focus: FocusHandles,
    pub images: HashMap<i64, Arc<Image>>,
    pub image_failed: HashSet<i64>,
    pub armed_toast: Option<u64>,
    pub announce: String,
    pub migration_acknowledged: bool,
    pub first_frame_logged: bool,
    pub started_at: Instant,
    /// Batch 4 desktop integration runtime (tray, hotkeys, event channel,
    /// autostart value, main HWND). `None` only in headless construction.
    pub desktop: Option<DesktopRuntime>,
    pub f9: F9Timer,
    pub allow_close: bool,
    pub pending_exit: bool,
    pub main_hwnd: isize,
    pub last_tray_view: Option<TrayView>,
    /// RT-03: tray saves that run while a dialog/note/search owns focus use
    /// their own background task (not `state.busy`); count them so exit waits
    /// for the write and F9/recent do not race it.
    pub quick_saves_in_flight: usize,
    /// True while a native `GetOpenFileNameW` launcher picker is open on a
    /// dedicated STA thread (guards against duplicate opens and close races).
    pub game_path_browsing: bool,
    _subscriptions: Vec<Subscription>,
}

/// Runtime pieces owned by the GPUI foreground thread. Tray and global hotkeys
/// are initialized lazily right after the first frame paints so cold startup
/// reaches first paint as fast as possible.
pub struct DesktopRuntime {
    pub tx: desktop::DesktopEventSender,
    pub rx: desktop::DesktopEventReceiver,
    pub hotkeys: Option<desktop::hotkeys::HotkeyManager>,
    pub current_specs: Vec<desktop::hotkeys::HotkeySpec>,
    pub tray: Option<desktop::tray::TrayController>,
    pub tray_autosave: String,
    pub autostart_value: String,
    pub exe_path: Option<PathBuf>,
    pub main_hwnd: isize,
    pub warnings: Vec<String>,
    pub initialized: bool,
    /// Kept alive for the entire app lifetime: dropping the guard releases the
    /// single-instance mutex (US-65), so it must live inside the window entity,
    /// not on `main`'s setup stack.
    #[allow(dead_code)]
    pub instance_guard: Option<desktop::instance::InstanceGuard>,
}

impl DesktopRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn deferred(
        tx: desktop::DesktopEventSender,
        rx: desktop::DesktopEventReceiver,
        tray_autosave: String,
        autostart_value: String,
        exe_path: Option<PathBuf>,
        main_hwnd: isize,
        warnings: Vec<String>,
        instance_guard: desktop::instance::InstanceGuard,
    ) -> Self {
        Self {
            tx,
            rx,
            hotkeys: None,
            current_specs: Vec::new(),
            tray: None,
            tray_autosave,
            autostart_value,
            exe_path,
            main_hwnd,
            warnings,
            initialized: false,
            instance_guard: Some(instance_guard),
        }
    }
}

impl GraceApp {
    pub fn new(
        cx: &mut Context<Self>,
        window: &mut Window,
        model: AppModel,
        theme_override: Option<ThemeChoice>,
        system_dark: bool,
        desktop: Option<DesktopRuntime>,
        started_at: Instant,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索时刻、地点或角色")
        });
        let note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("给这个时刻加个备注…")
        });
        let game_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空自动探测；或选择 start_protected_game.exe / eldenring.exe / .bat / .lnk")
        });
        let search_sub = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = this.search_input.read(cx).value().to_string();
                if value != this.model.state.view.query {
                    this.model.set_query(value);
                    this.after_change_no_window(cx);
                    cx.notify();
                }
            }
        });
        let note_sub = cx.subscribe(&note_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.act_note_save(cx);
            }
        });
        let game_path_sub = cx.subscribe(&game_path_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if this.model.state.settings_modal.is_none() {
                    return;
                }
                let value = this.game_path_input.read(cx).value().to_string();
                let current = this
                    .model
                    .state
                    .settings_modal
                    .as_ref()
                    .map(|m| m.draft.game_launch_path.clone())
                    .unwrap_or_default();
                if value != current {
                    this.model.set_game_launch_path_draft(value);
                    this.after_change_no_window(cx);
                    cx.notify();
                }
            }
        });

        let theme_choice = theme_override.unwrap_or_else(|| {
            ThemeChoice::from_ui(model.service().ui_state("theme").ok().flatten().as_deref())
        });

        let focus = FocusHandles {
            root: cx.focus_handle(),
            inspector_trap: cx.focus_handle(),
            overlay_trap: cx.focus_handle(),
            // Shared handles used with `.track_focus(...)` keep the handle's
            // own tab_stop flag: GPUI ignores the element-level `.tab_stop()`
            // when a tracked handle is present, and a fresh handle defaults to
            // tab_stop=false. Interactive handles must therefore opt in here,
            // or Tab skips them (e.g. confirm footer buttons and modal CTAs).
            restore_btn: cx.focus_handle().tab_stop(true),
            rename_btn: cx.focus_handle().tab_stop(true),
            preview_btn: cx.focus_handle().tab_stop(true),
            purge_btn: cx.focus_handle().tab_stop(true),
            result_title: cx.focus_handle(),
            nav_settings: cx.focus_handle().tab_stop(true),
            cancel: cx.focus_handle().tab_stop(true),
            confirm_ok: cx.focus_handle().tab_stop(true),
            view_rp: cx.focus_handle().tab_stop(true),
            undo_restore: cx.focus_handle().tab_stop(true),
            done: cx.focus_handle().tab_stop(true),
            error_retry: cx.focus_handle().tab_stop(true),
            error_back: cx.focus_handle().tab_stop(true),
            error_recycle: cx.focus_handle().tab_stop(true),
            error_title: cx.focus_handle(),
            lightbox_close: cx.focus_handle().tab_stop(true),
            purge_cancel: cx.focus_handle().tab_stop(true),
            purge_ok: cx.focus_handle().tab_stop(true),
            settings_close: cx.focus_handle().tab_stop(true),
            settings_toggle: cx.focus_handle().tab_stop(true),
            settings_save: cx.focus_handle().tab_stop(true),
            settings_cancel: cx.focus_handle().tab_stop(true),
            prune_cancel: cx.focus_handle().tab_stop(true),
            prune_ok: cx.focus_handle().tab_stop(true),
            discard_cancel: cx.focus_handle().tab_stop(true),
            discard_ok: cx.focus_handle().tab_stop(true),
            profile_card: cx.focus_handle().tab_stop(true),
            profile_first: cx.focus_handle().tab_stop(true),
            close_cancel: cx.focus_handle().tab_stop(true),
            shortcut_help_close: cx.focus_handle().tab_stop(true),
            journal_close: cx.focus_handle().tab_stop(true),
            export_cancel: cx.focus_handle().tab_stop(true),
            export_ok: cx.focus_handle().tab_stop(true),
        };

        window.focus(&focus.root, cx);

        let mut app = Self {
            model,
            theme_choice,
            system_dark,
            search_input,
            note_input,
            game_path_input,
            focus,
            images: HashMap::new(),
            image_failed: HashSet::new(),
            armed_toast: None,
            announce: String::new(),
            migration_acknowledged: false,
            first_frame_logged: false,
            started_at,
            desktop,
            f9: F9Timer::new(),
            allow_close: false,
            pending_exit: false,
            main_hwnd: 0,
            last_tray_view: None,
            quick_saves_in_flight: 0,
            game_path_browsing: false,
            _subscriptions: vec![search_sub, note_sub, game_path_sub],
        };
        if let Some(d) = app.desktop.as_ref() {
            let hwnd = d.main_hwnd;
            let warnings = d.warnings.clone();
            app.main_hwnd = hwnd;
            if !warnings.is_empty() {
                let _ = app.model.set_integration_warnings(warnings);
            }
        }
        app.sync_search_input(window, cx);
        app.arm_toast(cx);
        app.start_system_theme_poll(cx);
        app.start_cleanup_timer(cx);
        app.start_auto_worker(cx);
        app.start_desktop_events(cx);
        app.install_close_handler(window, cx);
        // Tray & global hotkeys initialize right after first frame paints
        // (see `ensure_desktop_initialized`). If `desktop` was already pre-
        // initialized (e.g. non-deferred tests), sync immediately.
        if app.desktop.as_ref().map(|d| d.initialized).unwrap_or(false) {
            app.sync_tray(cx);
            app.resume_hotkeys_if_idle();
        }

        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                if this.model.refresh() {
                    this.after_change(window, cx);
                }
                if window.focused(cx).is_none() {
                    window.focus(&this.focus.root, cx);
                }
                this.sync_tray(cx);
                cx.notify();
            } else {
                if this.model.close_context_menu() {
                    cx.notify();
                }
                this.sync_tray(cx);
            }
        });
        app._subscriptions.push(activation_sub);
        app
    }

    pub fn palette(&self) -> Palette {
        theme::palette(self.theme_choice.resolve(self.system_dark))
    }

    pub fn is_compact_width(&self, window: &Window) -> bool {
        window.viewport_size().width <= px(theme::RAIL_BREAKPOINT)
    }

    pub fn is_compact_height(&self, window: &Window) -> bool {
        window.viewport_size().height <= px(648.)
    }

    pub fn toast_top(&self, window: &Window) -> f32 {
        if self.is_compact_height(window) {
            theme::TOAST_TOP_COMPACT - theme::TITLEBAR_H
        } else {
            theme::TOAST_TOP - theme::TITLEBAR_H
        }
    }

    pub fn announce(&mut self, text: impl Into<String>) {
        self.announce = text.into();
    }

    /// Initialize Win32 global hotkeys and system tray once on the GPUI
    /// foreground thread. Called right after the first frame paints (and
    /// lazily if settings/events need them earlier).
    fn ensure_desktop_initialized_sync(&mut self) -> bool {
        let already = self
            .desktop
            .as_ref()
            .map(|d| d.initialized)
            .unwrap_or(true);
        if already {
            return false;
        }
        let (tx, tray_autosave) = {
            let Some(desk) = self.desktop.as_mut() else {
                return false;
            };
            desk.initialized = true;
            (desk.tx.clone(), desk.tray_autosave.clone())
        };

        let mut init_warnings: Vec<String> = Vec::new();
        let hotkey_specs = match desktop::hotkeys::specs_from_strings(
            &self.model.state.settings.hotkey_save,
            &self.model.state.settings.hotkey_star_save,
            &self.model.state.settings.hotkey_restore,
            &self.model.state.settings.hotkey_toggle_window,
        ) {
            Ok(specs) => specs,
            Err(errs) => {
                init_warnings.push(format!(
                    "已保存的快捷键无效，已临时使用默认快捷键：{}",
                    errs.join("；")
                ));
                desktop::hotkeys::default_specs()
            }
        };

        let hotkeys = match desktop::hotkeys::HotkeyManager::new(tx.clone()) {
            Ok(mut manager) => {
                match manager.apply(&[], &hotkey_specs) {
                    Ok(()) => desktop::logging::log(
                        "hotkey.register",
                        &format!("count={}", hotkey_specs.len()),
                    ),
                    Err(errs) => {
                        init_warnings.push(format!(
                            "全局热键注册失败：{}；应用仍可使用（窗口聚焦时 F8/Shift+F8 与界面按钮可用），可在设置中重新绑定后保存重试。",
                            errs.join("；")
                        ));
                        desktop::logging::log("hotkey.register.err", &errs.join("；"));
                    }
                }
                Some(manager)
            }
            Err(err) => {
                init_warnings.push(format!(
                    "全局热键不可用：{err}；应用仍可使用，可在设置中重新绑定后保存重试。"
                ));
                desktop::logging::log("hotkey.manager.err", &err);
                None
            }
        };

        let tray = match desktop::tray::TrayController::new_with_autosave(
            tx,
            desktop::tray::TRAY_TOOLTIP,
            tray_autosave.as_str(),
        ) {
            Ok(controller) => {
                desktop::logging::log(
                    "tray.create",
                    &format!("autosave_name={}", tray_autosave),
                );
                Some(controller)
            }
            Err(err) => {
                init_warnings.push(format!(
                    "系统托盘创建失败：{err}；主窗口与全局热键仍可使用。"
                ));
                desktop::logging::log("tray.create.err", &err);
                None
            }
        };

        let current_specs = hotkeys
            .as_ref()
            .map(|h| h.current().to_vec())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| hotkey_specs.clone());

        if let Some(desk) = self.desktop.as_mut() {
            desk.hotkeys = hotkeys;
            desk.current_specs = current_specs;
            desk.tray = tray;
        }
        for w in init_warnings {
            self.model.add_integration_warning(w);
        }
        desktop::logging::log(
            "startup.perf",
            &format!("desktop_ready_ms={}", self.started_at.elapsed().as_millis()),
        );
        true
    }

    fn ensure_desktop_initialized(&mut self, cx: &mut Context<Self>) {
        if self.ensure_desktop_initialized_sync() {
            self.sync_tray(cx);
            self.resume_hotkeys_if_idle();
            cx.notify();
        }
    }

    fn start_system_theme_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let dark = cx
                    .background_executor()
                    .spawn(async { platform::system_dark() })
                    .await;
                let updated = this.update(cx, |this, cx| {
                    if dark != this.system_dark {
                        this.system_dark = dark;
                        cx.notify();
                        true
                    } else {
                        false
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// B1-L10: the service only exposes cleanup on open/write/explicit calls;
    /// B2's runtime owns the hourly tick until the B3 worker unifies it.
    fn start_cleanup_timer(&mut self, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(3600))
                    .await;
                let svc = service.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { svc.cleanup_expired() })
                    .await;
                let keep = this.update(cx, |this, cx| {
                    match result {
                        Ok(purged) => {
                            if purged > 0 {
                                let _ = this.model.reload();
                            }
                            this.after_change_no_window(cx);
                            cx.notify();
                        }
                        Err(err) => {
                            eprintln!(
                                "[gracevault] periodic cleanup failed: {}",
                                err.message
                            );
                        }
                    }
                    true
                });
                if keep.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Batch 3 automatic-backup worker: 3 s game probe ticks, pure engine
    /// decisions, service snapshot + hard trim, 30 s retry and one notice per
    /// continuous failure. Runs while the window is hidden/minimized because it
    /// lives on the GPUI executor, not the render loop.
    fn start_auto_worker(&mut self, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        cx.spawn(async move |this, cx| {
            let mut engine = AutoBackupEngine::new();
            let mut tick_no: u64 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(3_000))
                    .await;
                tick_no = tick_no.wrapping_add(1);
                let do_refresh = tick_no % 2 == 0;
                let key_hint = this
                    .read_with(cx, |this, _| this.model.state.active_key())
                    .ok()
                    .flatten();
                let svc_probe = service.clone();
                // Run process enumeration, disk profile scan and SQLite lookup
                // off the UI foreground thread so idle polling never stalls
                // painting or user input.
                let (running, bg_profiles, last_auto) = cx
                    .background_executor()
                    .spawn(async move {
                        let running = detect_game_running();
                        let refreshed = if do_refresh {
                            let profiles = svc_probe.refresh_profiles();
                            let active = svc_probe.active_profile();
                            Some((profiles, active))
                        } else {
                            None
                        };
                        let active_key = refreshed
                            .as_ref()
                            .and_then(|(_, a)| {
                                a.as_ref().map(|p| {
                                    ProfileKey::new(p.steam_id.clone(), p.filename.clone())
                                })
                            })
                            .or(key_hint);
                        let last_auto = active_key
                            .as_ref()
                            .and_then(|k| svc_probe.last_auto_at(k));
                        (running, refreshed, last_auto)
                    })
                    .await;
                let tick = this.update(cx, |this, cx| {
                    let profiles_changed = match bg_profiles {
                        Some((profiles, active)) => {
                            this.model.apply_background_profiles(profiles, active)
                        }
                        None => false,
                    };
                    let game_changed = this.model.set_game_running(running);
                    let st = &this.model.state;
                    let key = st.active_key();
                    // A user write / existing auto attempt owns the service:
                    // do not tick the engine at all, so the trigger stays
                    // pending and is redelivered after busy clears. Ticking and
                    // reporting QuietSkip here would silently swallow it.
                    if !st.busy.is_idle() || st.auto.attempt_in_flight {
                        if profiles_changed || game_changed {
                            if profiles_changed {
                                this.sync_tray(cx);
                            }
                            cx.notify();
                        }
                        return (AutoAction::None, key);
                    }
                    let inputs = AutoTickInputs {
                        enabled: st.settings.auto_backup_enabled,
                        interval_minutes: st.settings.interval_minutes,
                        game_running: running,
                        now_ms: chrono::Utc::now().timestamp_millis(),
                        has_active_profile: st.active_profile.is_some(),
                        save_exists: st
                            .active_profile
                            .as_ref()
                            .map(|p| p.on_disk)
                            .unwrap_or(false),
                        last_auto_at: last_auto,
                    };
                    let out = engine.tick(&inputs);
                    let retrying = out.status.is_retrying();
                    let retrying_changed = this.model.set_auto_retrying(retrying);
                    if profiles_changed || game_changed || retrying_changed {
                        if profiles_changed {
                            this.sync_tray(cx);
                        }
                        cx.notify();
                    }
                    (out.action, key)
                });
                let Ok((action, key)) = tick else { break };
                let Some(kind) = action.kind() else { continue };
                let Some(key) = key else { continue };
                let begun = this.update(cx, |this, cx| {
                    let ok = this.model.begin_auto_attempt(kind.category());
                    if ok { cx.notify(); }
                    ok
                }).unwrap_or(false);
                if !begun {
                    // Another user write slipped in between the tick and the
                    // dispatch check: hand the trigger back for the next tick
                    // rather than treating it as a quiet (successful) skip.
                    engine.defer_dispatched();
                    continue;
                }
                let svc = service.clone();
                let key_for = key.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let thumb = if kind == AutoBackupKind::Auto {
                            platform::capture_game_thumbnail()
                        } else {
                            None
                        };
                        svc.auto_snapshot(&key_for, kind, thumb.as_deref())
                    })
                    .await;
                let now_ms = chrono::Utc::now().timestamp_millis();
                let report = engine.report_result(kind, AutoAttemptResult::from_service_result(&result), now_ms);
                let saved = matches!(&result, Ok(gracevault_core::service::AutoSnapshotOutcome::Saved { .. }));
                let _ = this.update_in(cx, |this, window, cx| {
                    this.model.end_auto_attempt();
                    this.model.set_auto_retrying(report.retry_scheduled);
                    if saved {
                        let _ = this.model.refresh_after_auto();
                    }
                    if report.notify_failure {
                        let cause = report.failure_message.clone().unwrap_or_else(|| "自动备份失败".to_string());
                        let first = this.model.mark_auto_failure_notified();
                        if first {
                            if this.should_use_hud(window, cx) {
                                crate::hud::show(
                                    cx,
                                    "自动备份失败",
                                    gracevault_app::model::auto_failure_message(&cause),
                                    crate::hud::HudTone::Error,
                                );
                                this.announce(format!("自动备份失败：{cause}"));
                            } else {
                                let msg = this.model.show_auto_failure_toast(&cause);
                                this.announce(msg);
                            }
                        }
                    }
                    this.after_change(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn after_change_no_window(&mut self, cx: &mut Context<Self>) {
        let _ = self.model.drain_warnings();
        self.arm_toast(cx);
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_search_input(window, cx);
        self.after_change_no_window(cx);
        self.resume_hotkeys_if_idle();
        self.sync_tray(cx);
        if self.pending_exit {
            self.maybe_finish_pending_exit(window, cx);
        }
    }

    fn sync_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self.model.state.view.query.clone();
        let cur = self.search_input.read(cx).value().to_string();
        if cur != want {
            self.search_input.update(cx, |state, cx| {
                state.set_value(want, window, cx);
            });
        }
    }

    fn sync_note_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .model
            .state
            .note_editing
            .and_then(|id| self.model.record(id))
            .map(|r| r.note.clone())
            .unwrap_or_default();
        self.note_input.update(cx, |state, cx| {
            state.set_value(text, window, cx);
        });
    }

    /// B5: mirror the settings `game_launch_path` draft into the text input
    /// (on open / after 浏览文件 / 自动探测 / 清空). Never called on every
    /// `after_change`, so typing spaces/quotes is not fought while editing.
    fn sync_game_path_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.game_launch_path.clone())
            .unwrap_or_default();
        let cur = self.game_path_input.read(cx).value().to_string();
        if cur != want {
            self.game_path_input.update(cx, |state, cx| {
                state.set_value(want, window, cx);
            });
        }
    }

    /// B5: native dialogs need the main window HWND; resolve lazily when the
    /// runtime did not provide one (headless construction / tests).
    fn effective_hwnd(&mut self, window: &mut Window) -> isize {
        if self.main_hwnd == 0 {
            self.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        self.main_hwnd
    }

    fn arm_toast(&mut self, cx: &mut Context<Self>) {
        let Some(toast) = self.model.state.toast.as_ref() else {
            self.armed_toast = None;
            return;
        };
        if self.armed_toast == Some(toast.token) {
            return;
        }
        let token = toast.token;
        let ms = toast.duration_ms;
        self.armed_toast = Some(token);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.model.dismiss_toast(token) {
                    this.armed_toast = None;
                    this.after_change_no_window(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Lazily load a JPEG thumbnail from the service into the GPUI image cache.
    /// Returns true when the image is available for `img(Arc<Image>)`.
    pub fn ensure_thumb(&mut self, id: i64) -> bool {
        if self.images.contains_key(&id) {
            return true;
        }
        if self.image_failed.contains(&id) || !self.model.has_thumb(id) {
            return false;
        }
        match self.model.service().thumbnail_bytes(id) {
            Ok(Some(bytes)) if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 => {
                let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                self.images.insert(id, image);
                true
            }
            _ => {
                self.image_failed.insert(id);
                false
            }
        }
    }

    pub fn image(&self, id: i64) -> Option<Arc<Image>> {
        self.images.get(&id).cloned()
    }

    // ------------------------------------------------------------------
    // Focus helpers
    // ------------------------------------------------------------------

    pub fn modal_open(&self) -> bool {
        self.model.state.has_blocking_overlay()
    }

    fn focus_restore_or_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.state.inspector.is_detail()
            && self
                .model
                .state
                .selected_id()
                .map(|id| self.model.can_restore(id))
                .unwrap_or(false)
        {
            window.focus(&self.focus.restore_btn, cx);
        } else {
            window.focus(&self.focus.root, cx);
        }
    }

    fn focus_rename_or_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.state.inspector.is_detail() && self.model.state.selected_id().is_some() {
            window.focus(&self.focus.rename_btn, cx);
        } else {
            window.focus(&self.focus.root, cx);
        }
    }

    /// Focus a control after the frame that mounts it has been laid out. This
    /// matters when the previously focused element (note input, modal button,
    /// overlay control) unmounts in the same action: GPUI would otherwise
    /// leave focus on the root after the old node is removed.
    fn focus_later(&mut self, target: FocusAfter, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match target {
                    FocusAfter::RestoreOrRoot => this.focus_restore_or_root(window, cx),
                    FocusAfter::RenameOrRoot => this.focus_rename_or_root(window, cx),
                    FocusAfter::PreviewOrRoot => {
                        let can_preview = this
                            .model
                            .state
                            .selected_id()
                            .map(|id| this.model.can_open_lightbox(id))
                            .unwrap_or(false);
                        if can_preview {
                            window.focus(&this.focus.preview_btn, cx);
                        } else {
                            window.focus(&this.focus.root, cx);
                        }
                    }
                    FocusAfter::NavSettings => window.focus(&this.focus.nav_settings, cx),
                    FocusAfter::CancelConfirm => window.focus(&this.focus.cancel, cx),
                    FocusAfter::ResultTitle => window.focus(&this.focus.result_title, cx),
                    FocusAfter::ErrorTitle => window.focus(&this.focus.error_title, cx),
                    FocusAfter::PurgeCancel => window.focus(&this.focus.purge_cancel, cx),
                    FocusAfter::PurgeTrigger => {
                        let can_purge = this
                            .model
                            .state
                            .selected_id()
                            .map(|id| this.model.can_purge(id))
                            .unwrap_or(false);
                        if can_purge {
                            window.focus(&this.focus.purge_btn, cx);
                        } else {
                            window.focus(&this.focus.root, cx);
                        }
                    }
                    FocusAfter::SettingsToggle => window.focus(&this.focus.settings_toggle, cx),
                    FocusAfter::LightboxClose => window.focus(&this.focus.lightbox_close, cx),
                    FocusAfter::JournalClose => window.focus(&this.focus.journal_close, cx),
                    FocusAfter::ExportCancel => window.focus(&this.focus.export_cancel, cx),
                    FocusAfter::Root => window.focus(&this.focus.root, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // Batch 4: desktop integration (tray, global hotkeys, close, autostart)
    // ------------------------------------------------------------------

    fn install_close_handler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            entity
                .update(cx, |this, cx| this.should_close(window, cx))
                .unwrap_or(true)
        });
    }

    /// Unified close hook for the title-bar X, Alt+F4 and taskbar close
    /// (US-59/66). Returns `true` only when GPUI may destroy the main window.
    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.allow_close {
            return true;
        }
        if system_shutting_down() {
            // US-59 best effort for Windows shutdown/logoff: if the session is
            // already shutting down when WM_CLOSE reaches us, exit directly
            // instead of showing the ask dialog / hiding to tray.
            desktop::logging::log("close.system", "shutdown/logoff detected -> direct exit");
            self.allow_close = true;
            self.prepare_quit();
            return true;
        }
        if self.model.state.shortcut_help_open {
            // Help may sit above the settings dialog: X closes help first and
            // leaves the dialog underneath intact.
            self.act_shortcut_help_close(window, cx);
            desktop::logging::log("close", "main-close while shortcut help open -> close help");
            return false;
        }
        // B5: journal / overwrite-export confirmation behave like other
        // overlays: X closes the dialog first and leaves the main window alive.
        if self.model.state.journal.is_some() {
            self.act_close_journal(window, cx);
            desktop::logging::log("close", "main-close while journal open -> close journal");
            return false;
        }
        if self.model.state.export_confirm.is_some() {
            self.act_export_confirm_cancel(window, cx);
            desktop::logging::log("close", "main-close while export confirm open -> cancel export");
            return false;
        }
        // A modal owns the interaction: X on a dirty settings dialog behaves
        // like Esc (shows the discard confirmation); other modals consume the
        // close request without interrupting the in-progress work (US-82).
        if self.model.state.settings_modal.is_some() {
            self.act_settings_escape(window, cx);
            desktop::logging::log("close", "main-close while settings open -> settings escape");
            return false;
        }
        // Only real overlays/inputs consume the close request. Non-detail
        // inspector pages (restore Confirm / Success / Error) are not modals:
        // X/Alt+F4/taskbar close must still follow the configured close
        // behaviour there (RT-05; `modal_open()` includes those pages for key
        // routing, which is intentionally broader).
        let real_overlay = self.model.state.lightbox.is_some()
            || self.model.state.purge_confirm.is_some()
            || self.model.state.profile_menu.open
            || self.model.state.close_confirm.is_some()
            || self.model.state.hotkey_capture.is_some()
            || self.model.state.journal.is_some()
            || self.model.state.export_confirm.is_some()
            || self.model.state.export_selecting
            || self.game_path_browsing;
        if real_overlay || self.model.state.note_editing.is_some() {
            desktop::logging::log("close", "main-close ignored while modal/input owns focus");
            return false;
        }
        let behavior = CloseBehavior::parse(&self.model.state.settings.close_behavior)
            .unwrap_or(CloseBehavior::Ask);
        let decision = gracevault_core::desktop::decide_close(behavior, CloseContext::normal());
        desktop::logging::log(
            "close.decide",
            &format!("behavior={} decision={}", behavior.as_str(), decision.as_str()),
        );
        match decision {
            CloseDecision::Ask => {
                if self.model.open_close_confirm() {
                    self.f9.reset();
                    window.focus(&self.focus.close_cancel, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                false
            }
            CloseDecision::HideToTray => {
                self.hide_main_window(window, cx);
                false
            }
            CloseDecision::Exit => {
                if self.write_in_flight() || self.model.export_in_flight() {
                    self.pending_exit = true;
                    desktop::logging::log(
                        "close.defer",
                        "write/export operation in flight; exit deferred",
                    );
                    cx.notify();
                    false
                } else {
                    self.allow_close = true;
                    self.prepare_quit();
                    true
                }
            }
        }
    }

    fn start_desktop_events(&mut self, cx: &mut Context<Self>) {
        if self.desktop.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let ok = this.update_in(cx, |this, window, cx| {
                    let events = this
                        .desktop
                        .as_ref()
                        .map(|d| desktop::drain_events(&d.rx))
                        .unwrap_or_default();
                    for ev in events {
                        this.handle_desktop_event(ev, window, cx);
                    }
                    let now = desktop::now_ms();
                    if this.f9.expire(now).is_some() {
                        let _ = this.model.clear_f9_hint();
                        cx.notify();
                    }
                    if this.pending_exit {
                        this.maybe_finish_pending_exit(window, cx);
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_desktop_event(
        &mut self,
        ev: desktop::DesktopEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            desktop::DesktopEvent::Hotkey { action, at_ms } => {
                self.handle_hotkey(action, at_ms, window, cx);
            }
            desktop::DesktopEvent::TrayToggle => self.toggle_main_window(window, cx),
            desktop::DesktopEvent::TrayShow
            | desktop::DesktopEvent::TrayLeftClick
            | desktop::DesktopEvent::SecondInstance => {
                let origin = match ev {
                    desktop::DesktopEvent::TrayShow => "tray.show",
                    desktop::DesktopEvent::TrayLeftClick => "tray.left_click",
                    _ => "second_instance",
                };
                desktop::logging::log(origin, "show + activate main window");
                self.show_main_window(window, cx);
            }
            desktop::DesktopEvent::TraySave => self.tray_save(false, window, cx),
            desktop::DesktopEvent::TrayStarSave => self.tray_save(true, window, cx),
            desktop::DesktopEvent::TrayRecent {
                profile_key,
                snapshot_id,
                index,
            } => self.tray_recent(&profile_key, snapshot_id, index, window, cx),
            desktop::DesktopEvent::TrayQuit => {
                desktop::logging::log("tray.quit", "explicit quit requested from tray");
                self.f9.reset();
                let _ = self.model.cancel_close_confirm();
                self.request_exit(window, cx);
            }
            desktop::DesktopEvent::TrayBuildFailed(msg) => {
                desktop::logging::log("tray.error", &msg);
                self.model
                    .add_integration_warning(format!("系统托盘不可用：{msg}"));
                self.after_change(window, cx);
                cx.notify();
            }
        }
    }

    fn effective_main_visible(&self) -> bool {
        desktop::window::is_effectively_visible(self.main_hwnd)
    }

    /// RT-03: anything that can write a snapshot (normal busy save/restore,
    /// auto attempt, or a tray save running beside a dialog) keeps the app
    /// from exiting until it finishes.
    fn write_in_flight(&self) -> bool {
        !self.model.state.busy.is_idle()
            || self.model.is_auto_attempt_in_flight()
            || self.quick_saves_in_flight > 0
    }

    /// US-67/66: toast only when the main window is actually visible AND in
    /// the foreground; HUD when hidden, minimized, or unfocused (including the
    /// locked-desktop case where no window is foreground). GPUI's cached
    /// `is_window_active` alone is not enough here.
    fn should_use_hud(&self, window: &Window, cx: &App) -> bool {
        crate::hud::should_use_hud(window, cx)
            || !self.effective_main_visible()
            || !desktop::window::is_foreground(self.main_hwnd)
    }

    /// Refresh the tray menu from the current model state (deduplicated so
    /// frequent `after_change` calls do not rebuild the native menu each tick).
    fn sync_tray(&mut self, cx: &mut Context<Self>) {
        let visible = self.effective_main_visible();
        let (active, rows) = self.model.state.tray_view_inputs();
        let hot_save = self.model.state.settings.hotkey_save.clone();
        let hot_star = self.model.state.settings.hotkey_star_save.clone();
        let Some(desk) = self.desktop.as_mut() else {
            return;
        };
        let Some(tray) = desk.tray.as_mut() else {
            return;
        };
        let mut view = build_tray_view(active.as_ref(), &rows, 3)
            .with_main_visible(visible)
            .with_hotkeys(&hot_save, &hot_star);
        // RT-02: core's pure view uses UTC HH:MM; the app presents local time
        // (same `short_time` as the list/F9 hint) so the tray never disagrees
        // with the UI by the UTC offset.
        for item in view.recent.iter_mut() {
            if let Some(row) = rows.iter().find(|r| r.id == item.snapshot_id) {
                item.label = format!(
                    "{}{} · {}",
                    if row.starred { "★ " } else { "" },
                    short_time(row.created_at),
                    row.display_title()
                );
            }
        }
        let recent_times: Vec<String> = view
            .recent
            .iter()
            .filter_map(|item| {
                rows.iter()
                    .find(|r| r.id == item.snapshot_id)
                    .map(|r| short_time(r.created_at))
            })
            .collect();
        if self.last_tray_view.as_ref() == Some(&view) {
            return;
        }
        match tray.update(&view) {
            Ok(()) => {
                desktop::logging::log(
                    "tray.menu",
                    &format!(
                        "toggle={} local_recent_times=[{}]",
                        view.show_label,
                        recent_times.join(",")
                    ),
                );
                self.last_tray_view = Some(view);
            }
            Err(err) => {
                desktop::logging::log("tray.update.err", &err);
                self.model
                    .add_integration_warning(format!("系统托盘菜单更新失败：{err}"));
                // Remember the attempted view to avoid a hot loop; a later
                // state change will retry.
                self.last_tray_view = Some(view);
                cx.notify();
            }
        }
    }

    fn show_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_hwnd == 0 {
            self.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        // If minimized, restore first; `show_and_activate` handles SW_RESTORE
        // followed by ShowWindow/SetForegroundWindow/GPUI activate_window.
        let handle = desktop::window::any_handle_from_window(window);
        let ok = desktop::window::show_and_activate(self.main_hwnd, Some(handle), cx);
        desktop::logging::log(
            "window.show",
            &format!("hwnd=0x{:X} dispatched={}", self.main_hwnd, ok),
        );
        self.after_change(window, cx);
        self.sync_tray(cx);
        cx.notify();
    }

    fn hide_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_hwnd == 0 {
            self.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        let ok = desktop::window::hide_main(self.main_hwnd);
        desktop::logging::log(
            "window.hide",
            &format!("hwnd=0x{:X} dispatched={}", self.main_hwnd, ok),
        );
        self.after_change(window, cx);
        self.sync_tray(cx);
        cx.notify();
    }

    fn toggle_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.effective_main_visible() {
            self.hide_main_window(window, cx);
        } else {
            self.show_main_window(window, cx);
        }
    }

    fn prepare_quit(&mut self) {
        // Drop the shell integrations before the windows go away; log the
        // final decision before closing the log file.
        if let Some(mut desk) = self.desktop.take() {
            desk.tray = None;
            desk.hotkeys = None;
            drop(desk);
        }
        desktop::logging::log("quit", "cleaning up tray/hotkeys; explicit exit");
        desktop::logging::shutdown();
    }

    fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.write_in_flight() || self.model.export_in_flight() {
            self.pending_exit = true;
            desktop::logging::log(
                "quit.defer",
                &format!(
                    "busy={:?} auto_in_flight={} quick_saves={} export_in_flight={}",
                    self.model.state.busy,
                    self.model.is_auto_attempt_in_flight(),
                    self.quick_saves_in_flight,
                    self.model.export_in_flight()
                ),
            );
            cx.notify();
            return;
        }
        self.allow_close = true;
        self.prepare_quit();
        window.remove_window();
        cx.quit();
    }

    fn maybe_finish_pending_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_exit {
            return;
        }
        if !self.write_in_flight() && !self.model.export_in_flight() {
            self.pending_exit = false;
            self.allow_close = true;
            desktop::logging::log("quit.defer.done", "in-flight write finished; exiting");
            self.prepare_quit();
            window.remove_window();
            cx.quit();
        }
    }

    fn resume_hotkeys_if_idle(&mut self) {
        // Capture mode suspends global hotkeys; once capture has ended (Esc,
        // success, settings closed/discarded) the currently saved bindings
        // must work again. Called from `after_change` and state transitions.
        if self.model.is_settings_capturing() {
            return;
        }
        let Some(desk) = self.desktop.as_mut() else {
            return;
        };
        let Some(hk) = desk.hotkeys.as_mut() else {
            return;
        };
        if hk.is_suspended() {
            match hk.resume() {
                Ok(()) => desktop::logging::log("hotkeys.resume", "resumed saved bindings"),
                Err(errs) => {
                    let msg = errs.join("；");
                    desktop::logging::log("hotkeys.resume.err", &msg);
                    self.model
                        .add_integration_warning(format!("恢复全局热键失败：{msg}"));
                }
            }
        }
    }

    fn suspend_hotkeys_for_capture(&mut self) {
        let Some(desk) = self.desktop.as_mut() else {
            return;
        };
        let Some(hk) = desk.hotkeys.as_mut() else {
            return;
        };
        if !hk.is_suspended() {
            match hk.suspend() {
                Ok(()) => desktop::logging::log("hotkeys.suspend", "capture mode: global hotkeys paused"),
                Err(errs) => desktop::logging::log("hotkeys.suspend.err", &errs.join("；")),
            }
        }
    }

    // -------------------------- close dialog --------------------------

    pub fn act_close_toggle_remember(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.model.toggle_close_remember() {
            self.after_change_no_window(cx);
            cx.notify();
        }
    }

    pub fn act_close_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_close_confirm() {
            desktop::logging::log("close.ask.cancel", "stayed in main window");
            window.focus(&self.focus.root, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-59: resolve the close dialog choice. "Remember" persists through the
    /// single-field service method (no prune, no other setting touched) before
    /// the chosen action runs; a persistence failure keeps the dialog open and
    /// raises a persistent warning instead of silently forgetting the choice.
    pub fn act_close_choice(
        &mut self,
        choice: CloseChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(result) = self.model.close_choice_action(choice) else {
            return;
        };
        if let Some(behavior) = result.persist_behavior {
            match self.model.service().set_close_behavior_only(behavior.as_str()) {
                Ok(settings) => {
                    self.model.state.settings = settings;
                    let _ = self.model.sync_close_behavior_actual(behavior.as_str());
                    desktop::logging::log(
                        "close.remember",
                        &format!("close_behavior persisted as {}", behavior.as_str()),
                    );
                }
                Err(err) => {
                    desktop::logging::log("close.remember.err", &err.message);
                    self.model.add_integration_warning(format!(
                        "保存“以后都这样”失败：{}；本次未关闭，可重试或取消。",
                        err.message
                    ));
                    self.after_change(window, cx);
                    cx.notify();
                    return;
                }
            }
        }
        let _ = self.model.cancel_close_confirm();
        match result.action {
            // `Ask` here means Cancel: stay in the window, do not reopen the
            // dialog (US-59).
            CloseDecision::Ask => {
                window.focus(&self.focus.root, cx);
                self.after_change(window, cx);
            }
            CloseDecision::HideToTray => {
                desktop::logging::log("close.choice", "minimize to tray");
                self.hide_main_window(window, cx);
            }
            CloseDecision::Exit => {
                desktop::logging::log("close.choice", "exit (waiting for in-flight writes)");
                self.request_exit(window, cx);
            }
        }
        cx.notify();
    }

    // -------------------------- shortcut help --------------------------

    pub fn act_shortcut_help_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_shortcut_help() {
            window.focus(&self.focus.shortcut_help_close, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_shortcut_help_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_shortcut_help() {
            let h = if self.model.state.settings_modal.is_some() {
                &self.focus.settings_close
            } else {
                &self.focus.root
            };
            window.focus(h, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-70/77: open the directory holding the local log file in Explorer.
    /// Never touches vault/save data; failure is reported and the log path is
    /// included in the persistent warning so the user can still find it.
    pub fn act_open_log_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(log_path) = desktop::logging::log_path() else {
            let msg = "本地日志不可用（初始化失败），无法打开日志位置".to_string();
            self.external_feedback(window, cx, "无法打开日志位置", &msg, ToastTone::Error);
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        let dir = log_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| log_path.clone());
        let target = if dir.is_dir() { dir } else { log_path.clone() };
        match std::process::Command::new("explorer.exe").arg(&target).spawn() {
            Ok(_) => {
                desktop::logging::log(
                    "log.open_location",
                    &format!("opened {}", target.display()),
                );
                self.model.show_notice(
                    format!("已打开日志位置：{}", target.display()),
                    ToastTone::Info,
                );
                self.announce(format!("已打开日志位置：{}", target.display()));
            }
            Err(err) => {
                desktop::logging::log("log.open_location.err", &err.to_string());
                self.model.add_integration_warning(format!(
                    "打开日志位置失败：{err}；日志文件：{}",
                    log_path.display()
                ));
                self.model
                    .show_notice("无法打开日志位置", ToastTone::Error);
                self.announce(format!("无法打开日志位置：{err}"));
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    // -------------------------- hotkey capture --------------------------

    pub fn act_hotkey_begin(&mut self, field: HotkeyField, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.begin_hotkey_capture(field) {
            self.suspend_hotkeys_for_capture();
            desktop::logging::log("hotkey.capture.begin", field.label());
            window.focus(&self.focus.root, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_hotkey_cancel_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_hotkey_capture() {
            desktop::logging::log("hotkey.capture.cancel", "Esc/取消捕获");
            self.resume_hotkeys_if_idle();
            let h = if self.model.state.settings_modal.is_some() {
                &self.focus.settings_save
            } else {
                &self.focus.root
            };
            window.focus(h, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    // -------------------------- global hotkeys --------------------------

    fn global_actions_blocked(&self, window: &Window, cx: &App) -> bool {
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let note_focused = self.note_input.read(cx).focus_handle(cx).is_focused(window);
        let game_path_focused = self
            .game_path_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        search_focused
            || note_focused
            || game_path_focused
            || self.model.has_blocking_dialog_for_global_action()
            || self.model.is_settings_capturing()
    }

    fn handle_hotkey(
        &mut self,
        action: HotkeyAction,
        at_ms: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            HotkeyAction::ToggleWindow => {
                desktop::logging::log("hotkey", "toggle_window");
                self.toggle_main_window(window, cx);
            }
            HotkeyAction::Restore => {
                self.handle_f9_hotkey(at_ms, window, cx);
            }
            HotkeyAction::Save | HotkeyAction::StarSave => {
                let blocked = self.global_actions_blocked(window, cx);
                if blocked {
                    desktop::logging::log(
                        "hotkey.ignored",
                        &format!("{} while modal/input/capture owns focus", action.label()),
                    );
                    return;
                }
                self.f9.reset();
                self.act_save(action == HotkeyAction::StarSave, window, cx);
            }
        }
    }

    /// US-63: double F9 within 3 s opens the restore confirmation for the
    /// active profile's latest visible snapshot (never writes directly).
    fn handle_f9_hotkey(&mut self, now_ms: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.write_in_flight() {
            // A write is in flight: do not start a restore preview against it
            // (US-63/82); keep feedback honest instead of announcing success.
            self.f9.reset();
            desktop::logging::log("hotkey.f9.busy", "ignored while a write is in progress");
            return;
        }
        let blocked = self.global_actions_blocked(window, cx);
        if blocked {
            // US-82: a second F9 while a modal/note edit/capture is open only
            // brings the window forward; it never replaces the dialog.
            self.f9.reset();
            if !desktop::window::is_foreground(self.main_hwnd) || !self.effective_main_visible() {
                desktop::logging::log("hotkey.f9.blocked", "bring to front only");
                self.show_main_window(window, cx);
            } else {
                desktop::logging::log("hotkey.f9.blocked", "ignored while dialog focused");
            }
            return;
        }
        let target = self.model.latest_visible_restore_target().map(|rec| {
            let title = if rec.note.trim().is_empty() {
                rec.title.trim()
            } else {
                rec.note.trim()
            };
            F9Target::new(
                (rec.steam_id.clone(), rec.filename.clone()),
                rec.id,
                format!("{} · {}", short_time(rec.created_at), title),
            )
        });
        match self.f9.press(now_ms, target) {
            F9Outcome::NoTarget => {
                desktop::logging::log("hotkey.f9", "no visible restore target");
            }
            F9Outcome::FirstPress { target } => {
                if self.should_use_hud(window, cx) {
                    // Hidden/unfocused/minimized: HUD only (no stale toast left
                    // behind on the restore page after the second press).
                    self.announce(gracevault_core::desktop::F9_FIRST_PRESS_HINT.to_string());
                    crate::hud::show(
                        cx,
                        gracevault_core::desktop::F9_FIRST_PRESS_HINT,
                        format!("目标：{}", target.label),
                        crate::hud::HudTone::Info,
                    );
                } else {
                    let msg = self.model.show_f9_first_hint(&target.label);
                    self.announce(msg);
                }
                desktop::logging::log("hotkey.f9.first", &target.label);
                self.after_change(window, cx);
                cx.notify();
            }
            F9Outcome::Confirm { target } => {
                let _ = self.model.clear_f9_hint();
                // RT-01: hide a first-press HUD immediately; the confirmation
                // page is now the visible feedback, not "press F9 again".
                crate::hud::hide(cx);
                desktop::logging::log(
                    "hotkey.f9.confirm",
                    &format!("snapshot_id={} opening restore confirmation", target.snapshot_id),
                );
                self.show_main_window(window, cx);
                let key = ProfileKey::new(target.profile_key.0.clone(), target.profile_key.1.clone());
                match self
                    .model
                    .open_restore_confirm_for_snapshot(target.snapshot_id, &key)
                {
                    Some(job) => {
                        self.announce("已打开还原确认".to_string());
                        self.after_change(window, cx);
                        self.run_preview(job, cx);
                    }
                    None => {
                        desktop::logging::log("hotkey.f9.confirm.rejected", "model refused preview");
                        let msg = "当前有操作正在进行，未打开还原确认，请稍后再试".to_string();
                        self.model.show_notice(msg.clone(), ToastTone::Info);
                        self.announce(msg);
                        self.after_change(window, cx);
                    }
                }
                cx.notify();
            }
        }
    }

    // -------------------------- tray actions --------------------------

    fn tray_recent(
        &mut self,
        profile_key: &(String, String),
        snapshot_id: i64,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.f9.reset();
        let busy = self.write_in_flight();
        let blocked = self.global_actions_blocked(window, cx) || busy;
        desktop::logging::log(
            "tray.recent",
            &format!(
                "index={} snapshot_id={} blocked={} busy={}",
                index, snapshot_id, blocked, busy
            ),
        );
        // Always wake first (also the US-82 "only wake" behaviour).
        self.show_main_window(window, cx);
        if blocked {
            desktop::logging::log("tray.recent.blocked", "wake only; dialog left untouched");
            return;
        }
        let key = ProfileKey::new(profile_key.0.clone(), profile_key.1.clone());
        match self.model.open_restore_confirm_for_snapshot(snapshot_id, &key) {
            Some(job) => {
                self.after_change(window, cx);
                self.run_preview(job, cx);
            }
            None => {
                desktop::logging::log("tray.recent.rejected", "model refused restore target");
                let msg = "当前有操作正在进行，未打开还原确认，请稍后再试".to_string();
                self.model.show_notice(msg.clone(), ToastTone::Info);
                self.announce(msg);
                self.after_change(window, cx);
            }
        }
        cx.notify();
    }

    fn tray_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let note_focused = self.note_input.read(cx).focus_handle(cx).is_focused(window);
        let preserve_dialog = search_focused
            || note_focused
            || self.model.has_blocking_dialog_for_global_action()
            || self.model.is_settings_capturing();
        if preserve_dialog {
            // US-82: tray save still runs while a dialog/note edit/capture is
            // open, but it must not close or replace the current dialog.
            self.tray_quick_save(starred, window, cx);
        } else {
            self.act_save(starred, window, cx);
        }
    }

    /// Background save that preserves any open modal / note edit / search
    /// input (US-82). Uses the same service write path and HUD/toast routing.
    fn tray_quick_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.model.state.active_profile.as_ref() else {
            let msg = "尚未选择档案，无法保存".to_string();
            self.external_feedback(window, cx, "保存失败", &msg, ToastTone::Error);
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        let key = ProfileKey::new(profile.steam_id.clone(), profile.filename.clone());
        let profile_name = profile.display_name.clone();
        let service = self.model.service().clone();
        desktop::logging::log(
            "save.tray.start",
            &format!("starred={} profile={}", starred, key.filename),
        );
        self.quick_saves_in_flight += 1;
        cx.spawn(async move |this, cx| {
            let key_for = key.clone();
            let result = cx
                .background_executor()
                .spawn(async move { service.save_current(&key_for, starred) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.quick_saves_in_flight = this.quick_saves_in_flight.saturating_sub(1);
                let mut ok = false;
                let mut feedback = String::new();
                match result {
                    Ok(_) => {
                        ok = true;
                        let _ = this.model.refresh();
                        feedback = if starred {
                            "已收藏保存当前存档".to_string()
                        } else {
                            "已保存当前存档".to_string()
                        };
                        this.model.show_notice(feedback.clone(), ToastTone::Success);
                        this.announce(feedback.clone());
                        desktop::logging::log(
                            "save.tray.ok",
                            &format!("starred={} profile={}", starred, key.filename),
                        );
                    }
                    Err(err) => {
                        let msg = err.message.clone();
                        this.model
                            .show_notice(format!("保存失败：{msg}"), ToastTone::Error);
                        this.announce(format!("保存失败：{msg}"));
                        desktop::logging::log(
                            "save.tray.err",
                            &format!("starred={} profile={} err={}", starred, key.filename, msg),
                        );
                        if this.should_use_hud(window, cx) {
                            crate::hud::show(
                                cx,
                                "保存失败",
                                gracevault_app::model::auto_failure_message(&msg),
                                crate::hud::HudTone::Error,
                            );
                        }
                    }
                }
                if ok && this.should_use_hud(window, cx) {
                    let sub = if profile_name.trim().is_empty() {
                        key.filename.clone()
                    } else {
                        profile_name.clone()
                    };
                    crate::hud::show(cx, &feedback, sub, crate::hud::HudTone::Success);
                    this.announce(feedback.clone());
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Route feedback for an externally-triggered (tray) action: HUD when the
    /// main window is hidden/unfocused/minimized, toast otherwise. Never closes
    /// a dialog.
    fn external_feedback(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        title: &str,
        message: &str,
        tone: ToastTone,
    ) {
        self.announce(format!("{title}：{message}"));
        if self.should_use_hud(window, cx) {
            let hud_tone = match tone {
                ToastTone::Error => crate::hud::HudTone::Error,
                ToastTone::Success => crate::hud::HudTone::Success,
                ToastTone::Info => crate::hud::HudTone::Info,
            };
            crate::hud::show(cx, title, message, hud_tone);
        } else {
            self.model.show_notice(message.to_string(), tone);
        }
    }

    // -------------------------- settings OS side effects --------------------------

    /// Apply the OS-side settings (HKCU Run autostart + global hotkey
    /// registration) transactionally before the core settings commit. Any
    /// failure rolls back every side effect applied so far and leaves the old
    /// hotkeys registered / old autostart value intact.
    fn apply_os_side_effects(&mut self, old: &AppSettings, new: &AppSettings) -> Result<(), String> {
        let auto_changed = old.auto_start != new.auto_start;
        let hotkeys_changed = old.hotkey_save != new.hotkey_save
            || old.hotkey_star_save != new.hotkey_star_save
            || old.hotkey_restore != new.hotkey_restore
            || old.hotkey_toggle_window != new.hotkey_toggle_window;
        let mut auto_applied = false;
        let exe = self
            .desktop
            .as_ref()
            .and_then(|d| d.exe_path.clone())
            .or_else(|| desktop::autostart::current_exe_for_autostart().ok());
        let value_name = self
            .desktop
            .as_ref()
            .map(|d| d.autostart_value.clone())
            .unwrap_or_else(|| gracevault_core::desktop::AUTOSTART_VALUE_NAME.to_string());
        if auto_changed {
            let Some(exe) = exe.as_ref() else {
                return Err("无法确定程序路径，开机自启未修改".to_string());
            };
            if let Err(err) =
                desktop::autostart::apply_autostart(new.auto_start, exe, &value_name)
            {
                desktop::logging::log("autostart.apply.err", &err);
                return Err(format!("开机自启设置失败：{err}"));
            }
            auto_applied = true;
            desktop::logging::log(
                "autostart.apply",
                &format!("enabled={} value_name={}", new.auto_start, value_name),
            );
        }
        if hotkeys_changed {
            let _ = self.ensure_desktop_initialized_sync();
            let new_specs = match desktop::hotkeys::specs_from_strings(
                &new.hotkey_save,
                &new.hotkey_star_save,
                &new.hotkey_restore,
                &new.hotkey_toggle_window,
            ) {
                Ok(specs) => specs,
                Err(errs) => {
                    if auto_applied {
                        self.rollback_autostart(old, exe.as_ref(), &value_name);
                    }
                    return Err(format!("快捷键设置无效：{}", errs.join("；")));
                }
            };
            let old_specs = self
                .desktop
                .as_ref()
                .map(|d| d.current_specs.clone())
                .unwrap_or_default();
            let Some(hk) = self.desktop.as_mut().and_then(|d| d.hotkeys.as_mut()) else {
                if auto_applied {
                    self.rollback_autostart(old, exe.as_ref(), &value_name);
                }
                desktop::logging::log("hotkey.apply.err", "hotkey manager unavailable");
                return Err("全局热键管理器不可用，未保存新快捷键".to_string());
            };
            match hk.apply(&old_specs, &new_specs) {
                Ok(()) => {
                    if let Some(d) = self.desktop.as_mut() {
                        d.current_specs = new_specs;
                    }
                    desktop::logging::log("hotkey.apply", "settings save: new bindings active");
                }
                Err(errs) => {
                    let msg = errs.join("；");
                    desktop::logging::log("hotkey.apply.rollback", &msg);
                    if auto_applied {
                        self.rollback_autostart(old, exe.as_ref(), &value_name);
                    }
                    return Err(format!("快捷键应用失败（已保留旧快捷键）：{msg}"));
                }
            }
        }
        Ok(())
    }

    fn rollback_autostart(
        &mut self,
        old: &AppSettings,
        exe: Option<&PathBuf>,
        value_name: &str,
    ) {
        if let Some(exe) = exe {
            match desktop::autostart::apply_autostart(old.auto_start, exe, value_name) {
                Ok(()) => {
                    desktop::logging::log("autostart.rollback", &format!("enabled={}", old.auto_start))
                }
                Err(err) => desktop::logging::log("autostart.rollback.err", &err),
            }
        }
    }

    /// Undo OS side effects when the core commit itself fails after the OS
    /// changes were applied (or after a prune-confirm commit failure).
    fn rollback_os_side_effects(&mut self, old: &AppSettings, new: &AppSettings) {
        let hotkeys_changed = old.hotkey_save != new.hotkey_save
            || old.hotkey_star_save != new.hotkey_star_save
            || old.hotkey_restore != new.hotkey_restore
            || old.hotkey_toggle_window != new.hotkey_toggle_window;
        if hotkeys_changed {
            if let Ok(old_specs) = desktop::hotkeys::specs_from_strings(
                &old.hotkey_save,
                &old.hotkey_star_save,
                &old.hotkey_restore,
                &old.hotkey_toggle_window,
            ) {
                if let Some(d) = self.desktop.as_mut() {
                    if let Some(hk) = d.hotkeys.as_mut() {
                        let current = hk.current().to_vec();
                        match hk.apply(&current, &old_specs) {
                            Ok(()) => {
                                d.current_specs = old_specs;
                                desktop::logging::log("hotkey.rollback.ok", "core commit failed");
                            }
                            Err(errs) => {
                                desktop::logging::log("hotkey.rollback.err", &errs.join("；"))
                            }
                        }
                    }
                }
            }
        }
        if old.auto_start != new.auto_start {
            let exe = self
                .desktop
                .as_ref()
                .and_then(|d| d.exe_path.clone())
                .or_else(|| desktop::autostart::current_exe_for_autostart().ok());
            let value_name = self
                .desktop
                .as_ref()
                .map(|d| d.autostart_value.clone())
                .unwrap_or_else(|| gracevault_core::desktop::AUTOSTART_VALUE_NAME.to_string());
            self.rollback_autostart(old, exe.as_ref(), &value_name);
        }
    }

    // ------------------------------------------------------------------
    // Keyboard routing
    // ------------------------------------------------------------------

    pub fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_lowercase();
        let mods = event.keystroke.modifiers;
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let note_focused = self.note_input.read(cx).focus_handle(cx).is_focused(window);
        let game_path_focused = self
            .game_path_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let any_input_focused = search_focused || note_focused || game_path_focused;

        // B4 hotkey capture owns the keyboard: Esc cancels, any other
        // non-modifier combination is validated as a binding for the row.
        if self.model.is_settings_capturing() {
            if key == "escape" {
                self.act_hotkey_cancel_capture(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if let Some(text) = keystroke_to_binding(event) {
                if let Some(field) = self.model.state.hotkey_capture {
                    match self.model.apply_hotkey_capture(field, &text) {
                        Ok(()) => {
                            desktop::logging::log(
                                "hotkey.capture.ok",
                                &format!("{} = {}", field.label(), text),
                            );
                            self.resume_hotkeys_if_idle();
                            self.after_change(window, cx);
                        }
                        Err(msg) => {
                            desktop::logging::log(
                                "hotkey.capture.reject",
                                &format!("{} = {}: {}", field.label(), text, msg),
                            );
                            self.announce(format!("快捷键不可用：{msg}"));
                            self.after_change(window, cx);
                        }
                    }
                    cx.notify();
                }
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if key == "escape" {
            if self.model.state.shortcut_help_open {
                self.act_shortcut_help_close(window, cx);
            } else if self.model.state.close_confirm.is_some() {
                self.act_close_cancel(window, cx);
            } else if self.model.state.lightbox.is_some() {
                self.act_lightbox_close(window, cx);
            } else if self.model.state.purge_confirm.is_some() {
                self.act_purge_cancel(window, cx);
            } else if self.model.state.settings_modal.is_some() {
                self.act_settings_escape(window, cx);
            } else if self.model.state.profile_menu.open {
                self.act_close_profile_menu(window, cx);
            } else if self.model.state.journal.is_some() {
                self.act_close_journal(window, cx);
            } else if self.model.state.export_confirm.is_some() {
                self.act_export_confirm_cancel(window, cx);
            } else if self.model.state.context_menu.is_some() {
                self.act_close_context_menu(cx);
            } else if self.model.state.note_editing.is_some() {
                self.act_note_cancel(window, cx);
            } else if matches!(self.model.state.inspector, Inspector::Confirm(_)) {
                self.act_cancel_confirm(window, cx);
            } else if matches!(self.model.state.inspector, Inspector::Success(_)) {
                // Esc on Success follows the same landing as 完成 (design
                // §3.5.8): rebuild -> All/target, undo -> Recycle/new RP.
                self.act_success_done(window, cx);
            } else if !self.model.state.inspector.is_detail() {
                self.act_back_to_detail(window, cx);
            } else if search_focused {
                if !self.model.state.view.query.is_empty() {
                    self.model.clear_search();
                    self.sync_search_input(window, cx);
                    self.after_change(window, cx);
                } else {
                    window.focus(&self.focus.root, cx);
                }
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if (mods.control || mods.platform) && key == "k" {
            if !self.modal_open() && self.model.state.settings_modal.is_none() {
                self.model.close_context_menu();
                // Ctrl+K leaves an in-progress note edit (discard like Esc)
                // and selects the existing query so typing replaces it.
                if self.model.state.note_editing.is_some() {
                    self.model.cancel_note_edit();
                    self.after_change(window, cx);
                }
                self.search_input.update(cx, |state, cx| {
                    state.focus(window, cx);
                    state.select_all(window, cx);
                });
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        // B4 shortcut help (`?`, i.e. Shift+/ on a US layout). Only outside
        // inputs/modals; the settings button opens the same dialog.
        if key == "?"
            || (key == "/" && mods.shift && !mods.control && !mods.alt && !mods.platform)
        {
            if self.model.state.shortcut_help_open {
                self.act_shortcut_help_close(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
            {
                self.act_shortcut_help_open(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !any_input_focused {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }

        if key == "f8" && !mods.control && !mods.alt && !mods.platform {
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
                && self.model.state.context_menu.is_none()
            {
                self.act_save(mods.shift, window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if key == "/" && !mods.control && !mods.alt && !mods.platform {
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
            {
                if self.model.close_context_menu() {
                    cx.notify();
                }
                self.search_input.update(cx, |state, cx| {
                    state.focus(window, cx);
                });
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !any_input_focused {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }

        if any_input_focused {
            return;
        }
        if self.modal_open()
            || self.model.state.note_editing.is_some()
            || self.model.state.context_menu.is_some()
        {
            return;
        }

        let no_mods = !mods.control && !mods.alt && !mods.platform && !mods.shift;
        match key.as_str() {
            "up" if !mods.control && !mods.alt && !mods.platform => {
                if self.model.select_adjacent(-1) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "down" if !mods.control && !mods.alt && !mods.platform => {
                if self.model.select_adjacent(1) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "home" if no_mods => {
                if self.model.select_page_edge(true) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "end" if no_mods => {
                if self.model.select_page_edge(false) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "f2" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record() {
                        if !record.deleted && self.model.can_edit_note(record.id) {
                            let id = record.id;
                            self.act_rename(id, window, cx);
                        }
                    }
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "delete" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record().cloned() {
                        if !record.deleted {
                            if self.model.can_delete(record.id) {
                                self.act_delete(record.id, window, cx);
                            }
                        } else if self.model.can_purge(record.id) {
                            self.act_purge_open(record.id, window, cx);
                        }
                    }
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "enter" | "return" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record().cloned() {
                        if !record.deleted && self.model.can_restore(record.id) {
                            self.act_restore_open(record.id, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        } else if record.deleted {
                            self.act_open_journal_for(record.id, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Batch 7: Snapshot row context menu
    // ------------------------------------------------------------------

    pub fn act_open_context_menu(
        &mut self,
        snapshot_id: i64,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x = f32::from(pos.x).round() as i32;
        let y = f32::from(pos.y).round() as i32;
        if self.model.open_context_menu(snapshot_id, x, y) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.model.close_context_menu() {
            cx.notify();
        }
    }

    pub fn act_context_menu_action(
        &mut self,
        snapshot_id: i64,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed = self.model.close_context_menu();
        match action {
            ContextMenuAction::Restore => self.act_restore_open(snapshot_id, window, cx),
            ContextMenuAction::ToggleStar => self.act_star(snapshot_id, window, cx),
            ContextMenuAction::EditNote => self.act_rename(snapshot_id, window, cx),
            ContextMenuAction::InspectJournal => {
                self.act_open_journal_for(snapshot_id, window, cx);
            }
            ContextMenuAction::Export => {
                if self.model.selected_id() != Some(snapshot_id) {
                    let _ = self.model.select(snapshot_id);
                }
                self.act_export_selected(window, cx);
            }
            ContextMenuAction::Delete => self.act_delete(snapshot_id, window, cx),
            ContextMenuAction::Rescue => self.act_rescue(snapshot_id, window, cx),
            ContextMenuAction::Purge => self.act_purge_open(snapshot_id, window, cx),
        }
        if closed {
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Navigation / view actions
    // ------------------------------------------------------------------

    pub fn act_set_view(
        &mut self,
        kind: gracevault_app::model::ViewKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_view(kind) {
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_set_type(
        &mut self,
        filter: gracevault_app::model::TypeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_type_filter(filter) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.set_page(page) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_page_delta(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.model.state.output.page_info.page;
        let target = if delta < 0 {
            p.saturating_sub(1)
        } else {
            p.saturating_add(1)
        };
        self.act_page(target, window, cx);
    }

    pub fn act_select(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.select(id) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_reset_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.reset_empty() {
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_search_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.clear_search();
        self.sync_search_input(window, cx);
        self.search_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_theme(&mut self, choice: ThemeChoice, _window: &mut Window, cx: &mut Context<Self>) {
        if choice != self.theme_choice {
            self.theme_choice = choice;
            let _ = self
                .model
                .service()
                .set_ui_state("theme", choice.as_str());
            cx.notify();
        }
    }

    pub fn act_theme_cycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.theme_choice.next();
        self.act_theme(next, window, cx);
    }

    pub fn act_banner_dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.dismiss_banner() {
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_migration_ack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.acknowledge_migration_notice() {
            self.migration_acknowledged = true;
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Save / star / note
    // ------------------------------------------------------------------

    pub fn act_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        let Some(job) = self.model.begin_save(starred) else {
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        self.after_change(window, cx);
        cx.notify();
        self.run_save(job, cx);
    }

    fn run_save(&mut self, job: SaveJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.save_current(&job_for.key, job_for.starred) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let job_starred = job.starred;
                let job_file = job.key.filename.clone();
                let ok = this.model.finish_save(job, result);
                let use_hud = this.should_use_hud(window, cx);
                let toast_text = this
                    .model
                    .state
                    .toast
                    .as_ref()
                    .map(|t| t.text.clone());
                desktop::logging::log(
                    "save",
                    &format!("ok={} starred={} profile={}", ok, job_starred, job_file),
                );
                if ok {
                    let enabled = this.model.state.settings.sound_enabled;
                    platform::play_chime(Chime::Save, enabled);
                    if let Some(toast) = this.model.state.toast.as_ref() {
                        this.announce(toast.text.clone());
                    }
                    if use_hud {
                        let title = toast_text.unwrap_or_else(|| {
                            if job_starred {
                                "已保存并收藏当前存档".to_string()
                            } else {
                                "已保存当前存档".to_string()
                            }
                        });
                        let sub = this
                            .model
                            .state
                            .active_profile
                            .as_ref()
                            .map(|p| {
                                if p.display_name.trim().is_empty() {
                                    p.filename.clone()
                                } else {
                                    p.display_name.clone()
                                }
                            })
                            .unwrap_or_default();
                        crate::hud::show(cx, &title, sub, crate::hud::HudTone::Success);
                    }
                    // Do not steal focus after a background save: the user may
                    // still be on a row, a toolbar button, or a tab stop.
                } else if use_hud {
                    let msg = toast_text
                        .or_else(|| this.model.state.last_error.clone())
                        .unwrap_or_else(|| "保存失败，请重试".to_string());
                    crate::hud::show(
                        cx,
                        "保存失败",
                        gracevault_app::model::auto_failure_message(&msg),
                        crate::hud::HudTone::Error,
                    );
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_star(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.selected_id() != Some(id) {
            let _ = self.model.select(id);
        }
        let ok = self.model.toggle_star(id);
        if ok {
            self.announce(if self.model.record(id).map(|r| r.starred).unwrap_or(false) {
                "已收藏这个时刻"
            } else {
                "已取消收藏"
            });
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_rename(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.begin_note_edit(id) {
            self.sync_note_input(window, cx);
            self.note_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_note_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_note_edit() {
            self.focus_later(FocusAfter::RenameOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_note_save(&mut self, cx: &mut Context<Self>) {
        let text = self.note_input.read(cx).value().to_string();
        if self.model.commit_note(&text) {
            if let Some(toast) = self.model.state.toast.as_ref() {
                self.announce(toast.text.clone());
            }
            self.after_change_no_window(cx);
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.focus_rename_or_root(window, cx);
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        } else {
            cx.notify();
        }
    }

    pub fn act_note_save_with_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.note_input.read(cx).value().to_string();
        if self.model.commit_note(&text) {
            if let Some(toast) = self.model.state.toast.as_ref() {
                self.announce(toast.text.clone());
            }
            self.focus_later(FocusAfter::RenameOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        } else {
            self.note_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Restore
    // ------------------------------------------------------------------

    pub fn act_restore_open(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        if let Some(job) = self.model.begin_restore_preview(id) {
            self.focus_later(FocusAfter::CancelConfirm, cx);
            self.after_change(window, cx);
            cx.notify();
            self.run_preview(job, cx);
        } else {
            self.focus_later(FocusAfter::ErrorTitle, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    fn run_preview(&mut self, job: PreviewJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.preview_restore(&job_for.key, job_for.target_id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let _ = this.model.finish_restore_preview(job, result);
                if this.model.confirm_state().is_some() {
                    this.focus_later(FocusAfter::CancelConfirm, cx);
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_cancel_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_confirm() {
            self.announce("已取消还原");
            self.focus_later(FocusAfter::RestoreOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_retry_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.retry_preview() {
            self.focus_later(FocusAfter::CancelConfirm, cx);
            self.after_change(window, cx);
            cx.notify();
            self.run_preview(job, cx);
        }
    }

    pub fn act_back_to_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.back_to_detail() {
            self.focus_later(FocusAfter::RestoreOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_confirm_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        if let Some(job) = self.model.begin_restore_confirm() {
            self.after_change(window, cx);
            cx.notify();
            self.run_restore(job, cx);
        }
    }

    pub fn act_undo_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.begin_undo_restore() {
            self.after_change(window, cx);
            cx.notify();
            self.run_restore(job, cx);
        } else {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    fn run_restore(&mut self, job: RestoreJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match job_for.mode {
                        RestoreMode::Restore => {
                            service.restore(&job_for.key, job_for.target_id, job_for.confirm.as_ref())
                        }
                        RestoreMode::Undo { bound_rp_id } => service.undo_restore(
                            &job_for.key,
                            bound_rp_id,
                            job_for.confirm.as_ref(),
                        ),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_restore(job, result);
                match finish {
                    RestoreFinish::Success => {
                        let enabled = this.model.state.settings.sound_enabled;
                        platform::play_chime(Chime::Restore, enabled);
                        let title = this
                            .model
                            .success_state()
                            .map(|s| {
                                if s.rebuilt {
                                    format!("重建完成，已重建到 {}", short_time(s.target_created_at))
                                } else {
                                    format!("还原完成，已回到 {}", short_time(s.target_created_at))
                                }
                            })
                            .unwrap_or_else(|| "还原完成".to_string());
                        this.announce(title);
                        this.focus_later(FocusAfter::ResultTitle, cx);
                    }
                    RestoreFinish::Error => {
                        if let Some(err) = this.model.error_state() {
                            let heading = if err.from_undo || err.is_undo_stale() {
                                "无法撤销还原"
                            } else if err.message.contains("重建") {
                                "重建失败"
                            } else {
                                "还原失败"
                            };
                            this.announce(format!("{heading}：{}", err.message));
                        }
                        this.focus_later(FocusAfter::ErrorTitle, cx);
                    }
                    RestoreFinish::Repreview(pj) => {
                        this.after_change(window, cx);
                        cx.notify();
                        this.run_preview(pj, cx);
                        return;
                    }
                    RestoreFinish::Ignored => {}
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_success_view_rp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.success_view_rp() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_success_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.success_done() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_go_recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.go_to_recycle() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Delete / rescue / purge
    // ------------------------------------------------------------------

    pub fn act_delete(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let was_rp = self.model.is_restore_point(id);
        if self.model.delete_snapshot(id) {
            self.announce(if was_rp { "已删除还原点" } else { "已删除快照" });
            window.focus(&self.focus.root, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_rescue(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.rescue_snapshot(id) {
            self.announce("已恢复到全部快照");
            window.focus(&self.focus.root, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_purge_open(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_purge_confirm(id) {
            self.focus_later(FocusAfter::PurgeCancel, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_purge_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_purge_confirm() {
            self.focus_later(FocusAfter::PurgeTrigger, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_purge_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.confirm_purge() {
            self.after_change(window, cx);
            cx.notify();
            let service = self.model.service().clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { service.purge_snapshot(job.snapshot_id) })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let ok = this.model.finish_purge(job, result);
                    if ok {
                        this.announce("已彻底删除快照");
                    }
                    this.after_change(window, cx);
                    window.focus(&this.focus.root, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn act_toast_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(action) = self.model.toast_action() {
            let ok = self.model.perform_toast_action(action);
            match action {
                ToastAction::UndoDelete(_) => {
                    if ok {
                        self.announce("已撤销删除");
                    }
                }
                ToastAction::UndoSave(_) => {
                    if ok {
                        self.announce("已撤销这次保存");
                    }
                }
                ToastAction::ViewSaved(id) => {
                    if ok {
                        let _ = id;
                        self.announce("已打开快照");
                    }
                }
            }
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Lightbox
    // ------------------------------------------------------------------

    pub fn act_zoom(&mut self, id: i64, _window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_lightbox(id) {
            let _ = self.ensure_thumb(id);
            self.focus_later(FocusAfter::LightboxClose, cx);
            cx.notify();
        }
    }

    pub fn act_lightbox_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_lightbox() {
            self.focus_later(FocusAfter::PreviewOrRoot, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Settings v0
    // ------------------------------------------------------------------

    pub fn act_open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_settings() {
            self.sync_game_path_input(window, cx);
            self.start_storage_stats_load(cx);
            self.focus_later(FocusAfter::SettingsToggle, cx);
            self.after_change(window, cx);
            cx.notify();
        } else {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_settings_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game_path_browsing {
            return;
        }
        let discard_prompt = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.confirm_discard)
            .unwrap_or(false);
        if discard_prompt {
            if self.model.cancel_discard_settings() {
                window.focus(&self.focus.settings_toggle, cx);
            }
            cx.notify();
            return;
        }
        let prune_prompt = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.confirm_prune.is_some())
            .unwrap_or(false);
        if prune_prompt {
            if self.model.cancel_settings_prune() {
                window.focus(&self.focus.settings_save, cx);
            }
            cx.notify();
            return;
        }
        let closed = self.model.close_settings();
        if closed {
            self.focus_later(FocusAfter::NavSettings, cx);
            self.after_change(window, cx);
            cx.notify();
        } else {
            let discard = self
                .model
                .state
                .settings_modal
                .as_ref()
                .map(|m| m.confirm_discard)
                .unwrap_or(false);
            if discard {
                window.focus(&self.focus.discard_cancel, cx);
            }
            // `close_settings()` cancels an active capture and returns false
            // (the dialog stays open); make sure suspended global hotkeys are
            // restored in that path too.
            self.resume_hotkeys_if_idle();
            cx.notify();
        }
    }

    pub fn act_settings_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.act_settings_escape(window, cx);
    }

    pub fn act_sound_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cur = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.sound_enabled)
            .unwrap_or(true);
        if self.model.set_sound_draft(!cur) {
            window.focus(&self.focus.settings_toggle, cx);
            cx.notify();
        }
    }

    // ---- Batch 3: profile menu / read-only / settings v1 ----------------

    pub fn act_toggle_profile_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.model.state.profile_menu.open;
        let opened = self.model.toggle_profile_menu();
        if opened != was_open {
            self.after_change(window, cx);
            if opened {
                window.focus(&self.focus.profile_first, cx);
            } else {
                window.focus(&self.focus.profile_card, cx);
            }
        }
        cx.notify();
    }

    pub fn act_close_profile_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_profile_menu() {
            self.after_change(window, cx);
            window.focus(&self.focus.profile_card, cx);
            cx.notify();
        }
    }

    pub fn act_choose_profile(
        &mut self,
        key: gracevault_app::model::ProfileKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.f9.reset();
        let ok = self.model.choose_profile(&key);
        self.after_change(window, cx);
        window.focus(&self.focus.profile_card, cx);
        if ok {
            self.announce("已切换档案");
        }
        cx.notify();
    }

    pub fn act_toggle_readonly(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.model.toggle_readonly() else {
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        self.after_change(window, cx);
        cx.notify();
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.set_profile_readonly(&job_for.key, job_for.desired) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.model.finish_toggle_readonly(job, result);
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_settings_auto_toggle(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let cur = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.auto_backup_enabled)
            .unwrap_or(true);
        if self.model.set_auto_backup_draft(!cur) {
            cx.notify();
        }
    }

    /// B4 settings v2: segmented close-behavior choice (draft only). The value
    /// is persisted and applied by `act_settings_save` (with OS rollback).
    pub fn act_settings_close_behavior(
        &mut self,
        behavior: &'static str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_close_behavior_draft(behavior) {
            self.after_change_no_window(cx);
            cx.notify();
        }
    }

    /// B4 settings v2: auto-start toggle (draft only; actual HKCU Run write
    /// happens on save with rollback on failure).
    pub fn act_settings_auto_start_toggle(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.auto_start)
            .unwrap_or(false);
        if self.model.set_auto_start_draft(!cur) {
            self.after_change_no_window(cx);
            cx.notify();
        }
    }

    pub fn act_settings_step_interval(&mut self, delta: i64, cx: &mut Context<Self>) {
        if self.model.step_interval_draft(delta).is_some() {
            cx.notify();
        }
    }

    pub fn act_settings_step_max_keep(&mut self, delta: i64, cx: &mut Context<Self>) {
        if self.model.step_max_keep_draft(delta).is_some() {
            cx.notify();
        }
    }

    pub fn act_settings_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game_path_browsing
            || self.model.is_busy()
            || self
                .model
                .state
                .settings_modal
                .as_ref()
                .is_some_and(|m| m.busy)
        {
            return;
        }
        // Defensive: while capturing a hotkey the save must not apply any OS
        // side effect; let the model reject it and surface its message.
        if self.model.is_settings_capturing() {
            let outcome = self.model.save_settings();
            self.finish_settings_noncommit(outcome, window, cx);
            return;
        }
        // B4: validate without touching the OS first. If the draft is invalid
        // or needs a prune confirmation, let the model handle that path
        // without applying any hotkey/autostart side effect yet.
        let Some(modal_draft) = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| (m.draft.clone(), m.confirm_prune.is_some()))
        else {
            return;
        };
        let (draft, already_confirmed) = modal_draft;
        let preview = self.model.service().preview_settings(&draft);
        let hotkey_errors = gracevault_core::desktop::validate_hotkeys(
            &draft.hotkey_save,
            &draft.hotkey_star_save,
            &draft.hotkey_restore,
            &draft.hotkey_toggle_window,
        );
        let has_errors = !preview.errors.is_empty() || !hotkey_errors.is_empty();
        let needs_prune = !has_errors && preview.total_prune > 0 && !already_confirmed;
        if has_errors || needs_prune {
            let outcome = self.model.save_settings();
            self.finish_settings_noncommit(outcome, window, cx);
            return;
        }
        let old = self.model.state.settings.clone();
        match self.apply_os_side_effects(&old, &draft) {
            Ok(()) => {
                let outcome = self.model.save_settings();
                self.finish_settings_commit(outcome, old, draft, window, cx);
            }
            Err(msg) => self.finish_settings_os_failure(msg, window, cx),
        }
    }

    /// Model outcome path used when no OS side effect was applied (validation
    /// failure or first prune-confirmation prompt).
    fn finish_settings_noncommit(
        &mut self,
        outcome: SettingsSaveOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            SettingsSaveOutcome::Saved(_) => {
                self.announce("设置已保存");
                self.focus_later(FocusAfter::NavSettings, cx);
                self.after_change(window, cx);
            }
            SettingsSaveOutcome::NeedsPruneConfirm(_) => {
                window.focus(&self.focus.prune_cancel, cx);
            }
            SettingsSaveOutcome::Failed(_) | SettingsSaveOutcome::NoModal => {
                let confirm_prune = self
                    .model
                    .state
                    .settings_modal
                    .as_ref()
                    .map(|m| m.confirm_prune.is_some())
                    .unwrap_or(false);
                if confirm_prune {
                    window.focus(&self.focus.prune_cancel, cx);
                } else {
                    window.focus(&self.focus.settings_save, cx);
                }
            }
        }
        cx.notify();
    }

    /// Model outcome path after the OS side effects were applied: on any
    /// non-committed/failed result roll the OS changes back so the old
    /// hotkeys, old autostart value and old settings remain coherent.
    fn finish_settings_commit(
        &mut self,
        outcome: SettingsSaveOutcome,
        old: AppSettings,
        new: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            SettingsSaveOutcome::Saved(_) => {
                desktop::logging::log("settings.save.ok", "core commit + OS side effects applied");
                self.announce("设置已保存");
                self.after_change(window, cx);
            }
            SettingsSaveOutcome::NeedsPruneConfirm(_) => {
                // Defensive: precheck should have caught this before OS apply.
                self.rollback_os_side_effects(&old, &new);
                desktop::logging::log("settings.commit.prune.pending", "OS effects rolled back");
                window.focus(&self.focus.prune_cancel, cx);
                self.after_change(window, cx);
            }
            SettingsSaveOutcome::Failed(_) | SettingsSaveOutcome::NoModal => {
                self.rollback_os_side_effects(&old, &new);
                desktop::logging::log(
                    "settings.commit.failed",
                    "core commit failed; OS side effects rolled back",
                );
                let confirm_prune = self
                    .model
                    .state
                    .settings_modal
                    .as_ref()
                    .map(|m| m.confirm_prune.is_some())
                    .unwrap_or(false);
                if confirm_prune {
                    window.focus(&self.focus.prune_cancel, cx);
                } else {
                    window.focus(&self.focus.settings_save, cx);
                }
                self.after_change(window, cx);
            }
        }
        cx.notify();
    }

    fn finish_settings_os_failure(&mut self, msg: String, window: &mut Window, cx: &mut Context<Self>) {
        desktop::logging::log("settings.os.failed", &msg);
        if let Some(m) = self.model.state.settings_modal.as_mut() {
            m.errors = vec![msg.clone()];
            m.confirm_prune = None;
        }
        self.model.state.last_error = Some(msg.clone());
        self.announce(format!("设置未保存：{msg}"));
        window.focus(&self.focus.settings_save, cx);
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_settings_prune_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.clone())
        else {
            return;
        };
        // The prune confirmation is the user's go-ahead: apply OS side effects
        // first (rollbackable), then let the core commit prune.
        let old = self.model.state.settings.clone();
        match self.apply_os_side_effects(&old, &draft) {
            Ok(()) => {
                let outcome = self.model.confirm_settings_prune();
                self.finish_settings_commit(outcome, old, draft, window, cx);
            }
            Err(msg) => {
                // Nothing was pruned; drop the confirmation and return to the
                // settings form with the error visible so the user can retry.
                self.finish_settings_os_failure(msg, window, cx);
            }
        }
    }

    pub fn act_settings_prune_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_settings_prune() {
            window.focus(&self.focus.settings_save, cx);
            cx.notify();
        }
    }

    pub fn act_settings_discard_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_discard_settings() {
            window.focus(&self.focus.settings_toggle, cx);
            cx.notify();
        }
    }

    pub fn act_settings_discard_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.force_close_settings() {
            self.focus_later(FocusAfter::NavSettings, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Batch 5 — settings game launch path (input / browse / detect / clear)
    // ------------------------------------------------------------------

    fn settings_game_path_editable(&self) -> bool {
        let Some(m) = self.model.state.settings_modal.as_ref() else {
            return false;
        };
        !m.busy
            && !self.game_path_browsing
            && self.model.state.hotkey_capture.is_none()
            && self.model.state.busy.is_idle()
    }

    /// US-58 / 完整设置：`浏览文件` → native `GetOpenFileNameW` picker.
    ///
    /// Runs on a dedicated STA worker thread so the Win32 modal message loop
    /// never re-enters `&mut GraceApp` when GPUI foreground timers fire.
    pub fn act_settings_browse_game_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_game_path_editable() {
            return;
        }
        let current = self
            .model
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.draft.game_launch_path.clone())
            .unwrap_or_default();
        let hwnd = self.effective_hwnd(window);
        self.game_path_browsing = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    b5_platform::run_picker_on_sta_thread(move || {
                        b5_platform::pick_game_file(hwnd, &current)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.game_path_browsing = false;
                if !this.settings_game_path_editable() {
                    cx.notify();
                    return;
                }
                match picked {
                    Ok(Some(path)) => {
                        desktop::logging::log("settings.game_path.browse.ok", &path);
                        if this.model.set_game_launch_path_draft(path) {
                            this.sync_game_path_input(window, cx);
                            this.announce("已选择游戏启动文件");
                            this.after_change(window, cx);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        desktop::logging::log("settings.game_path.browse.err", &e);
                        let msg = format!("选择启动文件失败：{e}");
                        this.model.show_notice(msg.clone(), ToastTone::Error);
                        this.announce(msg);
                        this.after_change(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// US-58 / 完整设置：`自动探测` → Steam library `start_protected_game.exe`
    /// / `eldenring.exe` via `b5_platform::detect_game_path()`. A missing game
    /// shows the exact error notice; the draft is left untouched.
    pub fn act_settings_detect_game_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_game_path_editable() {
            return;
        }
        match b5_platform::detect_game_path() {
            Some(path) => {
                desktop::logging::log("settings.game_path.detect.ok", &path);
                if self.model.set_game_launch_path_draft(path.clone()) {
                    self.sync_game_path_input(window, cx);
                    self.announce(format!("已探测到游戏启动文件：{path}"));
                    self.after_change(window, cx);
                }
            }
            None => {
                let msg = "未检测到 Steam 版法环，请手动浏览选择启动文件".to_string();
                desktop::logging::log("settings.game_path.detect.err", "not detected");
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
            }
        }
        cx.notify();
    }

    /// US-58 / 完整设置：`清空` → empty draft (auto-detect on next launch).
    pub fn act_settings_clear_game_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_game_path_editable() {
            return;
        }
        if self.model.set_game_launch_path_draft(String::new()) {
            self.sync_game_path_input(window, cx);
            self.announce("已清空游戏启动路径");
            self.after_change(window, cx);
        }
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-55 journal (角色与卷宗)
    // ------------------------------------------------------------------

    fn run_journal_job(&mut self, job: JournalJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_bg = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.inspect_snapshot(job_bg.snapshot_id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_journal(&job, result);
                if finish == JournalFinish::Failed {
                    let msg = this
                        .model
                        .state
                        .journal
                        .as_ref()
                        .and_then(|j| j.error.clone())
                        .unwrap_or_else(|| "读取卷宗失败".to_string());
                    desktop::logging::log("journal.err", &msg);
                    this.announce(msg);
                } else {
                    desktop::logging::log(
                        "journal.loaded",
                        &format!(
                            "snapshot={} result={:?}",
                            job.snapshot_id, finish
                        ),
                    );
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn dispatch_journal_job(
        &mut self,
        job: Option<JournalJob>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match job {
            Some(job) => {
                self.f9.reset();
                self.focus_later(FocusAfter::JournalClose, cx);
                self.after_change(window, cx);
                cx.notify();
                self.run_journal_job(job, cx);
            }
            None => {
                if let Some(t) = self.model.state.toast.as_ref() {
                    self.announce(t.text.clone());
                }
                self.after_change(window, cx);
                cx.notify();
            }
        }
    }

    /// US-55: open the journal for the selected snapshot (deleted/missing
    /// selection falls back to the newest visible snapshot of the profile).
    /// With no snapshot an Info notice is shown and no modal opens.
    pub fn act_open_journal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job = self.model.open_journal();
        self.dispatch_journal_job(job, window, cx);
    }

    /// Open the journal modal for an explicit `snapshot_id` (including deleted
    /// recycle-bin rows from the snapshot context menu).
    pub fn act_open_journal_for(
        &mut self,
        snapshot_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job = self.model.open_journal_for(snapshot_id);
        self.dispatch_journal_job(job, window, cx);
    }

    /// US-55: detail action `角色与装备` — same modal / same action.
    pub fn act_open_journal_from_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.act_open_journal(window, cx);
    }

    /// US-55: close the journal (Esc / 关闭 / ×); focus returns to the root.
    pub fn act_close_journal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_journal() {
            desktop::logging::log("journal.close", "closed by user");
            window.focus(&self.focus.root, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-55: switch the character rail (out-of-range indices ignored).
    pub fn act_journal_select_character(
        &mut self,
        index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.journal_select_character(index) {
            self.after_change_no_window(cx);
            cx.notify();
        }
    }

    /// US-55: `重试` in the journal error state.
    pub fn act_journal_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.journal_retry() {
            self.after_change(window, cx);
            cx.notify();
            self.run_journal_job(job, cx);
        }
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-56 export
    // ------------------------------------------------------------------

    fn run_export_job(&mut self, job: ExportJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_bg = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    service.export_snapshot(job_bg.snapshot_id, &job_bg.dest, job_bg.overwrite)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_export(&job, result);
                match finish {
                    ExportFinish::Success {
                        path,
                        filename,
                        overwritten,
                    } => {
                        desktop::logging::log(
                            "export.ok",
                            &format!(
                                "snapshot={} file={} overwritten={} path={}",
                                job.snapshot_id,
                                filename,
                                overwritten,
                                path.display()
                            ),
                        );
                        let text = this
                            .model
                            .state
                            .toast
                            .as_ref()
                            .map(|t| t.text.clone())
                            .unwrap_or_default();
                        this.announce(text);
                        match b5_platform::reveal_in_explorer(&path) {
                            Ok(()) => desktop::logging::log(
                                "export.reveal.ok",
                                &format!("path={}", path.display()),
                            ),
                            Err(err) => {
                                desktop::logging::log("export.reveal.err", &err);
                                this.model.add_integration_warning(format!(
                                    "导出成功，但无法在资源管理器中显示：{err}"
                                ));
                            }
                        }
                    }
                    ExportFinish::Failed(msg) => {
                        desktop::logging::log(
                            "export.err",
                            &format!("snapshot={} err={}", job.snapshot_id, msg),
                        );
                        this.announce(format!("导出失败：{msg}"));
                    }
                    ExportFinish::Ignored => {}
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// US-56: detail action `导出`. Captures the selected snapshot, lets the
    /// user pick a directory (native dialog on the UI thread; TEST-ONLY env
    /// `GV_B5_EXPORT_DIR` bypasses the dialog for headless smoke runs), asks
    /// core for the target path, then either shows the same-name overwrite
    /// confirmation or starts the background export job.
    pub fn act_export_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pick) = self.model.begin_export_select() else {
            if let Some(t) = self.model.state.toast.as_ref() {
                if t.tone == ToastTone::Error || t.tone == ToastTone::Info {
                    self.announce(t.text.clone());
                }
            }
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        self.f9.reset();
        self.after_change(window, cx);
        cx.notify();

        let start = self
            .model
            .state
            .last_export_dir
            .clone()
            .unwrap_or_else(b5_platform::default_export_dir);
        // TEST-ONLY (debug or `--features test-hooks`): when GV_B5_EXPORT_DIR
        // is set (non-empty), skip the native directory picker and use that
        // directory directly. Standard release builds always show the picker
        // on a dedicated STA worker thread so Win32's modal message loop never
        // re-enters `&mut GraceApp`.
        if let Some(dir) = platform::test_hook_env("GV_B5_EXPORT_DIR") {
            self.finish_export_dir_pick(pick, Ok(Some(PathBuf::from(dir))), window, cx);
            return;
        }
        let hwnd = self.effective_hwnd(window);
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    b5_platform::run_picker_on_sta_thread(move || {
                        b5_platform::pick_export_dir(hwnd, &start)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_export_dir_pick(pick, picked, window, cx);
            });
        })
        .detach();
    }

    fn finish_export_dir_pick(
        &mut self,
        pick: gracevault_app::model::ExportPick,
        picked: Result<Option<PathBuf>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = match picked {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                // Cancelled: no export, no error.
                self.model.cancel_export_select();
                self.after_change(window, cx);
                cx.notify();
                return;
            }
            Err(e) => {
                desktop::logging::log("export.dir.err", &e);
                self.model.cancel_export_select();
                let msg = format!("选择导出目录失败：{e}");
                self.model.state.last_error = Some(e);
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
                cx.notify();
                return;
            }
        };
        let target = match self.model.service().export_target_path(pick.snapshot_id, &dest) {
            Ok(path) => path,
            Err(e) => {
                desktop::logging::log("export.target.err", &e.message);
                self.model.cancel_export_select();
                let msg = format!("无法导出：{}", e.message);
                self.model.state.last_error = Some(e.message);
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
                cx.notify();
                return;
            }
        };
        let exists = target.exists();
        match self
            .model
            .begin_export_target(&pick, dest, target, exists)
        {
            ExportStart::Started(job) => {
                desktop::logging::log(
                    "export.begin",
                    &format!(
                        "snapshot={} overwrite={} path={}",
                        job.snapshot_id,
                        job.overwrite,
                        job.target_path.display()
                    ),
                );
                self.run_export_job(job, cx);
            }
            ExportStart::NeedsConfirm => {
                let msg = "同名文件已存在，请确认是否覆盖导出副本";
                self.announce(msg);
                self.focus_later(FocusAfter::ExportCancel, cx);
            }
            ExportStart::Unavailable => {
                if let Some(t) = self.model.state.toast.as_ref() {
                    self.announce(t.text.clone());
                }
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    /// Alias used by older call sites / docs: same as [`Self::act_export_selected`].
    #[allow(dead_code)]
    pub fn act_open_export_for_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.act_export_selected(window, cx);
    }

    /// US-56: `取消` / `×` / Esc in the overwrite confirmation: cancel only the
    /// export, leaving the detail page and snapshot untouched.
    pub fn act_export_confirm_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_export_confirm() {
            desktop::logging::log("export.confirm.cancel", "user cancelled overwrite");
            window.focus(&self.focus.root, cx);
            self.announce("已取消导出");
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-56: `覆盖并导出`: only the chosen export copy is replaced
    /// (`overwrite = true`); the vault / live save are never touched.
    pub fn act_export_confirm_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.confirm_export_overwrite() {
            desktop::logging::log(
                "export.begin",
                &format!(
                    "snapshot={} overwrite={} path={}",
                    job.snapshot_id,
                    job.overwrite,
                    job.target_path.display()
                ),
            );
            self.run_export_job(job, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-57 open save location
    // ------------------------------------------------------------------

    /// US-57: `打开存档位置` — resolve the current profile's save directory
    /// (fallback parent when missing) and open it in Explorer.
    pub fn act_open_save_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.service().save_location_target() {
            Ok(target) => {
                let open = b5_platform::open_folder(&target.path);
                match &open {
                    Ok(()) => desktop::logging::log(
                        "location.open",
                        &format!(
                            "path={} fallback={} note={}",
                            target.path.display(),
                            target.fallback,
                            target.note.clone().unwrap_or_default()
                        ),
                    ),
                    Err(e) => desktop::logging::log(
                        "location.open.err",
                        &format!("path={} err={}", target.path.display(), e),
                    ),
                }
                let _finish = self.model.finish_open_save_location(&target, open);
                let text = self
                    .model
                    .state
                    .toast
                    .as_ref()
                    .map(|t| t.text.clone())
                    .unwrap_or_default();
                self.announce(text);
            }
            Err(e) => {
                desktop::logging::log("location.open.err", &e.message);
                let text = format!("无法打开存档位置：{}", e.message);
                self.model.state.last_error = Some(e.message);
                self.model.show_notice(text.clone(), ToastTone::Error);
                self.announce(text);
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-58 start game
    // ------------------------------------------------------------------

    /// US-58: `启动游戏` — resolve the configured / auto-detected executable,
    /// run `ShellExecuteW` on the background executor, hide the main window to
    /// the tray only on success, and report read-only mode without blocking.
    pub fn act_start_game(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.model.begin_game_launch() else {
            if let Some(t) = self.model.state.toast.as_ref() {
                if t.tone == ToastTone::Error || t.tone == ToastTone::Info {
                    self.announce(t.text.clone());
                }
            }
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        desktop::logging::log(
            "launch.begin",
            &format!(
                "configured={} target={} readonly={}",
                plan.configured_path, plan.target, plan.readonly
            ),
        );
        self.after_change(window, cx);
        cx.notify();
        let target = plan.target.clone();
        cx.spawn(async move |this, cx| {
            let path_for_bg = target.clone();
            let result = cx
                .background_executor()
                .spawn(async move { b5_platform::launch_game(&path_for_bg) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match this.model.finish_game_launch(&plan, result) {
                    GameLaunchFinish::Launched { target, readonly } => {
                        desktop::logging::log("launch.ok", &format!("path={target}"));
                        // Hide first: `external_feedback` routes to the HUD only
                        // when the main window is hidden/unfocused. Showing the
                        // read-only notice before hiding put it in a main-window
                        // toast that disappeared with the window (B5 review P1).
                        this.after_change(window, cx);
                        this.hide_main_window(window, cx);
                        if readonly {
                            // US-54/58: read-only notice without blocking launch.
                            this.external_feedback(
                                window,
                                cx,
                                "已启动游戏",
                                "当前为只读，游戏进度不会写入磁盘",
                                ToastTone::Info,
                            );
                        } else {
                            this.announce("已启动游戏");
                        }
                        this.after_change(window, cx);
                    }
                    GameLaunchFinish::Failed(msg) => {
                        desktop::logging::log(
                            "launch.err",
                            &format!("path={target} err={msg}"),
                        );
                        this.announce(format!("无法启动游戏：{msg}"));
                        this.after_change(window, cx);
                    }
                    GameLaunchFinish::Ignored => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // Batch 7 (B7-5) — Settings storage usage stats & manual cleanup
    // ------------------------------------------------------------------

    /// Kick off an async read-only `storage_stats` query for the open Settings
    /// modal without blocking the GPUI UI thread.
    pub fn start_storage_stats_load(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.model.begin_storage_stats() else {
            return;
        };
        let svc = self.model.service().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { svc.storage_stats() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = &result {
                    desktop::logging::log("storage.stats.err", &err.message);
                }
                this.model.finish_storage_stats(token, result);
                cx.notify();
            });
        })
        .detach();
    }

    /// Open the vault root directory (`index.db`, `blobs/`, `thumbs/`) in
    /// Windows Explorer.
    pub fn act_open_vault_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault_dir = self.model.service().vault_dir();
        match b5_platform::open_folder(&vault_dir) {
            Ok(()) => {
                desktop::logging::log(
                    "vault.open_location",
                    &format!("path={}", vault_dir.display()),
                );
                let text = format!("已打开保险库目录：{}", vault_dir.display());
                self.model.show_notice(text.clone(), ToastTone::Info);
                self.announce(text);
            }
            Err(err) => {
                desktop::logging::log(
                    "vault.open_location.err",
                    &format!("path={} err={err}", vault_dir.display()),
                );
                let text = format!("无法打开保险库目录：{err}");
                self.model.state.last_error = Some(err);
                self.model.show_notice(text.clone(), ToastTone::Error);
                self.announce(text);
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    /// Trigger an immediate expired recycle-bin cleanup (>30 days) on the
    /// background executor using the standard `begin_manual_cleanup` /
    /// `finish_manual_cleanup` write protocol, then refresh the displayed
    /// Settings storage stats if Settings is still open.
    pub fn act_cleanup_expired_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game_path_browsing
            || self
                .model
                .state
                .settings_modal
                .as_ref()
                .is_none_or(|m| m.busy || m.storage_stats_loading)
        {
            return;
        }
        let Some(job) = self.model.begin_manual_cleanup() else {
            return;
        };
        let svc = self.model.service().clone();
        self.after_change(window, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { svc.cleanup_expired() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match &result {
                    Ok(purged) => desktop::logging::log(
                        "storage.cleanup_expired.ok",
                        &format!("purged={purged}"),
                    ),
                    Err(err) => {
                        desktop::logging::log("storage.cleanup_expired.err", &err.message);
                    }
                }
                let _ = this.model.finish_manual_cleanup(job, result);
                if let Some(toast) = this.model.state.toast.as_ref() {
                    this.announce(toast.text.clone());
                }
                if this.model.state.settings_modal.is_some() {
                    this.start_storage_stats_load(cx);
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn short_time(secs: i64) -> String {
    use chrono::Local;
    use chrono::TimeZone as _;
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".to_string())
}

/// Convert a GPUI key-down event into the canonical hotkey text understood by
/// `gracevault_core::desktop::HotkeyBinding::parse` (e.g. `Ctrl+Shift+F8`).
/// Pure modifier presses return `None` (the capture row keeps waiting).
fn keystroke_to_binding(event: &KeyDownEvent) -> Option<String> {
    let k = event.keystroke.key.to_lowercase();
    if matches!(
        k.as_str(),
        "control"
            | "ctrl"
            | "alt"
            | "shift"
            | "platform"
            | "win"
            | "windows"
            | "super"
            | "meta"
            | "command"
            | "function"
            | "fn"
    ) {
        return None;
    }
    let key = match k.as_str() {
        "escape" => "Escape".to_string(),
        "tab" => "Tab".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "space" => "Space".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        _ => {
            let upper = k.to_uppercase();
            let is_fn = upper.starts_with('F')
                && upper.len() >= 2
                && upper[1..].chars().all(|c| c.is_ascii_digit());
            if upper.chars().count() == 1 || is_fn {
                upper
            } else {
                k
            }
        }
    };
    let mods = event.keystroke.modifiers;
    let mut parts: Vec<String> = Vec::new();
    if mods.control {
        parts.push("Ctrl".into());
    }
    if mods.alt {
        parts.push("Alt".into());
    }
    if mods.shift {
        parts.push("Shift".into());
    }
    if mods.platform {
        parts.push("Win".into());
    }
    parts.push(key);
    Some(parts.join("+"))
}

/// US-59 best effort: Windows sets `SM_SHUTTINGDOWN` while ending the session;
/// if our close hook runs in that window we exit directly (no ask dialog, no
/// hide-to-tray). Untestable without ending the real session (recorded as a
/// runtime exception in the B4 review).
fn system_shutting_down() -> bool {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_SHUTTINGDOWN,
        ) != 0
    }
}

impl Render for GraceApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            let first_frame_ms = self.started_at.elapsed().as_millis();
            desktop::logging::log(
                "startup.perf",
                &format!("first_frame_ms={first_frame_ms}"),
            );
            eprintln!("GraceVault GPUI first frame rendered ({first_frame_ms} ms)");
            // Finish non-critical Win32 tray + global hotkey setup right after
            // the first frame has flushed so startup remains snappy.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.ensure_desktop_initialized(cx);
                });
            })
            .detach();
        }
        ui::render(self, window, cx)
    }
}

/// A tiny helper for UI modules that need the current busy label.
#[allow(dead_code)]
pub fn busy_label(state: &AppState) -> &'static str {
    state.busy.label()
}

#[allow(dead_code)]
pub fn busy_is_restore(state: &AppState) -> bool {
    matches!(state.busy, Busy::Restoring | Busy::UndoingRestore)
}

#[allow(dead_code)]
pub fn toast_tone_is_error(tone: ToastTone) -> bool {
    tone == ToastTone::Error
}

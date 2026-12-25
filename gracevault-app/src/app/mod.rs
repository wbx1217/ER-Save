//! GPUI shell for ER-Save. Business state lives in `model::AppModel`; this
//! module owns GPUI concerns: input entities, focus handles, keyboard routing,
//! background jobs, toast timers, theme polling, and image cache.

mod desktop_events;
mod hotkeys_tray;
mod journal_export;
mod keyboard;
mod settings;
mod snapshots;
mod workers;

use crate::ui;
use gracevault_app::desktop;
use gracevault_app::model::{AppModel, AppState, Busy, ToastTone};
use gracevault_app::theme::{self, Palette, ThemeChoice};
use gracevault_core::desktop::{F9Timer, TrayView};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Cap decoded thumbnail cache to keep RAM/VRAM bounded even across long
/// browsing sessions (evicted thumbnails reload from local disk in <2 ms).
const MAX_THUMB_CACHE: usize = 8;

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
    /// Settings numeric input for `interval_minutes` (1–180).
    pub interval_input: Entity<InputState>,
    /// Settings numeric input for `max_keep` (1–500).
    pub max_keep_input: Entity<InputState>,
    pub focus: FocusHandles,
    pub images: HashMap<i64, Arc<Image>>,
    pub image_order: VecDeque<i64>,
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
    /// Active left-rail category tab in the Settings modal: 0=常规, 1=快捷键, 2=存储.
    pub settings_tab: u8,
    /// Monotonic counter incremented when the profile switcher opens/closes (drives chevron + entrance motion).
    pub profile_menu_seq: u64,
    /// Monotonic counter incremented when the active profile switches (drives icon + launch-card pulse).
    pub profile_switch_seq: u64,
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
        let interval_input = cx.new(|cx| InputState::new(window, cx).placeholder("10"));
        let max_keep_input = cx.new(|cx| InputState::new(window, cx).placeholder("30"));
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
                let current = this.model.active_profile_launch_path_draft();
                if value != current {
                    this.model.set_active_profile_launch_path_draft(value);
                    this.after_change_no_window(cx);
                    cx.notify();
                }
            }
        });
        let interval_sub = cx.subscribe(&interval_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if this.model.state.settings_modal.is_none() {
                    return;
                }
                let value = this.interval_input.read(cx).value().to_string();
                if this.model.set_interval_text(&value) {
                    this.after_change_no_window(cx);
                    cx.notify();
                }
            }
        });
        let max_keep_sub = cx.subscribe(&max_keep_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if this.model.state.settings_modal.is_none() {
                    return;
                }
                let value = this.max_keep_input.read(cx).value().to_string();
                if this.model.set_max_keep_text(&value) {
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
            interval_input,
            max_keep_input,
            focus,
            images: HashMap::new(),
            image_order: VecDeque::new(),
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
            settings_tab: 0,
            profile_menu_seq: 0,
            profile_switch_seq: 0,
            _subscriptions: vec![search_sub, note_sub, game_path_sub, interval_sub, max_keep_sub],
        };
        if let Some(d) = app.desktop.as_ref() {
            let hwnd = d.main_hwnd;
            let warnings = d.warnings.clone();
            app.main_hwnd = hwnd;
            if !warnings.is_empty() {
                let _ = app.model.set_integration_warnings(warnings);
            }
        }
        if app.main_hwnd == 0 {
            app.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        desktop::window::apply_window_icon(app.main_hwnd);
        app.sync_dwm_titlebar();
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
        // Re-apply our active app theme to the Win11 DWM titlebar whenever
        // Windows emits a system appearance change (GPUI's built-in handler
        // resets DWMWA_USE_IMMERSIVE_DARK_MODE to the OS theme).
        let appearance_sub = cx.observe_window_appearance(window, |this, _window, _cx| {
            this.sync_dwm_titlebar();
        });
        app._subscriptions.push(appearance_sub);
        app
    }

    pub fn sync_dwm_titlebar(&self) {
        let p = self.palette();
        desktop::window::apply_dwm_titlebar_theme(self.main_hwnd, &p);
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


    pub(super) fn after_change_no_window(&mut self, cx: &mut Context<Self>) {
        let _ = self.model.drain_warnings();
        self.arm_toast(cx);
    }

    pub(super) fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_search_input(window, cx);
        self.after_change_no_window(cx);
        self.resume_hotkeys_if_idle();
        self.sync_tray(cx);
        if self.pending_exit {
            self.maybe_finish_pending_exit(window, cx);
        }
    }

    pub(super) fn sync_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self.model.state.view.query.clone();
        let cur = self.search_input.read(cx).value().to_string();
        if cur != want {
            self.search_input.update(cx, |state, cx| {
                state.set_value(want, window, cx);
            });
        }
    }

    pub(super) fn sync_note_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn sync_game_path_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self.model.active_profile_launch_path_draft();
        let cur = self.game_path_input.read(cx).value().to_string();
        if cur != want {
            self.game_path_input.update(cx, |state, cx| {
                state.set_value(want, window, cx);
            });
        }
    }

    pub(super) fn sync_settings_numeric_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.model.state.settings_modal.as_ref() else {
            return;
        };
        let want_interval = modal.draft.interval_minutes.to_string();
        let want_max_keep = modal.draft.max_keep.to_string();
        if self.interval_input.read(cx).value().as_ref() != want_interval {
            self.interval_input.update(cx, |state, cx| {
                state.set_value(want_interval, window, cx);
            });
        }
        if self.max_keep_input.read(cx).value().as_ref() != want_max_keep {
            self.max_keep_input.update(cx, |state, cx| {
                state.set_value(want_max_keep, window, cx);
            });
        }
    }

    /// B5: native dialogs need the main window HWND; resolve lazily when the
    /// runtime did not provide one (headless construction / tests).
    pub(super) fn effective_hwnd(&mut self, window: &mut Window) -> isize {
        if self.main_hwnd == 0 {
            self.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        self.main_hwnd
    }

    pub(super) fn arm_toast(&mut self, cx: &mut Context<Self>) {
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

    /// Lazily load a JPEG thumbnail from the service into the bounded LRU cache.
    /// Returns true when the image is available for `img(Arc<Image>)`.
    pub fn ensure_thumb(&mut self, id: i64) -> bool {
        if self.images.contains_key(&id) {
            self.touch_thumb_lru(id);
            return true;
        }
        if self.image_failed.contains(&id) || !self.model.has_thumb(id) {
            return false;
        }
        match self.model.service().thumbnail_bytes(id) {
            Ok(Some(bytes)) if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 => {
                let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                self.images.insert(id, image);
                self.touch_thumb_lru(id);
                while self.images.len() > MAX_THUMB_CACHE {
                    if let Some(evicted) = self.image_order.pop_front() {
                        self.images.remove(&evicted);
                    } else {
                        break;
                    }
                }
                true
            }
            _ => {
                self.image_failed.insert(id);
                false
            }
        }
    }

    fn touch_thumb_lru(&mut self, id: i64) {
        if let Some(pos) = self.image_order.iter().position(|&x| x == id) {
            self.image_order.remove(pos);
        }
        self.image_order.push_back(id);
    }

    /// Release all cached thumbnail images (called when hiding to tray).
    pub(super) fn clear_thumb_cache(&mut self) {
        self.images.clear();
        self.image_order.clear();
        self.image_failed.clear();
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

    pub(super) fn focus_restore_or_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn focus_rename_or_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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


impl Render for GraceApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            let first_frame_ms = self.started_at.elapsed().as_millis();
            desktop::logging::log(
                "startup.perf",
                &format!("first_frame_ms={first_frame_ms}"),
            );
            eprintln!("ER-Save GPUI first frame rendered ({first_frame_ms} ms)");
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

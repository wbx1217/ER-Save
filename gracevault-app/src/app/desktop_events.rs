//! Window close handling, desktop event loop, tray sync, shortcut help, and hotkey capture.

use super::{short_time, GraceApp};
use gracevault_app::desktop;
use gracevault_app::model::{CloseChoice, HotkeyField, ToastTone};
use gracevault_core::desktop::{build_tray_view, CloseBehavior, CloseContext, CloseDecision};
use gpui_kit::*;
use std::time::Duration;

impl GraceApp {
    // ------------------------------------------------------------------
    // Batch 4: desktop integration (tray, global hotkeys, close, autostart)
    // ------------------------------------------------------------------

    pub(super) fn install_close_handler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            entity
                .update(cx, |this, cx| this.should_close(window, cx))
                .unwrap_or(true)
        });
    }

    /// Unified close hook for the title-bar X, Alt+F4 and taskbar close
    /// (US-59/66). Returns `true` only when GPUI may destroy the main window.
    pub(super) fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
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

    pub(super) fn start_desktop_events(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn handle_desktop_event(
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

    pub(super) fn effective_main_visible(&self) -> bool {
        desktop::window::is_effectively_visible(self.main_hwnd)
    }

    /// RT-03: anything that can write a snapshot (normal busy save/restore,
    /// auto attempt, or a tray save running beside a dialog) keeps the app
    /// from exiting until it finishes.
    pub(super) fn write_in_flight(&self) -> bool {
        !self.model.state.busy.is_idle()
            || self.model.is_auto_attempt_in_flight()
            || self.quick_saves_in_flight > 0
    }

    /// US-67/66: toast only when the main window is actually visible AND in
    /// the foreground; HUD when hidden, minimized, or unfocused (including the
    /// locked-desktop case where no window is foreground). GPUI's cached
    /// `is_window_active` alone is not enough here.
    pub(super) fn should_use_hud(&self, window: &Window, cx: &App) -> bool {
        crate::hud::should_use_hud(window, cx)
            || !self.effective_main_visible()
            || !desktop::window::is_foreground(self.main_hwnd)
    }

    /// Refresh the tray menu from the current model state (deduplicated so
    /// frequent `after_change` calls do not rebuild the native menu each tick).
    pub(super) fn sync_tray(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn show_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn hide_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_hwnd == 0 {
            self.main_hwnd = desktop::window::main_hwnd_from_window(window);
        }
        let ok = desktop::window::hide_main(self.main_hwnd);
        if ok {
            self.clear_thumb_cache();
            desktop::window::trim_working_set();
        }
        desktop::logging::log(
            "window.hide",
            &format!("hwnd=0x{:X} dispatched={}", self.main_hwnd, ok),
        );
        self.after_change(window, cx);
        self.sync_tray(cx);
        cx.notify();
    }

    pub(super) fn toggle_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.effective_main_visible() {
            self.hide_main_window(window, cx);
        } else {
            self.show_main_window(window, cx);
        }
    }

    pub(super) fn prepare_quit(&mut self) {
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

    pub(super) fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn maybe_finish_pending_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn resume_hotkeys_if_idle(&mut self) {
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

    pub(super) fn suspend_hotkeys_for_capture(&mut self) {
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


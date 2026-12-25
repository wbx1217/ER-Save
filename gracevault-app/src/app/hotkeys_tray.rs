//! Global hotkey dispatch, F9 double-tap confirm, tray actions, and settings OS side effects.

use super::{short_time, GraceApp};
use gracevault_app::desktop;
use gracevault_app::model::{AppSettings, ProfileKey, ToastTone};
use gracevault_core::desktop::{F9Outcome, F9Target, HotkeyAction};
use gpui_kit::*;
use std::path::PathBuf;

impl GraceApp {
    // -------------------------- global hotkeys --------------------------

    pub(super) fn global_actions_blocked(&self, window: &Window, cx: &App) -> bool {
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let note_focused = self.note_input.read(cx).focus_handle(cx).is_focused(window);
        let game_path_focused = self
            .game_path_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let interval_focused = self
            .interval_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let max_keep_focused = self
            .max_keep_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        search_focused
            || note_focused
            || game_path_focused
            || interval_focused
            || max_keep_focused
            || self.model.has_blocking_dialog_for_global_action()
            || self.model.is_settings_capturing()
    }

    pub(super) fn handle_hotkey(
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

    /// True when F9 is pressed while Elden Ring is running and our main window
    /// is NOT focused — in this scenario the second F9 press restores silently
    /// in the background with HUD feedback instead of yanking the player out
    /// of the game to the desktop.
    fn f9_should_restore_silently(&self, window: &Window, cx: &App) -> bool {
        self.should_use_hud(window, cx)
            && (self.model.game_running() || gracevault_core::auto_backup::detect_game_running())
    }

    /// Run an in-game silent F9 restore on the background executor and report
    /// the outcome via the non-activating top-right HUD (never steals focus).
    fn run_silent_quick_restore(
        &mut self,
        job: gracevault_app::model::RestoreJob,
        target_label: String,
        cx: &mut Context<Self>,
    ) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    service.restore(&job_for.key, job_for.target_id, job_for.confirm.as_ref())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_restore(job, result);
                match finish {
                    gracevault_app::model::RestoreFinish::Success => {
                        let rebuilt = this
                            .model
                            .success_state()
                            .map(|s| s.rebuilt)
                            .unwrap_or(false);
                        // Return inspector to Detail so subsequent in-game F8/F9
                        // hotkeys are not blocked by the stale result page.
                        let _ = this.model.success_done();
                        let title = format!("已还原 · {target_label}");
                        let subtitle = if rebuilt {
                            "已重建存档 · 标题界面点「继续游戏」生效"
                        } else {
                            "已建还原点 · 标题界面点「继续游戏」生效"
                        };
                        desktop::logging::log(
                            "hotkey.f9.quick_restore.ok",
                            &format!("rebuilt={rebuilt} target={target_label}"),
                        );
                        this.announce(title.clone());
                        crate::hud::show(cx, title, subtitle, crate::hud::HudTone::Success);
                    }
                    gracevault_app::model::RestoreFinish::Error => {
                        let msg = this
                            .model
                            .error_state()
                            .map(|e| e.message.clone())
                            .unwrap_or_else(|| "还原失败，请稍后重试".to_string());
                        // Return inspector to Detail so subsequent in-game F8/F9
                        // hotkeys remain active; keep full error in log/last_error.
                        let _ = this.model.back_to_detail();
                        desktop::logging::log("hotkey.f9.quick_restore.err", &msg);
                        this.announce(format!("还原失败：{msg}"));
                        crate::hud::show(cx, "还原失败", "", crate::hud::HudTone::Error);
                    }
                    gracevault_app::model::RestoreFinish::Repreview(_)
                    | gracevault_app::model::RestoreFinish::Ignored => {}
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// US-63: double F9 within 3 s.
    /// * While Elden Ring is running and the main window is in the background:
    ///   restores directly without stealing game focus (auto-creates safety
    ///   restore point + atomic write + HUD success/error feedback).
    /// * Outside the game (or while the main window is focused): brings the
    ///   main window forward and opens the interactive restore confirmation.
    pub(super) fn handle_f9_hotkey(&mut self, now_ms: u64, window: &mut Window, cx: &mut Context<Self>) {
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
        let silent_in_game = self.f9_should_restore_silently(window, cx);
        match self.f9.press(now_ms, target) {
            F9Outcome::NoTarget => {
                desktop::logging::log("hotkey.f9", "no visible restore target");
            }
            F9Outcome::FirstPress { target } => {
                if self.should_use_hud(window, cx) {
                    let hint = if silent_in_game {
                        "再按一次 F9 直接还原"
                    } else {
                        gracevault_core::desktop::F9_FIRST_PRESS_HINT
                    };
                    self.announce(hint.to_string());
                    crate::hud::show(
                        cx,
                        hint,
                        format!("目标：{}", target.label),
                        crate::hud::HudTone::Info,
                    );
                } else {
                    let msg = self.model.show_f9_first_hint(&target.label);
                    self.announce(msg);
                }
                desktop::logging::log(
                    "hotkey.f9.first",
                    &format!("silent_in_game={silent_in_game} {}", target.label),
                );
                self.after_change(window, cx);
                cx.notify();
            }
            F9Outcome::Confirm { target } => {
                let _ = self.model.clear_f9_hint();
                let key = ProfileKey::new(target.profile_key.0.clone(), target.profile_key.1.clone());
                if silent_in_game {
                    desktop::logging::log(
                        "hotkey.f9.confirm.silent",
                        &format!("snapshot_id={} direct in-game restore", target.snapshot_id),
                    );
                    match self
                        .model
                        .begin_quick_restore_for_snapshot(target.snapshot_id, &key)
                    {
                        Some(job) => {
                            crate::hud::show(
                                cx,
                                "正在还原存档…",
                                format!("目标：{}", target.label),
                                crate::hud::HudTone::Info,
                            );
                            self.after_change(window, cx);
                            self.run_silent_quick_restore(job, target.label, cx);
                        }
                        None => {
                            desktop::logging::log(
                                "hotkey.f9.confirm.silent.rejected",
                                "model refused quick restore",
                            );
                            crate::hud::show(cx, "还原失败", "", crate::hud::HudTone::Error);
                            self.after_change(window, cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                // Non-game or foreground window: hide first-press HUD, bring
                // main window forward, and open the visual confirmation page.
                crate::hud::hide(cx);
                desktop::logging::log(
                    "hotkey.f9.confirm",
                    &format!("snapshot_id={} opening restore confirmation", target.snapshot_id),
                );
                self.show_main_window(window, cx);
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

    pub(super) fn tray_recent(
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

    pub(super) fn tray_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn tray_quick_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.write_in_flight() {
            desktop::logging::log("save.tray.busy", "ignored while a write is in flight");
            return;
        }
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
                        let rate_limited =
                            err.kind == gracevault_core::service::ErrorKind::RateLimited;
                        let msg = err.message.clone();
                        this.model
                            .show_notice(format!("保存失败：{msg}"), ToastTone::Error);
                        this.announce(format!("保存失败：{msg}"));
                        desktop::logging::log(
                            "save.tray.err",
                            &format!("starred={} profile={} err={}", starred, key.filename, msg),
                        );
                        if this.should_use_hud(window, cx) {
                            if rate_limited {
                                crate::hud::show(
                                    cx,
                                    "请勿重复保存",
                                    "",
                                    crate::hud::HudTone::Info,
                                );
                            } else {
                                crate::hud::show(
                                    cx,
                                    "保存失败",
                                    "",
                                    crate::hud::HudTone::Error,
                                );
                            }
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
    pub(super) fn external_feedback(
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
    pub(super) fn apply_os_side_effects(&mut self, old: &AppSettings, new: &AppSettings) -> Result<(), String> {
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

    pub(super) fn rollback_autostart(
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
    pub(super) fn rollback_os_side_effects(&mut self, old: &AppSettings, new: &AppSettings) {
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

}

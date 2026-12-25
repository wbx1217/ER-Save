//! Settings dialog actions, profile menu, game launch path, and vault storage cleanup.

use super::{FocusAfter, GraceApp};
use gracevault_app::b5_platform;
use gracevault_app::desktop;
use gracevault_app::model::{AppSettings, SettingsSaveOutcome, ToastTone};
use gpui_kit::*;

impl GraceApp {
    // ------------------------------------------------------------------
    // Settings v0
    // ------------------------------------------------------------------

    pub fn act_open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_settings() {
            self.settings_tab = 0;
            self.sync_game_path_input(window, cx);
            self.sync_settings_numeric_inputs(window, cx);
            self.start_storage_stats_load(cx);
            self.focus_later(FocusAfter::SettingsToggle, cx);
            self.after_change(window, cx);
            cx.notify();
        } else {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_settings_tab(&mut self, tab: u8, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = tab.min(2);
        if self.settings_tab != clamped {
            self.settings_tab = clamped;
            if clamped == 0 {
                self.sync_game_path_input(window, cx);
                self.sync_settings_numeric_inputs(window, cx);
            }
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
                if self.settings_tab == 0 {
                    window.focus(&self.focus.settings_toggle, cx);
                } else {
                    window.focus(&self.focus.settings_save, cx);
                }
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

    // ---- Batch 3: profile menu / read-only / settings v1 ----------------

    pub fn act_toggle_profile_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game_path_browsing {
            return;
        }
        let was_open = self.model.state.profile_menu.open;
        let opened = self.model.toggle_profile_menu();
        if opened != was_open {
            self.profile_menu_seq = self.profile_menu_seq.wrapping_add(1);
            self.after_change(window, cx);
            if opened {
                window.focus(&self.focus.profile_first, cx);
            } else {
                window.focus(&self.focus.root, cx);
            }
        }
        cx.notify();
    }

    pub fn act_close_profile_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.game_path_browsing {
            return;
        }
        if self.model.close_profile_menu() {
            self.profile_menu_seq = self.profile_menu_seq.wrapping_add(1);
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_choose_profile(
        &mut self,
        key: gracevault_app::model::ProfileKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.game_path_browsing {
            return;
        }
        self.f9.reset();
        let ok = self.model.choose_profile(&key);
        self.profile_menu_seq = self.profile_menu_seq.wrapping_add(1);
        if ok {
            self.profile_switch_seq = self.profile_switch_seq.wrapping_add(1);
            self.announce("已切换档案");
        }
        self.after_change(window, cx);
        window.focus(&self.focus.root, cx);
        cx.notify();
    }

    /// Pick and immediately bind a launch executable/script for one profile
    /// (called from the Profile Switcher modal).
    pub fn act_browse_profile_launch_path(
        &mut self,
        key: gracevault_app::model::ProfileKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.game_path_browsing || self.model.is_busy() {
            return;
        }
        let current = self
            .model
            .state
            .settings
            .display_launch_path_for_profile(&key.steam_id, &key.filename)
            .unwrap_or("")
            .to_string();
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
                match picked {
                    Ok(Some(path)) => {
                        desktop::logging::log(
                            "profile.launch_path.bind",
                            &format!("{} -> {}", key.filename, path),
                        );
                        let _ = this.model.save_profile_launch_path(&key, path);
                        if let Some(t) = this.model.state.toast.as_ref() {
                            this.announce(t.text.clone());
                        }
                        this.after_change(window, cx);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        desktop::logging::log("profile.launch_path.err", &e);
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

    /// Clear one profile's bound launch executable/script immediately.
    pub fn act_clear_profile_launch_path(
        &mut self,
        key: gracevault_app::model::ProfileKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.game_path_browsing || self.model.is_busy() {
            return;
        }
        desktop::logging::log("profile.launch_path.clear", &key.filename);
        let _ = self.model.save_profile_launch_path(&key, String::new());
        if let Some(t) = self.model.state.toast.as_ref() {
            self.announce(t.text.clone());
        }
        self.after_change(window, cx);
        cx.notify();
    }

    /// Auto-detect Steam Elden Ring and bind it directly to one profile.
    pub fn act_detect_profile_launch_path(
        &mut self,
        key: gracevault_app::model::ProfileKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.game_path_browsing || self.model.is_busy() {
            return;
        }
        match b5_platform::detect_game_path() {
            Some(path) => {
                desktop::logging::log(
                    "profile.launch_path.detect.ok",
                    &format!("{} -> {}", key.filename, path),
                );
                let _ = self.model.save_profile_launch_path(&key, path);
                if let Some(t) = self.model.state.toast.as_ref() {
                    self.announce(t.text.clone());
                }
                self.after_change(window, cx);
            }
            None => {
                desktop::logging::log("profile.launch_path.detect.err", "not detected");
                let msg = "未检测到 Steam 版法环，请手动浏览选择启动文件".to_string();
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
            }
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

    pub fn act_settings_step_interval(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.step_interval_draft(delta).is_some() {
            self.sync_settings_numeric_inputs(window, cx);
            cx.notify();
        }
    }

    pub fn act_settings_set_interval(&mut self, minutes: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.set_interval_draft(minutes) {
            self.sync_settings_numeric_inputs(window, cx);
            cx.notify();
        }
    }

    pub fn act_settings_step_max_keep(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.step_max_keep_draft(delta).is_some() {
            self.sync_settings_numeric_inputs(window, cx);
            cx.notify();
        }
    }

    pub fn act_settings_set_max_keep(&mut self, max_keep: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.set_max_keep_draft(max_keep) {
            self.sync_settings_numeric_inputs(window, cx);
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
    pub(super) fn finish_settings_noncommit(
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
    pub(super) fn finish_settings_commit(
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

    pub(super) fn finish_settings_os_failure(&mut self, msg: String, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn settings_game_path_editable(&self) -> bool {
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
        let current = self.model.active_profile_launch_path_draft();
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
                        if this.model.set_active_profile_launch_path_draft(path) {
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
                if self.model.set_active_profile_launch_path_draft(path.clone()) {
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
        if self.model.set_active_profile_launch_path_draft(String::new()) {
            self.sync_game_path_input(window, cx);
            self.announce("已清空游戏启动路径");
            self.after_change(window, cx);
        }
        cx.notify();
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

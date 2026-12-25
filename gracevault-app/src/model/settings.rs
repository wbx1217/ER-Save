//! Settings modal state machine, numeric/hotkey/game-path drafts, and async vault storage stats.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Settings
    // -----------------------------------------------------------------------

    /// Open the settings modal from `service.settings()`. Draft starts equal
    /// to the current settings, initial values are snapshotted for dirty
    /// tracking, and the prune preview is computed up front. Closes note
    /// editing, lightbox and any purge confirmation. Returns `false` (with an
    /// error toast) when reading settings fails or a write is in flight.
    pub fn open_settings(&mut self) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        // B5: never stack settings on top of the journal / export flow.
        if self.state.journal.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
        {
            return false;
        }
        match self.service.settings() {
            Ok(settings) => {
                let preview = self.service.preview_settings(&settings);
                let initial_auto_backup = settings.auto_backup_enabled;
                let initial_interval_minutes = settings.interval_minutes;
                let initial_max_keep = settings.max_keep;
                let initial_close_behavior = settings.close_behavior.clone();
                let initial_auto_start = settings.auto_start;
                let initial_hotkey_save = settings.hotkey_save.clone();
                let initial_hotkey_star_save = settings.hotkey_star_save.clone();
                let initial_hotkey_restore = settings.hotkey_restore.clone();
                let initial_hotkey_toggle_window = settings.hotkey_toggle_window.clone();
                let initial_game_launch_path = settings.game_launch_path.clone();
                let initial_profile_launch_paths = settings.profile_launch_paths.clone();
                self.state.settings = settings.clone();
                self.state.settings_modal = Some(SettingsModal {
                    draft: settings,
                    initial_auto_backup,
                    initial_interval_minutes,
                    initial_max_keep,
                    initial_close_behavior,
                    initial_auto_start,
                    initial_hotkey_save,
                    initial_hotkey_star_save,
                    initial_hotkey_restore,
                    initial_hotkey_toggle_window,
                    initial_game_launch_path,
                    initial_profile_launch_paths,
                    errors: Vec::new(),
                    preview: Some(preview),
                    confirm_prune: None,
                    busy: false,
                    confirm_discard: false,
                    storage_stats: None,
                    storage_stats_loading: false,
                    storage_stats_error: None,
                });
                self.pending_storage_stats = None;
                self.state.note_editing = None;
                self.state.note_error = None;
                self.state.lightbox = None;
                self.state.context_menu = None;
                self.state.purge_confirm = None;
                // B4: only one overlay at a time; a close confirmation / help
                // dialog / stale capture must never survive behind settings.
                self.state.close_confirm = None;
                self.state.shortcut_help_open = false;
                self.state.hotkey_capture = None;
                self.state.hotkey_capture_error = None;
                // The profile panel lives in the sidebar under the settings
                // overlay; close it so it is not left open behind the modal.
                self.state.profile_menu.open = false;
                self.state.profile_menu.readonly_error = None;
                self.f9_hint_token = None;
                self.touch();
                true
            }
            Err(e) => {
                self.state.last_error = Some(e.message.clone());
                self.push_toast(
                    format!("打开设置失败：{}", e.message),
                    None,
                    ToastTone::Error,
                );
                self.touch();
                false
            }
        }
    }

    /// `关闭设置` / Esc. With a pending prune confirmation, Esc cancels the
    /// nested confirmation and keeps the modal open. With unsaved sound changes
    /// it sets `confirm_discard = true` and keeps the modal open (the UI shows
    /// "放弃未保存的修改？" and calls `force_close_settings()` to confirm or
    /// `cancel_discard_settings()` to stay). Otherwise closes immediately.
    /// Returns `true` when the modal was closed.
    pub fn close_settings(&mut self) -> bool {
        if self.state.settings_modal.is_none() {
            return false;
        }
        if self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.busy)
            .unwrap_or(false)
        {
            return false;
        }
        // US-60/82: while capturing a hotkey, Esc / 关闭 only cancels the
        // capture row; the settings modal itself stays open.
        if self.state.hotkey_capture.take().is_some() {
            self.state.hotkey_capture_error = None;
            self.touch();
            return false;
        }
        let action = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.confirm_prune.is_some() {
                m.confirm_prune = None;
                m.errors.clear();
                0
            } else if m.is_dirty() && !m.confirm_discard {
                m.confirm_discard = true;
                0
            } else if m.is_dirty() {
                // Already asking for discard confirmation: wait for
                // `force_close_settings()` (or `cancel_discard_settings()`).
                0
            } else {
                1
            }
        };
        if action == 1 {
            self.state.settings_modal = None;
            self.pending_storage_stats = None;
            self.state.hotkey_capture = None;
            self.state.hotkey_capture_error = None;
            self.touch();
            true
        } else {
            self.touch();
            false
        }
    }

    /// Discard the draft and close the settings modal (confirm button of the
    /// unsaved-changes prompt). Ignored while saving.
    pub fn force_close_settings(&mut self) -> bool {
        let can = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| !m.busy)
            .unwrap_or(false);
        if !can {
            return false;
        }
        self.state.settings_modal = None;
        self.pending_storage_stats = None;
        self.state.hotkey_capture = None;
        self.state.hotkey_capture_error = None;
        self.touch();
        true
    }

    // -----------------------------------------------------------------------
    // B7: Async storage stats & manual expired recycle cleanup
    // -----------------------------------------------------------------------

    /// Start an async read-only `service.storage_stats()` load for the open
    /// settings modal. Returns a generation token (`None` when the settings
    /// modal is not open), sets `storage_stats_loading = true` and clears any
    /// previous `storage_stats_error`.
    pub fn begin_storage_stats(&mut self) -> Option<u64> {
        self.state.settings_modal.as_ref()?;
        let token = self.next_token();
        self.pending_storage_stats = Some(token);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.storage_stats_loading = true;
            m.storage_stats_error = None;
        }
        self.touch();
        Some(token)
    }

    /// Complete an async `service.storage_stats()` load. Ignores stale tokens
    /// (e.g. if the settings modal was closed/reopened or a newer refresh was
    /// started). Returns `true` when stats were applied.
    pub fn finish_storage_stats(
        &mut self,
        token: u64,
        result: Result<VaultStorageStats, ServiceError>,
    ) -> bool {
        if self.pending_storage_stats != Some(token) {
            return false;
        }
        if self.state.settings_modal.is_none() {
            self.pending_storage_stats = None;
            return false;
        }
        self.pending_storage_stats = None;
        match result {
            Ok(stats) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.storage_stats = Some(stats);
                    m.storage_stats_loading = false;
                    m.storage_stats_error = None;
                }
                self.touch();
                true
            }
            Err(e) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.storage_stats_loading = false;
                    m.storage_stats_error = Some(e.message.clone());
                }
                self.state.last_error = Some(e.message);
                self.touch();
                false
            }
        }
    }

    /// Begin a manual `service.cleanup_expired()` write job triggered from
    /// Settings. Refuses when another write, export, read-only command, or
    /// settings operation is already in flight. Sets `state.busy =
    /// Busy::CleaningExpired` and locks the open settings modal (`busy = true`)
    /// until [`Self::finish_manual_cleanup`] runs with the matching token.
    pub fn begin_manual_cleanup(&mut self) -> Option<CleanupJob> {
        if !self.state.busy.is_idle()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
            || self.state.profile_menu.readonly_busy
            || self
                .state
                .settings_modal
                .as_ref()
                .is_some_and(|m| m.busy)
        {
            return None;
        }
        let token = self.next_token();
        self.clear_undo_affordances();
        self.state.context_menu = None;
        self.state.busy = Busy::CleaningExpired;
        self.pending_job = Some(token);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.busy = true;
        }
        self.state.last_error = None;
        self.touch();
        Some(CleanupJob { token })
    }

    /// Complete a manual `service.cleanup_expired()` run triggered from
    /// Settings. Ignores mismatched/stale tokens, clears `Busy::CleaningExpired`
    /// and unlocks the settings modal (if still open), reloads
    /// profiles/snapshots when `purged > 0`, pushes a clear Chinese toast, and
    /// surfaces `OutcomeUncertain` errors as a persistent error banner as well.
    /// Returns `true` on `Ok`.
    pub fn finish_manual_cleanup(
        &mut self,
        job: CleanupJob,
        result: Result<usize, ServiceError>,
    ) -> bool {
        if self.pending_job != Some(job.token) {
            return false;
        }
        self.pending_job = None;
        self.state.busy = Busy::Idle;
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.busy = false;
        }
        match result {
            Ok(purged) => {
                if purged > 0 {
                    self.refresh_after_write();
                    self.state.last_error = None;
                    self.push_toast(
                        format!("已清理 {purged} 项超过 30 天的回收站存档"),
                        None,
                        ToastTone::Success,
                    );
                } else {
                    let _ = self.drain_warnings();
                    self.state.last_error = None;
                    self.push_toast(
                        "回收站中没有已过期的存档".to_string(),
                        None,
                        ToastTone::Info,
                    );
                }
                self.touch();
                true
            }
            Err(e) => {
                if e.kind == ErrorKind::OutcomeUncertain {
                    let _ = self.reload();
                    let _ = self.collect_notices();
                    let _ = self.drain_warnings();
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Error,
                        title: "清理过期存档结果不确定".to_string(),
                        message: e.message.clone(),
                    });
                }
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Stay in the settings modal after the unsaved-changes prompt.
    pub fn cancel_discard_settings(&mut self) -> bool {
        let changed = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.confirm_discard {
                m.confirm_discard = false;
                true
            } else {
                false
            }
        };
        if changed {
            self.touch();
        }
        changed
    }

    /// Whether the settings draft has unsaved changes.
    pub fn is_settings_dirty(&self) -> bool {
        self.state
            .settings_modal
            .as_ref()
            .map(|m| m.is_dirty())
            .unwrap_or(false)
    }

    /// Apply one edit to the editable fields of the settings draft. Clears old
    /// errors; when the draft returns to all initial values a pending discard
    /// prompt is cleared too. Returns `false` when the modal is not open or is
    /// busy.
    pub(super) fn edit_settings_draft(&mut self, edit: impl FnOnce(&mut AppSettings)) -> bool {
        // US-60/82: while a hotkey capture row is waiting for a key press the
        // rest of the draft is locked; only `apply_hotkey_capture` /
        // `cancel_hotkey_capture` may change state.
        if self.state.hotkey_capture.is_some() {
            return false;
        }
        let ok = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.busy {
                false
            } else {
                let before = m.draft.clone();
                edit(&mut m.draft);
                if !settings_editable_equal(&m.draft, &before) {
                    m.errors.clear();
                    if !m.is_dirty() {
                        m.confirm_discard = false;
                    }
                }
                true
            }
        };
        if ok {
            if self.state.hotkey_capture.is_none() {
                self.state.hotkey_capture_error = None;
            }
            self.touch();
        }
        ok
    }

    /// Edit the automatic-backup master switch (controls launch/exit/auto).
    pub fn set_auto_backup_draft(&mut self, enabled: bool) -> bool {
        self.edit_settings_draft(|d| d.auto_backup_enabled = enabled)
    }

    /// Edit the automatic-backup interval draft (validated 1–180 by core on
    /// save; out-of-range values stay in the draft so the error is shown).
    pub fn set_interval_draft(&mut self, minutes: u32) -> bool {
        self.edit_settings_draft(|d| d.interval_minutes = minutes)
    }

    /// Edit `max_keep` draft (validated 1–500 by core on save).
    pub fn set_max_keep_draft(&mut self, max_keep: u32) -> bool {
        self.edit_settings_draft(|d| d.max_keep = max_keep)
    }

    /// Text-field entry for the interval: parses digits (trimmed); empty or
    /// non-numeric text becomes 0 so core `validate_settings` reports the
    /// 1–180 error on save instead of the UI inventing its own rule.
    pub fn set_interval_text(&mut self, text: &str) -> bool {
        let minutes = text.trim().parse::<u32>().unwrap_or(0);
        self.set_interval_draft(minutes)
    }

    /// Text-field entry for `max_keep` (same rules as [`Self::set_interval_text`]).
    pub fn set_max_keep_text(&mut self, text: &str) -> bool {
        let max_keep = text.trim().parse::<u32>().unwrap_or(0);
        self.set_max_keep_draft(max_keep)
    }

    /// Edit the close-behaviour draft (`ask` / `tray` / `exit`). Validation is
    /// left to `service.preview_settings` on save (an invalid value stays in
    /// the draft so the core error is shown).
    pub fn set_close_behavior_draft(&mut self, value: &str) -> bool {
        self.edit_settings_draft(|d| d.close_behavior = value.to_string())
    }

    /// Edit the auto-start draft (`开机自启`).
    pub fn set_auto_start_draft(&mut self, enabled: bool) -> bool {
        self.edit_settings_draft(|d| d.auto_start = enabled)
    }

    /// B5: edit the game launch path draft (`game_launch_path`). Trims
    /// surrounding whitespace and one pair of matching quotes; an empty string
    /// is allowed (meaning "auto-detect Steam"). Goes through
    /// `edit_settings_draft` so hotkey capture / busy lock and dirty
    /// recalculation are respected; no other field is touched.
    pub fn set_game_launch_path_draft(&mut self, path: String) -> bool {
        let normalized = normalize_game_launch_path(&path);
        self.edit_settings_draft(|d| d.game_launch_path = normalized)
    }

    /// Launch path draft value for the currently active profile (falls back to
    /// `game_launch_path` only for vanilla `ER0000.sl2` or when no profile is active).
    pub fn active_profile_launch_path_draft(&self) -> String {
        let settings = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| &m.draft)
            .unwrap_or(&self.state.settings);
        match self.state.active_profile.as_ref() {
            Some(profile) => settings
                .display_launch_path_for_profile(&profile.steam_id, &profile.filename)
                .unwrap_or("")
                .to_string(),
            None => settings.game_launch_path.clone(),
        }
    }

    /// Edit the launch path draft for the currently active profile.
    ///
    /// Mod saves and multi-profile setups store per-profile overrides so each
    /// save stays bound to its own launcher; single vanilla setups keep using
    /// the legacy `game_launch_path` field cleanly.
    pub fn set_active_profile_launch_path_draft(&mut self, path: String) -> bool {
        let normalized = normalize_game_launch_path(&path);
        let active = self
            .state
            .active_profile
            .as_ref()
            .map(|p| (p.steam_id.clone(), p.filename.clone()));
        let multi = self.state.profiles.len() >= 2;
        self.edit_settings_draft(move |d| {
            if let Some((steam_id, filename)) = active {
                let vanilla = is_vanilla_save_filename(&filename);
                if !vanilla || multi {
                    d.set_launch_path_for_profile(&steam_id, &filename, normalized.clone());
                    if vanilla && normalized.is_empty() {
                        d.game_launch_path.clear();
                    }
                } else {
                    d.set_launch_path_for_profile(&steam_id, &filename, String::new());
                    d.game_launch_path = normalized;
                }
            } else {
                d.game_launch_path = normalized;
            }
        })
    }

    /// Immediately persist one profile's bound launch path (used from the
    /// Profile Switcher modal without touching unrelated settings drafts).
    pub fn save_profile_launch_path(
        &mut self,
        key: &ProfileKey,
        path: String,
    ) -> Result<AppSettings, ServiceError> {
        if !self.state.busy.is_idle() {
            let err = ServiceError::new(ErrorKind::Conflict, "正在执行其他操作，请稍候");
            self.push_toast(err.message.clone(), None, ToastTone::Error);
            self.touch();
            return Err(err);
        }
        let normalized = normalize_game_launch_path(&path);
        match self.service.set_profile_launch_path(key, &normalized) {
            Ok(updated) => {
                self.state.settings = updated.clone();
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.initial_profile_launch_paths = updated.profile_launch_paths.clone();
                    m.draft.profile_launch_paths = updated.profile_launch_paths.clone();
                    if is_vanilla_save_filename(&key.filename) && normalized.is_empty() {
                        m.initial_game_launch_path = updated.game_launch_path.clone();
                        m.draft.game_launch_path = updated.game_launch_path.clone();
                    }
                }
                self.state.last_error = None;
                let msg = if normalized.is_empty() {
                    "已清除启动路径绑定".to_string()
                } else {
                    let base = std::path::Path::new(&normalized)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&normalized);
                    format!("已绑定启动程序：{base}")
                };
                self.push_toast(msg, None, ToastTone::Success);
                self.touch();
                Ok(updated)
            }
            Err(e) => {
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message.clone(), None, ToastTone::Error);
                self.touch();
                Err(e)
            }
        }
    }

    /// Edit one hotkey draft value directly (tests / programmatic). The UI
    /// uses capture (`begin_hotkey_capture` + `apply_hotkey_capture`) so the
    /// binding is validated as it is entered; `save_settings` re-validates all
    /// four with the core policy either way.
    pub fn set_hotkey_draft(&mut self, field: HotkeyField, value: impl Into<String>) -> bool {
        let value = value.into();
        self.edit_settings_draft(move |d| field.set_value(d, value))
    }

    /// Hotkey value currently shown by the settings modal draft (falls back to
    /// the persisted setting when the modal is closed).
    pub fn hotkey_draft(&self, field: HotkeyField) -> String {
        self.state
            .settings_modal
            .as_ref()
            .map(|m| field.value(&m.draft).to_string())
            .unwrap_or_else(|| field.value(&self.state.settings).to_string())
    }

    /// Step buttons: clamp to the valid range and update the draft. Returns the
    /// new value (for syncing the text field), or `None` when not editable.
    pub fn step_interval_draft(&mut self, delta: i64) -> Option<u32> {
        let cur = self.state.settings_modal.as_ref()?.draft.interval_minutes as i64;
        let next = (cur + delta).clamp(1, 180) as u32;
        self.set_interval_draft(next).then_some(next)
    }

    /// Step `max_keep` within 1–500. Returns the new value.
    pub fn step_max_keep_draft(&mut self, delta: i64) -> Option<u32> {
        let cur = self.state.settings_modal.as_ref()?.draft.max_keep as i64;
        let next = (cur + delta).clamp(1, 500) as u32;
        self.set_max_keep_draft(next).then_some(next)
    }

    /// Recompute `service.preview_settings(&draft)` and store it on the modal
    /// (also returned for convenience). `None` when no modal is open.
    pub fn settings_preview(&mut self) -> Option<SettingsPreview> {
        let draft = self.state.settings_modal.as_ref()?.draft.clone();
        let preview = self.service.preview_settings(&draft);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.preview = Some(preview.clone());
        }
        self.touch();
        Some(preview)
    }

    /// `保存` in the settings modal.
    ///
    /// Recomputes the prune preview. Validation/scan errors fill `modal.errors`
    /// and return `Failed`. When `total_prune > 0` and the prune was not yet
    /// confirmed, nothing is saved: `confirm_prune = Some(preview)` and
    /// `NeedsPruneConfirm(preview)` is returned (the UI shows the confirmation).
    /// Otherwise the service applies the draft (sync) and:
    /// * success: `settings` updated, modal closed, profiles/snapshots reloaded,
    ///   toast `设置已保存` (+ `，并清理 N 条旧自动存档` when rows were pruned),
    ///   warnings become a warning banner, `Saved(outcome)`;
    /// * failure: modal stays open with `errors = [message]`, `confirm_prune`
    ///   cleared, `last_error` set, `Failed(error)`.
    pub fn save_settings(&mut self) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        // US-60/82: never persist while a hotkey capture row is still waiting
        // for a key press (the draft may not reflect what the user is typing).
        if self.state.hotkey_capture.is_some() {
            let message = "请先完成快捷键捕获或按 Esc 取消".to_string();
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = vec![message.clone()];
            }
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        let draft = modal.draft.clone();
        let preview = self.service.preview_settings(&draft);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.preview = Some(preview.clone());
            m.errors.clear();
        }
        // US-60: `preview_settings` only checks empty/duplicate hotkeys; the
        // core `validate_hotkeys` policy additionally rejects unparseable
        // strings and reserved system keys. Use it as the authoritative
        // hotkey error set and keep the remaining preview errors (interval,
        // max_keep, close_behavior, scan errors) unchanged.
        let hotkey_errors = validate_hotkey_values(&draft);
        let mut errors: Vec<String> = if hotkey_errors.is_empty() {
            preview.errors.clone()
        } else {
            let mut out = hotkey_errors;
            out.extend(
                preview
                    .errors
                    .iter()
                    .filter(|e| !e.starts_with("快捷键"))
                    .cloned(),
            );
            out
        };
        errors.dedup();
        if !errors.is_empty() {
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = errors.clone();
            }
            let message = errors.join("；");
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        let already_confirmed = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.confirm_prune.is_some())
            .unwrap_or(false);
        if preview.total_prune > 0 && !already_confirmed {
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.confirm_prune = Some(preview.clone());
            }
            self.touch();
            return SettingsSaveOutcome::NeedsPruneConfirm(preview);
        }
        self.apply_settings_now(already_confirmed)
    }

    /// `确认清理并保存`: apply the draft with `confirm_prune = true`
    /// (`service.apply_settings(&draft, true)`). Requires a prune confirmation
    /// to be pending (`confirm_prune = Some`); if none is pending, the draft is
    /// applied with pruning confirmed anyway (only reachable from a stale UI).
    pub fn confirm_settings_prune(&mut self) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        if self.state.hotkey_capture.is_some() {
            let message = "请先完成快捷键捕获或按 Esc 取消".to_string();
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = vec![message.clone()];
            }
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        if modal.confirm_prune.is_none() {
            let draft = modal.draft.clone();
            let preview = self.service.preview_settings(&draft);
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.preview = Some(preview.clone());
                m.confirm_prune = Some(preview);
            }
        }
        self.apply_settings_now(true)
    }

    /// Cancel the prune confirmation: back to the settings modal, nothing
    /// saved, draft intact.
    pub fn cancel_settings_prune(&mut self) -> bool {
        let changed = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.busy {
                return false;
            }
            let had = m.confirm_prune.take().is_some();
            m.errors.clear();
            had
        };
        if changed {
            self.touch();
        }
        changed
    }

    pub(super) fn apply_settings_now(&mut self, confirm_prune: bool) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        let draft = modal.draft.clone();
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.busy = true;
            m.errors.clear();
        }
        self.state.busy = Busy::ApplyingSettings;
        self.clear_undo_affordances();
        let result = self.service.apply_settings(&draft, confirm_prune);
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                self.state.settings = outcome.settings.clone();
                // US-44: turning the master switch off cancels all three
                // automatic kinds immediately — clear the retry/notice mirror
                // now; the engine's next tick also drops due/retry state.
                if !outcome.settings.auto_backup_enabled {
                    self.state.auto.retrying = false;
                    self.state.auto.failure_notified = false;
                }
                self.state.settings_modal = None;
                self.pending_storage_stats = None;
                self.state.hotkey_capture = None;
                self.state.hotkey_capture_error = None;
                self.state.last_error = None;
                let pruned: usize = outcome.pruned.iter().map(|p| p.removed).sum();
                self.refresh_after_write();
                let text = if pruned > 0 {
                    format!("设置已保存，并清理 {pruned} 条旧自动存档")
                } else {
                    "设置已保存".to_string()
                };
                let tone = if outcome.warnings.is_empty() {
                    ToastTone::Success
                } else {
                    ToastTone::Info
                };
                self.push_toast(text, None, tone);
                if !outcome.warnings.is_empty() {
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Warning,
                        title: "设置已保存，但有警告".to_string(),
                        message: outcome.warnings.join("\n"),
                    });
                }
                self.touch();
                SettingsSaveOutcome::Saved(outcome)
            }
            Err(e) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.busy = false;
                    m.errors = vec![e.message.clone()];
                    m.confirm_prune = None;
                }
                self.state.last_error = Some(e.message.clone());
                self.touch();
                SettingsSaveOutcome::Failed(e)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Batch 4: settings v2 — hotkey capture, close behavior / auto-start
    // -----------------------------------------------------------------------

    /// Begin capturing a new binding for `field` (US-60). Only when the
    /// settings modal is open on its main page (not saving, not in the prune /
    /// discard confirmation), no write is in flight and no other overlay is up.
    /// Clears old errors; the draft is NOT changed until
    /// [`AppModel::apply_hotkey_capture`] succeeds. Returns `true` when capture
    /// is now active for `field`.
    pub fn begin_hotkey_capture(&mut self, field: HotkeyField) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let can = match self.state.settings_modal.as_ref() {
            Some(m) => !m.busy && m.confirm_prune.is_none() && !m.confirm_discard,
            None => false,
        };
        if !can
            || self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.profile_menu.open
            || self.state.close_confirm.is_some()
            || self.state.shortcut_help_open
        {
            return false;
        }
        self.state.hotkey_capture = Some(field);
        self.state.hotkey_capture_error = None;
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.errors.clear();
        }
        self.state.last_error = None;
        self.touch();
        true
    }

    /// Cancel the active hotkey capture row (`Esc` / `取消捕获`). Never closes
    /// the settings modal and never modifies the draft. Returns `true` when a
    /// capture (or stale capture error) was cleared.
    pub fn cancel_hotkey_capture(&mut self) -> bool {
        let had_capture = self.state.hotkey_capture.take().is_some();
        let had_error = self.state.hotkey_capture_error.take().is_some();
        if had_capture || had_error {
            self.touch();
            true
        } else {
            false
        }
    }

    /// Apply a captured binding (`binding_text`, e.g. `Ctrl+Shift+F8`) to the
    /// draft field through the core `desktop::validate_hotkeys` policy
    /// (parse, reserved keys, duplicate after normalization) while the capture
    /// row is open:
    /// * failure: draft unchanged, capture row stays open,
    ///   `state.hotkey_capture_error` holds the readable message and the same
    ///   message is returned as `Err`;
    /// * success: the draft gets the canonical `Display` form (`shift + f8` →
    ///   `Shift+F8`), capture + error are cleared and pending errors cleared.
    pub fn apply_hotkey_capture(
        &mut self,
        field: HotkeyField,
        binding_text: &str,
    ) -> Result<(), String> {
        if self.state.settings_modal.is_none() {
            let message = "设置未打开，无法修改快捷键".to_string();
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        let busy = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.busy)
            .unwrap_or(false);
        if busy || !self.state.busy.is_idle() {
            let message = "正在执行其他操作，请稍候".to_string();
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        match self.state.hotkey_capture {
            Some(active) if active == field => {}
            Some(_) => {
                let message = "当前正在捕获其他快捷键，请先按 Esc 取消".to_string();
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
            None => {
                let message = "请先点击“修改”开始捕获快捷键".to_string();
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
        }
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return Err("设置未打开，无法修改快捷键".to_string());
        };
        let raw = binding_text.trim();
        let mut candidate = modal.draft.clone();
        field.set_value(&mut candidate, raw.to_string());
        let errors = validate_hotkey_values(&candidate);
        if !errors.is_empty() {
            let message = errors.join("；");
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        // Valid: normalize to the canonical Display form via the same core
        // parser that validated it.
        let canonical = match desktop::HotkeyBinding::parse(raw) {
            Ok(binding) => binding.to_string(),
            Err(reason) => {
                let message = format!("快捷键无效：{reason}");
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
        };
        field.set_value(&mut candidate, canonical);
        let Some(m) = self.state.settings_modal.as_mut() else {
            return Err("设置未打开，无法修改快捷键".to_string());
        };
        m.draft = candidate;
        m.errors.clear();
        if !m.is_dirty() {
            m.confirm_discard = false;
        }
        self.state.hotkey_capture = None;
        self.state.hotkey_capture_error = None;
        self.state.last_error = None;
        self.touch();
        Ok(())
    }

    /// True while a settings hotkey row is waiting for a key press (US-82: the
    /// app must pause global hotkeys and ignore save/restore shortcuts).
    pub fn is_settings_capturing(&self) -> bool {
        self.state.is_settings_capturing()
    }

}

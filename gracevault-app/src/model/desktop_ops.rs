//! Close confirmation, F9 hints, shortcut help, integration warnings, and tray/F9 restore targets.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Batch 4: close confirmation (US-59)
    // -----------------------------------------------------------------------

    /// Open the close confirmation dialog with `remember = false` (default
    /// focus must be `取消` on the UI side). Idempotent: returns `false` when
    /// already open. Preserves all other state and refuses to stack on another
    /// overlay / hotkey capture so it can never be hidden behind one.
    pub fn open_close_confirm(&mut self) -> bool {
        if self.state.close_confirm.is_some() {
            return false;
        }
        if self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.settings_modal.is_some()
            || self.state.profile_menu.open
            || self.state.shortcut_help_open
            || self.state.hotkey_capture.is_some()
            || self.state.journal.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
        {
            return false;
        }
        self.state.context_menu = None;
        self.state.close_confirm = Some(CloseConfirmState::default());
        self.touch();
        true
    }

    /// Toggle `以后都这样（可在设置改回）` in the open close dialog.
    pub fn toggle_close_remember(&mut self) -> bool {
        let Some(state) = self.state.close_confirm.as_mut() else {
            return false;
        };
        state.remember = !state.remember;
        self.touch();
        true
    }

    /// Cancel the close dialog (`取消` / `×` / `Esc`). Leaves other state as-is.
    pub fn cancel_close_confirm(&mut self) -> bool {
        let had = self.state.close_confirm.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    /// True while the close confirmation dialog is showing.
    pub fn is_close_confirm_open(&self) -> bool {
        self.state.is_close_confirm_open()
    }

    /// Resolve `choice` against the dialog's `remember` flag through the core
    /// policy (`resolve_close_ask`). `None` when the dialog is closed. The
    /// caller persists `persist_behavior` (via `service.set_close_behavior_only`,
    /// never prune), then hides/exits/stays; `CloseDecision::Ask` means the
    /// choice was Cancel (stay in the window, do not re-open the dialog).
    pub fn close_choice_action(&self, choice: CloseChoice) -> Option<CloseAskResult> {
        self.state.close_choice_action(choice)
    }

    // -----------------------------------------------------------------------
    // Batch 4: F9 hints, notices, shortcut help, integration warnings
    // -----------------------------------------------------------------------

    /// US-63: first F9 press hint for the in-app (window visible + focused)
    /// route. A plain Info toast with no action and no focus change; text is
    /// exactly `再按一次 F9 确认还原`, with the target time/title as an optional
    /// subtitle line when `target_label` is non-empty. For the hidden/unfocused
    /// route the app shows the same title/subtitle through HUD instead.
    /// Returns the toast text.
    pub fn show_f9_first_hint(&mut self, target_label: &str) -> String {
        let text = desktop::F9_FIRST_PRESS_HINT.to_string();
        let label = target_label.trim();
        let subtitle = if label.is_empty() {
            None
        } else {
            Some(format!("目标：{label}"))
        };
        self.push_toast_with_subtitle(text.clone(), subtitle, None, ToastTone::Info);
        self.f9_hint_token = self.state.toast.as_ref().map(|t| t.token);
        text
    }

    /// Remove the F9 first-press hint if it is still the visible toast (a newer
    /// toast is left alone). Returns `true` when the hint toast was removed.
    pub fn clear_f9_hint(&mut self) -> bool {
        let token = self.f9_hint_token.take();
        let matches = token.is_some()
            && self
                .state
                .toast
                .as_ref()
                .map(|t| Some(t.token) == token)
                .unwrap_or(false);
        if !matches {
            return false;
        }
        self.state.toast = None;
        self.state.undo_save = None;
        self.state.undo_delete = None;
        self.touch();
        true
    }

    /// Push plain, action-less feedback (tray quick save / tray star-save /
    /// external events on the in-app route). Does not close dialogs; only the
    /// transient toast slot changes.
    pub fn show_notice(&mut self, text: impl Into<String>, tone: ToastTone) {
        self.push_toast(text.into(), None, tone);
    }

    /// Open the shortcut-help dialog (US-60 / B4 initial). Allowed when no
    /// dialog / note editor / hotkey capture is active; the settings modal is
    /// the one exception (its `快捷键帮助` button opens help on top of settings,
    /// returning to settings when closed). Nested prune/discard prompts or a
    /// busy save block it. The app is responsible for `?` only firing when no
    /// text input has focus.
    pub fn open_shortcut_help(&mut self) -> bool {
        if self.state.shortcut_help_open {
            return false;
        }
        if self.state.hotkey_capture.is_some() || self.state.note_editing.is_some() {
            return false;
        }
        if let Some(m) = self.state.settings_modal.as_ref() {
            if m.busy || m.confirm_prune.is_some() || m.confirm_discard {
                return false;
            }
        } else if self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.profile_menu.open
            || self.state.close_confirm.is_some()
            || self.state.journal.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
            || !self.state.inspector.is_detail()
        {
            return false;
        }
        self.state.context_menu = None;
        self.state.shortcut_help_open = true;
        self.touch();
        true
    }

    /// Close the shortcut-help dialog (`关闭` / `Esc`; the app restores focus to
    /// the settings help button or the root/list). Returns `true` when it was
    /// open.
    pub fn close_shortcut_help(&mut self) -> bool {
        if !self.state.shortcut_help_open {
            return false;
        }
        self.state.shortcut_help_open = false;
        self.touch();
        true
    }

    /// Current four hotkeys (persisted settings, canonical order).
    pub fn hotkey_bindings(&self) -> [String; 4] {
        self.state.hotkey_bindings()
    }

    /// Lines for the shortcut-help dialog (four bindings, F9 double-press, `?`).
    pub fn shortcut_help_lines(&self) -> Vec<String> {
        self.state.shortcut_help_lines()
    }

    /// Replace the persistent integration warnings (US-64/70: hotkey / tray /
    /// autostart failures). Empty strings are dropped; an empty list clears.
    /// Does not touch `state.banner` / the migration notice — `render_banner`
    /// shows these as their own persistent warning strip until dismissed.
    pub fn set_integration_warnings(&mut self, warnings: Vec<String>) -> bool {
        let cleaned: Vec<String> = warnings
            .into_iter()
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .collect();
        if self.state.integration_warnings == cleaned {
            return false;
        }
        self.state.integration_warnings = cleaned;
        self.touch();
        true
    }

    /// Append one integration warning (deduplicated). Used for runtime tray
    /// update failures etc. Returns `true` when it was added.
    pub fn add_integration_warning(&mut self, warning: impl Into<String>) -> bool {
        let warning = warning.into().trim().to_string();
        if warning.is_empty() || self.state.integration_warnings.contains(&warning) {
            return false;
        }
        self.state.integration_warnings.push(warning);
        self.touch();
        true
    }

    /// Dismiss all persistent integration warnings (`关闭` on the banner).
    pub fn dismiss_integration_warnings(&mut self) -> bool {
        let had = !self.state.integration_warnings.is_empty();
        if had {
            self.state.integration_warnings.clear();
            self.touch();
        }
        had
    }

    /// Reflect the real registry state for `开机自启` at startup (US-68: the
    /// registry is the source of truth). Updates only `state.settings.auto_start`
    /// (the UI echo); never opens/edits the settings draft and never prunes.
    /// The caller persists via `service.set_auto_start_only(actual)` first when
    /// the DB should match. Returns `true` when the echo changed.
    pub fn sync_auto_start_actual(&mut self, actual: bool) -> bool {
        if self.state.settings.auto_start == actual {
            return false;
        }
        self.state.settings.auto_start = actual;
        self.touch();
        true
    }

    /// Reflect a persisted `close_behavior` after
    /// `service.set_close_behavior_only` (US-59 `以后都这样`): updates only the
    /// in-memory settings echo so the settings modal/tray see the new value.
    pub fn sync_close_behavior_actual(&mut self, behavior: &str) -> bool {
        if self.state.settings.close_behavior == behavior {
            return false;
        }
        self.state.settings.close_behavior = behavior.to_string();
        self.touch();
        true
    }

    // -----------------------------------------------------------------------
    // Batch 4: F9 / tray restore targets (US-62/63/82)
    // -----------------------------------------------------------------------

    /// US-63: latest visible target for F9 (and the "latest snapshot" restore
    /// entry): current active profile, newest row that is not deleted and not a
    /// `pre_restore` restore point (`created_at DESC, id DESC`), independent of
    /// the current view/filter/search. `None` with no profile or no visible row.
    pub fn latest_visible_restore_target(&self) -> Option<SnapshotRecord> {
        self.state.latest_visible_restore_target()
    }

    /// True when a dialog / note editor / hotkey capture / non-detail inspector
    /// currently owns input, so a global action must only bring the window to
    /// the front (US-82) instead of replacing what is on screen.
    pub fn has_blocking_dialog_for_global_action(&self) -> bool {
        self.state.has_blocking_dialog_for_global_action()
    }

    /// US-63/82 gate for a hotkey-driven restore confirm: blocked by dialogs /
    /// note editing / capture and by any write in flight.
    pub fn f9_confirm_blocked(&self) -> bool {
        self.state.f9_confirm_blocked()
    }

    /// Tray view inputs: `(active profile, raw snapshots)` for
    /// `desktop::build_tray_view` (the core function filters visible rows of
    /// the active profile, orders newest-first and takes at most 3).
    pub fn tray_view_inputs(&self) -> (Option<TrayActiveProfile>, Vec<TraySnapshot>) {
        self.state.tray_view_inputs()
    }

    /// Recent 3 visible current-profile snapshots as tray rows (US-62).
    pub fn tray_recent_items(&self) -> Vec<TrayRecentRow> {
        self.state.tray_recent_items()
    }

    /// US-63: second F9 press (or an explicit "还原最新存档" intent) — start the
    /// normal read-only preview → confirm flow for the latest visible target.
    /// Refuses while a dialog/editor/capture/write is active (US-82) and never
    /// writes the save: the app runs `service.preview_restore(&job.key,
    /// job.target_id)` then `finish_restore_preview(job, result)`, followed by
    /// the usual `begin_restore_confirm` flow. Returns the `PreviewJob`.
    pub fn begin_restore_confirm_for_latest(&mut self) -> Option<PreviewJob> {
        if self.f9_confirm_blocked() {
            return None;
        }
        let target = self.latest_visible_restore_target()?;
        self.begin_restore_preview(target.id)
    }

    /// Tray recent / explicit snapshot restore confirmation: refuse when a
    /// dialog/editor/capture/write is active (US-82: the app only brings the
    /// window to front in that case), switch to `key`'s profile if needed, then
    /// start the read-only preview for `snapshot_id` and return the
    /// `PreviewJob` (never writes the save). A stale target shows the normal
    /// restore `Error` page rather than pretending it was restored.
    pub fn open_restore_confirm_for_snapshot(
        &mut self,
        snapshot_id: i64,
        key: &ProfileKey,
    ) -> Option<PreviewJob> {
        if self.has_blocking_dialog_for_global_action() || !self.state.busy.is_idle() {
            return None;
        }
        if self.active_key().as_ref() != Some(key) && !self.choose_profile(key) {
            return None;
        }
        self.begin_restore_preview(snapshot_id)
    }

    /// In-game silent F9 second-press restore: skips the foreground confirmation
    /// page so the player stays inside Elden Ring, while preserving the full
    /// single-writer `Busy::Restoring` lock and service safety state machine
    /// (automatic `pre_restore` safety restore point + atomic write preserving
    /// read-only attribute). Refuses when busy, blocked by a modal/editor, or
    /// targeting a deleted/ineligible snapshot.
    pub fn begin_quick_restore_for_snapshot(
        &mut self,
        snapshot_id: i64,
        key: &ProfileKey,
    ) -> Option<RestoreJob> {
        if self.has_blocking_dialog_for_global_action() || !self.state.busy.is_idle() {
            return None;
        }
        if self.active_key().as_ref() != Some(key) && !self.choose_profile(key) {
            return None;
        }
        if !self.can_restore(snapshot_id) {
            return None;
        }
        let target_record = self.record(snapshot_id).cloned();
        let target_was_rp = self.is_restore_point(snapshot_id);
        self.clear_transient();
        let token = self.next_token();
        self.state.busy = Busy::Restoring;
        self.pending_job = Some(token);
        self.state.last_error = None;
        self.touch();
        Some(RestoreJob {
            token,
            key: key.clone(),
            target_id: snapshot_id,
            confirm: None,
            mode: RestoreMode::Restore,
            from_undo: false,
            target_was_rp,
            target_record,
        })
    }

}

//! Snapshot lookups, eligibility guards, data reload / view sync, and toast helpers.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Lookups / eligibility helpers (the UI should ask the model, not re-derive)
    // -----------------------------------------------------------------------

    pub fn record(&self, id: i64) -> Option<&SnapshotRecord> {
        self.state.snapshots.iter().find(|s| s.id == id)
    }

    pub fn view_item(&self, id: i64) -> Option<&ViewItem> {
        self.state
            .output
            .items
            .iter()
            .find(|i| i.snapshot.id == id)
    }

    pub fn selected_id(&self) -> Option<i64> {
        self.state
            .output
            .selected_id
            .or(self.state.view.selected_id)
    }

    pub fn selected_item(&self) -> Option<&ViewItem> {
        self.state.output.selected_item()
    }

    pub fn selected_view_snapshot(&self) -> Option<&ViewSnapshot> {
        self.state.output.selected_item().map(|i| &i.snapshot)
    }

    pub fn selected_record(&self) -> Option<&SnapshotRecord> {
        self.selected_id().and_then(|id| self.record(id))
    }

    /// Active snapshot (not a restore point, not deleted).
    pub fn is_active_snapshot(&self, id: i64) -> bool {
        self.state.view_inputs.active.iter().any(|s| s.id == id)
    }

    /// The single active restore point.
    pub fn is_restore_point(&self, id: i64) -> bool {
        self.state
            .view_inputs
            .restore_point
            .as_ref()
            .map(|s| s.id == id)
            .unwrap_or(false)
    }

    /// A row in the recycle bin's `已删除` section.
    pub fn is_deleted(&self, id: i64) -> bool {
        self.state.view_inputs.deleted.iter().any(|s| s.id == id)
    }

    /// Restore / rebuild is allowed for active snapshots and the active RP.
    pub fn can_restore(&self, id: i64) -> bool {
        self.is_active_snapshot(id) || self.is_restore_point(id)
    }

    /// Star toggling is allowed only for active (non-RP, non-deleted) rows.
    pub fn can_toggle_star(&self, id: i64) -> bool {
        self.is_active_snapshot(id)
    }

    /// Notes may be edited on active snapshots and the active RP.
    pub fn can_edit_note(&self, id: i64) -> bool {
        self.can_restore(id)
    }

    /// Delete is allowed for active snapshots and the active RP.
    pub fn can_delete(&self, id: i64) -> bool {
        self.can_restore(id)
    }

    /// `恢复快照` is allowed only for deleted rows.
    pub fn can_rescue(&self, id: i64) -> bool {
        self.is_deleted(id)
    }

    /// `彻底删除` is allowed only for deleted rows.
    pub fn can_purge(&self, id: i64) -> bool {
        self.is_deleted(id)
    }

    pub fn has_thumb(&self, id: i64) -> bool {
        self.record(id).map(|r| r.has_thumb).unwrap_or(false)
    }

    /// Lightbox is available only when the snapshot has a thumbnail.
    pub fn can_open_lightbox(&self, id: i64) -> bool {
        self.has_thumb(id)
    }

    /// `Confirm` / `Success` / `Error` accessors for the view.
    pub fn confirm_state(&self) -> Option<&ConfirmState> {
        self.state.inspector.confirm()
    }

    pub fn success_state(&self) -> Option<&SuccessState> {
        self.state.inspector.success()
    }

    pub fn error_state(&self) -> Option<&ErrorState> {
        self.state.inspector.error()
    }

    // -----------------------------------------------------------------------
    // Internal data / view helpers
    // -----------------------------------------------------------------------

    pub(super) fn apply_snapshot_data(&mut self, data: &SnapshotData) {
        self.state.snapshots.clear();
        self.state.snapshots.extend(data.active.iter().cloned());
        if let Some(rp) = &data.restore_point {
            self.state.snapshots.push(rp.clone());
        }
        self.state.snapshots.extend(data.deleted.iter().cloned());
        self.state.view_inputs = view_inputs_from_data(data);
    }

    pub(super) fn set_empty_data(&mut self) {
        self.state.view_inputs = ViewInputs::default();
        self.state.snapshots.clear();
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
    }

    /// Reload the active profile's snapshot data and re-render. Keeps the
    /// selection when it still exists (following it to its page) and otherwise
    /// falls back to the first row of the current page. Never panics: a failed
    /// read clears the data, sets an error banner + `last_error`, and returns
    /// `false`. With no active profile the model shows the empty state.
    pub fn reload(&mut self) -> bool {
        let Some(profile) = self.state.active_profile.clone() else {
            self.set_empty_data();
            self.touch();
            return true;
        };
        let key = ProfileKey::new(profile.steam_id, profile.filename);
        match self.service.snapshot_data(&key) {
            Ok(data) => {
                self.apply_snapshot_data(&data);
                let out = self
                    .state
                    .view
                    .reconcile_keep_selection(&self.state.view_inputs);
                self.state.output = out;
                if let Some(cm) = self.state.context_menu {
                    if self.state.view_item(cm.snapshot_id).is_none() {
                        self.state.context_menu = None;
                    }
                }
                let was_failed = self.reload_failed;
                self.reload_failed = false;
                if self
                    .state
                    .banner
                    .as_ref()
                    .map(|b| b.title == RELOAD_ERROR_TITLE)
                    .unwrap_or(false)
                {
                    self.state.banner = None;
                }
                if was_failed {
                    self.state.last_error = None;
                }
                self.touch();
                true
            }
            Err(e) => {
                let message = e.message;
                self.set_empty_data();
                self.reload_failed = true;
                self.state.last_error = Some(message.clone());
                self.state.banner = Some(Banner {
                    tone: BannerTone::Error,
                    title: RELOAD_ERROR_TITLE.to_string(),
                    message: format!("{message}。请稍后重试，或重新打开应用。"),
                });
                self.touch();
                false
            }
        }
    }

    /// Clear transient inspector/editor/lightbox state and any pending preview
    /// (used when the user navigates or starts another operation).
    pub(super) fn clear_transient(&mut self) {
        if !self.state.busy.is_restore() {
            self.state.inspector = Inspector::Detail;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.context_menu = None;
        self.pending_preview = None;
    }

    /// Clear the toast and the undo records bound to it (a new toast replaces
    /// the old one; undo state is only live while its toast action is live).
    pub(super) fn clear_undo_affordances(&mut self) {
        self.state.toast = None;
        self.state.undo_save = None;
        self.state.undo_delete = None;
        self.f9_hint_token = None;
    }

    pub(super) fn reset_for_profile_change(&mut self, clear_feedback: bool) {
        self.state.view = ViewState::default();
        self.state.view_inputs = ViewInputs::default();
        self.state.snapshots.clear();
        self.state.output = view_model::render(&self.state.view_inputs, &self.state.view);
        self.state.inspector = Inspector::Detail;
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.purge_confirm = None;
        self.state.settings_modal = None;
        self.state.close_confirm = None;
        self.state.shortcut_help_open = false;
        self.state.hotkey_capture = None;
        self.state.hotkey_capture_error = None;
        self.state.context_menu = None;
        self.state.profile_menu = ProfileMenuState::default();
        self.pending_readonly = None;
        self.pending_preview = None;
        self.pending_job = None;
        self.pending_storage_stats = None;
        self.f9_hint_token = None;
        if clear_feedback {
            self.state.toast = None;
            self.state.undo_save = None;
            self.state.undo_delete = None;
        }
    }

    /// Drain `ServiceEvent::Notice` items into the persistent banner; returns
    /// the last notice as a `Banner`. Other events are consumed (the model
    /// reloads data itself).
    pub(super) fn collect_notices(&mut self) -> Option<Banner> {
        let events = self.service.drain_events();
        let mut last: Option<(String, String, String)> = None;
        for ev in events {
            if let ServiceEvent::Notice {
                title,
                message,
                tone,
            } = ev
            {
                last = Some((title, message, tone));
            }
        }
        let (title, message, tone) = last?;
        let tone = match tone.as_str() {
            "error" => BannerTone::Error,
            "success" => BannerTone::Success,
            "warning" => BannerTone::Warning,
            _ => BannerTone::Info,
        };
        let banner = Banner {
            tone,
            title,
            message,
        };
        self.state.banner = Some(banner.clone());
        self.touch();
        Some(banner)
    }

    /// Pull `service.take_warnings()` into `runtime_warnings` and (when no
    /// banner is showing) into a warning banner. Returns the drained warnings.
    pub fn drain_warnings(&mut self) -> Vec<String> {
        let warnings = self.service.take_warnings();
        if !warnings.is_empty() {
            self.state.runtime_warnings.extend(warnings.iter().cloned());
            if self.state.banner.is_none() {
                self.state.banner = Some(Banner {
                    tone: BannerTone::Warning,
                    title: "运行提示".to_string(),
                    message: warnings.join("\n"),
                });
            }
            self.touch();
        }
        warnings
    }

    /// Refresh profiles from disk + the vault and reload data. Never steals the
    /// selection; if the active profile fell back (or disappeared) the view is
    /// reset to `All / All / "" / page 0` for the new profile (or the empty
    /// state). Vault-only profiles stay selectable (they come from the service).
    pub fn refresh(&mut self) -> bool {
        let prev_key = self.active_key();
        self.state.profiles = self.service.refresh_profiles();
        self.state.active_profile = self.service.active_profile();
        let new_key = self.active_key();
        let ok;
        if prev_key != new_key && self.state.busy.is_idle() {
            self.reset_for_profile_change(true);
            if new_key.is_some() {
                ok = self.reload();
            } else {
                self.set_empty_data();
                ok = true;
            }
        } else {
            ok = self.reload();
        }
        let _ = self.collect_notices();
        let _ = self.drain_warnings();
        if ok
            && !self.state.profile_menu.readonly_busy
            && self
                .state
                .active_profile
                .as_ref()
                .map(|p| p.on_disk)
                .unwrap_or(false)
        {
            self.state.profile_menu.readonly_error = None;
        }
        self.touch();
        ok
    }

    /// Apply a profile scan produced on a background thread without blocking
    /// the UI thread. Returns `true` only when visible profile state, active
    /// selection, notices, or warnings actually changed so idle ticks trigger
    /// zero SQLite reloads and zero GPUI repaints.
    pub fn apply_background_profiles(
        &mut self,
        profiles: Vec<SaveProfile>,
        active_profile: Option<SaveProfile>,
    ) -> bool {
        let same_profile = |a: &SaveProfile, b: &SaveProfile| {
            a.steam_id == b.steam_id
                && a.filename == b.filename
                && a.modified_at == b.modified_at
                && a.is_readonly == b.is_readonly
                && a.is_active == b.is_active
                && a.on_disk == b.on_disk
        };
        let list_changed = self.state.profiles.len() != profiles.len()
            || self
                .state
                .profiles
                .iter()
                .zip(profiles.iter())
                .any(|(a, b)| !same_profile(a, b));
        let active_changed = match (&self.state.active_profile, &active_profile) {
            (Some(a), Some(b)) => !same_profile(a, b),
            (None, None) => false,
            _ => true,
        };
        let had_notices = self.collect_notices().is_some();
        let had_warnings = !self.drain_warnings().is_empty();

        if !list_changed && !active_changed && !had_notices && !had_warnings {
            return false;
        }

        let prev_key = self.active_key();
        self.state.profiles = profiles;
        self.state.active_profile = active_profile;
        let new_key = self.active_key();

        let ok = if prev_key != new_key && self.state.busy.is_idle() {
            self.reset_for_profile_change(true);
            if new_key.is_some() {
                self.reload()
            } else {
                self.set_empty_data();
                true
            }
        } else if active_changed || list_changed {
            self.reload()
        } else {
            true
        };

        if ok
            && !self.state.profile_menu.readonly_busy
            && self
                .state
                .active_profile
                .as_ref()
                .map(|p| p.on_disk)
                .unwrap_or(false)
        {
            self.state.profile_menu.readonly_error = None;
        }
        self.touch();
        true
    }

    /// After a write that may have pruned rows / dropped a vault-only profile
    /// (settings apply): refresh profiles, keep the current view, reload.
    pub(super) fn refresh_after_write(&mut self) {
        let prev_key = self.active_key();
        self.state.profiles = self.service.refresh_profiles();
        self.state.active_profile = self.service.active_profile();
        let new_key = self.active_key();
        if prev_key != new_key {
            self.reset_for_profile_change(false);
            if new_key.is_some() {
                let _ = self.reload();
            } else {
                self.set_empty_data();
            }
        } else {
            let _ = self.reload();
        }
        let _ = self.collect_notices();
        let _ = self.drain_warnings();
        if !self.state.profile_menu.readonly_busy
            && self
                .state
                .active_profile
                .as_ref()
                .map(|p| p.on_disk)
                .unwrap_or(false)
        {
            self.state.profile_menu.readonly_error = None;
        }
    }

    /// Select another profile (B3 profile panel, US-03/US-53). Persists the
    /// choice through the service, resets the view to `All / All / "" / page 0`
    /// for the new profile and selects its newest snapshot. Closes any open
    /// restore confirmation / result page / error, note editor, lightbox, purge
    /// or settings modal; when a restore confirmation or note editor was open
    /// the switch still happens and an info toast explains what was closed.
    /// Refused while a user write or the read-only command is in flight.
    pub fn select_profile(&mut self, key: &ProfileKey) -> bool {
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在执行其他操作，请稍候".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        if self.state.profile_menu.readonly_busy {
            self.push_toast(
                "正在设置只读，请稍候".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        let same_as_active = self
            .state
            .active_profile
            .as_ref()
            .map(|p| same_identity(p, key))
            .unwrap_or(false);
        if same_as_active {
            self.state.profile_menu = ProfileMenuState::default();
            self.state.last_error = None;
            self.touch();
            return true;
        }
        let had_note = self.state.note_editing.is_some();
        let had_confirm = matches!(self.state.inspector, Inspector::Confirm(_));
        match self.service.select_profile(key) {
            Ok(returned) => {
                // Re-stat the profiles so is_readonly/on_disk come from the
                // real file attributes after the switch (US-54).
                self.state.profiles = self.service.refresh_profiles();
                self.state.active_profile = self.service.active_profile().or(Some(returned));
                self.reset_for_profile_change(true);
                let _ = self.reload();
                let _ = self.collect_notices();
                self.state.last_error = None;
                if had_note || had_confirm {
                    let closed = match (had_note, had_confirm) {
                        (true, true) => "备注编辑与还原确认",
                        (true, false) => "备注编辑",
                        _ => "还原确认",
                    };
                    self.push_toast(
                        format!("已切换档案：{closed}已关闭，操作对象已切换"),
                        None,
                        ToastTone::Info,
                    );
                }
                self.touch();
                true
            }
            Err(e) => {
                self.state.profile_menu.open = false;
                self.state.profile_menu.readonly_error = None;
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Persist the acknowledgement of the one-time migration notice.
    pub fn acknowledge_migration_notice(&mut self) -> bool {
        match self.service.acknowledge_migration_notice() {
            Ok(()) => {
                self.state.migration_notice = None;
                self.touch();
                true
            }
            Err(e) => {
                self.state.last_error = Some(e.message.clone());
                self.state.banner = Some(Banner {
                    tone: BannerTone::Error,
                    title: "无法确认迁移提示".to_string(),
                    message: e.message,
                });
                self.touch();
                false
            }
        }
    }

    /// Dismiss the current persistent banner.
    pub fn dismiss_banner(&mut self) -> bool {
        let had = self.state.banner.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    // -----------------------------------------------------------------------
    // Toast
    // -----------------------------------------------------------------------

    pub(super) fn push_toast(&mut self, text: String, action: Option<ToastAction>, tone: ToastTone) {
        self.push_toast_with_subtitle(text, None, action, tone);
    }

    pub(super) fn push_toast_with_subtitle(
        &mut self,
        text: String,
        subtitle: Option<String>,
        action: Option<ToastAction>,
        tone: ToastTone,
    ) {
        // A new toast replaces the old one, including any undo action it had.
        self.state.undo_save = None;
        self.state.undo_delete = None;
        // A new toast supersedes a pending F9 hint; its old token can no longer
        // match, so `clear_f9_hint` becomes a no-op for the replacement.
        self.f9_hint_token = None;
        let token = self.next_token();
        let duration_ms = if action.is_some() {
            TOAST_ACTION_DURATION_MS
        } else {
            TOAST_DURATION_MS
        };
        self.state.toast = Some(ToastState {
            token,
            text,
            subtitle,
            action,
            duration_ms,
            tone,
        });
        self.touch();
    }

    /// The action of the currently visible toast, if any.
    pub fn toast_action(&self) -> Option<ToastAction> {
        self.state.toast.as_ref().and_then(|t| t.action)
    }

    /// App timer callback: dismiss the toast only when the token still matches
    /// (a newer toast is left alone). Clears the undo records bound to it.
    pub fn dismiss_toast(&mut self, token: u64) -> bool {
        let matches = self
            .state
            .toast
            .as_ref()
            .map(|t| t.token == token)
            .unwrap_or(false);
        if !matches {
            return false;
        }
        self.state.toast = None;
        self.state.undo_save = None;
        self.state.undo_delete = None;
        self.f9_hint_token = None;
        self.touch();
        true
    }

    /// Dismiss whatever toast is showing (e.g. on navigation); clears undo
    /// records bound to it.
    pub fn clear_toast(&mut self) -> bool {
        let had = self.state.toast.take().is_some();
        let had_undo = self.state.undo_save.take().is_some() | self.state.undo_delete.take().is_some();
        self.f9_hint_token = None;
        if had || had_undo {
            self.touch();
            true
        } else {
            false
        }
    }

    /// Dispatch the action of the current toast. Returns `true` when the
    /// action completed successfully (undo applied / view changed).
    pub fn perform_toast_action(&mut self, action: ToastAction) -> bool {
        match action {
            ToastAction::UndoDelete(id) => self.undo_delete_from_toast(id),
            ToastAction::UndoSave(id) => self.perform_undo_save(id),
            ToastAction::ViewSaved(id) => {
                if !self.state.busy.is_idle() {
                    return false;
                }
                self.clear_undo_affordances();
                let ok = self.show_saved(id);
                self.touch();
                ok
            }
        }
    }

}

//! Save/undo save, star, inline note editing, lightbox, profile menu/read-only, and auto-backup UI.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Save / undo save
    // -----------------------------------------------------------------------

    /// Begin saving the current on-disk save as a manual snapshot.
    ///
    /// Returns `None` (with an error toast) when there is no active profile or
    /// another write operation is already in flight. The manual-save cooldown
    /// is enforced by the service, not here. On success the app runs
    /// `service.save_current(&job.key, job.starred)` and calls `finish_save`.
    pub fn begin_save(&mut self, starred: bool) -> Option<SaveJob> {
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在执行其他操作，请稍候".to_string(),
                None,
                ToastTone::Error,
            );
            return None;
        }
        let Some(key) = self.active_key() else {
            self.push_toast(
                "尚未选择档案，无法保存当前存档".to_string(),
                None,
                ToastTone::Error,
            );
            return None;
        };
        let prev = UiViewSnapshot::from_view(&self.state.view);
        self.clear_undo_affordances();
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.context_menu = None;
        let token = self.next_token();
        self.state.busy = Busy::Saving;
        self.pending_job = Some(token);
        self.state.last_error = None;
        self.touch();
        Some(SaveJob {
            token,
            key,
            starred,
            prev,
        })
    }

    /// Complete a save job. Success: reload, `All / All / "" / page 0`, select
    /// the new snapshot, `inspector = Detail`, `undo_save = Some(...)`, toast
    /// `已保存当前存档` / `已保存并收藏当前存档` + `撤销` (3.6 s). Failure: back
    /// to Idle, error toast with the service message; the view and selection
    /// are left unchanged (except an `OutcomeUncertain` reload to confirm what
    /// actually landed). Returns `true` on success.
    pub fn finish_save(&mut self, job: SaveJob, result: Result<SaveOutcome, ServiceError>) -> bool {
        if self.pending_job != Some(job.token) {
            return false;
        }
        self.pending_job = None;
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                let id = outcome.snapshot.id;
                // Re-read profiles after the write so read-only/on-disk flags
                // shown by the profile card come from the real attributes.
                self.refresh_after_write();
                let out = self.state.view.show_saved(&self.state.view_inputs, id);
                self.state.output = out;
                self.clear_transient();
                self.state.last_error = None;
                let text = if outcome.starred {
                    "已保存并收藏当前存档"
                } else {
                    "已保存当前存档"
                };
                self.push_toast(
                    text.to_string(),
                    Some(ToastAction::UndoSave(id)),
                    ToastTone::Success,
                );
                // `push_toast` clears old undo records; bind the fresh one after.
                self.state.undo_save = Some(UndoView {
                    id,
                    prev: job.prev,
                    starred: outcome.starred,
                });
                self.touch();
                true
            }
            Err(e) => {
                if e.kind == ErrorKind::OutcomeUncertain {
                    // The save may have landed: refresh to show the real state,
                    // but keep the error toast + message.
                    let _ = self.reload();
                }
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Undo the most recent save from the toast: hard-deletes the snapshot (the
    /// service never puts it in the recycle bin) and restores the view/filter/
    /// query/page/selection captured before the save. On failure: error toast
    /// with the service message (incl. `UndoInvalid` wording) and a reload.
    pub fn perform_undo_save(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(undo) = self.state.undo_save.clone() else {
            self.push_toast(
                "撤销保存已失效：没有可撤销的保存记录".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if undo.id != id {
            self.push_toast(
                "撤销保存已失效：该存档不是最近一次保存的存档".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        let Some(key) = self.active_key() else {
            self.push_toast(
                "撤销保存已失效：没有可用档案".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        self.clear_undo_affordances();
        self.state.busy = Busy::UndoingSave;
        let result = self.service.undo_save(&key, id);
        self.state.busy = Busy::Idle;
        match result {
            Ok(_outcome) => {
                let _ = self.reload();
                self.state.view = undo.prev.to_view();
                let out = self.state.view.reconcile(&self.state.view_inputs);
                self.state.output = out;
                self.clear_transient();
                self.state.last_error = None;
                self.push_toast(
                    "已撤销这次保存".to_string(),
                    None,
                    ToastTone::Success,
                );
                self.touch();
                true
            }
            Err(e) => {
                // The token is dead either way; reload so partial state (e.g. a
                // soft-deleted row that could not be physically removed) shows.
                let _ = self.reload();
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    // -----------------------------------------------------------------------
    // Star
    // -----------------------------------------------------------------------

    /// Toggle the star of an active, non-restore-point snapshot. Synchronous;
    /// keeps the current view/selection, reloads and shows
    /// `已收藏这个时刻` / `已取消收藏`. Returns `true` on success.
    pub fn toggle_star(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(record) = self.record(id).cloned() else {
            self.push_toast(
                "切换收藏失败：存档不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if record.deleted {
            self.push_toast(
                "已删除的存档不能收藏；请先恢复为普通存档".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        if record.category == "pre_restore" {
            self.push_toast("还原点不能收藏".to_string(), None, ToastTone::Error);
            return false;
        }
        if !self.is_active_snapshot(id) {
            self.push_toast(
                "切换收藏失败：该存档不属于当前档案的活跃列表".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        match self.service.toggle_star(id) {
            Ok(updated) => {
                self.state.context_menu = None;
                let _ = self.reload();
                self.state.last_error = None;
                let text = if updated.starred {
                    "已收藏这个时刻"
                } else {
                    "已取消收藏"
                };
                self.push_toast(text.to_string(), None, ToastTone::Success);
                self.touch();
                true
            }
            Err(e) => {
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Toggle the star of the currently selected row (no-op when none).
    pub fn toggle_star_selected(&mut self) -> bool {
        match self.selected_id() {
            Some(id) => self.toggle_star(id),
            None => false,
        }
    }

    // -----------------------------------------------------------------------
    // Note editing
    // -----------------------------------------------------------------------

    /// Start inline note editing on an active snapshot or the active restore
    /// point. Deleted rows are rejected. Clears an inspector error (back to
    /// Detail) and closes the lightbox.
    pub fn begin_note_edit(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        if !self.can_edit_note(id) {
            let msg = if self.record(id).map(|r| r.deleted).unwrap_or(false) {
                "已删除的存档不能改备注；请先恢复为普通存档"
            } else {
                "该存档当前不可编辑备注"
            };
            self.state.last_error = Some(msg.to_string());
            self.push_toast(msg.to_string(), None, ToastTone::Error);
            return false;
        }
        if matches!(self.state.inspector, Inspector::Error(_)) {
            self.state.inspector = Inspector::Detail;
        }
        self.state.lightbox = None;
        self.state.context_menu = None;
        self.state.note_editing = Some(id);
        self.state.note_error = None;
        self.touch();
        true
    }

    /// Abandon the inline note editor (Esc / 取消); keeps the existing note.
    pub fn cancel_note_edit(&mut self) -> bool {
        if self.state.note_editing.is_none() && self.state.note_error.is_none() {
            return false;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.touch();
        true
    }

    /// Commit the inline note text: trim, enforce <= 40 Unicode scalars, then
    /// `service.set_note`. Over-limit sets `note_error = "备注最多 40 个字"` and
    /// writes nothing (the editor stays open). Unchanged text closes the editor
    /// with toast `备注未改变`. Success reloads and toasts `备注已保存` /
    /// `已清除备注`. A service failure sets `note_error` to the service message
    /// and keeps the editor open. Returns `true` when the editor was closed.
    pub fn commit_note(&mut self, text: &str) -> bool {
        let Some(id) = self.state.note_editing else {
            self.state.note_error = Some("当前没有正在编辑的备注".to_string());
            self.touch();
            return false;
        };
        if !self.state.busy.is_idle() {
            self.state.note_error = Some("正在执行其他操作，请稍候".to_string());
            self.touch();
            return false;
        }
        let trimmed = text.trim();
        if trimmed.chars().count() > NOTE_MAX_CHARS {
            self.state.note_error = Some(format!("备注最多 {NOTE_MAX_CHARS} 个字"));
            self.touch();
            return false;
        }
        let Some(record) = self.record(id).cloned() else {
            self.state.note_error = Some("存档已不存在，无法保存备注".to_string());
            self.touch();
            return false;
        };
        if record.deleted {
            self.state.note_error =
                Some("已删除的存档不能修改备注；请先恢复为普通存档".to_string());
            self.touch();
            return false;
        }
        if record.note.trim() == trimmed {
            self.state.note_editing = None;
            self.state.note_error = None;
            self.push_toast("备注未改变".to_string(), None, ToastTone::Info);
            self.touch();
            return true;
        }
        match self.service.set_note(id, trimmed) {
            Ok(updated) => {
                let _ = self.reload();
                self.state.note_editing = None;
                self.state.note_error = None;
                self.state.last_error = None;
                let text = if updated.note.trim().is_empty() {
                    "已清除备注"
                } else {
                    "备注已保存"
                };
                self.push_toast(text.to_string(), None, ToastTone::Success);
                self.touch();
                true
            }
            Err(e) => {
                self.state.note_error = Some(e.message.clone());
                self.state.last_error = Some(e.message);
                self.touch();
                false
            }
        }
    }

    /// `清空备注并保存` == `commit_note("")` (must be in note editing mode).
    pub fn clear_note(&mut self) -> bool {
        self.commit_note("")
    }

    // -----------------------------------------------------------------------
    // Lightbox
    // -----------------------------------------------------------------------

    /// Open the lightbox for a snapshot that has a thumbnail. Closes the note
    /// editor. The app loads bytes with `service().thumbnail_bytes(id)`.
    pub fn open_lightbox(&mut self, id: i64) -> bool {
        let Some(record) = self.record(id).cloned() else {
            return false;
        };
        if !record.has_thumb {
            return false;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.context_menu = None;
        self.state.lightbox = Some(LightboxState {
            snapshot_id: id,
            title: display_title(&record).to_string(),
            meta: snapshot_meta(&record),
        });
        self.touch();
        true
    }

    pub fn close_lightbox(&mut self) -> bool {
        let had = self.state.lightbox.take().is_some();
        if had {
            self.touch();
        }
        had
    }


    // -----------------------------------------------------------------------
    // B3: profile card menu / read-only (练 Boss)
    // -----------------------------------------------------------------------

    /// Open the interactive profile panel (US-03/05/54). Merely opening it is
    /// read-only, so it is allowed while a write is in flight; switching and
    /// toggling inside stay gated by their own guards.
    pub fn open_profile_menu(&mut self) -> bool {
        if self.state.profile_menu.open {
            return false;
        }
        self.state.context_menu = None;
        self.state.profile_menu.open = true;
        self.state.profile_menu.readonly_error = None;
        self.touch();
        true
    }

    /// Close the profile panel (Esc / trigger / outside click). Clears any
    /// inline read-only error. Returns true when something was open.
    pub fn close_profile_menu(&mut self) -> bool {
        let was =
            self.state.profile_menu.open || self.state.profile_menu.readonly_error.is_some();
        self.state.profile_menu.open = false;
        self.state.profile_menu.readonly_error = None;
        if was {
            self.touch();
        }
        was
    }

    /// Profile card click / Enter / Space: toggle the panel.
    pub fn toggle_profile_menu(&mut self) -> bool {
        if self.state.profile_menu.open {
            self.close_profile_menu();
            false
        } else {
            self.open_profile_menu();
            true
        }
    }

    /// Choose a profile from the panel: switches (see [`Self::select_profile`])
    /// and always closes the panel.
    pub fn choose_profile(&mut self, key: &ProfileKey) -> bool {
        let ok = self.select_profile(key);
        self.close_profile_menu();
        ok
    }

    /// Begin the immediate read-only (练 Boss) toggle for the active profile.
    ///
    /// Returns a [`ReadonlyJob`]; the app runs
    /// `service.set_profile_readonly(&job.key, job.desired)` on the background
    /// executor and feeds the result to [`Self::finish_toggle_readonly`]. The
    /// settings draft is never touched (US-54/US-60). Vault-only profiles are
    /// rejected with `原文件丢失，重建后可设置`; a busy write or an in-flight
    /// read-only command is rejected with the matching explanation.
    pub fn toggle_readonly(&mut self) -> Option<ReadonlyJob> {
        if self.state.profile_menu.readonly_busy {
            return None;
        }
        if let Some(reason) = self.state.readonly_blocked_reason() {
            self.state.profile_menu.readonly_error = Some(reason.to_string());
            self.state.last_error = Some(reason.to_string());
            self.push_toast(reason.to_string(), None, ToastTone::Error);
            self.touch();
            return None;
        }
        let active = self.state.active_profile.clone()?;
        let key = ProfileKey::new(active.steam_id.clone(), active.filename.clone());
        let desired = !active.is_readonly;
        let token = self.next_token();
        self.pending_readonly = Some(token);
        self.state.profile_menu.readonly_busy = true;
        self.state.profile_menu.readonly_error = None;
        self.state.last_error = None;
        self.touch();
        Some(ReadonlyJob {
            token,
            key,
            desired,
        })
    }

    /// Complete the read-only command.
    ///
    /// * Success: re-read profiles (real file attributes) and apply the
    ///   returned profile to `profiles` / `active_profile`, then toast
    ///   `已开启只读练 Boss` / `已关闭只读练 Boss`.
    /// * Failure: re-read the real attribute via a profile refresh, keep the
    ///   service message in `profile_menu.readonly_error` + `last_error`, and
    ///   toast it as an error.
    ///
    /// `settings_modal.draft` is never read or written here.
    pub fn finish_toggle_readonly(
        &mut self,
        job: ReadonlyJob,
        result: Result<SaveProfile, ServiceError>,
    ) -> bool {
        if self.pending_readonly != Some(job.token) {
            return false;
        }
        self.pending_readonly = None;
        self.state.profile_menu.readonly_busy = false;
        match result {
            Ok(profile) => {
                // Re-stat everything (real attribute readback), then make sure
                // the returned profile is what the UI shows.
                let _ = self.refresh();
                if let Some(p) = self
                    .state
                    .profiles
                    .iter_mut()
                    .find(|p| same_identity(p, &job.key))
                {
                    *p = profile.clone();
                }
                if let Some(active) = self.state.active_profile.as_mut() {
                    if same_identity(active, &job.key) {
                        *active = profile.clone();
                    }
                }
                self.state.profile_menu.readonly_error = None;
                self.state.last_error = None;
                let text = if profile.is_readonly {
                    "已开启只读练 Boss"
                } else {
                    "已关闭只读练 Boss"
                };
                self.push_toast(text.to_string(), None, ToastTone::Success);
                self.touch();
                true
            }
            Err(e) => {
                // Read back the real attribute (the service already tried to
                // roll back the OS flag; a full refresh re-stats the file).
                let _ = self.refresh();
                self.state.profile_menu.readonly_error = Some(e.message.clone());
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    // -----------------------------------------------------------------------
    // B3: automatic-backup worker UI state (app.rs drives the core engine)
    // -----------------------------------------------------------------------

    /// Record the latest 3 s game-process probe result. Returns true on change.
    pub fn set_game_running(&mut self, running: bool) -> bool {
        let next = GameStatus::from_running(running);
        if self.state.game_status != next {
            self.state.game_status = next;
            self.touch();
            true
        } else {
            false
        }
    }

    pub fn game_running(&self) -> bool {
        self.state.game_running()
    }

    /// Mirror the core engine's retry state. Clearing retry also resets the
    /// one-notification-per-continuous-failure dedupe.
    pub fn set_auto_retrying(&mut self, retrying: bool) -> bool {
        let changed = self.state.auto.retrying != retrying
            || (!retrying && self.state.auto.failure_notified);
        self.state.auto.retrying = retrying;
        if !retrying {
            self.state.auto.failure_notified = false;
        }
        if changed {
            self.touch();
        }
        changed
    }

    pub fn auto_retrying(&self) -> bool {
        self.state.auto.retrying
    }

    /// US-07 status model (`Disabled` / `EnabledNoAuto` / `EnabledLast(ts)` /
    /// `Retrying`).
    pub fn auto_status(&self) -> AutoBackupStatus {
        self.state.auto_status()
    }

    pub fn auto_status_text(&self) -> String {
        self.state.auto_status_text()
    }

    pub fn auto_backup_view(&self) -> AutoBackupView {
        self.state.auto_backup_view()
    }

    /// Latest active automatic snapshot time for the active profile.
    pub fn last_auto_at(&self) -> Option<i64> {
        self.state.last_auto_at()
    }

    /// Returns true exactly once per continuous failure streak: the caller
    /// shows the in-app toast (window visible+focused) or the hidden-window
    /// HUD, later failures in the same streak stay silent.
    pub fn mark_auto_failure_notified(&mut self) -> bool {
        if self.state.auto.failure_notified {
            false
        } else {
            self.state.auto.failure_notified = true;
            self.touch();
            true
        }
    }

    /// Reset the per-streak failure dedupe (called when the engine reports
    /// recovery/cancel; `set_auto_retrying(false)` also does this).
    pub fn reset_auto_failure_notified(&mut self) -> bool {
        let had = self.state.auto.failure_notified;
        self.state.auto.failure_notified = false;
        if had {
            self.touch();
        }
        had
    }

    /// Push the single non-blocking failure toast (in-app feedback when the
    /// window is visible and focused). Does not itself touch the dedupe flag.
    pub fn show_auto_failure_toast(&mut self, cause: &str) -> String {
        let message = format!("{AUTO_BACKUP_FAILURE_TITLE}：{}", auto_failure_message(cause));
        self.push_toast(message.clone(), None, ToastTone::Error);
        message
    }

    /// Mark the start of an `auto_snapshot` attempt (`auto` / `launch` /
    /// `exit`). Refuses a second overlapping attempt or a user write in flight.
    pub fn begin_auto_attempt(&mut self, kind: &str) -> bool {
        if self.state.auto.attempt_in_flight || !self.state.busy.is_idle() {
            return false;
        }
        self.state.auto.attempt_in_flight = true;
        self.state.auto.inflight_kind = Some(kind.to_string());
        self.touch();
        true
    }

    /// Finish the in-flight attempt; returns the kind that was recorded.
    pub fn end_auto_attempt(&mut self) -> Option<String> {
        let kind = self.state.auto.inflight_kind.take();
        let was = self.state.auto.attempt_in_flight;
        self.state.auto.attempt_in_flight = false;
        if was || kind.is_some() {
            self.touch();
        }
        kind
    }

    pub fn is_auto_attempt_in_flight(&self) -> bool {
        self.state.auto.attempt_in_flight
    }

    /// Refresh the active profile's snapshots/profiles after an automatic
    /// snapshot (or a periodic profile refresh) without stealing focus or
    /// clearing the note editor / search input. A profile fallback (if the
    /// active profile disappeared) goes through the normal `refresh()` path.
    pub fn refresh_after_auto(&mut self) -> bool {
        self.refresh()
    }

}

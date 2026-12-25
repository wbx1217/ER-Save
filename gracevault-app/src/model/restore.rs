//! Restore state machine: preview -> confirm -> finish -> success / error / undo-restore.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Restore: preview -> confirm -> finish -> success / error
    // -----------------------------------------------------------------------

    /// Start the read-only restore preview for an active snapshot or the active
    /// restore point. Sets `Inspector::Confirm { loading: true, .. }` (Busy
    /// stays Idle; preview is read-only) and returns a `PreviewJob` to run
    /// `service.preview_restore`. Invalid targets set an `Error` inspector.
    pub fn begin_restore_preview(&mut self, target_id: i64) -> Option<PreviewJob> {
        if !self.state.busy.is_idle() {
            return None;
        }
        let Some(key) = self.active_key() else {
            return None;
        };
        if !self.can_restore(target_id) {
            let (kind, message) = match self.record(target_id) {
                Some(r) if r.deleted => (
                    ErrorKind::Conflict,
                    "该存档在回收站中，不能直接还原；请先恢复为普通存档".to_string(),
                ),
                Some(r) if r.category == "pre_restore" => (
                    ErrorKind::Conflict,
                    "该还原点已不是当前活跃还原点，请刷新后重试".to_string(),
                ),
                Some(_) => (
                    ErrorKind::NotFound,
                    "该存档不属于当前档案或已不可还原，请刷新后重试".to_string(),
                ),
                None => (
                    ErrorKind::NotFound,
                    "目标存档不存在或已被清理，请刷新后重试".to_string(),
                ),
            };
            self.clear_transient();
            self.state.inspector = Inspector::Error(ErrorState {
                kind: Some(kind),
                message: message.clone(),
                target_written: None,
                new_rp_id: None,
                demoted_ids: Vec::new(),
                retryable: false,
                from_undo: false,
                target_id,
            });
            self.state.last_error = Some(message);
            self.touch();
            return None;
        }
        let target_is_restore_point = self.is_restore_point(target_id);
        self.clear_transient();
        let token = self.next_token();
        self.pending_preview = Some(token);
        self.state.inspector = Inspector::Confirm(ConfirmState {
            target_id,
            preview: None,
            loading: true,
            preview_error: None,
            confirm: None,
            busy: false,
        });
        self.state.last_error = None;
        self.touch();
        Some(PreviewJob {
            token,
            key,
            target_id,
            target_is_restore_point,
        })
    }

    /// Complete a preview job. Success fills `preview` + `confirm` (with
    /// `RestoreConfirm { target_exists, state_version }`) and clears loading.
    /// Failure keeps the confirm page in the degraded state
    /// (`preview = None`, `preview_error = Some(message)`, `confirm = None`);
    /// it never fabricates comparison data. Stale previews are ignored.
    /// Returns `true` when the preview succeeded.
    pub fn finish_restore_preview(
        &mut self,
        job: PreviewJob,
        result: Result<RestorePreview, ServiceError>,
    ) -> bool {
        if self.pending_preview != Some(job.token) {
            return false;
        }
        let matches = matches!(
            &self.state.inspector,
            Inspector::Confirm(c) if c.target_id == job.target_id && c.loading
        );
        if !matches {
            self.pending_preview = None;
            return false;
        }
        self.pending_preview = None;
        match result {
            Ok(preview) => {
                if let Inspector::Confirm(c) = &mut self.state.inspector {
                    c.preview = Some(preview.clone());
                    c.loading = false;
                    c.preview_error = None;
                    c.confirm = Some(RestoreConfirm {
                        target_exists: preview.target_exists,
                        state_version: preview.state_version,
                    });
                    c.busy = false;
                }
                self.state.last_error = None;
                self.touch();
                true
            }
            Err(e) => {
                if let Inspector::Confirm(c) = &mut self.state.inspector {
                    c.preview = None;
                    c.loading = false;
                    c.preview_error = Some(e.message.clone());
                    c.confirm = None;
                    c.busy = false;
                }
                self.state.last_error = Some(e.message);
                self.touch();
                false
            }
        }
    }

    /// Re-run the preview for the confirm page's target (or the error page's
    /// target). Same as `begin_restore_preview(target_id)`.
    pub fn retry_preview(&mut self) -> Option<PreviewJob> {
        if !self.state.busy.is_idle() {
            return None;
        }
        let target = match &self.state.inspector {
            Inspector::Confirm(c) => c.target_id,
            Inspector::Error(e) => e.target_id,
            _ => return None,
        };
        self.begin_restore_preview(target)
    }

    /// Re-run preview + confirmation from an `Error` page (`retry_restore`) or
    /// from a failed confirm preview. Alias of [`AppModel::retry_preview`].
    pub fn retry_restore(&mut self) -> Option<PreviewJob> {
        self.retry_preview()
    }

    /// Cancel the confirm page (Esc / 取消): back to Detail, pending preview
    /// discarded. Ignored while a restore is actually running.
    pub fn cancel_confirm(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let is_confirm = matches!(self.state.inspector, Inspector::Confirm(_));
        self.pending_preview = None;
        if is_confirm {
            self.state.inspector = Inspector::Detail;
            self.state.note_editing = None;
            self.state.note_error = None;
            self.touch();
            true
        } else {
            false
        }
    }

    /// Return to the plain detail inspector from Confirm / Success / Error.
    /// Ignored while a restore/undo-restore is in flight.
    pub fn back_to_detail(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let was = !matches!(self.state.inspector, Inspector::Detail)
            || self.pending_preview.is_some();
        self.state.inspector = Inspector::Detail;
        self.pending_preview = None;
        if was {
            self.state.note_editing = None;
            self.state.note_error = None;
            self.touch();
        }
        was
    }

    /// Turn a ready `Confirm` page into a `RestoreJob` (`Busy::Restoring`,
    /// `Confirm.busy = true`). Requires a loaded preview + confirm token and no
    /// write in flight. The app runs `service.restore(&job.key, job.target_id,
    /// job.confirm.as_ref())` and calls `finish_restore`.
    pub fn begin_restore_confirm(&mut self) -> Option<RestoreJob> {
        if !self.state.busy.is_idle() {
            return None;
        }
        let confirm = self.confirm_state().cloned()?;
        if confirm.loading || confirm.busy || confirm.preview_error.is_some() {
            return None;
        }
        let (Some(preview), Some(confirm_token)) = (confirm.preview.as_ref(), confirm.confirm.as_ref())
        else {
            self.state.last_error = Some("还原预览尚未完成，请稍候".to_string());
            self.touch();
            return None;
        };
        let Some(key) = self.active_key() else {
            return None;
        };
        let target_id = confirm.target_id;
        let target_is_rp = preview.target_is_restore_point;
        let target_record = Some(preview.target.clone());
        let confirm_token = confirm_token.clone();
        self.clear_undo_affordances();
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.pending_preview = None;
        let token = self.next_token();
        if let Inspector::Confirm(c) = &mut self.state.inspector {
            c.busy = true;
        }
        self.state.busy = Busy::Restoring;
        self.pending_job = Some(token);
        self.state.last_error = None;
        self.touch();
        Some(RestoreJob {
            token,
            key,
            target_id,
            confirm: Some(confirm_token),
            mode: RestoreMode::Restore,
            from_undo: false,
            target_was_rp: target_is_rp,
            target_record,
        })
    }

    /// Start `撤销还原` from the success page. Bound to
    /// `SuccessState.bound_rp_id` only (never falls back to the current pin).
    /// Keeps the success page visible with `Busy::UndoingRestore`; the app runs
    /// `service.undo_restore(&job.key, bound, job.confirm.as_ref())` (confirm is
    /// `None`) and calls `finish_restore`.
    pub fn begin_undo_restore(&mut self) -> Option<RestoreJob> {
        if !self.state.busy.is_idle() {
            return None;
        }
        let Some(success) = self.success_state().cloned() else {
            return None;
        };
        let Some(bound) = success.bound_rp_id else {
            self.state.last_error = Some("没有可撤销的还原（重建存档不会创建还原点）".to_string());
            self.push_toast(
                "没有可撤销的还原".to_string(),
                None,
                ToastTone::Error,
            );
            return None;
        };
        let Some(key) = self.active_key() else {
            return None;
        };
        let target_record = self.record(bound).cloned();
        self.clear_undo_affordances();
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.pending_preview = None;
        let token = self.next_token();
        self.state.busy = Busy::UndoingRestore;
        self.pending_job = Some(token);
        self.state.last_error = None;
        self.touch();
        Some(RestoreJob {
            token,
            key,
            target_id: bound,
            confirm: None,
            mode: RestoreMode::Undo { bound_rp_id: bound },
            from_undo: true,
            target_was_rp: true,
            target_record,
        })
    }

    /// Complete a restore / undo-restore job.
    ///
    /// * `Ok`: reload, build `SuccessState` (bound id, demoted ids, rebuilt,
    ///   existing RP for rebuild, warnings), `inspector = Success`, Idle. No
    ///   undo-save-style toast.
    /// * `NeedsReconfirm`: reload, show an info toast, put the inspector back
    ///   into `Confirm { loading: true }` and return `Repreview(job)` — run that
    ///   preview and feed `finish_restore_preview`.
    /// * `UndoStale`: reload and show `Error { kind: UndoStale, from_undo }`;
    ///   no automatic fallback to the current pin.
    /// * `OutcomeUncertain`: reload data, keep the `Error` page with the
    ///   service message; never auto-retry.
    /// * Other errors: reload (partial state such as a created RP / demoted old
    ///   RP must be visible), build `ErrorState` from the real service facts;
    ///   `retryable` is true when the target is still an active restore target
    ///   and the error is not `UndoStale` / `OutcomeUncertain`.
    pub fn finish_restore(
        &mut self,
        job: RestoreJob,
        result: Result<RestoreOutcome, ServiceError>,
    ) -> RestoreFinish {
        if self.pending_job != Some(job.token) {
            return RestoreFinish::Ignored;
        }
        self.pending_job = None;
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                self.state.last_error = None;
                self.clear_undo_affordances();
                self.state.note_editing = None;
                self.state.note_error = None;
                self.state.lightbox = None;
                self.pending_preview = None;
                // US-54: restore preserves read-only; re-stat the profile so
                // the toggle/status reflect the real attribute afterwards.
                self.refresh_after_write();
                let success = success_from_outcome(&outcome);
                self.state.inspector = Inspector::Success(success);
                self.touch();
                RestoreFinish::Success
            }
            Err(e) => {
                self.clear_undo_affordances();
                self.state.note_editing = None;
                self.state.note_error = None;
                self.state.lightbox = None;
                self.pending_preview = None;
                let kind = e.kind;
                let message = e.message;
                let target_id = job.target_id;
                // Refresh first: a failed restore can still have committed a new
                // restore point / demoted the old one (WriteBeforeCommit), or the
                // world may have changed underneath (NeedsReconfirm / UndoStale /
                // OutcomeUncertain). The list must show the real state.
                let _ = self.reload();
                if kind == ErrorKind::NeedsReconfirm {
                    self.state.last_error = Some(message);
                    self.push_toast(
                        "确认已失效，已按最新状态重新载入，请重新确认".to_string(),
                        None,
                        ToastTone::Info,
                    );
                    match self.begin_restore_preview(target_id) {
                        Some(preview_job) => {
                            self.touch();
                            RestoreFinish::Repreview(preview_job)
                        }
                        None => {
                            self.touch();
                            RestoreFinish::Error
                        }
                    }
                } else {
                    let retryable = !matches!(
                        kind,
                        ErrorKind::UndoStale | ErrorKind::OutcomeUncertain
                    ) && self.can_restore(target_id);
                    let error_state = ErrorState {
                        kind: Some(kind),
                        message: message.clone(),
                        target_written: e.target_written,
                        new_rp_id: e.new_restore_point_id,
                        demoted_ids: e.demoted_restore_point_ids,
                        retryable,
                        from_undo: job.from_undo,
                        target_id,
                    };
                    self.state.inspector = Inspector::Error(error_state);
                    self.state.last_error = Some(message);
                    self.touch();
                    RestoreFinish::Error
                }
            }
        }
    }

    /// Success page `查看还原点`: enter the recycle bin and select the bound new
    /// restore point (or, for rebuild, the preserved existing one); inspector
    /// back to Detail. Returns `true` when a restore point was shown.
    pub fn success_view_rp(&mut self) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(success) = self.success_state().cloned() else {
            return false;
        };
        let rp = success.view_rp_id();
        self.state.inspector = Inspector::Detail;
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        match rp {
            Some(id) => {
                let out = self
                    .state
                    .view
                    .show_in_recycle(&self.state.view_inputs, Some(id));
                self.state.output = out;
                self.touch();
                true
            }
            None => {
                self.touch();
                false
            }
        }
    }

    /// Success page `完成`:
    /// * rebuild -> `All / All / "" / page 0` and select the rebuilt target;
    /// * target was the restore point -> recycle bin, select that target (now
    ///   in `已删除`; it stays reachable there);
    /// * normal restore -> if the target is still in the current view / type
    ///   filter / search (on any page) stay there, jump to its page and select
    ///   it; otherwise enter the recycle bin and select the bound restore point.
    pub fn success_done(&mut self) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(success) = self.success_state().cloned() else {
            return false;
        };
        self.state.inspector = Inspector::Detail;
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.pending_preview = None;
        let target_id = success.target_id;
        if success.rebuilt {
            let out = self.state.view.show_saved(&self.state.view_inputs, target_id);
            self.state.output = out;
        } else if success.target_was_rp {
            let out = self
                .state
                .view
                .show_in_recycle(&self.state.view_inputs, Some(target_id));
            self.state.output = out;
        } else if let Some(page) = self.find_in_current_view(target_id) {
            // Target is still part of the current view + filter + query: keep
            // that view, follow the target to its page and select it.
            self.state.view.page = page;
            self.state.view.selected_id = Some(target_id);
            let out = self.state.view.reconcile(&self.state.view_inputs);
            self.state.output = out;
        } else {
            let rp = success.view_rp_id();
            let out = self
                .state
                .view
                .show_in_recycle(&self.state.view_inputs, rp);
            self.state.output = out;
        }
        self.touch();
        true
    }

    /// Page (in the current view / filter / query) that contains `target_id`,
    /// or `None` when the id is not part of the current filtered list. Used by
    /// `success_done` so a normal restore stays in the current view even when
    /// the target sits on another page.
    pub(super) fn find_in_current_view(&self, target_id: i64) -> Option<usize> {
        let mut probe = self.state.view.clone();
        probe.page = 0;
        let first = view_model::render(&self.state.view_inputs, &probe);
        if self.state.view.kind == ViewKind::Recycle {
            return first
                .items
                .iter()
                .any(|i| i.snapshot.id == target_id)
                .then_some(0);
        }
        for page in 0..first.page_info.page_count {
            probe.page = page;
            let out = view_model::render(&self.state.view_inputs, &probe);
            if out.items.iter().any(|i| i.snapshot.id == target_id) {
                return Some(page);
            }
        }
        None
    }

    /// `去回收站` (e.g. from an `UndoStale` error): switch to the recycle bin
    /// and return to Detail.
    pub fn go_to_recycle(&mut self) -> bool {
        self.set_view(ViewKind::Recycle)
    }

}

/// Build the success page from a service `RestoreOutcome`.
///
/// * `bound_rp_id` is the new restore point for non-rebuild successes only
///   (rebuild never binds `撤销还原`).
/// * `existing_rp_id` is the preserved active RP for rebuilds only.
fn success_from_outcome(outcome: &RestoreOutcome) -> SuccessState {
    let new_rp_id = outcome.new_restore_point.as_ref().map(|r| r.id);
    SuccessState {
        target_id: outcome.target.id,
        target_created_at: outcome.target.created_at,
        target_category: outcome.target.category.clone(),
        target_title: display_title(&outcome.target).to_string(),
        rebuilt: outcome.rebuilt,
        target_was_rp: outcome.target_was_restore_point,
        new_restore_point_id: new_rp_id,
        demoted_ids: outcome.demoted_restore_point_ids.clone(),
        existing_rp_id: if outcome.rebuilt {
            outcome.active_restore_point_id
        } else {
            None
        },
        bound_rp_id: if outcome.rebuilt { None } else { new_rp_id },
        warnings: outcome.warnings.clone(),
    }
}

//! Soft delete, undo delete, rescue from recycle bin, and irreversible purge.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Delete / undo delete / rescue / purge
    // -----------------------------------------------------------------------

    /// Delete the currently selected row (active snapshot or active restore
    /// point) into the recycle bin. See [`AppModel::delete_snapshot`].
    pub fn delete_selected(&mut self) -> bool {
        match self.selected_id() {
            Some(id) => self.delete_snapshot(id),
            None => false,
        }
    }

    /// Soft-delete an active snapshot or the active restore point.
    ///
    /// Success: reload, use the reducer's `after_removal` to select the next
    /// row (or the previous row / previous page's last row when the last row was
    /// removed), close note/lightbox/inspector, bind `undo_delete` and show
    /// toast `已删除存档` / `已删除还原点` + `撤销` (3.6 s). Failure: reload, error
    /// toast with the service message; nothing is bound.
    pub fn delete_snapshot(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(record) = self.record(id).cloned() else {
            self.push_toast(
                "删除失败：存档不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if record.deleted {
            self.push_toast(
                "该存档已在回收站中，无需重复删除".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        if !self.can_restore(id) {
            self.push_toast(
                "只能删除活跃存档或当前还原点".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        let prev = UiViewSnapshot::from_view(&self.state.view);
        let before = self.state.view_inputs.clone();
        self.clear_undo_affordances();
        self.state.busy = Busy::Deleting;
        let result = self.service.delete_snapshot(id);
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                let _ = self.reload();
                let out = self
                    .state
                    .view
                    .after_removal(&before, &self.state.view_inputs, id);
                self.state.output = out;
                self.clear_transient();
                self.state.last_error = None;
                let text = if outcome.was_restore_point {
                    "已删除还原点"
                } else {
                    "已删除存档"
                };
                self.push_toast(
                    text.to_string(),
                    Some(ToastAction::UndoDelete(id)),
                    ToastTone::Success,
                );
                // Bind after `push_toast` (which clears previous undo records).
                self.state.undo_delete = Some(UndoDelete {
                    id,
                    prev,
                    was_rp: outcome.was_restore_point,
                });
                self.touch();
                true
            }
            Err(e) => {
                let _ = self.reload();
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Undo a delete from the toast (`撤销`).
    ///
    /// * Restored as a normal row: restore the pre-delete view/filter/query/
    ///   page/selection (reconciled when it no longer exists), toast
    ///   `已撤销删除`.
    /// * A deleted restore point came back while a newer active RP occupies the
    ///   slot -> the service converted it to a manual snapshot: go to
    ///   `All / All / "" / page 0`, select it, toast
    ///   `已恢复为普通存档（已有新的还原点）` with `查看`.
    /// * Failure (`UndoInvalid`, vanished/purged, ...): reload, error toast with
    ///   the service message. Never produces two pinned restore points (the
    ///   service decides; this method only renders the outcome).
    pub fn undo_delete_from_toast(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(undo) = self.state.undo_delete.clone() else {
            self.push_toast(
                "撤销删除已失效：没有可撤销的删除".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if undo.id != id {
            self.push_toast(
                "撤销删除已失效：该存档不是最近一次删除的存档".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        self.clear_undo_affordances();
        self.state.busy = Busy::UndoingDelete;
        let result = self.service.undo_delete(id);
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                let _ = self.reload();
                self.state.last_error = None;
                if outcome.converted_from_restore_point {
                    let _ = self.show_saved(id);
                    self.push_toast(
                        "已恢复为普通存档（已有新的还原点）".to_string(),
                        Some(ToastAction::ViewSaved(id)),
                        ToastTone::Success,
                    );
                } else {
                    self.state.view = undo.prev.to_view();
                    let out = self.state.view.reconcile(&self.state.view_inputs);
                    self.state.output = out;
                    self.clear_transient();
                    self.push_toast("已撤销删除".to_string(), None, ToastTone::Success);
                }
                self.touch();
                true
            }
            Err(e) => {
                let _ = self.reload();
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Rescue the currently selected recycle-bin row. See
    /// [`AppModel::rescue_snapshot`].
    pub fn rescue_selected(&mut self) -> bool {
        match self.selected_id() {
            Some(id) => self.rescue_snapshot(id),
            None => false,
        }
    }

    /// Recycle-bin `恢复快照`: undelete a normal row, or convert a deleted old
    /// restore point into a manual snapshot. Stays in the recycle bin and uses
    /// `after_removal` to select the next row; toast `已恢复到「全部存档」` +
    /// `查看` (`ToastAction::ViewSaved(id)`, 3.6 s). Failure: reload + error toast.
    pub fn rescue_snapshot(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        if !self.is_deleted(id) {
            self.push_toast(
                "只能恢复回收站中的存档".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        let before = self.state.view_inputs.clone();
        self.clear_undo_affordances();
        self.state.busy = Busy::Rescuing;
        let result = self.service.rescue_snapshot(id);
        self.state.busy = Busy::Idle;
        match result {
            Ok(_outcome) => {
                let _ = self.reload();
                let out = self
                    .state
                    .view
                    .after_removal(&before, &self.state.view_inputs, id);
                self.state.output = out;
                self.clear_transient();
                self.state.last_error = None;
                self.push_toast(
                    "已恢复到「全部存档」".to_string(),
                    Some(ToastAction::ViewSaved(id)),
                    ToastTone::Success,
                );
                self.touch();
                true
            }
            Err(e) => {
                let _ = self.reload();
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Open the irreversible-delete confirmation modal for a deleted row.
    /// Default focus must be on cancel (the modal starts with `busy = false`).
    pub fn open_purge_confirm(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(record) = self.record(id).cloned() else {
            self.push_toast(
                "存档不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if !record.deleted {
            self.push_toast(
                "只能彻底删除回收站中的存档".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.context_menu = None;
        self.state.purge_confirm = Some(PurgeConfirm {
            id,
            title: display_title(&record).to_string(),
            created_at: record.created_at,
            deleted_at: record.deleted_at,
            busy: false,
        });
        self.touch();
        true
    }

    /// Cancel the purge modal (Esc / 取消). Ignored while the purge is running.
    pub fn cancel_purge_confirm(&mut self) -> bool {
        let can = self
            .state
            .purge_confirm
            .as_ref()
            .map(|p| !p.busy)
            .unwrap_or(false);
        if !can {
            return false;
        }
        self.state.purge_confirm = None;
        self.touch();
        true
    }

    /// Confirm `彻底删除`: turn the modal into a `PurgeJob` (`Busy::Purging`,
    /// modal `busy = true`). The app runs `service.purge_snapshot(job.snapshot_id)`
    /// and calls `finish_purge`. Returns `None` when no modal is open, it is
    /// already busy, or another write is in flight.
    pub fn confirm_purge(&mut self) -> Option<PurgeJob> {
        if !self.state.busy.is_idle() {
            return None;
        }
        let pc = self.state.purge_confirm.as_ref()?;
        if pc.busy {
            return None;
        }
        let key = self.active_key()?;
        let snapshot_id = pc.id;
        let before_inputs = self.state.view_inputs.clone();
        let token = self.next_token();
        if let Some(p) = self.state.purge_confirm.as_mut() {
            p.busy = true;
        }
        self.clear_undo_affordances();
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.busy = Busy::Purging;
        self.pending_job = Some(token);
        self.state.last_error = None;
        self.touch();
        Some(PurgeJob {
            token,
            key,
            snapshot_id,
            before_inputs,
        })
    }

    /// Complete a purge job. Success: close the modal, reload, stay in the
    /// recycle bin, `after_removal` selects the next row, toast
    /// `已彻底删除存档` (no undo; 2.6 s), warnings (if any) become a banner.
    /// Failure: close the modal, reload, error toast with the service message;
    /// `OutcomeUncertain` additionally shows a persistent error banner (the row
    /// may already be gone — never claim it is still there). Returns `true` on
    /// success.
    pub fn finish_purge(
        &mut self,
        job: PurgeJob,
        result: Result<PurgeOutcome, ServiceError>,
    ) -> bool {
        if self.pending_job != Some(job.token) {
            return false;
        }
        self.pending_job = None;
        self.state.busy = Busy::Idle;
        self.state.purge_confirm = None;
        match result {
            Ok(outcome) => {
                let _ = self.reload();
                let out = self.state.view.after_removal(
                    &job.before_inputs,
                    &self.state.view_inputs,
                    job.snapshot_id,
                );
                self.state.output = out;
                self.clear_transient();
                self.state.last_error = None;
                self.push_toast("已彻底删除存档".to_string(), None, ToastTone::Success);
                if !outcome.warnings.is_empty() {
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Warning,
                        title: "彻底删除已完成，但有警告".to_string(),
                        message: outcome.warnings.join("\n"),
                    });
                }
                self.touch();
                true
            }
            Err(e) => {
                let _ = self.reload();
                self.state.last_error = Some(e.message.clone());
                if e.kind == ErrorKind::OutcomeUncertain {
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Error,
                        title: "彻底删除结果不确定".to_string(),
                        message: e.message.clone(),
                    });
                }
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

}

//! View navigation, snapshot save/star/note, restore flow, delete/rescue/purge, and lightbox.

use super::{short_time, FocusAfter, GraceApp};
use gracevault_app::desktop;
use gracevault_app::model::{
    PreviewJob, RestoreFinish, RestoreJob, RestoreMode, SaveJob, ToastAction,
};
use gracevault_app::theme::ThemeChoice;
use gpui_kit::*;
use std::time::Duration;

impl GraceApp {
    // ------------------------------------------------------------------
    // Navigation / view actions
    // ------------------------------------------------------------------

    pub fn act_set_view(
        &mut self,
        kind: gracevault_app::model::ViewKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_view(kind) {
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_set_type(
        &mut self,
        filter: gracevault_app::model::TypeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_type_filter(filter) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.set_page(page) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_page_delta(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.model.state.output.page_info.page;
        let target = if delta < 0 {
            p.saturating_sub(1)
        } else {
            p.saturating_add(1)
        };
        self.act_page(target, window, cx);
    }

    pub fn act_select(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.select(id) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_reset_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.reset_empty() {
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_search_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.clear_search();
        self.sync_search_input(window, cx);
        self.search_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_theme(&mut self, choice: ThemeChoice, _window: &mut Window, cx: &mut Context<Self>) {
        if choice != self.theme_choice {
            self.theme_choice = choice;
            let _ = self
                .model
                .service()
                .set_ui_state("theme", choice.as_str());
            self.sync_dwm_titlebar();
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub fn act_theme_cycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.theme_choice.next();
        self.act_theme(next, window, cx);
    }

    pub fn act_banner_dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.dismiss_banner() {
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_migration_ack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.acknowledge_migration_notice() {
            self.migration_acknowledged = true;
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Save / star / note
    // ------------------------------------------------------------------

    pub fn act_save(&mut self, starred: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        let Some(job) = self.model.begin_save(starred) else {
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        self.after_change(window, cx);
        cx.notify();
        self.run_save(job, cx);
    }

    pub(super) fn run_save(&mut self, job: SaveJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.save_current(&job_for.key, job_for.starred) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let job_starred = job.starred;
                let job_file = job.key.filename.clone();
                let ok = this.model.finish_save(job, result);
                let use_hud = this.should_use_hud(window, cx);
                let toast_text = this
                    .model
                    .state
                    .toast
                    .as_ref()
                    .map(|t| t.text.clone());
                desktop::logging::log(
                    "save",
                    &format!("ok={} starred={} profile={}", ok, job_starred, job_file),
                );
                if ok {
                    if let Some(toast) = this.model.state.toast.as_ref() {
                        this.announce(toast.text.clone());
                    }
                    if use_hud {
                        let title = toast_text.unwrap_or_else(|| {
                            if job_starred {
                                "已保存并收藏当前存档".to_string()
                            } else {
                                "已保存当前存档".to_string()
                            }
                        });
                        let sub = this
                            .model
                            .state
                            .active_profile
                            .as_ref()
                            .map(|p| {
                                if p.display_name.trim().is_empty() {
                                    p.filename.clone()
                                } else {
                                    p.display_name.clone()
                                }
                            })
                            .unwrap_or_default();
                        crate::hud::show(cx, &title, sub, crate::hud::HudTone::Success);
                    }
                    // Do not steal focus after a background save: the user may
                    // still be on a row, a toolbar button, or a tab stop.
                } else if use_hud {
                    let msg = toast_text
                        .or_else(|| this.model.state.last_error.clone())
                        .unwrap_or_else(|| "保存失败，请重试".to_string());
                    crate::hud::show(
                        cx,
                        "保存失败",
                        gracevault_app::model::auto_failure_message(&msg),
                        crate::hud::HudTone::Error,
                    );
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_star(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.selected_id() != Some(id) {
            let _ = self.model.select(id);
        }
        let ok = self.model.toggle_star(id);
        if ok {
            self.announce(if self.model.record(id).map(|r| r.starred).unwrap_or(false) {
                "已收藏这个时刻"
            } else {
                "已取消收藏"
            });
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_rename(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.begin_note_edit(id) {
            self.sync_note_input(window, cx);
            self.note_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_note_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_note_edit() {
            self.focus_later(FocusAfter::RenameOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_note_save(&mut self, cx: &mut Context<Self>) {
        let text = self.note_input.read(cx).value().to_string();
        if self.model.commit_note(&text) {
            if let Some(toast) = self.model.state.toast.as_ref() {
                self.announce(toast.text.clone());
            }
            self.after_change_no_window(cx);
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.focus_rename_or_root(window, cx);
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        } else {
            cx.notify();
        }
    }

    pub fn act_note_save_with_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.note_input.read(cx).value().to_string();
        if self.model.commit_note(&text) {
            if let Some(toast) = self.model.state.toast.as_ref() {
                self.announce(toast.text.clone());
            }
            self.focus_later(FocusAfter::RenameOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        } else {
            self.note_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Restore
    // ------------------------------------------------------------------

    pub fn act_restore_open(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        if let Some(job) = self.model.begin_restore_preview(id) {
            self.focus_later(FocusAfter::CancelConfirm, cx);
            self.after_change(window, cx);
            cx.notify();
            self.run_preview(job, cx);
        } else {
            self.focus_later(FocusAfter::ErrorTitle, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub(super) fn run_preview(&mut self, job: PreviewJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.preview_restore(&job_for.key, job_for.target_id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let _ = this.model.finish_restore_preview(job, result);
                if this.model.confirm_state().is_some() {
                    this.focus_later(FocusAfter::CancelConfirm, cx);
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_cancel_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_confirm() {
            self.announce("已取消还原");
            self.focus_later(FocusAfter::RestoreOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_retry_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.retry_preview() {
            self.focus_later(FocusAfter::CancelConfirm, cx);
            self.after_change(window, cx);
            cx.notify();
            self.run_preview(job, cx);
        }
    }

    pub fn act_back_to_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.back_to_detail() {
            self.focus_later(FocusAfter::RestoreOrRoot, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_confirm_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.f9.reset();
        if let Some(job) = self.model.begin_restore_confirm() {
            self.after_change(window, cx);
            cx.notify();
            self.run_restore(job, cx);
        }
    }

    pub fn act_undo_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.begin_undo_restore() {
            self.after_change(window, cx);
            cx.notify();
            self.run_restore(job, cx);
        } else {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub(super) fn run_restore(&mut self, job: RestoreJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_for = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match job_for.mode {
                        RestoreMode::Restore => {
                            service.restore(&job_for.key, job_for.target_id, job_for.confirm.as_ref())
                        }
                        RestoreMode::Undo { bound_rp_id } => service.undo_restore(
                            &job_for.key,
                            bound_rp_id,
                            job_for.confirm.as_ref(),
                        ),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_restore(job, result);
                match finish {
                    RestoreFinish::Success => {
                        let title = this
                            .model
                            .success_state()
                            .map(|s| {
                                if s.rebuilt {
                                    format!("重建完成，已重建到 {}", short_time(s.target_created_at))
                                } else {
                                    format!("还原完成，已回到 {}", short_time(s.target_created_at))
                                }
                            })
                            .unwrap_or_else(|| "还原完成".to_string());
                        this.announce(title);
                        this.focus_later(FocusAfter::ResultTitle, cx);
                    }
                    RestoreFinish::Error => {
                        if let Some(err) = this.model.error_state() {
                            let heading = if err.from_undo || err.is_undo_stale() {
                                "无法撤销还原"
                            } else if err.message.contains("重建") {
                                "重建失败"
                            } else {
                                "还原失败"
                            };
                            this.announce(format!("{heading}：{}", err.message));
                        }
                        this.focus_later(FocusAfter::ErrorTitle, cx);
                    }
                    RestoreFinish::Repreview(pj) => {
                        this.after_change(window, cx);
                        cx.notify();
                        this.run_preview(pj, cx);
                        return;
                    }
                    RestoreFinish::Ignored => {}
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn act_success_view_rp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.success_view_rp() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_success_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.success_done() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    pub fn act_go_recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.go_to_recycle() {
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Delete / rescue / purge
    // ------------------------------------------------------------------

    pub fn act_delete(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let was_rp = self.model.is_restore_point(id);
        if self.model.delete_snapshot(id) {
            self.announce(if was_rp { "已删除还原点" } else { "已删除存档" });
            window.focus(&self.focus.root, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_rescue(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.rescue_snapshot(id) {
            self.announce("已恢复到全部存档");
            window.focus(&self.focus.root, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    pub fn act_purge_open(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_purge_confirm(id) {
            self.focus_later(FocusAfter::PurgeCancel, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_purge_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_purge_confirm() {
            self.focus_later(FocusAfter::PurgeTrigger, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_purge_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.confirm_purge() {
            self.after_change(window, cx);
            cx.notify();
            let service = self.model.service().clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { service.purge_snapshot(job.snapshot_id) })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let ok = this.model.finish_purge(job, result);
                    if ok {
                        this.announce("已彻底删除存档");
                    }
                    this.after_change(window, cx);
                    window.focus(&this.focus.root, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn act_toast_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(action) = self.model.toast_action() {
            let ok = self.model.perform_toast_action(action);
            match action {
                ToastAction::UndoDelete(_) => {
                    if ok {
                        self.announce("已撤销删除");
                    }
                }
                ToastAction::UndoSave(_) => {
                    if ok {
                        self.announce("已撤销这次保存");
                    }
                }
                ToastAction::ViewSaved(id) => {
                    if ok {
                        let _ = id;
                        self.announce("已打开存档");
                    }
                }
            }
            self.sync_search_input(window, cx);
            self.after_change(window, cx);
            window.focus(&self.focus.root, cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Lightbox
    // ------------------------------------------------------------------

    pub fn act_zoom(&mut self, id: i64, _window: &mut Window, cx: &mut Context<Self>) {
        if self.model.open_lightbox(id) {
            let _ = self.ensure_thumb(id);
            self.focus_later(FocusAfter::LightboxClose, cx);
            cx.notify();
        }
    }

    pub fn act_lightbox_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_lightbox() {
            self.focus_later(FocusAfter::PreviewOrRoot, cx);
            cx.notify();
        }
    }

}

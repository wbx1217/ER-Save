//! Character detail modal (角色详情), snapshot export, open save location, and game launch.

use super::{FocusAfter, GraceApp};
use gracevault_app::b5_platform;
use gracevault_app::desktop;
use gracevault_app::model::{
    ExportFinish, ExportJob, ExportStart, GameLaunchFinish, JournalFinish, JournalJob, ToastTone,
};
use gracevault_app::platform;
use gpui_kit::*;
use std::path::PathBuf;

impl GraceApp {
    // ------------------------------------------------------------------
    // Batch 5 — US-55 journal (角色详情)
    // ------------------------------------------------------------------

    pub(super) fn run_journal_job(&mut self, job: JournalJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_bg = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.inspect_snapshot(job_bg.snapshot_id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_journal(&job, result);
                if finish == JournalFinish::Failed {
                    let msg = this
                        .model
                        .state
                        .journal
                        .as_ref()
                        .and_then(|j| j.error.clone())
                        .unwrap_or_else(|| "读取角色详情失败".to_string());
                    desktop::logging::log("journal.err", &msg);
                    this.announce(msg);
                } else {
                    desktop::logging::log(
                        "journal.loaded",
                        &format!(
                            "snapshot={} result={:?}",
                            job.snapshot_id, finish
                        ),
                    );
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn dispatch_journal_job(
        &mut self,
        job: Option<JournalJob>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match job {
            Some(job) => {
                self.f9.reset();
                self.focus_later(FocusAfter::JournalClose, cx);
                self.after_change(window, cx);
                cx.notify();
                self.run_journal_job(job, cx);
            }
            None => {
                if let Some(t) = self.model.state.toast.as_ref() {
                    self.announce(t.text.clone());
                }
                self.after_change(window, cx);
                cx.notify();
            }
        }
    }

    /// US-55: open the journal for the selected snapshot (deleted/missing
    /// selection falls back to the newest visible snapshot of the profile).
    /// With no snapshot an Info notice is shown and no modal opens.
    pub fn act_open_journal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job = self.model.open_journal();
        self.dispatch_journal_job(job, window, cx);
    }

    /// Open the journal modal for an explicit `snapshot_id` (including deleted
    /// recycle-bin rows from the snapshot context menu).
    pub fn act_open_journal_for(
        &mut self,
        snapshot_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job = self.model.open_journal_for(snapshot_id);
        self.dispatch_journal_job(job, window, cx);
    }

    /// US-55: detail action `角色详情` — same modal / same action.
    pub fn act_open_journal_from_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.act_open_journal(window, cx);
    }

    /// US-55: close the journal (Esc / 关闭 / ×); focus returns to the root.
    pub fn act_close_journal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_journal() {
            desktop::logging::log("journal.close", "closed by user");
            window.focus(&self.focus.root, cx);
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-55: switch the character rail (out-of-range indices ignored).
    pub fn act_journal_select_character(
        &mut self,
        index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.journal_select_character(index) {
            self.after_change_no_window(cx);
            cx.notify();
        }
    }

    /// US-55: `重试` in the journal error state.
    pub fn act_journal_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.journal_retry() {
            self.after_change(window, cx);
            cx.notify();
            self.run_journal_job(job, cx);
        }
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-56 export
    // ------------------------------------------------------------------

    pub(super) fn run_export_job(&mut self, job: ExportJob, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        let job_bg = job.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    service.export_snapshot(job_bg.snapshot_id, &job_bg.dest, job_bg.overwrite)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let finish = this.model.finish_export(&job, result);
                match finish {
                    ExportFinish::Success {
                        path,
                        filename,
                        overwritten,
                    } => {
                        desktop::logging::log(
                            "export.ok",
                            &format!(
                                "snapshot={} file={} overwritten={} path={}",
                                job.snapshot_id,
                                filename,
                                overwritten,
                                path.display()
                            ),
                        );
                        let text = this
                            .model
                            .state
                            .toast
                            .as_ref()
                            .map(|t| t.text.clone())
                            .unwrap_or_default();
                        this.announce(text);
                        match b5_platform::reveal_in_explorer(&path) {
                            Ok(()) => desktop::logging::log(
                                "export.reveal.ok",
                                &format!("path={}", path.display()),
                            ),
                            Err(err) => {
                                desktop::logging::log("export.reveal.err", &err);
                                this.model.add_integration_warning(format!(
                                    "导出成功，但无法在资源管理器中显示：{err}"
                                ));
                            }
                        }
                    }
                    ExportFinish::Failed(msg) => {
                        desktop::logging::log(
                            "export.err",
                            &format!("snapshot={} err={}", job.snapshot_id, msg),
                        );
                        this.announce(format!("导出失败：{msg}"));
                    }
                    ExportFinish::Ignored => {}
                }
                this.after_change(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// US-56: detail action `导出`. Captures the selected snapshot, lets the
    /// user pick a directory (native dialog on the UI thread; TEST-ONLY env
    /// `GV_B5_EXPORT_DIR` bypasses the dialog for headless smoke runs), asks
    /// core for the target path, then either shows the same-name overwrite
    /// confirmation or starts the background export job.
    pub fn act_export_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pick) = self.model.begin_export_select() else {
            if let Some(t) = self.model.state.toast.as_ref() {
                if t.tone == ToastTone::Error || t.tone == ToastTone::Info {
                    self.announce(t.text.clone());
                }
            }
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        self.f9.reset();
        self.after_change(window, cx);
        cx.notify();

        let start = self
            .model
            .state
            .last_export_dir
            .clone()
            .unwrap_or_else(b5_platform::default_export_dir);
        // TEST-ONLY (debug or `--features test-hooks`): when GV_B5_EXPORT_DIR
        // is set (non-empty), skip the native directory picker and use that
        // directory directly. Standard release builds always show the picker
        // on a dedicated STA worker thread so Win32's modal message loop never
        // re-enters `&mut GraceApp`.
        if let Some(dir) = platform::test_hook_env("GV_B5_EXPORT_DIR") {
            self.finish_export_dir_pick(pick, Ok(Some(PathBuf::from(dir))), window, cx);
            return;
        }
        let hwnd = self.effective_hwnd(window);
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    b5_platform::run_picker_on_sta_thread(move || {
                        b5_platform::pick_export_dir(hwnd, &start)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_export_dir_pick(pick, picked, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn finish_export_dir_pick(
        &mut self,
        pick: gracevault_app::model::ExportPick,
        picked: Result<Option<PathBuf>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = match picked {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                // Cancelled: no export, no error.
                self.model.cancel_export_select();
                self.after_change(window, cx);
                cx.notify();
                return;
            }
            Err(e) => {
                desktop::logging::log("export.dir.err", &e);
                self.model.cancel_export_select();
                let msg = format!("选择导出目录失败：{e}");
                self.model.state.last_error = Some(e);
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
                cx.notify();
                return;
            }
        };
        let target = match self.model.service().export_target_path(pick.snapshot_id, &dest) {
            Ok(path) => path,
            Err(e) => {
                desktop::logging::log("export.target.err", &e.message);
                self.model.cancel_export_select();
                let msg = format!("无法导出：{}", e.message);
                self.model.state.last_error = Some(e.message);
                self.model.show_notice(msg.clone(), ToastTone::Error);
                self.announce(msg);
                self.after_change(window, cx);
                cx.notify();
                return;
            }
        };
        let exists = target.exists();
        match self
            .model
            .begin_export_target(&pick, dest, target, exists)
        {
            ExportStart::Started(job) => {
                desktop::logging::log(
                    "export.begin",
                    &format!(
                        "snapshot={} overwrite={} path={}",
                        job.snapshot_id,
                        job.overwrite,
                        job.target_path.display()
                    ),
                );
                self.run_export_job(job, cx);
            }
            ExportStart::NeedsConfirm => {
                let msg = "同名文件已存在，请确认是否覆盖导出副本";
                self.announce(msg);
                self.focus_later(FocusAfter::ExportCancel, cx);
            }
            ExportStart::Unavailable => {
                if let Some(t) = self.model.state.toast.as_ref() {
                    self.announce(t.text.clone());
                }
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    /// Alias used by older call sites / docs: same as [`Self::act_export_selected`].
    #[allow(dead_code)]
    pub fn act_open_export_for_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.act_export_selected(window, cx);
    }

    /// US-56: `取消` / `×` / Esc in the overwrite confirmation: cancel only the
    /// export, leaving the detail page and snapshot untouched.
    pub fn act_export_confirm_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.cancel_export_confirm() {
            desktop::logging::log("export.confirm.cancel", "user cancelled overwrite");
            window.focus(&self.focus.root, cx);
            self.announce("已取消导出");
            self.after_change(window, cx);
            cx.notify();
        }
    }

    /// US-56: `覆盖并导出`: only the chosen export copy is replaced
    /// (`overwrite = true`); the vault / live save are never touched.
    pub fn act_export_confirm_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.model.confirm_export_overwrite() {
            desktop::logging::log(
                "export.begin",
                &format!(
                    "snapshot={} overwrite={} path={}",
                    job.snapshot_id,
                    job.overwrite,
                    job.target_path.display()
                ),
            );
            self.run_export_job(job, cx);
        }
        self.after_change(window, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-57 open save location
    // ------------------------------------------------------------------

    /// US-57: `打开存档位置` — resolve the current profile's save directory
    /// (fallback parent when missing) and open it in Explorer.
    pub fn act_open_save_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.service().save_location_target() {
            Ok(target) => {
                let open = b5_platform::open_folder(&target.path);
                match &open {
                    Ok(()) => desktop::logging::log(
                        "location.open",
                        &format!(
                            "path={} fallback={} note={}",
                            target.path.display(),
                            target.fallback,
                            target.note.clone().unwrap_or_default()
                        ),
                    ),
                    Err(e) => desktop::logging::log(
                        "location.open.err",
                        &format!("path={} err={}", target.path.display(), e),
                    ),
                }
                let _finish = self.model.finish_open_save_location(&target, open);
                let text = self
                    .model
                    .state
                    .toast
                    .as_ref()
                    .map(|t| t.text.clone())
                    .unwrap_or_default();
                self.announce(text);
            }
            Err(e) => {
                desktop::logging::log("location.open.err", &e.message);
                let text = format!("无法打开存档位置：{}", e.message);
                self.model.state.last_error = Some(e.message);
                self.model.show_notice(text.clone(), ToastTone::Error);
                self.announce(text);
            }
        }
        self.after_change(window, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Batch 5 — US-58 start game
    // ------------------------------------------------------------------

    /// US-58: `启动游戏` — resolve the configured / auto-detected executable,
    /// run `ShellExecuteW` on the background executor, hide the main window to
    /// the tray only on success, and report read-only mode without blocking.
    pub fn act_start_game(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let unbound_mod = self.model.active_profile_needs_launch_binding();
        let Some(plan) = self.model.begin_game_launch() else {
            if let Some(t) = self.model.state.toast.as_ref() {
                if t.tone == ToastTone::Error || t.tone == ToastTone::Info {
                    self.announce(t.text.clone());
                }
            }
            if unbound_mod && self.model.state.settings_modal.is_none() {
                if self.model.state.profiles.len() >= 2 {
                    if self.model.open_profile_menu() {
                        self.profile_menu_seq = self.profile_menu_seq.wrapping_add(1);
                        window.focus(&self.focus.profile_first, cx);
                    }
                } else {
                    self.act_open_settings(window, cx);
                    return;
                }
            }
            self.after_change(window, cx);
            cx.notify();
            return;
        };
        desktop::logging::log(
            "launch.begin",
            &format!(
                "configured={} target={} readonly={}",
                plan.configured_path, plan.target, plan.readonly
            ),
        );
        self.after_change(window, cx);
        cx.notify();
        let target = plan.target.clone();
        cx.spawn(async move |this, cx| {
            let path_for_bg = target.clone();
            let result = cx
                .background_executor()
                .spawn(async move { b5_platform::launch_game(&path_for_bg) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match this.model.finish_game_launch(&plan, result) {
                    GameLaunchFinish::Launched { target, readonly } => {
                        desktop::logging::log("launch.ok", &format!("path={target}"));
                        // Hide first: `external_feedback` routes to the HUD only
                        // when the main window is hidden/unfocused. Showing the
                        // read-only notice before hiding put it in a main-window
                        // toast that disappeared with the window (B5 review P1).
                        this.after_change(window, cx);
                        this.hide_main_window(window, cx);
                        if readonly {
                            // US-54/58: read-only notice without blocking launch.
                            this.external_feedback(
                                window,
                                cx,
                                "已启动游戏",
                                "当前为只读，游戏进度不会写入磁盘",
                                ToastTone::Info,
                            );
                        } else {
                            this.announce("已启动游戏");
                        }
                        this.after_change(window, cx);
                    }
                    GameLaunchFinish::Failed(msg) => {
                        desktop::logging::log(
                            "launch.err",
                            &format!("path={target} err={msg}"),
                        );
                        this.announce(format!("无法启动游戏：{msg}"));
                        this.after_change(window, cx);
                    }
                    GameLaunchFinish::Ignored => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

}

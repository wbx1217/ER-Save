//! Character detail modal (角色详情), snapshot export, open save location, and game launch.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // Batch 5: US-55 character detail modal (角色详情)
    // -----------------------------------------------------------------------

    /// US-55 target: the currently selected snapshot when it exists and is not
    /// deleted; otherwise the current profile's newest visible (non-deleted)
    /// snapshot. `None` when there is no snapshot at all.
    pub fn journal_target(&self) -> Option<SnapshotRecord> {
        let selected = self
            .state
            .selected_id()
            .and_then(|id| self.state.record(id).cloned())
            .filter(|r| !r.deleted);
        selected.or_else(|| {
            self.state
                .snapshots
                .iter()
                .filter(|r| !r.deleted)
                .max_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                })
                .cloned()
        })
    }

    /// US-55: open the journal modal for the selected (or newest visible)
    /// snapshot and return the background `inspect_snapshot` job. Without any
    /// snapshot an Info notice `暂无可查看的存档，请先保存或还原一次` is pushed
    /// and `None` returned. Refuses to stack on another dialog / write.
    pub fn open_journal(&mut self) -> Option<JournalJob> {
        self.open_journal_with_target(|this| this.journal_target())
    }

    /// Open the journal modal for an explicit `snapshot_id` (including deleted
    /// recycle-bin rows, since `service.inspect_snapshot` is strictly read-only
    /// and supports inspecting deleted rows).
    pub fn open_journal_for(&mut self, snapshot_id: i64) -> Option<JournalJob> {
        self.open_journal_with_target(|this| this.record(snapshot_id).cloned())
    }

    pub(super) fn open_journal_with_target(
        &mut self,
        resolve_target: impl FnOnce(&Self) -> Option<SnapshotRecord>,
    ) -> Option<JournalJob> {
        if self.state.journal.is_some() {
            return None;
        }
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在处理其他操作，请稍候再查看角色详情".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        }
        if self.state.has_blocking_overlay() || self.state.note_editing.is_some() {
            return None;
        }
        let Some(target) = resolve_target(self) else {
            self.push_toast(
                "暂无可查看的存档，请先保存或还原一次".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        };
        self.arm_journal_modal(target)
    }

    pub(super) fn arm_journal_modal(&mut self, target: SnapshotRecord) -> Option<JournalJob> {
        let token = self.next_token();
        self.state.context_menu = None;
        self.state.journal = Some(JournalModal {
            token,
            snapshot_id: target.id,
            filename: target.filename.clone(),
            snapshot_title: display_title(&target).to_string(),
            snapshot_created_at: target.created_at,
            loading: true,
            details: None,
            selected_character: 0,
            error: None,
        });
        self.state.last_error = None;
        self.touch();
        Some(JournalJob {
            token,
            snapshot_id: target.id,
        })
    }

    /// US-55: complete `service.inspect_snapshot(job.snapshot_id)` on the main
    /// thread. Characters are ordered by playtime descending (ties: smaller
    /// slot index first) and the longest character is selected by default.
    /// Stale tokens (modal closed / retried) are ignored.
    pub fn finish_journal(
        &mut self,
        job: &JournalJob,
        result: Result<SnapshotDetails, ServiceError>,
    ) -> JournalFinish {
        let Some(modal) = self.state.journal.as_mut() else {
            return JournalFinish::Ignored;
        };
        if modal.token != job.token || modal.snapshot_id != job.snapshot_id {
            return JournalFinish::Ignored;
        }
        match result {
            Ok(mut details) => {
                details.characters.sort_by(|a, b| {
                    b.playtime_secs
                        .cmp(&a.playtime_secs)
                        .then_with(|| a.slot_index.cmp(&b.slot_index))
                });
                let empty = details.characters.is_empty();
                modal.loading = false;
                modal.error = None;
                modal.details = Some(details);
                modal.selected_character = 0;
                self.touch();
                if empty {
                    JournalFinish::Empty
                } else {
                    JournalFinish::Loaded
                }
            }
            Err(e) => {
                modal.loading = false;
                modal.details = None;
                modal.selected_character = 0;
                modal.error = Some(format!("无法读取角色详情：{}", e.message));
                self.state.last_error = Some(e.message);
                self.touch();
                JournalFinish::Failed
            }
        }
    }

    /// US-55: retry a failed journal load. Returns a fresh job (new token) while
    /// the modal stays open in `loading` state; `None` when no modal is open,
    /// a load is already in flight, or the modal is in the empty-data state
    /// (the UI only shows 重试 on errors).
    pub fn journal_retry(&mut self) -> Option<JournalJob> {
        let snapshot_id = {
            let modal = self.state.journal.as_ref()?;
            if modal.loading || modal.error.is_none() {
                return None;
            }
            modal.snapshot_id
        };
        let token = self.next_token();
        if let Some(modal) = self.state.journal.as_mut() {
            modal.token = token;
            modal.loading = true;
            modal.error = None;
            modal.details = None;
            modal.selected_character = 0;
        }
        self.state.last_error = None;
        self.touch();
        Some(JournalJob {
            token,
            snapshot_id,
        })
    }

    /// US-55: close the journal modal (Esc / 关闭 / ×). Ignored while a load is
    /// in flight? No: closing always wins; the late result is ignored by token.
    pub fn close_journal(&mut self) -> bool {
        let had = self.state.journal.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    /// US-55: switch the character rail. Out-of-range indices are ignored.
    /// Returns `true` for a valid index (even when it is already selected).
    pub fn journal_select_character(&mut self, index: usize) -> bool {
        let Some(modal) = self.state.journal.as_mut() else {
            return false;
        };
        let Some(details) = modal.details.as_ref() else {
            return false;
        };
        if index >= details.characters.len() {
            return false;
        }
        if modal.selected_character != index {
            modal.selected_character = index;
            self.touch();
        }
        true
    }

    /// US-55: character currently highlighted by the journal rail, if loaded.
    pub fn journal_selected_character(&self) -> Option<&gracevault_core::elden::CharacterSlotInfo> {
        let modal = self.state.journal.as_ref()?;
        let details = modal.details.as_ref()?;
        details.characters.get(modal.selected_character)
    }

    // -----------------------------------------------------------------------
    // Batch 5: US-56 export
    // -----------------------------------------------------------------------

    /// US-56: export candidate for the current detail selection. `None` when
    /// the inspector is not showing a detail, nothing is selected, or the
    /// snapshot is deleted (deleted snapshots cannot be exported; restore first).
    pub fn export_candidate(&self) -> Option<ExportPick> {
        if !self.state.inspector.is_detail() {
            return None;
        }
        let id = self.state.selected_id()?;
        let record = self.state.record(id)?;
        if record.deleted {
            return None;
        }
        Some(ExportPick {
            snapshot_id: record.id,
            filename: record.filename.clone(),
            raw_hash: record.raw_hash.clone(),
        })
    }

    /// US-56: gate + snapshot identity for the export button. Sets
    /// `export_selecting` so the native directory picker cannot be opened twice.
    /// Busy / in-flight export requests are rejected with feedback (or ignored
    /// when the same export flow is already active).
    pub fn begin_export_select(&mut self) -> Option<ExportPick> {
        if self.state.export_selecting
            || self.state.export_busy.is_some()
            || self.state.export_confirm.is_some()
        {
            return None;
        }
        if self.state.journal.is_some()
            || self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.settings_modal.is_some()
            || self.state.close_confirm.is_some()
            || self.state.shortcut_help_open
            || self.state.hotkey_capture.is_some()
            || self.state.note_editing.is_some()
            || self.state.profile_menu.open
        {
            return None;
        }
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在处理其他操作，请稍候再导出".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        }
        if let Some(record) = self.state.selected_record() {
            if record.deleted {
                self.push_toast(
                    "已删除的存档不能导出，请先恢复为普通存档".to_string(),
                    None,
                    ToastTone::Info,
                );
                self.touch();
                return None;
            }
        }
        let pick = self.export_candidate()?;
        self.state.context_menu = None;
        self.state.export_selecting = true;
        self.state.last_error = None;
        self.touch();
        Some(pick)
    }

    /// Cancel the directory-picker selection state (dialog cancelled or
    /// failed before a target path was known).
    pub fn cancel_export_select(&mut self) {
        if self.state.export_selecting {
            self.state.export_selecting = false;
            self.touch();
        }
    }

    /// US-56: we now know the chosen directory and the would-be target path.
    /// If the target already exists the overwrite confirmation is shown; if
    /// not, the background export job is armed (`overwrite = false`).
    pub fn begin_export_target(
        &mut self,
        pick: &ExportPick,
        dest: PathBuf,
        target_path: PathBuf,
        target_exists: bool,
    ) -> ExportStart {
        self.state.export_selecting = false;
        if self.state.export_busy.is_some()
            || self.state.export_confirm.is_some()
            || !self.state.busy.is_idle()
        {
            self.touch();
            return ExportStart::Unavailable;
        }
        let still_exportable = self
            .state
            .record(pick.snapshot_id)
            .map(|r| !r.deleted)
            .unwrap_or(false);
        if !still_exportable {
            self.push_toast(
                "存档已不可导出（可能已删除），请刷新后重试".to_string(),
                None,
                ToastTone::Error,
            );
            self.touch();
            return ExportStart::Unavailable;
        }
        let filename = target_path
            .file_name()
            .and_then(|f| f.to_str())
            .filter(|f| !f.is_empty())
            .map(|f| f.to_string())
            .unwrap_or_else(|| pick.filename.clone());
        if target_exists {
            self.state.export_confirm = Some(ExportConfirmModal {
                snapshot_id: pick.snapshot_id,
                filename,
                raw_hash: pick.raw_hash.clone(),
                dest,
                path: target_path,
            });
            self.touch();
            return ExportStart::NeedsConfirm;
        }
        let token = self.next_token();
        let job = ExportJob {
            token,
            snapshot_id: pick.snapshot_id,
            filename,
            raw_hash: pick.raw_hash.clone(),
            dest,
            target_path,
            overwrite: false,
        };
        self.state.export_busy = Some(job.clone());
        self.state.last_error = None;
        self.touch();
        ExportStart::Started(job)
    }

    /// US-56: user confirmed `覆盖并导出` in the same-name confirmation.
    /// Consumes the confirmation and arms the background job with
    /// `overwrite = true` (only the chosen export copy is replaced).
    pub fn confirm_export_overwrite(&mut self) -> Option<ExportJob> {
        let confirm = self.state.export_confirm.take()?;
        if self.state.export_busy.is_some() || !self.state.busy.is_idle() {
            self.state.export_confirm = Some(confirm);
            self.touch();
            return None;
        }
        let token = self.next_token();
        let job = ExportJob {
            token,
            snapshot_id: confirm.snapshot_id,
            filename: confirm.filename,
            raw_hash: confirm.raw_hash,
            dest: confirm.dest,
            target_path: confirm.path,
            overwrite: true,
        };
        self.state.export_busy = Some(job.clone());
        self.state.last_error = None;
        self.touch();
        Some(job)
    }

    /// US-56: `取消` / `×` / Esc in the overwrite confirmation. No export runs
    /// and nothing is written. Returns `true` when a confirmation was closed.
    pub fn cancel_export_confirm(&mut self) -> bool {
        let had = self.state.export_confirm.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    /// US-56: complete `service.export_snapshot(job.snapshot_id, &job.dest,
    /// job.overwrite)` on the main thread. Success updates `last_export_dir` /
    /// `last_export` and pushes `导出成功：<path>`; failure keeps the detail and
    /// pushes `导出失败：<message>`; stale tokens are ignored.
    pub fn finish_export(
        &mut self,
        job: &ExportJob,
        result: Result<ExportOutcome, ServiceError>,
    ) -> ExportFinish {
        let matches = self
            .state
            .export_busy
            .as_ref()
            .map(|j| j.token == job.token)
            .unwrap_or(false);
        if !matches {
            return ExportFinish::Ignored;
        }
        self.state.export_busy = None;
        match result {
            Ok(outcome) => {
                let path = outcome.path;
                let filename = outcome.filename;
                let overwritten = outcome.overwritten;
                if let Some(parent) = path.parent() {
                    self.state.last_export_dir = Some(parent.to_path_buf());
                }
                self.state.last_export = Some(ExportedFile {
                    path: path.clone(),
                    filename: filename.clone(),
                    overwritten,
                });
                self.state.last_error = None;
                self.push_toast(format!("导出成功：{}", path.display()), None, ToastTone::Success);
                self.touch();
                ExportFinish::Success {
                    path,
                    filename,
                    overwritten,
                }
            }
            Err(e) => {
                let message = e.message;
                self.state.last_error = Some(message.clone());
                self.push_toast(format!("导出失败：{message}"), None, ToastTone::Error);
                self.touch();
                ExportFinish::Failed(message)
            }
        }
    }

    /// US-56: true while an export job or the directory picker is in flight.
    pub fn export_in_flight(&self) -> bool {
        self.state.export_in_flight()
    }

    // -----------------------------------------------------------------------
    // Batch 5: US-57 open save location / US-58 start game
    // -----------------------------------------------------------------------

    /// US-57: push the feedback toast for opening the save location after the
    /// service resolved `target` and `b5_platform::open_folder` returned
    /// `open`. Fallback opens surface the core `note` in an Info toast; `Ok`
    /// without fallback pushes `已打开存档位置`; `Err` pushes an Error toast.
    pub fn finish_open_save_location(
        &mut self,
        target: &SaveLocation,
        open: Result<(), String>,
    ) -> SaveLocationFinish {
        match open {
            Ok(()) => {
                if target.fallback {
                    let note = target
                        .note
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| "原存档目录不可用，已打开可用父目录".to_string());
                    self.push_toast(format!("已打开存档位置：{note}"), None, ToastTone::Info);
                    self.touch();
                    SaveLocationFinish::OpenedFallback
                } else {
                    self.push_toast("已打开存档位置".to_string(), None, ToastTone::Info);
                    self.touch();
                    SaveLocationFinish::Opened
                }
            }
            Err(e) => {
                let text = format!("无法打开存档位置：{e}");
                self.state.last_error = Some(text.clone());
                self.push_toast(text, None, ToastTone::Error);
                self.touch();
                SaveLocationFinish::Failed
            }
        }
    }

    /// US-58: gate for starting the game (no toast; used by tests / callers).
    /// Returns the reason why the launch must not start right now.
    pub fn game_launch_blocked_reason(&self) -> Option<&'static str> {
        if self.state.launch.launching {
            return Some("正在启动游戏…");
        }
        if self.state.game_running() {
            return Some("游戏已在运行中");
        }
        if !self.state.busy.is_idle() {
            return Some("正在处理其他操作，请稍候再启动游戏");
        }
        None
    }

    pub(super) fn report_game_launch_rejection(&mut self, message: String, ignore: bool) {
        if !ignore {
            self.state.launch.error = Some(message.clone());
            self.state.last_error = Some(message.clone());
            self.push_toast(message, None, ToastTone::Error);
        }
        self.touch();
    }

    pub(super) fn arm_game_launch(&mut self, configured_path: String, target: String) -> GameLaunchPlan {
        let token = self.next_token();
        self.pending_launch = Some(token);
        self.state.launch.launching = true;
        self.state.launch.error = None;
        self.state.last_error = None;
        self.touch();
        GameLaunchPlan {
            token,
            configured_path,
            target,
            readonly: self
                .state
                .active_profile
                .as_ref()
                .map(|p| p.is_readonly)
                .unwrap_or(false),
        }
    }

    /// True when the active profile is a non-vanilla Mod save with no bound launch path.
    pub fn active_profile_needs_launch_binding(&self) -> bool {
        let Some(profile) = self.state.active_profile.as_ref() else {
            return false;
        };
        !is_vanilla_save_filename(&profile.filename)
            && self
                .state
                .settings
                .launch_path_for_profile(&profile.steam_id, &profile.filename)
                .is_none()
    }

    /// US-58: resolve the launch target through the core service (per-profile
    /// binding first, vanilla Steam auto-detection fallback) and arm a
    /// `GameLaunchPlan`. Mod saves without an explicit binding are rejected
    /// immediately so they never launch the wrong executable.
    pub fn begin_game_launch(&mut self) -> Option<GameLaunchPlan> {
        match self.game_launch_blocked_reason() {
            Some("正在启动游戏…") => return None,
            Some(reason) => {
                let ignore = reason == "正在启动游戏…";
                self.report_game_launch_rejection(reason.to_string(), ignore);
                return None;
            }
            None => {}
        }
        let active_pair = self
            .state
            .active_profile
            .as_ref()
            .map(|p| (p.steam_id.as_str(), p.filename.as_str()));
        let configured = match self
            .state
            .settings
            .resolved_configured_launch_path(active_pair)
        {
            Ok(path) => path,
            Err(msg) => {
                self.report_game_launch_rejection(msg, false);
                return None;
            }
        };
        match self.service.resolve_game_launch_target(&configured) {
            Ok(target) => Some(self.arm_game_launch(configured, target)),
            Err(e) => {
                let msg = format!("无法启动游戏：{}", e.message);
                self.state.launch.error = Some(e.message.clone());
                self.state.last_error = Some(e.message);
                self.push_toast(msg, None, ToastTone::Error);
                self.touch();
                None
            }
        }
    }

    /// US-58 test / fake-injection variant of `begin_game_launch`: `resolve`
    /// plays the role of `service.resolve_game_launch_target(configured)`.
    pub fn begin_game_launch_with(
        &mut self,
        resolve: impl FnOnce(&str) -> Result<String, ServiceError>,
    ) -> Option<GameLaunchPlan> {
        match self.game_launch_blocked_reason() {
            Some("正在启动游戏…") => return None,
            Some(reason) => {
                self.report_game_launch_rejection(reason.to_string(), false);
                return None;
            }
            None => {}
        }
        let active_pair = self
            .state
            .active_profile
            .as_ref()
            .map(|p| (p.steam_id.as_str(), p.filename.as_str()));
        let configured = match self
            .state
            .settings
            .resolved_configured_launch_path(active_pair)
        {
            Ok(path) => path,
            Err(msg) => {
                self.report_game_launch_rejection(msg, false);
                return None;
            }
        };
        match resolve(&configured) {
            Ok(target) => Some(self.arm_game_launch(configured, target)),
            Err(e) => {
                let msg = format!("无法启动游戏：{}", e.message);
                self.state.launch.error = Some(e.message.clone());
                self.state.last_error = Some(e.message);
                self.push_toast(msg, None, ToastTone::Error);
                self.touch();
                None
            }
        }
    }

    /// US-58: complete `b5_platform::launch_game(&plan.target)`. On success the
    /// app hides the main window to the tray (and shows the read-only notice
    /// when `readonly`); on failure the window stays visible and an Error toast
    /// `无法启动游戏：<message>` is pushed. Stale plans are ignored.
    pub fn finish_game_launch(
        &mut self,
        plan: &GameLaunchPlan,
        result: Result<(), String>,
    ) -> GameLaunchFinish {
        if self.pending_launch != Some(plan.token) || !self.state.launch.launching {
            return GameLaunchFinish::Ignored;
        }
        self.pending_launch = None;
        self.state.launch.launching = false;
        match result {
            Ok(()) => {
                self.state.launch.error = None;
                self.state.last_error = None;
                self.touch();
                GameLaunchFinish::Launched {
                    target: plan.target.clone(),
                    readonly: plan.readonly,
                }
            }
            Err(message) => {
                self.state.launch.error = Some(message.clone());
                self.state.last_error = Some(message.clone());
                self.push_toast(format!("无法启动游戏：{message}"), None, ToastTone::Error);
                self.touch();
                GameLaunchFinish::Failed(message)
            }
        }
    }

    /// US-58: ShellExecute is in flight.
    pub fn launch_in_progress(&self) -> bool {
        self.state.launch_in_progress()
    }
}

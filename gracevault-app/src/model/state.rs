//! Single source of truth for window state (`AppState`) and pure read-only queries.

use super::*;

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

/// Everything the window renders. The UI should read this and never recompute
/// business rules (counts, selection, eligibility) on its own.
#[derive(Clone, Debug)]
pub struct AppState {
    // --- reducer / data ----------------------------------------------------
    pub view: ViewState,
    pub output: ViewOutput,
    pub view_inputs: ViewInputs,
    /// Raw records of the active profile: active rows, then the active restore
    /// point (if any), then deleted rows. Use `record(id)` for lookups.
    pub snapshots: Vec<SnapshotRecord>,
    pub profiles: Vec<SaveProfile>,
    pub active_profile: Option<SaveProfile>,
    pub settings: AppSettings,
    // --- B3: game probe / automatic-backup worker / profile menu -----------
    /// Last game-process probe result (3 s worker tick).
    pub game_status: GameStatus,
    /// UI-side mirror of the automatic-backup worker (retry / attempt state).
    pub auto: AutoBackupUiState,
    /// Interactive profile card menu (profile switch + read-only toggle).
    pub profile_menu: ProfileMenuState,
    // --- inspector / inline editors / modals ------------------------------
    pub inspector: Inspector,
    pub note_editing: Option<i64>,
    pub note_error: Option<String>,
    pub lightbox: Option<LightboxState>,
    pub settings_modal: Option<SettingsModal>,
    pub purge_confirm: Option<PurgeConfirm>,
    // --- B4: close confirmation / hotkey capture / shortcut help / warnings --
    /// US-59 close dialog (`None` = not showing). While `Some`, the app must
    /// treat the window as modal (`modal_open`).
    pub close_confirm: Option<CloseConfirmState>,
    /// Current hotkey capture row in the settings modal, if any (US-60/82).
    pub hotkey_capture: Option<HotkeyField>,
    /// Last capture validation error (kept while the capture row stays open).
    pub hotkey_capture_error: Option<String>,
    /// `?` shortcut-help dialog (US-60 / B4 initial).
    pub shortcut_help_open: bool,
    /// Persistent startup/integration warnings (hotkey/tray/autostart failures,
    /// US-64/70). Rendered by `render_banner`; never a 2.2 s toast.
    pub integration_warnings: Vec<String>,
    // --- B5: journal / export / launch / save location ----------------------
    /// US-55 journal modal (`None` = closed).
    pub journal: Option<JournalModal>,
    /// US-56 overwrite confirmation (`None` = not showing).
    pub export_confirm: Option<ExportConfirmModal>,
    /// US-56 export job running on the background executor.
    pub export_busy: Option<ExportJob>,
    /// True while the native export directory picker (or the synchronous
    /// target-path precheck) is in progress on the UI thread.
    pub export_selecting: bool,
    /// US-58 launch state (double-launch guard + last error).
    pub launch: LaunchState,
    /// Session memory of the last successful export directory.
    pub last_export_dir: Option<PathBuf>,
    /// Last successful export of this session.
    pub last_export: Option<ExportedFile>,
    // --- B7: context menu --------------------------------------------------
    /// Active row context menu (`None` = closed). Cleared automatically on
    /// view/filter/search/page/profile/selection changes or when a modal opens.
    pub context_menu: Option<ContextMenuState>,
    // --- feedback ----------------------------------------------------------
    pub toast: Option<ToastState>,
    pub undo_save: Option<UndoView>,
    pub undo_delete: Option<UndoDelete>,
    pub banner: Option<Banner>,
    pub startup_warnings: Vec<String>,
    /// Warnings drained from the service after startup (`drain_warnings`).
    pub runtime_warnings: Vec<String>,
    pub migration_notice: Option<String>,
    pub last_error: Option<String>,
    // --- operation phase / change detection --------------------------------
    pub busy: Busy,
    pub revision: u64,
}

impl AppState {
    pub(super) fn empty() -> Self {
        let view = ViewState::default();
        let view_inputs = ViewInputs::default();
        let output = view_model::render(&view_inputs, &view);
        Self {
            view,
            output,
            view_inputs,
            snapshots: Vec::new(),
            profiles: Vec::new(),
            active_profile: None,
            settings: AppSettings::default(),
            game_status: GameStatus::NotRunning,
            auto: AutoBackupUiState::default(),
            profile_menu: ProfileMenuState::default(),
            inspector: Inspector::Detail,
            note_editing: None,
            note_error: None,
            lightbox: None,
            settings_modal: None,
            purge_confirm: None,
            close_confirm: None,
            hotkey_capture: None,
            hotkey_capture_error: None,
            shortcut_help_open: false,
            integration_warnings: Vec::new(),
            journal: None,
            export_confirm: None,
            export_busy: None,
            export_selecting: false,
            launch: LaunchState::default(),
            last_export_dir: None,
            last_export: None,
            context_menu: None,
            toast: None,
            undo_save: None,
            undo_delete: None,
            banner: None,
            startup_warnings: Vec::new(),
            runtime_warnings: Vec::new(),
            migration_notice: None,
            last_error: None,
            busy: Busy::Idle,
            revision: 0,
        }
    }
}

/// Read-only lookups on the state itself (same semantics as the `AppModel`
/// helpers). Handy for GPUI render code that only has `&AppState`.
impl AppState {
    pub fn record(&self, id: i64) -> Option<&SnapshotRecord> {
        self.snapshots.iter().find(|s| s.id == id)
    }

    pub fn view_item(&self, id: i64) -> Option<&ViewItem> {
        self.output.items.iter().find(|i| i.snapshot.id == id)
    }

    pub fn selected_id(&self) -> Option<i64> {
        self.output.selected_id.or(self.view.selected_id)
    }

    pub fn selected_item(&self) -> Option<&ViewItem> {
        self.output.selected_item()
    }

    pub fn selected_view_snapshot(&self) -> Option<&ViewSnapshot> {
        self.output.selected_item().map(|i| &i.snapshot)
    }

    pub fn selected_record(&self) -> Option<&SnapshotRecord> {
        self.selected_id().and_then(|id| self.record(id))
    }

    /// Key of the active profile (`None` when no profile is selected).
    pub fn active_key(&self) -> Option<ProfileKey> {
        self.active_profile
            .as_ref()
            .map(|p| ProfileKey::new(p.steam_id.clone(), p.filename.clone()))
    }

    pub fn is_busy(&self) -> bool {
        !self.busy.is_idle()
    }

    pub fn confirm_state(&self) -> Option<&ConfirmState> {
        self.inspector.confirm()
    }

    pub fn success_state(&self) -> Option<&SuccessState> {
        self.inspector.success()
    }

    pub fn error_state(&self) -> Option<&ErrorState> {
        self.inspector.error()
    }

    /// Action of the current toast, if any.
    pub fn toast_action(&self) -> Option<ToastAction> {
        self.toast.as_ref().and_then(|t| t.action)
    }

    pub fn is_active_snapshot(&self, id: i64) -> bool {
        self.view_inputs.active.iter().any(|s| s.id == id)
    }

    pub fn is_restore_point(&self, id: i64) -> bool {
        self.view_inputs
            .restore_point
            .as_ref()
            .map(|s| s.id == id)
            .unwrap_or(false)
    }

    pub fn is_deleted(&self, id: i64) -> bool {
        self.view_inputs.deleted.iter().any(|s| s.id == id)
    }

    pub fn can_restore(&self, id: i64) -> bool {
        self.is_active_snapshot(id) || self.is_restore_point(id)
    }

    pub fn can_toggle_star(&self, id: i64) -> bool {
        self.is_active_snapshot(id)
    }

    pub fn can_edit_note(&self, id: i64) -> bool {
        self.can_restore(id)
    }

    pub fn can_delete(&self, id: i64) -> bool {
        self.can_restore(id)
    }

    pub fn can_rescue(&self, id: i64) -> bool {
        self.is_deleted(id)
    }

    pub fn can_purge(&self, id: i64) -> bool {
        self.is_deleted(id)
    }

    pub fn has_thumb(&self, id: i64) -> bool {
        self.record(id).map(|r| r.has_thumb).unwrap_or(false)
    }

    pub fn can_open_lightbox(&self, id: i64) -> bool {
        self.has_thumb(id)
    }

    pub fn is_settings_dirty(&self) -> bool {
        self.settings_modal
            .as_ref()
            .map(|m| m.is_dirty())
            .unwrap_or(false)
    }

    /// True while the US-59 close confirmation dialog is showing.
    pub fn is_close_confirm_open(&self) -> bool {
        self.close_confirm.is_some()
    }

    /// True while the shortcut-help dialog is showing.
    pub fn is_shortcut_help_open(&self) -> bool {
        self.shortcut_help_open
    }

    /// True while a settings hotkey row is waiting for a key press. The app
    /// must pause global hotkey dispatch and ignore save/restore shortcuts.
    pub fn is_settings_capturing(&self) -> bool {
        self.hotkey_capture.is_some()
    }

    /// True while a modal dialog, popover overlay, or non-detail inspector
    /// page is active (blocks opening a new row context menu).
    pub fn has_blocking_overlay(&self) -> bool {
        self.lightbox.is_some()
            || self.purge_confirm.is_some()
            || self.settings_modal.is_some()
            || self.profile_menu.open
            || self.close_confirm.is_some()
            || self.shortcut_help_open
            || self.hotkey_capture.is_some()
            || self.journal.is_some()
            || self.export_confirm.is_some()
            || self.export_busy.is_some()
            || self.export_selecting
            || !self.inspector.is_detail()
    }

    /// Compute the exact context menu items and enabled flags for `snapshot_id`
    /// based on its row type (active snapshot, pinned active restore point, or
    /// deleted row) and current busy/export states. Returns an empty `Vec` when
    /// `snapshot_id` is not present in the active profile's loaded snapshots.
    pub fn context_menu_items(&self, snapshot_id: i64) -> Vec<ContextMenuItem> {
        let Some(record) = self.record(snapshot_id) else {
            return Vec::new();
        };
        let busy = self.is_busy();
        let exporting = self.export_in_flight();

        if record.deleted {
            vec![
                ContextMenuItem {
                    action: ContextMenuAction::Rescue,
                    label: "恢复存档",
                    enabled: !busy && self.can_rescue(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::EditNote,
                    label: "编辑备注",
                    enabled: !busy && self.can_edit_note(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::InspectJournal,
                    label: "查看角色详情",
                    enabled: !busy && !exporting,
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::Purge,
                    label: "彻底删除",
                    enabled: !busy && self.can_purge(snapshot_id),
                    danger: true,
                    separator_before: true,
                },
            ]
        } else if record.category == "pre_restore" {
            vec![
                ContextMenuItem {
                    action: ContextMenuAction::Restore,
                    label: "还原此还原点",
                    enabled: !busy && self.can_restore(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::EditNote,
                    label: "编辑备注",
                    enabled: !busy && self.can_edit_note(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::InspectJournal,
                    label: "查看角色详情",
                    enabled: !busy && !exporting,
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::Delete,
                    label: "移入回收站",
                    enabled: !busy && self.can_delete(snapshot_id),
                    danger: true,
                    separator_before: true,
                },
            ]
        } else {
            vec![
                ContextMenuItem {
                    action: ContextMenuAction::Restore,
                    label: "还原此存档",
                    enabled: !busy && self.can_restore(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::ToggleStar,
                    label: if record.starred { "取消收藏" } else { "收藏" },
                    enabled: !busy && self.can_toggle_star(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::EditNote,
                    label: "编辑备注",
                    enabled: !busy && self.can_edit_note(snapshot_id),
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::InspectJournal,
                    label: "查看角色详情",
                    enabled: !busy && !exporting,
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::Export,
                    label: "导出副本",
                    enabled: !busy && !exporting,
                    danger: false,
                    separator_before: false,
                },
                ContextMenuItem {
                    action: ContextMenuAction::Delete,
                    label: "移入回收站",
                    enabled: !busy && self.can_delete(snapshot_id),
                    danger: true,
                    separator_before: true,
                },
            ]
        }
    }

    /// US-82: a dialog / inline editor / hotkey capture currently owns input, so
    /// a global action (F8/F9/Shift+F8, tray recent, F9 second press) must not
    /// replace it. The app still brings the window to the front for tray/F9.
    pub fn has_blocking_dialog_for_global_action(&self) -> bool {
        self.lightbox.is_some()
            || self.purge_confirm.is_some()
            || self.settings_modal.is_some()
            || self.profile_menu.open
            || self.close_confirm.is_some()
            || self.shortcut_help_open
            || self.hotkey_capture.is_some()
            || self.note_editing.is_some()
            || self.journal.is_some()
            || self.export_confirm.is_some()
            || self.export_busy.is_some()
            || self.export_selecting
            || !self.inspector.is_detail()
    }

    /// US-55: the journal modal is showing.
    pub fn is_journal_open(&self) -> bool {
        self.journal.is_some()
    }

    /// US-56: the overwrite-export confirmation is showing.
    pub fn is_export_confirm_open(&self) -> bool {
        self.export_confirm.is_some()
    }

    /// US-56: an export job (or the directory picker) is in flight.
    pub fn export_in_flight(&self) -> bool {
        self.export_busy.is_some() || self.export_selecting
    }

    /// US-58: ShellExecute is in flight.
    pub fn launch_in_progress(&self) -> bool {
        self.launch.launching
    }

    /// US-63: a hotkey-driven confirm must be ignored while a dialog/editor/
    /// capture is active or a write is in flight. (The F9 timer itself is owned
    /// by the app; this is only the gate before pressing it.)
    pub fn f9_confirm_blocked(&self) -> bool {
        self.has_blocking_dialog_for_global_action() || !self.busy.is_idle()
    }

    /// US-63: latest visible target for F9 / tray-independent restores: the
    /// current active profile's newest row that is not deleted and not a
    /// `pre_restore` restore point, ordered by `created_at DESC, id DESC`.
    /// Derived from the raw `snapshots` list, so the current view/filter/search
    /// never affects it. `None` when there is no active profile / no target.
    pub fn latest_visible_restore_target(&self) -> Option<SnapshotRecord> {
        self.active_profile.as_ref()?;
        self.snapshots
            .iter()
            .filter(|s| !s.deleted && s.category != "pre_restore")
            .max_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            })
            .cloned()
    }

    /// The four persisted hotkey bindings in canonical order (save, star-save,
    /// restore, toggle-window) — used by the shortcut-help dialog and tray.
    pub fn hotkey_bindings(&self) -> [String; 4] {
        hotkey_values(&self.settings)
    }

    /// Lines shown by the shortcut-help dialog / tests: current four bindings,
    /// F9 double-press (3 s) and the `?` availability rule.
    pub fn shortcut_help_lines(&self) -> Vec<String> {
        let k = self.hotkey_bindings();
        vec![
            format!("保存当前存档：{}", k[0]),
            format!("保存并收藏：{}", k[1]),
            format!("还原（3 秒内按两次）：{}", k[2]),
            format!("显示/隐藏窗口：{}", k[3]),
            format!(
                "F9 双击还原：3 秒内连按两次 {}；第一击只提示，第二击打开确认页（不直接写盘），超时/取消/切换档案/操作完成即重置。",
                k[2]
            ),
            format!("快捷键帮助：在主窗口非输入、非模态时按 ?（输入框、备注编辑、热键捕获或对话框打开时不触发）。"),
        ]
    }

    /// Inputs for `desktop::build_tray_view`: the active profile (if any) and
    /// every raw snapshot row of the active profile. `build_tray_view` itself
    /// filters to visible rows of the active profile, sorts newest-first and
    /// takes at most 3 (US-62).
    pub fn tray_view_inputs(&self) -> (Option<TrayActiveProfile>, Vec<TraySnapshot>) {
        let active = self.active_profile.as_ref().map(|p| {
            TrayActiveProfile::new(
                (p.steam_id.clone(), p.filename.clone()),
                p.display_name.clone(),
                p.on_disk,
            )
        });
        let rows = self
            .snapshots
            .iter()
            .map(|s| TraySnapshot {
                id: s.id,
                title: s.title.clone(),
                note: s.note.clone(),
                created_at: s.created_at,
                starred: s.starred,
                profile_key: (s.steam_id.clone(), s.filename.clone()),
                deleted: s.deleted,
                category: s.category.clone(),
            })
            .collect();
        (active, rows)
    }

    /// US-62: recent 3 visible snapshots of the current profile as tray rows
    /// (`[★ ]HH:MM · 标题`; note wins over title; newest first). Empty with no
    /// profile or no visible snapshots. Never includes deleted rows or the
    /// active `pre_restore` restore point.
    pub fn tray_recent_items(&self) -> Vec<TrayRecentRow> {
        let (active, rows) = self.tray_view_inputs();
        let view = desktop::build_tray_view(active.as_ref(), &rows, desktop::TRAY_RECENT_LIMIT);
        view.recent
            .into_iter()
            .map(|r| TrayRecentRow {
                snapshot_id: r.snapshot_id,
                profile_key: r.profile_key,
                label: r.label,
                enabled: r.enabled,
            })
            .collect()
    }

    /// Resolve the close dialog's current choice against `remember` using the
    /// core policy. `None` when the close dialog is not open. The caller is
    /// responsible for persisting `persist_behavior` (no prune!) via
    /// `service.set_close_behavior_only`, then hiding/exiting/staying.
    pub fn close_choice_action(&self, choice: CloseChoice) -> Option<CloseAskResult> {
        let state = self.close_confirm.as_ref()?;
        Some(desktop::resolve_close_ask(choice, state.remember))
    }

    /// Whether the 3 s worker last saw `eldenring.exe` running.
    pub fn game_running(&self) -> bool {
        self.game_status.is_running()
    }

    /// Sidebar readiness line (US-07). Only a ready on-disk active profile
    /// claims `已就绪 · 游戏未运行/游戏运行中`; a vault-only profile keeps the
    /// B2 `仅存于备份` wording and no profile shows `未就绪` (never fakes
    /// readiness).
    pub fn profile_status_text(&self) -> &'static str {
        match self.active_profile.as_ref() {
            Some(p) if p.on_disk => {
                if self.game_status.is_running() {
                    "已就绪 · 游戏运行中"
                } else {
                    "已就绪 · 游戏未运行"
                }
            }
            Some(_) => "仅存于备份",
            None => "未就绪",
        }
    }

    /// Latest active (not deleted, not `pre_restore`) `auto`/`launch`/`exit`
    /// snapshot time for the active profile. `None` when there is none.
    pub fn last_auto_at(&self) -> Option<i64> {
        self.view_inputs
            .active
            .iter()
            .filter(|s| matches!(s.category.as_str(), "auto" | "launch" | "exit") && !s.deleted)
            .map(|s| (s.created_at, s.id))
            .max()
            .map(|(t, _)| t)
    }

    /// US-07 automatic-backup status model.
    pub fn auto_status(&self) -> AutoBackupStatus {
        if !self.settings.auto_backup_enabled {
            return AutoBackupStatus::Disabled;
        }
        if self.auto.retrying && self.active_profile.is_some() {
            return AutoBackupStatus::Retrying;
        }
        match self.last_auto_at() {
            Some(secs) => AutoBackupStatus::EnabledLast(secs),
            None => AutoBackupStatus::EnabledNoAuto,
        }
    }

    /// Exact US-07 status-line text.
    pub fn auto_status_text(&self) -> String {
        self.auto_status().text()
    }

    /// Full sidebar view model (status text + last time + retry/game flags).
    pub fn auto_backup_view(&self) -> AutoBackupView {
        let status = self.auto_status();
        AutoBackupView {
            enabled: self.settings.auto_backup_enabled,
            status,
            text: status.text(),
            last_auto: self.last_auto_at(),
            retrying: status.is_retrying(),
            game_running: self.game_status.is_running(),
            has_profile: self.active_profile.is_some(),
            has_auto_attempt_in_flight: self.auto.attempt_in_flight,
        }
    }

    /// Reason the read-only switch is unavailable, or `None` when it may run.
    /// `原文件丢失，重建后可设置` is the exact vault-only explanation (US-54).
    pub fn readonly_blocked_reason(&self) -> Option<&'static str> {
        let Some(profile) = self.active_profile.as_ref() else {
            return Some("尚未选择档案");
        };
        if !profile.on_disk {
            return Some("原文件丢失，重建后可设置");
        }
        if self.profile_menu.readonly_busy {
            return Some("正在设置只读，请稍候");
        }
        if !self.busy.is_idle() {
            return Some(self.busy.label());
        }
        None
    }

    /// Whether the profile menu's read-only toggle should be actionable.
    pub fn can_toggle_readonly(&self) -> bool {
        self.readonly_blocked_reason().is_none()
    }
}


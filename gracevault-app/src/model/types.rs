//! Core UI state enums, modal states, inspector pages, settings models, and desktop helpers.

use super::{
    format_hhmm, AppSettings, ErrorKind, ProfileKey, RestoreConfirm, RestoreDelta, RestorePreview,
    SaveProfile, ServiceError, SettingsApplyOutcome, SettingsPreview, TypeFilter,
    VaultStorageStats, ViewKind, ViewState,
};
use gracevault_core::desktop;

// ---------------------------------------------------------------------------
// Batch 3: game status, automatic-backup status, profile menu / read-only
// ---------------------------------------------------------------------------

/// Whether the game process (`eldenring.exe`) is currently running, as last
/// reported by the 3 s worker tick. Only "running / not running" is probed; the
/// title screen is never inspected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GameStatus {
    #[default]
    NotRunning,
    Running,
}

impl GameStatus {
    pub fn is_running(self) -> bool {
        matches!(self, GameStatus::Running)
    }

    pub fn from_running(running: bool) -> Self {
        if running {
            GameStatus::Running
        } else {
            GameStatus::NotRunning
        }
    }

    /// Suffix used by the sidebar readiness line (US-07).
    pub fn label(self) -> &'static str {
        if self.is_running() {
            "游戏运行中"
        } else {
            "游戏未运行"
        }
    }
}

/// Auto-backup status shown in the sidebar (`profile-auto`). The four display
/// strings are fixed by US-07; `last_auto` is kept alongside `Retrying` in
/// [`AutoBackupView`] so the last successful time is never lost while retrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoBackupStatus {
    Disabled,
    EnabledNoAuto,
    EnabledLast(i64),
    Retrying,
}

impl AutoBackupStatus {
    pub fn is_enabled(self) -> bool {
        !matches!(self, AutoBackupStatus::Disabled)
    }

    pub fn is_retrying(self) -> bool {
        matches!(self, AutoBackupStatus::Retrying)
    }

    /// Exact US-07 wording.
    pub fn text(self) -> String {
        match self {
            AutoBackupStatus::Disabled => "自动备份已关闭".to_string(),
            AutoBackupStatus::EnabledNoAuto => "自动备份已开启 · 尚无自动备份".to_string(),
            AutoBackupStatus::EnabledLast(secs) => {
                format!("自动备份已开启 · 上次 {}", format_hhmm(secs))
            }
            AutoBackupStatus::Retrying => "自动备份重试中".to_string(),
        }
    }
}

/// Everything the sidebar needs to render `profile-status` / `profile-auto`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoBackupView {
    pub enabled: bool,
    pub status: AutoBackupStatus,
    /// Exact status-line text (one of the four US-07 strings).
    pub text: String,
    /// Latest active `auto`/`launch`/`exit` snapshot time, if any (kept while retrying).
    pub last_auto: Option<i64>,
    pub retrying: bool,
    pub game_running: bool,
    pub has_profile: bool,
    pub has_auto_attempt_in_flight: bool,
}

/// UI-side state of the automatic-backup worker. The decision state machine
/// (`due` / retry clock, launch/exit/auto edge detection) lives in
/// `gracevault_core::auto_backup`; the model mirrors what the sidebar needs and
/// owns the toast-side single-failure dedupe used when the main window is
/// visible/focused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutoBackupUiState {
    /// The worker is inside the 30 s retry backoff for a still-valid trigger.
    pub retrying: bool,
    /// A failure for the current continuous streak has already been announced
    /// (in-app toast or hidden-window feedback). Reset on recovery / cancel.
    pub failure_notified: bool,
    /// An `auto_snapshot` call is currently running on the executor.
    pub attempt_in_flight: bool,
    /// `"launch" | "exit" | "auto"` while `attempt_in_flight`.
    pub inflight_kind: Option<String>,
}

/// Model-level state of the interactive profile card menu/panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileMenuState {
    pub open: bool,
    /// A read-only (练 Boss) command is in flight.
    pub readonly_busy: bool,
    /// Last read-only command failure, shown inline in the panel.
    pub readonly_error: Option<String>,
}

/// Async job for the immediate "只读练 Boss" command: run the service call on
/// the background executor and pass the result to `finish_toggle_readonly`.
#[derive(Clone, Debug)]
pub struct ReadonlyJob {
    pub token: u64,
    pub key: ProfileKey,
    /// Desired state (the opposite of the real attribute read when toggled).
    pub desired: bool,
}

/// Fixed failure title for the non-blocking automatic-backup toast / HUD.
pub const AUTO_BACKUP_FAILURE_TITLE: &str = "自动备份失败";

/// Text of the single non-blocking failure notification (toast / HUD subtitle).
pub fn auto_failure_message(cause: &str) -> String {
    format!("{cause}；将在 30 秒后重试，直到成功或游戏退出/关闭自动备份")
}

/// Empty-state body when a ready profile has no snapshots yet (US-01): tells
/// the player to press F8 and that automatic backup is on by default / whether
/// it is currently enabled.
pub fn empty_no_snapshots_body(auto_backup_enabled: bool) -> &'static str {
    if auto_backup_enabled {
        "按 F8 或点「保存当前存档」留下第一份备份。自动备份默认已开启，会在游戏启动与定时备份时自动生效。"
    } else {
        "按 F8 或点「保存当前存档」留下第一份备份。自动备份当前已关闭，可在设置中开启。"
    }
}

/// Profile identities compare by SteamID + filename (Windows filenames are
/// case-insensitive, matching the service's `same_profile_key`).
pub fn same_identity(profile: &SaveProfile, key: &ProfileKey) -> bool {
    profile.steam_id == key.steam_id && profile.filename.eq_ignore_ascii_case(&key.filename)
}


// ---------------------------------------------------------------------------
// Toast / banner / busy
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ToastTone {
    #[default]
    Info,
    Success,
    Error,
}

impl ToastTone {
    pub fn as_str(self) -> &'static str {
        match self {
            ToastTone::Info => "info",
            ToastTone::Success => "success",
            ToastTone::Error => "error",
        }
    }
}

/// The action a toast can carry. `UndoDelete` / `UndoSave` disappear with the
/// toast; `ViewSaved` navigates to the rescued snapshot in `全部存档`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToastAction {
    UndoDelete(i64),
    UndoSave(i64),
    ViewSaved(i64),
}

impl ToastAction {
    pub fn label(self) -> &'static str {
        match self {
            ToastAction::UndoDelete(_) | ToastAction::UndoSave(_) => "撤销",
            ToastAction::ViewSaved(_) => "查看",
        }
    }

    pub fn snapshot_id(self) -> i64 {
        match self {
            ToastAction::UndoDelete(id) | ToastAction::UndoSave(id) | ToastAction::ViewSaved(id) => {
                id
            }
        }
    }
}

/// Current toast. `duration_ms` is 2600 (no action) or 3600 (with action);
/// the app arms a timer for it and calls `dismiss_toast(token)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastState {
    pub token: u64,
    pub text: String,
    /// Optional secondary line (currently used by the F9 first-press hint for
    /// the target time/title). `None` for every ordinary toast.
    pub subtitle: Option<String>,
    pub action: Option<ToastAction>,
    pub duration_ms: u64,
    pub tone: ToastTone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BannerTone {
    Info,
    Success,
    Warning,
    Error,
}

impl BannerTone {
    pub fn as_str(self) -> &'static str {
        match self {
            BannerTone::Info => "info",
            BannerTone::Success => "success",
            BannerTone::Warning => "warning",
            BannerTone::Error => "error",
        }
    }
}

/// Persistent (non-timed) message shown above the content: startup warnings,
/// recovery notices, reload failure, restore/settings warnings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    pub tone: BannerTone,
    pub title: String,
    pub message: String,
}

/// Phase of the single allowed write operation. Read-only work (view changes,
/// preview, refresh, thumbnail reads) is never gated on this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Busy {
    #[default]
    Idle,
    Saving,
    Restoring,
    UndoingRestore,
    Deleting,
    Rescuing,
    Purging,
    CleaningExpired,
    ApplyingSettings,
    UndoingSave,
    UndoingDelete,
}

impl Busy {
    pub fn is_idle(self) -> bool {
        matches!(self, Busy::Idle)
    }

    pub fn is_restore(self) -> bool {
        matches!(self, Busy::Restoring | Busy::UndoingRestore)
    }

    /// Short label for the in-progress state (empty when idle).
    pub fn label(self) -> &'static str {
        match self {
            Busy::Idle => "",
            Busy::Saving => "正在保存…",
            Busy::Restoring => "正在还原…",
            Busy::UndoingRestore => "正在撤销还原…",
            Busy::Deleting => "正在删除…",
            Busy::Rescuing => "正在恢复…",
            Busy::Purging => "正在彻底删除…",
            Busy::CleaningExpired => "正在清理过期存档…",
            Busy::ApplyingSettings => "正在保存设置…",
            Busy::UndoingSave => "正在撤销保存…",
            Busy::UndoingDelete => "正在撤销删除…",
        }
    }
}

// ---------------------------------------------------------------------------
// Inspector states
// ---------------------------------------------------------------------------

/// `ConfirmState` — the restore confirmation page. `loading` / `preview_error`
/// belong to the preview request; `preview.current` / `preview.current_error`
/// hold the comparison and its degraded "current save unreadable" note;
/// `preview.is_rebuild` decides the rebuild variant.
#[derive(Clone, Debug)]
pub struct ConfirmState {
    pub target_id: i64,
    pub preview: Option<RestorePreview>,
    pub loading: bool,
    pub preview_error: Option<String>,
    pub confirm: Option<RestoreConfirm>,
    pub busy: bool,
}

impl ConfirmState {
    pub fn is_rebuild(&self) -> bool {
        self.preview.as_ref().map(|p| p.is_rebuild).unwrap_or(false)
    }

    pub fn target_is_restore_point(&self) -> bool {
        self.preview
            .as_ref()
            .map(|p| p.target_is_restore_point)
            .unwrap_or(false)
    }

    /// True when the confirm button may submit a restore job.
    pub fn can_confirm(&self) -> bool {
        !self.loading
            && !self.busy
            && self.preview_error.is_none()
            && self.preview.is_some()
            && self.confirm.is_some()
    }

    /// `current_error` of the preview (degraded comparison), if any.
    pub fn current_error(&self) -> Option<&str> {
        self.preview
            .as_ref()
            .and_then(|p| p.current_error.as_deref())
    }

    /// Structured progress difference (`target - current`) computed onto the
    /// preview, or `None` while loading, in rebuild mode, or when the live save
    /// could not be read.
    pub fn delta(&self) -> Option<&RestoreDelta> {
        self.preview.as_ref().and_then(|p| p.delta.as_ref())
    }

    /// True when restoring rolls back character level or playtime relative to
    /// the current live save.
    pub fn is_regression(&self) -> bool {
        self.delta().map(|d| d.is_regression).unwrap_or(false)
    }
}

/// `SuccessState` — the restore/rebuild/undo-restore success page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuccessState {
    pub target_id: i64,
    pub target_created_at: i64,
    pub target_category: String,
    pub target_title: String,
    pub rebuilt: bool,
    pub target_was_rp: bool,
    pub new_restore_point_id: Option<i64>,
    pub demoted_ids: Vec<i64>,
    /// For rebuild only: the existing active restore point that was preserved.
    pub existing_rp_id: Option<i64>,
    /// Restore-point id the `撤销还原` button is bound to. Only set for a
    /// non-rebuild success with a new restore point.
    pub bound_rp_id: Option<i64>,
    pub warnings: Vec<String>,
}

impl SuccessState {
    /// `查看还原点` target: the bound new RP, or (rebuild) the existing one.
    pub fn view_rp_id(&self) -> Option<i64> {
        self.bound_rp_id.or(self.existing_rp_id)
    }

    /// `撤销还原` is shown only when bound (never on rebuild).
    pub fn can_undo_restore(&self) -> bool {
        self.bound_rp_id.is_some()
    }

    pub fn is_rebuild(&self) -> bool {
        self.rebuilt
    }
}

/// `ErrorState` — a failed restore / undo-restore. `message` is the service
/// message verbatim (never rewritten to "未改动"); `target_written`,
/// `new_rp_id`, `demoted_ids` carry the real post-failure facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorState {
    pub kind: Option<ErrorKind>,
    pub message: String,
    pub target_written: Option<bool>,
    pub new_rp_id: Option<i64>,
    pub demoted_ids: Vec<i64>,
    /// A retry (`retry_restore` -> fresh preview + confirm) is meaningful and
    /// the target is still an active snapshot / active restore point.
    pub retryable: bool,
    /// The failed operation was `撤销还原` (bound restore-point undo).
    pub from_undo: bool,
    pub target_id: i64,
}

impl ErrorState {
    pub fn is_undo_stale(&self) -> bool {
        self.kind == Some(ErrorKind::UndoStale)
    }

    pub fn is_uncertain(&self) -> bool {
        self.kind == Some(ErrorKind::OutcomeUncertain)
    }

    /// `去回收站` is the suggested next step for a stale undo binding.
    pub fn suggests_recycle(&self) -> bool {
        self.is_undo_stale()
    }
}

/// The right-hand inspector / modal page state.
#[derive(Clone, Debug)]
pub enum Inspector {
    Detail,
    Confirm(ConfirmState),
    Success(SuccessState),
    Error(ErrorState),
}

impl Default for Inspector {
    fn default() -> Self {
        Inspector::Detail
    }
}

impl Inspector {
    pub fn is_detail(&self) -> bool {
        matches!(self, Inspector::Detail)
    }

    pub fn confirm(&self) -> Option<&ConfirmState> {
        match self {
            Inspector::Confirm(c) => Some(c),
            _ => None,
        }
    }

    pub fn success(&self) -> Option<&SuccessState> {
        match self {
            Inspector::Success(s) => Some(s),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&ErrorState> {
        match self {
            Inspector::Error(e) => Some(e),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Lightbox / purge confirm / settings modal / undo snapshots
// ---------------------------------------------------------------------------

/// Lightbox header data. The app loads the JPEG via
/// `model.service().thumbnail_bytes(snapshot_id)`; only snapshots with
/// `has_thumb` can open it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightboxState {
    pub snapshot_id: i64,
    pub title: String,
    pub meta: String,
}

/// Irreversible-delete confirmation modal (default focus must be on cancel).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurgeConfirm {
    pub id: i64,
    /// Display title (`note` if non-empty, else `title`).
    pub title: String,
    pub created_at: i64,
    pub deleted_at: i64,
    pub busy: bool,
}

/// Settings modal. Exposes automatic backup switch, interval (1–180 min),
/// max keep (1–500), close behaviour (ask/tray/exit), auto-start, the four
/// global hotkeys, and the game launch path (`game_launch_path`).
#[derive(Clone, Debug)]
pub struct SettingsModal {
    pub draft: AppSettings,
    pub initial_auto_backup: bool,
    pub initial_interval_minutes: u32,
    pub initial_max_keep: u32,
    /// B4: value of each v2 field when the modal was opened (dirty tracking +
    /// discard prompt). `close_behavior` is the raw persisted string.
    pub initial_close_behavior: String,
    pub initial_auto_start: bool,
    pub initial_hotkey_save: String,
    pub initial_hotkey_star_save: String,
    pub initial_hotkey_restore: String,
    pub initial_hotkey_toggle_window: String,
    /// B5: value of `game_launch_path` when the modal was opened.
    pub initial_game_launch_path: String,
    /// Per-profile launch path overrides when the modal was opened.
    pub initial_profile_launch_paths: std::collections::BTreeMap<String, String>,
    pub errors: Vec<String>,
    /// Latest prune preview for the draft (`service.preview_settings`).
    pub preview: Option<SettingsPreview>,
    /// Set when saving would hard-delete auto snapshots: the UI shows the
    /// "将永久删除 N 条旧自动存档" confirmation and calls
    /// `confirm_settings_prune()` / `cancel_settings_prune()`.
    pub confirm_prune: Option<SettingsPreview>,
    pub busy: bool,
    /// Unsaved settings change + close requested: the UI shows "放弃未保存的修改？"
    /// and calls `force_close_settings()` (confirm) or `cancel_discard_settings()`.
    pub confirm_discard: bool,
    /// B7: read-only vault storage usage breakdown loaded asynchronously when
    /// Settings opens or after a manual expired-recycle cleanup.
    pub storage_stats: Option<VaultStorageStats>,
    /// B7: true while a `service.storage_stats()` background query is in flight.
    pub storage_stats_loading: bool,
    /// B7: last error from `service.storage_stats()`, cleared on retry/reopen.
    pub storage_stats_error: Option<String>,
}

impl SettingsModal {
    /// Dirty = any editable field differs from the value when the modal was opened.
    pub fn is_dirty(&self) -> bool {
        self.draft.auto_backup_enabled != self.initial_auto_backup
            || self.draft.interval_minutes != self.initial_interval_minutes
            || self.draft.max_keep != self.initial_max_keep
            || self.draft.close_behavior != self.initial_close_behavior
            || self.draft.auto_start != self.initial_auto_start
            || self.draft.hotkey_save != self.initial_hotkey_save
            || self.draft.hotkey_star_save != self.initial_hotkey_star_save
            || self.draft.hotkey_restore != self.initial_hotkey_restore
            || self.draft.hotkey_toggle_window != self.initial_hotkey_toggle_window
            || self.draft.game_launch_path != self.initial_game_launch_path
            || self.draft.profile_launch_paths != self.initial_profile_launch_paths
    }

    /// Editable fields that differ from the opened values (for tests / labels).
    pub fn dirty_fields(&self) -> Vec<SettingsField> {
        let mut out = Vec::new();
        if self.draft.auto_backup_enabled != self.initial_auto_backup {
            out.push(SettingsField::AutoBackup);
        }
        if self.draft.interval_minutes != self.initial_interval_minutes {
            out.push(SettingsField::IntervalMinutes);
        }
        if self.draft.max_keep != self.initial_max_keep {
            out.push(SettingsField::MaxKeep);
        }
        if self.draft.close_behavior != self.initial_close_behavior {
            out.push(SettingsField::CloseBehavior);
        }
        if self.draft.auto_start != self.initial_auto_start {
            out.push(SettingsField::AutoStart);
        }
        if self.draft.hotkey_save != self.initial_hotkey_save {
            out.push(SettingsField::HotkeySave);
        }
        if self.draft.hotkey_star_save != self.initial_hotkey_star_save {
            out.push(SettingsField::HotkeyStarSave);
        }
        if self.draft.hotkey_restore != self.initial_hotkey_restore {
            out.push(SettingsField::HotkeyRestore);
        }
        if self.draft.hotkey_toggle_window != self.initial_hotkey_toggle_window {
            out.push(SettingsField::HotkeyToggleWindow);
        }
        if self.draft.game_launch_path != self.initial_game_launch_path
            || self.draft.profile_launch_paths != self.initial_profile_launch_paths
        {
            out.push(SettingsField::GameLaunchPath);
        }
        out
    }

    /// Hotkey value currently in the draft.
    pub fn hotkey_draft(&self, field: HotkeyField) -> &str {
        field.value(&self.draft)
    }

}

/// Editable v2 settings field (used for dirty tracking / explanations).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsField {
    AutoBackup,
    IntervalMinutes,
    MaxKeep,
    CloseBehavior,
    AutoStart,
    HotkeySave,
    HotkeyStarSave,
    HotkeyRestore,
    HotkeyToggleWindow,
    /// B5: game launch executable / script path (`game_launch_path`).
    GameLaunchPath,
}

impl SettingsField {
    /// Short human label for dirty tracking / diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            SettingsField::AutoBackup => "自动备份",
            SettingsField::IntervalMinutes => "自动备份间隔",
            SettingsField::MaxKeep => "最多保留",
            SettingsField::CloseBehavior => "关闭行为",
            SettingsField::AutoStart => "开机自启",
            SettingsField::HotkeySave => "保存当前存档热键",
            SettingsField::HotkeyStarSave => "保存并收藏热键",
            SettingsField::HotkeyRestore => "还原热键",
            SettingsField::HotkeyToggleWindow => "显示/隐藏窗口热键",
            SettingsField::GameLaunchPath => "游戏启动路径",
        }
    }
}

/// Result of `save_settings()` / `confirm_settings_prune()`.
#[derive(Clone, Debug)]
pub enum SettingsSaveOutcome {
    /// Settings were committed. `outcome.pruned` lists post-commit hard-deletes
    /// (failures there are warnings, never a rollback).
    Saved(SettingsApplyOutcome),
    /// Saving would hard-delete `total_prune` automatic snapshots. Nothing was
    /// saved; the modal now has `confirm_prune = Some(...)`; call
    /// `confirm_settings_prune()` to proceed or `cancel_settings_prune()`.
    NeedsPruneConfirm(SettingsPreview),
    /// Validation / apply failed; `modal.errors` holds the message and the
    /// modal stays open with the draft intact.
    Failed(ServiceError),
    /// No settings modal is open.
    NoModal,
}

impl SettingsSaveOutcome {
    pub fn is_saved(&self) -> bool {
        matches!(self, SettingsSaveOutcome::Saved(_))
    }

    pub fn needs_prune_confirm(&self) -> bool {
        matches!(self, SettingsSaveOutcome::NeedsPruneConfirm(_))
    }
}

// ---------------------------------------------------------------------------
// Batch 4: settings v2 hotkey fields, close confirmation, F9 / tray / help
// ---------------------------------------------------------------------------

/// Canonical `close_behavior` values (stored as-is in `AppSettings`) with the
/// Chinese label shown by the settings segmented control.
pub const CLOSE_BEHAVIOR_CHOICES: [(&str, &str); 3] = [
    ("ask", "每次询问"),
    ("tray", "最小化到托盘"),
    ("exit", "直接退出"),
];

/// Chinese label for a persisted `close_behavior` string (never panics; an
/// unknown value reads `无效的关闭行为` so a corrupt draft is visible).
pub fn close_behavior_label(value: &str) -> &'static str {
    desktop::CloseBehavior::parse(value)
        .map(|b| b.label())
        .unwrap_or("无效的关闭行为")
}

/// The four editable global hotkeys in canonical order (save, star-save,
/// restore, toggle-window). Mirrors `AppSettings` hotkey fields and
/// `desktop::HotkeyAction::{Save, StarSave, Restore, ToggleWindow}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyField {
    Save,
    StarSave,
    Restore,
    ToggleWindow,
}

impl HotkeyField {
    /// Canonical order used by the settings modal and the shortcut help.
    pub const ALL: [HotkeyField; 4] = [
        HotkeyField::Save,
        HotkeyField::StarSave,
        HotkeyField::Restore,
        HotkeyField::ToggleWindow,
    ];

    /// 0..=3 position in canonical order.
    pub fn index(self) -> usize {
        match self {
            HotkeyField::Save => 0,
            HotkeyField::StarSave => 1,
            HotkeyField::Restore => 2,
            HotkeyField::ToggleWindow => 3,
        }
    }

    /// Inverse of [`HotkeyField::index`].
    pub fn from_index(index: usize) -> Option<HotkeyField> {
        Self::ALL.get(index).copied()
    }

    /// Chinese field label (`保存当前存档` / `保存并收藏` / `还原` /
    /// `显示/隐藏窗口`).
    pub fn label(self) -> &'static str {
        match self {
            HotkeyField::Save => "保存当前存档",
            HotkeyField::StarSave => "保存并收藏",
            HotkeyField::Restore => "还原",
            HotkeyField::ToggleWindow => "显示/隐藏窗口",
        }
    }

    /// Matching core action (for hotkey manager / help).
    pub fn action(self) -> desktop::HotkeyAction {
        match self {
            HotkeyField::Save => desktop::HotkeyAction::Save,
            HotkeyField::StarSave => desktop::HotkeyAction::StarSave,
            HotkeyField::Restore => desktop::HotkeyAction::Restore,
            HotkeyField::ToggleWindow => desktop::HotkeyAction::ToggleWindow,
        }
    }

    /// Read the field from settings / a draft.
    pub fn value(self, settings: &AppSettings) -> &str {
        match self {
            HotkeyField::Save => settings.hotkey_save.as_str(),
            HotkeyField::StarSave => settings.hotkey_star_save.as_str(),
            HotkeyField::Restore => settings.hotkey_restore.as_str(),
            HotkeyField::ToggleWindow => settings.hotkey_toggle_window.as_str(),
        }
    }

    /// Write the raw field value into settings / a draft.
    pub fn set_value(self, settings: &mut AppSettings, value: impl Into<String>) {
        let value = value.into();
        match self {
            HotkeyField::Save => settings.hotkey_save = value,
            HotkeyField::StarSave => settings.hotkey_star_save = value,
            HotkeyField::Restore => settings.hotkey_restore = value,
            HotkeyField::ToggleWindow => settings.hotkey_toggle_window = value,
        }
    }

}

/// Return the four persisted hotkeys in canonical order (`save`, `star_save`,
/// `restore`, `toggle_window`).
pub fn hotkey_values(settings: &AppSettings) -> [String; 4] {
    [
        settings.hotkey_save.clone(),
        settings.hotkey_star_save.clone(),
        settings.hotkey_restore.clone(),
        settings.hotkey_toggle_window.clone(),
    ]
}

/// Return the four default hotkey strings (F8 / Shift+F8 / F9 / Alt+E) in
/// canonical order.
pub fn default_hotkey_values() -> [String; 4] {
    desktop::default_bindings().map(|b| b.to_string())
}

/// Validate the four hotkey strings of a settings draft through the core
/// policy (parse errors, reserved keys and duplicates after normalization).
pub fn validate_hotkey_values(settings: &AppSettings) -> Vec<String> {
    desktop::validate_hotkeys(
        &settings.hotkey_save,
        &settings.hotkey_star_save,
        &settings.hotkey_restore,
        &settings.hotkey_toggle_window,
    )
}

/// True when every field editable in the settings v2 draft is equal. Used to
/// clear stale save errors / the discard prompt when an edit actually changes
/// (or reverts) a draft value.
pub fn settings_editable_equal(a: &AppSettings, b: &AppSettings) -> bool {
    a.auto_backup_enabled == b.auto_backup_enabled
        && a.interval_minutes == b.interval_minutes
        && a.max_keep == b.max_keep
        && a.close_behavior == b.close_behavior
        && a.auto_start == b.auto_start
        && a.hotkey_save == b.hotkey_save
        && a.hotkey_star_save == b.hotkey_star_save
        && a.hotkey_restore == b.hotkey_restore
        && a.hotkey_toggle_window == b.hotkey_toggle_window
        && a.game_launch_path == b.game_launch_path
}

/// Normalize a game launch path typed / picked by the user: trim surrounding
/// whitespace and one pair of matching surrounding quotes (`"…"` / `'…'`); an
/// empty string is allowed (means "auto-detect"). Pure and cheap so the
/// settings UI and tests share the exact same rule.
pub fn normalize_game_launch_path(raw: &str) -> String {
    let mut s = raw.trim();
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            s = s[1..s.len() - 1].trim();
        }
    }
    s.to_string()
}

/// `close_confirm` state: the US-59 close dialog plus the `以后都这样` toggle.
/// The model only owns this UI state; the actual persistence/hide/exit is done
/// by the app through `close_choice_action()` + `resolve_close_ask`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CloseConfirmState {
    /// `以后都这样（可在设置改回）` checkbox. Never persisted by the model.
    pub remember: bool,
}

/// One row of the tray's "recent 3" list, flattened for headless tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayRecentRow {
    pub snapshot_id: i64,
    /// `(steam_id, filename)`.
    pub profile_key: (String, String),
    /// `[★ ]HH:MM · 标题` (title prefers a non-empty note).
    pub label: String,
    pub enabled: bool,
}

/// Snapshot of the reducer's view state used to restore the pre-operation view
/// after `撤销保存` / `撤销删除`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiViewSnapshot {
    pub kind: ViewKind,
    pub filter: TypeFilter,
    pub query: String,
    pub page: usize,
    pub selected_id: Option<i64>,
}

impl UiViewSnapshot {
    pub fn from_view(view: &ViewState) -> Self {
        Self {
            kind: view.kind,
            filter: view.filter,
            query: view.query.clone(),
            page: view.page,
            selected_id: view.selected_id,
        }
    }

    pub fn to_view(&self) -> ViewState {
        ViewState {
            kind: self.kind,
            filter: self.filter,
            query: self.query.clone(),
            page: self.page,
            selected_id: self.selected_id,
        }
    }
}

/// Undo record for a successful manual save (valid while the toast is live).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoView {
    pub id: i64,
    pub prev: UiViewSnapshot,
    pub starred: bool,
}

/// Undo record for a delete (valid while the toast is live).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoDelete {
    pub id: i64,
    pub prev: UiViewSnapshot,
    /// True when the deleted row was the active restore point.
    pub was_rp: bool,
}


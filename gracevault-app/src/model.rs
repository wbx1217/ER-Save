//! Headless UI controller for the Batch 2 GPUI shell.
//!
//! **No GPUI dependency.** This module owns the single source of truth for the
//! window (`AppModel::state`), drives `gracevault_core::service::AppService`
//! and the pure `gracevault_core::view_model` reducer, and exposes small,
//! synchronous state-machine methods that a GPUI view can call directly from
//! the foreground thread. Slow writes are split into `begin_*` / `finish_*`
//! pairs: `begin_*` returns a `Send` job with cloned data (never borrows the
//! model); the app runs the corresponding `AppService` call on a background
//! executor and hands the result back to `finish_*` on the main thread.
//!
//! # How the shell drives jobs
//!
//! ```text
//! SaveJob     -> service.save_current(&job.key, job.starred)
//!                -> model.finish_save(job, result)
//! PreviewJob  -> service.preview_restore(&job.key, job.target_id)
//!                -> model.finish_restore_preview(job, result)
//! RestoreJob  -> match job.mode:
//!                  Restore => service.restore(&job.key, job.target_id, job.confirm.as_ref())
//!                  Undo { bound_rp_id } => service.undo_restore(&job.key, bound_rp_id, job.confirm.as_ref())
//!                -> model.finish_restore(job, result)
//!                -> if RestoreFinish::Repreview(pj) => run the preview job as above
//! PurgeJob    -> service.purge_snapshot(job.snapshot_id)
//!                -> model.finish_purge(job, result)
//! ```
//!
//! Everything else (star / note / delete / undo delete / rescue / undo save /
//! settings v0) is synchronous: SQLite writes are short and the controller
//! keeps the exact `ServiceError` message for the UI.
//!
//! # State at a glance (`AppState`)
//!
//! * `view` / `output` / `view_inputs` / `snapshots` — reducer state + rendered
//!   output + raw rows for the active profile (`snapshots` = active rows +
//!   active restore point + deleted rows).
//! * `profiles` / `active_profile` / `settings` / `migration_notice` /
//!   `startup_warnings` / `runtime_warnings` / `banner` / `last_error`.
//! * `inspector: Inspector` — `Detail` | `Confirm(ConfirmState)` |
//!   `Success(SuccessState)` | `Error(ErrorState)`.
//! * `note_editing` / `note_error` — inline note editor.
//! * `lightbox: Option<LightboxState>` — the app reads the JPEG bytes with
//!   `model.service().thumbnail_bytes(id)`.
//! * `settings_modal: Option<SettingsModal>` — v0 draft (only `sound_enabled`
//!   is editable; every other field is carried through unchanged).
//! * `purge_confirm: Option<PurgeConfirm>` — irreversible-delete modal.
//! * `toast: Option<ToastState>` — the app arms a timer for `duration_ms`
//!   (2600 normal / 3600 with an action) and calls `dismiss_toast(token)`;
//!   `toast_action()` / `perform_toast_action(action)` handle `撤销` / `查看`.
//! * `undo_save: Option<UndoView>` / `undo_delete: Option<UndoDelete>` — live
//!   only while the matching toast action is available.
//! * `busy: Busy` — at most one write operation at a time.
//! * `revision` — bumped on every mutation (cheap change detector for tests or
//!   a renderer that does not call `cx.notify()` itself).
//!
//! # Failure / undo facts the model keeps
//!
//! * Restore success keeps `target_*`, `rebuilt`, `target_was_rp`,
//!   `new_restore_point_id`, `demoted_ids`, `existing_rp_id`, `bound_rp_id`
//!   (undo-restore is bound to `bound_rp_id` only; rebuild never binds).
//! * Restore failure keeps `kind`, the service `message` verbatim,
//!   `target_written`, `new_rp_id`, `demoted_ids`, `from_undo`, `target_id`
//!   and a state-derived `retryable` flag. `OutcomeUncertain` reloads data and
//!   never auto-retries. `NeedsReconfirm` automatically re-runs the preview
//!   and returns `RestoreFinish::Repreview(job)`. `UndoStale` becomes an
//!   `Error` with `kind = UndoStale` (no fallback to the current pin); call
//!   `set_view(ViewKind::Recycle)` / `go_to_recycle()` to show the recycle bin.
//! * Every toast replacement / dismissal clears the matching undo state, so
//!   `undo_save` / `undo_delete` are `Some` only while their action is live.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Local, TimeZone};
use gracevault_core::desktop;
use gracevault_core::view_model::{self, ViewAction};

pub use gracevault_core::clock::Clock;
pub use gracevault_core::desktop::{
    close_choice_label, close_confirm_body, close_confirm_title, close_remember_label,
    CloseAskChoice as CloseChoice, CloseAskResult, CloseBehavior, CloseDecision, HotkeyAction,
    HotkeyBinding, TrayActiveProfile, TrayRecentItem, TraySnapshot, TrayView,
};
pub use gracevault_core::elden::SaveProfile;
pub use gracevault_core::service::{
    AppService, CurrentSavePreview, DeleteOutcome, ErrorKind, ExportOutcome, ProfileKey,
    PruneSummary, PurgeOutcome, RescueOutcome, RestoreConfirm, RestoreDelta, RestoreOutcome,
    RestorePreview, SaveLocation, SaveOutcome, ServiceConfig, ServiceError, ServiceEvent,
    SettingsApplyOutcome, SettingsPreview, SnapshotData, SnapshotDetails, UndoDeleteOutcome,
    UndoOutcome, VaultStorageStats,
};
pub use gracevault_core::storage::{AppSettings, SnapshotRecord};
pub use gracevault_core::view_model::{
    EmptyReason, ItemSection, TypeFilter, ViewInputs, ViewItem, ViewKind, ViewOutput, ViewSnapshot,
    ViewState,
};

/// Maximum note length in Unicode scalar values (matches the service/storage
/// contract: `chars().count() <= 40` after trimming).
pub const NOTE_MAX_CHARS: usize = 40;
/// Normal toast lifetime in milliseconds (spec: about 2.6 s).
pub const TOAST_DURATION_MS: u64 = 2600;
/// Toast lifetime when it carries an action (`撤销` / `查看`), in ms (3.6 s).
pub const TOAST_ACTION_DURATION_MS: u64 = 3600;
/// Banner title used for a failed snapshot-list reload (so a later successful
/// reload can clear only that banner).
const RELOAD_ERROR_TITLE: &str = "无法读取快照列表";

// ---------------------------------------------------------------------------
// Small display helpers
// ---------------------------------------------------------------------------

/// Display title of a record: non-empty trimmed `note` wins, otherwise `title`.
pub fn display_title(record: &SnapshotRecord) -> &str {
    let note = record.note.trim();
    if note.is_empty() {
        record.title.as_str()
    } else {
        note
    }
}

/// Human label of a snapshot category.
pub fn category_label(category: &str) -> &'static str {
    match category {
        "manual" => "手动保存",
        "auto" => "定时备份",
        "launch" => "进游戏时自动备份",
        "exit" => "退游戏时自动备份",
        "pre_restore" => "还原点",
        _ => "快照",
    }
}

/// Local `YYYY-MM-DD HH:MM` for a UTC-seconds timestamp (empty when invalid).
pub fn format_timestamp(secs: i64) -> String {
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

/// Local `HH:MM` for a UTC-seconds timestamp (`--:--` when invalid). Used by
/// the automatic-backup status line (`上次 HH:MM`, US-07).
pub fn format_hhmm(secs: i64) -> String {
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%H:%M").to_string(),
        None => "--:--".to_string(),
    }
}

/// `H:MM:SS` playtime (hours are not wrapped at 24).
pub fn format_playtime(secs: u32) -> String {
    format!(
        "{}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Signed integer delta formatted with an explicit leading `+` / `-` sign
/// (`0` carries no sign). Handles `i64::MIN` without overflow.
pub fn format_signed_i64(n: i64) -> String {
    if n > 0 {
        format!("+{n}")
    } else if n < 0 {
        format!("-{}", n.unsigned_abs())
    } else {
        "0".to_string()
    }
}

/// Signed playtime delta formatted in idiomatic Chinese for the restore
/// confirmation page (`+1 小时 30 分`, `-2 分钟`, `+45 秒`, `0 秒`).
/// When the magnitude is at least one hour, sub-minute seconds are truncated
/// to match the rest of the inspector UI.
pub fn format_signed_playtime(delta_secs: i64) -> String {
    if delta_secs == 0 {
        return "0 秒".to_string();
    }
    let sign = if delta_secs > 0 { "+" } else { "-" };
    let abs = delta_secs.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let seconds = abs % 60;
    if hours > 0 && minutes > 0 {
        format!("{sign}{hours} 小时 {minutes} 分")
    } else if hours > 0 {
        format!("{sign}{hours} 小时")
    } else if minutes > 0 && seconds > 0 {
        format!("{sign}{minutes} 分 {seconds} 秒")
    } else if minutes > 0 {
        format!("{sign}{minutes} 分钟")
    } else {
        format!("{sign}{seconds} 秒")
    }
}

/// One-line meta used by the lightbox header: time · category · character/level
/// · playtime · location (only the parts that exist).
pub fn snapshot_meta(record: &SnapshotRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    let time = format_timestamp(record.created_at);
    if !time.is_empty() {
        parts.push(time);
    }
    parts.push(category_label(&record.category).to_string());
    let mut who = String::new();
    if let Some(name) = record
        .char_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        who.push_str(name);
    }
    if let Some(level) = record.char_level {
        if !who.is_empty() {
            who.push(' ');
        }
        who.push_str(&format!("Lv.{level}"));
    }
    if !who.is_empty() {
        parts.push(who);
    }
    if let Some(secs) = record.playtime_secs {
        parts.push(format_playtime(secs));
    }
    if let Some(loc) = record
        .location_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(loc.to_string());
    }
    parts.join(" · ")
}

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
// View-model mapping
// ---------------------------------------------------------------------------

/// `SnapshotRecord` -> reducer input (all 20 fields).
pub fn to_view_snapshot(record: &SnapshotRecord) -> ViewSnapshot {
    ViewSnapshot {
        id: record.id,
        seq_num: record.seq_num,
        steam_id: record.steam_id.clone(),
        filename: record.filename.clone(),
        title: record.title.clone(),
        note: record.note.clone(),
        category: record.category.clone(),
        starred: record.starred,
        created_at: record.created_at,
        raw_size: record.raw_size,
        stored_size: record.stored_size,
        raw_hash: record.raw_hash.clone(),
        char_name: record.char_name.clone(),
        char_level: record.char_level,
        playtime_secs: record.playtime_secs,
        location_name: record.location_name.clone(),
        location_aliases: record.location_aliases.clone(),
        has_thumb: record.has_thumb,
        deleted: record.deleted,
        deleted_at: record.deleted_at,
    }
}

/// `SnapshotData` -> reducer inputs (active + restore point + deleted).
pub fn view_inputs_from_data(data: &SnapshotData) -> ViewInputs {
    ViewInputs {
        active: data.active.iter().map(to_view_snapshot).collect(),
        restore_point: data.restore_point.as_ref().map(to_view_snapshot),
        deleted: data.deleted.iter().map(to_view_snapshot).collect(),
    }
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
/// toast; `ViewSaved` navigates to the rescued snapshot in `全部快照`.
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

/// Settings modal. B4 exposes the v2 draft: automatic backup switch, interval
/// (1–180 min), max keep (1–500), sound, close behaviour (ask/tray/exit),
/// auto-start and the four global hotkeys. B5 adds the game launch path
/// (`game_launch_path`) to the same draft / dirty tracking / atomic save.
#[derive(Clone, Debug)]
pub struct SettingsModal {
    pub draft: AppSettings,
    pub initial_sound: bool,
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
    pub errors: Vec<String>,
    /// Latest prune preview for the draft (`service.preview_settings`).
    pub preview: Option<SettingsPreview>,
    /// Set when saving would hard-delete auto snapshots: the UI shows the
    /// "将永久删除 N 条旧自动快照" confirmation and calls
    /// `confirm_settings_prune()` / `cancel_settings_prune()`.
    pub confirm_prune: Option<SettingsPreview>,
    pub busy: bool,
    /// Unsaved sound change + close requested: the UI shows "放弃未保存的修改？"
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
    /// Dirty = any of the eleven editable fields (ten v2 fields + B5 game
    /// launch path) differs from the value when the modal was opened.
    pub fn is_dirty(&self) -> bool {
        self.draft.sound_enabled != self.initial_sound
            || self.draft.auto_backup_enabled != self.initial_auto_backup
            || self.draft.interval_minutes != self.initial_interval_minutes
            || self.draft.max_keep != self.initial_max_keep
            || self.draft.close_behavior != self.initial_close_behavior
            || self.draft.auto_start != self.initial_auto_start
            || self.draft.hotkey_save != self.initial_hotkey_save
            || self.draft.hotkey_star_save != self.initial_hotkey_star_save
            || self.draft.hotkey_restore != self.initial_hotkey_restore
            || self.draft.hotkey_toggle_window != self.initial_hotkey_toggle_window
            || self.draft.game_launch_path != self.initial_game_launch_path
    }

    /// Editable fields that differ from the opened values (for tests / labels).
    /// Order is stable: the four B3 fields, then close behaviour, auto-start
    /// and the four hotkeys (save, star-save, restore, toggle-window), then the
    /// B5 game launch path.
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
        if self.draft.sound_enabled != self.initial_sound {
            out.push(SettingsField::Sound);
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
        if self.draft.game_launch_path != self.initial_game_launch_path {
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
    Sound,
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
            SettingsField::Sound => "提示音",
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
    a.sound_enabled == b.sound_enabled
        && a.auto_backup_enabled == b.auto_backup_enabled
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

// ---------------------------------------------------------------------------
// Async jobs (Send, cloned data only — never borrow the model)
// ---------------------------------------------------------------------------

/// `begin_save` -> run `service.save_current(&job.key, job.starred)` ->
/// `finish_save(job, result)`.
#[derive(Clone, Debug)]
pub struct SaveJob {
    pub token: u64,
    pub key: ProfileKey,
    pub starred: bool,
    /// View state before the save; restored by `撤销保存`.
    pub prev: UiViewSnapshot,
}

/// `begin_restore_preview` / `retry_preview` -> run
/// `service.preview_restore(&job.key, job.target_id)` ->
/// `finish_restore_preview(job, result)`.
#[derive(Clone, Debug)]
pub struct PreviewJob {
    pub token: u64,
    pub key: ProfileKey,
    pub target_id: i64,
    pub target_is_restore_point: bool,
}

/// Which service call a `RestoreJob` maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreMode {
    /// `service.restore(&key, target_id, confirm)`
    Restore,
    /// `service.undo_restore(&key, bound_rp_id, confirm)`
    Undo { bound_rp_id: i64 },
}

/// `begin_restore_confirm` / `begin_undo_restore` -> run the matching service
/// call -> `finish_restore(job, result)`.
#[derive(Clone, Debug)]
pub struct RestoreJob {
    pub token: u64,
    pub key: ProfileKey,
    pub target_id: i64,
    pub confirm: Option<RestoreConfirm>,
    pub mode: RestoreMode,
    pub from_undo: bool,
    pub target_was_rp: bool,
    /// Target record as known when the job started (diagnostics / fallback).
    pub target_record: Option<SnapshotRecord>,
}

impl RestoreJob {
    pub fn is_undo(&self) -> bool {
        matches!(self.mode, RestoreMode::Undo { .. })
    }

    pub fn bound_rp_id(&self) -> Option<i64> {
        match self.mode {
            RestoreMode::Undo { bound_rp_id } => Some(bound_rp_id),
            RestoreMode::Restore => None,
        }
    }
}

/// What `finish_restore` did; the app must run the preview job on `Repreview`.
#[derive(Clone, Debug)]
pub enum RestoreFinish {
    Success,
    Error,
    /// `NeedsReconfirm`: the confirm page is back in `loading` state; run this
    /// preview job and call `finish_restore_preview` with its result.
    Repreview(PreviewJob),
    /// Stale/unknown job token: nothing changed.
    Ignored,
}

/// `confirm_purge` -> run `service.purge_snapshot(job.snapshot_id)` ->
/// `finish_purge(job, result)`.
#[derive(Clone, Debug)]
pub struct PurgeJob {
    pub token: u64,
    pub key: ProfileKey,
    pub snapshot_id: i64,
    /// Dataset before the purge, for `ViewState::after_removal`.
    pub before_inputs: ViewInputs,
}

// ---------------------------------------------------------------------------
// Batch 5: journal (US-55), export (US-56), open location (US-57), launch (US-58)
// ---------------------------------------------------------------------------

/// `open_journal` -> run `service.inspect_snapshot(job.snapshot_id)` on the
/// background executor -> `finish_journal(job, result)` on the main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalJob {
    pub token: u64,
    pub snapshot_id: i64,
}

/// US-55 journal modal state. `details` is filled by `finish_journal`; while
/// `loading` is true the dialog shows the parsing status. Characters in
/// `details` are ordered by playtime descending (ties: smaller slot first), so
/// `selected_character` indexes the rail directly and defaults to 0 (longest).
#[derive(Clone, Debug)]
pub struct JournalModal {
    /// Generation token; a stale `finish_journal` (closed/reopened modal) is ignored.
    pub token: u64,
    pub snapshot_id: i64,
    pub filename: String,
    pub snapshot_title: String,
    pub snapshot_created_at: i64,
    pub loading: bool,
    pub details: Option<SnapshotDetails>,
    pub selected_character: usize,
    pub error: Option<String>,
}

/// What `finish_journal` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalFinish {
    /// Details loaded with at least one character.
    Loaded,
    /// Details loaded but the save has no parseable character slots.
    Empty,
    /// `inspect_snapshot` failed; `JournalModal::error` holds the message.
    Failed,
    /// Stale/unknown job or the modal was closed: nothing changed.
    Ignored,
}

/// Snapshot identity captured when the export directory dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPick {
    pub snapshot_id: i64,
    pub filename: String,
    pub raw_hash: String,
}

/// US-56 "同名文件已存在，要覆盖导出副本吗？" confirmation modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportConfirmModal {
    pub snapshot_id: i64,
    pub filename: String,
    pub raw_hash: String,
    /// Directory chosen by the user (never inside `save_root`: core rejects).
    pub dest: PathBuf,
    /// Final target path (`dest/filename`) that already exists.
    pub path: PathBuf,
}

/// In-flight export background job. Export never takes the `busy` write lock
/// and never mutates the vault; it only reads snapshot bytes and writes the
/// copy under `dest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportJob {
    pub token: u64,
    pub snapshot_id: i64,
    pub filename: String,
    pub raw_hash: String,
    pub dest: PathBuf,
    pub target_path: PathBuf,
    pub overwrite: bool,
}

/// Result of `begin_export_target`: either the target exists and the UI must
/// confirm overwrite, or the background job is armed, or the request was
/// rejected (busy / snapshot gone; the model already pushed feedback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportStart {
    NeedsConfirm,
    Started(ExportJob),
    Unavailable,
}

/// What `finish_export` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportFinish {
    Success {
        path: PathBuf,
        filename: String,
        overwritten: bool,
    },
    Failed(String),
    Ignored,
}

/// Last successful export of this session (for diagnostics / tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedFile {
    pub path: PathBuf,
    pub filename: String,
    pub overwritten: bool,
}

/// US-58 launch state. `launching` guards double clicks while ShellExecute is
/// in flight; `error` keeps the last launch failure for the UI / tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchState {
    pub launching: bool,
    pub error: Option<String>,
}

/// Validated launch plan returned by `begin_game_launch*`; the app runs
/// `b5_platform::launch_game(&plan.target)` on the executor and reports back
/// through `finish_game_launch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameLaunchPlan {
    pub token: u64,
    pub configured_path: String,
    pub target: String,
    /// True when the active profile has read-only (练 Boss) enabled.
    pub readonly: bool,
}

/// What `finish_game_launch` did; `Launched` tells the app to hide the main
/// window (and, when `readonly`, to show the read-only notice first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GameLaunchFinish {
    Launched { target: String, readonly: bool },
    Failed(String),
    Ignored,
}

/// Feedback result of `finish_open_save_location` (US-57).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveLocationFinish {
    /// Opened the exact profile directory.
    Opened,
    /// The profile directory was unavailable; opened the fallback parent and
    /// surfaced `SaveLocation::note` in an Info toast.
    OpenedFallback,
    /// Explorer failed; an Error toast was pushed.
    Failed,
}

// ---------------------------------------------------------------------------
// Batch 7: Context menu state & action eligibility
// ---------------------------------------------------------------------------

/// Actions offered by the snapshot row context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Restore,
    ToggleStar,
    EditNote,
    InspectJournal,
    Export,
    Delete,
    Rescue,
    Purge,
}

/// One rendered row of the snapshot context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub action: ContextMenuAction,
    pub label: &'static str,
    pub enabled: bool,
    pub danger: bool,
    pub separator_before: bool,
}

/// Active context menu anchor in window coordinates (pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextMenuState {
    pub snapshot_id: i64,
    pub x_px: i32,
    pub y_px: i32,
}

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
    fn empty() -> Self {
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
                    label: "救回快照",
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
                    label: "查看角色与卷宗",
                    enabled: !busy,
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
                    label: "查看角色与卷宗",
                    enabled: !busy,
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
                    label: "还原此快照",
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
                    label: "查看角色与卷宗",
                    enabled: !busy,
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

// ---------------------------------------------------------------------------
// AppModel
// ---------------------------------------------------------------------------

/// The headless controller. Cheap methods run on the UI thread; the `Send`
/// jobs returned by `begin_*` carry everything a background executor needs.
pub struct AppModel {
    /// The single UI state source. Read it, render it, don't mutate it from the
    /// view (use the model methods).
    pub state: AppState,
    service: AppService,
    next_token: u64,
    /// Token of the in-flight preview (stale preview results are ignored).
    pending_preview: Option<u64>,
    /// Token of the in-flight async write job (`finish_*` ignores stale jobs).
    pending_job: Option<u64>,
    /// The last `reload()` failed; a later successful reload clears the reload
    /// error banner and `last_error` even if the banner was dismissed.
    reload_failed: bool,
    /// Token of the in-flight read-only (练 Boss) command (stale results ignored).
    pending_readonly: Option<u64>,
    /// Token of the currently showing F9 first-press hint toast, if any
    /// (`clear_f9_hint` only removes that toast, never a newer one).
    f9_hint_token: Option<u64>,
    /// B5: token of the in-flight US-58 game launch (stale results ignored).
    pending_launch: Option<u64>,
    /// B7: token of the in-flight `storage_stats` load for the open settings
    /// modal (stale results after close/reopen/refresh are ignored).
    pending_storage_stats: Option<u64>,
}

impl AppModel {
    /// Open the vault + build the initial UI state.
    ///
    /// Reads profiles/active profile/settings/migration notice/startup warnings
    /// and loads the active profile's snapshot data. Default view is
    /// `All / All / "" / page 0`; the reducer selects the newest row. With no
    /// profiles the model is in the empty state (`profiles == []`, no active
    /// profile, no rows) and still usable.
    pub fn open(config: ServiceConfig, clock: Arc<dyn Clock>) -> Result<Self, ServiceError> {
        let service = AppService::open_with_clock(config, clock)?;
        let mut state = AppState::empty();
        state.profiles = service.profiles();
        state.active_profile = service.active_profile();
        state.migration_notice = service.migration_notice();
        state.startup_warnings = service.take_warnings();
        match service.settings() {
            Ok(settings) => state.settings = settings,
            Err(e) => {
                state.last_error = Some(e.message.clone());
                state
                    .startup_warnings
                    .push(format!("读取设置失败：{}", e.message));
            }
        }
        let mut model = Self {
            state,
            service,
            next_token: 1,
            pending_preview: None,
            pending_job: None,
            reload_failed: false,
            pending_readonly: None,
            f9_hint_token: None,
            pending_launch: None,
            pending_storage_stats: None,
        };
        // Startup notices (auto cleanup, profile fallback, ...) -> banner.
        let notice = model.collect_notices();
        let warnings = model.state.startup_warnings.clone();
        model.state.banner = match (notice, warnings.is_empty()) {
            (Some(mut b), false) => {
                b.message = format!("{}\n{}", b.message, warnings.join("\n"));
                Some(b)
            }
            (Some(b), true) => Some(b),
            (None, false) => Some(Banner {
                tone: BannerTone::Warning,
                title: "启动提示".to_string(),
                message: warnings.join("\n"),
            }),
            (None, true) => None,
        };
        model.reload();
        model.touch();
        Ok(model)
    }

    /// Access the underlying service (thumbnail bytes, settings, tests).
    pub fn service(&self) -> &AppService {
        &self.service
    }

    /// The current active profile's key, if any.
    pub fn active_key(&self) -> Option<ProfileKey> {
        self.state
            .active_profile
            .as_ref()
            .map(|p| ProfileKey::new(p.steam_id.clone(), p.filename.clone()))
    }

    /// True while a write operation is in flight (the shell should disable
    /// mutating buttons / hotkeys; read-only navigation stays available).
    pub fn is_busy(&self) -> bool {
        !self.state.busy.is_idle()
    }

    fn touch(&mut self) {
        self.state.revision = self.state.revision.wrapping_add(1);
    }

    fn next_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        token
    }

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

    fn apply_snapshot_data(&mut self, data: &SnapshotData) {
        self.state.snapshots.clear();
        self.state.snapshots.extend(data.active.iter().cloned());
        if let Some(rp) = &data.restore_point {
            self.state.snapshots.push(rp.clone());
        }
        self.state.snapshots.extend(data.deleted.iter().cloned());
        self.state.view_inputs = view_inputs_from_data(data);
    }

    fn set_empty_data(&mut self) {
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
    fn clear_transient(&mut self) {
        self.state.inspector = Inspector::Detail;
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.lightbox = None;
        self.state.context_menu = None;
        self.pending_preview = None;
    }

    /// Clear the toast and the undo records bound to it (a new toast replaces
    /// the old one; undo state is only live while its toast action is live).
    fn clear_undo_affordances(&mut self) {
        self.state.toast = None;
        self.state.undo_save = None;
        self.state.undo_delete = None;
        self.f9_hint_token = None;
    }

    fn reset_for_profile_change(&mut self, clear_feedback: bool) {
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
    fn collect_notices(&mut self) -> Option<Banner> {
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
    fn refresh_after_write(&mut self) {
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

    fn push_toast(&mut self, text: String, action: Option<ToastAction>, tone: ToastTone) {
        self.push_toast_with_subtitle(text, None, action, tone);
    }

    fn push_toast_with_subtitle(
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

    // -----------------------------------------------------------------------
    // View / search / selection (pure reducer; read-only)
    // -----------------------------------------------------------------------

    /// Switch primary view. Entering the recycle bin clears the query + type
    /// filter and resets the page to 0 (the reducer would otherwise keep them);
    /// entering `All` / `Starred` resets the page to 0. Closes the inspector
    /// page (Detail), cancels note editing and closes the lightbox. Returns
    /// `true` when the view kind actually changed.
    pub fn set_view(&mut self, kind: ViewKind) -> bool {
        let changed = self.state.view.kind != kind;
        if changed {
            if kind == ViewKind::Recycle {
                self.state.view.kind = kind;
                self.state.view.filter = TypeFilter::All;
                self.state.view.query.clear();
                self.state.view.page = 0;
            } else {
                self.state.view.kind = kind;
                self.state.view.page = 0;
            }
        }
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Switch the type tab (`All` / `Starred` only; ignored in the recycle bin).
    pub fn set_type_filter(&mut self, filter: TypeFilter) -> bool {
        if self.state.view.kind == ViewKind::Recycle {
            return false;
        }
        let changed = self.state.view.filter != filter;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetFilter(filter));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Replace the search query (resets to page 0 when it changes; the reducer
    /// matches title/note/character/location/aliases/#seq/date/time/category).
    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        let query = query.into();
        let changed = self.state.view.query != query;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetQuery(query));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Clear the search query (resets to page 0 when it was non-empty).
    pub fn clear_search(&mut self) -> bool {
        let changed = !self.state.view.query.is_empty();
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::ClearSearch);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Jump to a 0-based page (clamped by the reducer).
    pub fn set_page(&mut self, page: usize) -> bool {
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetPage(page));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    pub fn next_page(&mut self) -> bool {
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::NextPage);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    pub fn prev_page(&mut self) -> bool {
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::PrevPage);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    /// Select a row on the currently visible page (rows on other pages / views
    /// are rejected, mirroring the reducer). Closes note editing, the lightbox
    /// and any inspector page. Returns `true` when `id` is on the current page.
    pub fn select(&mut self, id: i64) -> bool {
        let ok = self.state.view.select(&self.state.view_inputs, id);
        if ok {
            let out = self.state.view.reconcile(&self.state.view_inputs);
            self.state.output = out;
            self.clear_transient();
            self.touch();
        }
        ok
    }

    /// Move selection by `delta` (`-1` up/previous, `+1` down/next) across the
    /// visible filtered snapshot list.
    ///
    /// In paginated views (`All` / `Starred`, 6 items per page), moving past
    /// the last item of page `p` advances to page `p + 1` and selects its first
    /// item; moving before the first item of page `p` goes to page `p - 1` and
    /// selects its last item; clamped cleanly at the very first/last item of
    /// the view. In `Recycle`, moves linearly through `output.items`. Returns
    /// `false` without mutating state when empty, `delta == 0`, or already at
    /// the boundary.
    pub fn select_adjacent(&mut self, delta: isize) -> bool {
        if delta == 0 || self.state.output.items.is_empty() {
            return false;
        }
        let total = self.state.output.page_info.total;
        if total == 0 {
            return false;
        }
        let Some(cur_filtered) = self.state.output.selected_filtered_index else {
            return false;
        };
        let next_filtered = (cur_filtered as isize + delta)
            .clamp(0, (total - 1) as isize) as usize;
        if next_filtered == cur_filtered {
            return false;
        }
        let paginated = self.state.output.page_info.paginated;
        let page_size = self.state.output.page_info.page_size;
        let (next_page, pos_in_page) = if paginated && page_size > 0 {
            (next_filtered / page_size, next_filtered % page_size)
        } else {
            (0, next_filtered)
        };
        let target_id = if next_page == self.state.output.page_info.page {
            match self.state.output.items.get(pos_in_page) {
                Some(item) => item.snapshot.id,
                None => return false,
            }
        } else {
            let mut probe = self.state.view.clone();
            probe.page = next_page;
            probe.selected_id = None;
            let page_out = view_model::render(&self.state.view_inputs, &probe);
            match page_out.items.get(pos_in_page) {
                Some(item) => item.snapshot.id,
                None => return false,
            }
        };
        self.state.view.page = next_page;
        self.state.view.selected_id = Some(target_id);
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Jump selection to the first (`first == true`, `Home`) or last
    /// (`first == false`, `End`) item on the current visible page. Returns
    /// `false` when the page is empty or that item is already selected.
    pub fn select_page_edge(&mut self, first: bool) -> bool {
        let target = if first {
            self.state.output.items.first()
        } else {
            self.state.output.items.last()
        };
        let Some(target_id) = target.map(|item| item.snapshot.id) else {
            return false;
        };
        if self.state.output.selected_id == Some(target_id) {
            return false;
        }
        self.state.view.selected_id = Some(target_id);
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    // -----------------------------------------------------------------------
    // B7: Context menu
    // -----------------------------------------------------------------------

    /// Open the row context menu for `snapshot_id` at `(x_px, y_px)`.
    ///
    /// Rejects (without mutating state or bumping revision) when `snapshot_id`
    /// is not on the currently visible page or when any modal/overlay is open.
    /// Selects `snapshot_id` first if it is not already selected, closes any
    /// active inline note editor, sets `state.context_menu`, and bumps revision.
    pub fn open_context_menu(&mut self, snapshot_id: i64, x_px: i32, y_px: i32) -> bool {
        if self.state.has_blocking_overlay() {
            return false;
        }
        if self.state.view_item(snapshot_id).is_none() {
            return false;
        }
        if self.selected_id() != Some(snapshot_id) {
            let ok = self.state.view.select(&self.state.view_inputs, snapshot_id);
            if !ok {
                return false;
            }
            let out = self.state.view.reconcile(&self.state.view_inputs);
            self.state.output = out;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.context_menu = Some(ContextMenuState {
            snapshot_id,
            x_px,
            y_px,
        });
        self.touch();
        true
    }

    /// Close the active row context menu. Returns `true` when one was open.
    pub fn close_context_menu(&mut self) -> bool {
        let had = self.state.context_menu.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    /// Exact context menu items and enabled flags for `snapshot_id`.
    pub fn context_menu_items(&self, snapshot_id: i64) -> Vec<ContextMenuItem> {
        self.state.context_menu_items(snapshot_id)
    }

    /// Reveal a row wherever it lives (active -> `All` / current `Starred`;
    /// recycle rows -> `Recycle`), clearing query/filter and jumping to its
    /// page. Returns `false` for an unknown id (state untouched).
    pub fn reveal(&mut self, id: i64) -> bool {
        if self.record(id).is_none() {
            return false;
        }
        let out = self.state.view.reveal(&self.state.view_inputs, id);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Drop the current selection and go back to `All / All / "" / page 0`;
    /// the reducer then selects the newest row (first item). Used for reset /
    /// profile-switch semantics.
    pub fn reset_empty(&mut self) -> bool {
        self.state.view = ViewState::default();
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Alias of [`AppModel::reset_empty`].
    pub fn reset_to_all(&mut self) -> bool {
        self.reset_empty()
    }

    /// Save/restore/"查看" navigation: `All / All / "" / page of id`, select
    /// `id` (or the newest row when the id is missing). Closes transient UI.
    /// Returns `true` when `id` is the effective selection.
    pub fn show_saved(&mut self, id: i64) -> bool {
        let out = self.state.view.show_saved(&self.state.view_inputs, id);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.selected_id == Some(id)
    }

    /// Enter the recycle bin and select `id` (pinned RP or a deleted row);
    /// clears query/filter, page 0, closes transient UI. Returns `true` when
    /// `id` is the effective selection.
    pub fn show_in_recycle(&mut self, id: i64) -> bool {
        let out = self
            .state
            .view
            .show_in_recycle(&self.state.view_inputs, Some(id));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.selected_id == Some(id)
    }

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
                "撤销保存已失效：该快照不是最近一次保存的快照".to_string(),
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
                "切换收藏失败：快照不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if record.deleted {
            self.push_toast(
                "已删除的快照不能收藏；请先恢复为普通快照".to_string(),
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
                "切换收藏失败：该快照不属于当前档案的活跃列表".to_string(),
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
                "已删除的快照不能改备注；请先恢复为普通快照"
            } else {
                "该快照当前不可编辑备注"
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
            self.state.note_error = Some("快照已不存在，无法保存备注".to_string());
            self.touch();
            return false;
        };
        if record.deleted {
            self.state.note_error =
                Some("已删除的快照不能修改备注；请先恢复为普通快照".to_string());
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
                    "该快照在回收站中，不能直接还原；请先恢复为普通快照".to_string(),
                ),
                Some(r) if r.category == "pre_restore" => (
                    ErrorKind::Conflict,
                    "该还原点已不是当前活跃还原点，请刷新后重试".to_string(),
                ),
                Some(_) => (
                    ErrorKind::NotFound,
                    "该快照不属于当前档案或已不可还原，请刷新后重试".to_string(),
                ),
                None => (
                    ErrorKind::NotFound,
                    "目标快照不存在或已被清理，请刷新后重试".to_string(),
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
    fn find_in_current_view(&self, target_id: i64) -> Option<usize> {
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
    /// toast `已删除快照` / `已删除还原点` + `撤销` (3.6 s). Failure: reload, error
    /// toast with the service message; nothing is bound.
    pub fn delete_snapshot(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let Some(record) = self.record(id).cloned() else {
            self.push_toast(
                "删除失败：快照不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if record.deleted {
            self.push_toast(
                "该快照已在回收站中，无需重复删除".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        }
        if !self.can_restore(id) {
            self.push_toast(
                "只能删除活跃快照或当前还原点".to_string(),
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
                    "已删除快照"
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
    ///   `已恢复为普通快照（已有新的还原点）` with `查看`.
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
                "撤销删除已失效：该快照不是最近一次删除的快照".to_string(),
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
                        "已恢复为普通快照（已有新的还原点）".to_string(),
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
    /// `after_removal` to select the next row; toast `已恢复到「全部快照」` +
    /// `查看` (`ToastAction::ViewSaved(id)`, 3.6 s). Failure: reload + error toast.
    pub fn rescue_snapshot(&mut self, id: i64) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        if !self.is_deleted(id) {
            self.push_toast(
                "只能恢复回收站中的快照".to_string(),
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
                    "已恢复到「全部快照」".to_string(),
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
                "快照不存在或已刷新，请重试".to_string(),
                None,
                ToastTone::Error,
            );
            return false;
        };
        if !record.deleted {
            self.push_toast(
                "只能彻底删除回收站中的快照".to_string(),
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
    /// `已彻底删除快照` (no undo; 2.6 s), warnings (if any) become a banner.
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
                self.push_toast("已彻底删除快照".to_string(), None, ToastTone::Success);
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

    // -----------------------------------------------------------------------
    // Settings v1 (auto backup switch, interval, max keep, sound)
    // -----------------------------------------------------------------------

    /// Open the settings modal from `service.settings()`. Draft starts equal
    /// to the current settings, `initial_sound` snapshots the sound value for
    /// dirty tracking, and the prune preview is computed up front. Closes note
    /// editing, lightbox and any purge confirmation. Returns `false` (with an
    /// error toast) when reading settings fails or a write is in flight.
    pub fn open_settings(&mut self) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        // B5: never stack settings on top of the journal / export flow.
        if self.state.journal.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
        {
            return false;
        }
        match self.service.settings() {
            Ok(settings) => {
                let preview = self.service.preview_settings(&settings);
                let initial_sound = settings.sound_enabled;
                let initial_auto_backup = settings.auto_backup_enabled;
                let initial_interval_minutes = settings.interval_minutes;
                let initial_max_keep = settings.max_keep;
                let initial_close_behavior = settings.close_behavior.clone();
                let initial_auto_start = settings.auto_start;
                let initial_hotkey_save = settings.hotkey_save.clone();
                let initial_hotkey_star_save = settings.hotkey_star_save.clone();
                let initial_hotkey_restore = settings.hotkey_restore.clone();
                let initial_hotkey_toggle_window = settings.hotkey_toggle_window.clone();
                let initial_game_launch_path = settings.game_launch_path.clone();
                self.state.settings = settings.clone();
                self.state.settings_modal = Some(SettingsModal {
                    draft: settings,
                    initial_sound,
                    initial_auto_backup,
                    initial_interval_minutes,
                    initial_max_keep,
                    initial_close_behavior,
                    initial_auto_start,
                    initial_hotkey_save,
                    initial_hotkey_star_save,
                    initial_hotkey_restore,
                    initial_hotkey_toggle_window,
                    initial_game_launch_path,
                    errors: Vec::new(),
                    preview: Some(preview),
                    confirm_prune: None,
                    busy: false,
                    confirm_discard: false,
                    storage_stats: None,
                    storage_stats_loading: false,
                    storage_stats_error: None,
                });
                self.pending_storage_stats = None;
                self.state.note_editing = None;
                self.state.note_error = None;
                self.state.lightbox = None;
                self.state.context_menu = None;
                self.state.purge_confirm = None;
                // B4: only one overlay at a time; a close confirmation / help
                // dialog / stale capture must never survive behind settings.
                self.state.close_confirm = None;
                self.state.shortcut_help_open = false;
                self.state.hotkey_capture = None;
                self.state.hotkey_capture_error = None;
                // The profile panel lives in the sidebar under the settings
                // overlay; close it so it is not left open behind the modal.
                self.state.profile_menu.open = false;
                self.state.profile_menu.readonly_error = None;
                self.f9_hint_token = None;
                self.touch();
                true
            }
            Err(e) => {
                self.state.last_error = Some(e.message.clone());
                self.push_toast(
                    format!("打开设置失败：{}", e.message),
                    None,
                    ToastTone::Error,
                );
                self.touch();
                false
            }
        }
    }

    /// `关闭设置` / Esc. With a pending prune confirmation, Esc cancels the
    /// nested confirmation and keeps the modal open. With unsaved sound changes
    /// it sets `confirm_discard = true` and keeps the modal open (the UI shows
    /// "放弃未保存的修改？" and calls `force_close_settings()` to confirm or
    /// `cancel_discard_settings()` to stay). Otherwise closes immediately.
    /// Returns `true` when the modal was closed.
    pub fn close_settings(&mut self) -> bool {
        if self.state.settings_modal.is_none() {
            return false;
        }
        if self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.busy)
            .unwrap_or(false)
        {
            return false;
        }
        // US-60/82: while capturing a hotkey, Esc / 关闭 only cancels the
        // capture row; the settings modal itself stays open.
        if self.state.hotkey_capture.take().is_some() {
            self.state.hotkey_capture_error = None;
            self.touch();
            return false;
        }
        let action = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.confirm_prune.is_some() {
                m.confirm_prune = None;
                m.errors.clear();
                0
            } else if m.is_dirty() && !m.confirm_discard {
                m.confirm_discard = true;
                0
            } else if m.is_dirty() {
                // Already asking for discard confirmation: wait for
                // `force_close_settings()` (or `cancel_discard_settings()`).
                0
            } else {
                1
            }
        };
        if action == 1 {
            self.state.settings_modal = None;
            self.pending_storage_stats = None;
            self.state.hotkey_capture = None;
            self.state.hotkey_capture_error = None;
            self.touch();
            true
        } else {
            self.touch();
            false
        }
    }

    /// Discard the draft and close the settings modal (confirm button of the
    /// unsaved-changes prompt). Ignored while saving.
    pub fn force_close_settings(&mut self) -> bool {
        let can = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| !m.busy)
            .unwrap_or(false);
        if !can {
            return false;
        }
        self.state.settings_modal = None;
        self.pending_storage_stats = None;
        self.state.hotkey_capture = None;
        self.state.hotkey_capture_error = None;
        self.touch();
        true
    }

    // -----------------------------------------------------------------------
    // B7: Async storage stats & manual expired recycle cleanup
    // -----------------------------------------------------------------------

    /// Start an async read-only `service.storage_stats()` load for the open
    /// settings modal. Returns a generation token (`None` when the settings
    /// modal is not open), sets `storage_stats_loading = true` and clears any
    /// previous `storage_stats_error`.
    pub fn begin_storage_stats(&mut self) -> Option<u64> {
        self.state.settings_modal.as_ref()?;
        let token = self.next_token();
        self.pending_storage_stats = Some(token);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.storage_stats_loading = true;
            m.storage_stats_error = None;
        }
        self.touch();
        Some(token)
    }

    /// Complete an async `service.storage_stats()` load. Ignores stale tokens
    /// (e.g. if the settings modal was closed/reopened or a newer refresh was
    /// started). Returns `true` when stats were applied.
    pub fn finish_storage_stats(
        &mut self,
        token: u64,
        result: Result<VaultStorageStats, ServiceError>,
    ) -> bool {
        if self.pending_storage_stats != Some(token) {
            return false;
        }
        if self.state.settings_modal.is_none() {
            self.pending_storage_stats = None;
            return false;
        }
        self.pending_storage_stats = None;
        match result {
            Ok(stats) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.storage_stats = Some(stats);
                    m.storage_stats_loading = false;
                    m.storage_stats_error = None;
                }
                self.touch();
                true
            }
            Err(e) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.storage_stats_loading = false;
                    m.storage_stats_error = Some(e.message.clone());
                }
                self.state.last_error = Some(e.message);
                self.touch();
                false
            }
        }
    }

    /// Complete a manual `service.cleanup_expired()` run triggered from
    /// Settings. Reloads profiles/snapshots when `purged > 0`, pushes a clear
    /// Chinese toast, and surfaces `OutcomeUncertain` errors as a persistent
    /// error banner as well. Returns `true` on `Ok`.
    pub fn finish_manual_cleanup(&mut self, result: Result<usize, ServiceError>) -> bool {
        match result {
            Ok(purged) => {
                if purged > 0 {
                    self.refresh_after_write();
                    self.state.last_error = None;
                    self.push_toast(
                        format!("已清理 {purged} 项超过 30 天的回收站快照"),
                        None,
                        ToastTone::Success,
                    );
                } else {
                    let _ = self.drain_warnings();
                    self.state.last_error = None;
                    self.push_toast(
                        "回收站中没有已过期的快照".to_string(),
                        None,
                        ToastTone::Info,
                    );
                }
                self.touch();
                true
            }
            Err(e) => {
                if e.kind == ErrorKind::OutcomeUncertain {
                    let _ = self.reload();
                    let _ = self.collect_notices();
                    let _ = self.drain_warnings();
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Error,
                        title: "清理过期快照结果不确定".to_string(),
                        message: e.message.clone(),
                    });
                }
                self.state.last_error = Some(e.message.clone());
                self.push_toast(e.message, None, ToastTone::Error);
                self.touch();
                false
            }
        }
    }

    /// Stay in the settings modal after the unsaved-changes prompt.
    pub fn cancel_discard_settings(&mut self) -> bool {
        let changed = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.confirm_discard {
                m.confirm_discard = false;
                true
            } else {
                false
            }
        };
        if changed {
            self.touch();
        }
        changed
    }

    /// Whether the settings draft has unsaved changes (`sound_enabled` only).
    pub fn is_settings_dirty(&self) -> bool {
        self.state
            .settings_modal
            .as_ref()
            .map(|m| m.is_dirty())
            .unwrap_or(false)
    }

    /// Apply one edit to the editable fields of the settings draft. Clears old
    /// errors; when the draft returns to all initial values a pending discard
    /// prompt is cleared too. Returns `false` when the modal is not open or is
    /// busy.
    fn edit_settings_draft(&mut self, edit: impl FnOnce(&mut AppSettings)) -> bool {
        // US-60/82: while a hotkey capture row is waiting for a key press the
        // rest of the draft is locked; only `apply_hotkey_capture` /
        // `cancel_hotkey_capture` may change state.
        if self.state.hotkey_capture.is_some() {
            return false;
        }
        let ok = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.busy {
                false
            } else {
                let before = m.draft.clone();
                edit(&mut m.draft);
                if !settings_editable_equal(&m.draft, &before) {
                    m.errors.clear();
                    if !m.is_dirty() {
                        m.confirm_discard = false;
                    }
                }
                true
            }
        };
        if ok {
            if self.state.hotkey_capture.is_none() {
                self.state.hotkey_capture_error = None;
            }
            self.touch();
        }
        ok
    }

    /// Edit `draft.sound_enabled`. Returns `false` when the modal is not open
    /// or is busy.
    pub fn set_sound_draft(&mut self, enabled: bool) -> bool {
        self.edit_settings_draft(|d| d.sound_enabled = enabled)
    }

    /// Edit the automatic-backup master switch (controls launch/exit/auto).
    pub fn set_auto_backup_draft(&mut self, enabled: bool) -> bool {
        self.edit_settings_draft(|d| d.auto_backup_enabled = enabled)
    }

    /// Edit the automatic-backup interval draft (validated 1–180 by core on
    /// save; out-of-range values stay in the draft so the error is shown).
    pub fn set_interval_draft(&mut self, minutes: u32) -> bool {
        self.edit_settings_draft(|d| d.interval_minutes = minutes)
    }

    /// Edit `max_keep` draft (validated 1–500 by core on save).
    pub fn set_max_keep_draft(&mut self, max_keep: u32) -> bool {
        self.edit_settings_draft(|d| d.max_keep = max_keep)
    }

    /// Text-field entry for the interval: parses digits (trimmed); empty or
    /// non-numeric text becomes 0 so core `validate_settings` reports the
    /// 1–180 error on save instead of the UI inventing its own rule.
    pub fn set_interval_text(&mut self, text: &str) -> bool {
        let minutes = text.trim().parse::<u32>().unwrap_or(0);
        self.set_interval_draft(minutes)
    }

    /// Text-field entry for `max_keep` (same rules as [`Self::set_interval_text`]).
    pub fn set_max_keep_text(&mut self, text: &str) -> bool {
        let max_keep = text.trim().parse::<u32>().unwrap_or(0);
        self.set_max_keep_draft(max_keep)
    }

    /// Edit the close-behaviour draft (`ask` / `tray` / `exit`). Validation is
    /// left to `service.preview_settings` on save (an invalid value stays in
    /// the draft so the core error is shown).
    pub fn set_close_behavior_draft(&mut self, value: &str) -> bool {
        self.edit_settings_draft(|d| d.close_behavior = value.to_string())
    }

    /// Edit the auto-start draft (`开机自启`).
    pub fn set_auto_start_draft(&mut self, enabled: bool) -> bool {
        self.edit_settings_draft(|d| d.auto_start = enabled)
    }

    /// B5: edit the game launch path draft (`game_launch_path`). Trims
    /// surrounding whitespace and one pair of matching quotes; an empty string
    /// is allowed (meaning "auto-detect Steam"). Goes through
    /// `edit_settings_draft` so hotkey capture / busy lock and dirty
    /// recalculation are respected; no other field is touched.
    pub fn set_game_launch_path_draft(&mut self, path: String) -> bool {
        let normalized = normalize_game_launch_path(&path);
        self.edit_settings_draft(|d| d.game_launch_path = normalized)
    }

    /// Edit one hotkey draft value directly (tests / programmatic). The UI
    /// uses capture (`begin_hotkey_capture` + `apply_hotkey_capture`) so the
    /// binding is validated as it is entered; `save_settings` re-validates all
    /// four with the core policy either way.
    pub fn set_hotkey_draft(&mut self, field: HotkeyField, value: impl Into<String>) -> bool {
        let value = value.into();
        self.edit_settings_draft(move |d| field.set_value(d, value))
    }

    /// Hotkey value currently shown by the settings modal draft (falls back to
    /// the persisted setting when the modal is closed).
    pub fn hotkey_draft(&self, field: HotkeyField) -> String {
        self.state
            .settings_modal
            .as_ref()
            .map(|m| field.value(&m.draft).to_string())
            .unwrap_or_else(|| field.value(&self.state.settings).to_string())
    }

    /// Step buttons: clamp to the valid range and update the draft. Returns the
    /// new value (for syncing the text field), or `None` when not editable.
    pub fn step_interval_draft(&mut self, delta: i64) -> Option<u32> {
        let cur = self.state.settings_modal.as_ref()?.draft.interval_minutes as i64;
        let next = (cur + delta).clamp(1, 180) as u32;
        self.set_interval_draft(next).then_some(next)
    }

    /// Step `max_keep` within 1–500. Returns the new value.
    pub fn step_max_keep_draft(&mut self, delta: i64) -> Option<u32> {
        let cur = self.state.settings_modal.as_ref()?.draft.max_keep as i64;
        let next = (cur + delta).clamp(1, 500) as u32;
        self.set_max_keep_draft(next).then_some(next)
    }

    /// Recompute `service.preview_settings(&draft)` and store it on the modal
    /// (also returned for convenience). `None` when no modal is open.
    pub fn settings_preview(&mut self) -> Option<SettingsPreview> {
        let draft = self.state.settings_modal.as_ref()?.draft.clone();
        let preview = self.service.preview_settings(&draft);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.preview = Some(preview.clone());
        }
        self.touch();
        Some(preview)
    }

    /// `保存` in the settings modal.
    ///
    /// Recomputes the prune preview. Validation/scan errors fill `modal.errors`
    /// and return `Failed`. When `total_prune > 0` and the prune was not yet
    /// confirmed, nothing is saved: `confirm_prune = Some(preview)` and
    /// `NeedsPruneConfirm(preview)` is returned (the UI shows the confirmation).
    /// Otherwise the service applies the draft (sync) and:
    /// * success: `settings` updated, modal closed, profiles/snapshots reloaded,
    ///   toast `设置已保存` (+ `，并清理 N 条旧自动快照` when rows were pruned),
    ///   warnings become a warning banner, `Saved(outcome)`;
    /// * failure: modal stays open with `errors = [message]`, `confirm_prune`
    ///   cleared, `last_error` set, `Failed(error)`.
    pub fn save_settings(&mut self) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        // US-60/82: never persist while a hotkey capture row is still waiting
        // for a key press (the draft may not reflect what the user is typing).
        if self.state.hotkey_capture.is_some() {
            let message = "请先完成快捷键捕获或按 Esc 取消".to_string();
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = vec![message.clone()];
            }
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        let draft = modal.draft.clone();
        let preview = self.service.preview_settings(&draft);
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.preview = Some(preview.clone());
            m.errors.clear();
        }
        // US-60: `preview_settings` only checks empty/duplicate hotkeys; the
        // core `validate_hotkeys` policy additionally rejects unparseable
        // strings and reserved system keys. Use it as the authoritative
        // hotkey error set and keep the remaining preview errors (interval,
        // max_keep, close_behavior, scan errors) unchanged.
        let hotkey_errors = validate_hotkey_values(&draft);
        let mut errors: Vec<String> = if hotkey_errors.is_empty() {
            preview.errors.clone()
        } else {
            let mut out = hotkey_errors;
            out.extend(
                preview
                    .errors
                    .iter()
                    .filter(|e| !e.starts_with("快捷键"))
                    .cloned(),
            );
            out
        };
        errors.dedup();
        if !errors.is_empty() {
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = errors.clone();
            }
            let message = errors.join("；");
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        let already_confirmed = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.confirm_prune.is_some())
            .unwrap_or(false);
        if preview.total_prune > 0 && !already_confirmed {
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.confirm_prune = Some(preview.clone());
            }
            self.touch();
            return SettingsSaveOutcome::NeedsPruneConfirm(preview);
        }
        self.apply_settings_now(already_confirmed)
    }

    /// `确认清理并保存`: apply the draft with `confirm_prune = true`
    /// (`service.apply_settings(&draft, true)`). Requires a prune confirmation
    /// to be pending (`confirm_prune = Some`); if none is pending, the draft is
    /// applied with pruning confirmed anyway (only reachable from a stale UI).
    pub fn confirm_settings_prune(&mut self) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        if self.state.hotkey_capture.is_some() {
            let message = "请先完成快捷键捕获或按 Esc 取消".to_string();
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.errors = vec![message.clone()];
            }
            self.state.last_error = Some(message.clone());
            self.touch();
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::SettingsInvalid,
                message,
            ));
        }
        if modal.confirm_prune.is_none() {
            let draft = modal.draft.clone();
            let preview = self.service.preview_settings(&draft);
            if let Some(m) = self.state.settings_modal.as_mut() {
                m.preview = Some(preview.clone());
                m.confirm_prune = Some(preview);
            }
        }
        self.apply_settings_now(true)
    }

    /// Cancel the prune confirmation: back to the settings modal, nothing
    /// saved, draft intact.
    pub fn cancel_settings_prune(&mut self) -> bool {
        let changed = {
            let Some(m) = self.state.settings_modal.as_mut() else {
                return false;
            };
            if m.busy {
                return false;
            }
            let had = m.confirm_prune.take().is_some();
            m.errors.clear();
            had
        };
        if changed {
            self.touch();
        }
        changed
    }

    fn apply_settings_now(&mut self, confirm_prune: bool) -> SettingsSaveOutcome {
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return SettingsSaveOutcome::NoModal;
        };
        if modal.busy || !self.state.busy.is_idle() {
            return SettingsSaveOutcome::Failed(ServiceError::new(
                ErrorKind::Conflict,
                "正在执行其他操作，请稍候",
            ));
        }
        let draft = modal.draft.clone();
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.busy = true;
            m.errors.clear();
        }
        self.state.busy = Busy::ApplyingSettings;
        self.clear_undo_affordances();
        let result = self.service.apply_settings(&draft, confirm_prune);
        self.state.busy = Busy::Idle;
        match result {
            Ok(outcome) => {
                self.state.settings = outcome.settings.clone();
                // US-44: turning the master switch off cancels all three
                // automatic kinds immediately — clear the retry/notice mirror
                // now; the engine's next tick also drops due/retry state.
                if !outcome.settings.auto_backup_enabled {
                    self.state.auto.retrying = false;
                    self.state.auto.failure_notified = false;
                }
                self.state.settings_modal = None;
                self.pending_storage_stats = None;
                self.state.hotkey_capture = None;
                self.state.hotkey_capture_error = None;
                self.state.last_error = None;
                let pruned: usize = outcome.pruned.iter().map(|p| p.removed).sum();
                self.refresh_after_write();
                let text = if pruned > 0 {
                    format!("设置已保存，并清理 {pruned} 条旧自动快照")
                } else {
                    "设置已保存".to_string()
                };
                let tone = if outcome.warnings.is_empty() {
                    ToastTone::Success
                } else {
                    ToastTone::Info
                };
                self.push_toast(text, None, tone);
                if !outcome.warnings.is_empty() {
                    self.state.banner = Some(Banner {
                        tone: BannerTone::Warning,
                        title: "设置已保存，但有警告".to_string(),
                        message: outcome.warnings.join("\n"),
                    });
                }
                self.touch();
                SettingsSaveOutcome::Saved(outcome)
            }
            Err(e) => {
                if let Some(m) = self.state.settings_modal.as_mut() {
                    m.busy = false;
                    m.errors = vec![e.message.clone()];
                    m.confirm_prune = None;
                }
                self.state.last_error = Some(e.message.clone());
                self.touch();
                SettingsSaveOutcome::Failed(e)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Batch 4: settings v2 — hotkey capture, close behavior / auto-start
    // -----------------------------------------------------------------------

    /// Begin capturing a new binding for `field` (US-60). Only when the
    /// settings modal is open on its main page (not saving, not in the prune /
    /// discard confirmation), no write is in flight and no other overlay is up.
    /// Clears old errors; the draft is NOT changed until
    /// [`AppModel::apply_hotkey_capture`] succeeds. Returns `true` when capture
    /// is now active for `field`.
    pub fn begin_hotkey_capture(&mut self, field: HotkeyField) -> bool {
        if !self.state.busy.is_idle() {
            return false;
        }
        let can = match self.state.settings_modal.as_ref() {
            Some(m) => !m.busy && m.confirm_prune.is_none() && !m.confirm_discard,
            None => false,
        };
        if !can
            || self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.profile_menu.open
            || self.state.close_confirm.is_some()
            || self.state.shortcut_help_open
        {
            return false;
        }
        self.state.hotkey_capture = Some(field);
        self.state.hotkey_capture_error = None;
        if let Some(m) = self.state.settings_modal.as_mut() {
            m.errors.clear();
        }
        self.state.last_error = None;
        self.touch();
        true
    }

    /// Cancel the active hotkey capture row (`Esc` / `取消捕获`). Never closes
    /// the settings modal and never modifies the draft. Returns `true` when a
    /// capture (or stale capture error) was cleared.
    pub fn cancel_hotkey_capture(&mut self) -> bool {
        let had_capture = self.state.hotkey_capture.take().is_some();
        let had_error = self.state.hotkey_capture_error.take().is_some();
        if had_capture || had_error {
            self.touch();
            true
        } else {
            false
        }
    }

    /// Apply a captured binding (`binding_text`, e.g. `Ctrl+Shift+F8`) to the
    /// draft field through the core `desktop::validate_hotkeys` policy
    /// (parse, reserved keys, duplicate after normalization) while the capture
    /// row is open:
    /// * failure: draft unchanged, capture row stays open,
    ///   `state.hotkey_capture_error` holds the readable message and the same
    ///   message is returned as `Err`;
    /// * success: the draft gets the canonical `Display` form (`shift + f8` →
    ///   `Shift+F8`), capture + error are cleared and pending errors cleared.
    pub fn apply_hotkey_capture(
        &mut self,
        field: HotkeyField,
        binding_text: &str,
    ) -> Result<(), String> {
        if self.state.settings_modal.is_none() {
            let message = "设置未打开，无法修改快捷键".to_string();
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        let busy = self
            .state
            .settings_modal
            .as_ref()
            .map(|m| m.busy)
            .unwrap_or(false);
        if busy || !self.state.busy.is_idle() {
            let message = "正在执行其他操作，请稍候".to_string();
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        match self.state.hotkey_capture {
            Some(active) if active == field => {}
            Some(_) => {
                let message = "当前正在捕获其他快捷键，请先按 Esc 取消".to_string();
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
            None => {
                let message = "请先点击“修改”开始捕获快捷键".to_string();
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
        }
        let Some(modal) = self.state.settings_modal.as_ref() else {
            return Err("设置未打开，无法修改快捷键".to_string());
        };
        let raw = binding_text.trim();
        let mut candidate = modal.draft.clone();
        field.set_value(&mut candidate, raw.to_string());
        let errors = validate_hotkey_values(&candidate);
        if !errors.is_empty() {
            let message = errors.join("；");
            self.state.hotkey_capture_error = Some(message.clone());
            self.touch();
            return Err(message);
        }
        // Valid: normalize to the canonical Display form via the same core
        // parser that validated it.
        let canonical = match desktop::HotkeyBinding::parse(raw) {
            Ok(binding) => binding.to_string(),
            Err(reason) => {
                let message = format!("快捷键无效：{reason}");
                self.state.hotkey_capture_error = Some(message.clone());
                self.touch();
                return Err(message);
            }
        };
        field.set_value(&mut candidate, canonical);
        let Some(m) = self.state.settings_modal.as_mut() else {
            return Err("设置未打开，无法修改快捷键".to_string());
        };
        m.draft = candidate;
        m.errors.clear();
        if !m.is_dirty() {
            m.confirm_discard = false;
        }
        self.state.hotkey_capture = None;
        self.state.hotkey_capture_error = None;
        self.state.last_error = None;
        self.touch();
        Ok(())
    }

    /// True while a settings hotkey row is waiting for a key press (US-82: the
    /// app must pause global hotkeys and ignore save/restore shortcuts).
    pub fn is_settings_capturing(&self) -> bool {
        self.state.is_settings_capturing()
    }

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

    /// US-63: second F9 press (or an explicit "还原最新快照" intent) — start the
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

    // -----------------------------------------------------------------------
    // Batch 5: US-55 journal (角色与卷宗)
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
    /// snapshot an Info notice `暂无可查看的快照，请先保存或还原一次` is pushed
    /// and `None` returned. Refuses to stack on another dialog / write.
    pub fn open_journal(&mut self) -> Option<JournalJob> {
        if self.state.journal.is_some() {
            return None;
        }
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在处理其他操作，请稍候再查看卷宗".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        }
        if self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.settings_modal.is_some()
            || self.state.profile_menu.open
            || self.state.close_confirm.is_some()
            || self.state.shortcut_help_open
            || self.state.hotkey_capture.is_some()
            || self.state.note_editing.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
        {
            return None;
        }
        let Some(target) = self.journal_target() else {
            self.push_toast(
                "暂无可查看的快照，请先保存或还原一次".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        };
        self.arm_journal_modal(target)
    }

    /// Open the journal modal for an explicit `snapshot_id` (including deleted
    /// recycle-bin rows, since `service.inspect_snapshot` is strictly read-only
    /// and supports inspecting deleted rows).
    pub fn open_journal_for(&mut self, snapshot_id: i64) -> Option<JournalJob> {
        if self.state.journal.is_some() {
            return None;
        }
        if !self.state.busy.is_idle() {
            self.push_toast(
                "正在处理其他操作，请稍候再查看卷宗".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        }
        if self.state.lightbox.is_some()
            || self.state.purge_confirm.is_some()
            || self.state.settings_modal.is_some()
            || self.state.profile_menu.open
            || self.state.close_confirm.is_some()
            || self.state.shortcut_help_open
            || self.state.hotkey_capture.is_some()
            || self.state.note_editing.is_some()
            || self.state.export_confirm.is_some()
            || self.state.export_busy.is_some()
            || self.state.export_selecting
        {
            return None;
        }
        let Some(target) = self.record(snapshot_id).cloned() else {
            self.push_toast(
                "暂无可查看的快照，请先保存或还原一次".to_string(),
                None,
                ToastTone::Info,
            );
            self.touch();
            return None;
        };
        self.arm_journal_modal(target)
    }

    fn arm_journal_modal(&mut self, target: SnapshotRecord) -> Option<JournalJob> {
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
                modal.error = Some(format!("无法读取卷宗：{}", e.message));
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
                    "已删除的快照不能导出，请先恢复为普通快照".to_string(),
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
                "快照已不可导出（可能已删除），请刷新后重试".to_string(),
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

    fn report_game_launch_rejection(&mut self, message: String, ignore: bool) {
        if !ignore {
            self.state.launch.error = Some(message.clone());
            self.state.last_error = Some(message.clone());
            self.push_toast(message, None, ToastTone::Error);
        }
        self.touch();
    }

    fn arm_game_launch(&mut self, configured_path: String, target: String) -> GameLaunchPlan {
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

    /// US-58: resolve the launch target through the core service (configured
    /// path first, otherwise Steam auto-detection) and arm a `GameLaunchPlan`.
    /// `游戏已在运行中` / invalid targets push an Error toast and keep the
    /// main window visible; a launch already in progress is ignored.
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
        let configured = self.state.settings.game_launch_path.clone();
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
        let configured = self.state.settings.game_launch_path.clone();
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

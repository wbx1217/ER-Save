//! Async background job payloads, completion outcomes, B5 modal states, and context menu types.

use super::{
    ProfileKey, RestoreConfirm, SnapshotDetails, SnapshotRecord, UiViewSnapshot, ViewInputs,
};
use std::path::PathBuf;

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

/// `begin_manual_cleanup` -> run `service.cleanup_expired()` on the background
/// executor -> `finish_manual_cleanup(job, result)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupJob {
    pub token: u64,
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


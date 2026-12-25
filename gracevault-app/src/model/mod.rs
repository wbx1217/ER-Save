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

mod b5;
mod data;
mod desktop_ops;
mod format;
mod jobs;
mod recycle;
mod restore;
mod settings;
mod snapshots;
mod state;
mod types;
mod view;

pub use format::*;
pub use jobs::*;
pub use state::*;
pub use types::*;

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
    is_vanilla_save_filename, profile_launch_key, AppService, CurrentSavePreview, DeleteOutcome,
    ErrorKind, ExportOutcome, ProfileKey, PruneSummary, PurgeOutcome, RescueOutcome,
    RestoreConfirm, RestoreDelta, RestoreOutcome, RestorePreview, SaveLocation, SaveOutcome,
    ServiceConfig, ServiceError, ServiceEvent, SettingsApplyOutcome, SettingsPreview, SnapshotData,
    SnapshotDetails, UndoDeleteOutcome, UndoOutcome, VaultStorageStats,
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
const RELOAD_ERROR_TITLE: &str = "无法读取存档列表";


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

    pub(super) fn touch(&mut self) {
        self.state.revision = self.state.revision.wrapping_add(1);
    }

    pub(super) fn next_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        token
    }

}

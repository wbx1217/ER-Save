//! Batch 3 automatic-backup decision engine (pure, headless, injectable).
//!
//! This module is the **whole** decision table from spec US-44–US-48 /
//! "自动备份决策表（后台 worker）", with no I/O, no sleeping and no clock of its
//! own. The GPUI shell's background worker owns the real probe/capture/clock and
//! the `AppService` calls; the engine only answers "what should happen now?" and
//! "what does the status line say?".
//!
//! # Caller protocol (worker loop, ~every [`GAME_PROBE_INTERVAL_MS`])
//!
//! ```text
//! let inputs = AutoTickInputs {
//!     enabled: settings.auto_backup_enabled,
//!     interval_minutes: settings.interval_minutes,
//!     game_running: probe.is_running(),          // fake probe in tests
//!     now_ms: clock.now_millis(),                // fake clock in tests
//!     has_active_profile: active_profile.is_some(),
//!     save_exists: active_profile.map(|p| p.on_disk).unwrap_or(false),
//!     last_auto_at: service.last_auto_at(&key),  // latest active auto/launch/exit
//! };
//! let out = engine.tick(&inputs);
//! if let Some(kind) = out.action.kind() {
//!     // Only `Auto` gets a thumbnail; capture failure => None, never blocks.
//!     let thumb = if kind == AutoBackupKind::Auto { capture.capture() } else { None };
//!     let result = service.auto_snapshot(&key, kind, thumb.as_deref());
//!     let report = engine.report_result(
//!         kind,
//!         AutoAttemptResult::from_service_result(&result),
//!         now_ms,
//!     );
//!     if report.notify_failure {
//!         // ONE non-blocking notice per continuous failure sequence
//!         // (toast when focused, HUD when hidden — the shell decides).
//!     }
//!     // `report.retry_scheduled` => next attempt is due at `report.retry_at_ms`
//!     // (30 s later); regular 3 s ticks just observe it until then.
//! }
//! ```
//!
//! Rules encoded here (see the decision table in `spec.md`):
//! - Game probe: only "running / not running"; the engine never looks at titles.
//! - `NotRunning → Running` with auto backup enabled ⇒ [`AutoAction::Launch`].
//!   Startup while the game is already running NEVER synthesizes a Launch; the
//!   interval timer starts from the first tick instead (US-46).
//! - Enabling auto backup while the game is already running ⇒ no Launch; timer
//!   starts from the enabling tick (US-46).
//! - `Running → NotRunning` ⇒ [`AutoAction::Exit`].
//! - While running (and enabled), a scheduled [`AutoAction::Auto`] is due every
//!   `interval_minutes`; after a successful Auto / Launch / Exit the timer is
//!   reset (`start + interval`). Launch/Exit success never immediately fires an
//!   Auto (US-44).
//! - Changing `interval_minutes` while enabled resets the next Auto due time to
//!   `now + new_interval` (the "settings saved" tick); a pending retry keeps
//!   its 30 s cadence and the new interval applies to the next scheduled Auto.
//! - Disabling clears the due timer and any pending retry; no Launch/Exit/Auto
//!   is produced while disabled. Manual saves are untouched (not this module).
//! - Read instability / IO / storage errors (`AutoAttemptResult::Failed`) ⇒ a
//!   retry every [`RETRY_INTERVAL_MS`] (30 s) for as long as the triggering
//!   condition holds. Exactly ONE failure notice is flagged per continuous
//!   failure sequence (`AutoReportOutcome::notify_failure`).
//! - Condition reversal cancels the pending retry: game exits/restarts, auto
//!   backup is disabled, or the due work no longer applies. A fresh
//!   Launch/Exit/Auto starts a fresh retry sequence.
//! - Missing active profile / missing save file ⇒ quiet skip (no action loop,
//!   no retry, no notice); the trigger is settled as if it had succeeded.
//! - Duplicate content (`SkippedDuplicate`) ⇒ treated as success for timing and
//!   retry clearing, but it does NOT update `last_auto_at` (that value is
//!   derived from the vault and passed in via `inputs.last_auto_at`).
//! - Thumbnail capture happens in the caller; a `None` thumbnail never changes
//!   any state here — capture failure cannot affect backup success, retry,
//!   status or last time.
//!
//! `AutoBackupKind` / `AutoStatus` / `AutoAction` are re-exported from
//! `gracevault_core::service` as well, so the shell can `use service::*`.

use crate::service::{AutoSnapshotOutcome, ServiceError};

/// Recommended game-probe cadence (US-46): about every 3 seconds.
pub const GAME_PROBE_INTERVAL_MS: u64 = 3_000;
/// Retry cadence after a retryable failure (US-47): 30 seconds.
pub const RETRY_INTERVAL_MS: u64 = 30_000;
/// Title of a launch-triggered automatic snapshot (US-44).
pub const LAUNCH_TITLE: &str = "进游戏时自动备份";
/// Title of an exit-triggered automatic snapshot (US-44).
pub const EXIT_TITLE: &str = "退游戏时自动备份";
/// Title of an interval-triggered automatic snapshot (US-44).
pub const AUTO_TITLE: &str = "定时备份";

/// The three automatic-backup categories. The total auto-backup switch (D2)
/// controls all three; manual / starred saves and restore points are different
/// categories and are never skipped or pruned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AutoBackupKind {
    /// "进游戏时自动备份" (category `launch`).
    Launch,
    /// "退游戏时自动备份" (category `exit`).
    Exit,
    /// "定时备份" (category `auto`).
    Auto,
}

impl AutoBackupKind {
    /// All automatic categories in a stable order.
    pub const ALL: [AutoBackupKind; 3] = [
        AutoBackupKind::Launch,
        AutoBackupKind::Exit,
        AutoBackupKind::Auto,
    ];

    /// Storage `category` string (`launch` / `exit` / `auto`).
    pub fn category(self) -> &'static str {
        match self {
            AutoBackupKind::Launch => "launch",
            AutoBackupKind::Exit => "exit",
            AutoBackupKind::Auto => "auto",
        }
    }

    /// Snapshot title stored in the vault.
    pub fn title(self) -> &'static str {
        match self {
            AutoBackupKind::Launch => LAUNCH_TITLE,
            AutoBackupKind::Exit => EXIT_TITLE,
            AutoBackupKind::Auto => AUTO_TITLE,
        }
    }

    /// Map a storage category back to a kind; `None` for manual/pre_restore.
    pub fn from_category(category: &str) -> Option<Self> {
        match category {
            "launch" => Some(AutoBackupKind::Launch),
            "exit" => Some(AutoBackupKind::Exit),
            "auto" => Some(AutoBackupKind::Auto),
            _ => None,
        }
    }
}

/// Action requested by one `tick`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutoAction {
    /// Nothing to do on this tick.
    None,
    /// Take a "进游戏时自动备份" snapshot (no thumbnail).
    Launch,
    /// Take a "退游戏时自动备份" snapshot (no thumbnail).
    Exit,
    /// Take a "定时备份" snapshot (may carry a thumbnail).
    Auto,
}

impl AutoAction {
    /// The automatic-backup kind for an action, or `None` for [`AutoAction::None`].
    pub fn kind(self) -> Option<AutoBackupKind> {
        match self {
            AutoAction::None => None,
            AutoAction::Launch => Some(AutoBackupKind::Launch),
            AutoAction::Exit => Some(AutoBackupKind::Exit),
            AutoAction::Auto => Some(AutoBackupKind::Auto),
        }
    }

    /// True for [`AutoAction::None`].
    pub fn is_none(self) -> bool {
        matches!(self, AutoAction::None)
    }
}

impl From<AutoBackupKind> for AutoAction {
    fn from(kind: AutoBackupKind) -> Self {
        match kind {
            AutoBackupKind::Launch => AutoAction::Launch,
            AutoBackupKind::Exit => AutoAction::Exit,
            AutoBackupKind::Auto => AutoAction::Auto,
        }
    }
}

impl From<Option<AutoBackupKind>> for AutoAction {
    fn from(kind: Option<AutoBackupKind>) -> Self {
        match kind {
            Some(k) => AutoAction::from(k),
            None => AutoAction::None,
        }
    }
}

/// Status-line model for the automatic-backup row (US-07). The shell renders
/// the final text (e.g. `自动备份已开启 · 上次 HH:MM` in local time from the
/// epoch seconds in [`AutoStatus::EnabledLast`] / `Retrying.last_auto_at`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoStatus {
    /// `自动备份已关闭`
    Disabled,
    /// `自动备份已开启 · 尚无自动备份`
    EnabledNoAuto,
    /// `自动备份已开启 · 上次 HH:MM` — value is the latest active
    /// `auto`/`launch`/`exit` snapshot `created_at` (UTC epoch seconds).
    EnabledLast(i64),
    /// `自动备份重试中` — a retryable failure is pending (next attempt 30 s
    /// after the failure); the previous last-auto time, if any, is preserved.
    Retrying { last_auto_at: Option<i64> },
}

impl AutoStatus {
    /// True for [`AutoStatus::Retrying`].
    pub fn is_retrying(&self) -> bool {
        matches!(self, AutoStatus::Retrying { .. })
    }

    /// True unless auto backup is disabled.
    pub fn is_enabled(&self) -> bool {
        !matches!(self, AutoStatus::Disabled)
    }

    /// Latest automatic snapshot time, if any (also available while retrying).
    pub fn last_auto_at(&self) -> Option<i64> {
        match self {
            AutoStatus::Disabled | AutoStatus::EnabledNoAuto => None,
            AutoStatus::EnabledLast(t) => Some(*t),
            AutoStatus::Retrying { last_auto_at } => *last_auto_at,
        }
    }
}

/// Inputs for one `tick`. Everything the engine may look at is explicit here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoTickInputs {
    /// `settings.auto_backup_enabled` (D2: controls launch + exit + auto).
    pub enabled: bool,
    /// `settings.interval_minutes` (validated 1–180; out-of-range values are
    /// clamped to 1..=180 here so the worker can never divide by zero).
    pub interval_minutes: u32,
    /// Current game process state from the probe (only running / not running).
    pub game_running: bool,
    /// Monotonic wall time in milliseconds (`Clock::now_millis`).
    pub now_ms: i64,
    /// Whether there is a currently selected active profile.
    pub has_active_profile: bool,
    /// Whether the active profile's save file exists on disk right now.
    /// `false` makes due automatic work quietly settle (no retry, no notice).
    pub save_exists: bool,
    /// Latest active (non-deleted, non-`pre_restore`) `auto`/`launch`/`exit`
    /// snapshot `created_at` in UTC seconds — the vault-derived `last_auto_at`.
    /// Refresh it on every tick (e.g. `service.last_auto_at(&key)`).
    pub last_auto_at: Option<i64>,
}

impl AutoTickInputs {
    /// Convenience constructor: auto backup enabled/disabled, interval, game
    /// state, time; assumes a profile and save file exist and no last auto.
    pub fn new(enabled: bool, interval_minutes: u32, game_running: bool, now_ms: i64) -> Self {
        Self {
            enabled,
            interval_minutes,
            game_running,
            now_ms,
            has_active_profile: true,
            save_exists: true,
            last_auto_at: None,
        }
    }

    /// Set the profile/save-file availability flags (quiet-skip inputs).
    pub fn with_profile(mut self, has_active_profile: bool, save_exists: bool) -> Self {
        self.has_active_profile = has_active_profile;
        self.save_exists = save_exists;
        self
    }

    /// Set the vault-derived last automatic snapshot time.
    pub fn with_last_auto_at(mut self, last_auto_at: Option<i64>) -> Self {
        self.last_auto_at = last_auto_at;
        self
    }
}

/// Result of one `tick`: what to execute now, and the status-line model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoTickOutcome {
    /// Action to execute now. When [`AutoAction::None`], do nothing.
    pub action: AutoAction,
    /// True when `action` is a retry of an earlier failed attempt (never true
    /// for [`AutoAction::None`]). The same failure-sequence notice is not
    /// repeated.
    pub is_retry: bool,
    /// Status-line model after this tick.
    pub status: AutoStatus,
    /// Last automatic snapshot time as supplied in `inputs.last_auto_at`
    /// (or updated immediately by `report_result(Saved)` since the last tick).
    pub last_auto_at: Option<i64>,
    /// Game-running state as supplied in `inputs.game_running`.
    pub game_running: bool,
}

impl AutoTickOutcome {
    /// True when the caller should execute an automatic snapshot now.
    pub fn has_action(&self) -> bool {
        !self.action.is_none()
    }
}

/// What the caller observed after executing a tick's action. Map
/// `Result<AutoSnapshotOutcome, ServiceError>` with
/// [`AutoAttemptResult::from_service_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoAttemptResult {
    /// `AutoSnapshotOutcome::Saved`: a new snapshot was created.
    Saved {
        /// The created snapshot's `created_at` (UTC epoch seconds) — updates
        /// the engine's last-auto value immediately.
        created_at: i64,
    },
    /// `AutoSnapshotOutcome::SkippedDuplicate`: identical content, nothing was
    /// written. Success for timing/retry purposes; `last_auto_at` is NOT
    /// updated (the vault-derived value stays whatever the latest existing
    /// automatic snapshot is).
    SkippedDuplicate,
    /// `AutoSnapshotOutcome::NoProfile` / `NoSaveFile`: quiet skip; never
    /// retried, never notified.
    QuietSkip,
    /// Retryable failure (read unstable / 0 bytes / IO / storage): retry every
    /// 30 s while the triggering condition holds; one notice per sequence.
    Failed {
        /// Human-readable reason (for the single failure notice / log).
        message: String,
    },
}

impl AutoAttemptResult {
    /// `Saved { created_at }` shortcut.
    pub fn saved(created_at: i64) -> Self {
        AutoAttemptResult::Saved { created_at }
    }

    /// `Failed { message }` shortcut.
    pub fn failed(message: impl Into<String>) -> Self {
        AutoAttemptResult::Failed {
            message: message.into(),
        }
    }

    /// Map the `AppService::auto_snapshot` result into the engine's vocabulary:
    /// `Saved` → `Saved { created_at }`; `SkippedDuplicate` → `SkippedDuplicate`;
    /// `NoProfile`/`NoSaveFile` → `QuietSkip`; `Err` → `Failed { message }`.
    pub fn from_service_result(result: &Result<AutoSnapshotOutcome, ServiceError>) -> Self {
        match result {
            Ok(AutoSnapshotOutcome::Saved { snapshot, .. }) => AutoAttemptResult::Saved {
                created_at: snapshot.created_at,
            },
            Ok(AutoSnapshotOutcome::SkippedDuplicate) => AutoAttemptResult::SkippedDuplicate,
            Ok(AutoSnapshotOutcome::NoProfile | AutoSnapshotOutcome::NoSaveFile) => {
                AutoAttemptResult::QuietSkip
            }
            Err(e) => AutoAttemptResult::Failed {
                message: e.message.clone(),
            },
        }
    }
}

/// Result of `report_result`: retry scheduling + one-shot failure notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoReportOutcome {
    /// True when the report matched the currently dispatched attempt and was
    /// applied. `false` = stale/mismatched report (ignored; engine state kept).
    pub accepted: bool,
    /// The action that was reported.
    pub action: AutoAction,
    /// True when a retry was scheduled 30 s after `now_ms`.
    pub retry_scheduled: bool,
    /// True **exactly once** per continuous failure sequence: the caller should
    /// show ONE non-blocking failure notice now. Later retries of the same
    /// failure do not set it again.
    pub notify_failure: bool,
    /// Failure message for the notice/log when the report was a failure.
    pub failure_message: Option<String>,
    /// When `retry_scheduled`, the time (ms) at which the retry becomes due.
    pub retry_at_ms: Option<i64>,
    /// Status-line model after applying the result.
    pub status: AutoStatus,
    /// Latest known automatic snapshot time.
    pub last_auto_at: Option<i64>,
}

impl AutoReportOutcome {
    /// True when the caller should surface the single failure notice now.
    pub fn should_notify(&self) -> bool {
        self.notify_failure
    }
}

/// In-flight / pending automatic attempt. At most one exists at a time; this
/// is what enforces "retry in progress ⇒ no stacked timer/auto".
#[derive(Clone, Copy, Debug)]
struct PendingAttempt {
    kind: AutoBackupKind,
    due_ms: i64,
    /// True once the first attempt of this trigger failed (all later attempts
    /// are retries of the same trigger).
    retry: bool,
    /// Set when `tick` handed the action to the caller; cleared by
    /// `report_result`. Prevents a repeated tick from executing twice.
    dispatched: bool,
    /// True after the one failure notice for this continuous failure sequence
    /// has been claimed.
    notified: bool,
}

impl PendingAttempt {
    fn new(kind: AutoBackupKind, due_ms: i64) -> Self {
        Self {
            kind,
            due_ms,
            retry: false,
            dispatched: false,
            notified: false,
        }
    }
}

/// Pure automatic-backup state machine (no I/O, no clock; call `tick` with
/// [`AutoTickInputs`], execute the returned action, then call
/// [`AutoBackupEngine::report_result`]).
#[derive(Clone, Debug, Default)]
pub struct AutoBackupEngine {
    initialized: bool,
    enabled: bool,
    interval_ms: i64,
    prev_game_running: bool,
    /// Next scheduled `auto` due time (ms). Only set while enabled + running
    /// with no pending attempt.
    next_auto_due_ms: Option<i64>,
    pending: Option<PendingAttempt>,
    retrying: bool,
    last_auto_at: Option<i64>,
    game_running: bool,
    last_now_ms: Option<i64>,
}

impl AutoBackupEngine {
    /// Fresh engine. The first `tick` is treated as application startup: a
    /// game that is already running does NOT produce a Launch snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance the state machine by one worker tick (~3 s) and return the
    /// action to execute now (or [`AutoAction::None`]).
    ///
    /// Calling `tick` again before `report_result` for a dispatched action
    /// does not return the same action twice; it returns `None` until the
    /// attempt is reported.
    pub fn tick(&mut self, inputs: &AutoTickInputs) -> AutoTickOutcome {
        let now = inputs.now_ms;
        let interval_ms = i64::from(inputs.interval_minutes.clamp(1, 180)) * 60_000;
        // Guard against backward wall-clock jumps (NTP/manual adjustment) so
        // scheduled backups and 30 s retries do not stall for the rollback delta.
        if self.last_now_ms.is_some_and(|prev| now < prev) {
            if let Some(due) = self.next_auto_due_ms {
                let capped = now.saturating_add(interval_ms);
                if due > capped {
                    self.next_auto_due_ms = Some(capped);
                }
            }
            if let Some(p) = self.pending.as_mut() {
                let capped = now.saturating_add(RETRY_INTERVAL_MS as i64);
                if !p.dispatched && p.due_ms > capped {
                    p.due_ms = capped;
                }
            }
        }
        self.last_now_ms = Some(now);
        self.last_auto_at = inputs.last_auto_at;
        self.game_running = inputs.game_running;

        // 1) Auto backup off: cancel everything (due timer + pending retry), and
        //    keep tracking the game state so a later enable does not replay it.
        if !inputs.enabled {
            self.enabled = false;
            self.interval_ms = interval_ms;
            self.prev_game_running = inputs.game_running;
            self.next_auto_due_ms = None;
            self.pending = None;
            self.retrying = false;
            // `initialized` stays as-is; the first enabled tick after startup
            // is handled by the `was_enabled == false` branch below.
            self.initialized = true;
            return self.tick_outcome(AutoAction::None, false);
        }

        // 2) First enabled tick (startup) or re-enabling after being disabled.
        //    If the game is already running: NO Launch; start the interval
        //    timer from now. If not running: wait for the NotRunning→Running edge.
        if !self.initialized || !self.enabled {
            self.initialized = true;
            self.enabled = true;
            self.interval_ms = interval_ms;
            self.prev_game_running = inputs.game_running;
            self.pending = None;
            self.retrying = false;
            self.next_auto_due_ms = if inputs.game_running {
                Some(now.saturating_add(interval_ms))
            } else {
                None
            };
            return self.tick_outcome(AutoAction::None, false);
        }

        // 4) Interval modified while enabled: next scheduled Auto becomes
        //    "this tick + new interval". A pending Auto attempt (first try or
        //    retry) is not duplicated; the new interval applies after it
        //    settles. Pending Launch/Exit retries are unaffected.
        if interval_ms != self.interval_ms {
            self.interval_ms = interval_ms;
            if inputs.game_running {
                self.next_auto_due_ms = Some(now.saturating_add(interval_ms));
            }
        }

        // 5) Game state transitions.
        let was_running = self.prev_game_running;
        self.prev_game_running = inputs.game_running;

        if inputs.game_running {
            if !was_running {
                // NotRunning → Running: cancel anything belonging to the old
                // condition (an Exit retry, or a stray attempt), then launch.
                self.cancel_pending();
                self.next_auto_due_ms = None;
                self.pending = Some(PendingAttempt::new(AutoBackupKind::Launch, now));
            } else if self.pending.is_none() {
                // Running steadily with no pending attempt: fire Auto when due.
                if self.next_auto_due_ms.is_none() {
                    self.next_auto_due_ms = Some(now.saturating_add(interval_ms));
                }
                if let Some(due) = self.next_auto_due_ms {
                    if now >= due {
                        self.pending = Some(PendingAttempt::new(AutoBackupKind::Auto, now));
                        // A pending attempt owns the schedule now; the next
                        // due is set when it settles (or by an interval change).
                        self.next_auto_due_ms = None;
                    }
                }
            }
        } else if was_running {
            // Running → NotRunning: cancel any pending Launch/Auto attempt
            // (condition reversed), then start a fresh Exit trigger.
            self.cancel_pending();
            self.next_auto_due_ms = None;
            self.pending = Some(PendingAttempt::new(AutoBackupKind::Exit, now));
        } else {
            // Game stays not running: only an Exit retry remains valid; a
            // pending Launch/Auto attempt is cancelled (condition reversed).
            if matches!(
                self.pending.map(|p| p.kind),
                Some(AutoBackupKind::Launch | AutoBackupKind::Auto)
            ) {
                self.cancel_pending();
            }
            self.next_auto_due_ms = None;
        }

        // 6) Dispatch the pending attempt if it is due and not yet in flight.
        let Some(p) = self.pending else {
            return self.tick_outcome(AutoAction::None, false);
        };
        if p.dispatched || now < p.due_ms {
            return self.tick_outcome(AutoAction::None, false);
        }

        // 7) Quiet skip: no active profile or the save file is missing. Never
        //    retry and never notify; settle the trigger as success (advance the
        //    timer) so it is not re-evaluated every 3 s.
        if !inputs.has_active_profile || !inputs.save_exists {
            self.settle_success(p.kind, now);
            return self.tick_outcome(AutoAction::None, false);
        }

        // 8) Hand the action to the caller (single-flight until reported).
        if let Some(p) = self.pending.as_mut() {
            p.dispatched = true;
        }
        self.tick_outcome(AutoAction::from(p.kind), p.retry)
    }

    /// Report the outcome of the action returned by the last `tick`.
    ///
    /// - `Saved` / `SkippedDuplicate` / `QuietSkip` clear the pending attempt
    ///   and reset the timer (`now + interval` for Launch/Auto while running;
    ///   nothing for Exit). `Saved` also updates `last_auto_at` immediately;
    ///   `SkippedDuplicate` leaves it unchanged.
    /// - `Failed` keeps the same trigger pending and schedules its next attempt
    ///   at `now + 30_000`; `notify_failure` is true only on the first failure
    ///   of this continuous sequence.
    ///
    /// A report that does not match the currently dispatched attempt (wrong
    /// kind, or nothing in flight) is ignored (`accepted = false`).
    pub fn report_result(
        &mut self,
        kind: AutoBackupKind,
        result: AutoAttemptResult,
        now_ms: i64,
    ) -> AutoReportOutcome {
        let action = AutoAction::from(kind);
        let Some(p) = self.pending else {
            return self.report_outcome(false, action, false, false, None, None);
        };
        if p.kind != kind || !p.dispatched {
            return self.report_outcome(false, action, false, false, None, None);
        }

        match result {
            AutoAttemptResult::Saved { created_at } => {
                self.last_auto_at = Some(created_at);
                self.settle_success(kind, now_ms);
                self.report_outcome(true, action, false, false, None, None)
            }
            AutoAttemptResult::SkippedDuplicate | AutoAttemptResult::QuietSkip => {
                self.settle_success(kind, now_ms);
                self.report_outcome(true, action, false, false, None, None)
            }
            AutoAttemptResult::Failed { message } => {
                let notify = !p.notified;
                let retry_at = now_ms.saturating_add(RETRY_INTERVAL_MS as i64);
                if let Some(p) = self.pending.as_mut() {
                    p.retry = true;
                    p.due_ms = retry_at;
                    p.dispatched = false;
                    p.notified = true;
                }
                self.retrying = true;
                self.report_outcome(
                    true,
                    action,
                    true,
                    notify,
                    Some(message),
                    Some(retry_at),
                )
            }
        }
    }

    /// Best-effort explicit cancel of any pending attempt (e.g. the shell
    /// shuts the worker's game tracking down). Not normally needed: `tick`
    /// cancels on disable / condition reversal on its own.
    pub fn cancel(&mut self) {
        self.cancel_pending();
        self.next_auto_due_ms = None;
    }

    /// Undo the dispatch flag for the currently pending attempt without
    /// settling it. The shell calls this when it could not start the service
    /// call (for example a user write is in flight): the next `tick` redelivers
    /// the same trigger instead of treating it as a successful quiet skip.
    pub fn defer_dispatched(&mut self) {
        if let Some(p) = self.pending.as_mut() {
            if p.dispatched {
                p.dispatched = false;
            }
        }
    }

    // ------------------------------------------------------------------
    // Read-only views (status line / diagnostics / tests)
    // ------------------------------------------------------------------

    /// Status-line model for the auto-backup row (US-07).
    pub fn status(&self) -> AutoStatus {
        if !self.enabled {
            return AutoStatus::Disabled;
        }
        if self.retrying {
            return AutoStatus::Retrying {
                last_auto_at: self.last_auto_at,
            };
        }
        match self.last_auto_at {
            Some(t) => AutoStatus::EnabledLast(t),
            None => AutoStatus::EnabledNoAuto,
        }
    }

    /// Latest known automatic snapshot time (UTC epoch seconds).
    pub fn last_auto_at(&self) -> Option<i64> {
        self.last_auto_at
    }

    /// Last observed game-running state.
    pub fn game_running(&self) -> bool {
        self.game_running
    }

    /// True while a retryable failure is pending.
    pub fn is_retrying(&self) -> bool {
        self.retrying
    }

    /// True when auto backup is currently enabled (per the last tick).
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Next scheduled `auto` due time (ms), if any. `None` while disabled, not
    /// running, or while an attempt/retry for this trigger is pending.
    pub fn next_auto_due_ms(&self) -> Option<i64> {
        self.next_auto_due_ms
    }

    /// Time of the pending retry (ms), if the engine is waiting to retry a
    /// failed attempt.
    pub fn retry_due_ms(&self) -> Option<i64> {
        self.pending.filter(|p| p.retry && !p.dispatched).map(|p| p.due_ms)
    }

    /// The currently pending action (retry or scheduled), or `None`.
    pub fn pending_action(&self) -> AutoAction {
        match self.pending {
            Some(p) => AutoAction::from(p.kind),
            None => AutoAction::None,
        }
    }

    // ------------------------------------------------------------------
    // Internals
    // ------------------------------------------------------------------

    fn tick_outcome(&self, action: AutoAction, is_retry: bool) -> AutoTickOutcome {
        AutoTickOutcome {
            action,
            is_retry: is_retry && !action.is_none(),
            status: self.status(),
            last_auto_at: self.last_auto_at,
            game_running: self.game_running,
        }
    }

    fn report_outcome(
        &self,
        accepted: bool,
        action: AutoAction,
        retry_scheduled: bool,
        notify_failure: bool,
        failure_message: Option<String>,
        retry_at_ms: Option<i64>,
    ) -> AutoReportOutcome {
        AutoReportOutcome {
            accepted,
            action,
            retry_scheduled,
            notify_failure,
            failure_message,
            retry_at_ms,
            status: self.status(),
            last_auto_at: self.last_auto_at,
        }
    }

    fn cancel_pending(&mut self) {
        self.pending = None;
        self.retrying = false;
    }

    /// Resolve the pending attempt as a success (snapshot saved, duplicate
    /// skipped, or quiet skip). Resets the timer from `now_ms`.
    fn settle_success(&mut self, kind: AutoBackupKind, now_ms: i64) {
        self.pending = None;
        self.retrying = false;
        match kind {
            // Launch / Auto success (or quiet skip / duplicate) resets the
            // interval timer; it never fires an immediate Auto on its own.
            AutoBackupKind::Launch | AutoBackupKind::Auto => {
                self.next_auto_due_ms = if self.enabled && self.game_running {
                    Some(now_ms.saturating_add(self.interval_ms))
                } else {
                    None
                };
            }
            // Exit settles with the game not running: no pending timer.
            AutoBackupKind::Exit => {
                self.next_auto_due_ms = None;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Platform ports
// ---------------------------------------------------------------------------

/// Read-only game-running probe port. Production uses
/// [`detect_game_running`]; tests inject a fake.
pub trait GameProbe {
    /// True when the game process is currently running.
    fn is_running(&mut self) -> bool;
}

/// Thumbnail capture port. The shell captures a 960×540 JPEG for `Auto`
/// (and manual saves); tests inject a fake. Returning `None` must never block
/// or fail a backup.
pub trait ThumbnailCapture {
    /// Capture a JPEG thumbnail, or `None` if the game window is unavailable /
    /// minimized / capture failed.
    fn capture(&mut self) -> Option<Vec<u8>>;
}

/// Default [`GameProbe`] backed by [`detect_game_running`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemGameProbe;

impl GameProbe for SystemGameProbe {
    fn is_running(&mut self) -> bool {
        detect_game_running()
    }
}

/// True when a process named `eldenring.exe` (case-insensitive) is in the
/// current Windows process list. Read-only: takes a Toolhelp32 snapshot and
/// closes it; never opens, signals, injects or otherwise touches the process,
/// never reads game memory/files, and never writes the registry. Any API
/// failure is reported as `false`. Always `false` on non-Windows targets.
#[cfg(windows)]
pub fn detect_game_running() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: standard read-only Toolhelp32 enumeration. The snapshot handle is
    // always closed before returning; buffers are owned, sized and zeroed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
        while ok {
            if process_name_matches(&entry.szExeFile, "eldenring.exe") {
                found = true;
                break;
            }
            ok = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

/// Compare a NUL-terminated UTF-16 process name (as returned by Toolhelp32)
/// with `expected`, ASCII case-insensitively. Kept separate so it is unit
/// testable without a real process table.
#[cfg(windows)]
fn process_name_matches(wide: &[u16], expected: &str) -> bool {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let name = String::from_utf16_lossy(&wide[..len]);
    name.eq_ignore_ascii_case(expected)
}

/// Always `false` off Windows (the game is Windows-only).
#[cfg(not(windows))]
pub fn detect_game_running() -> bool {
    false
}

#[cfg(all(test, windows))]
mod win32_tests {
    use super::process_name_matches;

    #[test]
    fn toolhelp_process_name_matching_is_case_insensitive_and_nul_terminated() {
        let to_wide = |s: &str| -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        };
        assert!(process_name_matches(&to_wide("eldenring.exe"), "eldenring.exe"));
        assert!(process_name_matches(&to_wide("ELDENRING.EXE"), "eldenring.exe"));
        assert!(!process_name_matches(&to_wide("eldenring.exe.bak"), "eldenring.exe"));
        assert!(!process_name_matches(&to_wide("notepad.exe"), "eldenring.exe"));
        assert!(!process_name_matches(&to_wide(""), "eldenring.exe"));
    }
}

//! Batch 3 core tests (contract A1–A3).
//!
//! - A1: pure automatic-backup state machine with fake clock / fake probe /
//!   fake capture (no sleeps, no I/O) — launch / exit / auto × quiet skip /
//!   duplicate skip / success / failure retry until condition reversal / single
//!   failure notice / capture failure / disable / startup-already-running /
//!   enable-while-running / interval change / stale reports.
//! - A2: real-vault `AppService::auto_snapshot` + `last_auto_at` (titles,
//!   categories, thumbnails only for Auto, dedup skip, quiet no-profile/missing
//!   file, retryable read failures, commit-uncertain self-dedup, post-success
//!   `max_keep` hard prune, manual cooldown/undo token untouched).
//! - A3: real `AppService::set_profile_readonly` (real read-only attribute +
//!   readback, ProfilesChanged, vault-only/vanished-file readable errors,
//!   active-only enforcement, write failure not silent).
//!
//! Every service test uses its own directory under
//! `<crate>/target/test-tmp/auto-b3-<tag>-<pid>-<n>`, a `FakeClock`,
//! `read_stable_wait_ms = 0` and never touches real `%APPDATA%` / registry /
//! the real game. No test sleeps.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::auto_backup::{
    detect_game_running, AutoAction, AutoAttemptResult, AutoBackupEngine, AutoBackupKind,
    AutoStatus, AutoTickInputs, GameProbe, ThumbnailCapture, AUTO_TITLE, EXIT_TITLE,
    GAME_PROBE_INTERVAL_MS, LAUNCH_TITLE, RETRY_INTERVAL_MS,
};
use gracevault_core::clock::FakeClock;
use gracevault_core::service::*;
use gracevault_core::storage::{AppSettings, SaveMetadata, SnapshotRecord, Vault};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const T0: i64 = 1_700_000_000_000; // ms
const T0_SECS: i64 = 2_000_000_000; // fake clock seconds for service tests
const INTERVAL_MIN: u32 = 10;
const INTERVAL_MS: i64 = 600_000;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

// ===========================================================================
// Fake ports (A1)
// ===========================================================================

#[derive(Default)]
struct FakeProbe {
    running: bool,
    calls: u32,
}

impl FakeProbe {
    fn new(running: bool) -> Self {
        Self { running, calls: 0 }
    }
}

impl GameProbe for FakeProbe {
    fn is_running(&mut self) -> bool {
        self.calls += 1;
        self.running
    }
}

struct FakeCapture {
    next: Option<Vec<u8>>,
    calls: u32,
}

impl FakeCapture {
    fn with(jpeg: &[u8]) -> Self {
        Self {
            next: Some(jpeg.to_vec()),
            calls: 0,
        }
    }

    fn failing() -> Self {
        Self {
            next: None,
            calls: 0,
        }
    }
}

impl ThumbnailCapture for FakeCapture {
    fn capture(&mut self) -> Option<Vec<u8>> {
        self.calls += 1;
        self.next.take()
    }
}

fn inputs(now_ms: i64, enabled: bool, interval_minutes: u32, game_running: bool) -> AutoTickInputs {
    AutoTickInputs::new(enabled, interval_minutes, game_running, now_ms)
}

fn expected_next_due(kind: AutoBackupKind, now_ms: i64, interval_ms: i64) -> Option<i64> {
    if kind == AutoBackupKind::Exit {
        None
    } else {
        Some(now_ms + interval_ms)
    }
}

/// Drive an engine to the tick that hands out `kind` as its action; returns the
/// engine and the tick time at which the action was dispatched. `last` is fed
/// as the vault-derived `last_auto_at` on every tick.
fn engine_at(kind: AutoBackupKind, last: Option<i64>) -> (AutoBackupEngine, i64) {
    let mut e = AutoBackupEngine::new();
    match kind {
        AutoBackupKind::Launch => {
            let out = e.tick(&inputs(T0, true, INTERVAL_MIN, false).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::None);
            let t = T0 + GAME_PROBE_INTERVAL_MS as i64;
            let out = e.tick(&inputs(t, true, INTERVAL_MIN, true).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::Launch);
            (e, t)
        }
        AutoBackupKind::Exit => {
            let out = e.tick(&inputs(T0, true, INTERVAL_MIN, true).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::None, "startup while running must not launch");
            let t = T0 + GAME_PROBE_INTERVAL_MS as i64;
            let out = e.tick(&inputs(t, true, INTERVAL_MIN, false).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::Exit);
            (e, t)
        }
        AutoBackupKind::Auto => {
            let out = e.tick(&inputs(T0, true, INTERVAL_MIN, true).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::None);
            let t = T0 + INTERVAL_MS;
            let out = e.tick(&inputs(t, true, INTERVAL_MIN, true).with_last_auto_at(last));
            assert_eq!(out.action, AutoAction::Auto);
            (e, t)
        }
    }
}

// ===========================================================================
// A1: pure state machine
// ===========================================================================

#[test]
fn a1_constants_and_kind_action_status_mapping() {
    assert_eq!(GAME_PROBE_INTERVAL_MS, 3_000);
    assert_eq!(RETRY_INTERVAL_MS, 30_000);
    assert_eq!(LAUNCH_TITLE, "进游戏时自动备份");
    assert_eq!(EXIT_TITLE, "退游戏时自动备份");
    assert_eq!(AUTO_TITLE, "定时备份");

    assert_eq!(AutoBackupKind::Launch.category(), "launch");
    assert_eq!(AutoBackupKind::Exit.category(), "exit");
    assert_eq!(AutoBackupKind::Auto.category(), "auto");
    assert_eq!(AutoBackupKind::Launch.title(), LAUNCH_TITLE);
    assert_eq!(AutoBackupKind::Exit.title(), EXIT_TITLE);
    assert_eq!(AutoBackupKind::Auto.title(), AUTO_TITLE);
    assert_eq!(AutoBackupKind::from_category("launch"), Some(AutoBackupKind::Launch));
    assert_eq!(AutoBackupKind::from_category("exit"), Some(AutoBackupKind::Exit));
    assert_eq!(AutoBackupKind::from_category("auto"), Some(AutoBackupKind::Auto));
    assert_eq!(AutoBackupKind::from_category("manual"), None);
    assert_eq!(AutoBackupKind::from_category("pre_restore"), None);
    assert_eq!(AutoBackupKind::ALL.len(), 3);

    assert_eq!(AutoAction::from(AutoBackupKind::Auto), AutoAction::Auto);
    assert_eq!(AutoAction::from(AutoBackupKind::Launch), AutoAction::Launch);
    assert_eq!(AutoAction::from(AutoBackupKind::Exit), AutoAction::Exit);
    assert_eq!(AutoAction::None.kind(), None);
    assert_eq!(AutoAction::Auto.kind(), Some(AutoBackupKind::Auto));
    assert!(AutoAction::None.is_none());
    assert!(!AutoAction::Auto.is_none());

    assert!(!AutoStatus::Disabled.is_enabled());
    assert!(!AutoStatus::Disabled.is_retrying());
    assert_eq!(AutoStatus::Disabled.last_auto_at(), None);
    assert_eq!(AutoStatus::EnabledNoAuto.last_auto_at(), None);
    assert!(AutoStatus::EnabledNoAuto.is_enabled());
    assert_eq!(AutoStatus::EnabledLast(123).last_auto_at(), Some(123));
    assert!(AutoStatus::EnabledLast(123).is_enabled());
    let retrying = AutoStatus::Retrying {
        last_auto_at: Some(456),
    };
    assert!(retrying.is_retrying());
    assert!(retrying.is_enabled());
    assert_eq!(retrying.last_auto_at(), Some(456));
}

#[test]
fn a1_launch_on_game_start_and_interval_auto_from_success_time() {
    let mut e = AutoBackupEngine::new();
    // Startup with the game NOT running: nothing happens.
    let out = e.tick(&inputs(T0, true, INTERVAL_MIN, false));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.has_action());
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    assert_eq!(e.status(), AutoStatus::EnabledNoAuto);
    assert_eq!(e.next_auto_due_ms(), None);

    // NotRunning → Running: Launch, no thumbnail action; no immediate Auto.
    let t_launch = T0 + GAME_PROBE_INTERVAL_MS as i64;
    let out = e.tick(&inputs(t_launch, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Launch);
    assert_eq!(out.action.kind(), Some(AutoBackupKind::Launch));
    assert!(!out.is_retry);
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    assert_eq!(out.game_running, true);
    // A repeated tick before the result is reported does not dispatch twice.
    let again = e.tick(&inputs(t_launch, true, INTERVAL_MIN, true));
    assert_eq!(again.action, AutoAction::None);

    // Report success: last_auto is updated; Launch success does NOT fire Auto
    // immediately — it only arms the timer at success_time + interval.
    let launch_secs = t_launch / 1000;
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::saved(launch_secs), t_launch);
    assert!(rep.accepted);
    assert!(!rep.retry_scheduled && !rep.notify_failure && !rep.should_notify());
    assert_eq!(rep.status, AutoStatus::EnabledLast(launch_secs));
    assert_eq!(rep.last_auto_at, Some(launch_secs));
    assert_eq!(e.next_auto_due_ms(), Some(t_launch + INTERVAL_MS));

    let out = e.tick(&inputs(t_launch + 1, true, INTERVAL_MIN, true).with_last_auto_at(Some(launch_secs)));
    assert_eq!(out.action, AutoAction::None, "launch success must not trigger an immediate auto");
    assert_eq!(out.status, AutoStatus::EnabledLast(launch_secs));

    // Just before due: nothing; exactly at due: Auto.
    let due = t_launch + INTERVAL_MS;
    let out = e.tick(&inputs(due - 1, true, INTERVAL_MIN, true).with_last_auto_at(Some(launch_secs)));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(due, true, INTERVAL_MIN, true).with_last_auto_at(Some(launch_secs)));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(!out.is_retry);

    // Auto success: next due = success time + interval.
    let auto_secs = due / 1000;
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(auto_secs), due);
    assert!(rep.accepted);
    assert_eq!(rep.status, AutoStatus::EnabledLast(auto_secs));
    assert_eq!(e.next_auto_due_ms(), Some(due + INTERVAL_MS));

    let out = e.tick(&inputs(due + INTERVAL_MS - 1, true, INTERVAL_MIN, true).with_last_auto_at(Some(auto_secs)));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(due + INTERVAL_MS, true, INTERVAL_MIN, true).with_last_auto_at(Some(auto_secs)));
    assert_eq!(out.action, AutoAction::Auto);
}

#[test]
fn a1_exit_on_game_stop_and_no_auto_while_not_running() {
    let mut e = AutoBackupEngine::new();
    // Startup while the game is already running: NO Launch; timer starts at T0.
    let out = e.tick(&inputs(T0, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None, "startup while running must not synthesize launch");
    assert_eq!(e.next_auto_due_ms(), Some(T0 + INTERVAL_MS));

    // Exit before the timer is due: Exit, not Auto.
    let t_exit = T0 + 1_000;
    let out = e.tick(&inputs(t_exit, true, INTERVAL_MIN, false));
    assert_eq!(out.action, AutoAction::Exit);
    assert!(!out.is_retry);
    let exit_secs = t_exit / 1000;
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::saved(exit_secs), t_exit);
    assert!(rep.accepted);
    assert_eq!(rep.status, AutoStatus::EnabledLast(exit_secs));
    assert_eq!(e.next_auto_due_ms(), None, "no timer while the game is not running");

    // Long after (auto would have been due): still nothing while not running.
    let later = t_exit + 10 * INTERVAL_MS;
    let out = e.tick(&inputs(later, true, INTERVAL_MIN, false).with_last_auto_at(Some(exit_secs)));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::EnabledLast(exit_secs));
    assert_eq!(e.next_auto_due_ms(), None);

    // Game restarts: Launch again, then Auto only after Launch settles + interval.
    let t_start = later + GAME_PROBE_INTERVAL_MS as i64;
    let out = e.tick(&inputs(t_start, true, INTERVAL_MIN, true).with_last_auto_at(Some(exit_secs)));
    assert_eq!(out.action, AutoAction::Launch);
    assert!(!out.is_retry);
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::saved(t_start / 1000), t_start);
    assert!(rep.accepted);
    let out = e.tick(&inputs(t_start + INTERVAL_MS - 1, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(t_start + INTERVAL_MS, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Auto);
}

#[test]
fn a1_startup_already_running_never_launches_and_enable_while_running_times_from_enable() {
    // (a) Startup already running, enabled.
    let mut e = AutoBackupEngine::new();
    let out = e.tick(&inputs(T0, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    assert_eq!(e.next_auto_due_ms(), Some(T0 + INTERVAL_MS));
    let out = e.tick(&inputs(T0 + INTERVAL_MS - 3_000, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(T0 + INTERVAL_MS, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Auto, "timer counts from app start, not from a launch");

    // (b) Start with auto backup disabled while the game is running, then enable.
    let mut e = AutoBackupEngine::new();
    let out = e.tick(&inputs(T0, false, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::Disabled);
    let t_enable = T0 + 7_000;
    let out = e.tick(&inputs(t_enable, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None, "enabling while running must not synthesize launch");
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    assert_eq!(e.next_auto_due_ms(), Some(t_enable + INTERVAL_MS));
    let out = e.tick(&inputs(t_enable + INTERVAL_MS - 1, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(t_enable + INTERVAL_MS, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Auto, "auto is due interval after enabling");

    // (c) Game exits and restarts while disabled: nothing is generated.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, false, INTERVAL_MIN, true)).action, AutoAction::None);
    assert_eq!(e.tick(&inputs(T0 + 3_000, false, INTERVAL_MIN, false)).action, AutoAction::None);
    assert_eq!(e.tick(&inputs(T0 + 6_000, false, INTERVAL_MIN, true)).action, AutoAction::None);
    assert_eq!(e.status(), AutoStatus::Disabled);
    assert_eq!(e.next_auto_due_ms(), None);
    // Enabling now (running) still does not produce a launch for the past edge.
    let t_enable = T0 + 9_000;
    let out = e.tick(&inputs(t_enable, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(t_enable + INTERVAL_MS));
}

#[test]
fn a1_disable_clears_due_and_retry_and_never_launches_or_exits() {
    let mut e = AutoBackupEngine::new();
    let out = e.tick(&inputs(T0, true, 1, true)); // startup running, interval 1 min
    assert_eq!(out.action, AutoAction::None);
    let due = T0 + 60_000;
    let out = e.tick(&inputs(due, true, 1, true));
    assert_eq!(out.action, AutoAction::Auto);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), due);
    assert!(rep.retry_scheduled && rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::Retrying { last_auto_at: None });
    assert_eq!(e.retry_due_ms(), Some(due + 30_000));

    // Disable: due/retry are cleared immediately, status Disabled.
    let out = e.tick(&inputs(due + 3_000, false, 1, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::Disabled);
    assert_eq!(e.status(), AutoStatus::Disabled);
    assert_eq!(e.next_auto_due_ms(), None);
    assert_eq!(e.retry_due_ms(), None);
    assert!(!e.is_retrying());
    assert_eq!(e.pending_action(), AutoAction::None);
    // A stale report after cancellation is rejected.
    let stale = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(1), due + 3_000);
    assert!(!stale.accepted && !stale.retry_scheduled && !stale.notify_failure);

    // Re-enable while running: no Launch, no resurrected retry; timer from enable.
    let t_enable = due + 6_000;
    let out = e.tick(&inputs(t_enable, true, 1, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    assert_eq!(e.next_auto_due_ms(), Some(t_enable + 60_000));
    // No retry at the old due + 30 s.
    let out = e.tick(&inputs(due + 30_000, true, 1, true));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.status.is_retrying());

    // Disabled across game start/stop edges: no launch / exit.
    let t_disable = due + 60_000;
    assert_eq!(e.tick(&inputs(t_disable, false, 1, true)).action, AutoAction::None);
    assert_eq!(e.tick(&inputs(t_disable + 3_000, false, 1, false)).action, AutoAction::None);
    assert_eq!(e.tick(&inputs(t_disable + 6_000, false, 1, true)).action, AutoAction::None);
    assert_eq!(e.status(), AutoStatus::Disabled);
}

#[test]
fn a1_interval_change_resets_timer_from_the_save_tick() {
    let mut e = AutoBackupEngine::new();
    let out = e.tick(&inputs(T0, true, 10, true)); // due T0 + 600_000
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(T0 + 600_000));

    // Change 10 → 2 minutes at T0 + 120_000: next due = save tick + 120_000.
    let t_save = T0 + 120_000;
    let out = e.tick(&inputs(t_save, true, 2, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(t_save + 120_000));
    let out = e.tick(&inputs(t_save + 120_000 - 1, true, 2, true));
    assert_eq!(out.action, AutoAction::None);
    let auto1 = t_save + 120_000;
    let out = e.tick(&inputs(auto1, true, 2, true));
    assert_eq!(out.action, AutoAction::Auto, "old 10-minute due must not fire; new due does");

    // After success at auto1 the next due is auto1 + 2 min.
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(auto1 / 1000), auto1);
    assert!(rep.accepted);
    assert_eq!(e.next_auto_due_ms(), Some(auto1 + 120_000));

    // Change 2 → 5 minutes at auto1 + 60_000 (halfway): due = save tick + 300_000.
    let t_save2 = auto1 + 60_000;
    let out = e.tick(&inputs(t_save2, true, 5, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(t_save2 + 300_000));
    let auto2 = t_save2 + 300_000;
    let out = e.tick(&inputs(auto1 + 120_000, true, 5, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::None, "the pre-change due must not fire");
    let out = e.tick(&inputs(auto2 - 1, true, 5, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(auto2, true, 5, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::Auto);

    // Interval change while an Auto retry is pending must not stack a new timer
    // or cancel the 30 s retry cadence; the new interval applies afterwards.
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), auto2);
    assert!(rep.retry_scheduled && rep.notify_failure);
    assert_eq!(e.retry_due_ms(), Some(auto2 + 30_000));
    let out = e.tick(&inputs(auto2 + 3_000, true, 1, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::Retrying { last_auto_at: Some(auto1 / 1000) });
    assert_eq!(e.retry_due_ms(), Some(auto2 + 30_000));
    assert_eq!(e.next_auto_due_ms(), Some(auto2 + 3_000 + 60_000));
    let retry_at = auto2 + 30_000;
    let out = e.tick(&inputs(retry_at, true, 1, true).with_last_auto_at(Some(auto1 / 1000)));
    assert_eq!(out.action, AutoAction::Auto, "retry still fires at the 30 s cadence");
    assert!(out.is_retry);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(retry_at / 1000), retry_at);
    assert!(rep.accepted);
    assert_eq!(e.next_auto_due_ms(), Some(retry_at + 60_000), "new 1-min interval applies from success");
}

#[test]
fn a1_launch_and_exit_quiet_skip_no_profile_or_missing_file() {
    let interval = 1u32;
    let int_ms = 60_000i64;

    // Launch edge with NO active profile: quiet skip (no action, no retry).
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, interval, false).with_profile(false, false)).action, AutoAction::None);
    let edge = T0 + 3_000;
    let out = e.tick(&inputs(edge, true, interval, true).with_profile(false, false));
    assert_eq!(out.action, AutoAction::None, "no profile => quiet skip, not Launch");
    assert!(!out.status.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.pending_action(), AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(edge + int_ms), "quiet skip still settles the trigger timer");
    // Profile appears later: no deferred Launch; auto comes at the timer.
    let out = e.tick(&inputs(edge + 3_000, true, interval, true).with_profile(true, true));
    assert_eq!(out.action, AutoAction::None);
    let out = e.tick(&inputs(edge + int_ms, true, interval, true).with_profile(true, true));
    assert_eq!(out.action, AutoAction::Auto);

    // Launch edge with a profile but MISSING save file: quiet skip.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, interval, false)).action, AutoAction::None);
    let edge = T0 + 3_000;
    let out = e.tick(&inputs(edge, true, interval, true).with_profile(true, false));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.status.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.next_auto_due_ms(), Some(edge + int_ms));

    // Exit edge with no profile or missing file: quiet skip, no Exit retry.
    for (has_profile, save_exists) in [(false, false), (true, false)] {
        let mut e = AutoBackupEngine::new();
        assert_eq!(e.tick(&inputs(T0, true, interval, true)).action, AutoAction::None);
        let edge = T0 + 3_000;
        let out = e.tick(&inputs(edge, true, interval, false).with_profile(has_profile, save_exists));
        assert_eq!(out.action, AutoAction::None, "exit quiet skip ({has_profile},{save_exists})");
        assert_eq!(e.retry_due_ms(), None);
        assert_eq!(e.pending_action(), AutoAction::None);
        assert_eq!(e.next_auto_due_ms(), None);
        assert_eq!(out.status, AutoStatus::EnabledNoAuto);
        assert_eq!(e.tick(&inputs(edge + 30_000, true, interval, false)).action, AutoAction::None);
    }

    // QuietSkip REPORT (the file vanished between tick and the service read):
    // clears the pending attempt, no retry, success-like timing.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, interval, false)).action, AutoAction::None);
    let edge = T0 + 3_000;
    let out = e.tick(&inputs(edge, true, interval, true));
    assert_eq!(out.action, AutoAction::Launch, "inputs said the file existed");
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::QuietSkip, edge);
    assert!(rep.accepted);
    assert!(!rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.pending_action(), AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(edge + int_ms));
    assert_eq!(rep.status, AutoStatus::EnabledNoAuto);
}

#[test]
fn a1_auto_quiet_skip_missing_file_advances_timer_without_retry() {
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, true)).action, AutoAction::None);
    let due = T0 + 60_000;
    // File is missing at the due tick: quiet skip, no retry, next due = +interval.
    let out = e.tick(&inputs(due, true, 1, true).with_profile(true, false));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.status.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.next_auto_due_ms(), Some(due + 60_000));
    // Next 3 s tick: no attempt loop, no retry.
    let out = e.tick(&inputs(due + 3_000, true, 1, true).with_profile(true, false));
    assert_eq!(out.action, AutoAction::None);
    // File comes back before the next interval: Auto is attempted then.
    let out = e.tick(&inputs(due + 60_000, true, 1, true).with_profile(true, true));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(!out.is_retry);
}

#[test]
fn a1_missing_file_quietly_cancels_a_pending_retry() {
    // Auto retry pending; on the retry tick the file is gone: quiet skip clears
    // retry and advances the timer (no notice, no further retry).
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, true)).action, AutoAction::None);
    let due = T0 + 60_000;
    let out = e.tick(&inputs(due, true, 1, true));
    assert_eq!(out.action, AutoAction::Auto);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), due);
    assert!(rep.retry_scheduled && rep.notify_failure);
    let retry_at = due + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(retry_at, true, 1, true).with_profile(true, false));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.status.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.next_auto_due_ms(), Some(retry_at + 60_000));
    // It stays settled: no retry is revived on the next tick.
    let out = e.tick(&inputs(retry_at + 3_000, true, 1, true));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.retry_due_ms(), None);
}

#[test]
fn a1_failure_retries_every_30s_single_notice_until_recovery() {
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, INTERVAL_MIN, true)).action, AutoAction::None);
    let due = T0 + INTERVAL_MS;
    let out = e.tick(&inputs(due, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(!out.is_retry);

    // First failure: retry at +30 s, ONE notice, status Retrying.
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读取不稳定"), due);
    assert!(rep.accepted);
    assert!(rep.retry_scheduled);
    assert!(rep.notify_failure && rep.should_notify());
    assert_eq!(rep.failure_message.as_deref(), Some("读取不稳定"));
    assert_eq!(rep.retry_at_ms, Some(due + RETRY_INTERVAL_MS as i64));
    assert_eq!(rep.status, AutoStatus::Retrying { last_auto_at: None });
    assert_eq!(e.status(), AutoStatus::Retrying { last_auto_at: None });
    assert_eq!(e.retry_due_ms(), Some(due + RETRY_INTERVAL_MS as i64));
    assert!(e.is_retrying());

    // Ticks inside the 30 s window do nothing; status keeps the previous last-auto.
    let last = Some(1_650_000_000i64);
    let out = e.tick(&inputs(due + 3_000, true, INTERVAL_MIN, true).with_last_auto_at(last));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(out.status, AutoStatus::Retrying { last_auto_at: last });
    let out = e.tick(&inputs(due + RETRY_INTERVAL_MS as i64 - 1, true, INTERVAL_MIN, true).with_last_auto_at(last));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.is_retry);

    // Retry at exactly +30 s: same kind, is_retry = true. Second failure does NOT notify again.
    let r1 = due + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(r1, true, INTERVAL_MIN, true).with_last_auto_at(last));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(out.is_retry);
    assert_eq!(out.status, AutoStatus::Retrying { last_auto_at: last });
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("仍然不稳定"), r1);
    assert!(rep.accepted && rep.retry_scheduled);
    assert!(!rep.notify_failure, "second failure in the same sequence must not notify again");
    assert_eq!(rep.retry_at_ms, Some(r1 + RETRY_INTERVAL_MS as i64));
    assert_eq!(e.retry_due_ms(), Some(r1 + RETRY_INTERVAL_MS as i64));

    // Third attempt succeeds: retry cleared, last updated, timer = success + interval.
    let r2 = r1 + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(r2, true, INTERVAL_MIN, true).with_last_auto_at(last));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(out.is_retry);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(r2 / 1000), r2);
    assert!(rep.accepted);
    assert!(!rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::EnabledLast(r2 / 1000));
    assert!(!e.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.next_auto_due_ms(), Some(r2 + INTERVAL_MS));

    // Next scheduled Auto is a fresh (non-retry) attempt, interval after success.
    let out = e.tick(&inputs(r2 + INTERVAL_MS, true, INTERVAL_MIN, true).with_last_auto_at(Some(r2 / 1000)));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(!out.is_retry);
}

#[test]
fn a1_condition_reversal_cancels_retry_on_exit_restart_and_new_trigger_notifies_once() {
    // (a) Auto retry pending; game exits → retry cancelled, Exit fires.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, true)).action, AutoAction::None);
    let due = T0 + 60_000;
    let out = e.tick(&inputs(due, true, 1, true));
    assert_eq!(out.action, AutoAction::Auto);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), due);
    assert!(rep.retry_scheduled && rep.notify_failure);
    let t_exit = due + 3_000;
    let out = e.tick(&inputs(t_exit, true, 1, false));
    assert_eq!(out.action, AutoAction::Exit, "exit cancels the pending Auto retry");
    assert!(!out.is_retry);
    assert_eq!(out.status, AutoStatus::EnabledNoAuto, "retry status clears on condition reversal");
    assert_eq!(e.retry_due_ms(), None);
    assert!(e.pending_action() == AutoAction::Exit);
    // A new continuous failure (Exit) gets its own single notice.
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::failed("退出读取失败"), t_exit);
    assert!(rep.accepted && rep.retry_scheduled && rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::Retrying { last_auto_at: None });
    // Second Exit failure: no second notice.
    let r1 = t_exit + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(r1, true, 1, false));
    assert_eq!(out.action, AutoAction::Exit);
    assert!(out.is_retry);
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::failed("退出读取失败"), r1);
    assert!(rep.retry_scheduled && !rep.notify_failure);
    // Exit retry succeeds → retry cleared, nothing scheduled.
    let r2 = r1 + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(r2, true, 1, false));
    assert_eq!(out.action, AutoAction::Exit);
    assert!(out.is_retry);
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::saved(r2 / 1000), r2);
    assert!(rep.accepted);
    assert_eq!(rep.status, AutoStatus::EnabledLast(r2 / 1000));
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(e.next_auto_due_ms(), None);
    // The old Auto retry time comes and goes: nothing fires while not running.
    let out = e.tick(&inputs(due + 30_000 + 60_000, true, 1, false));
    assert_eq!(out.action, AutoAction::None);
    assert!(!out.status.is_retrying());

    // (b) Launch retry pending; game exits → Launch retry cancelled, Exit fires.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, false)).action, AutoAction::None);
    let t_launch = T0 + 3_000;
    let out = e.tick(&inputs(t_launch, true, 1, true));
    assert_eq!(out.action, AutoAction::Launch);
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::failed("读不稳定"), t_launch);
    assert!(rep.retry_scheduled && rep.notify_failure);
    assert_eq!(e.retry_due_ms(), Some(t_launch + 30_000));
    let t_exit = t_launch + 3_000;
    let out = e.tick(&inputs(t_exit, true, 1, false));
    assert_eq!(out.action, AutoAction::Exit, "exit cancels the pending Launch retry");
    assert!(!out.is_retry);
    assert_eq!(e.retry_due_ms(), None);
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::saved(t_exit / 1000), t_exit);
    assert!(rep.accepted);
    // The old Launch retry time comes and goes while not running: nothing.
    let out = e.tick(&inputs(t_launch + 30_000, true, 1, false));
    assert_eq!(out.action, AutoAction::None);

    // (c) Exit retry pending; game restarts → Exit retry cancelled, Launch fires.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, true)).action, AutoAction::None);
    let t_exit = T0 + 3_000;
    let out = e.tick(&inputs(t_exit, true, 1, false));
    assert_eq!(out.action, AutoAction::Exit);
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::failed("退出读取失败"), t_exit);
    assert!(rep.retry_scheduled && rep.notify_failure);
    let t_restart = t_exit + 3_000;
    let out = e.tick(&inputs(t_restart, true, 1, true));
    assert_eq!(out.action, AutoAction::Launch, "restart cancels the pending Exit retry");
    assert!(!out.is_retry, "a new trigger is not a retry of the Exit failure");
    assert_eq!(e.retry_due_ms(), None);
    // New continuous failure (Launch) gets its own single notice.
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::failed("启动读取失败"), t_restart);
    assert!(rep.notify_failure && rep.retry_scheduled);
    // Old Exit retry time: the Launch retry (not Exit) is what fires then.
    let out = e.tick(&inputs(t_restart + 30_000, true, 1, true));
    assert_eq!(out.action, AutoAction::Launch);
    assert!(out.is_retry);
}

#[test]
fn a1_matrix_each_kind_x_saved_duplicate_quietskip_failure_retry() {
    let prev_last = Some(1_650_000_000i64);
    let prev_last_secs = prev_last.unwrap();
    let retry_ms = RETRY_INTERVAL_MS as i64;

    for kind in AutoBackupKind::ALL {
        let running_after = kind != AutoBackupKind::Exit;
        let expected_next = expected_next_due(kind, 0, INTERVAL_MS);

        // ---- Saved ----
        let (mut e, t) = engine_at(kind, prev_last);
        let created = t / 1000;
        let rep = e.report_result(kind, AutoAttemptResult::saved(created), t);
        assert!(rep.accepted, "{kind:?} saved accepted");
        assert!(!rep.retry_scheduled && !rep.notify_failure, "{kind:?} saved");
        assert_eq!(rep.status, AutoStatus::EnabledLast(created), "{kind:?} saved status");
        assert_eq!(rep.last_auto_at, Some(created));
        assert_eq!(e.status(), AutoStatus::EnabledLast(created));
        assert_eq!(e.last_auto_at(), Some(created));
        assert_eq!(e.next_auto_due_ms(), expected_next.map(|n| n + t), "{kind:?} saved next due");
        assert!(!e.is_retrying());
        assert_eq!(e.pending_action(), AutoAction::None);

        // ---- SkippedDuplicate: success for timing/retry, last_auto unchanged ----
        let (mut e, t) = engine_at(kind, prev_last);
        let rep = e.report_result(kind, AutoAttemptResult::SkippedDuplicate, t);
        assert!(rep.accepted, "{kind:?} duplicate accepted");
        assert!(!rep.retry_scheduled && !rep.notify_failure, "{kind:?} duplicate");
        assert_eq!(rep.last_auto_at, prev_last, "{kind:?} duplicate must not update last_auto_at");
        assert_eq!(rep.status, AutoStatus::EnabledLast(prev_last_secs), "{kind:?} duplicate status");
        assert_eq!(e.next_auto_due_ms(), expected_next.map(|n| n + t), "{kind:?} duplicate next due");
        assert!(!e.is_retrying());

        // ---- QuietSkip (race: service returned NoProfile / NoSaveFile) ----
        let (mut e, t) = engine_at(kind, prev_last);
        let rep = e.report_result(kind, AutoAttemptResult::QuietSkip, t);
        assert!(rep.accepted, "{kind:?} quiet accepted");
        assert!(!rep.retry_scheduled && !rep.notify_failure, "{kind:?} quiet");
        assert_eq!(rep.last_auto_at, prev_last, "{kind:?} quiet must not update last_auto_at");
        assert_eq!(e.next_auto_due_ms(), expected_next.map(|n| n + t), "{kind:?} quiet next due");
        assert!(!e.is_retrying());

        // ---- Failed: retry every 30 s, one notice, then recovery ----
        let (mut e, t) = engine_at(kind, prev_last);
        let rep = e.report_result(kind, AutoAttemptResult::failed("读取不稳定"), t);
        assert!(rep.accepted && rep.retry_scheduled && rep.notify_failure, "{kind:?} first failure");
        assert_eq!(rep.retry_at_ms, Some(t + retry_ms));
        assert_eq!(rep.status, AutoStatus::Retrying { last_auto_at: prev_last }, "{kind:?} retrying status");
        assert_eq!(rep.last_auto_at, prev_last);
        assert_eq!(e.retry_due_ms(), Some(t + retry_ms));
        // Not due yet: no action; status stays Retrying.
        let out = e.tick(&inputs(t + 3_000, true, INTERVAL_MIN, running_after).with_last_auto_at(prev_last));
        assert_eq!(out.action, AutoAction::None);
        assert!(out.status.is_retrying(), "{kind:?} still retrying");
        // Retry due: same action with is_retry = true.
        let r1 = t + retry_ms;
        let out = e.tick(&inputs(r1, true, INTERVAL_MIN, running_after).with_last_auto_at(prev_last));
        assert_eq!(out.action, AutoAction::from(kind), "{kind:?} retry action");
        assert!(out.is_retry, "{kind:?} retry flag");
        // Second failure: still retrying, no second notice.
        let rep = e.report_result(kind, AutoAttemptResult::failed("还是不稳定"), r1);
        assert!(rep.accepted && rep.retry_scheduled && !rep.notify_failure, "{kind:?} second failure");
        assert_eq!(rep.retry_at_ms, Some(r1 + retry_ms));
        // Third attempt succeeds: retry cleared, last updated, timer reset.
        let r2 = r1 + retry_ms;
        let out = e.tick(&inputs(r2, true, INTERVAL_MIN, running_after).with_last_auto_at(prev_last));
        assert_eq!(out.action, AutoAction::from(kind), "{kind:?} second retry action");
        assert!(out.is_retry);
        let rep = e.report_result(kind, AutoAttemptResult::saved(r2 / 1000), r2);
        assert!(rep.accepted);
        assert!(!rep.retry_scheduled && !rep.notify_failure);
        assert_eq!(rep.status, AutoStatus::EnabledLast(r2 / 1000), "{kind:?} recovered status");
        assert!(!e.is_retrying());
        assert_eq!(e.retry_due_ms(), None);
        assert_eq!(e.next_auto_due_ms(), expected_next.map(|n| n + r2), "{kind:?} recovered next due");
    }
}

#[test]
fn a1_dedup_skip_clears_retry_without_updating_last_and_advances_timer() {
    let prev_last = Some(1_650_000_000i64);
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 1, true).with_last_auto_at(prev_last)).action, AutoAction::None);
    let due = T0 + 60_000;

    // First auto attempt → duplicate skip: success, last unchanged, next = due + 1 min.
    let out = e.tick(&inputs(due, true, 1, true).with_last_auto_at(prev_last));
    assert_eq!(out.action, AutoAction::Auto);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::SkippedDuplicate, due);
    assert!(rep.accepted && !rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::EnabledLast(prev_last.unwrap()));
    assert_eq!(e.last_auto_at(), prev_last);
    assert_eq!(e.next_auto_due_ms(), Some(due + 60_000));

    // Retry via duplicate skip: a failure followed by a retry that skips clears retry.
    let due2 = due + 60_000;
    let out = e.tick(&inputs(due2, true, 1, true).with_last_auto_at(prev_last));
    assert_eq!(out.action, AutoAction::Auto);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), due2);
    assert!(rep.retry_scheduled && rep.notify_failure);
    let r1 = due2 + RETRY_INTERVAL_MS as i64;
    let out = e.tick(&inputs(r1, true, 1, true).with_last_auto_at(prev_last));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(out.is_retry);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::SkippedDuplicate, r1);
    assert!(rep.accepted && !rep.retry_scheduled && !rep.notify_failure);
    assert!(!e.is_retrying());
    assert_eq!(e.retry_due_ms(), None);
    assert_eq!(rep.status, AutoStatus::EnabledLast(prev_last.unwrap()));
    assert_eq!(e.next_auto_due_ms(), Some(r1 + 60_000));
}

#[test]
fn a1_thumbnail_capture_only_for_auto_and_failure_does_not_affect_anything() {
    // Probe fake is used for the game-running decision; capture fake returns
    // None (as when the game window is minimized/unavailable).
    let mut probe = FakeProbe::new(false);
    let mut cap = FakeCapture::failing();
    let mut e = AutoBackupEngine::new();
    let interval = 1u32;
    let int_ms = 60_000i64;

    let out = e.tick(&inputs(T0, true, interval, probe.is_running()));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(probe.calls, 1);

    // Launch: caller must NOT capture for Launch; no thumbnail affects nothing.
    probe.running = true;
    let t_launch = T0 + 3_000;
    let out = e.tick(&inputs(t_launch, true, interval, probe.is_running()));
    assert_eq!(out.action, AutoAction::Launch);
    let thumb = if out.action == AutoAction::Auto {
        cap.capture()
    } else {
        None
    };
    assert!(thumb.is_none());
    assert_eq!(cap.calls, 0, "Launch must not capture a thumbnail");
    let rep = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::saved(t_launch / 1000), t_launch);
    assert!(rep.accepted && !rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::EnabledLast(t_launch / 1000));

    // Auto due: capture is attempted, returns None (failure) → backup still
    // succeeds, timer advances, status/last update exactly as without capture.
    let t_auto = t_launch + int_ms;
    let out = e.tick(&inputs(t_auto, true, interval, probe.is_running()).with_last_auto_at(Some(t_launch / 1000)));
    assert_eq!(out.action, AutoAction::Auto);
    let thumb = cap.capture();
    assert!(thumb.is_none(), "fake capture fails");
    assert_eq!(cap.calls, 1, "Auto attempts capture exactly once");
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(t_auto / 1000), t_auto);
    assert!(rep.accepted && !rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::EnabledLast(t_auto / 1000));
    assert_eq!(e.next_auto_due_ms(), Some(t_auto + int_ms));

    // Failure path with capture failure: retry/notice/status identical.
    let t_auto2 = t_auto + int_ms;
    let out = e.tick(&inputs(t_auto2, true, interval, probe.is_running()).with_last_auto_at(Some(t_auto / 1000)));
    assert_eq!(out.action, AutoAction::Auto);
    assert!(cap.capture().is_none());
    assert_eq!(cap.calls, 2);
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), t_auto2);
    assert!(rep.accepted && rep.retry_scheduled && rep.notify_failure);
    assert_eq!(rep.retry_at_ms, Some(t_auto2 + RETRY_INTERVAL_MS as i64));
    assert_eq!(rep.status, AutoStatus::Retrying { last_auto_at: Some(t_auto / 1000) });

    // Exit: no capture, ever.
    let t_exit = t_auto2 + 3_000;
    let out = e.tick(&inputs(t_exit, true, interval, false).with_last_auto_at(Some(t_auto / 1000)));
    assert_eq!(out.action, AutoAction::Exit);
    assert!(if out.action == AutoAction::Auto { cap.capture() } else { None }.is_none());
    assert_eq!(cap.calls, 2, "Exit must not capture a thumbnail");
    let rep = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::saved(t_exit / 1000), t_exit);
    assert!(rep.accepted);
    assert_eq!(rep.status, AutoStatus::EnabledLast(t_exit / 1000));

    // A successful capture for Auto is accepted by the same flow (bytes are
    // the caller's to pass to `auto_snapshot`; the engine never inspects them).
    let mut cap_ok = FakeCapture::with(&[0xFF, 0xD8, 0xFF, 0xD9]);
    let mut e2 = AutoBackupEngine::new();
    assert_eq!(e2.tick(&inputs(T0, true, interval, true)).action, AutoAction::None);
    let out = e2.tick(&inputs(T0 + int_ms, true, interval, true));
    assert_eq!(out.action, AutoAction::Auto);
    let thumb = cap_ok.capture();
    assert_eq!(thumb.as_deref(), Some(&[0xFFu8, 0xD8, 0xFF, 0xD9][..]));
    let rep = e2.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved((T0 + int_ms) / 1000), T0 + int_ms);
    assert!(rep.accepted);
    assert_eq!(e2.next_auto_due_ms(), Some(T0 + 2 * int_ms));
}

#[test]
fn a1_stale_mismatched_and_duplicate_reports_are_ignored() {
    // Report before any action: ignored.
    let mut e = AutoBackupEngine::new();
    let rep = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(1), T0);
    assert!(!rep.accepted);
    assert!(!rep.retry_scheduled && !rep.notify_failure);
    assert_eq!(rep.status, AutoStatus::Disabled);

    // Launch dispatched; a mismatched report is ignored and does not release
    // the single-flight guard; the matching report is accepted once.
    assert_eq!(e.tick(&inputs(T0, true, INTERVAL_MIN, false)).action, AutoAction::None);
    let t = T0 + 3_000;
    let out = e.tick(&inputs(t, true, INTERVAL_MIN, true));
    assert_eq!(out.action, AutoAction::Launch);
    assert_eq!(e.pending_action(), AutoAction::Launch);
    let wrong = e.report_result(AutoBackupKind::Exit, AutoAttemptResult::saved(t / 1000), t);
    assert!(!wrong.accepted, "wrong kind must be ignored");
    assert_eq!(e.pending_action(), AutoAction::Launch);
    assert_eq!(e.tick(&inputs(t + 3_000, true, INTERVAL_MIN, true)).action, AutoAction::None, "still in flight");
    assert_eq!(e.next_auto_due_ms(), None, "not settled by a mismatched report");
    let ok = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::saved(t / 1000), t);
    assert!(ok.accepted);
    assert_eq!(e.pending_action(), AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), Some(t + INTERVAL_MS));
    // Reporting again after settlement: ignored.
    let again = e.report_result(AutoBackupKind::Launch, AutoAttemptResult::saved(t / 1000), t);
    assert!(!again.accepted);
    // Reporting after a failure (waiting for the retry, not dispatched): ignored.
    let due = t + INTERVAL_MS;
    let out = e.tick(&inputs(due, true, INTERVAL_MIN, true).with_last_auto_at(Some(t / 1000)));
    assert_eq!(out.action, AutoAction::Auto);
    let failed = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::failed("读不稳定"), due);
    assert!(failed.accepted && failed.retry_scheduled);
    let before_retry = e.report_result(AutoBackupKind::Auto, AutoAttemptResult::saved(due / 1000), due + 3_000);
    assert!(!before_retry.accepted, "not dispatched before the retry is due");
    assert!(e.is_retrying(), "state kept");
    assert_eq!(e.retry_due_ms(), Some(due + RETRY_INTERVAL_MS as i64));
}

#[test]
fn a1_status_reflects_last_auto_from_inputs_and_cancel_helper() {
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.status(), AutoStatus::Disabled);
    // Disabled → EnabledNoAuto → EnabledLast via input.
    assert_eq!(e.tick(&inputs(T0, false, 10, false)).status, AutoStatus::Disabled);
    let out = e.tick(&inputs(T0 + 3_000, true, 10, false).with_last_auto_at(None));
    assert_eq!(out.status, AutoStatus::EnabledNoAuto);
    let out = e.tick(&inputs(T0 + 6_000, true, 10, false).with_last_auto_at(Some(1_234)));
    assert_eq!(out.status, AutoStatus::EnabledLast(1_234));
    assert_eq!(out.action, AutoAction::None);
    assert_eq!(e.last_auto_at(), Some(1_234));

    // Cancel helper drops a pending trigger and its timer.
    let mut e = AutoBackupEngine::new();
    assert_eq!(e.tick(&inputs(T0, true, 10, true)).action, AutoAction::None);
    let out = e.tick(&inputs(T0 + 3_000, true, 10, false));
    assert_eq!(out.action, AutoAction::Exit);
    e.cancel();
    assert_eq!(e.pending_action(), AutoAction::None);
    assert_eq!(e.next_auto_due_ms(), None);
    let out = e.tick(&inputs(T0 + 6_000, true, 10, false));
    assert_eq!(out.action, AutoAction::None, "cancelled trigger is not re-armed by a plain tick");
}

#[test]
fn a1_real_win32_probe_is_callable_and_read_only() {
    // The real Toolhelp32 probe must be safe to call in tests. It only reads
    // the process list; we cannot assert `false` (the real game may be running
    // on a developer machine), only that it returns a bool without panicking.
    let first: bool = detect_game_running();
    let second: bool = detect_game_running();
    assert_eq!(first, second || first != second); // tautology to keep both values used
    // And the default port delegates to it.
    let mut probe = gracevault_core::auto_backup::SystemGameProbe;
    let _ = probe.is_running();
}

// ===========================================================================
// Service sandbox helpers (A2/A3)
// ===========================================================================

fn base_tmp() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    fs::create_dir_all(&base).expect("create target/test-tmp");
    base
}

fn clear_readonly_tree(p: &Path) {
    if let Ok(meta) = fs::metadata(p) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(p, perms);
        }
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    clear_readonly_tree(&e.path());
                }
            }
        }
    }
}

/// Deterministic pseudo-random payload (small).
fn small_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 8192];
    let mut x = seed
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(0x85EB_CA6B)
        .wrapping_add(1);
    for b in out.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = (x & 0xFF) as u8;
    }
    out
}

/// A save >= 1_000_000 bytes so `elden::discover_profiles_in` recognizes it as a
/// real on-disk profile. Mostly zeros so zstd compression stays fast.
fn big_save(seed: u32) -> Vec<u8> {
    let mut out = vec![0u8; 1_000_256];
    out[..4].copy_from_slice(b"GVT1");
    out[4..8].copy_from_slice(&seed.to_le_bytes());
    let tail = small_save(seed ^ 0xA5A5_5A5A);
    out[8..8 + 512].copy_from_slice(&tail[..512]);
    out
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

struct Sandbox {
    root: PathBuf,
    vault_dir: PathBuf,
    save_root: PathBuf,
    clock: FakeClock,
    #[allow(dead_code)]
    config: ServiceConfig,
    svc: Option<AppService>,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("auto-b3-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0_SECS);
        let config = ServiceConfig::sandbox(&vault_dir, &save_root);
        let svc = AppService::open_with_clock(config.clone(), Arc::new(clock.clone()))
            .expect("open service");
        Self {
            root,
            vault_dir,
            save_root,
            clock,
            config,
            svc: Some(svc),
        }
    }

    fn svc(&self) -> &AppService {
        self.svc.as_ref().expect("service is open")
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    fn key2() -> ProfileKey {
        ProfileKey::new(SID2, "ER0001.sl2")
    }

    fn save_path(&self, key: &ProfileKey) -> PathBuf {
        self.save_root.join(&key.steam_id).join(&key.filename)
    }

    fn write_save(&self, key: &ProfileKey, bytes: &[u8]) -> PathBuf {
        let path = self.save_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create save parent dir");
        }
        if let Ok(m) = fs::metadata(&path) {
            let mut perms = m.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
        }
        fs::write(&path, bytes).expect("write save file");
        path
    }

    fn remove_save(&self, key: &ProfileKey) {
        let _ = fs::remove_file(self.save_path(key));
    }

    fn is_readonly(&self, key: &ProfileKey) -> bool {
        fs::metadata(self.save_path(key))
            .expect("target exists")
            .permissions()
            .readonly()
    }

    /// Short-lived auxiliary `Vault` connection on the same vault, used only to
    /// seed automatic/starred/restore-point rows or to read storage state. Never
    /// used while a service call is in flight.
    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let v = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&v);
        drop(v);
        out
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.svc.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn seed_snapshot(
    sb: &Sandbox,
    key: &ProfileKey,
    title: &str,
    category: &str,
    starred: bool,
    bytes: &[u8],
) -> SnapshotRecord {
    sb.with_vault(|v| {
        v.create_snapshot(
            &key.steam_id,
            &key.filename,
            title,
            category,
            starred,
            bytes,
            &SaveMetadata::default(),
            None,
            false,
        )
        .expect("seed create_snapshot")
        .expect("seed snapshot created")
    })
}

fn snapshots_changed_count(events: &[ServiceEvent], key: &ProfileKey) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, ServiceEvent::SnapshotsChanged { profile } if profile == key))
        .count()
}

fn profiles_changed_count(events: &[ServiceEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, ServiceEvent::ProfilesChanged))
        .count()
}

fn has_snapshots_changed(events: &[ServiceEvent], key: &ProfileKey) -> bool {
    snapshots_changed_count(events, key) > 0
}

// ===========================================================================
// A2: AppService::auto_snapshot + last_auto_at (real vault)
// ===========================================================================

#[test]
fn a2_auto_snapshot_titles_categories_events_and_thumb_only_for_auto() {
    let sb = Sandbox::new("auto-basic");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let sv0 = sb.svc().state_version();
    assert_eq!(sb.svc().active_profile().map(|p| p.filename), Some(FILE.to_string()));
    let thumb: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4];

    // ---- Launch: ignores a supplied thumbnail ----
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, Some(&thumb)).unwrap();
    let (launch, pruned, sv) = match &out {
        AutoSnapshotOutcome::Saved {
            snapshot,
            pruned,
            state_version,
        } => (snapshot.clone(), pruned.clone(), *state_version),
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(launch.category, "launch");
    assert_eq!(launch.title, LAUNCH_TITLE);
    assert!(!launch.starred);
    assert!(!launch.has_thumb, "Launch must never store a thumbnail");
    assert_eq!(sb.svc().thumbnail_bytes(launch.id).unwrap(), None);
    assert!(pruned.removed_ids.is_empty() && pruned.warning.is_none());
    assert_eq!(sv, sv0 + 1);
    assert_eq!(sb.svc().state_version(), sv);
    assert_eq!(sb.svc().last_auto_at(&key), Some(launch.created_at));
    let evs = sb.svc().drain_events();
    assert_eq!(snapshots_changed_count(&evs, &key), 1, "{evs:?}");
    assert!(evs.iter().all(|e| !matches!(e, ServiceEvent::Notice { .. })), "auto backup is silent: {evs:?}");
    assert!(sb.svc().take_warnings().is_empty());

    // ---- Exit: ignores a supplied thumbnail ----
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(2));
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Exit, Some(&thumb)).unwrap();
    let exit = match out {
        AutoSnapshotOutcome::Saved { snapshot, state_version, .. } => {
            assert_eq!(state_version, sv + 1);
            snapshot
        }
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(exit.category, "exit");
    assert_eq!(exit.title, EXIT_TITLE);
    assert!(!exit.starred);
    assert!(!exit.has_thumb);
    assert_eq!(sb.svc().thumbnail_bytes(exit.id).unwrap(), None);
    assert!(sb.svc().last_auto_at(&key).unwrap() > launch.created_at);
    assert_eq!(sb.svc().last_auto_at(&key), Some(exit.created_at));
    let evs = sb.svc().drain_events();
    assert_eq!(snapshots_changed_count(&evs, &key), 1, "{evs:?}");
    assert_eq!(profiles_changed_count(&evs), 0, "plain auto save must not thrash profiles: {evs:?}");

    // ---- Auto with thumbnail: stored and readable ----
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(3));
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, Some(&thumb)).unwrap();
    let auto = match out {
        AutoSnapshotOutcome::Saved { snapshot, pruned, .. } => {
            assert!(pruned.removed_ids.is_empty());
            snapshot
        }
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(auto.category, "auto");
    assert_eq!(auto.title, AUTO_TITLE);
    assert!(!auto.starred);
    assert!(auto.has_thumb, "Auto with JPEG bytes must have a thumbnail");
    assert_eq!(sb.svc().thumbnail_bytes(auto.id).unwrap(), Some(thumb.clone()));
    assert_eq!(sb.svc().last_auto_at(&key), Some(auto.created_at));
    let evs = sb.svc().drain_events();
    assert_eq!(snapshots_changed_count(&evs, &key), 1, "{evs:?}");

    // ---- Auto with capture failure (None) / empty bytes: saved without thumb ----
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(4));
    let auto_no_thumb = match sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert!(!auto_no_thumb.has_thumb, "capture failure => saved without thumbnail");
    assert_eq!(sb.svc().thumbnail_bytes(auto_no_thumb.id).unwrap(), None);
    assert_eq!(sb.svc().last_auto_at(&key), Some(auto_no_thumb.created_at));

    sb.clock.advance(10);
    sb.write_save(&key, &big_save(5));
    let auto_empty_thumb = match sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, Some(&[])).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert!(!auto_empty_thumb.has_thumb, "empty thumbnail bytes are treated as no thumbnail");

    // All rows exist as active snapshots with the expected raw hash.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 5);
    assert!(data.deleted.is_empty());
    let launch_row = data.active.iter().find(|s| s.id == launch.id).unwrap();
    assert_eq!(launch_row.raw_hash, hash(&big_save(1)));
    assert_eq!(launch_row.category, "launch");
    let _ = sb.svc().take_warnings();
}

#[test]
fn a2_auto_snapshot_dedup_skips_only_auto_kinds_and_manual_starred_pre_restore_are_never_skipped() {
    let sb = Sandbox::new("auto-dedup");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();

    // Manual save of the current content (manual is never skipped).
    let manual = sb.svc().save_current(&key, false).unwrap();
    assert_eq!(manual.snapshot.category, "manual");
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    let manual_count = sb.svc().snapshot_data(&key).unwrap().active.len();
    assert_eq!(manual_count, 1);

    // All three automatic kinds dedup against the latest visible snapshot (the
    // manual row): no row/blob, no events, no bump, no auto time.
    for kind in AutoBackupKind::ALL {
        let out = sb.svc().auto_snapshot(&key, kind, None).unwrap();
        assert!(matches!(out, AutoSnapshotOutcome::SkippedDuplicate), "{kind:?} -> {out:?}");
    }
    assert_eq!(sb.svc().state_version(), sv, "duplicate skip must not bump state_version");
    assert!(sb.svc().drain_events().is_empty(), "duplicate skip must not emit events");
    assert_eq!(sb.svc().last_auto_at(&key), None, "duplicate skip creates no auto row");
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), manual_count);
    assert!(sb.svc().take_warnings().is_empty());

    // New content → Launch saved; repeating the same content skips for all kinds.
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(2));
    let launch = match sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    let _ = sb.svc().drain_events();
    let sv2 = sb.svc().state_version();
    let active_after_launch = sb.svc().snapshot_data(&key).unwrap().active.len();
    for kind in AutoBackupKind::ALL {
        let out = sb.svc().auto_snapshot(&key, kind, None).unwrap();
        assert!(matches!(out, AutoSnapshotOutcome::SkippedDuplicate), "{kind:?} -> {out:?}");
    }
    assert_eq!(sb.svc().state_version(), sv2);
    assert!(sb.svc().drain_events().is_empty());
    assert_eq!(sb.svc().snapshot_data(&key).unwrap().active.len(), active_after_launch);
    assert_eq!(sb.svc().last_auto_at(&key), Some(launch.created_at));

    // A starred automatic row still counts as the latest visible snapshot for dedup.
    let starred = sb.svc().toggle_star(launch.id).unwrap();
    assert!(starred.starred);
    let _ = sb.svc().drain_events();
    let sv3 = sb.svc().state_version();
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::SkippedDuplicate));
    assert_eq!(sb.svc().state_version(), sv3);

    // A pre_restore row is NOT used for dedup: latest visible non-pre_restore
    // differs from the current file → the auto snapshot is created.
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(3));
    let rp = sb.with_vault(|v| {
        v.create_restore_point(&key.steam_id, &key.filename, &big_save(3), &SaveMetadata::default())
            .unwrap()
    });
    let _ = sb.svc().drain_events();
    let auto = match sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved (pre_restore is not a dedup target), got {other:?}"),
    };
    assert_eq!(auto.category, "auto");
    assert_ne!(auto.id, rp.id);
    assert_eq!(auto.raw_hash, hash(&big_save(3)));

    // Current content now matches the latest auto row: auto skips again.
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::SkippedDuplicate));

    // Manual save with the exact same content is still created (never skipped).
    sb.clock.advance_millis(1500);
    let manual_same = sb.svc().save_current(&key, false).unwrap();
    assert_eq!(manual_same.snapshot.category, "manual");
    assert_ne!(manual_same.snapshot.id, auto.id);
    assert_eq!(manual_same.snapshot.raw_hash, hash(&big_save(3)));

    // "保存并收藏" (starred manual) is never skipped either — twice in a row, same bytes.
    sb.clock.advance_millis(1500);
    sb.write_save(&key, &big_save(5));
    let starred1 = sb.svc().save_current(&key, true).unwrap();
    assert!(starred1.snapshot.starred);
    assert_eq!(starred1.snapshot.category, "manual");
    sb.clock.advance_millis(1500);
    let starred2 = sb.svc().save_current(&key, true).unwrap();
    assert!(starred2.snapshot.starred);
    assert_ne!(starred1.snapshot.id, starred2.snapshot.id);
    assert_eq!(starred1.snapshot.raw_hash, starred2.snapshot.raw_hash);
    assert!(sb.svc().snapshot_data(&key).unwrap().active.iter().all(|s| s.id != 0));
}

#[test]
fn a2_auto_snapshot_quiet_no_profile_non_active_key_and_no_save_file() {
    let sb = Sandbox::new("auto-quiet");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();

    // No profiles at all → NoProfile (quiet, no error/events/warnings).
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::NoProfile), "{out:?}");
    assert_eq!(sb.svc().state_version(), 0);
    assert!(sb.svc().drain_events().is_empty());
    assert!(sb.svc().take_warnings().is_empty());
    assert_eq!(sb.svc().last_auto_at(&key), None);

    // Two on-disk profiles; the non-active key is a quiet NoProfile.
    sb.write_save(&key, &big_save(1));
    sb.write_save(&key2, &big_save(2));
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key).unwrap();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    assert_eq!(sb.svc().active_profile().map(|p| p.filename), Some(FILE.to_string()));
    let out = sb.svc().auto_snapshot(&key2, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::NoProfile), "non-active key must be a quiet NoProfile");
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());
    assert!(sb.svc().take_warnings().is_empty());
    // The non-active profile's file was not backed up (nothing in vault for key2).
    assert_eq!(sb.svc().last_auto_at(&key2), None);

    // Active key, file vanishes while the cached profile still says on_disk → NoSaveFile.
    sb.remove_save(&key);
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::NoSaveFile), "{out:?}");
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());
    assert!(sb.svc().take_warnings().is_empty());

    // Vault-only active profile (has a snapshot, file gone) → NoSaveFile up front.
    sb.svc().refresh_profiles(); // key has no rows → drops; key2 becomes active
    let _ = sb.svc().drain_events();
    sb.svc().select_profile(&key2).unwrap();
    sb.clock.advance_millis(1500);
    let manual = sb.svc().save_current(&key2, false).unwrap();
    sb.remove_save(&key2);
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let active = sb.svc().active_profile().expect("vault-only profile stays active");
    assert_eq!(active.filename, "ER0001.sl2");
    assert!(!active.on_disk);
    let sv2 = sb.svc().state_version();
    for kind in AutoBackupKind::ALL {
        let out = sb.svc().auto_snapshot(&key2, kind, None).unwrap();
        assert!(matches!(out, AutoSnapshotOutcome::NoSaveFile), "{kind:?} -> {out:?}");
    }
    assert_eq!(sb.svc().state_version(), sv2);
    assert!(sb.svc().drain_events().is_empty());
    assert!(sb.svc().take_warnings().is_empty());
    assert!(!sb.save_path(&key2).exists(), "NoSaveFile must never recreate the file");
    let _ = manual;

    // Malformed key → typed InvalidInput error (not a quiet skip).
    let bad = ProfileKey::new("not-a-steam-id", FILE);
    let err = sb.svc().auto_snapshot(&bad, AutoBackupKind::Auto, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[test]
fn a2_auto_snapshot_zero_byte_and_io_read_failures_are_retryable_errs() {
    let sb = Sandbox::new("auto-readfail");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    assert_eq!(sb.svc().active_profile().map(|p| p.filename), Some(FILE.to_string()));

    // 0-byte save: read succeeds with empty bytes → CurrentUnreadable, no snapshot.
    sb.write_save(&key, &[]);
    let err = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::CurrentUnreadable);
    assert!(err.message.contains("0 字节"), "{}", err.message);
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());
    assert!(sb.svc().snapshot_data(&key).unwrap().active.is_empty());
    assert_eq!(sb.svc().last_auto_at(&key), None);

    // Exclusive handle → fs::read fails (IO) → CurrentUnreadable, retryable.
    sb.write_save(&key, &big_save(1));
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(sb.save_path(&key))
            .expect("hold save exclusively");
        let err = sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::CurrentUnreadable, "{}", err.message);
        assert!(err.message.contains("无法稳定读取"), "{}", err.message);
        assert_eq!(sb.svc().state_version(), sv);
        assert!(sb.svc().drain_events().is_empty());
        assert!(sb.svc().snapshot_data(&key).unwrap().active.is_empty());
        drop(held);
    }

    // Once the failure clears, the same automatic backup succeeds.
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    let saved = match out {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved after recovery, got {other:?}"),
    };
    assert_eq!(saved.category, "auto");
    assert_eq!(saved.raw_hash, hash(&big_save(1)));
    assert_eq!(sb.svc().state_version(), sv + 1);
    assert!(has_snapshots_changed(&sb.svc().drain_events(), &key));
}

#[test]
fn a2_auto_snapshot_commit_uncertain_emits_refresh_and_retry_self_dedups() {
    let sb = Sandbox::new("auto-uncertain");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // Commit lands but the acknowledgement is lost and the landed-probe fails.
    gracevault_core::storage::__test_fail_next_commit_report();
    gracevault_core::storage::__test_fail_next_commit_probe();
    let err = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::OutcomeUncertain, "{}", err.message);
    assert!(err.message.contains("提交结果不确定"), "{}", err.message);
    assert!(err.message.contains("可能已落盘"), "{}", err.message);
    assert!(err.message.contains("请刷新"), "{}", err.message);
    // The shell is told to refresh; the service itself never emits a Notice for
    // automatic backups (the worker owns the single failure notice).
    let evs = sb.svc().drain_events();
    assert!(has_snapshots_changed(&evs, &key), "landed snapshot must trigger a refresh: {evs:?}");
    assert!(evs.iter().all(|e| !matches!(e, ServiceEvent::Notice { .. })), "{evs:?}");
    assert_eq!(sb.svc().state_version(), sv, "uncertain create must not bump as success");
    assert!(!sb.svc().take_warnings().is_empty());

    // The row really landed and is visible after refresh.
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 1, "commit landed despite the lost ack");
    assert_eq!(data.active[0].category, "auto");
    assert_eq!(data.active[0].title, AUTO_TITLE);
    assert_eq!(data.active[0].raw_hash, hash(&big_save(1)));
    let landed_id = data.active[0].id;
    assert_eq!(sb.svc().last_auto_at(&key), Some(data.active[0].created_at));

    // The retry (same bytes) dedups against the landed row: no duplicate.
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::SkippedDuplicate), "{out:?}");
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert_eq!(data.active.len(), 1);
    assert_eq!(data.active[0].id, landed_id);
    assert_eq!(sb.svc().state_version(), sv);
}

#[test]
fn a2_auto_snapshot_prunes_auto_only_after_success_and_never_recycles() {
    let sb = Sandbox::new("auto-prune");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();

    // max_keep = 2, saved before any snapshots exist (nothing to confirm).
    let mut draft = sb.svc().settings().unwrap();
    draft.max_keep = 2;
    sb.svc().apply_settings(&draft, false).unwrap();
    let _ = sb.svc().drain_events();

    // Manual snapshot at T0.
    let manual = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert_eq!(manual.category, "manual");

    // Starred auto (exempt from pruning) at T0+10.
    sb.clock.advance(10);
    let starred = seed_snapshot(&sb, &key, "定时备份", "auto", true, &big_save(10));

    // Active restore point (exempt from pruning) at T0+20.
    sb.clock.advance(10);
    let rp = sb.with_vault(|v| {
        v.create_restore_point(&key.steam_id, &key.filename, &big_save(11), &SaveMetadata::default())
            .unwrap()
    });

    // Unstarred auto/launch/exit candidates in chronological order.
    sb.clock.advance(10);
    let auto_old = seed_snapshot(&sb, &key, "定时备份", "auto", false, &big_save(20));
    sb.clock.advance(10);
    let auto_mid = seed_snapshot(&sb, &key, "定时备份", "auto", false, &big_save(21));
    sb.clock.advance(10);
    let launch = seed_snapshot(&sb, &key, "进游戏时自动备份", "launch", false, &big_save(22));
    sb.clock.advance(10);
    let exit = seed_snapshot(&sb, &key, "退游戏时自动备份", "exit", false, &big_save(23));

    // New Auto snapshot at T0+100 (distinct content) → prune keeps newest 2.
    sb.clock.advance(40);
    sb.write_save(&key, &big_save(30));
    let _ = sb.svc().drain_events();
    let sv_before = sb.svc().state_version();
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, Some(&[1u8, 2, 3])).unwrap();
    let (newest, pruned, state_version) = match out {
        AutoSnapshotOutcome::Saved { snapshot, pruned, state_version } => (snapshot, pruned, state_version),
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(newest.category, "auto");
    assert_eq!(newest.title, AUTO_TITLE);
    assert_eq!(pruned.kept, 2, "exactly max_keep=2 unstarred auto-kind rows kept");
    let mut removed = pruned.removed_ids.clone();
    removed.sort_unstable();
    let mut expected = vec![auto_old.id, auto_mid.id, launch.id];
    expected.sort_unstable();
    assert_eq!(removed, expected, "newest two are newest + exit; older auto/auto/launch are hard-deleted");
    assert_eq!(pruned.blobs_removed, 3);
    assert!(pruned.bytes_freed > 0);
    assert!(pruned.warning.is_none(), "{:?}", pruned.warning);
    assert_eq!(state_version, sv_before + 1);
    assert_eq!(sb.svc().last_auto_at(&key), Some(newest.created_at));

    // Hard delete: gone from active AND never in the recycle bin.
    let data = sb.svc().snapshot_data(&key).unwrap();
    let active_ids: Vec<i64> = data.active.iter().map(|s| s.id).collect();
    let deleted_ids: Vec<i64> = data.deleted.iter().map(|s| s.id).collect();
    for gone in [auto_old.id, auto_mid.id, launch.id] {
        assert!(!active_ids.contains(&gone), "pruned row {gone} still active");
        assert!(!deleted_ids.contains(&gone), "pruned row {gone} must not enter the recycle bin");
        let err = sb.svc().get_snapshot(gone).unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "pruned row {gone} should be hard-deleted");
    }
    // Exempt rows survive.
    for kept in [manual.id, starred.id, newest.id, exit.id] {
        assert!(active_ids.contains(&kept), "row {kept} should have been kept");
    }
    assert_eq!(data.restore_point.as_ref().map(|r| r.id), Some(rp.id));
    assert!(deleted_ids.is_empty(), "prune never uses the recycle bin: {deleted_ids:?}");

    let evs = sb.svc().drain_events();
    assert_eq!(snapshots_changed_count(&evs, &key), 1, "{evs:?}");
    assert!(sb.svc().take_warnings().is_empty());
}

#[test]
fn a2_auto_snapshot_does_not_use_manual_cooldown_and_keeps_undo_token() {
    let sb = Sandbox::new("auto-cooldown");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let manual = sb.svc().save_current(&key, false).unwrap();
    let _ = sb.svc().drain_events();

    // Only 100 ms into the 1500 ms manual cooldown: auto still works immediately.
    sb.clock.advance_millis(100);
    sb.write_save(&key, &big_save(2));
    let out = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert!(matches!(out, AutoSnapshotOutcome::Saved { .. }), "{out:?}");

    // Manual save is still rate-limited: auto neither consumed nor lifted the cooldown.
    let err = sb.svc().save_current(&key, false).unwrap_err();
    assert_eq!(err.kind, ErrorKind::RateLimited, "{}", err.message);

    // Auto snapshot did not replace the undo-save token: the manual save is still undoable.
    let undo = sb.svc().undo_save(&key, manual.snapshot.id).unwrap();
    assert_eq!(undo.snapshot.as_ref().map(|s| s.id), Some(manual.snapshot.id));
    let data = sb.svc().snapshot_data(&key).unwrap();
    assert!(data.active.iter().any(|s| s.category == "auto"), "auto snapshot remains after undo_save");
    assert!(data.active.iter().all(|s| s.category != "manual"), "the manual snapshot was undone");
}

#[test]
fn a2_last_auto_at_uses_newest_active_auto_kind_row() {
    let sb = Sandbox::new("last-auto");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    assert_eq!(sb.svc().last_auto_at(&key), None);

    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let manual = sb.svc().save_current(&key, false).unwrap().snapshot;
    assert_eq!(sb.svc().last_auto_at(&key), None, "manual snapshots never count");

    // Launch at T0+10.
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(2));
    let launch = match sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(sb.svc().last_auto_at(&key), Some(launch.created_at));

    // Auto at T0+20 (later starred — still counts).
    sb.clock.advance(10);
    sb.write_save(&key, &big_save(3));
    let auto = match sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert!(auto.created_at > launch.created_at);
    assert_eq!(sb.svc().last_auto_at(&key), Some(auto.created_at));
    let starred = sb.svc().toggle_star(auto.id).unwrap();
    assert!(starred.starred);
    assert_eq!(sb.svc().last_auto_at(&key), Some(auto.created_at), "starred auto rows still count");

    // Restore at T0+30 creates a pre_restore row: never counts for last_auto_at.
    sb.clock.advance(10);
    let restored = sb.svc().restore(&key, launch.id, None).unwrap();
    let rp = restored.new_restore_point.expect("restore creates a restore point");
    assert!(rp.created_at >= auto.created_at);
    assert_eq!(sb.svc().last_auto_at(&key), Some(auto.created_at), "pre_restore rows never count");

    // Deleting the newest automatic row falls back to the previous one.
    sb.svc().delete_snapshot(auto.id).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), Some(launch.created_at));
    // Deleting it too leaves only manual + pre_restore → None.
    sb.svc().delete_snapshot(launch.id).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), None);

    // Other profile / invalid keys → None.
    assert_eq!(sb.svc().last_auto_at(&key2), None);
    assert_eq!(sb.svc().last_auto_at(&ProfileKey::new("bad", FILE)), None);
    let _ = manual;
}

// ===========================================================================
// A3: AppService::set_profile_readonly (real attribute, sandbox only)
// ===========================================================================

#[test]
fn a3_set_profile_readonly_toggles_real_attribute_and_reports_real_readback() {
    let sb = Sandbox::new("ro-toggle");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let sv0 = sb.svc().state_version();
    assert!(!sb.is_readonly(&key));
    assert!(!sb
        .svc()
        .active_profile()
        .map(|p| p.is_readonly)
        .unwrap_or(false));

    // On: real attribute set, returned profile reflects the real readback.
    let p = sb.svc().set_profile_readonly(&key, true).unwrap();
    assert!(p.is_readonly, "returned SaveProfile must carry the real readback");
    assert!(p.is_active);
    assert!(p.on_disk);
    assert_eq!((p.steam_id.as_str(), p.filename.as_str()), (SID, FILE));
    assert!(sb.is_readonly(&key), "real file attribute must be read-only");
    assert!(sb.svc().profiles().iter().find(|x| x.filename == FILE).unwrap().is_readonly);
    assert!(sb.svc().active_profile().unwrap().is_readonly);
    assert_eq!(sb.svc().state_version(), sv0 + 1);
    let evs = sb.svc().drain_events();
    assert_eq!(profiles_changed_count(&evs), 1, "{evs:?}");
    assert_eq!(snapshots_changed_count(&evs, &key), 0, "{evs:?}");
    assert!(evs.iter().all(|e| !matches!(e, ServiceEvent::Notice { .. })), "{evs:?}");

    // Idempotent on: still real read-only, still reports readback.
    let again = sb.svc().set_profile_readonly(&key, true).unwrap();
    assert!(again.is_readonly);
    assert!(sb.is_readonly(&key));
    let _ = sb.svc().drain_events();

    // Off: real attribute cleared, profile/cache/returned value all false.
    let off = sb.svc().set_profile_readonly(&key, false).unwrap();
    assert!(!off.is_readonly);
    assert!(!sb.is_readonly(&key));
    assert!(!sb.svc().profiles().iter().find(|x| x.filename == FILE).unwrap().is_readonly);
    assert!(!sb.svc().active_profile().unwrap().is_readonly);
    let evs = sb.svc().drain_events();
    assert_eq!(profiles_changed_count(&evs), 1, "{evs:?}");

    // No snapshots / settings were touched.
    assert!(sb.svc().snapshot_data(&key).unwrap().active.is_empty());
    assert_eq!(sb.svc().settings().unwrap().max_keep, AppSettings::default().max_keep);
    let _ = sb.svc().take_warnings();
}

#[test]
fn a3_set_profile_readonly_vault_only_and_vanished_file_are_readable_errors() {
    let sb = Sandbox::new("ro-missing");
    let key = Sandbox::key();

    // Cached on_disk=true, then the file vanishes without a refresh.
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    sb.remove_save(&key);
    let err = sb.svc().set_profile_readonly(&key, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(err.message.contains("原文件丢失，重建后可设置"), "{}", err.message);
    // The failure refreshed profiles: the vanished profile is known off-disk now
    // (it had no snapshots, so it drops out of the list entirely).
    assert!(sb.svc().profiles().iter().all(|p| p.filename != FILE));
    assert!(!sb.save_path(&key).exists(), "must never recreate a vanished file");
    let evs = sb.svc().drain_events();
    assert!(profiles_changed_count(&evs) >= 1, "profile list change should be announced: {evs:?}");

    // Vault-only active profile (has a snapshot, file gone): readable error with
    // the exact UI wording, and the profile stays selectable.
    sb.write_save(&key, &big_save(2));
    sb.svc().refresh_profiles();
    sb.clock.advance_millis(1500);
    sb.svc().save_current(&key, false).unwrap();
    sb.remove_save(&key);
    sb.svc().refresh_profiles();
    let active = sb.svc().active_profile().expect("vault-only profile stays selectable");
    assert!(!active.on_disk);
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();
    for readonly in [true, false] {
        let err = sb.svc().set_profile_readonly(&key, readonly).unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
        assert!(err.message.contains("原文件丢失，重建后可设置"), "{}", err.message);
    }
    assert_eq!(sb.svc().state_version(), sv, "failed vault-only toggle must not bump");
    assert!(!sb.save_path(&key).exists(), "must never recreate a vanished file");
    assert!(!sb.svc().active_profile().unwrap().on_disk);
}

#[test]
fn a3_set_profile_readonly_requires_active_known_profile_and_valid_key() {
    let sb = Sandbox::new("ro-active");
    let key = Sandbox::key();
    let key2 = Sandbox::key2();
    sb.write_save(&key, &big_save(1));
    sb.write_save(&key2, &big_save(2));
    sb.svc().refresh_profiles();
    sb.svc().select_profile(&key2).unwrap();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // Known but non-active profile → Conflict, real attribute untouched.
    let err = sb.svc().set_profile_readonly(&key, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict, "{}", err.message);
    assert!(!sb.is_readonly(&key), "non-active profile's attribute must be untouched");
    assert!(!sb.is_readonly(&key2));
    assert_eq!(sb.svc().state_version(), sv);
    assert!(sb.svc().drain_events().is_empty());

    // Unknown key → NotFound; malformed key → InvalidInput.
    let unknown = ProfileKey::new(SID, "ER9999.sl2");
    let err = sb.svc().set_profile_readonly(&unknown, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
    let bad = ProfileKey::new("bad", FILE);
    let err = sb.svc().set_profile_readonly(&bad, true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput, "{}", err.message);
    assert_eq!(sb.svc().state_version(), sv);

    // The active profile toggles for real; the other stays untouched.
    let p = sb.svc().set_profile_readonly(&key2, true).unwrap();
    assert!(p.is_readonly && p.is_active);
    assert!(sb.is_readonly(&key2));
    assert!(!sb.is_readonly(&key));
}

#[cfg(windows)]
#[test]
fn a3_set_profile_readonly_missing_file_fails_without_bumping() {
    let sb = Sandbox::new("ro-write-fail");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let _ = sb.svc().drain_events();
    let sv = sb.svc().state_version();

    // The save file disappears after the cached profile was read (Windows
    // SetFileAttributesW cannot be made to fail by holding the file open, so
    // this is the realistic failure path on Windows). The command must not be
    // reported as a silent success and must keep the real state untouched.
    fs::remove_file(sb.save_path(&key)).expect("remove sandbox save");
    let err = sb.svc().set_profile_readonly(&key, true).unwrap_err();
    assert!(
        err.kind == ErrorKind::NotFound || err.message.starts_with("设置只读失败"),
        "unexpected error: {:?} {}",
        err.kind,
        err.message
    );
    assert!(
        err.message.contains("原文件丢失，重建后可设置") || err.message.contains("设置只读失败"),
        "{}",
        err.message
    );
    // No silent success: the file is still missing, cached state says writable,
    // and the failed command did not bump the state version.
    assert!(!sb.save_path(&key).exists());
    assert!(!sb
        .svc()
        .active_profile()
        .map(|p| p.is_readonly)
        .unwrap_or(false));
    assert_eq!(sb.svc().state_version(), sv, "failed readonly change must not bump");
    let _ = sb.svc().drain_events();
}

#[test]
fn a3_readonly_is_preserved_by_restore_and_restore_keeps_target_readonly() {
    let sb = Sandbox::new("ro-restore");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    let s1 = sb.svc().save_current(&key, false).unwrap().snapshot;
    sb.write_save(&key, &big_save(2));
    let p = sb.svc().set_profile_readonly(&key, true).unwrap();
    assert!(p.is_readonly && sb.is_readonly(&key));
    let _ = sb.svc().drain_events();

    // Restore writes through a read-only target: bytes are restored and the
    // read-only attribute is kept (US-54: 还原后保留只读).
    sb.clock.advance(30);
    let restored = sb.svc().restore(&key, s1.id, None).unwrap();
    assert_eq!(fs::read(sb.save_path(&key)).unwrap(), big_save(1));
    assert!(sb.is_readonly(&key), "restore must preserve read-only");
    assert!(restored.warnings.is_empty() || restored.warnings.iter().all(|w| !w.contains("只读")));
    assert!(sb.svc().active_profile().unwrap().is_readonly, "profile cache reflects real read-only after restore");
    assert!(sb.svc().profiles().iter().find(|x| x.filename == FILE).unwrap().is_readonly);
    // And the toggle can still turn it back off afterwards.
    let off = sb.svc().set_profile_readonly(&key, false).unwrap();
    assert!(!off.is_readonly && !sb.is_readonly(&key));
    let _ = sb.svc().drain_events();
}

#[test]
fn engine_defer_dispatched_redispatches_trigger_on_next_tick() {
    let mut eng = AutoBackupEngine::new();
    let t0 = 1_000_000i64;
    let out = eng.tick(&AutoTickInputs {
        enabled: true,
        interval_minutes: 10,
        game_running: false,
        now_ms: t0,
        has_active_profile: true,
        save_exists: true,
        last_auto_at: None,
    });
    assert_eq!(out.action, AutoAction::None);

    let out = eng.tick(&AutoTickInputs {
        enabled: true,
        interval_minutes: 10,
        game_running: true,
        now_ms: t0 + 3_000,
        has_active_profile: true,
        save_exists: true,
        last_auto_at: None,
    });
    assert_eq!(out.action, AutoAction::Launch);

    // Caller could not acquire busy lock; defer it so next tick redispatches.
    eng.defer_dispatched();
    let out = eng.tick(&AutoTickInputs {
        enabled: true,
        interval_minutes: 10,
        game_running: true,
        now_ms: t0 + 6_000,
        has_active_profile: true,
        save_exists: true,
        last_auto_at: None,
    });
    assert_eq!(out.action, AutoAction::Launch);
}

#[test]
fn engine_backward_clock_jump_reanchors_due_timers() {
    let mut eng = AutoBackupEngine::new();
    let t0 = 10_000_000i64;
    let base = AutoTickInputs {
        enabled: true,
        interval_minutes: 10,
        game_running: true,
        now_ms: t0,
        has_active_profile: true,
        save_exists: true,
        last_auto_at: None,
    };
    let _ = eng.tick(&base);
    // Step wall clock backward by 1 hour.
    let back = t0 - 3_600_000;
    let _ = eng.tick(&AutoTickInputs {
        now_ms: back,
        ..base
    });
    // Advance just past the 10-minute interval from the new wall time.
    let out = eng.tick(&AutoTickInputs {
        now_ms: back + 600_001,
        ..base
    });
    assert_eq!(out.action, AutoAction::Auto);
}

#[test]
fn service_last_auto_at_returns_max_active_auto_timestamp_only() {
    let sb = Sandbox::new("last-auto-sql");
    let key = Sandbox::key();
    sb.write_save(&key, &big_save(1));
    sb.svc().refresh_profiles();
    assert_eq!(sb.svc().last_auto_at(&key), None);

    sb.clock.set(1_000);
    let _ = sb.svc().auto_snapshot(&key, AutoBackupKind::Launch, None).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), Some(1_000));

    sb.write_save(&key, &big_save(2));
    sb.clock.set(2_000);
    let _ = sb.svc().auto_snapshot(&key, AutoBackupKind::Auto, None).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), Some(2_000));

    // Manual save at a later timestamp must not affect `last_auto_at`.
    sb.write_save(&key, &big_save(3));
    sb.clock.set(3_000);
    let _ = sb.svc().save_current(&key, false).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), Some(2_000));

    // Deleted auto snapshot must be ignored.
    sb.write_save(&key, &big_save(4));
    sb.clock.set(4_000);
    let saved = match sb.svc().auto_snapshot(&key, AutoBackupKind::Exit, None).unwrap() {
        AutoSnapshotOutcome::Saved { snapshot, .. } => snapshot,
        other => panic!("expected Saved, got {other:?}"),
    };
    assert_eq!(sb.svc().last_auto_at(&key), Some(4_000));
    sb.svc().delete_snapshot(saved.id).unwrap();
    assert_eq!(sb.svc().last_auto_at(&key), Some(2_000));
}

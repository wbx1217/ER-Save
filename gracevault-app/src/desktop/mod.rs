//! B4 Windows desktop integration (US-59/62–70/82): system tray, global
//! hotkeys, single instance, autostart, local logging and main-window helpers.
//!
//! This module is self-contained and only depends on `gracevault_core`,
//! `gpui_kit` (window helpers), `tray-icon`, `global-hotkey`, `winreg` and
//! `windows-sys`. It does not touch the vault, the save root or any UI state:
//! the lead wires it in `main.rs` / `app.rs`.
//!
//! # Wiring contract (lead integration)
//!
//! ```ignore
//! // main.rs (bin crate): `mod desktop;` (the lib crate also exposes
//! // `gracevault_app::desktop` for `cargo test --lib desktop::`).
//! use desktop::{DesktopEvent, DesktopEventReceiver};
//!
//! // 1. Single instance FIRST (before any window/tray/hotkey is created).
//! let (tx, rx) = desktop::desktop_channel();
//! let _instance_guard = match desktop::instance::acquire_or_wake(&tx) {
//!     desktop::instance::InstanceAcquire::Owner(guard) => guard,
//!     desktop::instance::InstanceAcquire::Duplicate => std::process::exit(0),
//! };
//!
//! // 2. Logging (once; errors are non-fatal, show a startup warning instead).
//! desktop::logging::init(&log_dir, env!("CARGO_PKG_VERSION"));
//!
//! // 3. Inside `application().run(|cx| { ... })` (GPUI foreground thread,
//! //    which owns the Win32 message loop):
//! //    - create the main window; capture its HWND from the build closure with
//! //      `desktop::window::main_hwnd_from_window(window)` (or later
//! //      `desktop::window::find_main_hwnd("法环存档助手")`).
//! //    - `let mut hotkeys = desktop::hotkeys::HotkeyManager::new(tx.clone())?;`
//! //      then `hotkeys.apply(&[], &desktop::hotkeys::specs_from_strings(...)?)?;`
//! //    - `let mut tray = desktop::tray::TrayController::new(tx.clone(), "法环存档助手")?;`
//! //      then `tray.update(&tray_view)?;`
//! // 4. Poll the channel from a foreground GPUI timer (~100 ms):
//! //      for ev in desktop::drain_events(&rx) { /* dispatch */ }
//! //    `drain_events` never blocks and never sleeps.
//! // 5. On quit: drop `tray` / `hotkeys` (or let them drop with the closure);
//! //    keep `_instance_guard` alive until the process exits.
//! ```
//!
//! # Event semantics (`DesktopEvent`)
//!
//! | event | meaning / suggested lead handling |
//! |---|---|
//! | `Hotkey { action, at_ms }` | A registered global hotkey was **pressed** (only `Pressed`, never `Released`). `at_ms` is Unix epoch milliseconds captured in the callback. `action` is the `gracevault_core::desktop::HotkeyAction` mapped by the manager's id→action table. Apply US-82 modal/input suppression in the app before acting. |
//! | `TrayToggle` | Tray menu item `显示主窗口` / `隐藏主窗口` (`TrayView.show_label` is derived from the real visibility you pass in). Lead toggles: hidden/minimized → `show_and_activate`, visible → `hide_main`. |
//! | `TrayShow` | Reserved force-show/activate event (not emitted by the tray menu; the menu uses `TrayToggle`). |
//! | `TrayLeftClick` | Left mouse button released on the tray icon (`menu_on_left_click(false)`, so no menu opens). Suggested: show + activate (same as `TrayShow`). |
//! | `TraySave` | Tray menu `保存当前存档` (disabled when `TrayView.can_save == false`). Should work even while a modal is open (US-82) without closing it. |
//! | `TrayStarSave` | Tray menu `收藏保存` (disabled when `TrayView.can_star_save == false`). |
//! | `TrayRecent { profile_key, snapshot_id, index }` | A recent entry was clicked. Carries the clicked item's `(steam_id, filename)` profile key, `snapshot_id` and 0-based `index`; the mapping is captured in the menu id generation, so a menu rebuilt concurrently can never make the event point at a different snapshot. Lead: wake the window, switch to that profile, open the restore confirmation for that snapshot (never write directly); if a modal/note edit is active, only wake (US-82). |
//! | `TrayQuit` | Tray menu `退出` — explicit quit, bypass the close-behaviour prompt (US-59). |
//! | `SecondInstance` | Another process attempted to start; it signalled the named wake event. Lead: show + activate the existing main window (US-65). |
//! | `TrayBuildFailed(String)` | Reserved. `TrayController::new` currently reports failures synchronously via `Err` (and does **not** also emit this event) to avoid double warnings. |
//!
//! # Threading model
//!
//! * `TrayController` and `HotkeyManager` must be created, updated and dropped
//!   on the GPUI foreground thread (the tray/hotkey hidden Win32 windows live on
//!   that thread and rely on GPUI's message loop; `set_menu` / `unregister` are
//!   synchronous Win32 calls on it).
//! * Event callbacks fire on that same Win32 thread (`WM_HOTKEY`, tray window
//!   proc, menu subclass proc) — or on the instance waiter thread for
//!   `SecondInstance` — and only ever do `Sender::send` on the unbounded
//!   `std::sync::mpsc` channel. Nothing in a callback blocks on the UI.
//! * `desktop::logging::log` is safe from any thread.
//! * `InstanceGuard` may be moved to any thread; its waiter thread is stopped
//!   and joined in `Drop` (bounded, no sleep loop).
//!
//! # Sub-modules
//!
//! * [`instance`] — named mutex + auto-reset event single instance (US-65).
//! * [`hotkeys`] — `GlobalHotKeyManager` wrapper with transactional
//!   `apply(old, new)` + rollback, `suspend`/`resume` for capture mode (US-60/63/64).
//! * [`tray`] — `TrayController`: icon + dynamically rebuilt menu + routing (US-62).
//! * [`autostart`] — HKCU `Run` read/write/delete with injected value name (US-68).
//! * [`logging`] — thread-safe rotating local log file (US-77).
//! * [`window`] — show/activate/hide/visibility helpers for the main HWND.

pub mod autostart;
pub mod hotkeys;
pub mod instance;
pub mod logging;
pub mod tray;
pub mod window;

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{SystemTime, UNIX_EPOCH};

pub use gracevault_core::desktop::HotkeyAction;

/// Unified event emitted by the desktop integration (tray, hotkeys, single
/// instance) and consumed by the lead's main-thread loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopEvent {
    /// A registered global hotkey was pressed.
    Hotkey {
        action: HotkeyAction,
        /// Unix epoch milliseconds captured in the callback.
        at_ms: u64,
    },
    /// Force show + activate the main window (reserved; not emitted by default).
    TrayShow,
    /// Tray menu `显示主窗口` / `隐藏主窗口`: toggle based on the real window
    /// state (the label is `TrayView.show_label`, which follows the visibility
    /// the lead passes to `TrayController::update`).
    TrayToggle,
    /// Tray menu `保存当前存档`.
    TraySave,
    /// Tray menu `收藏保存`.
    TrayStarSave,
    /// A recent-snapshot menu item was clicked. The profile key + snapshot id
    /// come from the mapping bound to the clicked menu id (never only the index).
    TrayRecent {
        profile_key: (String, String),
        snapshot_id: i64,
        index: usize,
    },
    /// Tray menu `退出` (explicit quit, bypasses the close prompt).
    TrayQuit,
    /// Left mouse button released on the tray icon.
    TrayLeftClick,
    /// A second process signalled the single-instance wake event.
    SecondInstance,
    /// Reserved tray build failure event (see module docs: `new` returns `Err`
    /// synchronously and does not also emit this, to avoid double warnings).
    TrayBuildFailed(String),
}

impl DesktopEvent {
    /// Short stable name for log lines / diagnostics (never includes payload).
    pub fn kind(&self) -> &'static str {
        match self {
            DesktopEvent::Hotkey { .. } => "Hotkey",
            DesktopEvent::TrayShow => "TrayShow",
            DesktopEvent::TrayToggle => "TrayToggle",
            DesktopEvent::TraySave => "TraySave",
            DesktopEvent::TrayStarSave => "TrayStarSave",
            DesktopEvent::TrayRecent { .. } => "TrayRecent",
            DesktopEvent::TrayQuit => "TrayQuit",
            DesktopEvent::TrayLeftClick => "TrayLeftClick",
            DesktopEvent::SecondInstance => "SecondInstance",
            DesktopEvent::TrayBuildFailed(_) => "TrayBuildFailed",
        }
    }
}

/// Sending half of the desktop event channel (cheap to clone, `Send`).
pub type DesktopEventSender = Sender<DesktopEvent>;
/// Receiving half of the desktop event channel (owned by the lead's poll loop).
pub type DesktopEventReceiver = Receiver<DesktopEvent>;

/// Create the unbounded desktop event channel. `drain_events` on the receiving
/// side never blocks.
pub fn desktop_channel() -> (DesktopEventSender, DesktopEventReceiver) {
    mpsc::channel()
}

/// Non-blocking drain of all currently queued events (FIFO). Stops at the first
/// `Empty` (or `Disconnected`, returning what was collected). Never sleeps.
pub fn drain_events(rx: &DesktopEventReceiver) -> Vec<DesktopEvent> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(ev) => out.push(ev),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
        }
    }
    out
}

/// Unix epoch milliseconds (used for `Hotkey.at_ms` and log timestamps).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_drain_is_fifo_and_non_blocking() {
        let (tx, rx) = desktop_channel();
        assert!(drain_events(&rx).is_empty());
        tx.send(DesktopEvent::TrayShow).unwrap();
        tx.send(DesktopEvent::TraySave).unwrap();
        tx.send(DesktopEvent::TrayRecent {
            profile_key: ("76561198000004970".into(), "ER0000.sl2".into()),
            snapshot_id: 42,
            index: 1,
        })
        .unwrap();
        tx.send(DesktopEvent::TrayQuit).unwrap();
        let events = drain_events(&rx);
        assert_eq!(events.len(), 4);
        assert_eq!(events[0], DesktopEvent::TrayShow);
        assert_eq!(events[1], DesktopEvent::TraySave);
        assert_eq!(
            events[2],
            DesktopEvent::TrayRecent {
                profile_key: ("76561198000004970".into(), "ER0000.sl2".into()),
                snapshot_id: 42,
                index: 1,
            }
        );
        assert_eq!(events[3], DesktopEvent::TrayQuit);
        assert!(
            drain_events(&rx).is_empty(),
            "drain must not block or repeat"
        );
    }

    #[test]
    fn drain_returns_queued_events_after_sender_is_dropped() {
        let (tx, rx) = desktop_channel();
        tx.send(DesktopEvent::SecondInstance).unwrap();
        tx.send(DesktopEvent::TrayLeftClick).unwrap();
        drop(tx);
        assert_eq!(
            drain_events(&rx),
            vec![DesktopEvent::SecondInstance, DesktopEvent::TrayLeftClick]
        );
        assert!(drain_events(&rx).is_empty());
    }

    #[test]
    fn channel_is_send_and_multi_producer() {
        let (tx, rx) = desktop_channel();
        let mut handles = Vec::new();
        for i in 0..4u64 {
            let tx = tx.clone();
            handles.push(std::thread::spawn(move || {
                tx.send(DesktopEvent::Hotkey {
                    action: HotkeyAction::Save,
                    at_ms: i + 1,
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let events = drain_events(&rx);
        assert_eq!(events.len(), 4);
        let mut ats: Vec<u64> = events
            .iter()
            .map(|e| match e {
                DesktopEvent::Hotkey { at_ms, .. } => *at_ms,
                other => panic!("unexpected event {other:?}"),
            })
            .collect();
        ats.sort_unstable();
        assert_eq!(ats, vec![1, 2, 3, 4]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn now_ms_is_plausible_epoch_millis() {
        let now = now_ms();
        // 2020-01-01 .. 2100-01-01 in Unix milliseconds.
        assert!(now > 1_577_836_800_000, "now_ms={now}");
        assert!(now < 4_102_444_800_000, "now_ms={now}");
    }
}

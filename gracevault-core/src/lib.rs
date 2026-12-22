//! GraceVault shared core (headless).
//!
//! Establishes the data-safety and recovery layer rendered by the GPUI shell in
//! `gracevault-app`. The legacy Tauri application has been removed from this
//! repository; this crate is the migration-safe implementation.

pub mod auto_backup;
pub mod clock;
/// Batch 4 pure desktop-integration policy (hotkeys, F9 double-press, close
/// behavior, tray view model, auto-start command, single-instance names, log
/// redaction). No I/O, no clock, no registry.
pub mod desktop;
pub mod elden;
pub mod service;
pub mod storage;
pub mod view_model;

pub use clock::{Clock, FakeClock, SystemClock};

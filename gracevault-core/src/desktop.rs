//! Batch 4 pure desktop-integration policy.
//!
//! Everything in this module is **pure logic**: no file/registry access, no
//! real windows, no sleeping, no wall-clock reads, no global state. Callers
//! inject the current time (`F9Timer::press(now_ms, …)`) and the observed
//! state (visibility flags, snapshot rows, the live save's on-disk flag, …), so
//! the whole desktop policy is unit-testable with a fake clock.
//!
//! The platform shell (`migration/gracevault-app/src/desktop/**`) owns the OS
//! side effects: Win32 hotkey registration, tray icon/menu, named mutex/event,
//! registry Run-value writes, `ShowWindow`/`SetForegroundWindow` and process
//! exit. This module only answers "what should happen?".
//!
//! Sub-areas (see `.scratch/gracevault-completion/issues/b4-contract.md` §A):
//! - hotkey bindings: [`HotkeyBinding`], [`HotkeyAction`], [`validate_hotkeys`]
//! - F9 double-press restore confirmation: [`F9Timer`], [`F9Target`], [`F9Outcome`]
//! - close behavior: [`CloseBehavior`], [`CloseContext`], [`decide_close`],
//!   [`CloseAskState`], [`resolve_close_ask`] and the dialog text helpers
//! - tray view model: [`TraySnapshot`], [`TrayView`], [`build_tray_view`]
//! - auto-start / single-instance names / log redaction: [`autostart_command`],
//!   [`InstanceNames`], [`redact_steam_id`]

use std::fmt;
use std::path::Path;
use std::str::FromStr;

// ===========================================================================
// Shared constants
// ===========================================================================

/// US-63: two F9 presses confirm a restore when the second lands within this
/// many milliseconds of the first (inclusive: `elapsed <= 3_000`).
pub const F9_DOUBLE_PRESS_WINDOW_MS: u64 = 3_000;

/// US-62: the tray lists at most the 3 newest visible snapshots of the active
/// profile. [`build_tray_view`] clamps any caller-supplied limit to this.
pub const TRAY_RECENT_LIMIT: usize = 3;

/// US-68: registry value name under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub const AUTOSTART_VALUE_NAME: &str = "GraceVault";

/// US-68: the per-user Run key (platform adapters write [`AUTOSTART_VALUE_NAME`]).
pub const AUTOSTART_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Default named kernel mutex for the single-instance guard (US-65).
pub const DEFAULT_INSTANCE_MUTEX: &str = r"Local\GraceVault.SingleInstance.v1";

/// Default auto-reset wake event; a second instance signals it before exiting.
pub const DEFAULT_INSTANCE_EVENT: &str = r"Local\GraceVault.SecondLaunch.v1";

/// Tray menu labels (kept here so the pure view model, the platform menu and
/// tests all agree on the exact user-visible text).
pub const TRAY_SHOW_LABEL: &str = "显示主窗口";
pub const TRAY_HIDE_LABEL: &str = "隐藏主窗口";
pub const TRAY_SAVE_LABEL: &str = "保存当前存档";
pub const TRAY_STAR_SAVE_LABEL: &str = "收藏保存";
pub const TRAY_QUIT_LABEL: &str = "退出";
/// Section header shown above the recent-snapshot entries.
pub const TRAY_RECENT_HEADER: &str = "最近快照";

/// US-63 first-press hint text (the second press opens the restore confirmation).
pub const F9_FIRST_PRESS_HINT: &str = "再按一次 F9 确认还原";

// ===========================================================================
// 1. Hotkey bindings
// ===========================================================================

/// Human-readable field labels, in canonical `[Save, StarSave, Restore, ToggleWindow]`
/// order. Shared by [`validate_hotkeys`], [`HotkeyAction::label`] and the
/// settings UI/help.
pub const HOTKEY_FIELD_LABELS: [&str; 4] = ["保存当前存档", "保存并收藏", "还原", "显示/隐藏窗口"];

/// The four rebindable global actions (US-60/63, D5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    /// F8 default: save the current save as a manual snapshot.
    Save,
    /// Shift+F8 default: save and star it.
    StarSave,
    /// F9 default: double-press within 3 s opens the restore confirmation.
    Restore,
    /// Alt+E default: show/hide the main window.
    ToggleWindow,
}

impl HotkeyAction {
    /// All four actions in canonical order (matches `AppSettings` hotkey fields
    /// and [`default_bindings`]).
    pub const ALL: [HotkeyAction; 4] = [
        HotkeyAction::Save,
        HotkeyAction::StarSave,
        HotkeyAction::Restore,
        HotkeyAction::ToggleWindow,
    ];

    /// Position in [`HotkeyAction::ALL`] / [`default_bindings`] (0..=3).
    pub fn index(self) -> usize {
        match self {
            HotkeyAction::Save => 0,
            HotkeyAction::StarSave => 1,
            HotkeyAction::Restore => 2,
            HotkeyAction::ToggleWindow => 3,
        }
    }

    /// Chinese field label used in validation errors and the shortcut help.
    pub fn label(self) -> &'static str {
        HOTKEY_FIELD_LABELS[self.index()]
    }

    /// `AppSettings` field name for this action.
    pub fn setting_field(self) -> &'static str {
        match self {
            HotkeyAction::Save => "hotkey_save",
            HotkeyAction::StarSave => "hotkey_star_save",
            HotkeyAction::Restore => "hotkey_restore",
            HotkeyAction::ToggleWindow => "hotkey_toggle_window",
        }
    }

    /// Inverse of [`HotkeyAction::index`].
    pub fn from_index(index: usize) -> Option<HotkeyAction> {
        HotkeyAction::ALL.get(index).copied()
    }

    /// The default binding for this action (D5: F8 / Shift+F8 / F9 / Alt+E).
    pub fn default_binding(self) -> HotkeyBinding {
        default_binding_for(self)
    }
}

/// A normalized global-hotkey combination.
///
/// `key` is always canonical: `F1`..`F12`, a single uppercase `A`..`Z` / `0`..`9`,
/// or one of the named keys `Escape`, `Tab`, `Enter`, `Space`, `Backspace`,
/// `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `ArrowUp`,
/// `ArrowDown`, `ArrowLeft`, `ArrowRight`. Build one with
/// [`HotkeyBinding::parse`]; display it with `Display`, which always uses the
/// canonical modifier order `Ctrl+Alt+Shift+Win+Key`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyBinding {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: String,
}

impl HotkeyBinding {
    /// Parse a user-entered combination.
    ///
    /// Rules: surrounding whitespace is ignored, tokens are separated by `+`,
    /// token matching is case-insensitive and each token is trimmed (so
    /// `" ctrl + shift + f8 "` is accepted). Modifier aliases: `Ctrl`/`Control`,
    /// `Alt`, `Shift`, `Win`/`Windows`. Key aliases: `Esc` → `Escape`,
    /// `Return` → `Enter`, `Del` → `Delete`, `Spacebar` → `Space`,
    /// `Up`/`Down`/`Left`/`Right` → `Arrow*`, `Ins`, `PgUp`, `PgDn`.
    ///
    /// Errors are human-readable Chinese strings: empty input, a dangling `+`,
    /// repeated modifiers, a pure-modifier combination (no key), more than one
    /// main key, an unsupported key, or `F13`+.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("快捷键不能为空".to_string());
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut win = false;
        let mut key: Option<String> = None;

        for raw in trimmed.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(format!(
                    "快捷键格式无效：\"{trimmed}\" 中有多余的 “+”，请写成 Ctrl+Alt+F8 这样的形式"
                ));
            }
            let lower = token.to_ascii_lowercase();
            let modifier = match lower.as_str() {
                "ctrl" | "control" => Some((&mut ctrl, "Ctrl")),
                "alt" => Some((&mut alt, "Alt")),
                "shift" => Some((&mut shift, "Shift")),
                "win" | "windows" => Some((&mut win, "Win")),
                _ => None,
            };
            if let Some((flag, name)) = modifier {
                if *flag {
                    return Err(format!(
                        "修饰键重复：{name} 在 \"{trimmed}\" 中出现了多次，请只保留一个"
                    ));
                }
                *flag = true;
                continue;
            }
            if key.is_some() {
                return Err(format!(
                    "快捷键格式无效：\"{trimmed}\" 包含多个按键，只能绑定一个主键"
                ));
            }
            key = Some(normalize_key(token)?);
        }

        let key = match key {
            Some(key) => key,
            None => {
                return Err(format!(
                    "缺少主键：\"{trimmed}\" 只有修饰键（不能只绑定纯修饰键），请再加一个按键（如 F8、A、Space）"
                ))
            }
        };

        Ok(Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }

    /// True when this combination is a system/UX reserved key and must not be
    /// bound to a GraceVault action (see [`is_reserved`]).
    pub fn is_reserved(&self) -> bool {
        is_reserved(self)
    }

    /// Modifier count (0 for a bare key such as `F9`).
    pub fn modifier_count(&self) -> usize {
        [self.ctrl, self.alt, self.shift, self.win]
            .iter()
            .filter(|set| **set)
            .count()
    }
}

impl fmt::Display for HotkeyBinding {
    /// Canonical text: modifiers in `Ctrl+Alt+Shift+Win` order followed by the
    /// normalized key (`F8`, `Shift+F8`, `Ctrl+Alt+Delete`, `Win+L`, …).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        parts.push(self.key.as_str());
        write!(f, "{}", parts.join("+"))
    }
}

/// Normalize one main-key token (`"f8"` → `"F8"`, `"esc"` → `"Escape"`, …).
fn normalize_key(token: &str) -> Result<String, String> {
    let upper = token.to_ascii_uppercase();
    let lower = token.to_ascii_lowercase();

    // Function keys F1..F12 only. "F" on its own falls through to the letter key.
    if let Some(rest) = upper.strip_prefix('F') {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            let in_range = matches!(rest.parse::<u32>(), Ok(1..=12));
            let canonical = !rest.starts_with('0') && rest.len() <= 2;
            if in_range && canonical {
                return Ok(format!("F{rest}"));
            }
            return Err(format!("不支持的按键 \"{token}\"：功能键仅支持 F1–F12"));
        }
    }

    let chars: Vec<char> = upper.chars().collect();
    if chars.len() == 1 {
        let c = chars[0];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Ok(c.to_string());
        }
    }

    let named = match lower.as_str() {
        "escape" | "esc" => Some("Escape"),
        "tab" => Some("Tab"),
        "enter" | "return" => Some("Enter"),
        "space" | "spacebar" => Some("Space"),
        "backspace" => Some("Backspace"),
        "delete" | "del" => Some("Delete"),
        "insert" | "ins" => Some("Insert"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" | "pgup" => Some("PageUp"),
        "pagedown" | "pgdn" => Some("PageDown"),
        "arrowup" | "up" => Some("ArrowUp"),
        "arrowdown" | "down" => Some("ArrowDown"),
        "arrowleft" | "left" => Some("ArrowLeft"),
        "arrowright" | "right" => Some("ArrowRight"),
        _ => None,
    };
    match named {
        Some(key) => Ok(key.to_string()),
        None => Err(format!(
            "不支持的按键 \"{token}\"：支持 F1–F12、A–Z、0–9、Escape/Tab/Enter/Space/Backspace/Delete、方向键等"
        )),
    }
}

/// System/UX reserved keys that must not be bound to a GraceVault global hotkey.
///
/// Reserved: `Escape`, `Tab`, `Enter`, `Space`, `Backspace`, `Delete` (with any
/// modifiers), `Alt+F4` (and `Ctrl/Shift/Win` supersets of it), `Alt+Tab`,
/// `Ctrl+Esc`, `Ctrl+Alt+Delete` and `Win+L`. Pure-modifier input is rejected
/// earlier by [`HotkeyBinding::parse`] (no main key).
pub fn is_reserved(binding: &HotkeyBinding) -> bool {
    match binding.key.as_str() {
        "Escape" | "Tab" | "Enter" | "Space" | "Backspace" | "Delete" => true,
        // Alt+F4 is the system close shortcut; any stacked modifier closes too.
        "F4" if binding.alt => true,
        // Win+L locks the workstation.
        "L" if binding.win => true,
        _ => false,
    }
}

/// Validate the four hotkey strings from a settings draft.
///
/// Arguments are in canonical field order: **save, star_save, restore,
/// toggle** (`保存当前存档`, `保存并收藏`, `还原`, `显示/隐藏窗口`), matching
/// [`HotkeyAction::ALL`]. Returns human-readable Chinese errors; an empty Vec
/// means all four bindings are valid, non-reserved and pairwise distinct after
/// normalization.
///
/// Rejections:
/// - empty field → `快捷键「…」不能为空`
/// - parse failure → `快捷键「…」无效：…`
/// - reserved key → `快捷键「…」使用了系统保留键 …` (contains “保留”)
/// - duplicates after normalization (case, whitespace and modifier order are
///   normalized away by [`HotkeyBinding`]) → `快捷键重复：「A」与「B」…` (contains “重复”)
///
/// Errors are deterministic: per-field errors first in field order, then one
/// duplicate error per offending pair in `(i, j)` order.
pub fn validate_hotkeys(save: &str, star_save: &str, restore: &str, toggle: &str) -> Vec<String> {
    let raw = [save, star_save, restore, toggle];
    let mut errors: Vec<String> = Vec::new();
    let mut parsed: [Option<HotkeyBinding>; 4] = [None, None, None, None];

    for (i, text) in raw.iter().enumerate() {
        let label = HOTKEY_FIELD_LABELS[i];
        if text.trim().is_empty() {
            errors.push(format!("快捷键「{label}」不能为空"));
            continue;
        }
        match HotkeyBinding::parse(text) {
            Ok(binding) => {
                if binding.is_reserved() {
                    errors.push(format!(
                        "快捷键「{label}」使用了系统保留键 {binding}，请换一个组合（例如 F8、Ctrl+Shift+F8）"
                    ));
                }
                parsed[i] = Some(binding);
            }
            Err(reason) => errors.push(format!("快捷键「{label}」无效：{reason}")),
        }
    }

    for i in 0..raw.len() {
        for j in (i + 1)..raw.len() {
            if let (Some(a), Some(b)) = (&parsed[i], &parsed[j]) {
                if a == b {
                    errors.push(format!(
                        "快捷键重复：「{}」与「{}」不能绑定为同一按键 {}",
                        HOTKEY_FIELD_LABELS[i], HOTKEY_FIELD_LABELS[j], a
                    ));
                }
            }
        }
    }

    errors
}

/// Parse the four settings hotkey strings in canonical order. Each slot reports
/// its own parse error (including reserved keys); duplicates are **not**
/// checked here — use [`validate_hotkeys`] for that.
pub fn parse_all(
    save: &str,
    star_save: &str,
    restore: &str,
    toggle: &str,
) -> [Result<HotkeyBinding, String>; 4] {
    let raw = [save, star_save, restore, toggle];
    let mut out: [Result<HotkeyBinding, String>; 4] = [
        Err(String::new()),
        Err(String::new()),
        Err(String::new()),
        Err(String::new()),
    ];
    for (i, text) in raw.iter().enumerate() {
        let label = HOTKEY_FIELD_LABELS[i];
        out[i] = match HotkeyBinding::parse(text) {
            Ok(binding) => {
                if binding.is_reserved() {
                    Err(format!(
                        "快捷键「{label}」使用了系统保留键 {binding}，请换一个组合"
                    ))
                } else {
                    Ok(binding)
                }
            }
            Err(reason) => Err(format!("快捷键「{label}」无效：{reason}")),
        };
    }
    out
}

/// D5 defaults, in canonical order: `[F8, Shift+F8, F9, Alt+E]` for
/// `[Save, StarSave, Restore, ToggleWindow]`.
pub fn default_bindings() -> [HotkeyBinding; 4] {
    [
        HotkeyBinding {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: "F8".to_string(),
        },
        HotkeyBinding {
            ctrl: false,
            alt: false,
            shift: true,
            win: false,
            key: "F8".to_string(),
        },
        HotkeyBinding {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: "F9".to_string(),
        },
        HotkeyBinding {
            ctrl: false,
            alt: true,
            shift: false,
            win: false,
            key: "E".to_string(),
        },
    ]
}

/// The default binding for one action (D5).
pub fn default_binding_for(action: HotkeyAction) -> HotkeyBinding {
    default_bindings()[action.index()].clone()
}

/// True when `text` parses to a valid, non-reserved binding.
pub fn is_valid_hotkey_text(text: &str) -> bool {
    matches!(HotkeyBinding::parse(text), Ok(binding) if !binding.is_reserved())
}

// ===========================================================================
// 2. F9 double-press restore confirmation (US-63)
// ===========================================================================

/// The restore target the F9 state machine is currently working with.
///
/// `profile_key` is `(steam_id, filename)`; `snapshot_id` is the snapshot row
/// id. `label` is display-only (used for the first-press hint) and does NOT
/// affect target identity: two targets are the same when both the profile key
/// and the snapshot id match.
#[derive(Clone, Debug)]
pub struct F9Target {
    pub profile_key: (String, String),
    pub snapshot_id: i64,
    pub label: String,
}

impl F9Target {
    /// Build a target from `(steam_id, filename)`, a snapshot id and a display
    /// label (e.g. the snapshot's note/title and time).
    pub fn new(
        profile_key: impl Into<(String, String)>,
        snapshot_id: i64,
        label: impl Into<String>,
    ) -> Self {
        Self {
            profile_key: profile_key.into(),
            snapshot_id,
            label: label.into(),
        }
    }

    /// Same profile and same snapshot id (the label is ignored).
    pub fn same_target(&self, other: &Self) -> bool {
        self.snapshot_id == other.snapshot_id && self.profile_key == other.profile_key
    }
}

impl PartialEq for F9Target {
    fn eq(&self, other: &Self) -> bool {
        self.same_target(other)
    }
}

impl Eq for F9Target {}

/// Result of one F9 press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum F9Outcome {
    /// No restore target is available (no active profile, no visible snapshot,
    /// or a blocking modal/input state). Pending state is cleared.
    NoTarget,
    /// First valid press: show [`F9_FIRST_PRESS_HINT`] and wait up to 3 s for
    /// the second press on the same target. Does not write anything.
    FirstPress { target: F9Target },
    /// Second press within the window on the same target: wake the main window
    /// and open the restore confirmation for `target` (never writes directly,
    /// US-63/D4). Pending state is cleared.
    Confirm { target: F9Target },
}

impl F9Outcome {
    /// The target this outcome refers to, if any.
    pub fn target(&self) -> Option<&F9Target> {
        match self {
            F9Outcome::NoTarget => None,
            F9Outcome::FirstPress { target } | F9Outcome::Confirm { target } => Some(target),
        }
    }

    pub fn is_no_target(&self) -> bool {
        matches!(self, F9Outcome::NoTarget)
    }

    pub fn is_first_press(&self) -> bool {
        matches!(self, F9Outcome::FirstPress { .. })
    }

    pub fn is_confirm(&self) -> bool {
        matches!(self, F9Outcome::Confirm { .. })
    }
}

#[derive(Clone, Debug)]
struct PendingF9 {
    target: F9Target,
    at_ms: u64,
}

/// Fake-clock F9 double-press state machine (US-63).
///
/// - `press(now_ms, None)` → [`F9Outcome::NoTarget`] and clears any pending press.
/// - First `press(now_ms, Some(target))` → [`F9Outcome::FirstPress`] and records
///   the pending target at `now_ms`.
/// - The next `press` with the **same target** (same profile key + snapshot id)
///   at `elapsed <= F9_DOUBLE_PRESS_WINDOW_MS` (3 000 ms, inclusive) →
///   [`F9Outcome::Confirm`] and clears pending, so a third press starts over.
/// - `elapsed > 3 000 ms`, a different target, or a clock that went backwards →
///   treated as a fresh [`F9Outcome::FirstPress`] (the old pending press is
///   replaced).
/// - `reset()` cancels any pending press (cancel, profile switch, operation
///   complete, modal opened, tray action, after confirm, …).
///
/// The timer never reads the clock itself and never performs a restore.
#[derive(Clone, Debug, Default)]
pub struct F9Timer {
    pending: Option<PendingF9>,
}

/// Alias matching the "restore double-press" wording in the spec.
pub type RestoreDoublePress = F9Timer;

impl F9Timer {
    pub fn new() -> Self {
        Self { pending: None }
    }

    /// Feed one F9 press at `now_ms`. See the type docs for the transitions.
    pub fn press(&mut self, now_ms: u64, target: Option<F9Target>) -> F9Outcome {
        let target = match target {
            Some(target) => target,
            None => {
                // Nothing can be restored right now: drop any pending press so a
                // later press starts a fresh double-press cycle.
                self.pending = None;
                return F9Outcome::NoTarget;
            }
        };

        let confirmed = match &self.pending {
            Some(pending) => {
                pending.target.same_target(&target)
                    && matches!(
                        now_ms.checked_sub(pending.at_ms),
                        Some(elapsed) if elapsed <= F9_DOUBLE_PRESS_WINDOW_MS
                    )
            }
            None => false,
        };

        if confirmed {
            self.pending = None;
            F9Outcome::Confirm { target }
        } else {
            self.pending = Some(PendingF9 {
                target: target.clone(),
                at_ms: now_ms,
            });
            F9Outcome::FirstPress { target }
        }
    }

    /// Cancel any pending first press.
    pub fn reset(&mut self) {
        self.pending = None;
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The pending target, if any (clone; the timer keeps ownership).
    pub fn pending(&self) -> Option<F9Target> {
        self.pending.as_ref().map(|pending| pending.target.clone())
    }

    /// `now_ms` of the pending first press, if any.
    pub fn pending_since_ms(&self) -> Option<u64> {
        self.pending.as_ref().map(|pending| pending.at_ms)
    }

    /// True when a pending press is still inside the 3 s window at `now_ms`.
    pub fn is_pending_at(&self, now_ms: u64) -> bool {
        match &self.pending {
            Some(pending) => matches!(
                now_ms.checked_sub(pending.at_ms),
                Some(elapsed) if elapsed <= F9_DOUBLE_PRESS_WINDOW_MS
            ),
            None => false,
        }
    }

    /// Expire the pending press if its window has passed at `now_ms`; returns
    /// the dropped target so the shell can clear the first-press hint. Does
    /// nothing while the press is still inside the window.
    pub fn expire(&mut self, now_ms: u64) -> Option<F9Target> {
        let expired = match &self.pending {
            Some(pending) => !matches!(
                now_ms.checked_sub(pending.at_ms),
                Some(elapsed) if elapsed <= F9_DOUBLE_PRESS_WINDOW_MS
            ),
            None => false,
        };
        if expired {
            self.pending.take().map(|pending| pending.target)
        } else {
            None
        }
    }
}

// ===========================================================================
// 3. Close behavior (US-59)
// ===========================================================================

/// `关闭行为` setting (US-59).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloseBehavior {
    /// `每次询问`: show the close dialog on every close request.
    Ask,
    /// `最小化到托盘`: hide the main window to the tray.
    Tray,
    /// `直接退出`: exit directly (after in-flight writes finish).
    Exit,
}

impl CloseBehavior {
    /// All values in settings-UI order: ask, tray, exit.
    pub const ALL: [CloseBehavior; 3] =
        [CloseBehavior::Ask, CloseBehavior::Tray, CloseBehavior::Exit];

    /// Parse a settings value: case-insensitive, surrounding whitespace ignored.
    /// Only `ask`, `tray` and `exit` are accepted.
    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(CloseBehavior::Ask),
            "tray" => Some(CloseBehavior::Tray),
            "exit" => Some(CloseBehavior::Exit),
            _ => None,
        }
    }

    /// Canonical persisted value: `ask` | `tray` | `exit`.
    pub fn as_str(self) -> &'static str {
        match self {
            CloseBehavior::Ask => "ask",
            CloseBehavior::Tray => "tray",
            CloseBehavior::Exit => "exit",
        }
    }

    /// Chinese settings label: `每次询问` / `最小化到托盘` / `直接退出`.
    pub fn label(self) -> &'static str {
        match self {
            CloseBehavior::Ask => "每次询问",
            CloseBehavior::Tray => "最小化到托盘",
            CloseBehavior::Exit => "直接退出",
        }
    }

    /// Apply this behavior in a context (same as [`decide_close`]).
    pub fn decide(self, ctx: CloseContext) -> CloseDecision {
        decide_close(self, ctx)
    }
}

impl fmt::Display for CloseBehavior {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CloseBehavior {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "关闭行为无效：只能是 ask（每次询问）/ tray（最小化到托盘）/ exit（直接退出）（当前 \"{}\"）",
                s.trim()
            )
        })
    }
}

/// Why a close request arrived. `system_shutdown` and `tray_quit` bypass the
/// `ask` dialog (US-59): the OS is ending the session, or the user explicitly
/// chose 退出 from the tray menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloseContext {
    pub system_shutdown: bool,
    pub tray_quit: bool,
}

impl CloseContext {
    /// A normal close request: title-bar ×, Alt+F4, taskbar close.
    pub fn normal() -> Self {
        Self {
            system_shutdown: false,
            tray_quit: false,
        }
    }

    /// True when the request must exit without asking (system shutdown/logoff
    /// or tray 退出).
    pub fn bypasses_ask(&self) -> bool {
        self.system_shutdown || self.tray_quit
    }
}

/// What the shell should do for a close request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloseDecision {
    /// Show the close-ask dialog (US-59); do not close/hide yet.
    Ask,
    /// Hide the main window to the tray; the process keeps running.
    HideToTray,
    /// Exit the application (after in-flight writes finish).
    Exit,
}

impl CloseDecision {
    /// Stable machine token for logs: `ask` | `hide_to_tray` | `exit`.
    pub fn as_str(self) -> &'static str {
        match self {
            CloseDecision::Ask => "ask",
            CloseDecision::HideToTray => "hide_to_tray",
            CloseDecision::Exit => "exit",
        }
    }

    pub fn is_exit(self) -> bool {
        matches!(self, CloseDecision::Exit)
    }

    pub fn hides_to_tray(self) -> bool {
        matches!(self, CloseDecision::HideToTray)
    }

    pub fn asks(self) -> bool {
        matches!(self, CloseDecision::Ask)
    }
}

/// US-59 close policy table:
///
/// | behavior | system shutdown / tray quit | normal |
/// |----------|-----------------------------|--------|
/// | `Ask`    | `Exit`                      | `Ask`  |
/// | `Tray`   | `Exit`                      | `HideToTray` |
/// | `Exit`   | `Exit`                      | `Exit` |
///
/// System shutdown/logoff and an explicit tray 退出 always exit, regardless of
/// the setting (no dialog, no hiding).
pub fn decide_close(behavior: CloseBehavior, ctx: CloseContext) -> CloseDecision {
    if ctx.system_shutdown || ctx.tray_quit {
        return CloseDecision::Exit;
    }
    match behavior {
        CloseBehavior::Ask => CloseDecision::Ask,
        CloseBehavior::Tray => CloseDecision::HideToTray,
        CloseBehavior::Exit => CloseDecision::Exit,
    }
}

/// The three choices in the close-ask dialog (US-59). `Cancel` is the default
/// focus (Esc / × also cancel).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloseAskChoice {
    MinimizeToTray,
    Exit,
    Cancel,
}

impl CloseAskChoice {
    /// Dialog button order: `最小化到托盘`, `直接退出`, `取消`.
    pub const ALL: [CloseAskChoice; 3] = [
        CloseAskChoice::MinimizeToTray,
        CloseAskChoice::Exit,
        CloseAskChoice::Cancel,
    ];

    /// Button label (also used as the accessible name).
    pub fn label(self) -> &'static str {
        match self {
            CloseAskChoice::MinimizeToTray => "最小化到托盘",
            CloseAskChoice::Exit => "直接退出",
            CloseAskChoice::Cancel => "取消",
        }
    }

    /// True for the choice that ends the process (never the default focus).
    pub fn is_destructive(self) -> bool {
        matches!(self, CloseAskChoice::Exit)
    }
}

/// Local UI state of the close-ask dialog. `default_focus` is always
/// [`CloseAskChoice::Cancel`] so Enter never confirms a destructive choice
/// (US-59); `remember` backs the `以后都这样（可在设置改回）` checkbox and is
/// reset each time the dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseAskState {
    pub remember: bool,
    pub default_focus: CloseAskChoice,
}

impl Default for CloseAskState {
    fn default() -> Self {
        Self {
            remember: false,
            default_focus: CloseAskChoice::Cancel,
        }
    }
}

impl CloseAskState {
    /// Fresh dialog state: `remember = false`, focus on `取消`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the `以后都这样` checkbox state.
    pub fn set_remember(&mut self, remember: bool) {
        self.remember = remember;
    }

    /// Flip the `以后都这样` checkbox state.
    pub fn toggle_remember(&mut self) {
        self.remember = !self.remember;
    }

    /// Reset to a freshly opened dialog (`remember = false`, focus on `取消`).
    pub fn reset(&mut self) {
        self.remember = false;
        self.default_focus = CloseAskChoice::Cancel;
    }
}

/// Result of resolving the close-ask dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseAskResult {
    /// What to do with the window. `Ask` is returned for `Cancel` and means
    /// "stay in the window, close the dialog" (do **not** re-open it).
    pub action: CloseDecision,
    /// `Some(behavior)` when the user chose 托盘/退出 with `以后都这样`
    /// checked: persist it via `AppService::set_close_behavior_only` (no
    /// prune). `None` otherwise.
    pub persist_behavior: Option<CloseBehavior>,
}

impl CloseAskResult {
    /// True when the window should stay open (cancel).
    pub fn stays_open(&self) -> bool {
        matches!(self.action, CloseDecision::Ask)
    }

    /// True when the window should hide to the tray.
    pub fn hides_to_tray(&self) -> bool {
        matches!(self.action, CloseDecision::HideToTray)
    }

    /// True when the application should exit.
    pub fn should_exit(&self) -> bool {
        matches!(self.action, CloseDecision::Exit)
    }
}

/// Resolve the close-ask dialog (US-59).
///
/// - `Cancel` → stay open (`action: Ask`), persist nothing even if `remember`.
/// - `MinimizeToTray` → `HideToTray`; with `remember` persist `tray`.
/// - `Exit` → `Exit`; with `remember` persist `exit`.
///
/// Without `remember` nothing is persisted. `persist_behavior` is applied by
/// the shell through `AppService::set_close_behavior_only`, which never prunes
/// and never touches other settings.
pub fn resolve_close_ask(choice: CloseAskChoice, remember: bool) -> CloseAskResult {
    match choice {
        CloseAskChoice::Cancel => CloseAskResult {
            action: CloseDecision::Ask,
            persist_behavior: None,
        },
        CloseAskChoice::MinimizeToTray => CloseAskResult {
            action: CloseDecision::HideToTray,
            persist_behavior: if remember {
                Some(CloseBehavior::Tray)
            } else {
                None
            },
        },
        CloseAskChoice::Exit => CloseAskResult {
            action: CloseDecision::Exit,
            persist_behavior: if remember {
                Some(CloseBehavior::Exit)
            } else {
                None
            },
        },
    }
}

/// Close-ask dialog title (US-59).
pub fn close_confirm_title() -> &'static str {
    "关闭 GraceVault"
}

/// Close-ask dialog body (US-59): explain what each choice does, including that
/// background auto-backup/hotkeys keep running after minimizing to tray.
pub fn close_confirm_body() -> &'static str {
    "要如何处理主窗口？\n最小化到托盘：隐藏主窗口，后台自动备份、热键和托盘继续工作。\n直接退出：结束 GraceVault，正在进行的写操作会先完成。"
}

/// `以后都这样（可在设置改回）` checkbox label (US-59).
pub fn close_remember_label() -> &'static str {
    "以后都这样（可在设置改回）"
}

/// Button label for a close-ask choice (US-59).
pub fn close_choice_label(choice: CloseAskChoice) -> &'static str {
    choice.label()
}

/// Dialog choices in visual order: `最小化到托盘`, `直接退出`, `取消`.
pub fn close_confirm_choices() -> [CloseAskChoice; 3] {
    CloseAskChoice::ALL
}

/// The choice that receives initial focus: always `取消` (US-59).
pub fn close_confirm_default_focus() -> CloseAskChoice {
    CloseAskChoice::Cancel
}

// ===========================================================================
// 4. Tray view model (US-62)
// ===========================================================================

/// Lightweight snapshot facts needed to build the tray menu. Callers map
/// `SnapshotRecord` → `TraySnapshot` (no I/O here).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraySnapshot {
    pub id: i64,
    pub title: String,
    pub note: String,
    /// UTC seconds (same unit as `SnapshotRecord::created_at`).
    pub created_at: i64,
    pub starred: bool,
    /// `(steam_id, filename)`.
    pub profile_key: (String, String),
    pub deleted: bool,
    /// `manual` | `auto` | `launch` | `exit` | `pre_restore`.
    pub category: String,
}

impl TraySnapshot {
    /// Visible in the tray recent list: not soft-deleted and not a `pre_restore`
    /// restore point.
    pub fn is_visible(&self) -> bool {
        !self.deleted && self.category != "pre_restore"
    }

    /// Display title: the trimmed note when non-empty, otherwise the trimmed
    /// snapshot title (matches the app's "note overrides title" rule).
    pub fn display_title(&self) -> &str {
        let note = self.note.trim();
        if note.is_empty() {
            self.title.trim()
        } else {
            note
        }
    }
}

/// The active profile as far as the tray is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayActiveProfile {
    /// `(steam_id, filename)`.
    pub profile_key: (String, String),
    /// Display name (character name / profile label), e.g. for tooltips.
    pub display_name: String,
    /// Whether the live save file currently exists on disk. Save / star-save
    /// are disabled for vault-only profiles (nothing to read).
    pub on_disk: bool,
}

impl TrayActiveProfile {
    pub fn new(
        profile_key: impl Into<(String, String)>,
        display_name: impl Into<String>,
        on_disk: bool,
    ) -> Self {
        Self {
            profile_key: profile_key.into(),
            display_name: display_name.into(),
            on_disk,
        }
    }

    /// Filename part of the profile key.
    pub fn filename(&self) -> &str {
        &self.profile_key.1
    }

    /// Non-empty display name, falling back to the save filename.
    pub fn label(&self) -> &str {
        let name = self.display_name.trim();
        if name.is_empty() {
            self.filename()
        } else {
            name
        }
    }
}

/// One entry of the tray's "recent snapshots" section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayRecentItem {
    pub snapshot_id: i64,
    /// `(steam_id, filename)` of the profile this snapshot belongs to; tray
    /// events must carry this plus `snapshot_id` (never only the index).
    pub profile_key: (String, String),
    /// `[★ ]HH:MM · 标题` where 标题 prefers the note (see [`format_recent_label`]).
    pub label: String,
    /// Always true for items present in `TrayView::recent`.
    pub enabled: bool,
}

/// Canonical tray menu item ids. `TrayItemId::key()` yields the stable event
/// keys `show`, `save`, `star_save`, `recent:0`..`recent:2`, `quit`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TrayItemId {
    Show,
    Save,
    StarSave,
    Recent(usize),
    Quit,
}

impl TrayItemId {
    /// Stable string key for menu-event routing: `show`, `save`, `star_save`,
    /// `recent:<index>`, `quit`.
    pub fn key(&self) -> String {
        match self {
            TrayItemId::Show => "show".to_string(),
            TrayItemId::Save => "save".to_string(),
            TrayItemId::StarSave => "star_save".to_string(),
            TrayItemId::Recent(index) => format!("recent:{index}"),
            TrayItemId::Quit => "quit".to_string(),
        }
    }

    /// Inverse of [`TrayItemId::key`]; unknown strings return `None`.
    pub fn parse(key: &str) -> Option<Self> {
        match key {
            "show" => Some(TrayItemId::Show),
            "save" => Some(TrayItemId::Save),
            "star_save" => Some(TrayItemId::StarSave),
            "quit" => Some(TrayItemId::Quit),
            other => other
                .strip_prefix("recent:")
                .and_then(|index| index.parse::<usize>().ok())
                .map(TrayItemId::Recent),
        }
    }
}

/// Format UTC seconds as `HH:MM` (24-hour, day-wrapped). Pure and timezone-free
/// so tray labels are deterministic in tests; the shell may re-format in local
/// time for display if desired.
pub fn format_hhmm_utc(unix_secs: i64) -> String {
    let secs_of_day = unix_secs.rem_euclid(86_400);
    format!(
        "{:02}:{:02}",
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60
    )
}

/// Build a recent-item label: `[★ ]HH:MM · 标题`, where 标题 is the note when
/// non-empty, otherwise the snapshot title (both trimmed).
pub fn format_recent_label(created_at: i64, starred: bool, title: &str, note: &str) -> String {
    let name = {
        let note = note.trim();
        if note.is_empty() {
            title.trim()
        } else {
            note
        }
    };
    let star = if starred { "★ " } else { "" };
    format!("{star}{} · {name}", format_hhmm_utc(created_at))
}

/// `显示主窗口` when the main window is hidden, `隐藏主窗口` when it is shown.
pub fn show_label_for(main_visible: bool) -> &'static str {
    if main_visible {
        TRAY_HIDE_LABEL
    } else {
        TRAY_SHOW_LABEL
    }
}

/// `保存当前存档（F8）`; falls back to `保存当前存档` when the hotkey text is
/// empty. The hotkey is rendered as given (pass the canonical display string).
pub fn tray_save_label(hotkey: &str) -> String {
    let hotkey = hotkey.trim();
    if hotkey.is_empty() {
        TRAY_SAVE_LABEL.to_string()
    } else {
        format!("{TRAY_SAVE_LABEL}（{hotkey}）")
    }
}

/// `收藏保存（Shift+F8）`; falls back to `收藏保存` when the hotkey text is empty.
pub fn tray_star_save_label(hotkey: &str) -> String {
    let hotkey = hotkey.trim();
    if hotkey.is_empty() {
        TRAY_STAR_SAVE_LABEL.to_string()
    } else {
        format!("{TRAY_STAR_SAVE_LABEL}（{hotkey}）")
    }
}

/// The pure tray menu view for the current active profile / snapshots.
///
/// Build it with [`build_tray_view`], then (optionally) refine the
/// visibility-dependent labels with `with_main_visible` and the hotkey-aware
/// labels with `with_hotkeys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayView {
    /// The active profile, if any; also used by the shell for the tooltip.
    pub active_profile: Option<TrayActiveProfile>,
    /// Newest-first, at most 3 visible snapshots of the active profile.
    pub recent: Vec<TrayRecentItem>,
    /// `保存当前存档` enabled: active profile whose live save exists on disk.
    pub can_save: bool,
    /// `收藏保存` enabled: same condition as `can_save`.
    pub can_star_save: bool,
    /// True when `recent` is non-empty (the recent section has enabled items).
    pub can_recent: bool,
    /// `显示主窗口` / `隐藏主窗口`; call [`TrayView::set_main_visible`] with
    /// the observed visibility before rendering.
    pub show_label: String,
    /// `保存当前存档（F8）`; refine with [`TrayView::with_hotkeys`].
    pub save_label: String,
    /// `收藏保存（Shift+F8）`; refine with [`TrayView::with_hotkeys`].
    pub star_save_label: String,
}

impl TrayView {
    /// Reflect the observed main-window visibility in `show_label`.
    pub fn set_main_visible(&mut self, main_visible: bool) {
        self.show_label = show_label_for(main_visible).to_string();
    }

    /// Builder form of [`TrayView::set_main_visible`].
    pub fn with_main_visible(mut self, main_visible: bool) -> Self {
        self.set_main_visible(main_visible);
        self
    }

    /// Append the current hotkey display strings to the save labels.
    pub fn with_hotkeys(mut self, save_hotkey: &str, star_save_hotkey: &str) -> Self {
        self.save_label = tray_save_label(save_hotkey);
        self.star_save_label = tray_star_save_label(star_save_hotkey);
        self
    }

    /// The recent entry at `index` (0-based, same order as the menu).
    pub fn recent_item(&self, index: usize) -> Option<&TrayRecentItem> {
        self.recent.get(index)
    }

    /// Canonical menu item order: `show`, `save`, `star_save`, `recent:0..n`,
    /// `quit`.
    pub fn item_ids(&self) -> Vec<TrayItemId> {
        let mut ids = vec![TrayItemId::Show, TrayItemId::Save, TrayItemId::StarSave];
        for index in 0..self.recent.len() {
            ids.push(TrayItemId::Recent(index));
        }
        ids.push(TrayItemId::Quit);
        ids
    }

    /// Whether the menu item with this id should be enabled in the current
    /// view: `show`/`quit` always, `save`/`star_save` per `can_save`, and
    /// `recent:i` only for existing recent entries.
    pub fn item_enabled(&self, id: &TrayItemId) -> bool {
        match id {
            TrayItemId::Show | TrayItemId::Quit => true,
            TrayItemId::Save | TrayItemId::StarSave => self.can_save,
            TrayItemId::Recent(index) => *index < self.recent.len(),
        }
    }
}

/// Build the tray view (US-62).
///
/// - `active_profile`: the current profile; `None` → no recent entries and
///   save/star-save disabled.
/// - `snapshots`: candidate rows (may contain other profiles, deleted rows and
///   `pre_restore` rows — they are filtered here). Only rows whose
///   `profile_key` matches the active profile, with `deleted == false` and
///   `category != "pre_restore"`, are eligible.
/// - `max_recent`: clamped to `0..=TRAY_RECENT_LIMIT` (3). Sorted by
///   `created_at` DESC, then `id` DESC (stable, deterministic).
///
/// `can_save` / `can_star_save` are true only when there is an active profile
/// whose live save is on disk — saving the *first* snapshot of a profile with no
/// snapshots yet must stay possible. `can_recent` is true only when `recent` is
/// non-empty. `show_label` starts as `显示主窗口`; call
/// [`TrayView::set_main_visible`] / `with_main_visible` to reflect actual
/// visibility.
pub fn build_tray_view(
    active_profile: Option<&TrayActiveProfile>,
    snapshots: &[TraySnapshot],
    max_recent: usize,
) -> TrayView {
    let limit = max_recent.min(TRAY_RECENT_LIMIT);
    let active = active_profile.cloned();

    let mut recent: Vec<TrayRecentItem> = Vec::new();
    if let Some(active) = &active {
        if limit > 0 {
            let mut candidates: Vec<&TraySnapshot> = snapshots
                .iter()
                .filter(|snapshot| {
                    snapshot.is_visible()
                        && snapshot.profile_key.0 == active.profile_key.0
                        && snapshot
                            .profile_key
                            .1
                            .eq_ignore_ascii_case(&active.profile_key.1)
                })
                .collect();
            candidates.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| b.id.cmp(&a.id))
            });
            candidates.truncate(limit);
            recent = candidates
                .into_iter()
                .map(|snapshot| TrayRecentItem {
                    snapshot_id: snapshot.id,
                    profile_key: (
                        snapshot.profile_key.0.clone(),
                        snapshot.profile_key.1.clone(),
                    ),
                    label: format_recent_label(
                        snapshot.created_at,
                        snapshot.starred,
                        &snapshot.title,
                        &snapshot.note,
                    ),
                    enabled: true,
                })
                .collect();
        }
    }

    let can_save = active.as_ref().map_or(false, |profile| profile.on_disk);
    let can_recent = !recent.is_empty();

    TrayView {
        active_profile: active,
        recent,
        can_save,
        can_star_save: can_save,
        can_recent,
        show_label: TRAY_SHOW_LABEL.to_string(),
        save_label: TRAY_SAVE_LABEL.to_string(),
        star_save_label: TRAY_STAR_SAVE_LABEL.to_string(),
    }
}

// ===========================================================================
// 5. Auto-start value / single-instance names / log redaction
// ===========================================================================

/// Registry command for the auto-start Run value: the bare exe path wrapped in
/// double quotes, so spaces and non-ASCII (e.g. Chinese) directories are safe
/// when Windows parses the command line. The path is preserved verbatim (no
/// trimming/canonicalization).
///
/// An empty path yields an empty string; callers must reject that before
/// writing a registry value (there is nothing to auto-start).
pub fn autostart_command(exe: &Path) -> String {
    let raw = exe.as_os_str().to_string_lossy();
    if raw.is_empty() {
        return String::new();
    }
    format!("\"{raw}\"")
}

/// Kernel object names for the single-instance guard (US-65): one named mutex
/// (`CreateMutexW`; the first instance owns it) and one auto-reset event that a
/// second instance signals before exiting so the owner can bring its window to
/// the foreground.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InstanceNames {
    pub mutex: String,
    pub wake_event: String,
}

impl InstanceNames {
    pub fn new(mutex: impl Into<String>, wake_event: impl Into<String>) -> Self {
        Self {
            mutex: mutex.into(),
            wake_event: wake_event.into(),
        }
    }
}

/// Production names: `Local\GraceVault.SingleInstance.v1` and
/// `Local\GraceVault.SecondLaunch.v1` (per-session namespace).
pub fn default_instance_names() -> InstanceNames {
    InstanceNames {
        mutex: DEFAULT_INSTANCE_MUTEX.to_string(),
        wake_event: DEFAULT_INSTANCE_EVENT.to_string(),
    }
}

/// Test-only names derived from `tag`: `Local\GraceVault.Test.<tag>.SingleInstance.v1`
/// and `Local\GraceVault.Test.<tag>.SecondLaunch.v1`. They live under the
/// `.Test.` namespace, so they can never collide with the production names or
/// the real app's single-instance guard.
///
/// `tag` is sanitized: trimmed, characters outside `[A-Za-z0-9_.-]` become `_`,
/// at most 48 characters, and an empty tag becomes `default`. Kernel object
/// names are case-insensitive on Windows.
pub fn test_instance_names(tag: &str) -> InstanceNames {
    let tag = sanitize_instance_tag(tag);
    InstanceNames {
        mutex: format!(r"Local\GraceVault.Test.{tag}.SingleInstance.v1"),
        wake_event: format!(r"Local\GraceVault.Test.{tag}.SecondLaunch.v1"),
    }
}

fn sanitize_instance_tag(tag: &str) -> String {
    let mut out = String::new();
    for c in tag.trim().chars() {
        if out.chars().count() >= 48 {
            break;
        }
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "default".to_string()
    } else {
        out
    }
}

/// Redact a SteamID for logs (US-77): never log the full id. Long ids keep only
/// their last 4 characters prefixed with `…` (e.g. `…4970`); ids of 4 or fewer
/// characters become `****`; an empty id stays empty.
pub fn redact_steam_id(steam_id: &str) -> String {
    let cleaned = steam_id.trim();
    let total = cleaned.chars().count();
    if total == 0 {
        return String::new();
    }
    if total <= 4 {
        return "****".to_string();
    }
    let tail: String = cleaned.chars().skip(total - 4).collect();
    format!("…{tail}")
}

/// Log-safe profile label: `ER0000.sl2（SteamID …4970）` (the save filename plus
/// the redacted SteamID). The full SteamID never appears.
pub fn log_profile_label(filename: &str, steam_id: &str) -> String {
    let filename = filename.trim();
    let redacted = redact_steam_id(steam_id);
    match (filename.is_empty(), redacted.is_empty()) {
        (true, true) => String::new(),
        (false, true) => filename.to_string(),
        (true, false) => format!("SteamID {redacted}"),
        (false, false) => format!("{filename}（SteamID {redacted}）"),
    }
}

// ===========================================================================
// Unit tests for pure helpers that only make sense next to their internals.
// The full Batch 4 acceptance matrix lives in `tests/desktop_b4.rs`.
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_key_accepts_aliases_and_rejects_f13() {
        assert_eq!(normalize_key("esc").unwrap(), "Escape");
        assert_eq!(normalize_key("Return").unwrap(), "Enter");
        assert_eq!(normalize_key("del").unwrap(), "Delete");
        assert_eq!(normalize_key("spacebar").unwrap(), "Space");
        assert_eq!(normalize_key("up").unwrap(), "ArrowUp");
        assert_eq!(normalize_key("pgdn").unwrap(), "PageDown");
        assert_eq!(normalize_key("f12").unwrap(), "F12");
        assert_eq!(normalize_key("a").unwrap(), "A");
        assert_eq!(normalize_key("7").unwrap(), "7");
        assert!(normalize_key("f13").is_err());
        assert!(normalize_key("f0").is_err());
        assert!(normalize_key("f08").is_err());
        assert!(normalize_key("foo").is_err());
        assert!(normalize_key("ab").is_err());
    }

    #[test]
    fn sanitize_instance_tag_is_stable_and_safe() {
        assert_eq!(sanitize_instance_tag("  "), "default");
        assert_eq!(sanitize_instance_tag("b4-a_1.x"), "b4-a_1.x");
        assert_eq!(sanitize_instance_tag(r"a\b/c d"), "a_b_c_d");
        assert_eq!(sanitize_instance_tag(&"x".repeat(100)).chars().count(), 48);
    }
}

//! Global hotkeys (US-60/63/64/82) on top of `global-hotkey 0.8`.
//!
//! # API (lead wiring)
//!
//! ```ignore
//! let mut hotkeys = desktop::hotkeys::HotkeyManager::new(tx.clone())?;
//! // Initial registration from settings (validation errors are Chinese strings):
//! let specs = desktop::hotkeys::specs_from_strings(&s.hotkey_save, &s.hotkey_star_save,
//!                                                   &s.hotkey_restore, &s.hotkey_toggle_window)?;
//! hotkeys.apply(&[], &specs)?;              // Err(Vec<String>) → persistent warning
//! // Settings saved with new bindings:
//! match hotkeys.apply(&old_specs, &new_specs) { Ok(()) => ..., Err(errors) => { /* old keys
//!     are registered again; surface errors per item; keep old settings */ } }
//! // Hotkey capture mode (settings modal): pause global registration so F8/F9/etc.
//! // reach the capture text field instead of being swallowed by the OS:
//! hotkeys.suspend()?;   // remembers the logical bindings, unregisters all
//! hotkeys.resume()?;    // cancel capture → re-register remembered bindings
//! // Save success while suspended: `apply(&old, &new)` always ends suspension and
//! // registers `new` (a following `resume()` is a harmless no-op).
//! // Save failure while suspended: `apply` rolls back and re-registers old keys;
//! // if the capture UI is still active, call `suspend()` again.
//! // Quit: `drop(hotkeys)` unregisters everything.
//! ```
//!
//! # Design notes
//!
//! * `GlobalHotKeyEvent::set_event_handler` is installed **before** the first
//!   `GlobalHotKeyManager` is created (global-hotkey stores the handler in a
//!   once-cell that an early event would freeze to `None`). The handler is
//!   installed once per process and reads a static router (`generation`, sender,
//!   `id -> HotkeyAction` map); `HotkeyManager::new` points the router at the new
//!   sender. Only `Pressed` is forwarded as `DesktopEvent::Hotkey { action, at_ms }`.
//! * `HotKey::id()` in global-hotkey 0.8 is `(mods << 16) | key`, i.e. stable
//!   for a given normalized binding; the router maps that id to the action.
//! * [`apply`](HotkeyManager::apply) is **transactional**: it converts all new
//!   bindings first (unsupported key → `Err` without touching anything), then
//!   unregisters the keys it actually holds, then registers the new ones. On any
//!   unregister/register error it unregisters the newly registered keys, restores
//!   the previous set (`old` is used for restoration when nothing was
//!   registered, e.g. after `suspend`), returns **per-item** Chinese errors, and
//!   leaves `current()` equal to the old set. Old keys are usable again after a
//!   failed save.
//! * `suspend()`/`resume()` implement the capture-mode pause. `apply` always
//!   leaves the manager un-suspended.
//! * Supported keys are all keys accepted by `gracevault_core::desktop`:
//!   `F1..F12`, `A..Z`, `0..9`, `Escape`, `Tab`, `Enter`, `Space`, `Backspace`,
//!   `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `ArrowUp/Down/Left/Right`,
//!   with any combination of `Ctrl`/`Alt`/`Shift`/`Win`.
//! * Windows notes: `F12` is reserved by the OS debugger and single-key
//!   `Escape`/`Tab`/`Enter`/`Space` are rejected by core validation; `Win+...`
//!   combos may be claimed by the shell (registration error is reported, never
//!   panics).
//!
//! # Threading
//!
//! Create/apply/suspend/resume/drop on the GPUI foreground thread (the
//! global-hotkey manager creates its hidden window on the calling thread and
//! needs that thread's message loop to receive `WM_HOTKEY`). Callbacks only
//! look up the router and `Sender::send` (non-blocking unbounded mpsc).

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gracevault_core::desktop::{
    HotkeyAction, HotkeyBinding, default_bindings, parse_all, validate_hotkeys,
};

use super::{DesktopEvent, DesktopEventSender, logging, now_ms};

/// One `(action, binding)` pair: the unit accepted by
/// [`HotkeyManager::apply`], [`HotkeyManager::suspend`] is implicit etc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub action: HotkeyAction,
    pub binding: HotkeyBinding,
}

impl HotkeySpec {
    pub fn new(action: HotkeyAction, binding: HotkeyBinding) -> Self {
        Self { action, binding }
    }
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={}", self.action.setting_field(), self.binding)
    }
}

/// The four default bindings: `[Save=F8, StarSave=Shift+F8, Restore=F9, ToggleWindow=Alt+E]`
/// (D5, same values as `gracevault_core::desktop::default_bindings()`).
pub fn default_specs() -> Vec<HotkeySpec> {
    let bindings = default_bindings();
    HotkeyAction::ALL
        .iter()
        .zip(bindings)
        .map(|(action, binding)| HotkeySpec::new(*action, binding))
        .collect()
}

/// Parse the four settings strings (`保存当前存档`, `保存并收藏`, `还原`,
/// `显示/隐藏窗口` order) into specs. Runs core `validate_hotkeys` first
/// (parse errors, reserved keys, duplicates → per-item Chinese errors), then
/// checks that every key is supported by the OS layer. `Err` carries one or
/// more human-readable messages; on `Err` nothing is registered.
pub fn specs_from_strings(
    save: &str,
    star_save: &str,
    restore: &str,
    toggle: &str,
) -> Result<Vec<HotkeySpec>, Vec<String>> {
    let validation = validate_hotkeys(save, star_save, restore, toggle);
    if !validation.is_empty() {
        return Err(validation);
    }
    let parsed = parse_all(save, star_save, restore, toggle);
    let mut specs = Vec::with_capacity(4);
    let mut errors = Vec::new();
    for (action, result) in HotkeyAction::ALL.into_iter().zip(parsed) {
        match result {
            Ok(binding) => match to_hotkey(&binding) {
                Ok(_) => specs.push(HotkeySpec::new(action, binding)),
                Err(e) => errors.push(format!(
                    "快捷键「{}」暂不支持：{}（{}）",
                    action.label(),
                    binding,
                    e
                )),
            },
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(specs)
    } else {
        Err(errors)
    }
}

/// Convert a core `HotkeyBinding` to a global-hotkey `HotKey`. Returns a
/// Chinese error for keys outside the supported set (core itself only produces
/// supported keys; this guards hand-built bindings).
pub fn to_hotkey(binding: &HotkeyBinding) -> Result<HotKey, String> {
    let code = key_to_code(&binding.key).ok_or_else(|| {
        format!(
            "不支持的全局热键按键 \"{}\"（仅支持 F1–F12、A–Z、0–9、Escape/Tab/Enter/Space/Backspace/Delete/Insert/Home/End/PageUp/PageDown/方向键）",
            binding.key
        )
    })?;
    let mut mods = Modifiers::empty();
    if binding.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if binding.alt {
        mods |= Modifiers::ALT;
    }
    if binding.shift {
        mods |= Modifiers::SHIFT;
    }
    if binding.win {
        mods |= Modifiers::SUPER;
    }
    Ok(HotKey::new(
        if mods.is_empty() { None } else { Some(mods) },
        code,
    ))
}

/// Core canonical key name → `keyboard-types::Code`. All keys accepted by
/// `gracevault_core::desktop::HotkeyBinding::parse` are covered.
pub fn key_to_code(key: &str) -> Option<Code> {
    let key = key.trim();
    let upper = key.to_ascii_uppercase();
    let code = match upper.as_str() {
        "F1" => Code::F1,
        "F2" => Code::F2,
        "F3" => Code::F3,
        "F4" => Code::F4,
        "F5" => Code::F5,
        "F6" => Code::F6,
        "F7" => Code::F7,
        "F8" => Code::F8,
        "F9" => Code::F9,
        "F10" => Code::F10,
        "F11" => Code::F11,
        "F12" => Code::F12,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "A" => Code::KeyA,
        "B" => Code::KeyB,
        "C" => Code::KeyC,
        "D" => Code::KeyD,
        "E" => Code::KeyE,
        "F" => Code::KeyF,
        "G" => Code::KeyG,
        "H" => Code::KeyH,
        "I" => Code::KeyI,
        "J" => Code::KeyJ,
        "K" => Code::KeyK,
        "L" => Code::KeyL,
        "M" => Code::KeyM,
        "N" => Code::KeyN,
        "O" => Code::KeyO,
        "P" => Code::KeyP,
        "Q" => Code::KeyQ,
        "R" => Code::KeyR,
        "S" => Code::KeyS,
        "T" => Code::KeyT,
        "U" => Code::KeyU,
        "V" => Code::KeyV,
        "W" => Code::KeyW,
        "X" => Code::KeyX,
        "Y" => Code::KeyY,
        "Z" => Code::KeyZ,
        "ESCAPE" | "ESC" => Code::Escape,
        "TAB" => Code::Tab,
        "ENTER" | "RETURN" => Code::Enter,
        "SPACE" | "SPACEBAR" => Code::Space,
        "BACKSPACE" | "BACK" => Code::Backspace,
        "DELETE" | "DEL" => Code::Delete,
        "INSERT" | "INS" => Code::Insert,
        "HOME" => Code::Home,
        "END" => Code::End,
        "PAGEUP" | "PGUP" => Code::PageUp,
        "PAGEDOWN" | "PGDN" => Code::PageDown,
        "ARROWUP" | "UP" => Code::ArrowUp,
        "ARROWDOWN" | "DOWN" => Code::ArrowDown,
        "ARROWLEFT" | "LEFT" => Code::ArrowLeft,
        "ARROWRIGHT" | "RIGHT" => Code::ArrowRight,
        _ => return None,
    };
    Some(code)
}

// ---------------------------------------------------------------------------
// Global event router (installed once; points at the newest manager)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HotkeyRouter {
    generation: u64,
    tx: Option<DesktopEventSender>,
    actions_by_id: HashMap<u32, HotkeyAction>,
}

static ROUTER: OnceLock<Mutex<HotkeyRouter>> = OnceLock::new();
static HANDLER_INSTALLED: OnceLock<()> = OnceLock::new();
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn lock_router() -> MutexGuard<'static, HotkeyRouter> {
    ROUTER
        .get_or_init(|| Mutex::new(HotkeyRouter::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Install the process-wide `GlobalHotKeyEvent` handler. MUST run before the
/// first `GlobalHotKeyManager` is created. Idempotent.
fn install_event_handler() {
    HANDLER_INSTALLED.get_or_init(|| {
        GlobalHotKeyEvent::set_event_handler(Some(|ev: GlobalHotKeyEvent| {
            on_global_hotkey_event(ev);
        }));
    });
}

/// The actual callback body (also called directly by tests to exercise the
/// id→action→event routing without sending synthetic keyboard input).
fn on_global_hotkey_event(ev: GlobalHotKeyEvent) {
    // global-hotkey emits Pressed on WM_HOTKEY and a synthetic Released from a
    // background thread; forward Pressed only → exactly one event per press.
    if ev.state() != HotKeyState::Pressed {
        return;
    }
    let id = ev.id();
    let (action, tx) = {
        let router = lock_router();
        (router.actions_by_id.get(&id).copied(), router.tx.clone())
    };
    let Some(action) = action else {
        logging::log(
            "hotkey.event.unmapped",
            &format!("id={id} state=Pressed (no current action; ignored)"),
        );
        return;
    };
    let Some(tx) = tx else {
        return;
    };
    let at_ms = now_ms();
    logging::log(
        "hotkey.pressed",
        &format!("action={} id={id} at_ms={at_ms}", action.setting_field()),
    );
    // Unbounded std mpsc: never blocks the Win32 callback thread.
    let _ = tx.send(DesktopEvent::Hotkey { action, at_ms });
}

struct Registered {
    spec: HotkeySpec,
    hotkey: HotKey,
}

/// Owns a `GlobalHotKeyManager` and the registered key set. See the module
/// docs for the lead-facing workflow.
pub struct HotkeyManager {
    manager: GlobalHotKeyManager,
    generation: u64,
    /// Keys currently registered with the OS (empty while suspended).
    registered: Vec<Registered>,
    /// Logical current binding set (== `registered` when not suspended; the
    /// remembered set while suspended). Returned by [`Self::current`].
    current: Vec<HotkeySpec>,
    /// `Some(remembered)` while capture-mode pause is active.
    suspended_specs: Option<Vec<HotkeySpec>>,
}

impl HotkeyManager {
    /// Install the event handler (once, before the manager) and create the
    /// global-hotkey manager. `tx` receives `DesktopEvent::Hotkey` on presses.
    pub fn new(tx: DesktopEventSender) -> Result<Self, String> {
        install_event_handler();
        let manager = GlobalHotKeyManager::new().map_err(|e| {
            let msg = format!("全局热键管理器创建失败：{e}");
            logging::log("hotkey.manager_failed", &msg);
            msg
        })?;
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed).max(1);
        {
            let mut router = lock_router();
            router.generation = generation;
            router.tx = Some(tx);
            router.actions_by_id.clear();
        }
        logging::log(
            "hotkey.manager",
            &format!("created; generation={generation}; no bindings registered yet"),
        );
        Ok(Self {
            manager,
            generation,
            registered: Vec::new(),
            current: Vec::new(),
            suspended_specs: None,
        })
    }

    /// Logical bindings that should currently be active: the registered set,
    /// or the remembered set while suspended.
    pub fn current(&self) -> &[HotkeySpec] {
        &self.current
    }

    /// True while capture-mode pause is active (all global keys unregistered).
    pub fn is_suspended(&self) -> bool {
        self.suspended_specs.is_some()
    }

    /// Number of keys currently registered with the OS (0 while suspended).
    pub fn registered_len(&self) -> usize {
        self.registered.len()
    }

    fn map_insert(&self, reg: &Registered) {
        let mut router = lock_router();
        if router.generation == self.generation {
            router
                .actions_by_id
                .insert(reg.hotkey.id(), reg.spec.action);
        }
    }

    fn map_remove(&self, id: u32) {
        let mut router = lock_router();
        if router.generation == self.generation {
            router.actions_by_id.remove(&id);
        }
    }

    /// Transactionally replace the registered bindings.
    ///
    /// `old` is the caller's previous binding set; it is used for rollback
    /// restoration when the manager itself holds nothing (after `suspend()` or
    /// on a fresh manager). Otherwise the keys the manager actually holds are
    /// unregistered (the manager is the source of truth).
    ///
    /// On success: `current() == new`, all `new` keys are registered, the
    /// manager is not suspended. On failure: every key newly registered in this
    /// call is unregistered, the old set is registered again, `current()` is
    /// the old set, the manager is not suspended, and `Err` lists per-item
    /// errors (registration failure, rollback failure, …).
    pub fn apply(&mut self, old: &[HotkeySpec], new: &[HotkeySpec]) -> Result<(), Vec<String>> {
        // 1. Convert everything first: an unsupported key changes nothing.
        let mut convert_errors: Vec<String> = Vec::new();
        let mut converted: Vec<(&HotkeySpec, HotKey)> = Vec::with_capacity(new.len());
        for spec in new {
            match to_hotkey(&spec.binding) {
                Ok(hk) => converted.push((spec, hk)),
                Err(e) => convert_errors.push(format!(
                    "快捷键「{}」（{}）暂不支持：{e}",
                    spec.action.label(),
                    spec.binding
                )),
            }
        }
        if !convert_errors.is_empty() {
            logging::log(
                "hotkey.apply.rejected",
                &format!("bindings not applied: {}", convert_errors.join(" | ")),
            );
            return Err(convert_errors);
        }

        // 2. Remember what to restore if anything fails.
        let was_suspended = self.suspended_specs.is_some();
        let old_for_rollback: Vec<HotkeySpec> = if was_suspended {
            self.suspended_specs.clone().unwrap_or_default()
        } else if !self.registered.is_empty() {
            self.registered.iter().map(|r| r.spec.clone()).collect()
        } else {
            old.to_vec()
        };

        // 3. Unregister the keys we actually hold.
        let mut errors: Vec<String> = Vec::new();
        let mut old_removed: Vec<Registered> = Vec::new();
        let mut old_still_registered: Vec<Registered> = Vec::new();
        let held = std::mem::take(&mut self.registered);
        for reg in held {
            match self.manager.unregister(reg.hotkey) {
                Ok(()) => {
                    self.map_remove(reg.hotkey.id());
                    old_removed.push(reg);
                }
                Err(e) => {
                    errors.push(format!(
                        "注销旧热键失败：{}（{}）：{e}",
                        reg.spec.action.label(),
                        reg.spec.binding
                    ));
                    old_still_registered.push(reg);
                }
            }
        }

        // 4. Register the new keys (only when all old ones were released).
        let mut new_registered: Vec<Registered> = Vec::new();
        if errors.is_empty() {
            for (spec, hk) in converted {
                match self.manager.register(hk) {
                    Ok(()) => {
                        let entry = Registered {
                            spec: spec.clone(),
                            hotkey: hk,
                        };
                        self.map_insert(&entry);
                        new_registered.push(entry);
                    }
                    Err(e) => errors.push(format!(
                        "注册热键失败：{}（{}）：{e}",
                        spec.action.label(),
                        spec.binding
                    )),
                }
            }
        }

        if errors.is_empty() {
            self.registered = new_registered;
            self.current = new.to_vec();
            self.suspended_specs = None;
            logging::log(
                "hotkey.apply",
                &format!("ok bindings=[{}]", fmt_specs(&self.current)),
            );
            return Ok(());
        }

        // 5. Roll back: drop every key registered in this call, then restore
        //    the previous set (re-registering whatever was unregistered).
        logging::log(
            "hotkey.apply.failed",
            &format!(
                "errors=[{}]; rolling back to [{}]",
                errors.join(" | "),
                fmt_specs(&old_for_rollback)
            ),
        );
        for reg in new_registered.drain(..) {
            self.map_remove(reg.hotkey.id());
            if let Err(e) = self.manager.unregister(reg.hotkey) {
                errors.push(format!(
                    "回滚时注销新热键失败：{}（{}）：{e}",
                    reg.spec.action.label(),
                    reg.spec.binding
                ));
            }
        }
        let mut restored: Vec<Registered> = old_still_registered;
        for spec in &old_for_rollback {
            if restored.iter().any(|r| r.spec == *spec) {
                continue; // still registered (unregister had failed) — keep as is
            }
            match to_hotkey(&spec.binding) {
                Ok(hk) => match self.manager.register(hk) {
                    Ok(()) => {
                        let entry = Registered {
                            spec: spec.clone(),
                            hotkey: hk,
                        };
                        self.map_insert(&entry);
                        restored.push(entry);
                    }
                    Err(e) => errors.push(format!(
                        "恢复旧热键失败：{}（{}）：{e}",
                        spec.action.label(),
                        spec.binding
                    )),
                },
                Err(e) => errors.push(format!(
                    "恢复旧热键失败：{}（{}）：{e}",
                    spec.action.label(),
                    spec.binding
                )),
            }
        }
        self.registered = restored;
        self.current = old_for_rollback;
        self.suspended_specs = None;
        logging::log(
            "hotkey.apply.rolled_back",
            &format!(
                "registered=[{}] errors=[{}]",
                fmt_specs(&self.current),
                errors.join(" | ")
            ),
        );
        Err(errors)
    }

    /// Capture-mode pause: remember the logical bindings and unregister every
    /// key so F8/F9/... reach the settings capture field. Idempotent.
    /// All-or-nothing: if an unregister fails, already-removed keys are
    /// re-registered and `Err` is returned (not suspended).
    pub fn suspend(&mut self) -> Result<(), Vec<String>> {
        if self.suspended_specs.is_some() {
            return Ok(());
        }
        let remembered = self.current.clone();
        let mut errors: Vec<String> = Vec::new();
        let mut removed: Vec<Registered> = Vec::new();
        let mut still: Vec<Registered> = Vec::new();
        let held = std::mem::take(&mut self.registered);
        for reg in held {
            match self.manager.unregister(reg.hotkey) {
                Ok(()) => {
                    self.map_remove(reg.hotkey.id());
                    removed.push(reg);
                }
                Err(e) => {
                    errors.push(format!("暂停热键失败（注销 {}）：{e}", reg.spec.binding));
                    still.push(reg);
                }
            }
        }
        if !errors.is_empty() {
            for reg in removed {
                match self.manager.register(reg.hotkey) {
                    Ok(()) => {
                        self.map_insert(&reg);
                        still.push(reg);
                    }
                    Err(e) => errors.push(format!(
                        "暂停失败后恢复旧热键失败：{}（{}）：{e}",
                        reg.spec.action.label(),
                        reg.spec.binding
                    )),
                }
            }
            self.registered = still;
            logging::log("hotkey.suspend_failed", &format!("{}", errors.join(" | ")));
            return Err(errors);
        }
        self.suspended_specs = Some(remembered.clone());
        self.current = remembered;
        logging::log(
            "hotkey.suspend",
            &format!(
                "paused; unregistered all; remembered=[{}]",
                fmt_specs(&self.current)
            ),
        );
        Ok(())
    }

    /// Leave capture-mode pause: re-register the remembered bindings. No-op when
    /// not suspended. On failure the partially registered keys are removed and
    /// the manager stays suspended with the remembered set intact (`Err` lists
    /// per-item errors).
    pub fn resume(&mut self) -> Result<(), Vec<String>> {
        let Some(specs) = self.suspended_specs.clone() else {
            return Ok(());
        };
        let mut errors: Vec<String> = Vec::new();
        let mut registered: Vec<Registered> = Vec::new();
        for spec in &specs {
            match to_hotkey(&spec.binding) {
                Ok(hk) => match self.manager.register(hk) {
                    Ok(()) => {
                        let entry = Registered {
                            spec: spec.clone(),
                            hotkey: hk,
                        };
                        self.map_insert(&entry);
                        registered.push(entry);
                    }
                    Err(e) => errors.push(format!(
                        "恢复热键失败：{}（{}）：{e}",
                        spec.action.label(),
                        spec.binding
                    )),
                },
                Err(e) => errors.push(format!(
                    "恢复热键失败：{}（{}）：{e}",
                    spec.action.label(),
                    spec.binding
                )),
            }
        }
        if errors.is_empty() {
            self.registered = registered;
            self.suspended_specs = None;
            logging::log("hotkey.resume", &format!("resumed [{}]", fmt_specs(&specs)));
            Ok(())
        } else {
            for reg in registered.drain(..) {
                self.map_remove(reg.hotkey.id());
                let _ = self.manager.unregister(reg.hotkey);
            }
            logging::log(
                "hotkey.resume_failed",
                &format!("still suspended; errors=[{}]", errors.join(" | ")),
            );
            Err(errors)
        }
    }
}

impl fmt::Debug for HotkeyManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotkeyManager")
            .field("generation", &self.generation)
            .field("registered", &self.registered.len())
            .field("current", &self.current)
            .field("suspended", &self.suspended_specs.is_some())
            .finish()
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        let mut failed = 0usize;
        let held = std::mem::take(&mut self.registered);
        for reg in held {
            match self.manager.unregister(reg.hotkey) {
                Ok(()) => self.map_remove(reg.hotkey.id()),
                Err(_) => {
                    failed += 1;
                    self.map_remove(reg.hotkey.id());
                }
            }
        }
        {
            let mut router = lock_router();
            if router.generation == self.generation {
                router.actions_by_id.clear();
                router.tx = None;
            }
        }
        logging::log(
            "hotkey.manager",
            &format!(
                "dropped; generation={}; unregister_failures={failed}",
                self.generation
            ),
        );
    }
}

fn fmt_specs(specs: &[HotkeySpec]) -> String {
    specs
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{desktop_channel, drain_events};
    use std::sync::OnceLock;

    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn binding(text: &str) -> HotkeyBinding {
        HotkeyBinding::parse(text).unwrap_or_else(|e| panic!("bad test binding {text}: {e}"))
    }

    fn spec(action: HotkeyAction, text: &str) -> HotkeySpec {
        HotkeySpec::new(action, binding(text))
    }

    #[test]
    fn default_specs_match_core_defaults_and_order() {
        let specs = default_specs();
        assert_eq!(specs.len(), 4);
        let bindings = default_bindings();
        for (i, action) in HotkeyAction::ALL.iter().enumerate() {
            assert_eq!(specs[i].action, *action);
            assert_eq!(specs[i].binding, bindings[i]);
        }
        let shown: Vec<String> = specs.iter().map(|s| s.binding.to_string()).collect();
        assert_eq!(shown, vec!["F8", "Shift+F8", "F9", "Alt+E"]);
        assert_eq!(
            specs.iter().map(|s| s.action).collect::<Vec<_>>(),
            vec![
                HotkeyAction::Save,
                HotkeyAction::StarSave,
                HotkeyAction::Restore,
                HotkeyAction::ToggleWindow
            ]
        );
        // Display form is useful for logs: `hotkey_save=F8`.
        assert_eq!(specs[0].to_string(), "hotkey_save=F8");
        assert_eq!(specs[3].to_string(), "hotkey_toggle_window=Alt+E");
    }

    #[test]
    fn specs_from_strings_accepts_valid_and_reports_core_errors() {
        let specs = specs_from_strings("F8", "Shift+F8", "F9", "Alt+E").unwrap();
        assert_eq!(specs, default_specs());

        // Non-default combos preserve order/actions.
        let specs = specs_from_strings(
            "Ctrl+Shift+F1",
            "Ctrl+Shift+F2",
            "Ctrl+Shift+F3",
            "Ctrl+Shift+F4",
        )
        .unwrap();
        assert_eq!(specs[0].action, HotkeyAction::Save);
        assert_eq!(specs[0].binding.to_string(), "Ctrl+Shift+F1");
        assert_eq!(specs[1].action, HotkeyAction::StarSave);
        assert_eq!(specs[2].action, HotkeyAction::Restore);
        assert_eq!(specs[3].action, HotkeyAction::ToggleWindow);
        assert_eq!(specs[3].binding.to_string(), "Ctrl+Shift+F4");

        // Empty field → Chinese error containing the field label.
        let errs = specs_from_strings("", "Shift+F8", "F9", "Alt+E").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("保存当前存档") && e.contains("不能为空")),
            "{errs:?}"
        );

        // Garbage input → parse error for that field.
        let errs = specs_from_strings("请按", "Shift+F8", "F9", "Alt+E").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("保存当前存档") && e.contains("无效")),
            "{errs:?}"
        );

        // Reserved key → error contains “保留”.
        let errs = specs_from_strings("Alt+F4", "Shift+F8", "F9", "Alt+E").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("Alt+F4") && e.contains("保留")),
            "{errs:?}"
        );

        // Duplicate after normalization → error contains “重复”.
        let errs = specs_from_strings("f8", " F8 ", "F9", "Alt+E").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("重复")), "{errs:?}");

        // Duplicate where one spelling uses another modifier order.
        let errs = specs_from_strings("Shift+F8", "F8+Shift", "F9", "Alt+E").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("重复")), "{errs:?}");
    }

    #[test]
    fn to_hotkey_maps_all_core_supported_keys_and_modifiers() {
        // (core canonical key, expected keyboard-types Code)
        let keys: Vec<(&str, Code)> = vec![
            ("F1", Code::F1),
            ("F2", Code::F2),
            ("F3", Code::F3),
            ("F4", Code::F4),
            ("F5", Code::F5),
            ("F6", Code::F6),
            ("F7", Code::F7),
            ("F8", Code::F8),
            ("F9", Code::F9),
            ("F10", Code::F10),
            ("F11", Code::F11),
            ("F12", Code::F12),
            ("A", Code::KeyA),
            ("B", Code::KeyB),
            ("C", Code::KeyC),
            ("D", Code::KeyD),
            ("E", Code::KeyE),
            ("F", Code::KeyF),
            ("G", Code::KeyG),
            ("H", Code::KeyH),
            ("I", Code::KeyI),
            ("J", Code::KeyJ),
            ("K", Code::KeyK),
            ("L", Code::KeyL),
            ("M", Code::KeyM),
            ("N", Code::KeyN),
            ("O", Code::KeyO),
            ("P", Code::KeyP),
            ("Q", Code::KeyQ),
            ("R", Code::KeyR),
            ("S", Code::KeyS),
            ("T", Code::KeyT),
            ("U", Code::KeyU),
            ("V", Code::KeyV),
            ("W", Code::KeyW),
            ("X", Code::KeyX),
            ("Y", Code::KeyY),
            ("Z", Code::KeyZ),
            ("0", Code::Digit0),
            ("1", Code::Digit1),
            ("2", Code::Digit2),
            ("3", Code::Digit3),
            ("4", Code::Digit4),
            ("5", Code::Digit5),
            ("6", Code::Digit6),
            ("7", Code::Digit7),
            ("8", Code::Digit8),
            ("9", Code::Digit9),
            ("Escape", Code::Escape),
            ("Tab", Code::Tab),
            ("Enter", Code::Enter),
            ("Space", Code::Space),
            ("Backspace", Code::Backspace),
            ("Delete", Code::Delete),
            ("Insert", Code::Insert),
            ("Home", Code::Home),
            ("End", Code::End),
            ("PageUp", Code::PageUp),
            ("PageDown", Code::PageDown),
            ("ArrowUp", Code::ArrowUp),
            ("ArrowDown", Code::ArrowDown),
            ("ArrowLeft", Code::ArrowLeft),
            ("ArrowRight", Code::ArrowRight),
        ];
        // 12 function keys + 26 letters + 10 digits + 15 named keys.
        assert_eq!(
            keys.len(),
            12 + 26 + 10 + 15,
            "all core-supported keys covered"
        );
        for (key, expected) in &keys {
            let b = HotkeyBinding::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
            let hk = to_hotkey(&b).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(hk.key, *expected, "key {key}");
            assert_eq!(hk.mods, Modifiers::empty(), "key {key} has no modifiers");
            assert_eq!(key_to_code(key), Some(*expected), "key_to_code({key})");
        }
        // Case-insensitive lookup for hand-built bindings.
        assert_eq!(key_to_code("f8"), Some(Code::F8));
        assert_eq!(key_to_code("arrowleft"), Some(Code::ArrowLeft));
        assert_eq!(key_to_code("  F9 "), Some(Code::F9));

        // Modifiers: Ctrl / Alt / Shift / Win(SUPER), alone and combined.
        let hk = to_hotkey(&binding("Ctrl+Alt+Shift+Win+A")).unwrap();
        assert_eq!(hk.key, Code::KeyA);
        assert!(hk.mods.contains(Modifiers::CONTROL));
        assert!(hk.mods.contains(Modifiers::ALT));
        assert!(hk.mods.contains(Modifiers::SHIFT));
        assert!(hk.mods.contains(Modifiers::SUPER), "Win maps to SUPER");
        assert!(!hk.mods.contains(Modifiers::META));
        assert!(!hk.mods.contains(Modifiers::CAPS_LOCK) && !hk.mods.contains(Modifiers::NUM_LOCK));

        let hk = to_hotkey(&binding("Shift+F8")).unwrap();
        assert_eq!(hk.mods, Modifiers::SHIFT);
        let hk = to_hotkey(&binding("Alt+E")).unwrap();
        assert_eq!(hk.mods, Modifiers::ALT);
        let hk = to_hotkey(&binding("Ctrl+9")).unwrap();
        assert_eq!(hk.mods, Modifiers::CONTROL);
        assert_eq!(hk.key, Code::Digit9);
        let hk = to_hotkey(&binding("F9")).unwrap();
        assert_eq!(hk.mods, Modifiers::empty());
    }

    #[test]
    fn to_hotkey_rejects_unsupported_keys() {
        let unsupported = ["F13", "PrintScreen", "Numpad0", "", "F25", "Spacebar2"];
        for key in unsupported {
            let b = HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                key: key.to_string(),
            };
            let err = to_hotkey(&b).unwrap_err();
            assert!(err.contains("不支持"), "{key}: {err}");
            assert!(err.contains(key), "{key}: {err}");
            // Also via key_to_code directly.
            assert_eq!(key_to_code(key), None, "{key}");
        }
    }

    #[test]
    fn hotkey_ids_are_stable_per_binding_and_distinct_across_bindings() {
        let ids: Vec<u32> = default_specs()
            .iter()
            .map(|s| to_hotkey(&s.binding).unwrap().id())
            .collect();
        // Deterministic: converting again yields the same id (the router relies
        // on this when restoring old keys after a rollback).
        for (i, s) in default_specs().iter().enumerate() {
            assert_eq!(to_hotkey(&s.binding).unwrap().id(), ids[i]);
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "ids must be distinct: {ids:?}");
        // Same key with/without a modifier must not collide.
        let a = to_hotkey(&binding("F8")).unwrap().id();
        let b = to_hotkey(&binding("Shift+F8")).unwrap().id();
        let c = to_hotkey(&binding("Ctrl+Alt+Shift+F8")).unwrap().id();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_ne!(a, c);
    }

    /// Real OS registration test (no synthetic key presses, no real app
    /// shortcuts): registers a few unusual Ctrl+Alt+Shift+... combos that are
    /// very unlikely to be taken, exercises switch / rollback / suspend /
    /// resume / event routing, then unregisters everything.
    ///
    /// Skips gracefully (prints SKIP) when the environment refuses
    /// registration (e.g. all candidates taken / locked-down desktop); never
    /// fails because of the environment. Physical key delivery is NOT required
    /// here: the callback body is invoked directly with `GlobalHotKeyEvent`.
    #[test]
    fn real_register_apply_rollback_suspend_resume_and_event_routing() {
        let _serial = serial();
        let (tx, rx) = desktop_channel();
        let mut mgr = match HotkeyManager::new(tx) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[hotkey test] SKIP: HotkeyManager::new failed: {e}");
                return;
            }
        };
        assert_eq!(mgr.current().len(), 0);
        assert!(!mgr.is_suspended());

        // Pick 4 free combos out of a candidate list. If a candidate is taken
        // by another app the failed apply also exercises rollback for real.
        let candidates = [
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F10",
            "Ctrl+Alt+Shift+F9",
            "Ctrl+Alt+Shift+F8",
            "Ctrl+Alt+Shift+F7",
            "Ctrl+Alt+Shift+F6",
            "Ctrl+Alt+Shift+F5",
            "Ctrl+Alt+Shift+0",
            "Ctrl+Alt+Shift+1",
            "Ctrl+Alt+Shift+2",
            "Ctrl+Alt+Shift+3",
            "Ctrl+Alt+Shift+4",
            "Ctrl+Alt+Shift+5",
            "Ctrl+Alt+Shift+6",
            "Ctrl+Alt+Shift+7",
            "Ctrl+Alt+Shift+8",
        ];
        let mut chosen: Vec<HotkeySpec> = Vec::new();
        for c in candidates {
            if chosen.len() == 4 {
                break;
            }
            let action = HotkeyAction::ALL[chosen.len()];
            let s = spec(action, c);
            let mut trial = chosen.clone();
            trial.push(s.clone());
            match mgr.apply(&chosen, &trial) {
                Ok(()) => {
                    chosen = trial;
                    // After every successful apply the router must map each
                    // registered id to its action.
                    let hk = to_hotkey(&s.binding).unwrap();
                    let router = lock_router();
                    assert_eq!(router.actions_by_id.get(&hk.id()), Some(&s.action));
                }
                Err(errs) => eprintln!(
                    "[hotkey test] candidate {c} unavailable (rollback expected): {}",
                    errs.join(" | ")
                ),
            }
        }
        if chosen.len() < 2 {
            eprintln!(
                "[hotkey test] SKIP: only {} free hotkey combo(s) available in this environment",
                chosen.len()
            );
            return;
        }
        eprintln!(
            "[hotkey test] registered {} real hotkey combo(s): {}",
            chosen.len(),
            fmt_specs(&chosen)
        );
        assert_eq!(mgr.current(), chosen.as_slice());
        assert_eq!(mgr.registered_len(), chosen.len());
        assert!(!mgr.is_suspended());

        // --- callback routing: Pressed → Hotkey{action}; Released → nothing ---
        let first = &chosen[0];
        let first_hk = to_hotkey(&first.binding).unwrap();
        let before = now_ms();
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: first_hk.id(),
            state: HotKeyState::Pressed,
        });
        let events = drain_events(&rx);
        assert_eq!(events.len(), 1, "exactly one event per Pressed: {events:?}");
        match &events[0] {
            DesktopEvent::Hotkey { action, at_ms } => {
                assert_eq!(*action, first.action);
                assert!(*at_ms >= before && *at_ms <= now_ms(), "at_ms={at_ms}");
            }
            other => panic!("unexpected event {other:?}"),
        }
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: first_hk.id(),
            state: HotKeyState::Released,
        });
        assert!(
            drain_events(&rx).is_empty(),
            "Released must not be forwarded"
        );
        // Unknown id is ignored (e.g. an event arriving after unregister).
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: u32::MAX,
            state: HotKeyState::Pressed,
        });
        assert!(drain_events(&rx).is_empty());

        // --- switch bindings/actions: same keys, re-assigned actions ---
        // Rotate actions across the same physical keys so the id→action mapping
        // visibly changes for every key (reversing the list alone would keep
        // each binding paired with its original action).
        let switched: Vec<HotkeySpec> = chosen
            .iter()
            .enumerate()
            .map(|(i, s)| HotkeySpec::new(chosen[(i + 1) % chosen.len()].action, s.binding.clone()))
            .collect();
        mgr.apply(&chosen, &switched)
            .expect("switch should succeed");
        assert_eq!(mgr.current(), switched.as_slice());
        assert_eq!(mgr.registered_len(), switched.len());
        {
            let router = lock_router();
            for s in &switched {
                let hk = to_hotkey(&s.binding).unwrap();
                assert_eq!(
                    router.actions_by_id.get(&hk.id()),
                    Some(&s.action),
                    "id→action map must follow the new bindings"
                );
            }
        }
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: first_hk.id(),
            state: HotKeyState::Pressed,
        });
        let events = drain_events(&rx);
        assert_eq!(events.len(), 1);
        match &events[0] {
            DesktopEvent::Hotkey { action, .. } => assert_eq!(*action, switched[0].action),
            other => panic!("unexpected event {other:?}"),
        }

        // --- a failing apply (duplicate combo) must roll back to the old set ---
        let dup = switched[0].clone();
        let bad = vec![switched[0].clone(), dup];
        let errs = mgr
            .apply(&switched, &bad)
            .expect_err("duplicate binding must fail");
        assert!(!errs.is_empty());
        assert!(
            errs.iter().any(|e| e.contains("注册热键失败")),
            "expected per-item register error: {errs:?}"
        );
        assert_eq!(
            mgr.current(),
            switched.as_slice(),
            "current must remain the old set"
        );
        assert_eq!(mgr.registered_len(), switched.len());
        assert!(!mgr.is_suspended());
        {
            let router = lock_router();
            for s in &switched {
                let hk = to_hotkey(&s.binding).unwrap();
                assert_eq!(
                    router.actions_by_id.get(&hk.id()),
                    Some(&s.action),
                    "old id→action map restored after rollback"
                );
            }
        }
        // Old keys are really registered: suspend() can unregister them all.
        mgr.suspend()
            .expect("suspend must unregister the restored old keys");
        assert!(mgr.is_suspended());
        assert_eq!(
            mgr.current(),
            switched.as_slice(),
            "logical set kept while suspended"
        );
        assert_eq!(mgr.registered_len(), 0);
        // While suspended no id routes to an action.
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: first_hk.id(),
            state: HotKeyState::Pressed,
        });
        assert!(
            drain_events(&rx).is_empty(),
            "suspended keys must not route events"
        );
        // resume() re-registers the old set and restores routing.
        mgr.resume()
            .expect("resume must re-register the remembered set");
        assert!(!mgr.is_suspended());
        assert_eq!(mgr.registered_len(), switched.len());
        on_global_hotkey_event(GlobalHotKeyEvent {
            id: first_hk.id(),
            state: HotKeyState::Pressed,
        });
        let events = drain_events(&rx);
        assert_eq!(events.len(), 1, "resumed key must route again: {events:?}");
        match &events[0] {
            DesktopEvent::Hotkey { action, .. } => assert_eq!(*action, switched[0].action),
            other => panic!("unexpected event {other:?}"),
        }

        // suspend() is idempotent; apply while suspended registers the new set
        // and ends suspension; a following resume() is a no-op.
        mgr.suspend().unwrap();
        mgr.suspend().expect("second suspend is a no-op");
        let new_set = vec![switched[0].clone()];
        mgr.apply(&switched, &new_set)
            .expect("apply while suspended registers the new set");
        assert!(!mgr.is_suspended());
        assert_eq!(mgr.current(), new_set.as_slice());
        assert_eq!(mgr.registered_len(), 1);
        mgr.resume().expect("resume after apply is a no-op");
        assert_eq!(mgr.current(), new_set.as_slice());
        mgr.suspend().expect("suspend must release the applied key");
        mgr.resume().expect("resume restores the applied key");

        // --- unsupported binding: rejected before touching the OS ---
        let bogus = HotkeySpec::new(
            HotkeyAction::Save,
            HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                key: "F13".to_string(),
            },
        );
        let errs = mgr
            .apply(&new_set, &[bogus])
            .expect_err("F13 must be rejected");
        assert!(
            errs.iter()
                .any(|e| e.contains("F13") && e.contains("不支持")),
            "{errs:?}"
        );
        assert_eq!(
            mgr.current(),
            new_set.as_slice(),
            "state unchanged on conversion error"
        );
        assert_eq!(mgr.registered_len(), 1);
        mgr.suspend()
            .expect("key still registered after rejected apply");
        mgr.resume().unwrap();

        // --- unregister everything, then apply(&[], &[]) is a no-op ---
        mgr.apply(&new_set, &[]).expect("unregister all");
        assert!(mgr.current().is_empty());
        assert_eq!(mgr.registered_len(), 0);
        mgr.apply(&[], &[]).expect("empty apply on empty manager");
        assert!(mgr.current().is_empty());
        assert!(drain_events(&rx).is_empty());

        drop(mgr);
        {
            let router = lock_router();
            assert!(
                router.actions_by_id.is_empty(),
                "Drop must clear the id→action map"
            );
            assert!(router.tx.is_none(), "Drop must clear the sender");
        }
        eprintln!("[hotkey test] PASS: real registration + rollback + suspend/resume + routing");
    }
}

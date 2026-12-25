//! Main-window helpers for hide / show / activate / visibility checks.
//!
//! The tray menu (`TrayToggle`), tray left click, `SecondInstance` wake and
//! the `Alt+E` / `ToggleWindow` hotkey all need the same operations on the
//! GPUI main window:
//!
//! * [`show_and_activate`] — restore/un-minimize (`SW_RESTORE`) or show
//!   (`SW_SHOW`), `SetForegroundWindow`, then GPUI's own
//!   `window.activate_window()` + `window.refresh()` (the spike
//!   `migration/spike/sys-integrations` precedent; the synthetic Alt in
//!   `activate_window` is what actually lifts the window above the foreground
//!   lock). Safe to call when the window is already visible: it only brings it
//!   to the front.
//! * [`hide_main`] — `ShowWindow(hwnd, SW_HIDE)`. GPUI keeps the window object,
//!   all state (selection, search text, unsent feedback, dialogs) stays alive;
//!   background workers/hotkeys/tray/instance continue (US-66).
//! * [`is_visible`] / [`is_minimized`] — literal Win32 checks.
//!   [`is_effectively_visible`] treats a minimized window as hidden (US-66:
//!   “最小化视同隐藏”, HUD routing).
//! * [`foreground_hwnd`] / [`is_foreground`] — for “visible **and** focused →
//!   toast, otherwise HUD” routing (US-67).
//! * [`main_hwnd_from_window`] — raw HWND out of a GPUI `&Window` (via
//!   `raw-window-handle`; GPUI's inherent `Window::window_handle()` returns an
//!   `AnyWindowHandle`, so the trait method is called explicitly).
//! * [`find_main_hwnd`] — fallback lookup: enumerates top-level windows owned by
//!   the current process whose caption equals the given title (default
//!   [`MAIN_WINDOW_TITLE`] = `法环存档助手`; the HUD window's title is different,
//!   `GraceVault HUD`, so it is never matched by the default).
//!
//! All functions are cheap, never panic and log one `window.*` line via
//! `logging::log` (best-effort).

use gpui_kit::{AnyWindowHandle, App, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, SetProcessWorkingSetSize,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowTextW, GetWindowThreadProcessId,
    ICON_BIG, ICON_SMALL, IMAGE_ICON, IsIconic, IsWindow, IsWindowVisible, LR_SHARED, LoadImageW,
    SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SendMessageW,
    SetForegroundWindow, ShowWindow, WM_SETICON,
};

use super::logging;

/// Default caption of the main window (`main.rs` `TitlebarOptions.title`).
/// The hidden HUD window uses [`HUD_WINDOW_TITLE`] instead, so default lookups
/// never return the HUD.
pub const MAIN_WINDOW_TITLE: &str = "法环存档管理";
/// Caption of the hidden HUD window (`hud.rs`), documented so callers do not
/// confuse it with the main window.
pub const HUD_WINDOW_TITLE: &str = "ER-Save HUD";

/// Extract the raw Win32 HWND (`isize`, 0 on failure/non-Windows) from a GPUI
/// `Window`. Call inside `open_window`'s build closure or `AnyWindowHandle::update`.
pub fn main_hwnd_from_window(window: &Window) -> isize {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get() as isize,
        other => {
            logging::log(
                "window.hwnd",
                &format!("unexpected raw window handle (not Win32): {other:?}"),
            );
            0
        }
    }
}

/// GPUI's type-erased handle for `window` (`window.window_handle()`), to store
/// alongside the raw HWND for `show_and_activate`.
pub fn any_handle_from_window(window: &Window) -> AnyWindowHandle {
    window.window_handle()
}

/// True when `hwnd` is a non-null, existing window handle.
pub fn is_window(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) != 0 }
}

/// True when the window exists and `IsWindowVisible` is non-zero. A minimized
/// window is still “visible” by this literal Win32 definition — use
/// [`is_effectively_visible`] for the US-66 “minimized counts as hidden” rule.
pub fn is_visible(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) != 0 && IsWindowVisible(hwnd as HWND) != 0 }
}

/// True when the window exists and is minimized (`IsIconic`).
pub fn is_minimized(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) != 0 && IsIconic(hwnd as HWND) != 0 }
}

/// US-66: a minimized main window counts as hidden (HUD is used, tray label is
/// `显示主窗口`). True only when the window exists, is visible and is not
/// minimized.
pub fn is_effectively_visible(hwnd: isize) -> bool {
    is_visible(hwnd) && !is_minimized(hwnd)
}

/// HWND of the current foreground window (0 when none).
pub fn foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

/// True when `hwnd` is a valid window and currently the foreground window.
pub fn is_foreground(hwnd: isize) -> bool {
    hwnd != 0 && foreground_hwnd() == hwnd
}

/// Show/restore and bring the main window to the foreground.
///
/// `hwnd` may be 0 if the caller only has the GPUI handle: it is then resolved
/// from `handle` via `AnyWindowHandle::update` + [`main_hwnd_from_window`].
/// Returns `true` when a valid window was found and the show/activate sequence
/// was dispatched. Never blocks: it does not wait for the foreground change.
pub fn show_and_activate(hwnd: isize, handle: Option<AnyWindowHandle>, cx: &mut App) -> bool {
    let mut h = hwnd;
    if h == 0 {
        if let Some(handle) = handle {
            if let Ok(raw) = handle.update(cx, |_, window, _| main_hwnd_from_window(window)) {
                h = raw;
            }
        }
    }
    if !is_window(h) {
        logging::log(
            "window.show.skipped",
            &format!(
                "hwnd=0x{h:X} unknown or destroyed; handle_present={}",
                handle.is_some()
            ),
        );
        return false;
    }
    let hwnd_raw = h as HWND;
    let before_fg = foreground_hwnd();
    let visible_before = is_visible(h);
    let iconic_before = is_minimized(h);
    unsafe {
        if iconic_before {
            ShowWindow(hwnd_raw, SW_RESTORE);
        } else {
            ShowWindow(hwnd_raw, SW_SHOW);
        }
        SetForegroundWindow(hwnd_raw);
    }
    let mut gpui_update_ok = false;
    if let Some(handle) = handle {
        gpui_update_ok = handle
            .update(cx, |_, window, _| {
                window.activate_window();
                // Re-schedule a frame so a window that was hidden with
                // ShowWindow(SW_HIDE) repaints with its preserved content
                // instead of waiting for the next input event (US-66 no blank).
                window.refresh();
            })
            .is_ok();
    }
    let after_fg = foreground_hwnd();
    logging::log(
        "window.show",
        &format!(
            "hwnd=0x{h:X} visible_before={visible_before} iconic_before={iconic_before} fg_before=0x{before_fg:X} fg_after=0x{after_fg:X} fg_is_main={} gpui_activate_ok={gpui_update_ok}",
            after_fg == h
        ),
    );
    true
}

/// Hide the main window (`ShowWindow(SW_HIDE)`), preserving all GPUI state.
/// Returns `true` when `hwnd` was valid and is now hidden. Calling it on an
/// already-hidden or zero HWND is safe.
pub fn hide_main(hwnd: isize) -> bool {
    if !is_window(hwnd) {
        return false;
    }
    let before_fg = foreground_hwnd();
    let visible_before = is_visible(hwnd);
    unsafe {
        ShowWindow(hwnd as HWND, SW_HIDE);
    }
    let visible_after = is_visible(hwnd);
    let fg_after = foreground_hwnd();
    logging::log(
        "window.hide",
        &format!(
            "hwnd=0x{hwnd:X} visible_before={visible_before} visible_after={visible_after} fg_before=0x{before_fg:X} fg_after=0x{fg_after:X}"
        ),
    );
    !visible_after
}

/// Explicitly bind both `ICON_BIG` (taskbar / Alt+Tab) and `ICON_SMALL`
/// (titlebar) of `hwnd` to the EXE's embedded multi-resolution icon resource
/// `#1` (`assets/app.ico`) at the exact system DPI metrics.
///
/// Safe no-op on zero/invalid HWNDs or binaries without resource `#1` (tests).
pub fn apply_window_icon(hwnd: isize) {
    if !is_window(hwnd) {
        return;
    }
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        if module.is_null() {
            return;
        }
        let res_id = 1usize as *const u16;
        let big_w = GetSystemMetrics(SM_CXICON);
        let big_h = GetSystemMetrics(SM_CYICON);
        let big = LoadImageW(module, res_id, IMAGE_ICON, big_w, big_h, LR_SHARED);
        if !big.is_null() {
            SendMessageW(hwnd as HWND, WM_SETICON, ICON_BIG as usize, big as isize);
        }
        let sm_w = GetSystemMetrics(SM_CXSMICON);
        let sm_h = GetSystemMetrics(SM_CYSMICON);
        let small = LoadImageW(module, res_id, IMAGE_ICON, sm_w, sm_h, LR_SHARED);
        if !small.is_null() {
            SendMessageW(
                hwnd as HWND,
                WM_SETICON,
                ICON_SMALL as usize,
                small as isize,
            );
        }
    }
}

/// Hint Windows to trim idle pages from this process's working set (the
/// standard Win32 call used by tray-resident apps when hiding to the
/// notification area). Pages remain mapped in standby memory so resuming the
/// window is instantaneous.
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Synchronize the native Windows 11 titlebar with our active `Palette` via DWM:
/// - `DWMWA_USE_IMMERSIVE_DARK_MODE` keeps native caption icons crisp;
/// - `DWMWA_CAPTION_COLOR` matches `palette.chrome` pixel-for-pixel;
/// - `DWMWA_TEXT_COLOR` matches `palette.text`.
///
/// Safe no-op on zero/invalid HWNDs and gracefully falls back on Windows 10.
pub fn apply_dwm_titlebar_theme(hwnd: isize, palette: &crate::theme::Palette) {
    if !is_window(hwnd) {
        return;
    }
    let hwnd_raw = hwnd as HWND;
    let dark_mode: i32 = if palette.dark { 1 } else { 0 };
    let caption_color: u32 = palette.caption_colorref();
    let text_color: u32 = palette.caption_text_colorref();
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_raw,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark_mode as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd_raw,
            DWMWA_CAPTION_COLOR as u32,
            (&caption_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd_raw,
            DWMWA_TEXT_COLOR as u32,
            (&text_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Find the first top-level window owned by this process whose caption equals
/// `title` (exact match, case-sensitive). Works for hidden windows too (the
/// main window is often hidden when this is needed). Returns `None` when not
/// found.
pub fn find_main_hwnd(title: &str) -> Option<isize> {
    if title.is_empty() {
        return None;
    }
    let target: Vec<u16> = title.encode_utf16().collect();
    let mut ctx = FindCtx {
        pid: unsafe { GetCurrentProcessId() },
        target: &target,
        found: 0,
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut FindCtx as LPARAM);
    }
    if ctx.found != 0 {
        Some(ctx.found)
    } else {
        None
    }
}

/// [`find_main_hwnd`] with the default main-window caption
/// ([`MAIN_WINDOW_TITLE`]).
pub fn find_default_main_hwnd() -> Option<isize> {
    find_main_hwnd(MAIN_WINDOW_TITLE)
}

struct FindCtx<'a> {
    pid: u32,
    target: &'a [u16],
    found: isize,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = unsafe { &mut *(lparam as *mut FindCtx) };
    if ctx.found != 0 {
        return 0; // stop enumeration
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid != ctx.pid {
        return 1;
    }
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return 1;
    }
    let text = &buf[..len as usize];
    if text == ctx.target {
        ctx.found = hwnd as isize;
        return 0; // stop enumeration
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_or_null_hwnd_is_safe() {
        assert!(!is_window(0));
        assert!(!is_visible(0));
        assert!(!is_minimized(0));
        assert!(!is_effectively_visible(0));
        assert!(!is_foreground(0));
        assert!(!hide_main(0));
        // DWM titlebar sync and icon bind on invalid/zero HWNDs are safe no-ops.
        apply_window_icon(0);
        apply_window_icon(0x1234);
        apply_dwm_titlebar_theme(0, &crate::theme::dark());
        apply_dwm_titlebar_theme(0x1234, &crate::theme::light());
        // An obviously bogus handle must not be treated as a window.
        assert!(!is_window(0x1234));
        assert!(!is_visible(0x1234));
        // Foreground helper never panics (may be 0 on a locked desktop).
        let _ = foreground_hwnd();
    }

    #[test]
    fn find_main_hwnd_is_none_for_missing_title() {
        let title = format!("ERSaveTest-{}-no-such-window", std::process::id());
        assert_eq!(find_main_hwnd(&title), None);
        assert_eq!(find_main_hwnd(""), None);
    }

    /// Create a hidden top-level window owned by this process and verify the
    /// HWND lookup + visibility helpers against it. Never shows the window on
    /// screen; skips gracefully if the desktop refuses window creation.
    #[test]
    fn hidden_test_window_is_found_and_hide_is_safe() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPED,
        };

        struct WinGuard(isize);
        impl Drop for WinGuard {
            fn drop(&mut self) {
                if self.0 != 0 {
                    unsafe {
                        DestroyWindow(self.0 as HWND);
                    }
                }
            }
        }

        let title = format!("ERSaveTest-{}-hidden-window", std::process::id());
        let class = "STATIC";
        let class_w: Vec<u16> = class.encode_utf16().chain(std::iter::once(0)).collect();
        let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_w.as_ptr(),
                title_w.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                8,
                8,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            eprintln!(
                "[window test] SKIP: CreateWindowExW failed (err={})",
                std::io::Error::last_os_error()
            );
            return;
        }
        let guard = WinGuard(hwnd as isize);
        let raw = hwnd as isize;
        assert!(is_window(raw));
        // Created without WS_VISIBLE: hidden, not minimized.
        assert!(!is_visible(raw));
        assert!(!is_minimized(raw));
        assert!(!is_effectively_visible(raw));
        assert_eq!(find_main_hwnd(&title), Some(raw));
        // A different title must not match it.
        assert_eq!(
            find_main_hwnd(&format!("{title}-other")),
            None,
            "lookup must match the caption exactly"
        );
        // hide_main on an already-hidden window is safe and idempotent.
        assert!(hide_main(raw));
        assert!(!is_visible(raw));
        assert!(is_window(raw), "hide must not destroy the window");
        drop(guard);
        assert!(!is_window(raw), "test window destroyed by guard");
        assert_eq!(find_main_hwnd(&title), None);
    }
}

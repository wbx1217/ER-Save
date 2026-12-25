//! GraceVault HUD (Batch 3, C1) — the hidden-feedback channel.
//!
//! A small, topmost, **non-activating** toast window shown in the top-right
//! corner of the primary monitor when the main window is hidden, unfocused or
//! minimized. It auto-hides after 2.2 s; a new message replaces the old one
//! and restarts the timer.
//!
//! Route decision (US-67 / D6, evidence: `migration/evidence/b2-hud-spike.md`):
//! official GPUI 0.3.0 backend, `show: true` + `focus: false`; the Win32
//! extended style `WS_EX_NOACTIVATE` is applied inside the `open_window` build
//! closure *before the first frame* (plus `WS_POPUP` to drop the 11 px
//! non-client border and `WS_EX_TOOLWINDOW` to stay out of Alt+Tab/taskbar).
//! The window is never activated: this module never calls `activate_window`,
//! `request_attention`, `SetForegroundWindow`, `SetFocus` or any synthetic
//! input; showing/hiding/re-showing is done with `SetWindowPos(HWND_TOPMOST,
//! …, SWP_NOACTIVATE)` + `ShowWindow(SW_SHOWNOACTIVATE / SW_HIDE)`.
//!
//! Click-through (D6 enhancement, PASS in the B2 spike): by default the HUD
//! also gets `WS_EX_LAYERED | WS_EX_TRANSPARENT`, so clicks on the HUD pass
//! through to the game underneath; the spike verified the text stays readable
//! with those styles on the `show: true` path. Set `GV_HUD_CLICK_THROUGH=0`
//! to disable it (the HUD then swallows clicks in its 2.2 s rectangle but
//! still never takes focus — `WS_EX_NOACTIVATE` alone). `HTTRANSPARENT` is
//! deliberately **not** used (it does not cross process boundaries).
//! `WS_EX_TOPMOST` is owned by GPUI's `WindowKind::PopUp` and re-asserted on
//! every show. `WS_EX_NOREDIRECTIONBITMAP` (DirectComposition, set by GPUI) is
//! preserved.
//!
//! # Integration (lead wires this in `main.rs` / `app.rs`)
//!
//! `hud.rs` is self-contained: it only depends on `gpui_kit` + `windows_sys`.
//! Add `mod hud;` in `main.rs` (or `pub mod hud;` in `lib.rs`).
//!
//! ```ignore
//! // main.rs
//! application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
//!     gpui_kit::init(cx);
//!     hud::init(cx);                 // once, before the first hud::show
//!     // ... open the main window exactly as today ...
//! });
//!
//! // app.rs — hold one handle in GraceApp (all handles share one HUD window):
//! pub hud: hud::HudController,      // hud::HudController::new() in GraceApp::new
//!
//! // Worker / failure path on the GPUI foreground thread, when the main
//! // window is NOT active (hidden / unfocused / minimized):
//! let use_hud = hud::should_use_hud(window, cx);   // or `!window.is_window_active()`
//! if use_hud {
//!     this.hud.show(cx, "自动备份失败", "存档正被游戏占用，30 秒后重试", hud::HudTone::Error);
//! } else {
//!     // main window visible & focused -> in-app toast (existing UI path)
//! }
//! ```
//!
//! If the worker only has a window handle (no `&Window`), use
//! [`should_use_hud_for`]. `GraceApp` methods taking `cx: &mut Context<Self>`
//! can pass `cx` directly (`Context` derefs to `App`).
//!
//! The free functions [`show`] / [`hide`] are equivalent to
//! [`HudController::show`] / [`HudController::hide`]; both styles share the
//! same per-thread HUD window. Do not mix them with a second window toolkit.
//!
//! # Threading / lifecycle
//!
//! The controller is a zero-sized handle to **thread-local** state and must
//! only be used on the GPUI foreground (main) thread, like `Entity`/`Window`.
//! There is no `static mut`, no `unsafe` shared state and no cross-thread
//! callback: the timer is a foreground `cx.spawn` task (`background_executor
//! .timer(2200 ms)`), and the `open_window` build closure runs on the same
//! thread. Calls from a worker thread must be marshalled to the main thread
//! by the caller (e.g. `this.update(cx, |this, cx| this.hud.show(cx, …))`,
//! the same pattern as B2's toast/cleanup timers).
//!
//! The HUD window is created lazily on `show`. While it is visible, a new
//! `show` replaces the message in place (same window, text updated, timer
//! restarted). Auto-hide / `hide` are Win32 `SW_HIDE`; the hidden window is
//! **not** re-shown for a new message, because GPUI does not repaint a hidden
//! window until it becomes visible (that would flash the previous message for
//! about one vsync). Instead the next `show` removes the hidden window and
//! creates a fresh `show: true` window carrying the new message, so the first
//! visible frame is always the new text. Because a hidden HUD window may
//! still exist after auto-hide, the module installs an `on_window_closed`
//! observer: when the last non-HUD window closes, the HUD window removes
//! itself so GPUI's default `QuitMode::LastWindowClosed` still exits the app.
//! (Without that, closing the main window would leave an invisible process
//! behind.) When the HUD window itself is closed (app quit / removal), state
//! is cleared and a later `show` creates a fresh window.
//!
//! # Diagnostics
//!
//! Every state change logs one `[gracevault] HUD_*` line to stderr; set
//! `GV_HUD_LOG=<file>` to append the same lines to a file (used by the B3
//! verification harness). Logging is best-effort and never affects control
//! flow.

use gpui_kit::*;
use gracevault_app::theme::{dark as hud_palette, Palette, FONT_UI, TEXT_BASE, TEXT_XL};
use std::cell::RefCell;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWCP_ROUND, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ---------------------------------------------------------------------------
// Public constants (logical px / ms)
// ---------------------------------------------------------------------------

/// HUD width in logical pixels (380 logical = 570 physical at 150 % DPI).
pub const HUD_WIDTH_PX: f32 = 380.0;
/// HUD height in logical pixels (72 logical = 108 physical at 150 % DPI).
pub const HUD_HEIGHT_PX: f32 = 72.0;
/// Gap between the HUD and the primary monitor's top/right edges, logical px.
pub const HUD_MARGIN_PX: f32 = 24.0;
/// Auto-hide delay in milliseconds (US-67: 2.2 s).
pub const HUD_DURATION_MS: u64 = 2200;
/// Hidden window title used to find our own HWND on the current thread.
/// Also the window's Win32 title; the main window uses "法环存档管理".
pub const HUD_WINDOW_TITLE: &str = "ER-Save HUD";

/// Enable click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) by default.
/// Overridable with `GV_HUD_CLICK_THROUGH=0|1` (read on every show).
pub const DEFAULT_CLICK_THROUGH: bool = true;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Semantic tone of a HUD message. The accent bar colour differs per tone;
/// the dark card keeps high-contrast light text in every tone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HudTone {
    /// Positive confirmation (e.g. restored/saved via hotkey, B4).
    Success,
    /// Failure feedback (e.g. auto backup failed). High-contrast crimson accent.
    Error,
    /// Neutral information (default; brand Grace Gold accent).
    #[default]
    Info,
}

impl HudTone {
    /// Accent bar colour derived from the semantic dark theme palette.
    pub fn accent_color(self, p: &gracevault_app::theme::Palette) -> Rgba {
        match self {
            HudTone::Success => p.success,
            HudTone::Error => p.danger,
            HudTone::Info => p.accent,
        }
    }

    /// Lower-case tag used in diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            HudTone::Success => "success",
            HudTone::Error => "error",
            HudTone::Info => "info",
        }
    }
}

/// Handle to the process' single HUD window (per foreground thread).
///
/// Zero-sized and shared: `HudController::new()` always refers to the same
/// HUD. Hold one in `GraceApp` (`pub hud: hud::HudController`) and call
/// [`HudController::show`] / [`HudController::hide`] on the GPUI main thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct HudController;

impl HudController {
    /// Create a handle. Cheap; does not create the window. The window is
    /// created lazily by the first [`HudController::show`].
    pub fn new() -> Self {
        Self
    }

    /// Show `title` / `subtitle` with the given `tone`, or replace the message
    /// of the HUD that is already visible. Re-shows a hidden HUD at the same
    /// top-right position. Every call restarts the 2.2 s auto-hide timer.
    ///
    /// Must be called on the GPUI foreground thread with the app context
    /// (`&mut Context<GraceApp>` coerces to `&mut App`). Never activates the
    /// HUD or the main window. Empty/control characters are sanitised and
    /// over-long text is ellipsised so it fits the 380x72 card.
    pub fn show(
        &mut self,
        cx: &mut App,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        tone: HudTone,
    ) {
        show_message(cx, title.into(), subtitle.into(), tone);
    }

    /// Hide the HUD immediately and cancel any pending auto-hide timer. Safe
    /// to call when no HUD has ever been shown.
    pub fn hide(&mut self, cx: &mut App) {
        hide_message(cx);
    }

    /// Whether the HUD is currently shown (not hidden by the 2.2 s timer).
    #[allow(dead_code)]
    pub fn is_visible(&self) -> bool {
        HUD.with(|cell| cell.borrow().visible)
    }

    /// Whether a HUD window currently exists (it may be hidden after
    /// auto-hide; the next `show` then replaces it with a fresh window).
    #[allow(dead_code)]
    pub fn is_created(&self) -> bool {
        HUD.with(|cell| cell.borrow().hwnd.is_some())
    }
}

// ---------------------------------------------------------------------------
// Public free functions
// ---------------------------------------------------------------------------

/// Call once after `gpui_kit::init(cx)` and before the first HUD use. Resets
/// the thread-local controller state (no window is created here).
pub fn init(_cx: &mut App) {
    HUD.with(|cell| {
        *cell.borrow_mut() = HudState::default();
    });
}

/// Free-function form of [`HudController::show`] (same HUD window).
pub fn show(cx: &mut App, title: impl Into<String>, subtitle: impl Into<String>, tone: HudTone) {
    HudController::new().show(cx, title, subtitle, tone);
}

/// Free-function form of [`HudController::hide`] (same HUD window).
pub fn hide(cx: &mut App) {
    HudController::new().hide(cx);
}

/// Routing helper for the app: `true` when feedback should go to the HUD,
/// i.e. the main window is **not** the active window (hidden, unfocused or
/// minimized). When this returns `false` the main window is visible and
/// focused, so the caller should use the in-app toast instead.
///
/// This is the GPUI-level check (`Window::is_window_active`), which is false
/// for a hidden window, a minimized window and a window that lost focus.
pub fn should_use_hud(window: &Window, _cx: &App) -> bool {
    !window.is_window_active()
}

/// Same routing check when only an `AnyWindowHandle` is available (e.g. in an
/// async worker task that stored the main window handle). Returns `true`
/// (use the HUD) if the window can no longer be read (closed).
#[allow(dead_code)]
pub fn should_use_hud_for(handle: AnyWindowHandle, cx: &mut App) -> bool {
    handle
        .update(cx, |_, window, _| !window.is_window_active())
        .unwrap_or(true)
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct HudMessage {
    title: String,
    subtitle: String,
    tone: HudTone,
}

impl Default for HudMessage {
    fn default() -> Self {
        Self {
            title: "提示".to_string(),
            subtitle: String::new(),
            tone: HudTone::Info,
        }
    }
}

impl HudMessage {
    fn new(title: String, subtitle: String, tone: HudTone) -> Self {
        // 20 px title: ~16 CJK glyphs fit in the 328 px text column.
        // 13 px subtitle: ~25 CJK glyphs fit.
        let title = fit_text(&title, 32, 16);
        let subtitle = fit_text(&subtitle, 48, 24);
        let title = if title.is_empty() {
            "提示".to_string()
        } else {
            title
        };
        Self {
            title,
            subtitle,
            tone,
        }
    }
}

/// Collapse control characters/whitespace into single spaces and truncate to
/// a display-column budget (`ascii = 1 column`, anything else = 2 columns),
/// appending `…` when truncated. `max_chars` is a second safety bound.
/// CSS `.truncate()` provides a final ellipsis if font metrics still overflow.
fn fit_text(raw: &str, max_cols: usize, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_cols * 3));
    let mut cols = 0usize;
    let mut chars = 0usize;
    let mut truncated = false;
    let mut last_was_space = true; // also trims leading whitespace
    for ch in raw.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if ch == ' ' {
            if last_was_space {
                continue;
            }
            if cols + 1 > max_cols || chars >= max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            cols += 1;
            chars += 1;
            last_was_space = true;
            continue;
        }
        let w = if ch.is_ascii() { 1 } else { 2 };
        if cols + w > max_cols || chars >= max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        cols += w;
        chars += 1;
        last_was_space = false;
    }
    // Trim trailing spaces before ellipsis.
    while out.ends_with(' ') {
        out.pop();
    }
    if truncated && !out.is_empty() {
        out.push('…');
    }
    out
}

struct HudState {
    /// HWND of our HUD window, stored as `isize` so thread-local state stays
    /// plain data (`HWND` is a raw pointer and not `Send`; it is only ever
    /// used on the owning main thread anyway).
    hwnd: Option<isize>,
    view: Option<WeakEntity<HudView>>,
    window_handle: Option<AnyWindowHandle>,
    /// An `open_window` task is in flight; prevents a second window when
    /// several `show` calls arrive before the build closure runs.
    creating: bool,
    visible: bool,
    /// Bumped on every show/hide; timers only act when their generation is
    /// still current (new message cancels the old auto-hide).
    generation: u64,
    /// Absolute epoch-ms deadline of the current message (robust against a
    /// very slow first window creation).
    deadline_ms: i64,
    /// Latest requested message; read by the build closure so a `show` that
    /// arrives while creation is in flight is not lost.
    pending: Option<HudMessage>,
    /// Keeps the `on_window_closed` observer alive.
    close_sub: Option<Subscription>,
}

impl Default for HudState {
    fn default() -> Self {
        Self {
            hwnd: None,
            view: None,
            window_handle: None,
            creating: false,
            visible: false,
            generation: 0,
            deadline_ms: 0,
            pending: None,
            close_sub: None,
        }
    }
}

impl HudState {
    fn clear_window(&mut self) {
        self.hwnd = None;
        self.view = None;
        self.window_handle = None;
        self.visible = false;
        self.creating = false;
    }
}

thread_local! {
    /// One HUD per foreground thread. All access happens on the GPUI main
    /// thread (show/hide, open_window build closure, foreground timers).
    static HUD: RefCell<HudState> = RefCell::new(HudState::default());
}

// ---------------------------------------------------------------------------
// Logging / time
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn hud_log(msg: &str) {
    let line = format!("[{:013}] [er-save] HUD {msg}", now_ms());
    eprintln!("{line}");
    if let Some(path) = gracevault_app::platform::test_hook_env("GV_HUD_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

// ---------------------------------------------------------------------------
// Geometry (primary monitor, top-right, DPI aware, physical pixels)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct HudRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dpi: u32,
}

/// Physical-pixel rectangle for the HUD: `380x72` logical scaled by the
/// primary monitor DPI, with a `24` logical px gap to the top/right edges of
/// the primary monitor's full bounds (`rcMonitor`; a fullscreen game covers
/// the taskbar, so the full monitor is the right anchor). Falls back to the
/// primary screen size if monitor enumeration fails.
fn hud_rect_physical() -> HudRect {
    unsafe {
        let mut dpi = GetDpiForSystem();
        if dpi == 0 {
            dpi = 96;
        }
        dpi = dpi.clamp(96, 480);
        let scale = dpi as f32 / 96.0;
        let w = (HUD_WIDTH_PX * scale).round() as i32;
        let h = (HUD_HEIGHT_PX * scale).round() as i32;
        let margin = (HUD_MARGIN_PX * scale).round() as i32;

        let pt = POINT { x: 0, y: 0 };
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (left, top, right) = if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
            (info.rcMonitor.left, info.rcMonitor.top, info.rcMonitor.right)
        } else {
            (0, 0, GetSystemMetrics(SM_CXSCREEN).max(w + margin * 2))
        };
        let x = (right - w - margin).max(left);
        let y = top + margin;
        HudRect { x, y, w, h, dpi }
    }
}

// ---------------------------------------------------------------------------
// Win32: styles, show/hide, HWND lookup, diagnostics
// ---------------------------------------------------------------------------

fn click_through_enabled() -> bool {
    match std::env::var("GV_HUD_CLICK_THROUGH").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => DEFAULT_CLICK_THROUGH,
    }
}

fn window_state_str(hwnd: isize) -> String {
    unsafe {
        let h = hwnd as HWND;
        let mut wr = RECT::default();
        let mut cr = RECT::default();
        let _ = GetWindowRect(h, &mut wr);
        let _ = GetClientRect(h, &mut cr);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let sty = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let fg = GetForegroundWindow() as isize;
        let visible = IsWindowVisible(h) != 0;
        let dpi = GetDpiForWindow(h);
        format!(
            "hwnd=0x{hwnd:X} visible={visible} fg=0x{fg:X} exstyle=0x{ex:08X} style=0x{sty:08X} topmost={} rect={},{} {}x{} client={}x{} dpi={dpi}",
            (ex & WS_EX_TOPMOST) != 0,
            wr.left,
            wr.top,
            wr.right - wr.left,
            wr.bottom - wr.top,
            cr.right - cr.left,
            cr.bottom - cr.top,
        )
    }
}

/// Apply the HUD's Win32 styles and physical rectangle. Called from the
/// `open_window` build closure (before the first frame) and again on every
/// subsequent show (re-asserts `WS_EX_NOACTIVATE`/topmost/geometry in case
/// DPI or monitor layout changed).
///
/// `WS_POPUP` (keeping `WS_VISIBLE` if present) removes the 11 px non-client
/// frame so client == window == 380x72 logical; `WS_EX_NOACTIVATE` is what
/// actually prevents a click on the HUD from activating it (GPUI's
/// `WM_MOUSEACTIVATE` returns `MA_ACTIVATE`, which NOACTIVATE overrides).
fn apply_hud_win32(hwnd: isize, rect: &HudRect) {
    let h = hwnd as HWND;
    unsafe {
        let old_ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let mut new_ex = old_ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if click_through_enabled() {
            // Spike-verified pair: WS_EX_TRANSPARENT alone does not pass
            // clicks through; LAYERED|TRANSPARENT does and keeps the text.
            new_ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
        }
        if new_ex != old_ex {
            SetWindowLongPtrW(h, GWL_EXSTYLE, new_ex as isize);
        }
        let old_style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let visible_bit = old_style & WS_VISIBLE;
        let new_style = WS_POPUP | visible_bit;
        if new_style != old_style {
            SetWindowLongPtrW(h, GWL_STYLE, new_style as isize);
        }
        // HWND_TOPMOST + SWP_NOACTIVATE: topmost without ever activating.
        SetWindowPos(
            h,
            HWND_TOPMOST,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        // Hardware-clipped rounded corners on Windows 11 with a dark obsidian
        // border (prevents transparent corner white-halo artifacts over games
        // and prevents light-mode OS white window borders). Safe no-op on Win10.
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&corner as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let border_color = Palette::colorref(hud_palette().hud_border);
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_BORDER_COLOR as u32,
            (&border_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Topmost + `SW_SHOWNOACTIVATE` at the given physical rectangle. Never calls
/// `SetForegroundWindow`/`SetFocus`/`SetActiveWindow`.
fn show_hud_window(hwnd: isize, rect: &HudRect) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    unsafe {
        if IsWindow(h) == 0 {
            return;
        }
        apply_hud_win32(hwnd, rect);
        ShowWindow(h, SW_SHOWNOACTIVATE);
    }
}

/// Hide with Win32 `SW_HIDE` (the window stays alive but hidden; the next
/// `show` removes it and creates a fresh one so no stale frame is shown).
/// Logs the resulting state so the harness can measure auto-hide latency.
fn hide_hud_window(hwnd: isize, reason: &str, generation: u64) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    unsafe {
        if IsWindow(h) == 0 {
            return;
        }
        ShowWindow(h, SW_HIDE);
    }
    hud_log(&format!(
        "HIDE reason={reason} gen={generation} {}",
        window_state_str(hwnd)
    ));
}

struct FindHudCtx<'a> {
    pid: u32,
    title: &'a [u16],
    found: isize,
}

unsafe extern "system" fn enum_hud_window(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = unsafe { &mut *(lparam as *mut FindHudCtx<'_>) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != ctx.pid {
        return 1; // continue
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len > 0 && len as usize == ctx.title.len() && buf[..len as usize] == *ctx.title {
        ctx.found = hwnd as isize;
        return 0; // stop
    }
    1
}

/// Find our HUD HWND without adding a `raw-window-handle` dependency: match
/// the window title (`HUD_WINDOW_TITLE`, set by `CreateWindowExW` before the
/// build closure runs) among this process' top-level windows. The title is
/// unique to the HUD (the main window is "法环存档助手"). `FindWindowW` is a
/// fallback for the unlikely case that `EnumWindows` yields nothing.
fn find_hud_hwnd() -> Option<isize> {
    let title: Vec<u16> = HUD_WINDOW_TITLE.encode_utf16().collect();
    let pid = unsafe { GetCurrentProcessId() };
    let mut ctx = FindHudCtx {
        pid,
        title: &title,
        found: 0,
    };
    unsafe {
        EnumWindows(
            Some(enum_hud_window),
            &mut ctx as *mut FindHudCtx<'_> as LPARAM,
        );
    }
    if ctx.found != 0 {
        return Some(ctx.found);
    }
    // Fallback: direct lookup by title, verified to belong to this process.
    let mut wide = title.clone();
    wide.push(0);
    let h = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
    if !h.is_null() {
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut win_pid) };
        if win_pid == pid {
            return Some(h as isize);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Message lifecycle
// ---------------------------------------------------------------------------

fn show_message(cx: &mut App, title: String, subtitle: String, tone: HudTone) {
    let message = HudMessage::new(title, subtitle, tone);
    let now = now_ms();
    let (generation, view, window_handle, hwnd, start_create, stale_hidden) = HUD.with(|cell| {
        let mut st = cell.borrow_mut();
        st.generation = st.generation.wrapping_add(1);
        let generation = st.generation;
        st.deadline_ms = now + HUD_DURATION_MS as i64;
        st.pending = Some(message.clone());
        // Reuse only a HUD that is currently *visible*. GPUI does not repaint
        // a Win32-hidden window until it is shown again, so re-showing the
        // hidden window would flash the previous message for roughly one
        // vsync before the new frame is presented. When hidden, the old
        // window is removed and a fresh `show: true` window is created with
        // the new message, so the first visible frame is always the new text
        // (verified in migration/spike/b3-hud/RESULTS.md).
        let can_reuse =
            st.visible && st.hwnd.is_some() && st.view.is_some() && st.window_handle.is_some();
        if can_reuse {
            (
                generation,
                st.view.clone(),
                st.window_handle,
                st.hwnd,
                false,
                None,
            )
        } else if st.creating {
            // Creation is already in flight. The build closure reads the
            // latest `pending` message and `deadline_ms`; the timer armed
            // below belongs to the latest generation.
            (generation, None, None, None, false, None)
        } else {
            // Remove any stale hidden window before creating the new one.
            let stale_wh = st.window_handle;
            st.clear_window();
            st.creating = true;
            (generation, None, None, None, true, stale_wh)
        }
    });

    // Arm (or re-arm) the 2.2 s auto-hide for this generation. Old timers
    // become no-ops because their generation no longer matches.
    arm_hide_timer(cx, generation);

    if let (Some(view), Some(hwnd), Some(window_handle)) = (view, hwnd, window_handle) {
        // Reuse: replace text, schedule a redraw, re-assert styles/position,
        // then show without activating. Mirrors the B2 spike's verified
        // order: set text + notify/refresh -> Win32 show (measured +3..11 ms
        // for the replacement to appear in the B3 spike).
        let updated = view.update(cx, |view, cx| {
            view.message = message.clone();
            cx.notify();
        });
        if updated.is_err() {
            hud_log(&format!(
                "STALE gen={generation} view released; recreating a fresh HUD window"
            ));
            HUD.with(|cell| {
                let mut st = cell.borrow_mut();
                st.clear_window();
                st.creating = true;
            });
            create_hud_window(cx);
            return;
        }
        let refreshed = window_handle
            .update(cx, |_, window, _| window.refresh())
            .is_ok();
        if !refreshed {
            hud_log(&format!(
                "STALE gen={generation} window gone; recreating a fresh HUD window"
            ));
            HUD.with(|cell| {
                let mut st = cell.borrow_mut();
                st.clear_window();
                st.creating = true;
            });
            create_hud_window(cx);
            return;
        }
        let rect = hud_rect_physical();
        show_hud_window(hwnd, &rect);
        HUD.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.generation == generation {
                st.visible = true;
            }
        });
        hud_log(&format!(
            "SHOW gen={generation} mode=reuse tone={} title={:?} subtitle={:?} click_through={} {}",
            message.tone.as_str(),
            message.title,
            message.subtitle,
            click_through_enabled(),
            window_state_str(hwnd)
        ));
    } else if start_create {
        if let Some(stale_wh) = stale_hidden {
            let _ = stale_wh.update(cx, |_, window, _| window.remove_window());
        }
        create_hud_window(cx);
    } else {
        // Creation is already in flight. The build closure reads the latest
        // `pending` message and `deadline_ms`, and the timer armed above
        // belongs to the latest generation.
        hud_log(&format!(
            "QUEUED gen={generation} creation in flight; latest message will be used"
        ));
    }
}

fn hide_message(_cx: &mut App) {
    let (hwnd, generation, was_visible) = HUD.with(|cell| {
        let mut st = cell.borrow_mut();
        st.generation = st.generation.wrapping_add(1);
        st.pending = None;
        let was_visible = st.visible;
        st.visible = false;
        (st.hwnd, st.generation, was_visible)
    });
    if was_visible {
        if let Some(hwnd) = hwnd {
            hide_hud_window(hwnd, "manual", generation);
        }
    }
}

fn arm_hide_timer(cx: &mut App, generation: u64) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(HUD_DURATION_MS))
            .await;
        // Back on the GPUI foreground thread. Hide only if this timer still
        // belongs to the latest show and the message is due.
        let hide = HUD.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.generation == generation && st.visible {
                st.visible = false;
                st.hwnd
            } else {
                None
            }
        });
        if let Some(hwnd) = hide {
            hide_hud_window(hwnd, "auto", generation);
        }
    })
    .detach();
}

fn create_hud_window(cx: &mut App) {
    let rect = hud_rect_physical();
    let scale = (rect.dpi as f32 / 96.0).max(0.5);
    // WindowOptions bounds are logical; the build closure also sets the exact
    // physical rectangle with SetWindowPos, like the spike.
    let bounds = Bounds::new(
        point(px(rect.x as f32 / scale), px(rect.y as f32 / scale)),
        size(px(HUD_WIDTH_PX), px(HUD_HEIGHT_PX)),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(HUD_WINDOW_TITLE.into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        kind: WindowKind::PopUp,
        // D6 route: official backend, visible from creation, no focus steal
        // (GPUI uses SW_SHOWNOACTIVATE when focus == false).
        focus: false,
        show: true,
        // Opaque swapchain + Win11 DWM hardware rounded corners (`DWMWCP_ROUND`)
        // so corners are crisp over fullscreen/borderless games with zero white
        // alpha-compositing artifacts.
        window_background: WindowBackgroundAppearance::Opaque,
        is_resizable: false,
        is_movable: false,
        is_minimizable: false,
        ..Default::default()
    };

    hud_log(&format!(
        "CREATE_BEGIN rect={},{} {}x{} dpi={} click_through={}",
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        rect.dpi,
        click_through_enabled()
    ));

    let task = open_window(options, cx, move |window, cx| {
        // Build closure: runs on the GPUI main thread before the first draw.
        // Apply WS_EX_NOACTIVATE + WS_POPUP + TOPMOST immediately so the
        // first visible frame already has the right styles/geometry/text.
        let hwnd = find_hud_hwnd();
        let rect = hud_rect_physical();
        if let Some(h) = hwnd {
            apply_hud_win32(h, &rect);
        } else {
            hud_log("ERROR hwnd_lookup_failed_in_build; styles NOT applied");
        }
        // `pending` is None if `hide()` was called while creation was in
        // flight; in that case hide the freshly built window immediately.
        let (message, had_pending) = HUD.with(|cell| {
            let st = cell.borrow();
            (st.pending.clone().unwrap_or_default(), st.pending.is_some())
        });
        let view = cx.new(|cx| HudView::new(window, cx, message));
        let (should_show, generation, tone_tag, title_for_log, subtitle_for_log) = HUD.with(|cell| {
            let mut st = cell.borrow_mut();
            st.hwnd = hwnd;
            st.view = Some(view.downgrade());
            st.window_handle = Some(window.window_handle());
            st.creating = false;
            let should_show = hwnd.is_some() && had_pending && now_ms() < st.deadline_ms;
            st.visible = should_show;
            let msg = st.pending.clone().unwrap_or_default();
            (
                should_show,
                st.generation,
                msg.tone.as_str(),
                msg.title.clone(),
                msg.subtitle.clone(),
            )
        });
        hud_log(&format!(
            "BUILD hwnd={} {}",
            hwnd.map(|h| format!("0x{h:X}")).unwrap_or_else(|| "none".to_string()),
            hwnd.map(window_state_str).unwrap_or_default()
        ));
        if should_show {
            if let Some(h) = hwnd {
                hud_log(&format!(
                    "SHOW gen={generation} mode=create tone={tone_tag} title={title_for_log:?} subtitle={subtitle_for_log:?} click_through={} {}",
                    click_through_enabled(),
                    window_state_str(h)
                ));
            }
        }
        // Install once: when the last non-HUD window closes, remove the HUD
        // window too so GPUI's LastWindowClosed quit mode still exits.
        install_close_watch(cx);
        if !should_show {
            if let Some(h) = hwnd {
                hide_hud_window(h, "cancelled-or-expired-during-create", 0);
            }
        }
        view
    });

    // Watch the open_window task so a failed creation does not leave
    // `creating == true` forever preventing retries.
    cx.spawn(async move |_cx| {
        if let Err(err) = task.await {
            hud_log(&format!("ERROR open_window_failed err={err}"));
            HUD.with(|cell| {
                let mut st = cell.borrow_mut();
                st.creating = false;
                st.clear_window();
            });
        }
    })
    .detach();
}

/// Observe window closes. Two cases:
/// * the HUD window itself closed (app quit / explicit removal) -> clear state;
/// * the last non-HUD window closed -> remove the HUD so the app can quit
///   (GPUI default `QuitMode::LastWindowClosed` only quits when *all* windows,
///   including the hidden HUD, are gone).
fn install_close_watch(cx: &mut App) {
    let sub = cx.on_window_closed(|cx, closed_id| {
        let (hud_id, hud_handle) = HUD.with(|cell| {
            let st = cell.borrow();
            (
                st.window_handle.map(|wh| wh.window_id()),
                st.window_handle,
            )
        });
        let (Some(hud_id), Some(hud_handle)) = (hud_id, hud_handle) else {
            return;
        };
        if closed_id == hud_id {
            hud_log("CLOSED hud window closed; clearing state");
            HUD.with(|cell| {
                let mut st = cell.borrow_mut();
                st.clear_window();
                st.close_sub = None;
            });
            return;
        }
        let others_remain = cx.windows().iter().any(|w| w.window_id() != hud_id);
        if !others_remain {
            hud_log("CLOSE_WITH_MAIN last non-HUD window closed; removing HUD window");
            HUD.with(|cell| {
                cell.borrow_mut().visible = false;
            });
            let _ = hud_handle.update(cx, |_, window, _| window.remove_window());
        }
    });
    let replaced = HUD.with(|cell| cell.borrow_mut().close_sub.replace(sub));
    drop(replaced);
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

struct HudView {
    message: HudMessage,
}

impl HudView {
    fn new(_window: &mut Window, _cx: &mut Context<Self>, message: HudMessage) -> Self {
        Self { message }
    }
}

impl Render for HudView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = hud_palette();
        let accent = self.message.tone.accent_color(&p);
        let title = self.message.title.clone();
        let subtitle = self.message.subtitle.clone();

        let mut column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(TEXT_XL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.hud_title_fg)
                    .truncate()
                    .child(title),
            );
        if !subtitle.is_empty() {
            column = column.child(
                div()
                    .text_size(px(TEXT_BASE))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(p.hud_subtitle_fg)
                    .truncate()
                    .child(subtitle),
            );
        }

        // Opaque dark obsidian card filling 100% of the swapchain (corners are
        // clipped cleanly by Win11 DWM `DWMWCP_ROUND`), 4 px tone accent bar,
        // TEXT_XL semibold title, TEXT_BASE subtitle.
        // Deliberately static: no opacity/transform animation, so the text is
        // complete on the very first frame (D6: <= 100 ms, no input needed).
        div()
            .size_full()
            .bg(p.hud_bg)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .px(px(18.))
            .font_family(FONT_UI)
            .child(
                div()
                    .flex_none()
                    .w(px(4.))
                    .h(px(44.))
                    .rounded(px(2.))
                    .bg(accent),
            )
            .child(column)
    }
}

// ---------------------------------------------------------------------------
// Unit tests for the pure text-fitting helper (no GPUI window needed)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    // NOTE: no `use super::*` here. `hud.rs` glob-imports `gpui_kit::*`, which
    // brings GPUI's own `test` attribute macro into scope; a glob import in
    // the test module would make `#[test]` resolve to that macro and recurse.
    // Explicit imports keep the built-in `#[test]` attribute.
    use super::{
        fit_text, HudMessage, HudTone, HUD_DURATION_MS, HUD_HEIGHT_PX, HUD_MARGIN_PX, HUD_WIDTH_PX,
    };

    #[test]
    fn hud_text_is_sanitised_and_fitted() {
        let m = HudMessage::new(
            "  自动备份\n失败\t ".to_string(),
            "存档正被游戏占用，30 秒后重试".to_string(),
            HudTone::Error,
        );
        assert_eq!(m.title, "自动备份 失败");
        assert_eq!(m.subtitle, "存档正被游戏占用，30 秒后重试");
        assert_eq!(m.tone, HudTone::Error);

        // 16 CJK glyphs fit the 32-column title budget; longer is ellipsised.
        let long = HudMessage::new("一二三四五六七八九十一二三四五六七八".into(), String::new(), HudTone::Info);
        assert_eq!(long.title.chars().count(), 17);
        assert!(long.title.ends_with('…'));
        // ASCII counts as one column; mixed width does not split a glyph.
        let ascii = fit_text("Auto backup failed", 12, 30);
        assert_eq!(ascii, "Auto backup…");
        // Whitespace is collapsed; empty title falls back to a readable label.
        let empty = HudMessage::new("   ".into(), " \n ".into(), HudTone::Info);
        assert_eq!(empty.title, "提示");
        assert!(empty.subtitle.is_empty());
        // Subtitle is optional and long subtitles are cut on a char boundary.
        let sub = fit_text("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ", 48, 24);
        assert_eq!(sub.chars().count(), 25);
        assert!(sub.ends_with('…'));
    }

    #[test]
    fn hud_tone_accents_are_distinct_and_bright() {
        let p = gracevault_app::theme::dark();
        let tones = [HudTone::Success, HudTone::Error, HudTone::Info];
        assert_ne!(HudTone::Success.accent_color(&p), HudTone::Error.accent_color(&p));
        assert_ne!(HudTone::Error.accent_color(&p), HudTone::Info.accent_color(&p));
        for t in tones {
            let c = t.accent_color(&p);
            let luma = (0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b) * 255.0;
            assert!(luma > 120.0, "accent for {:?} too dark on dark card", t);
        }
        assert_eq!(HudTone::default(), HudTone::Info);
    }

    #[test]
    fn hud_timing_and_size_constants_match_us_67() {
        assert_eq!(HUD_DURATION_MS, 2200);
        assert_eq!((HUD_WIDTH_PX, HUD_HEIGHT_PX, HUD_MARGIN_PX), (380.0, 72.0, 24.0));
    }
}

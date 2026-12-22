//! Small Windows-facing helpers for Batch 2: system appearance, reduced motion,
//! and the two short synthesized chimes (C6→G6 for save, G5→E5→C5 for restore).
//!
//! Everything here is local and best-effort: sound failures never fail an
//! operation; no registry writes are performed.

use std::cell::Cell;
use std::sync::OnceLock;

thread_local! {
    static SUPPRESS_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// True while the current thread is inside an intentional `catch_unwind`
/// (such as best-effort thumbnail capture). The global panic hook checks this
/// so swallowed background panics never trigger a fatal error dialog.
pub fn is_panic_hook_suppressed() -> bool {
    SUPPRESS_PANIC_HOOK.with(Cell::get)
}

#[cfg(windows)]
struct SuppressPanicHookGuard(bool);

#[cfg(windows)]
impl SuppressPanicHookGuard {
    fn enter() -> Self {
        let prev = SUPPRESS_PANIC_HOOK.with(|c| c.replace(true));
        Self(prev)
    }
}

#[cfg(windows)]
impl Drop for SuppressPanicHookGuard {
    fn drop(&mut self) {
        SUPPRESS_PANIC_HOOK.with(|c| c.set(self.0));
    }
}

/// Read a test-only environment hook (`GV_*`).
///
/// Active in debug builds and when `--features test-hooks` is enabled; always
/// returns `None` in standard release builds so test harnesses cannot bypass
/// native dialogs or redirect output in shipped binaries.
#[cfg(any(debug_assertions, feature = "test-hooks"))]
pub fn test_hook_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(not(any(debug_assertions, feature = "test-hooks")))]
#[inline]
pub fn test_hook_env(_name: &str) -> Option<String> {
    None
}

/// Convenience helper for boolean test-only environment hooks (`=1`).
pub fn test_hook_enabled(name: &str) -> bool {
    test_hook_env(name).as_deref() == Some("1")
}

#[cfg(windows)]
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HWND, RECT};
#[cfg(windows)]
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetWindowDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC,
    HGDIOBJ, RGBQUAD, SRCCOPY,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::Xps::PrintWindow;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    PW_RENDERFULLCONTENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    Save,
    Restore,
}

impl Chime {
    fn notes(self) -> &'static [(f32, u16)] {
        // Frequencies in Hz, duration in ms. Short, gentle, and distinct.
        match self {
            Chime::Save => &[(1046.50, 85), (1567.98, 120)],
            Chime::Restore => &[(783.99, 75), (659.25, 75), (523.25, 135)],
        }
    }
}

/// `true` when Windows is currently in the dark app appearance.
pub fn system_dark() -> bool {
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        ) {
            if let Ok(light) = key.get_value::<u32, _>("AppsUseLightTheme") {
                return light == 0;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// `true` when the user asked Windows to minimize animations.
pub fn system_reduce_motion() -> bool {
    #[cfg(windows)]
    {
        let mut enabled: i32 = 1;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            )
        };
        if ok == 0 {
            false
        } else {
            enabled == 0
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn synth_wav(notes: &[(f32, u16)]) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 44_100;
    const GAP_MS: u16 = 16;
    let mut samples: Vec<i16> = Vec::new();
    for &(freq, ms) in notes {
        let total = (SAMPLE_RATE as f32 * ms as f32 / 1000.0).round() as usize;
        let attack = ((SAMPLE_RATE as f32 * 0.008) as usize).min(total / 3);
        let release = ((SAMPLE_RATE as f32 * 0.020) as usize).min(total / 2);
        for i in 0..total {
            let t = i as f32 / SAMPLE_RATE as f32;
            let mut env = 1.0_f32;
            if attack > 0 && i < attack {
                env = i as f32 / attack as f32;
            }
            if release > 0 && i + release > total {
                env = env.min((total - i) as f32 / release as f32);
            }
            // A little second harmonic makes the tone feel like a soft chime
            // rather than a raw beep, while staying quiet (peak ~0.20).
            let wave = (2.0 * std::f32::consts::PI * freq * t).sin() * 0.8
                + (4.0 * std::f32::consts::PI * freq * t).sin() * 0.2;
            samples.push((wave * env * 0.20 * i16::MAX as f32) as i16);
        }
        let gap = (SAMPLE_RATE as f32 * GAP_MS as f32 / 1000.0).round() as usize;
        samples.extend(std::iter::repeat_n(0, gap));
    }
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn wav_for(chime: Chime) -> &'static [u8] {
    static SAVE: OnceLock<Vec<u8>> = OnceLock::new();
    static RESTORE: OnceLock<Vec<u8>> = OnceLock::new();
    match chime {
        Chime::Save => SAVE.get_or_init(|| synth_wav(Chime::Save.notes())),
        Chime::Restore => RESTORE.get_or_init(|| synth_wav(Chime::Restore.notes())),
    }
}

/// Play a short synthesized chime. Best-effort; never blocks or fails a write.
/// `GV_MUTE_AUDIO=1` skips the hardware call (used by automated review scripts);
/// `GV_SOUND_LOG=<path>` appends one line so scripts can prove the right chime
/// was requested on success and that failures did not request one.
pub fn play_chime(chime: Chime, sound_enabled: bool) {
    let wav = wav_for(chime);
    let muted_env = test_hook_enabled("GV_MUTE_AUDIO");
    if let Some(path) = test_hook_env("GV_SOUND_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let kind = match chime {
                Chime::Save => "save",
                Chime::Restore => "restore",
            };
            let _ = writeln!(
                f,
                "chime={} enabled={} muted_env={} wav_bytes={}",
                kind,
                sound_enabled,
                muted_env,
                wav.len()
            );
        }
    }
    if !sound_enabled || muted_env {
        return;
    }
    #[cfg(windows)]
    {
        // PlaySoundW with SND_MEMORY|SND_ASYNC keeps the WAV bytes alive in the
        // OnceLock and returns immediately. SND_NODEFAULT avoids the system
        // beep fallback when no audio device is available.
        unsafe {
            PlaySoundW(
                wav.as_ptr() as *const u16,
                std::ptr::null_mut(),
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
    }
}

/// Fatal startup message box (B2 keeps it simple; release builds have no console).
pub fn fatal_message(title: &str, body: &str) {
    #[cfg(windows)]
    {
        let wide = |s: &str| -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        };
        let t = wide(title);
        let b = wide(body);
        unsafe {
            MessageBoxW(std::ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("{title}: {body}");
    }
}

/// Default production paths (used only when no CLI/env override is passed).
pub fn default_paths() -> (std::path::PathBuf, std::path::PathBuf) {
    // US-74: the old Tauri app's default vault directory is
    // `%LOCALAPPDATA%\GraceVault\vault` (see legacy `default_vault_dir()`).
    // The new app must open that same directory so the existing
    // `index.db` (and blobs/thumbs) are migrated instead of silently creating
    // a fresh empty vault one level above it. Logs stay in `...\GraceVault\logs`.
    let vault = dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("GraceVault")
        .join("vault");
    let saves = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("EldenRing");
    (vault, saves)
}

// ---------------------------------------------------------------------------
// B3: read-only game-window thumbnail (960x540 JPEG)
// ---------------------------------------------------------------------------

/// Thumbnail width in pixels (16:9). The UI card renders this at a much
/// smaller size; 960x540 keeps fullscreen text readable when zoomed.
pub const THUMBNAIL_WIDTH: u32 = 960;
/// Thumbnail height in pixels (16:9).
pub const THUMBNAIL_HEIGHT: u32 = 540;
/// Only a foreground window owned by this process image is ever captured.
pub const GAME_PROCESS_IMAGE: &str = "eldenring.exe";
/// Upper bound on how long `capture_game_thumbnail` waits for the capture
/// worker. The worker is detached if the (GPU-stalled) game never answers;
/// callers are never blocked past this budget.
const THUMBNAIL_TIMEOUT_MS: u64 = 1500;
/// Refuse absurd window sizes before allocating a full-window bitmap
/// (40 MP covers 4K and ultrawide; a bogus rect cannot exhaust memory).
const THUMBNAIL_MAX_SOURCE_PIXELS: i64 = 40_000_000;

/// Read-only capture of the currently foreground **Elden Ring** window as a
/// 960x540 baseline JPEG (`Some(jpeg_bytes)`), or `None`.
///
/// Contract (B3 C2):
/// * Only the foreground window is considered, and only when its process
///   image is `eldenring.exe` (case-insensitive, verified via
///   `GetForegroundWindow` + `GetWindowThreadProcessId` + `OpenProcess` +
///   `QueryFullProcessImageNameW`). A missing game, a different foreground
///   window (launcher, our own app, explorer…), or a protected/elevated game
///   process whose image name cannot be read all yield `None`.
/// * The game window is captured with GDI `PrintWindow(PW_RENDERFULLCONTENT)`
///   on a 32-bit DIB section, falling back to `BitBlt(SRCCOPY|CAPTUREBLT)`
///   from the window DC when `PrintWindow` fails **or** produces a single
///   flat colour (the usual symptom of a D3D/flip window refusing
///   `WM_PRINT`). A flat/blank result from both is reported as `None`
///   instead of persisting a misleading black thumbnail.
/// * The frame is centre-cropped to 16:9 and bilinearly resized to exactly
///   960x540, then JPEG-encoded (quality 82).
/// * Never writes files, never touches the vault/registry, never sends input,
///   never activates or moves any window, never panics (a panic inside the
///   worker is caught and mapped to `None`).
/// * Bounded latency: Win32 `PrintWindow` can block on a hung window, so the
///   capture runs on a short-lived worker thread and the caller waits at most
///   [`THUMBNAIL_TIMEOUT_MS`] (1.5 s), returning `None` on timeout.
///
/// Call only for the automatic "Auto" snapshot (and later manual saves); B3
/// does not capture on launch/exit snapshots. A `None` result is expected and
/// must never fail, delay or retry the backup itself.
///
/// Note: real Elden Ring (D3D12 fullscreen / EAC) is **not** verified here —
/// no real game was launched. Sandbox evidence uses a fake foreground window
/// whose process image is named `eldenring.exe`; see
/// `migration/spike/b3-hud/RESULTS.md`.
pub fn capture_game_thumbnail() -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        // Run the blocking GDI work off-thread so a hung/stalled game window
        // can never stall the auto-backup worker past THUMBNAIL_TIMEOUT_MS.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Option<Vec<u8>>>(1);
        let spawned = std::thread::Builder::new()
            .name("gv-thumbnail".into())
            .spawn(move || {
                let _guard = SuppressPanicHookGuard::enter();
                let result =
                    std::panic::catch_unwind(capture_game_thumbnail_sync).unwrap_or(None);
                let _ = tx.send(result);
            });
        if spawned.is_err() {
            return None;
        }
        rx.recv_timeout(std::time::Duration::from_millis(THUMBNAIL_TIMEOUT_MS))
            .ok()
            .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// True when `path`'s file name is the game executable (pure helper so the
/// process check is unit-testable without a real process).
pub(crate) fn process_path_is_game(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or("");
    name.eq_ignore_ascii_case(GAME_PROCESS_IMAGE)
}

/// Background-thread body of [`capture_game_thumbnail`].
#[cfg(windows)]
fn capture_game_thumbnail_sync() -> Option<Vec<u8>> {
    // Only the *foreground* window is ever considered. If the desktop is
    // locked there is no foreground window (null) -> None, fail closed.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    capture_game_hwnd(hwnd)
}

/// Validate `hwnd` (visible, not minimized, process image `eldenring.exe`)
/// and capture it as a 960x540 JPEG. Shared by the production foreground
/// entry point and the sandbox hwnd tests (which exercise the same process
/// validation + GDI pipeline on a fake `eldenring.exe` window when the
/// desktop is locked and GetForegroundWindow is null).
#[cfg(windows)]
fn capture_game_hwnd(hwnd: HWND) -> Option<Vec<u8>> {
    unsafe {
        if !is_game_window(hwnd) {
            return None;
        }
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width < 64 || height < 64 {
            return None;
        }
        if (width as i64) * (height as i64) > THUMBNAIL_MAX_SOURCE_PIXELS {
            return None;
        }
        let bgra = capture_window_bgra(hwnd, width, height)?;
        encode_thumbnail(&bgra, width as u32, height as u32)
    }
}

/// Test-only bridge for the sandbox evidence: runs the exact production
/// pipeline on an explicit HWND (still requires the process image to be
/// `eldenring.exe`). Not compiled into production builds.
#[cfg(all(test, windows))]
pub(crate) fn capture_game_hwnd_for_test(raw_hwnd: isize) -> Option<Vec<u8>> {
    capture_game_hwnd(raw_hwnd as HWND)
}

/// Verify that `hwnd` belongs to a process whose image file name is
/// `eldenring.exe`. Read-only; uses `PROCESS_QUERY_LIMITED_INFORMATION`
/// (works without elevated rights for a normal game process; returns false
/// on access denied so higher-integrity games fail closed to `None`).
#[cfg(windows)]
unsafe fn is_game_window(hwnd: HWND) -> bool {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 || len == 0 || len as usize > buf.len() {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        process_path_is_game(&path)
    }
}

/// Capture the window's pixels (BGRA, top-down, alpha ignored) using
/// `PrintWindow(PW_RENDERFULLCONTENT)` and, when that fails or is flat,
/// `BitBlt` from the window DC. Returns `None` if both fail or both are flat.
#[cfg(windows)]
unsafe fn capture_window_bgra(hwnd: HWND, width: i32, height: i32) -> Option<Vec<u8>> {
    unsafe {
        let src_dc = GetWindowDC(hwnd);
        if src_dc.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(src_dc);
        if mem_dc.is_null() {
            ReleaseDC(hwnd, src_dc);
            return None;
        }
        let bitmap = CreateCompatibleBitmap(src_dc, width, height);
        if bitmap.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(hwnd, src_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bitmap as HGDIOBJ);

        // 1) PrintWindow: DWM-composited content (flag 2 = PW_RENDERFULLCONTENT).
        let printed = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0;
        SelectObject(mem_dc, old);
        let mut pixels = if printed {
            read_bitmap_bgra(mem_dc, bitmap, width, height)
        } else {
            None
        };
        let mut have_pixels = pixels.as_ref().map(|p| !is_uniform_bgra(p)).unwrap_or(false);

        // 2) Fallback BitBlt (only if PrintWindow failed or produced a flat
        //    image). SRCCOPY|CAPTUREBLT also picks up layered windows.
        if !have_pixels {
            let selected = SelectObject(mem_dc, bitmap as HGDIOBJ);
            let blt = BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                src_dc,
                0,
                0,
                SRCCOPY | CAPTUREBLT,
            );
            SelectObject(mem_dc, selected);
            if blt != 0 {
                if let Some(blt_pixels) = read_bitmap_bgra(mem_dc, bitmap, width, height) {
                    if !is_uniform_bgra(&blt_pixels) {
                        pixels = Some(blt_pixels);
                        have_pixels = true;
                    }
                }
            }
        }

        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(mem_dc);
        ReleaseDC(hwnd, src_dc);

        if have_pixels {
            pixels
        } else {
            None
        }
    }
}

/// Read the selected-out 32-bit top-down DIB into a BGRA byte buffer.
#[cfg(windows)]
unsafe fn read_bitmap_bgra(
    mem_dc: HDC,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
) -> Option<Vec<u8>> {
    unsafe {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // negative = top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut buf = vec![0u8; (width as usize).checked_mul(height as usize)?.checked_mul(4)?];
        let lines = GetDIBits(
            mem_dc,
            bitmap,
            0,
            height as u32,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut info,
            DIB_RGB_COLORS,
        );
        if lines == 0 {
            return None;
        }
        Some(buf)
    }
}

/// A capture where every pixel has the same RGB value is a failed capture
/// (all-black PrintWindow result, protected content), not a thumbnail.
fn is_uniform_bgra(buf: &[u8]) -> bool {
    let mut pixels = buf.chunks_exact(4);
    let Some(first) = pixels.next() else {
        return true;
    };
    !pixels.any(|p| p[0] != first[0] || p[1] != first[1] || p[2] != first[2])
}

/// Convert a raw BGRA frame to a 960x540 JPEG: centre-crop to 16:9, bilinear
/// resize, JPEG quality 82. Pure (no Win32), unit-tested with a synthetic
/// frame.
pub(crate) fn encode_thumbnail(bgra: &[u8], src_w: u32, src_h: u32) -> Option<Vec<u8>> {
    let (sw, sh) = (src_w as usize, src_h as usize);
    if sw < 16 || sh < 16 {
        return None;
    }
    if bgra.len() < sw.checked_mul(sh)?.checked_mul(4)? {
        return None;
    }
    // BGRA -> RGB (the alpha byte of a GDI capture is undefined; drop it).
    let mut rgb = Vec::with_capacity(sw * sh * 3);
    for px in bgra[..sw * sh * 4].chunks_exact(4) {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    let img = image::RgbImage::from_raw(src_w, src_h, rgb)?;
    // Centre-crop to 16:9 without distorting the game image.
    let (cw, ch) = if src_w as u64 * 9 > src_h as u64 * 16 {
        ((src_h as u64 * 16 / 9) as u32, src_h)
    } else {
        (src_w, (src_w as u64 * 9 / 16) as u32)
    };
    let cw = cw.max(1);
    let ch = ch.max(1);
    let x = (src_w - cw) / 2;
    let y = (src_h - ch) / 2;
    let cropped = image::imageops::crop_imm(&img, x, y, cw, ch).to_image();
    let resized = image::imageops::resize(
        &cropped,
        THUMBNAIL_WIDTH,
        THUMBNAIL_HEIGHT,
        image::imageops::FilterType::Triangle,
    );
    let mut out = Vec::with_capacity(64 * 1024);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
    encoder.encode_image(&resized).ok()?;
    // Sanity: a JPEG must start with SOI (FF D8).
    if out.len() < 4 || out[0] != 0xFF || out[1] != 0xD8 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_headers_and_lengths_are_well_formed() {
        for chime in [Chime::Save, Chime::Restore] {
            let wav = wav_for(chime);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(&wav[36..40], b"data");
            let declared = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(declared, wav.len() - 44);
            assert!(wav.len() > 44 + 4_000);
        }
        assert_ne!(wav_for(Chime::Save), wav_for(Chime::Restore));
    }

    #[test]
    fn default_vault_path_is_the_legacy_tauri_vault_subdir() {
        let (vault, saves) = default_paths();
        assert_eq!(
            vault.file_name().and_then(|n| n.to_str()),
            Some("vault"),
            "new default must open legacy %LOCALAPPDATA%\\GraceVault\\vault"
        );
        assert_eq!(
            vault
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("GraceVault")
        );
        assert_eq!(
            saves.file_name().and_then(|n| n.to_str()),
            Some("EldenRing")
        );
    }

    #[test]
    fn theme_choice_resolves_system_and_explicit() {
        use crate::theme::ThemeChoice;
        assert!(ThemeChoice::System.resolve(true));
        assert!(!ThemeChoice::System.resolve(false));
        assert!(ThemeChoice::Dark.resolve(false));
        assert!(!ThemeChoice::Light.resolve(true));
        assert_eq!(ThemeChoice::from_ui(Some("dark")), ThemeChoice::Dark);
        assert_eq!(ThemeChoice::from_ui(None), ThemeChoice::System);
        assert_eq!(ThemeChoice::Dark.next(), ThemeChoice::System);
    }

    #[test]
    fn panic_hook_suppression_guard_restores_state() {
        assert!(!is_panic_hook_suppressed());
        #[cfg(windows)]
        {
            let _g1 = SuppressPanicHookGuard::enter();
            assert!(is_panic_hook_suppressed());
            {
                let _g2 = SuppressPanicHookGuard::enter();
                assert!(is_panic_hook_suppressed());
            }
            assert!(is_panic_hook_suppressed());
        }
        assert!(!is_panic_hook_suppressed());
    }

    #[test]
    fn test_hook_env_returns_none_for_unset_var() {
        assert_eq!(test_hook_env("GV_NONEXISTENT_HOOK_TEST_KEY_99999"), None);
        assert!(!test_hook_enabled("GV_NONEXISTENT_HOOK_TEST_KEY_99999"));
    }

    // -- B3 thumbnail helpers (pure; no real game window required) ----------

    fn synthetic_bgra(w: u32, h: u32) -> Vec<u8> {
        // A non-uniform gradient with a few distinct bands so the
        // uniform-capture heuristic and JPEG encoder both see real detail.
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = (x * 255 / w.max(1)) as u8;
                let g = (y * 255 / h.max(1)) as u8;
                let b = if (x / 16 + y / 16) % 2 == 0 { 0x20 } else { 0xC0 };
                buf.extend_from_slice(&[b, g, r, 0]);
            }
        }
        buf
    }

    #[test]
    fn game_process_check_accepts_only_eldenring_exe() {
        assert!(process_path_is_game(r"C:\Games\ELDEN RING\Game\eldenring.exe"));
        assert!(process_path_is_game("eldenring.exe"));
        assert!(process_path_is_game(r"D:/SteamLibrary/ELDENRING.EXE"));
        assert!(!process_path_is_game(r"C:\Games\eldenring.exe.bak"));
        assert!(!process_path_is_game(r"C:\Games\not-eldenring.exe"));
        assert!(!process_path_is_game(r"C:\Games\eldenring_launcher.exe"));
        assert!(!process_path_is_game(""));
    }

    #[test]
    fn thumbnail_is_exactly_960x540_jpeg() {
        for (w, h) in [(1920u32, 1080u32), (2560, 1600), (1280, 1024), (1600, 900)] {
            let frame = synthetic_bgra(w, h);
            let jpeg = encode_thumbnail(&frame, w, h).expect("synthetic frame encodes");
            assert!(jpeg.len() > 2_000, "jpeg suspiciously small: {}", jpeg.len());
            assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "JPEG SOI");
            assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9], "JPEG EOI");
            let img = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
                .expect("decodes as JPEG");
            assert_eq!((img.width(), img.height()), (THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT));
            // 16:9 crops the centre; the image must not be a blank fill.
            let rgb = img.to_rgb8();
            let first = rgb.get_pixel(0, 0);
            let mid = rgb.get_pixel(480, 270);
            assert_ne!(first, mid, "gradient survives the crop/resize");
            assert!(jpeg.len() < 400_000, "thumbnail stays thumbnail-sized");
        }
    }

    #[test]
    fn blank_or_malformed_frames_are_rejected() {
        // Flat frames are what a failed PrintWindow typically returns.
        assert!(is_uniform_bgra(&[]));
        assert!(is_uniform_bgra(&vec![0u8; 64 * 4]));
        assert!(is_uniform_bgra(&vec![255u8; 64 * 4]));
        let mut one_diff = vec![0u8; 64 * 4];
        one_diff[4 * 7 + 1] = 1; // green of pixel 7
        assert!(!is_uniform_bgra(&one_diff));
        // Alpha-only differences still count as flat (capture alpha is junk).
        let mut alpha_diff = vec![0u8; 64 * 4];
        alpha_diff[4 * 7 + 3] = 255;
        assert!(is_uniform_bgra(&alpha_diff));
        // Wrong buffer length / too-small source: None, never a panic.
        assert!(encode_thumbnail(&[0u8; 10], 1920, 1080).is_none());
        assert!(encode_thumbnail(&synthetic_bgra(8, 8), 8, 8).is_none());
        assert!(encode_thumbnail(&[], 0, 0).is_none());
    }

    #[test]
    fn capture_without_a_foreground_game_window_returns_none_quietly() {
        // In an isolated test process the foreground window is not normally
        // this test exe (and even if it were, the process name is not
        // eldenring.exe), so the production entry point must fail closed.
        // (If a developer happens to run tests with a foreground eldenring.exe
        // this may capture it; it still only returns bytes and writes nothing.)
        let result = capture_game_thumbnail();
        if let Some(bytes) = result {
            assert_eq!(&bytes[0..2], &[0xFF, 0xD8]);
        }
    }

    /// Sandbox/manual evidence only (ignored by default). Run this while the
    /// fake `eldenring.exe` sandbox window from `migration/spike/b3-hud/` is
    /// foreground. It calls the production entry point unchanged, checks the
    /// JPEG, and optionally writes it to `GV_THUMB_TEST_OUT` for inspection.
    #[test]
    #[ignore = "requires a foreground sandbox window whose process image is named eldenring.exe"]
    fn manual_capture_of_foreground_sandbox_game_window() {
        let bytes = capture_game_thumbnail()
            .expect("foreground sandbox eldenring.exe window should yield a thumbnail");
        assert_eq!(&bytes[0..2], &[0xFF, 0xD8]);
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
            .expect("valid JPEG");
        assert_eq!((img.width(), img.height()), (THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT));
        if let Ok(path) = std::env::var("GV_THUMB_TEST_OUT") {
            if !path.trim().is_empty() {
                std::fs::write(&path, &bytes).expect("write sandbox thumbnail evidence");
            }
        }
    }

    /// Sandbox evidence only (ignored by default): run while the foreground
    /// window is NOT the game (e.g. after killing the fake game) and check that
    /// the production entry point fails closed with `None` instead of capturing
    /// whatever happens to be in front (launcher, our own app, explorer…).
    #[test]
    #[ignore = "requires a foreground window whose process image is NOT eldenring.exe"]
    fn manual_capture_rejects_non_game_foreground() {
        assert!(
            capture_game_thumbnail().is_none(),
            "a non-game foreground window must never be captured"
        );
    }

    /// Tiny top-level-window lookup for the sandbox hwnd tests (no extra crate).
    #[cfg(windows)]
    mod win_enum {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW,
        };

        struct Ctx<'a> {
            title_needle: Option<&'a str>,
            class_eq: Option<&'a str>,
            found: isize,
        }

        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let ctx = unsafe { &mut *(lparam as *mut Ctx<'_>) };
            let mut title = [0u16; 256];
            let tl = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
            let tl = (tl.max(0) as usize).min(title.len());
            let title_s = String::from_utf16_lossy(&title[..tl]);
            let mut cls = [0u16; 128];
            let cl = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
            let cl = (cl.max(0) as usize).min(cls.len());
            let class_s = String::from_utf16_lossy(&cls[..cl]);
            let title_ok = ctx
                .title_needle
                .map(|n| title_s.contains(n))
                .unwrap_or(true);
            let class_ok = ctx.class_eq.map(|c| class_s == c).unwrap_or(true);
            if title_ok && class_ok {
                ctx.found = hwnd as isize;
                return 0;
            }
            1
        }

        pub fn find(title_needle: Option<&str>, class_eq: Option<&str>) -> Option<isize> {
            let mut ctx = Ctx {
                title_needle,
                class_eq,
                found: 0,
            };
            unsafe {
                EnumWindows(Some(cb), &mut ctx as *mut Ctx<'_> as LPARAM);
            }
            if ctx.found != 0 {
                Some(ctx.found)
            } else {
                None
            }
        }
    }

    /// Sandbox evidence only (ignored): runs the **production** validation +
    /// GDI capture + resize + JPEG pipeline on the fake `eldenring.exe`
    /// window from `migration/spike/b3-hud/fake-game` (copied to
    /// out/bin/eldenring.exe), located by title instead of by
    /// `GetForegroundWindow` — used when the desktop is locked and there is
    /// no foreground window. Process-name validation is still enforced.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires the sandbox fake game window (out/bin/eldenring.exe) to be running"]
    fn manual_capture_sandbox_game_window_by_hwnd() {
        let hwnd = win_enum::find(Some("B3 sandbox fake"), None)
            .expect("sandbox fake game window not found (launch out/bin/eldenring.exe first)");
        let bytes = capture_game_hwnd_for_test(hwnd)
            .expect("fake eldenring.exe window should be captured by the production pipeline");
        assert_eq!(&bytes[0..2], &[0xFF, 0xD8], "JPEG SOI");
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
            .expect("valid JPEG");
        assert_eq!((img.width(), img.height()), (THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT));
        let rgb = img.to_rgb8();
        let first = rgb.get_pixel(0, 0);
        let mid = rgb.get_pixel(480, 270);
        assert_ne!(first, mid, "captured fake-game scene is not blank");
        if let Ok(path) = std::env::var("GV_THUMB_TEST_OUT") {
            if !path.trim().is_empty() {
                std::fs::write(&path, &bytes).expect("write sandbox thumbnail evidence");
            }
        }
    }

    /// Sandbox negative (ignored): the same pipeline must reject a top-level
    /// window whose process image is not `eldenring.exe` (taskbar/explorer).
    #[cfg(windows)]
    #[test]
    #[ignore = "requires a non-game top-level shell window (e.g. Shell_TrayWnd)"]
    fn manual_capture_rejects_non_game_hwnd() {
        let hwnd = win_enum::find(None, Some("Shell_TrayWnd"))
            .or_else(|| win_enum::find(Some("Program Manager"), None))
            .expect("no non-game shell window found");
        assert!(
            capture_game_hwnd_for_test(hwnd).is_none(),
            "a non-game window must never be captured"
        );
    }
}

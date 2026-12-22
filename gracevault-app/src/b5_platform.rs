//! Batch 5 Windows platform helpers.
//!
//! * native folder picker for exports (`SHBrowseForFolderW`, new-style dialog
//!   with an owner window and an initial-selection callback);
//! * native file picker for the game launcher (`GetOpenFileNameW`);
//! * Steam auto-detection (delegated to `gracevault_core::elden`);
//! * launching the game through `ShellExecuteW` without waiting for it;
//! * opening a folder, or revealing a file, in Windows Explorer.
//!
//! Every function is synchronous; call the pickers on the UI thread. Unit
//! tests only exercise pure helpers and paths that fail before any Win32
//! dialog/process is touched — `cargo test` never shows a real dialog and
//! never starts a program.

use std::path::{Path, PathBuf};

/// Folder appended to the user's desktop (or Downloads/home fallback) for
/// exported snapshots.
pub const EXPORT_DIR_NAME: &str = "GraceVault-Exports";

/// Default export destination: `Desktop\GraceVault-Exports`, falling back to
/// Downloads, then the home directory, then the current directory.
pub fn default_export_dir() -> PathBuf {
    dirs::desktop_dir()
        .or_else(dirs::download_dir)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(EXPORT_DIR_NAME)
}

/// Trim whitespace and surrounding double quotes from a path typed/pasted
/// into the settings field (kept compatible with the legacy Tauri launcher).
fn normalize_launch_path(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

/// Nearest existing ancestor directory of `path` (including `path` itself).
fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|candidate| !candidate.as_os_str().is_empty() && candidate.is_dir())
        .map(Path::to_path_buf)
}

/// Initial folder for the game-file picker: the parent of the currently
/// configured launcher, when that parent directory still exists.
fn game_picker_initial_dir(current: &str) -> Option<PathBuf> {
    let normalized = normalize_launch_path(current);
    if normalized.is_empty() {
        return None;
    }
    let parent = Path::new(&normalized).parent()?;
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return None;
    }
    Some(parent.to_path_buf())
}

/// Build the single raw argument Explorer expects in order to select `path`:
/// `/select,"<path>"`. The switch and the quoted path are passed as one raw
/// argument because Explorer parses `/select,` itself rather than following
/// the standard `CommandLineToArgvW` rules.
fn explorer_select_arg(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    // Strip trailing separators so they cannot escape the closing quote, but
    // keep a drive root such as `C:\` intact.
    let trimmed_len = text.trim_end_matches(|c| c == '\\' || c == '/').len();
    if trimmed_len > 0 && !text[..trimmed_len].ends_with(':') {
        text.truncate(trimmed_len);
    }
    format!("/select,\"{text}\"")
}

/// Human-readable error for a `ShellExecuteW` return value `<= 32`. Keeps the
/// literal `启动游戏失败（系统错误码 N）` prefix and appends a short
/// explanation for the documented error codes.
fn shell_execute_error(code: isize) -> String {
    let detail = match code {
        0 => "内存或系统资源不足",
        2 => "找不到指定的文件",
        3 => "找不到指定的路径",
        5 => "访问被拒绝，请检查文件权限",
        8 => "内存不足",
        11 => "可执行文件格式无效",
        26 => "共享冲突",
        27 => "文件名不完整",
        29 => "文件关联不完整",
        30 => "文件关联已损坏",
        31 => "没有关联的应用程序",
        32 => "找不到所需的 DLL",
        _ => "",
    };
    if detail.is_empty() {
        format!("启动游戏失败（系统错误码 {code}）")
    } else {
        format!("启动游戏失败（系统错误码 {code}）：{detail}")
    }
}

#[cfg(windows)]
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Let the user choose an export folder through the native Windows folder
/// picker (`SHBrowseForFolderW`, new-style dialog owned by `parent_hwnd`).
///
/// `initial` is preselected when it (or one of its ancestors) exists; the
/// dialog is modal and returns `Ok(None)` when the user cancels/closes it.
pub fn pick_export_dir(parent_hwnd: isize, initial: &Path) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        pick_export_dir_windows(parent_hwnd, initial)
    }
    #[cfg(not(windows))]
    {
        let _ = (parent_hwnd, initial);
        Err("仅支持 Windows 平台".to_string())
    }
}

#[cfg(windows)]
fn pick_export_dir_windows(parent_hwnd: isize, initial: &Path) -> Result<Option<PathBuf>, String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        BFFM_INITIALIZED, BFFM_SETSELECTIONW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
        ILFree, SHBrowseForFolderW, SHGetPathFromIDListW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    // `BFFM_INITIALIZED` callback: preselect the initial folder (a wide string
    // passed through `lParam`/`lpdata`) for the new-style dialog.
    unsafe extern "system" fn select_initial_folder(
        hwnd: HWND,
        message: u32,
        _lparam: LPARAM,
        lpdata: LPARAM,
    ) -> i32 {
        if message == BFFM_INITIALIZED && lpdata != 0 {
            // SAFETY: `lpdata` points at a NUL-terminated UTF-16 buffer owned
            // by `pick_export_dir_windows`, which stays alive for the whole
            // modal SHBrowseForFolderW call. BFFM_SETSELECTIONW with
            // wParam = TRUE interprets lParam as a string pointer.
            unsafe {
                SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, lpdata);
            }
        }
        0
    }

    // The new-style folder dialog (BIF_NEWDIALOGSTYLE) requires COM to be
    // initialised on the calling thread as an STA. Balance CoUninitialize only
    // when this call actually initialised COM (S_OK / S_FALSE); tolerate
    // RPC_E_CHANGED_MODE when the thread already uses another apartment model.
    let hr = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let com_initialized = hr >= 0;

    // If the requested folder does not exist yet, start at its nearest existing
    // ancestor (e.g. Desktop) instead of ignoring the hint.
    let initial_dir = nearest_existing_dir(initial)
        .or_else(|| default_export_dir().parent().and_then(nearest_existing_dir));
    let initial_wide = initial_dir.map(|dir| wide(dir.as_os_str()));
    let title = wide_str("选择导出目录");

    let mut display_name = [0u16; 260];
    let browse = BROWSEINFOW {
        hwndOwner: parent_hwnd as HWND,
        pidlRoot: std::ptr::null_mut(),
        pszDisplayName: display_name.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        // BIF_NEWDIALOGSTYLE is the modern resizable dialog with an edit box
        // and a "New folder" button (it already implies the USENEWUI look;
        // BIF_EDITBOX is documented as not supported together with it).
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        lpfn: Some(select_initial_folder),
        lParam: initial_wide.as_ref().map_or(0, |w| w.as_ptr() as LPARAM),
        iImage: 0,
    };

    // SAFETY: `browse`, `title` and every buffer it points to stay alive and
    // unmoved for the duration of this modal call. The callback only sends a
    // message with the `initial_wide` pointer held in `lParam`.
    let pidl = unsafe { SHBrowseForFolderW(&browse) };
    if pidl.is_null() {
        // User cancelled/closed the dialog (or it could not be shown).
        if com_initialized {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        return Ok(None);
    }

    let mut path_buf = [0u16; 260];
    // SAFETY: `pidl` is a valid PIDL returned by SHBrowseForFolderW and
    // `path_buf` is a writable MAX_PATH-sized UTF-16 buffer.
    let ok = unsafe { SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr()) };
    let last_error = std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(0);
    // SAFETY: `pidl` was allocated by the shell for this call and is freed
    // exactly once; it is not used afterwards.
    unsafe { ILFree(pidl) };
    if com_initialized {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }

    if ok == 0 {
        return Err(format!(
            "无法读取所选导出目录的路径（系统错误码 {last_error}）"
        ));
    }
    let len = path_buf
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(path_buf.len());
    if len == 0 {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(String::from_utf16_lossy(
        &path_buf[..len],
    ))))
}

/// Let the user choose a game launcher (`*.exe;*.bat;*.lnk`) through the
/// native Windows open-file dialog owned by `parent_hwnd`.
///
/// The dialog starts in the parent folder of `current` (when it exists),
/// otherwise next to the Steam-detected game. Returns `Ok(None)` on cancel.
pub fn pick_game_file(parent_hwnd: isize, current: &str) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        pick_game_file_windows(parent_hwnd, current)
    }
    #[cfg(not(windows))]
    {
        let _ = (parent_hwnd, current);
        Err("仅支持 Windows 平台".to_string())
    }
}

#[cfg(windows)]
fn pick_game_file_windows(parent_hwnd: isize, current: &str) -> Result<Option<String>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_NODEREFERENCELINKS, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    // Modern Windows hosts the Common Item Dialog inside `GetOpenFileNameW`,
    // which expects STA COM on the calling thread (especially when invoked off
    // the GPUI main thread to avoid nested-message-loop re-entrancy).
    let hr = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let com_initialized = hr >= 0;

    let mut file_buf = vec![0u16; 1024];
    // Double-NUL-terminated filter pairs: label\0pattern\0...\0\0
    let filter: Vec<u16> =
        "启动文件 (*.exe;*.bat;*.lnk)\0*.exe;*.bat;*.lnk\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title = wide_str("选择法环或 Mod 启动文件");

    // Prefer the parent of the current launcher; if that is missing, fall back
    // to the parent of the Steam-detected game (as the legacy Tauri command
    // did). The executable itself need not exist yet.
    let initial_dir = game_picker_initial_dir(current).or_else(|| {
        detect_game_path()
            .map(PathBuf::from)
            .and_then(|detected| detected.parent().map(Path::to_path_buf))
            .filter(|dir| dir.is_dir())
    });
    let initial_dir_wide = initial_dir.map(|dir| wide(dir.as_os_str()));

    // SAFETY: OPENFILENAMEW is a plain C struct of pointers/integers for which
    // all-zero is the documented "unset" state; every pointer filled below
    // points at a buffer that lives until GetOpenFileNameW returns.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = parent_hwnd as HWND;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    if let Some(dir) = initial_dir_wide.as_ref() {
        ofn.lpstrInitialDir = dir.as_ptr();
    }
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_NODEREFERENCELINKS;

    // SAFETY: `ofn` points at live, correctly sized buffers for the duration
    // of the modal call; GetOpenFileNameW writes at most `nMaxFile` UTF-16
    // units into `file_buf`.
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    let comm_err = if ok == 0 {
        // SAFETY: no pointers involved; must be called right after the failure.
        unsafe { CommDlgExtendedError() }
    } else {
        0
    };
    if com_initialized {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    if ok == 0 {
        // CommDlgExtendedError returns 0 when the user simply cancelled.
        if comm_err == 0 {
            return Ok(None);
        }
        return Err(format!("选择启动文件失败（对话框错误码 0x{comm_err:08X}）"));
    }

    let end = file_buf
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(file_buf.len());
    let selected = OsString::from_wide(&file_buf[..end])
        .to_string_lossy()
        .into_owned();
    if selected.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

/// Spawn a dedicated STA OS thread for a blocking Win32 file/folder picker so
/// COM apartment init (`COINIT_APARTMENTTHREADED`) never collides with an
/// executor worker thread and GPUI's foreground entity is never borrowed while
/// the modal dialog pumps Win32 messages.
pub fn run_picker_on_sta_thread<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let handle = std::thread::Builder::new()
        .name("gv-win32-picker".into())
        .spawn(f)
        .map_err(|e| format!("无法启动系统选择框线程：{e}"))?;
    match handle.join() {
        Ok(res) => res,
        Err(_) => Err("系统选择框线程意外中断".to_string()),
    }
}

/// Auto-detect the Steam installation of ELDEN RING (read-only registry/VDF
/// lookup in `gracevault_core::elden::detect_steam_elden_ring_path`).
pub fn detect_game_path() -> Option<String> {
    gracevault_core::elden::detect_steam_elden_ring_path()
        .map(|path| path.to_string_lossy().into_owned())
}

/// Launch the game/launcher at `path` through `ShellExecuteW("open")`, using
/// the file's own folder as the working directory. Does not wait for or track
/// the launched process.
///
/// A missing/non-file target is rejected before any Win32 call. A
/// `ShellExecuteW` result `<= 32` is reported as a Chinese error containing
/// the system error code.
pub fn launch_game(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("启动文件不存在：路径为空".to_string());
    }
    let raw = Path::new(path);
    if !raw.is_file() {
        return Err(format!("启动文件不存在：{path}"));
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // ShellExecuteW gets the file's own folder as its working directory.
        // Resolve a relative `path` first so the file is still found after the
        // child working directory changes to its parent.
        let file_path = std::path::absolute(raw).unwrap_or_else(|_| raw.to_path_buf());
        let operation = wide_str("open");
        let file = wide(file_path.as_os_str());
        let working_dir = file_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| wide(dir.as_os_str()));

        // SAFETY: all pointers are valid NUL-terminated UTF-16 buffers that
        // outlive the call; the optional working-dir pointer is null when
        // absent. ShellExecuteW neither waits for nor tracks the process.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                working_dir
                    .as_ref()
                    .map_or(std::ptr::null(), |dir| dir.as_ptr()),
                SW_SHOWNORMAL,
            )
        };
        let code = result as isize;
        if code <= 32 {
            return Err(shell_execute_error(code));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows 平台".to_string())
    }
}

/// Start `command` without inheriting our stdio handles and without waiting
/// for it; the returned `Child` is dropped immediately by the caller.
#[cfg(windows)]
fn spawn_detached(command: &mut std::process::Command) -> std::io::Result<()> {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_child| ())
}

/// Open the existing directory `path` in Windows Explorer. Missing paths (or
/// non-directories) are rejected before Explorer is started.
pub fn open_folder(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("文件夹不存在：{}", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("不是文件夹：{}", path.display()));
    }
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("explorer.exe");
        command.arg(path.as_os_str());
        spawn_detached(&mut command).map_err(|e| format!("打开文件夹失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows 平台".to_string())
    }
}

/// Reveal an existing file (or folder) in Windows Explorer with the item
/// selected, via `explorer.exe /select,"<path>"`. Missing paths are rejected
/// before Explorer is started.
pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("文件或文件夹不存在：{}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // `/select,"<path>"` is passed as one raw argument: Explorer parses
        // this switch itself, so std's default quoting of separate arguments
        // would wrap the switch in the wrong place. Windows paths cannot
        // contain a double quote, and `explorer_select_arg` strips trailing
        // separators so they cannot escape the closing quote.
        let mut command = std::process::Command::new("explorer.exe");
        // `raw_arg` takes `&mut self` and returns `&mut Command`; the returned
        // borrow is intentionally discarded after mutating `command` in place.
        command.raw_arg(explorer_select_arg(path));
        spawn_detached(&mut command).map_err(|e| format!("在资源管理器中显示失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows 平台".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::Component;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(tag: &str) -> PathBuf {
        // Follow the other gracevault-app tests: keep throw-away sandboxes
        // under `<crate>/target/test-tmp` (never the OS temp dir) and remove
        // them at the end of each test.
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp");
        std::fs::create_dir_all(&base).expect("create target/test-tmp");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        base.join(format!(
            "b5-platform-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn default_export_dir_ends_with_gracevault_exports() {
        let dir = default_export_dir();
        assert_eq!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("GraceVault-Exports")
        );
        assert_eq!(
            dir.components().next_back(),
            Some(Component::Normal(OsStr::new("GraceVault-Exports")))
        );
        // Either an absolute desktop/downloads/home folder or the "." fallback.
        assert!(dir.is_absolute() || dir == Path::new(".").join(EXPORT_DIR_NAME));
    }

    #[test]
    fn launch_path_normalization_trims_quotes_and_whitespace() {
        assert_eq!(
            normalize_launch_path("  \"C:\\Games\\ELDEN RING\\Game\\eldenring.exe\"  "),
            r"C:\Games\ELDEN RING\Game\eldenring.exe"
        );
        assert_eq!(
            normalize_launch_path("C:\\Games\\start_protected_game.exe"),
            r"C:\Games\start_protected_game.exe"
        );
        assert_eq!(normalize_launch_path("   "), "");
        assert_eq!(normalize_launch_path("\"\""), "");
        assert_eq!(normalize_launch_path("\"  game.exe  \""), "game.exe");
    }

    #[test]
    fn game_picker_initial_dir_uses_existing_parent_of_current() {
        let dir = unique_temp_path("picker-dir");
        std::fs::create_dir_all(&dir).unwrap();
        // The launcher itself need not exist yet; only its parent matters.
        let current = dir.join("start_protected_game.exe");
        let current_text = current.to_string_lossy().into_owned();
        assert_eq!(
            game_picker_initial_dir(&current_text).as_deref(),
            Some(dir.as_path())
        );
        // Legacy quirk: quotes pasted into the settings field are tolerated.
        assert_eq!(
            game_picker_initial_dir(&format!("\"{current_text}\"")).as_deref(),
            Some(dir.as_path())
        );
        assert_eq!(game_picker_initial_dir(""), None);
        assert_eq!(game_picker_initial_dir("   "), None);
        assert_eq!(game_picker_initial_dir("\"  \""), None);
        // A bare file name has no folder hint; a missing folder is ignored.
        assert_eq!(game_picker_initial_dir("game.exe"), None);
        let missing = unique_temp_path("missing-parent").join("game.exe");
        assert_eq!(
            game_picker_initial_dir(&missing.to_string_lossy()),
            None
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn nearest_existing_dir_walks_up_to_an_existing_ancestor() {
        let root = unique_temp_path("nearest");
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(nearest_existing_dir(&nested), Some(nested.clone()));
        let missing = nested.join("c").join("d");
        assert_eq!(nearest_existing_dir(&missing), Some(nested.clone()));
        // Once the deepest folder disappears, the walk stops at the next
        // ancestor that still exists.
        std::fs::remove_dir_all(&nested).unwrap();
        assert_eq!(nearest_existing_dir(&missing), Some(root.join("a")));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn explorer_select_arg_quotes_the_path_and_keeps_switch_attached() {
        assert_eq!(
            explorer_select_arg(Path::new(r"C:\Games\ELDEN RING\save.sl2")),
            r#"/select,"C:\Games\ELDEN RING\save.sl2""#
        );
        assert_eq!(
            explorer_select_arg(Path::new(r"C:\Games\ELDEN RING\")),
            r#"/select,"C:\Games\ELDEN RING""#
        );
        // A drive root keeps its separator; it is not reduced to "C:".
        assert_eq!(
            explorer_select_arg(Path::new(r"C:\")),
            r#"/select,"C:\""#
        );
        assert_eq!(
            explorer_select_arg(Path::new(r"D:\vault\export\a b.sl2")),
            r#"/select,"D:\vault\export\a b.sl2""#
        );
    }

    #[test]
    fn shell_execute_error_messages_contain_the_system_error_code() {
        let msg = shell_execute_error(5);
        assert!(msg.starts_with("启动游戏失败（系统错误码 5）"), "{msg}");
        assert!(msg.contains("访问被拒绝"), "{msg}");
        let msg = shell_execute_error(2);
        assert!(msg.starts_with("启动游戏失败（系统错误码 2）"), "{msg}");
        assert!(msg.contains("找不到指定的文件"), "{msg}");
        assert_eq!(shell_execute_error(99), "启动游戏失败（系统错误码 99）");
        assert_eq!(shell_execute_error(0), "启动游戏失败（系统错误码 0）：内存或系统资源不足");
    }

    #[test]
    fn launch_game_rejects_missing_file_without_starting_anything() {
        let missing = unique_temp_path("missing-game").with_extension("exe");
        assert!(!missing.exists(), "test target must not exist");
        let err = launch_game(&missing.to_string_lossy())
            .expect_err("missing launch target must be rejected before ShellExecuteW");
        assert!(err.contains("启动文件不存在"), "{err}");
        assert!(err.contains("missing-game"), "{err}");
        let err = launch_game("").expect_err("empty launch target must be rejected");
        assert!(err.contains("启动文件不存在"), "{err}");
        // A directory is not a launchable file either.
        let err = launch_game(env!("CARGO_MANIFEST_DIR"))
            .expect_err("a directory must not be launched");
        assert!(err.contains("启动文件不存在"), "{err}");
    }

    #[test]
    fn reveal_in_explorer_rejects_missing_paths_without_starting_explorer() {
        let missing = unique_temp_path("missing-reveal").with_extension("sl2");
        assert!(!missing.exists(), "test target must not exist");
        let err = reveal_in_explorer(&missing).expect_err("missing reveal target must be rejected");
        assert!(err.contains("不存在"), "{err}");
        assert!(err.contains(missing.to_string_lossy().as_ref()), "{err}");
    }

    #[test]
    fn open_folder_rejects_missing_directory_without_starting_explorer() {
        let missing = unique_temp_path("missing-dir");
        assert!(!missing.exists(), "test target must not exist");
        let err = open_folder(&missing).expect_err("missing folder must be rejected");
        assert!(err.contains("文件夹不存在"), "{err}");
        // A regular file exists but is not a directory.
        let file = unique_temp_path("not-a-dir.txt");
        std::fs::write(&file, b"x").unwrap();
        let err = open_folder(&file).expect_err("a file is not an openable folder");
        assert!(err.contains("不是文件夹"), "{err}");
        std::fs::remove_file(&file).ok();
    }
}

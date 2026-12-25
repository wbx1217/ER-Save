//! Batch 5/7 Windows platform helpers.
//!
//! * native folder picker for exports (modern Vista+/Win11 COM
//!   `IFileOpenDialog` in folder-picking mode with automatic fallback to
//!   `SHBrowseForFolderW` if COM dialog initialization fails);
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
pub const EXPORT_DIR_NAME: &str = "ER-Save-Exports";

/// Default export destination: `Desktop\ER-Save-Exports`, falling back to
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

/// Resolve the initial directory for the export folder picker: use `initial`
/// (or its nearest existing ancestor, falling back to the default export
/// directory's parent), and normalize to an absolute path so COM's
/// `SHCreateItemFromParsingName` always receives a full filesystem path.
fn export_picker_initial_dir(initial: &Path) -> Option<PathBuf> {
    let dir = nearest_existing_dir(initial)
        .or_else(|| default_export_dir().parent().and_then(nearest_existing_dir))?;
    Some(std::path::absolute(&dir).unwrap_or(dir))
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

fn explorer_exe_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("explorer.exe")
}

fn normalize_windows_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(abs.to_string_lossy().replace('/', "\\"))
}

/// Build the single raw argument Explorer expects in order to select `path`:
/// `/select,"<path>"`. The switch and the quoted path are passed as one raw
/// argument because Explorer parses `/select,` itself rather than following
/// the standard `CommandLineToArgvW` rules.
fn explorer_select_arg(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('/', "\\");
    // Strip trailing separators so they cannot escape the closing quote, but
    // keep a drive root such as `C:\` intact.
    let trimmed_len = text.trim_end_matches('\\').len();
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

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)` (`0x800704C7`), returned by
/// `IModalWindow::Show` when the user cancels or closes the dialog.
const HRESULT_ERROR_CANCELLED: i32 = 0x8007_04C7_u32 as i32;

/// Classification of the `HRESULT` returned by `IModalWindow::Show`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogShowResult {
    Confirmed,
    Cancelled,
    Error(i32),
}

/// Classify the `HRESULT` returned by `IFileOpenDialog::Show`.
fn classify_dialog_show_hresult(hr: i32) -> DialogShowResult {
    if hr >= 0 {
        DialogShowResult::Confirmed
    } else if hr == HRESULT_ERROR_CANCELLED {
        DialogShowResult::Cancelled
    } else {
        DialogShowResult::Error(hr)
    }
}

/// Outcome of attempting the modern COM `IFileOpenDialog` folder picker.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ModernPickerOutcome {
    /// User picked a folder.
    Picked(PathBuf),
    /// User explicitly cancelled or closed the dialog (`ERROR_CANCELLED`).
    Cancelled,
    /// `CoCreateInstance` or pre-Show dialog setup failed; safe to fall back
    /// to the legacy `SHBrowseForFolderW` dialog.
    FallbackToLegacy(i32),
    /// Dialog `Show` or post-Show result extraction failed.
    Failed(String),
}

/// Resolve a modern picker attempt, invoking `fallback` ONLY when the modern
/// dialog failed to initialize before showing (`FallbackToLegacy`).
fn resolve_modern_picker_outcome<F>(
    outcome: ModernPickerOutcome,
    fallback: F,
) -> Result<Option<PathBuf>, String>
where
    F: FnOnce() -> Result<Option<PathBuf>, String>,
{
    match outcome {
        ModernPickerOutcome::Picked(path) => Ok(Some(path)),
        ModernPickerOutcome::Cancelled => Ok(None),
        ModernPickerOutcome::FallbackToLegacy(_hr) => fallback(),
        ModernPickerOutcome::Failed(err) => Err(err),
    }
}

/// Let the user choose an export folder through the native Windows folder
/// picker (modern COM `IFileOpenDialog` owned by `parent_hwnd`, falling back
/// automatically to `SHBrowseForFolderW` only when modern dialog creation or
/// pre-Show initialization fails).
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

/// Minimal COM vtable interop and RAII ownership guards for the Windows
/// Vista+/Win11 Common Item Dialog (`IFileOpenDialog` + `IShellItem`).
///
/// Every vtable slot index is verified against the Windows SDK
/// `ShObjIdl_core.h` C interface definitions (`IFileOpenDialogVtbl`: 29 slots,
/// `IShellItemVtbl`: 8 slots).
#[cfg(windows)]
mod modern_dialog {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::ptr::NonNull;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{FILEOPENDIALOGOPTIONS, FileOpenDialog, SIGDN};
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    /// `CLSID_FileOpenDialog = {DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7}`.
    pub(super) const CLSID_FILE_OPEN_DIALOG: GUID = FileOpenDialog;

    /// `IID_IFileOpenDialog = {D57C7288-D4AD-4768-BE02-9D969532D960}`.
    pub(super) const IID_IFILE_OPEN_DIALOG: GUID =
        GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);

    /// `IID_IShellItem = {43826D1E-E718-42EE-BC55-A1E261C37BFE}`.
    pub(super) const IID_ISHELL_ITEM: GUID =
        GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

    /// C ABI layout of `IShellItem` (`ShObjIdl_core.h`).
    #[repr(C)]
    pub(super) struct IShellItem {
        pub(super) lp_vtbl: *const IShellItemVtbl,
    }

    /// C ABI vtable for `IShellItem` (8 slots: `IUnknown` 0..=2 + `IShellItem` 3..=7).
    #[repr(C)]
    #[allow(dead_code)] // Uncalled slots are required for exact C ABI vtable offsets.
    pub(super) struct IShellItemVtbl {
        // IUnknown (0..=2)
        pub(super) query_interface: *const c_void,
        pub(super) add_ref: *const c_void,
        pub(super) release: unsafe extern "system" fn(this: *mut IShellItem) -> u32,
        // IShellItem (3..=7)
        pub(super) bind_to_handler: *const c_void,
        pub(super) get_parent: *const c_void,
        pub(super) get_display_name: unsafe extern "system" fn(
            this: *mut IShellItem,
            sigdn_name: SIGDN,
            ppsz_name: *mut PWSTR,
        ) -> HRESULT,
        pub(super) get_attributes: *const c_void,
        pub(super) compare: *const c_void,
    }

    /// C ABI layout of `IFileOpenDialog` (`ShObjIdl_core.h`).
    #[repr(C)]
    pub(super) struct IFileOpenDialog {
        pub(super) lp_vtbl: *const IFileOpenDialogVtbl,
    }

    /// C ABI vtable for `IFileOpenDialog` (29 slots: `IUnknown` 0..=2,
    /// `IModalWindow` 3, `IFileDialog` 4..=26, `IFileOpenDialog` 27..=28).
    #[repr(C)]
    #[allow(dead_code)] // Uncalled slots are required for exact C ABI vtable offsets.
    pub(super) struct IFileOpenDialogVtbl {
        // IUnknown (0..=2)
        pub(super) query_interface: *const c_void,
        pub(super) add_ref: *const c_void,
        pub(super) release: unsafe extern "system" fn(this: *mut IFileOpenDialog) -> u32,
        // IModalWindow (3)
        pub(super) show:
            unsafe extern "system" fn(this: *mut IFileOpenDialog, hwnd_owner: HWND) -> HRESULT,
        // IFileDialog (4..=26)
        pub(super) set_file_types: *const c_void,
        pub(super) set_file_type_index: *const c_void,
        pub(super) get_file_type_index: *const c_void,
        pub(super) advise: *const c_void,
        pub(super) unadvise: *const c_void,
        pub(super) set_options: unsafe extern "system" fn(
            this: *mut IFileOpenDialog,
            fos: FILEOPENDIALOGOPTIONS,
        ) -> HRESULT,
        pub(super) get_options: unsafe extern "system" fn(
            this: *mut IFileOpenDialog,
            pfos: *mut FILEOPENDIALOGOPTIONS,
        ) -> HRESULT,
        pub(super) set_default_folder: *const c_void,
        pub(super) set_folder: unsafe extern "system" fn(
            this: *mut IFileOpenDialog,
            psi: *mut IShellItem,
        ) -> HRESULT,
        pub(super) get_folder: *const c_void,
        pub(super) get_current_selection: *const c_void,
        pub(super) set_file_name: *const c_void,
        pub(super) get_file_name: *const c_void,
        pub(super) set_title: unsafe extern "system" fn(
            this: *mut IFileOpenDialog,
            psz_title: PCWSTR,
        ) -> HRESULT,
        pub(super) set_ok_button_label: *const c_void,
        pub(super) set_file_name_label: *const c_void,
        pub(super) get_result: unsafe extern "system" fn(
            this: *mut IFileOpenDialog,
            ppsi: *mut *mut IShellItem,
        ) -> HRESULT,
        pub(super) add_place: *const c_void,
        pub(super) set_default_extension: *const c_void,
        pub(super) close: *const c_void,
        pub(super) set_client_guid: *const c_void,
        pub(super) clear_client_data: *const c_void,
        pub(super) set_filter: *const c_void,
        // IFileOpenDialog (27..=28)
        pub(super) get_results: *const c_void,
        pub(super) get_selected_items: *const c_void,
    }

    pub(super) trait ComInterface {
        /// Invoke `IUnknown::Release` on a valid, non-null COM pointer.
        unsafe fn release(this: *mut Self);
    }

    impl ComInterface for IFileOpenDialog {
        unsafe fn release(this: *mut Self) {
            unsafe {
                ((*(*this).lp_vtbl).release)(this);
            }
        }
    }

    impl ComInterface for IShellItem {
        unsafe fn release(this: *mut Self) {
            unsafe {
                ((*(*this).lp_vtbl).release)(this);
            }
        }
    }

    /// RAII COM interface pointer that guarantees `IUnknown::Release()` on
    /// every exit path.
    pub(super) struct ComPtr<T: ComInterface> {
        ptr: NonNull<T>,
    }

    impl<T: ComInterface> ComPtr<T> {
        /// Take ownership of a raw COM pointer returned by a Win32/COM call.
        /// Returns `None` if `ptr` is null.
        pub(super) unsafe fn from_raw(ptr: *mut T) -> Option<Self> {
            NonNull::new(ptr).map(|ptr| Self { ptr })
        }

        pub(super) fn as_ptr(&self) -> *mut T {
            self.ptr.as_ptr()
        }
    }

    impl<T: ComInterface> Drop for ComPtr<T> {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` is an owned, non-null COM interface pointer.
            unsafe {
                T::release(self.ptr.as_ptr());
            }
        }
    }

    /// RAII guard for STA COM apartment initialization. Declare this BEFORE
    /// any `ComPtr` locals so Rust's LIFO drop order releases all COM objects
    /// before `CoUninitialize()` runs.
    pub(super) struct ComApartmentGuard {
        should_uninit: bool,
    }

    impl ComApartmentGuard {
        pub(super) fn init_sta() -> Self {
            // Balance CoUninitialize only when this call actually initialized
            // COM (`S_OK` / `S_FALSE`); tolerate `RPC_E_CHANGED_MODE` if the
            // thread already uses another apartment model.
            let hr = unsafe {
                CoInitializeEx(
                    std::ptr::null(),
                    (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
                )
            };
            Self {
                should_uninit: hr >= 0,
            }
        }
    }

    impl Drop for ComApartmentGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: balances the successful CoInitializeEx in `init_sta`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// RAII guard for COM-allocated UTF-16 strings (`CoTaskMemAlloc`) returned
    /// by `IShellItem::GetDisplayName`.
    pub(super) struct CoTaskMemWideGuard {
        ptr: *mut u16,
    }

    impl CoTaskMemWideGuard {
        pub(super) fn new(ptr: *mut u16) -> Self {
            Self { ptr }
        }

        pub(super) fn as_ptr(&self) -> *const u16 {
            self.ptr
        }
    }

    impl Drop for CoTaskMemWideGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `ptr` was allocated via COM task allocator and is
                // freed exactly once here.
                unsafe { CoTaskMemFree(self.ptr as *const c_void) };
            }
        }
    }

    /// Decode a NUL-terminated UTF-16 string pointer into a `PathBuf` without
    /// `MAX_PATH` truncation. Returns `None` for null or empty strings.
    pub(super) unsafe fn wide_ptr_to_path(ptr: *const u16) -> Option<PathBuf> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: caller guarantees `ptr` is a valid NUL-terminated UTF-16 string.
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        if len == 0 {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(PathBuf::from(OsString::from_wide(slice)))
    }
}

#[cfg(windows)]
fn pick_export_dir_windows(parent_hwnd: isize, initial: &Path) -> Result<Option<PathBuf>, String> {
    resolve_modern_picker_outcome(
        pick_export_dir_modern_windows(parent_hwnd, initial),
        || pick_export_dir_legacy_windows(parent_hwnd, initial),
    )
}

#[cfg(windows)]
fn pick_export_dir_modern_windows(parent_hwnd: isize, initial: &Path) -> ModernPickerOutcome {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows_sys::Win32::UI::Shell::{
        FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };

    // Declare COM apartment guard first so all `ComPtr`s drop (Release) before
    // `CoUninitialize()` runs on every exit path.
    let _com = modern_dialog::ComApartmentGuard::init_sta();

    let mut raw_dialog: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid CLSID/IID pointers and out-pointer for CoCreateInstance.
    let hr = unsafe {
        CoCreateInstance(
            &modern_dialog::CLSID_FILE_OPEN_DIALOG,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &modern_dialog::IID_IFILE_OPEN_DIALOG,
            &mut raw_dialog,
        )
    };
    if hr < 0 {
        return ModernPickerOutcome::FallbackToLegacy(hr);
    }
    // SAFETY: `CoCreateInstance` succeeded with `IID_IFileOpenDialog`.
    let Some(dialog) =
        (unsafe { modern_dialog::ComPtr::from_raw(raw_dialog as *mut modern_dialog::IFileOpenDialog) })
    else {
        return ModernPickerOutcome::FallbackToLegacy(hr);
    };

    let dialog_ptr = dialog.as_ptr();
    // SAFETY: `dialog_ptr` is a live `IFileOpenDialog` whose vtable is valid
    // for the lifetime of `dialog`.
    let vtbl = unsafe { &*(*dialog_ptr).lp_vtbl };

    let mut options: FILEOPENDIALOGOPTIONS = 0;
    let hr = unsafe { (vtbl.get_options)(dialog_ptr, &mut options) };
    if hr < 0 {
        return ModernPickerOutcome::FallbackToLegacy(hr);
    }

    let folder_options = options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
    let hr = unsafe { (vtbl.set_options)(dialog_ptr, folder_options) };
    if hr < 0 {
        return ModernPickerOutcome::FallbackToLegacy(hr);
    }

    let title = wide_str("选择导出目录");
    let hr = unsafe { (vtbl.set_title)(dialog_ptr, title.as_ptr()) };
    if hr < 0 {
        return ModernPickerOutcome::FallbackToLegacy(hr);
    }

    // Best-effort initial folder preselection: if the hint cannot be resolved
    // into a shell item, still show the modern dialog at its default location.
    if let Some(initial_dir) = export_picker_initial_dir(initial) {
        let dir_wide = wide(initial_dir.as_os_str());
        let mut raw_item: *mut c_void = std::ptr::null_mut();
        // SAFETY: `dir_wide` is NUL-terminated UTF-16; `raw_item` receives an
        // owned `IShellItem` on success.
        let item_hr = unsafe {
            SHCreateItemFromParsingName(
                dir_wide.as_ptr(),
                std::ptr::null_mut(),
                &modern_dialog::IID_ISHELL_ITEM,
                &mut raw_item,
            )
        };
        if item_hr >= 0
            && let Some(item) = unsafe {
                modern_dialog::ComPtr::from_raw(raw_item as *mut modern_dialog::IShellItem)
            }
        {
            // SAFETY: `item` is a valid `IShellItem`; `SetFolder` AddRefs it
            // internally if retained, and `item` is Released at scope exit.
            let _ = unsafe { (vtbl.set_folder)(dialog_ptr, item.as_ptr()) };
        }
    }

    // SAFETY: modal dialog call with valid `dialog_ptr` and owner HWND.
    let show_hr = unsafe { (vtbl.show)(dialog_ptr, parent_hwnd as HWND) };
    match classify_dialog_show_hresult(show_hr) {
        DialogShowResult::Cancelled => return ModernPickerOutcome::Cancelled,
        DialogShowResult::Error(code) => {
            return ModernPickerOutcome::Failed(format!(
                "无法打开导出目录选择器（HRESULT 0x{:08X}）",
                code as u32
            ));
        }
        DialogShowResult::Confirmed => {}
    }

    let mut raw_result: *mut modern_dialog::IShellItem = std::ptr::null_mut();
    // SAFETY: `GetResult` writes an owned `IShellItem*` on success.
    let hr = unsafe { (vtbl.get_result)(dialog_ptr, &mut raw_result) };
    if hr < 0 {
        return ModernPickerOutcome::Failed(format!(
            "无法获取所选导出目录（HRESULT 0x{:08X}）",
            hr as u32
        ));
    }
    let Some(result_item) = (unsafe { modern_dialog::ComPtr::from_raw(raw_result) }) else {
        return ModernPickerOutcome::Cancelled;
    };

    let result_ptr = result_item.as_ptr();
    // SAFETY: `result_ptr` is a live `IShellItem` owned by `result_item`.
    let result_vtbl = unsafe { &*(*result_ptr).lp_vtbl };
    let mut raw_path: *mut u16 = std::ptr::null_mut();
    let hr =
        unsafe { (result_vtbl.get_display_name)(result_ptr, SIGDN_FILESYSPATH, &mut raw_path) };
    if hr < 0 {
        return ModernPickerOutcome::Failed(format!(
            "无法读取所选导出目录的路径（HRESULT 0x{:08X}）",
            hr as u32
        ));
    }
    let path_guard = modern_dialog::CoTaskMemWideGuard::new(raw_path);
    // SAFETY: `GetDisplayName` succeeded and returned a COM-allocated
    // NUL-terminated UTF-16 path string kept alive by `path_guard`.
    match unsafe { modern_dialog::wide_ptr_to_path(path_guard.as_ptr()) } {
        Some(path) => ModernPickerOutcome::Picked(path),
        None => ModernPickerOutcome::Cancelled,
    }
}

#[cfg(windows)]
fn pick_export_dir_legacy_windows(
    parent_hwnd: isize,
    initial: &Path,
) -> Result<Option<PathBuf>, String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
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
            // by `pick_export_dir_legacy_windows`, which stays alive for the
            // whole modal SHBrowseForFolderW call. BFFM_SETSELECTIONW with
            // wParam = TRUE interprets lParam as a string pointer.
            unsafe {
                SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, lpdata);
            }
        }
        0
    }

    // The new-style folder dialog (BIF_NEWDIALOGSTYLE) requires COM to be
    // initialised on the calling thread as an STA.
    let _com = modern_dialog::ComApartmentGuard::init_sta();

    // If the requested folder does not exist yet, start at its nearest existing
    // ancestor (e.g. Desktop) instead of ignoring the hint.
    let initial_dir = export_picker_initial_dir(initial);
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
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_NODEREFERENCELINKS, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    // Modern Windows hosts the Common Item Dialog inside `GetOpenFileNameW`,
    // which expects STA COM on the calling thread (especially when invoked off
    // the GPUI main thread to avoid nested-message-loop re-entrancy).
    let _com = modern_dialog::ComApartmentGuard::init_sta();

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
        // Resolve a relative `path` first so the file is still found after
        // ShellExecuteW sets the child working directory to its parent.
        let file_path = std::path::absolute(raw).unwrap_or_else(|_| raw.to_path_buf());
        // Run ShellExecuteW on a dedicated STA thread so COM-backed targets
        // (such as `.lnk` shortcuts) satisfy Microsoft's apartment requirement
        // without colliding with GPUI's background executor threads.
        run_picker_on_sta_thread(move || {
            use windows_sys::Win32::UI::Shell::ShellExecuteW;
            use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

            let _com = modern_dialog::ComApartmentGuard::init_sta();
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
        })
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
        let normalized = normalize_windows_path(path);
        let mut command = std::process::Command::new(explorer_exe_path());
        command.arg(normalized.as_os_str());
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
        let normalized = normalize_windows_path(path);
        let mut command = std::process::Command::new(explorer_exe_path());
        // `raw_arg` takes `&mut self` and returns `&mut Command`; the returned
        // borrow is intentionally discarded after mutating `command` in place.
        command.raw_arg(explorer_select_arg(&normalized));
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
    fn default_export_dir_ends_with_er_save_exports() {
        let dir = default_export_dir();
        assert_eq!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("ER-Save-Exports")
        );
        assert_eq!(
            dir.components().next_back(),
            Some(Component::Normal(OsStr::new("ER-Save-Exports")))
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
        assert_eq!(
            explorer_select_arg(Path::new("D:/vault/export/a b.sl2")),
            r#"/select,"D:\vault\export\a b.sl2""#
        );
        let exe = explorer_exe_path();
        assert!(exe.is_absolute(), "explorer path must be absolute: {exe:?}");
        assert_eq!(
            exe.file_name().and_then(|s| s.to_str()),
            Some("explorer.exe")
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

    #[test]
    fn classify_dialog_show_hresult_distinguishes_ok_cancel_and_error() {
        // S_OK (0) and S_FALSE (1) are successful HRESULTs.
        assert_eq!(classify_dialog_show_hresult(0), DialogShowResult::Confirmed);
        assert_eq!(classify_dialog_show_hresult(1), DialogShowResult::Confirmed);

        // HRESULT_FROM_WIN32(ERROR_CANCELLED = 1223 = 0x04C7) => 0x800704C7.
        let hr_cancelled = 0x8007_04C7_u32 as i32;
        assert_eq!(
            classify_dialog_show_hresult(hr_cancelled),
            DialogShowResult::Cancelled
        );

        // E_FAIL, REGDB_E_CLASSNOTREG, E_ACCESSDENIED are errors, never cancel.
        for hr in [
            0x8000_4005_u32 as i32,
            0x8004_0154_u32 as i32,
            0x8007_0005_u32 as i32,
        ] {
            assert_eq!(classify_dialog_show_hresult(hr), DialogShowResult::Error(hr));
        }
    }

    #[test]
    fn resolve_modern_picker_outcome_falls_back_only_on_pre_show_init_failure() {
        let mut fallback_calls = 0usize;
        let picked = PathBuf::from(r"D:\Exports\GraceVault");
        let res = resolve_modern_picker_outcome(
            ModernPickerOutcome::Picked(picked.clone()),
            || {
                fallback_calls += 1;
                Ok(None)
            },
        );
        assert_eq!(res, Ok(Some(picked)));
        assert_eq!(fallback_calls, 0, "picked outcome must not invoke fallback");

        // User cancel MUST return Ok(None) and NEVER fall back to SHBrowseForFolderW.
        let res = resolve_modern_picker_outcome(ModernPickerOutcome::Cancelled, || {
            fallback_calls += 1;
            Ok(Some(PathBuf::from(r"C:\ShouldNotRun")))
        });
        assert_eq!(res, Ok(None));
        assert_eq!(fallback_calls, 0, "cancel must never invoke fallback");

        // Post-show or Show runtime failure surfaces error without invoking fallback.
        let res = resolve_modern_picker_outcome(
            ModernPickerOutcome::Failed("boom".to_string()),
            || {
                fallback_calls += 1;
                Ok(None)
            },
        );
        assert_eq!(res, Err("boom".to_string()));
        assert_eq!(fallback_calls, 0, "post-show failure must not invoke fallback");

        // Pre-show init failure (e.g. CoCreateInstance REGDB_E_CLASSNOTREG) triggers fallback.
        let legacy_dir = PathBuf::from(r"D:\LegacyExports");
        let res = resolve_modern_picker_outcome(
            ModernPickerOutcome::FallbackToLegacy(0x8004_0154_u32 as i32),
            || {
                fallback_calls += 1;
                Ok(Some(legacy_dir.clone()))
            },
        );
        assert_eq!(res, Ok(Some(legacy_dir)));
        assert_eq!(fallback_calls, 1, "init failure must invoke fallback once");

        // Fallback cancel / error propagate cleanly.
        let res = resolve_modern_picker_outcome(
            ModernPickerOutcome::FallbackToLegacy(0x8000_4005_u32 as i32),
            || Ok(None),
        );
        assert_eq!(res, Ok(None));
        let res = resolve_modern_picker_outcome(
            ModernPickerOutcome::FallbackToLegacy(0x8000_4005_u32 as i32),
            || Err("legacy failed".to_string()),
        );
        assert_eq!(res, Err("legacy failed".to_string()));
    }

    #[test]
    fn export_picker_initial_dir_resolves_existing_ancestor_file_parent_and_absolute_path() {
        let root = unique_temp_path("export-init");
        let nested = root.join("sub");
        std::fs::create_dir_all(&nested).unwrap();

        // Existing folder resolves directly to itself (absolute).
        let resolved = export_picker_initial_dir(&nested).expect("existing dir");
        assert_eq!(resolved, nested);
        assert!(resolved.is_absolute());

        // Non-existent child walks up to the nearest existing ancestor.
        let missing_child = nested.join("GraceVault-Exports").join("slot1");
        assert_eq!(export_picker_initial_dir(&missing_child), Some(nested.clone()));

        // Existing file resolves to its parent directory.
        let file = nested.join("snapshot.sl2");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(export_picker_initial_dir(&file), Some(nested.clone()));

        // Relative path "." resolves to an absolute existing directory for COM parsing.
        let dot = export_picker_initial_dir(Path::new(".")).expect("current dir");
        assert!(dot.is_absolute());
        assert!(dot.is_dir());

        // Empty path falls back to an existing default export parent when present.
        let fallback = export_picker_initial_dir(Path::new(""));
        if let Some(dir) = fallback {
            assert!(dir.is_absolute());
            assert!(dir.is_dir());
        }

        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn modern_dialog_vtable_slots_match_windows_sdk() {
        use std::mem::{offset_of, size_of};

        let ptr = size_of::<usize>();
        // IFileOpenDialogVtbl: IUnknown (0..=2) -> IModalWindow (3) ->
        // IFileDialog (4..=26) -> IFileOpenDialog (27..=28), 29 slots total.
        assert_eq!(size_of::<modern_dialog::IFileOpenDialogVtbl>(), 29 * ptr);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, query_interface) / ptr, 0);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, add_ref) / ptr, 1);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, release) / ptr, 2);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, show) / ptr, 3);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, set_options) / ptr, 9);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, get_options) / ptr, 10);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, set_default_folder) / ptr, 11);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, set_folder) / ptr, 12);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, set_title) / ptr, 17);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, get_result) / ptr, 20);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, set_filter) / ptr, 26);
        assert_eq!(offset_of!(modern_dialog::IFileOpenDialogVtbl, get_selected_items) / ptr, 28);

        // IShellItemVtbl: IUnknown (0..=2) -> IShellItem (3..=7), 8 slots total.
        assert_eq!(size_of::<modern_dialog::IShellItemVtbl>(), 8 * ptr);
        assert_eq!(offset_of!(modern_dialog::IShellItemVtbl, query_interface) / ptr, 0);
        assert_eq!(offset_of!(modern_dialog::IShellItemVtbl, add_ref) / ptr, 1);
        assert_eq!(offset_of!(modern_dialog::IShellItemVtbl, release) / ptr, 2);
        assert_eq!(offset_of!(modern_dialog::IShellItemVtbl, get_display_name) / ptr, 5);
        assert_eq!(offset_of!(modern_dialog::IShellItemVtbl, compare) / ptr, 7);
    }

    #[cfg(windows)]
    #[test]
    fn modern_dialog_guids_match_windows_sdk() {
        // CLSID_FileOpenDialog = {DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7}
        let clsid = modern_dialog::CLSID_FILE_OPEN_DIALOG;
        assert_eq!(clsid.data1, 0xDC1C_5A9C);
        assert_eq!(clsid.data2, 0xE88A);
        assert_eq!(clsid.data3, 0x4DDE);
        assert_eq!(clsid.data4, [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7]);

        // IID_IFileOpenDialog = {D57C7288-D4AD-4768-BE02-9D969532D960}
        let iid_dialog = modern_dialog::IID_IFILE_OPEN_DIALOG;
        assert_eq!(iid_dialog.data1, 0xD57C_7288);
        assert_eq!(iid_dialog.data2, 0xD4AD);
        assert_eq!(iid_dialog.data3, 0x4768);
        assert_eq!(
            iid_dialog.data4,
            [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60]
        );

        // IID_IShellItem = {43826D1E-E718-42EE-BC55-A1E261C37BFE}
        let iid_item = modern_dialog::IID_ISHELL_ITEM;
        assert_eq!(iid_item.data1, 0x4382_6D1E);
        assert_eq!(iid_item.data2, 0xE718);
        assert_eq!(iid_item.data3, 0x42EE);
        assert_eq!(
            iid_item.data4,
            [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE]
        );
    }

    #[cfg(windows)]
    #[test]
    fn com_ptr_releases_interface_exactly_once_on_drop() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::UI::Shell::SIGDN;
        use windows_sys::core::{HRESULT, PWSTR};

        static RELEASE_COUNT: AtomicU32 = AtomicU32::new(0);

        unsafe extern "system" fn mock_release(_this: *mut modern_dialog::IShellItem) -> u32 {
            RELEASE_COUNT.fetch_add(1, Ordering::SeqCst);
            0
        }

        unsafe extern "system" fn mock_get_display_name(
            _this: *mut modern_dialog::IShellItem,
            _sigdn: SIGDN,
            _out: *mut PWSTR,
        ) -> HRESULT {
            0
        }

        let vtbl = modern_dialog::IShellItemVtbl {
            query_interface: std::ptr::null(),
            add_ref: std::ptr::null(),
            release: mock_release,
            bind_to_handler: std::ptr::null(),
            get_parent: std::ptr::null(),
            get_display_name: mock_get_display_name,
            get_attributes: std::ptr::null(),
            compare: std::ptr::null(),
        };
        let mut obj = modern_dialog::IShellItem { lp_vtbl: &vtbl };

        // Null pointer must be rejected safely without dropping anything.
        assert!(unsafe { modern_dialog::ComPtr::<modern_dialog::IShellItem>::from_raw(std::ptr::null_mut()) }.is_none());

        RELEASE_COUNT.store(0, Ordering::SeqCst);
        {
            let guard = unsafe { modern_dialog::ComPtr::from_raw(&mut obj) }
                .expect("non-null COM object");
            assert_eq!(guard.as_ptr(), &mut obj as *mut _);
            assert_eq!(RELEASE_COUNT.load(Ordering::SeqCst), 0);
        }
        assert_eq!(
            RELEASE_COUNT.load(Ordering::SeqCst),
            1,
            "ComPtr must call Release() exactly once when dropped"
        );
    }

    #[cfg(windows)]
    #[test]
    fn wide_ptr_to_path_decodes_utf16_without_max_path_truncation() {
        assert_eq!(unsafe { modern_dialog::wide_ptr_to_path(std::ptr::null()) }, None);
        let empty = [0u16];
        assert_eq!(unsafe { modern_dialog::wide_ptr_to_path(empty.as_ptr()) }, None);

        // Long path (> 260 UTF-16 code units) with CJK characters.
        let long = format!(r"D:\法环存档导出\{}\最终目录", "子目录_".repeat(80));
        assert!(long.encode_utf16().count() > 260);
        let buf = wide_str(&long);
        let decoded = unsafe { modern_dialog::wide_ptr_to_path(buf.as_ptr()) }
            .expect("non-empty wide path");
        assert_eq!(decoded, PathBuf::from(&long));
    }
}

//! Per-user autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! (US-68).
//!
//! * [`read_autostart`] — read the named `REG_SZ` value: present → `Ok(true)`,
//!   absent → `Ok(false)`, any registry/read error → `Err` (callers keep the
//!   saved setting and show a persistent warning, US-68/70).
//! * [`apply_autostart`] — enable writes `autostart_command(exe_path)` (the bare
//!   path wrapped in double quotes, from `gracevault_core::desktop::autostart_command`,
//!   so spaces/Chinese paths are safe); disable deletes the value and treats a
//!   missing value as **success** (idempotent, repeat-disable never errors).
//!   Writes are read back and verified; if the write/verify fails the previous
//!   value is restored (best effort) and `Err` is returned. Failures never
//!   panic.
//! * The registry **value name is always injected** by the caller. Production
//!   uses `gracevault_core::desktop::AUTOSTART_VALUE_NAME` (`"GraceVault"`);
//!   tests and runtime harnesses MUST use a dedicated name such as
//!   `GraceVaultB4Test-<pid>` and clean it up. As an extra safety net the unit
//!   test build of this module refuses to write/delete the real `"GraceVault"`
//!   value (`#[cfg(test)]` guard).
//! * Only `HKCU` is touched (never `HKLM`), and only the single named value —
//!   other Run entries are never read/modified.
//!
//! The module deliberately has no default exe path or value name on disk:
//! `main.rs` decides (`--autostart-value` / env, `current_exe_for_autostart()`).
//!
//! ## Testing note (integrity levels)
//!
//! `apply_autostart` is exercised against the real HKCU Run key with a
//! `GraceVaultB4Test-<pid>` value (cleaned up + asserted), **and** the
//! idempotency/rollback/verification logic is covered through an in-memory
//! backend (`RunStore`) that always runs. On this DSH workspace, files under
//! the workspace inherit a *Low* mandatory integrity label, so test binaries
//! launched from `target/` run at Low IL and Windows denies them HKCU writes
//! (`ERROR_ACCESS_DENIED`); the real-registry test prints `SKIP` in that case
//! instead of failing. Copying the test exe to `%TEMP%` (Medium IL) runs the
//! same test against the real registry successfully — see the B4 evidence.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};

use gracevault_core::desktop::{AUTOSTART_RUN_KEY, AUTOSTART_VALUE_NAME, autostart_command};

/// Re-export of the core value name: production `ER-Save`.
pub const DEFAULT_VALUE_NAME: &str = AUTOSTART_VALUE_NAME;
/// Re-export of the core Run key path (current user, not `HKLM`).
pub const RUN_KEY: &str = AUTOSTART_RUN_KEY;

/// Suggested dedicated value name for tests / runtime harnesses:
/// `ERSaveTest-<pid>`. Never use the production `"ER-Save"` in tests.
pub fn test_value_name(pid: u32) -> String {
    format!("ERSaveTest-{pid}")
}

/// Path of the current executable for the autostart command, or a readable
/// Chinese error.
pub fn current_exe_for_autostart() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))
}

/// The quoted Run command for `exe_path` (delegates to core so the format stays
/// identical to `desktop::autostart_command` tests). Empty path → empty string.
pub fn command_for(exe_path: &Path) -> String {
    autostart_command(exe_path)
}

fn validate_value_name(value_name: &str) -> Result<(), String> {
    if value_name.trim().is_empty() {
        return Err("开机自启值名不能为空".to_string());
    }
    if value_name.contains('\0') {
        return Err("开机自启值名不能包含 NUL 字符".to_string());
    }
    if value_name.chars().count() > 16_383 {
        return Err("开机自启值名过长".to_string());
    }
    Ok(())
}

/// Unit-test builds must never write or delete the real production value.
#[cfg(test)]
fn production_write_guard(value_name: &str) -> Result<(), String> {
    if value_name == AUTOSTART_VALUE_NAME {
        return Err(
            "测试中拒绝写/删真实自启值名 ER-Save；请使用 ERSaveTest-<pid> 等专用值名"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(not(test))]
fn production_write_guard(_value_name: &str) -> Result<(), String> {
    Ok(())
}

/// Minimal registry backend so the write/verify/rollback logic can be tested
/// deterministically in memory in addition to the real HKCU test.
trait RunStore {
    fn read(&self, value_name: &str) -> std::io::Result<Option<String>>;
    fn write(&self, value_name: &str, command: &str) -> std::io::Result<()>;
    fn delete(&self, value_name: &str) -> std::io::Result<()>;
}

/// The real `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` backend.
struct WinRunStore;

impl RunStore for WinRunStore {
    fn read(&self, value_name: &str) -> std::io::Result<Option<String>> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = match hkcu.open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_QUERY_VALUE) {
            Ok(key) => key,
            // A fresh Windows user profile / ephemeral CI runner may not have
            // created `HKCU\...\Run` yet; treat a missing Run key as absent
            // (`Ok(None)`), matching `write` and `delete`. Permission/IO errors
            // still surface as `Err`.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        match key.get_value::<String, _>(value_name) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write(&self, value_name: &str, command: &str) -> std::io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key =
            match hkcu.open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_SET_VALUE | KEY_QUERY_VALUE) {
                Ok(key) => key,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    // Run key missing (unusual): create only the standard key.
                    hkcu.create_subkey(AUTOSTART_RUN_KEY)?.0
                }
                Err(e) => return Err(e),
            };
        key.set_value(value_name, &command.to_string())
    }

    fn delete(&self, value_name: &str) -> std::io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key =
            match hkcu.open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_SET_VALUE | KEY_QUERY_VALUE) {
                Ok(key) => key,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()), // nothing to delete
                Err(e) => return Err(e),
            };
        match key.delete_value(value_name) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()), // already absent → idempotent
            Err(e) => Err(e),
        }
    }
}

fn read_with(store: &dyn RunStore, value_name: &str) -> Result<bool, String> {
    validate_value_name(value_name)?;
    match store.read(value_name) {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(false),
        Err(e) => Err(format!(
            "读取开机自启失败（HKCU\\{AUTOSTART_RUN_KEY}\\{value_name}）：{e}"
        )),
    }
}

fn read_command_with(store: &dyn RunStore, value_name: &str) -> Result<Option<String>, String> {
    validate_value_name(value_name)?;
    match store.read(value_name) {
        Ok(v) => Ok(v),
        Err(e) => Err(format!(
            "读取开机自启命令失败（HKCU\\{AUTOSTART_RUN_KEY}\\{value_name}）：{e}"
        )),
    }
}

fn apply_with(
    store: &dyn RunStore,
    enabled: bool,
    exe_path: &Path,
    value_name: &str,
) -> Result<(), String> {
    validate_value_name(value_name)?;
    let previous = match read_command_with(store, value_name) {
        Ok(v) => v,
        Err(e) => {
            super::logging::log(
                "autostart.read_before_write_failed",
                &format!("value={value_name} err={e}"),
            );
            None
        }
    };

    let command = if enabled {
        let cmd = autostart_command(exe_path);
        if cmd.is_empty() {
            return Err("无法开启开机自启：程序路径为空".to_string());
        }
        Some(cmd)
    } else {
        None
    };

    match write_and_verify_with(store, command.as_deref(), value_name) {
        Ok(()) => {
            super::logging::log(
                "autostart.apply",
                &format!(
                    "value={value_name} enabled={enabled} command={}",
                    command.as_deref().unwrap_or("<deleted>")
                ),
            );
            Ok(())
        }
        Err(e) => {
            // Best-effort rollback to the previous registry state.
            let rollback = match write_and_verify_with(store, previous.as_deref(), value_name) {
                Ok(()) => "rolled back to previous value".to_string(),
                Err(re) => format!("rollback FAILED: {re}"),
            };
            let msg = format!("{e}（{rollback}）");
            super::logging::log(
                "autostart.apply_failed",
                &format!("value={value_name} enabled={enabled} err={msg}"),
            );
            Err(msg)
        }
    }
}

/// Low-level write (Some → set + verify, None → delete + verify absence).
fn write_and_verify_with(
    store: &dyn RunStore,
    command: Option<&str>,
    value_name: &str,
) -> Result<(), String> {
    match command {
        Some(cmd) => {
            if cmd.is_empty() {
                return Err("拒绝写入空的开机自启命令".to_string());
            }
            store
                .write(value_name, cmd)
                .map_err(|e| format!("写入开机自启失败（值名 {value_name}）：{e}"))?;
            let actual = store
                .read(value_name)
                .map_err(|e| format!("写入开机自启后回读失败（值名 {value_name}）：{e}"))?;
            match actual {
                Some(actual) if actual == cmd => Ok(()),
                Some(actual) => Err(format!(
                    "写入开机自启后校验不一致（值名 {value_name}）：期望 {cmd:?}，实际 {actual:?}"
                )),
                None => Err(format!(
                    "写入开机自启后校验不一致（值名 {value_name}）：写入后回读不到该值"
                )),
            }
        }
        None => {
            store
                .delete(value_name)
                .map_err(|e| format!("删除开机自启失败（值名 {value_name}）：{e}"))?;
            match store.read(value_name) {
                Ok(None) => Ok(()),
                Ok(Some(v)) => Err(format!(
                    "删除开机自启后校验失败（值名 {value_name}）：注册表值仍然存在（{v}）"
                )),
                Err(e) => Err(format!("删除开机自启后回读失败（值名 {value_name}）：{e}")),
            }
        }
    }
}

/// Read whether the named value exists. `Ok(false)` when absent; `Err` when the
/// Run key or the value cannot be read (e.g. permission error or wrong type).
pub fn read_autostart(value_name: &str) -> Result<bool, String> {
    read_with(&WinRunStore, value_name)
}

/// Read the raw Run command string for the named value, or `None` when absent.
/// Useful for diagnostics / verifying the exact quoted command.
pub fn read_autostart_command(value_name: &str) -> Result<Option<String>, String> {
    read_command_with(&WinRunStore, value_name)
}

/// Enable or disable autostart for `value_name`.
///
/// * `enabled == true`: writes the quoted `exe_path` command, then reads it
///   back and checks it matches. An empty path is rejected before touching the
///   registry.
/// * `enabled == false`: deletes the value; absence is success (idempotent).
/// * On write/verify failure the previous value is restored (best effort) and
///   `Err` is returned; no panic.
pub fn apply_autostart(enabled: bool, exe_path: &Path, value_name: &str) -> Result<(), String> {
    production_write_guard(value_name)?;
    validate_value_name(value_name)?;
    apply_with(&WinRunStore, enabled, exe_path, value_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Dedicated test-only registry value name: `GraceVaultB4Test-<pid>` (plus a
    /// per-test suffix so tests never share a value).
    fn test_name(tag: &str) -> String {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{}-{tag}-{n}", test_value_name(std::process::id()));
        assert!(name.starts_with("ERSaveTest-"));
        assert_ne!(name, AUTOSTART_VALUE_NAME);
        name
    }

    // ------------------------------------------------------------------
    // In-memory backend tests (always run, regardless of integrity level)
    // ------------------------------------------------------------------

    #[derive(Default)]
    struct FakeState {
        values: HashMap<String, String>,
        fail_write_once: bool,
        corrupt_write_once: bool,
        fail_delete_once: bool,
        fail_read: bool,
    }

    #[derive(Default)]
    struct FakeRunStore {
        state: Mutex<FakeState>,
    }

    impl FakeRunStore {
        fn with_value(name: &str, value: &str) -> Self {
            let s = Self::default();
            s.state
                .lock()
                .unwrap()
                .values
                .insert(name.to_string(), value.to_string());
            s
        }
        fn get(&self, name: &str) -> Option<String> {
            self.state.lock().unwrap().values.get(name).cloned()
        }
        fn keys(&self) -> Vec<String> {
            let mut k: Vec<String> = self.state.lock().unwrap().values.keys().cloned().collect();
            k.sort();
            k
        }
    }

    impl RunStore for FakeRunStore {
        fn read(&self, value_name: &str) -> std::io::Result<Option<String>> {
            let st = self.state.lock().unwrap();
            if st.fail_read {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "fake read denied",
                ));
            }
            Ok(st.values.get(value_name).cloned())
        }
        fn write(&self, value_name: &str, command: &str) -> std::io::Result<()> {
            let mut st = self.state.lock().unwrap();
            if st.fail_write_once {
                st.fail_write_once = false;
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "fake write denied",
                ));
            }
            let stored = if st.corrupt_write_once {
                st.corrupt_write_once = false;
                format!("{command}-corrupt")
            } else {
                command.to_string()
            };
            st.values.insert(value_name.to_string(), stored);
            Ok(())
        }
        fn delete(&self, value_name: &str) -> std::io::Result<()> {
            let mut st = self.state.lock().unwrap();
            if st.fail_delete_once {
                st.fail_delete_once = false;
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "fake delete denied",
                ));
            }
            st.values.remove(value_name);
            Ok(())
        }
    }

    #[test]
    fn fake_backend_enable_read_repeat_disable_is_idempotent_and_leaves_others_alone() {
        let store = FakeRunStore::default();
        // An unrelated Run value must never be touched.
        store
            .state
            .lock()
            .unwrap()
            .values
            .insert("SomeOtherApp".into(), r#""C:\other\app.exe""#.into());
        let name = format!("{}-fake-life", test_value_name(std::process::id()));
        let exe = Path::new(r"C:\Program Files\法环 存档助手\gracevault-app.exe");
        let expected = r#""C:\Program Files\法环 存档助手\gracevault-app.exe""#;

        assert_eq!(read_with(&store, &name).unwrap(), false);
        assert_eq!(read_command_with(&store, &name).unwrap(), None);
        assert!(!store.keys().contains(&name), "reading must not write");

        apply_with(&store, true, exe, &name).unwrap();
        assert_eq!(read_with(&store, &name).unwrap(), true);
        assert_eq!(
            read_command_with(&store, &name).unwrap().as_deref(),
            Some(expected)
        );
        assert_eq!(store.get(&name).as_deref(), Some(expected));

        // Repeat enable → idempotent, same value.
        apply_with(&store, true, exe, &name).unwrap();
        assert_eq!(store.get(&name).as_deref(), Some(expected));

        // Disable → absent; repeat disable → still Ok (idempotent).
        apply_with(&store, false, exe, &name).unwrap();
        assert_eq!(read_with(&store, &name).unwrap(), false);
        assert_eq!(read_command_with(&store, &name).unwrap(), None);
        apply_with(&store, false, exe, &name).unwrap();
        assert_eq!(read_with(&store, &name).unwrap(), false);
        assert_eq!(
            store.keys(),
            vec!["SomeOtherApp".to_string()],
            "only our value changed"
        );
    }

    #[test]
    fn fake_backend_write_failure_restores_previous_value() {
        let name = format!("{}-fake-fail-write", test_value_name(std::process::id()));
        let old = r#""C:\old path\gracevault.exe""#;
        let store = FakeRunStore::with_value(&name, old);
        store.state.lock().unwrap().fail_write_once = true;
        let err = apply_with(&store, true, Path::new(r"C:\new\gv.exe"), &name).unwrap_err();
        assert!(err.contains("写入开机自启失败"), "{err}");
        assert!(err.contains("rolled back"), "{err}");
        assert_eq!(
            store.get(&name).as_deref(),
            Some(old),
            "previous value restored"
        );

        // No previous value: failed write leaves nothing behind.
        let name2 = format!(
            "{}-fake-fail-write-empty",
            test_value_name(std::process::id())
        );
        let store2 = FakeRunStore::default();
        store2.state.lock().unwrap().fail_write_once = true;
        let err = apply_with(&store2, true, Path::new(r"C:\new\gv.exe"), &name2).unwrap_err();
        assert!(err.contains("写入开机自启失败"), "{err}");
        assert_eq!(store2.get(&name2), None);
        assert_eq!(read_with(&store2, &name2).unwrap(), false);
    }

    #[test]
    fn fake_backend_verify_mismatch_rolls_back() {
        let name = format!("{}-fake-corrupt", test_value_name(std::process::id()));
        let old = r#""C:\old path\gracevault.exe""#;
        let store = FakeRunStore::with_value(&name, old);
        store.state.lock().unwrap().corrupt_write_once = true;
        let err = apply_with(&store, true, Path::new(r"C:\new\gv.exe"), &name).unwrap_err();
        assert!(err.contains("校验不一致"), "{err}");
        assert_eq!(
            store.get(&name).as_deref(),
            Some(old),
            "corrupt write rolled back"
        );

        // Corrupt write when nothing existed → rolled back to absent.
        let name2 = format!("{}-fake-corrupt-empty", test_value_name(std::process::id()));
        let store2 = FakeRunStore::default();
        store2.state.lock().unwrap().corrupt_write_once = true;
        let err = apply_with(&store2, true, Path::new(r"C:\new\gv.exe"), &name2).unwrap_err();
        assert!(err.contains("校验不一致"), "{err}");
        assert_eq!(store2.get(&name2), None);
    }

    #[test]
    fn fake_backend_delete_failure_returns_err_and_keeps_old_value() {
        let name = format!("{}-fake-del-fail", test_value_name(std::process::id()));
        let old = r#""C:\old path\gracevault.exe""#;
        let store = FakeRunStore::with_value(&name, old);
        store.state.lock().unwrap().fail_delete_once = true;
        let err = apply_with(&store, false, Path::new(r"C:\x\gv.exe"), &name).unwrap_err();
        assert!(err.contains("删除开机自启失败"), "{err}");
        assert_eq!(
            store.get(&name).as_deref(),
            Some(old),
            "value kept, not silently lost"
        );
    }

    #[test]
    fn fake_backend_empty_path_and_invalid_name_are_rejected_before_writing() {
        let store = FakeRunStore::default();
        let name = format!("{}-fake-empty", test_value_name(std::process::id()));
        let err = apply_with(&store, true, Path::new(""), &name).unwrap_err();
        assert!(err.contains("路径为空"), "{err}");
        assert!(
            store.keys().is_empty(),
            "empty path must not touch the registry"
        );

        let err = apply_with(&store, true, Path::new(r"C:\x\gv.exe"), "  ").unwrap_err();
        assert!(err.contains("值名"), "{err}");
        assert!(read_with(&store, "a\0b").unwrap_err().contains("NUL"));
        assert!(store.keys().is_empty());
    }

    // ------------------------------------------------------------------
    // Real HKCU Run tests (test-only value name, cleaned up + asserted)
    // ------------------------------------------------------------------

    /// Restores the original registry state on drop (including on panic).
    struct RegistryCleanup {
        name: String,
        original: Option<String>,
    }

    impl RegistryCleanup {
        fn new(name: &str) -> Self {
            let original = match read_autostart_command(name) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[autostart test] could not read original value {name}: {e}");
                    None
                }
            };
            Self {
                name: name.to_string(),
                original,
            }
        }

        fn assert_clean(&self, context: &str) {
            match read_autostart_command(&self.name) {
                Ok(None) => {}
                Ok(Some(v)) => panic!("{context}: test value {} still present: {v}", self.name),
                Err(e) => panic!("{context}: could not verify cleanup of {}: {e}", self.name),
            }
        }
    }

    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = write_and_verify_with(&WinRunStore, self.original.as_deref(), &self.name);
        }
    }

    #[test]
    fn real_registry_write_read_idempotent_delete_and_cleanup_with_test_value_name() {
        let _serial = serial();
        let name = test_name("lifecycle");
        // Snapshot + restore any pre-existing value (should not exist).
        let cleanup = RegistryCleanup::new(&name);
        if read_autostart(&name).unwrap_or(false) {
            let _ = apply_autostart(false, Path::new("unused"), &name);
        }

        // Initially absent; reading an absent value is Ok(false), not an error.
        assert_eq!(read_autostart(&name).unwrap(), false);
        assert_eq!(read_autostart_command(&name).unwrap(), None);

        // Paths with spaces + Chinese must be written quoted, verbatim.
        let exe = Path::new(r"C:\Program Files\法环 存档助手\gracevault-app.exe");
        let expected = r#""C:\Program Files\法环 存档助手\gracevault-app.exe""#;
        assert_eq!(autostart_command(exe), expected);

        // Enable → read true → raw command quoted.
        if let Err(e) = apply_autostart(true, exe, &name) {
            if is_integrity_denial(&e) {
                eprintln!(
                    "[autostart test] SKIP real HKCU write: {e}\n  \
                     This process runs at Low mandatory integrity (the DSH workspace is \
                     Low-labeled, so binaries launched from target/ inherit it) and Windows \
                     denies Low-IL processes write access to HKCU\\...\\Run. \
                     The in-memory backend tests above still cover the logic. To verify the \
                     real registry path, run this test exe copied to %TEMP% (Medium IL)."
                );
                return;
            }
            panic!("enable autostart with test value name failed: {e}");
        }
        assert_eq!(read_autostart(&name).unwrap(), true);
        assert_eq!(
            read_autostart_command(&name).unwrap().as_deref(),
            Some(expected)
        );

        // Repeating enable is idempotent (same quoted command, no error).
        apply_autostart(true, exe, &name).expect("repeat enable must be idempotent");
        assert_eq!(
            read_autostart_command(&name).unwrap().as_deref(),
            Some(expected)
        );

        // Disable → read false → raw None.
        apply_autostart(false, exe, &name).expect("disable autostart");
        assert_eq!(read_autostart(&name).unwrap(), false);
        assert_eq!(read_autostart_command(&name).unwrap(), None);

        // Repeat disable is idempotent and must not error.
        apply_autostart(false, exe, &name).expect("repeat disable must be idempotent");
        assert_eq!(read_autostart(&name).unwrap(), false);

        // Leave nothing behind and assert cleanup explicitly.
        cleanup.assert_clean("after delete");
        eprintln!(
            "[autostart test] PASS real HKCU Run write→read true→repeat write→delete→read false→repeat delete; value={name} cleaned"
        );
    }

    /// `ERROR_ACCESS_DENIED` surfaces through winreg as `拒绝访问。 (os error 5)`.
    fn is_integrity_denial(message: &str) -> bool {
        message.contains("os error 5")
            || message.contains("拒绝访问")
            || message.contains("Access is denied")
    }

    #[test]
    fn empty_exe_path_is_rejected_without_writing() {
        let _serial = serial();
        let name = test_name("empty");
        let cleanup = RegistryCleanup::new(&name);
        let err = apply_autostart(true, Path::new(""), &name).unwrap_err();
        assert!(err.contains("路径为空"), "{err}");
        assert_eq!(
            read_autostart(&name).unwrap(),
            false,
            "must not write empty path"
        );
        assert_eq!(read_autostart_command(&name).unwrap(), None);
        cleanup.assert_clean("after rejected empty path");
    }

    #[test]
    fn invalid_value_names_are_rejected() {
        let err = read_autostart("   ").unwrap_err();
        assert!(err.contains("值名"), "{err}");
        let err = apply_autostart(false, Path::new("x"), "").unwrap_err();
        assert!(err.contains("值名"), "{err}");
        let err = read_autostart_command("a\0b").unwrap_err();
        assert!(err.contains("NUL"), "{err}");
    }

    #[test]
    fn unit_test_build_refuses_production_value_name() {
        // Must never write/delete the real `ER-Save` Run value from tests.
        let err = apply_autostart(
            true,
            Path::new(r"C:\x\er-save.exe"),
            AUTOSTART_VALUE_NAME,
        )
        .unwrap_err();
        assert!(err.contains("拒绝"), "{err}");
        assert!(err.contains("ERSaveTest"), "{err}");
        let err = apply_autostart(
            false,
            Path::new(r"C:\x\er-save.exe"),
            AUTOSTART_VALUE_NAME,
        )
        .unwrap_err();
        assert!(err.contains("拒绝"), "{err}");
    }

    #[test]
    fn read_absent_random_test_value_is_false() {
        let _serial = serial();
        let name = test_name("absent");
        assert_eq!(read_autostart(&name).unwrap(), false);
        assert_eq!(read_autostart_command(&name).unwrap(), None);
    }
}

//! Local rotating file log for the desktop integration (US-77).
//!
//! * `init(log_dir, version)` creates `log_dir` and opens `<log_dir>/gracevault.log`
//!   in append mode, writing one header line with the version and pid.
//! * `log(event, detail)` appends one timestamped line. It is thread-safe
//!   (single process-wide mutex), never panics and **never propagates errors**
//!   — if logging fails the product keeps working.
//! * Rotation: when the current file would exceed 1 MiB (`MAX_LOG_BYTES`), the
//!   file is renamed to `gracevault.log.old` (replacing a previous `.old`) and a
//!   fresh `gracevault.log` is started. Only files inside the directory passed
//!   to `init` are ever touched.
//! * Privacy: `event` / `detail` are collapsed to a single line and truncated;
//!   17-digit runs (SteamID64 shape) are redacted to `…` + last 4 digits as a
//!   safety net. Callers should still never pass save contents or a full
//!   SteamID — use `gracevault_core::desktop::log_profile_label` /
//!   `redact_steam_id`.
//! * The module never picks a default directory: `main.rs` decides the path
//!   (`--log-dir`, `GRACEVAULT_LOG_DIR`, `%LOCALAPPDATA%\GraceVault\logs`).
//!   `log()` before `init()` (or after a failed `init`) is a silent no-op and
//!   `log_path()` returns `None`.
//!
//! ```ignore
//! desktop::logging::init(&log_dir, env!("CARGO_PKG_VERSION"));
//! desktop::logging::log("instance", "owner acquired; mutex=Local\\GraceVault.SingleInstance.v1");
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// File name inside the log directory.
pub const LOG_FILE_NAME: &str = "er-save.log";
/// Rotated file name (previous generation).
pub const LOG_OLD_FILE_NAME: &str = "er-save.log.old";
/// Rotate before the active file would grow beyond this many bytes.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// Maximum characters kept from `event` (rest is truncated).
pub const MAX_EVENT_CHARS: usize = 96;
/// Maximum characters kept from `detail` (rest is truncated).
pub const MAX_DETAIL_CHARS: usize = 2048;

struct LogState {
    dir: PathBuf,
    path: PathBuf,
    old_path: PathBuf,
    file: Option<File>,
    size: u64,
    next_rotate_at: u64,
    version: String,
}

static LOG: OnceLock<Mutex<Option<LogState>>> = OnceLock::new();

fn state() -> &'static Mutex<Option<LogState>> {
    LOG.get_or_init(|| Mutex::new(None))
}

/// Path of the active log file inside `log_dir`.
pub fn log_file_path(log_dir: &Path) -> PathBuf {
    log_dir.join(LOG_FILE_NAME)
}

/// Path of the rotated log file inside `log_dir`.
pub fn rotated_file_path(log_dir: &Path) -> PathBuf {
    log_dir.join(LOG_OLD_FILE_NAME)
}

/// Initialise (or re-initialise) logging into `log_dir`. Returns `Err` with a
/// human-readable Chinese message when the directory/file cannot be created;
/// callers should keep running and surface a warning.
pub fn init(log_dir: &Path, version: &str) -> Result<(), String> {
    let dir = log_dir.to_path_buf();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建日志目录 {}：{e}", dir.display()))?;
    let path = dir.join(LOG_FILE_NAME);
    let old_path = dir.join(LOG_OLD_FILE_NAME);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("无法打开日志文件 {}：{e}", path.display()))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let version_clean = sanitize_inline(version, 64);
    let header = format!(
        "===== ER-Save log start version={} pid={} time={} =====",
        if version_clean.is_empty() {
            "unknown"
        } else {
            &version_clean
        },
        std::process::id(),
        timestamp(),
    );
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(LogState {
        dir,
        path,
        old_path,
        file: Some(file),
        size,
        next_rotate_at: MAX_LOG_BYTES,
        version: version_clean,
    });
    // Header is written through the normal path so it also honours rotation
    // (an existing full file is rotated before the header is appended).
    drop(guard);
    log("log.init", &header);
    Ok(())
}

/// Path of the currently active log file, or `None` before a successful `init`.
pub fn log_path() -> Option<PathBuf> {
    let guard = state().lock().ok()?;
    guard.as_ref().map(|s| s.path.clone())
}

/// Close the active log file and forget the logger state. After this, `log()`
/// is a silent no-op until the next successful `init()`. Intended for tests
/// (so temp directories can be removed on Windows without an open handle) and
/// as an optional best-effort flush hook on shutdown.
pub fn shutdown() {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

/// Directory of the currently active log file.
pub fn log_dir() -> Option<PathBuf> {
    let guard = state().lock().ok()?;
    guard.as_ref().map(|s| s.dir.clone())
}

/// Version recorded by the last successful `init` (for diagnostics).
pub fn version() -> Option<String> {
    let guard = state().lock().ok()?;
    guard.as_ref().map(|s| s.version.clone())
}

/// Append one log line. Thread-safe, best-effort: all I/O errors, poisoned
/// locks and formatting problems are swallowed.
pub fn log(event: &str, detail: &str) {
    let event = sanitize_inline(event, MAX_EVENT_CHARS);
    let detail = sanitize_detail(detail, MAX_DETAIL_CHARS);
    let line = format!(
        "[{}] [pid={}] [tid={:?}] {}: {}\n",
        timestamp(),
        std::process::id(),
        std::thread::current().id(),
        if event.is_empty() { "-" } else { &event },
        detail,
    );
    let Ok(mut guard) = state().lock() else {
        return;
    };
    let Some(st) = guard.as_mut() else {
        return;
    };
    let _ = append_line(st, line.as_bytes());
}

fn append_line(st: &mut LogState, bytes: &[u8]) -> std::io::Result<()> {
    let len = bytes.len() as u64;
    if st.size > 0 && st.size.saturating_add(len) > st.next_rotate_at {
        rotate(st);
    }
    if st.file.is_none() {
        st.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&st.path)
            .ok();
    }
    let Some(file) = st.file.as_mut() else {
        return Ok(());
    };
    match file.write_all(bytes).and_then(|_| file.flush()) {
        Ok(()) => {
            st.size = st.size.saturating_add(len);
            Ok(())
        }
        Err(e) => {
            // Drop the broken handle; the next call reopens (or rotates).
            st.file = None;
            Err(e)
        }
    }
}

fn rotate(st: &mut LogState) {
    // Close the active handle before renaming so the rename works on Windows.
    st.file = None;
    let had_active = st.size > 0;
    if had_active {
        // Rename directly (replaces `.old` atomically on Windows) so a locked
        // active log never destroys the previous generation first.
        if fs::rename(&st.path, &st.old_path).is_err() {
            // Rename failed (e.g. another process holds the file): keep
            // appending and back off the next rotation attempt to avoid
            // thrashing close/rename/reopen on every single log line.
            st.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&st.path)
                .ok();
            if let Ok(meta) = fs::metadata(&st.path) {
                st.size = meta.len();
            }
            st.next_rotate_at = st.size.saturating_add(64 * 1024);
            return;
        }
    }
    st.file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&st.path)
        .ok();
    st.size = 0;
    st.next_rotate_at = MAX_LOG_BYTES;
}

fn timestamp() -> String {
    // Local time with numeric UTC offset, e.g. `2026-12-21T14:30:05.123+08:00`.
    chrono::Local::now()
        .format("%Y-%m-%dT%H:%M:%S%.3f%:z")
        .to_string()
}

/// Collapse CR/LF/tabs to spaces, trim and truncate to `max_chars` characters
/// (bounding memory/disk use from untrusted input).
fn sanitize_inline(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        out.push(match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        });
        count += 1;
    }
    let trimmed = out.trim().to_string();
    // Never allow the logger to be used as a path to write into the vault
    // leaves: it only writes to its own file; this is just for clean output.
    trimmed
}

/// Detail sanitizer: same as `sanitize_inline` plus SteamID64-shape redaction
/// (runs of exactly 17 ASCII digits → `…` + last 4 digits).
pub fn sanitize_text(raw: &str, max_chars: usize) -> String {
    sanitize_detail(raw, max_chars)
}

fn sanitize_detail(raw: &str, max_chars: usize) -> String {
    let clean = sanitize_inline(raw, max_chars.saturating_mul(2));
    let redacted = redact_steamid64_runs(&clean);
    let mut out = String::new();
    let mut count = 0usize;
    for ch in redacted.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out.trim().to_string()
}

/// Redact runs of exactly 17 ASCII digits (SteamID64 shape, e.g.
/// `76561198000004970`) to `…4970`. Longer/shorter digit runs are left alone
/// (epoch millis are 13 digits, timestamps contain separators).
pub fn redact_steamid64_runs(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let run = &text[start..i];
            if run.len() == 17 {
                out.push('…');
                out.push_str(&run[run.len() - 4..]);
            } else {
                out.push_str(run);
            }
        } else {
            // Preserve multi-byte UTF-8: copy one full char.
            let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(1);

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Writable root for test log directories.
    ///
    /// Prefers the OS temp dir. On this DSH workspace the workspace files carry
    /// a Low mandatory integrity label, so test binaries launched from
    /// `target/` run at Low IL and Windows denies them writes under `%TEMP%`;
    /// in that case fall back to `target/b4-test-tmp/logs` (inside the
    /// workspace, always writable, never a real log directory).
    fn test_root() -> PathBuf {
        let temp_root = std::env::temp_dir().join("gracevault-b4-log-tests");
        if fs::create_dir_all(&temp_root).is_ok() {
            let probe = temp_root.join(format!(".probe-{}", std::process::id()));
            if fs::write(&probe, b"x").is_ok() {
                let _ = fs::remove_file(&probe);
                return temp_root;
            }
        }
        let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("b4-test-tmp")
            .join("logs");
        let _ = fs::create_dir_all(&fallback);
        fallback
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = test_root().join(format!(
            "gracevault-b4-log-{}-{}-{}",
            std::process::id(),
            n,
            tag
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            // Close the logger's file handle first: Windows refuses to delete a
            // directory containing an open file.
            shutdown();
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn write_read_append_and_metadata() {
        let _serial = serial();
        let dir = temp_dir("basic");
        let cleanup = Cleanup(dir.clone());
        init(&dir, "9.9.9-test").unwrap();
        assert_eq!(log_path(), Some(dir.join(LOG_FILE_NAME)));
        assert_eq!(log_dir(), Some(dir.clone()));
        assert_eq!(version().as_deref(), Some("9.9.9-test"));

        log("instance", "owner acquired");
        log("hotkey.register", "Save=F8 OK");
        // Re-init to the same dir must append, not truncate.
        init(&dir, "9.9.9-test").unwrap();
        log("shutdown", "bye");

        let text = fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap();
        assert!(text.contains("version=9.9.9-test"), "{text}");
        assert!(
            text.contains(&format!("pid={}", std::process::id())),
            "{text}"
        );
        assert!(text.contains("instance: owner acquired"), "{text}");
        assert!(text.contains("hotkey.register: Save=F8 OK"), "{text}");
        assert!(text.contains("shutdown: bye"), "{text}");
        assert_eq!(text.matches("===== ER-Save log start").count(), 2);
        // One physical line per entry: 3 of our entries, one line each.
        // (Other modules' tests may log concurrently into the same file, so
        // count our own entries rather than the whole file.)
        let ours: Vec<&str> = text
            .lines()
            .filter(|l| {
                l.contains("instance: owner acquired")
                    || l.contains("hotkey.register: Save=F8 OK")
                    || l.contains("shutdown: bye")
            })
            .collect();
        assert_eq!(ours.len(), 3, "{ours:?}");
        // Timestamp shape: `[YYYY-MM-DDTHH:MM:SS.mmm+08:00]`.
        let first = text.lines().next().unwrap();
        assert!(first.starts_with('['), "{first}");
        assert!(first.contains('T') && first.contains(']'), "{first}");
        drop(cleanup);
    }

    #[test]
    fn init_failure_returns_err_without_panicking() {
        let _serial = serial();
        // A path whose parent is a regular file cannot be created as a dir.
        let base = temp_dir("bad");
        fs::create_dir_all(&base).unwrap();
        let blocker = base.join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let nested = blocker.join("logs");
        let err = init(&nested, "1.0").unwrap_err();
        assert!(err.contains("日志") || err.contains("目录"), "{err}");
        // log() must stay a silent no-op after a failed init.
        log("still", "safe");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sanitizes_newlines_truncation_and_steamid64() {
        let _serial = serial();
        let dir = temp_dir("sanitize");
        let cleanup = Cleanup(dir.clone());
        init(&dir, "1.0").unwrap();
        let steam = "76561198000004970";
        log("profile\nsave", &format!("opened {steam}\r\nsecond\tline"));
        let long = "x".repeat(5000);
        log("long", &long);
        let text = fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap();
        assert!(!text.contains(steam), "full SteamID64 leaked: {text}");
        assert!(text.contains("…4970"), "redacted tail missing: {text}");
        // Note: the space before "\r\n" plus the collapsed "\r\n" gives two
        // spaces; the point is the redacted id and that both lines became one.
        assert!(text.contains("opened …4970  second line"), "{text}");
        assert!(text.contains("profile save: opened"), "{text}");
        // Every entry stays on one physical line (other modules' tests may log
        // concurrently into this file, so select our two entries by name).
        let ours: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("profile save:") || l.contains("long:"))
            .collect();
        assert_eq!(ours.len(), 2, "entry count: {ours:?}");
        let long_line = ours
            .iter()
            .find(|l| l.contains("long:"))
            .expect("long entry present");
        assert!(
            long_line.len() < MAX_DETAIL_CHARS + 200,
            "len={}",
            long_line.len()
        );
        assert!(long_line.ends_with('…'), "truncation marker expected");
        drop(cleanup);
    }

    #[test]
    fn redact_helper_leaves_non_steamid_digits_alone() {
        assert_eq!(
            redact_steamid64_runs("steam 76561198000004970 ok"),
            "steam …4970 ok"
        );
        // 13-digit epoch millis and 16/18-digit runs are untouched.
        assert_eq!(
            redact_steamid64_runs("ts=1766290000123"),
            "ts=1766290000123"
        );
        assert_eq!(
            redact_steamid64_runs("x=765611980000049701"),
            "x=765611980000049701"
        );
        assert_eq!(
            redact_steamid64_runs("中文… 76561198000004970 完"),
            "中文… …4970 完"
        );
    }

    #[test]
    fn rotates_at_one_mib_and_keeps_old() {
        let _serial = serial();
        let dir = temp_dir("rotate");
        let cleanup = Cleanup(dir.clone());
        init(&dir, "1.0").unwrap();
        let payload = "p".repeat(200);
        let mut lines_written = 0usize;
        // ~200-byte lines: 6000 lines ≈ 1.2 MB → one rotation.
        for i in 0..6000 {
            log("tick", &format!("{i:05} {payload}"));
            lines_written += 1;
        }
        let active = dir.join(LOG_FILE_NAME);
        let old = dir.join(LOG_OLD_FILE_NAME);
        let active_len = fs::metadata(&active).unwrap().len();
        assert!(active_len <= MAX_LOG_BYTES, "active={active_len}");
        assert!(
            old.exists(),
            "expected rotated .old after >1 MiB, active={active_len}"
        );
        let old_len = fs::metadata(&old).unwrap().len();
        assert!(old_len <= MAX_LOG_BYTES + 1024, "old={old_len}");
        let active_text = fs::read_to_string(&active).unwrap();
        let old_text = fs::read_to_string(&old).unwrap();
        assert!(
            old_text.contains("tick: 00000"),
            "old should hold earliest lines"
        );
        // All tick entries are accounted for in exactly one of the two files
        // (other modules' tests may append unrelated log lines concurrently).
        let ticks_old = old_text.lines().filter(|l| l.contains("tick:")).count();
        let ticks_active = active_text.lines().filter(|l| l.contains("tick:")).count();
        assert_eq!(
            ticks_old + ticks_active,
            lines_written,
            "every tick must survive rotation"
        );
        let last_tick = format!("tick: {:05}", lines_written - 1);
        assert!(
            old_text.contains(&last_tick) || active_text.contains(&last_tick),
            "newest tick must be in old or active"
        );
        // Re-init after rotation keeps appending to the new active file.
        init(&dir, "1.0").unwrap();
        log("after", "rotate");
        let text = fs::read_to_string(&active).unwrap();
        assert!(text.contains("after: rotate"));
        assert!(text.contains("===== ER-Save log start"));
        drop(cleanup);
    }

    #[test]
    fn concurrent_logging_keeps_every_line() {
        let _serial = serial();
        let dir = temp_dir("threads");
        let cleanup = Cleanup(dir.clone());
        init(&dir, "1.0").unwrap();
        let mut handles = Vec::new();
        for t in 0..4 {
            handles.push(std::thread::spawn(move || {
                for i in 0..100 {
                    log("worker", &format!("thread={t} seq={i}"));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let text = fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap();
        let entries: Vec<&str> = text.lines().filter(|l| l.contains("worker:")).collect();
        assert_eq!(entries.len(), 400);
        for t in 0..4 {
            for i in 0..100 {
                let needle = format!("thread={t} seq={i}");
                assert!(
                    entries.iter().any(|l| l.contains(&needle)),
                    "missing {needle}"
                );
            }
        }
        drop(cleanup);
    }

    #[test]
    fn shutdown_makes_log_a_noop_and_releases_the_file() {
        let _serial = serial();
        let dir = temp_dir("shutdown");
        init(&dir, "1.0").unwrap();
        log("before", "shutdown");
        assert!(log_path().is_some());
        shutdown();
        assert!(log_path().is_none());
        log("after", "must not be written or re-create the file");
        let text = fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap();
        assert!(text.contains("before: shutdown"));
        assert!(!text.contains("after: must not"));
        // The file handle is closed, so the temp dir can be removed.
        fs::remove_dir_all(&dir).expect("temp log dir must be removable after shutdown");
    }

    #[cfg(windows)]
    #[test]
    fn failed_rotation_preserves_old_log_and_backs_off() {
        use std::os::windows::fs::OpenOptionsExt;

        let _serial = serial();
        let dir = temp_dir("rotate-locked");
        let cleanup = Cleanup(dir.clone());
        let active = dir.join(LOG_FILE_NAME);
        let old = dir.join(LOG_OLD_FILE_NAME);
        init(&dir, "1.0").unwrap();
        fs::write(&old, b"precious-old-history").unwrap();
        // Hold active log open without FILE_SHARE_DELETE (4) so rename fails on Windows.
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&active)
            .unwrap();
        {
            let mut guard = state().lock().unwrap();
            let st = guard.as_mut().unwrap();
            st.size = MAX_LOG_BYTES;
        }
        log("locked", "first line crossing 1 MiB");
        assert_eq!(
            fs::read(&old).unwrap(),
            b"precious-old-history",
            ".old must survive a failed rename"
        );
        let next_at = {
            let guard = state().lock().unwrap();
            let st = guard.as_ref().unwrap();
            assert!(st.next_rotate_at > st.size, "rotation must back off");
            st.next_rotate_at
        };
        log("locked", "second line stays inside backoff");
        {
            let guard = state().lock().unwrap();
            assert_eq!(guard.as_ref().unwrap().next_rotate_at, next_at);
        }
        drop(_lock);
        drop(cleanup);
    }
}

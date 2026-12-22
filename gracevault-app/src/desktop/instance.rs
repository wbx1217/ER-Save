//! Single-instance guard: named mutex + named auto-reset wake event (US-65).
//!
//! * [`acquire_or_wake`] uses the production names from
//!   `gracevault_core::desktop::default_instance_names()`
//!   (`Local\GraceVault.SingleInstance.v1` / `Local\GraceVault.SecondLaunch.v1`).
//! * [`acquire_or_wake_named`] accepts injectable [`InstanceNames`] so tests and
//!   harnesses never touch the production namespace. Tests use
//!   `test_instance_names(&format!("b4-{}-...", std::process::id()))`, which the
//!   core places under `Local\GraceVault.Test.<tag>.*`.
//!
//! ## Behaviour
//!
//! * First process: `CreateMutexW` succeeds → `InstanceAcquire::Owner(guard)`.
//!   The owner also creates an auto-reset named event (`CreateEventW`) and an
//!   unnamed manual-reset stop event, then spawns a small waiter thread blocked
//!   on `WaitForMultipleObjects([wake, stop])`.
//! * Second process: `CreateMutexW` reports `ERROR_ALREADY_EXISTS` →
//!   `OpenEventW(EVENT_MODIFY_STATE)` + `SetEvent` (with a short retry loop for
//!   the tiny window in which the owner has created the mutex but not yet the
//!   event), then returns `InstanceAcquire::Duplicate`. It holds no window,
//!   tray or hotkey. The caller should exit(0) immediately.
//! * The owner's waiter thread forwards each wake as
//!   [`DesktopEvent::SecondInstance`] through the channel.
//! * **Kill recovery**: the mutex is owned by the kernel object, not a file, so
//!   when the owner process is force-terminated (Task Manager / `Stop-Process
//!   -Force`), Windows closes its handles and the next process becomes `Owner`.
//! * **Drop / handle safety**: `Drop` signals the stop event, joins the waiter
//!   (it wakes immediately; no sleep loop, no long block), then closes the wake,
//!   stop and mutex handles. If the waiter was never started, Drop never joins.
//!   No handle is closed while the waiter may still use it.
//! * If the mutex cannot be created at all (unexpected OS failure), the guard
//!   degrades to an "inactive" owner: the app still starts (single-instance is
//!   disabled, logged via `logging::log`), rather than refusing to run.
//! * If `CreateMutexW` fails with `ERROR_ACCESS_DENIED` (an existing instance at
//!   a higher integrity level), we treat ourselves as a duplicate and try to
//!   wake that owner.
//!
//! The guard is `Send`; keep it alive for the whole process lifetime (e.g. in
//! `main`'s `run` closure). Dropping it releases the single-instance lock.

use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, SetLastError,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForMultipleObjects,
};

use super::{DesktopEvent, DesktopEventSender, logging};

pub use gracevault_core::desktop::{InstanceNames, default_instance_names, test_instance_names};

use gracevault_core::desktop::{DEFAULT_INSTANCE_EVENT, DEFAULT_INSTANCE_MUTEX};

/// Result of [`acquire_or_wake`] / [`acquire_or_wake_named`].
pub enum InstanceAcquire {
    /// This process is the single owner. Keep the guard alive until exit.
    Owner(InstanceGuard),
    /// Another instance already owns the mutex; it has been woken (best effort).
    /// Exit immediately with code 0 — do not create a window, tray or hotkeys.
    Duplicate,
}

/// Owns the single-instance mutex/events and the wake-waiter thread.
///
/// `Drop` stops the waiter and closes all handles. Do not `mem::forget` unless
/// the process is exiting anyway.
pub struct InstanceGuard {
    names: InstanceNames,
    mutex: isize,
    wake_event: isize,
    stop_event: isize,
    waiter: Option<JoinHandle<()>>,
    active: bool,
    fallback_reason: Option<String>,
}

impl InstanceGuard {
    /// Names this guard was created with.
    pub fn names(&self) -> &InstanceNames {
        &self.names
    }

    /// True when this guard actually holds the named mutex (first instance).
    /// `false` means the OS refused to create the mutex and the app degraded to
    /// running without single-instance protection.
    pub fn is_owner(&self) -> bool {
        self.active
    }

    /// True when the wake event exists and the waiter thread is running.
    pub fn wake_enabled(&self) -> bool {
        self.wake_event != 0 && self.stop_event != 0 && self.waiter.is_some()
    }

    /// Human-readable reason when single-instance protection was degraded.
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    fn degraded(names: InstanceNames, reason: String) -> Self {
        logging::log("instance.degraded", &reason);
        Self {
            names,
            mutex: 0,
            wake_event: 0,
            stop_event: 0,
            waiter: None,
            active: false,
            fallback_reason: Some(reason),
        }
    }
}

impl std::fmt::Debug for InstanceGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceGuard")
            .field("mutex", &self.names.mutex)
            .field("wake_event", &self.names.wake_event)
            .field("active", &self.active)
            .field("wake_enabled", &self.wake_enabled())
            .field("fallback_reason", &self.fallback_reason)
            .finish()
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // 1. Signal the waiter to stop and join it. The waiter is blocked in
        //    WaitForMultipleObjects and wakes immediately on the stop event, so
        //    the join is bounded. Never join when there is no stop signal.
        if self.stop_event != 0 {
            unsafe {
                SetEvent(self.stop_event as HANDLE);
            }
            if let Some(handle) = self.waiter.take() {
                let _ = handle.join();
            }
        } else {
            // No stop event means no waiter was started (invariant); detach
            // defensively rather than risk blocking forever.
            self.waiter.take();
        }
        // 2. The waiter has exited; close handles exactly once.
        unsafe {
            if self.wake_event != 0 {
                CloseHandle(self.wake_event as HANDLE);
            }
            if self.stop_event != 0 {
                CloseHandle(self.stop_event as HANDLE);
            }
            if self.mutex != 0 {
                CloseHandle(self.mutex as HANDLE);
            }
        }
        self.wake_event = 0;
        self.stop_event = 0;
        self.mutex = 0;
        if self.active {
            logging::log(
                "instance.release",
                &format!(
                    "owner guard dropped; mutex={} wake_event={}",
                    self.names.mutex, self.names.wake_event
                ),
            );
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Acquire the production single-instance lock or wake the existing owner.
pub fn acquire_or_wake(tx: &DesktopEventSender) -> InstanceAcquire {
    acquire_or_wake_named(tx, &default_instance_names())
}

/// Acquire the single-instance lock for an injected namespace or wake the
/// existing owner. Tests MUST pass a [`test_instance_names`] value.
pub fn acquire_or_wake_named(tx: &DesktopEventSender, names: &InstanceNames) -> InstanceAcquire {
    let mutex_name = wide(&names.mutex);
    let event_name = wide(&names.wake_event);

    unsafe {
        SetLastError(0);
        let mutex = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
        let err = GetLastError();

        if mutex.is_null() {
            if err == ERROR_ACCESS_DENIED {
                // The mutex exists but belongs to a higher-integrity instance.
                let wake = wake_owner(&event_name);
                logging::log(
                    "instance.duplicate",
                    &format!(
                        "CreateMutexW access denied (existing elevated instance?); mutex={} wake={}",
                        names.mutex,
                        describe_wake(&wake)
                    ),
                );
                return InstanceAcquire::Duplicate;
            }
            let reason = format!(
                "CreateMutexW 失败（Win32 错误 {err}），单实例保护已降级；mutex={}",
                names.mutex
            );
            return InstanceAcquire::Owner(InstanceGuard::degraded(names.clone(), reason));
        }

        if err == ERROR_ALREADY_EXISTS {
            // We only hold a handle to the existing mutex: close it and wake
            // the owner's event.
            CloseHandle(mutex);
            let wake = wake_owner(&event_name);
            logging::log(
                "instance.duplicate",
                &format!(
                    "ALREADY_EXISTS -> second instance; close mutex handle, wake={} event={}",
                    describe_wake(&wake),
                    names.wake_event
                ),
            );
            return InstanceAcquire::Duplicate;
        }

        // ----- We are the owner. -----
        let wake_event = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
        if wake_event.is_null() {
            let e = GetLastError();
            logging::log(
                "instance.owner",
                &format!(
                    "mutex={} acquired, but CreateEventW(wake) failed err={e}; wake disabled",
                    names.mutex
                ),
            );
            return InstanceAcquire::Owner(InstanceGuard {
                names: names.clone(),
                mutex: mutex as isize,
                wake_event: 0,
                stop_event: 0,
                waiter: None,
                active: true,
                fallback_reason: Some(format!("创建唤醒事件失败（Win32 错误 {e}）")),
            });
        }
        // Unnamed, manual-reset, initially non-signalled: only used to stop the
        // waiter in Drop.
        let stop_event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if stop_event.is_null() {
            let e = GetLastError();
            CloseHandle(wake_event);
            logging::log(
                "instance.owner",
                &format!(
                    "mutex={} acquired, but CreateEventW(stop) failed err={e}; wake disabled",
                    names.mutex
                ),
            );
            return InstanceAcquire::Owner(InstanceGuard {
                names: names.clone(),
                mutex: mutex as isize,
                wake_event: 0,
                stop_event: 0,
                waiter: None,
                active: true,
                fallback_reason: Some(format!("创建停止事件失败（Win32 错误 {e}）")),
            });
        }

        let wake_addr = wake_event as usize;
        let stop_addr = stop_event as usize;
        let tx_clone = tx.clone();
        let names_for_thread = names.clone();
        let spawn = std::thread::Builder::new()
            .name("gracevault-instance-waiter".to_string())
            .spawn(move || {
                let wake = wake_addr as HANDLE;
                let stop = stop_addr as HANDLE;
                let handles = [wake, stop];
                loop {
                    // NOTE: the guard owns both handles; it only closes them
                    // after joining this thread.
                    let r =
                        WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE);
                    if r == WAIT_OBJECT_0 {
                        logging::log(
                            "instance.wake",
                            &format!(
                                "wake event signaled -> DesktopEvent::SecondInstance; event={}",
                                names_for_thread.wake_event
                            ),
                        );
                        // Unbounded mpsc send: never blocks the waiter on UI.
                        let _ = tx_clone.send(DesktopEvent::SecondInstance);
                    } else if r == WAIT_OBJECT_0 + 1 {
                        break;
                    } else {
                        logging::log(
                            "instance.waiter",
                            &format!("WaitForMultipleObjects returned {r}; waiter stopping"),
                        );
                        break;
                    }
                }
            });

        match spawn {
            Ok(handle) => {
                logging::log(
                    "instance.owner",
                    &format!(
                        "mutex={} + event={} acquired; waiter thread started",
                        names.mutex, names.wake_event
                    ),
                );
                InstanceAcquire::Owner(InstanceGuard {
                    names: names.clone(),
                    mutex: mutex as isize,
                    wake_event: wake_event as isize,
                    stop_event: stop_event as isize,
                    waiter: Some(handle),
                    active: true,
                    fallback_reason: None,
                })
            }
            Err(e) => {
                // No waiter: the event would never be consumed. Close both
                // events, keep the mutex so duplicates still exit; wake is off.
                CloseHandle(wake_event);
                CloseHandle(stop_event);
                let reason = format!("启动单实例唤醒线程失败：{e}");
                logging::log(
                    "instance.owner",
                    &format!(
                        "mutex={} acquired, but waiter thread spawn failed ({e}); wake disabled",
                        names.mutex
                    ),
                );
                InstanceAcquire::Owner(InstanceGuard {
                    names: names.clone(),
                    mutex: mutex as isize,
                    wake_event: 0,
                    stop_event: 0,
                    waiter: None,
                    active: true,
                    fallback_reason: Some(reason),
                })
            }
        }
    }
}

fn describe_wake(res: &Result<(), String>) -> String {
    match res {
        Ok(()) => "SetEvent OK".to_string(),
        Err(e) => format!("FAILED({e})"),
    }
}

/// Signal the named wake event. The owner may still be creating the event right
/// after creating the mutex, so retry for up to ~250 ms (short, bounded).
fn wake_owner(event_name: &[u16]) -> Result<(), String> {
    const ATTEMPTS: u32 = 26;
    const RETRY_MS: u64 = 10;
    let mut last_err: u32 = 0;
    for attempt in 0..ATTEMPTS {
        unsafe {
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event_name.as_ptr());
            if !ev.is_null() {
                let ok = SetEvent(ev);
                let err = GetLastError();
                CloseHandle(ev);
                return if ok != 0 {
                    Ok(())
                } else {
                    Err(format!("SetEvent 失败（Win32 错误 {err}）"))
                };
            }
            last_err = GetLastError();
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(Duration::from_millis(RETRY_MS));
        }
    }
    Err(format!(
        "OpenEventW 失败（Win32 错误 {last_err}；已重试 {ATTEMPTS} 次）"
    ))
}

/// Convenience: the production names as a tuple, for log lines without touching
/// any registry or file.
pub fn production_names_summary() -> (&'static str, &'static str) {
    (DEFAULT_INSTANCE_MUTEX, DEFAULT_INSTANCE_EVENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{desktop_channel, drain_events};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static NEXT: AtomicU64 = AtomicU64::new(1);
    static SERIAL: OnceLock<std::sync::Mutex<()>> = OnceLock::new();

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn test_names(tag: &str) -> InstanceNames {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // Core puts this under `Local\GraceVault.Test.<tag>.{SingleInstance,SecondLaunch}.v1`
        // — never the production names.
        let names = test_instance_names(&format!("b4-{}-{}-{}", std::process::id(), tag, n));
        assert_ne!(names.mutex, DEFAULT_INSTANCE_MUTEX);
        assert_ne!(names.wake_event, DEFAULT_INSTANCE_EVENT);
        assert!(names.mutex.contains(".Test."));
        names
    }

    fn recv_second_instance(rx: &super::super::DesktopEventReceiver) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            for ev in drain_events(rx) {
                if ev == DesktopEvent::SecondInstance {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn second_acquire_in_same_process_is_duplicate_and_wakes_owner() {
        let _serial = serial();
        let names = test_names("basic");
        let (tx, rx) = desktop_channel();

        let guard = match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("first acquire must be Owner"),
        };
        assert!(guard.is_owner(), "first instance must hold the mutex");
        assert!(guard.wake_enabled(), "waiter + events must be active");
        assert_eq!(guard.names(), &names);
        assert!(guard.fallback_reason().is_none());

        // Second acquire in the same process: Duplicate + wake the owner.
        match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Duplicate => {}
            InstanceAcquire::Owner(_) => panic!("second acquire must be Duplicate"),
        }
        assert!(
            recv_second_instance(&rx),
            "owner waiter must emit SecondInstance after the duplicate's SetEvent"
        );

        drop(guard);
        // Mutex released by Drop -> a fresh acquire becomes the new owner.
        let guard2 = match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("acquire after owner Drop must be Owner"),
        };
        assert!(guard2.is_owner());
        assert!(guard2.wake_enabled());
        drop(guard2);
    }

    #[test]
    fn duplicate_of_dropped_owner_does_not_leave_wake_events_behind() {
        let _serial = serial();
        let names = test_names("stale-wake");
        let (tx, rx) = desktop_channel();
        let g = match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("expected Owner"),
        };
        drop(g);
        // No SecondInstance should arrive from a guard that is gone.
        std::thread::sleep(Duration::from_millis(80));
        assert!(drain_events(&rx).is_empty());
        // A new owner can be acquired and woken normally.
        let g2 = match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("expected Owner after Drop"),
        };
        match acquire_or_wake_named(&tx, &names) {
            InstanceAcquire::Duplicate => {}
            InstanceAcquire::Owner(_) => panic!("expected Duplicate"),
        }
        assert!(recv_second_instance(&rx));
        drop(g2);
    }

    #[test]
    fn independent_namespaces_do_not_interfere() {
        let _serial = serial();
        let names_a = test_names("ns-a");
        let names_b = test_names("ns-b");
        let (tx_a, rx_a) = desktop_channel();
        let (tx_b, rx_b) = desktop_channel();
        let guard_a = match acquire_or_wake_named(&tx_a, &names_a) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("A must be Owner"),
        };
        let guard_b = match acquire_or_wake_named(&tx_b, &names_b) {
            InstanceAcquire::Owner(g) => g,
            InstanceAcquire::Duplicate => panic!("B must be Owner"),
        };
        // Waking B must not wake A.
        match acquire_or_wake_named(&tx_b, &names_b) {
            InstanceAcquire::Duplicate => {}
            InstanceAcquire::Owner(_) => panic!("B second must be Duplicate"),
        }
        assert!(recv_second_instance(&rx_b));
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            drain_events(&rx_a).is_empty(),
            "namespace A must not receive B's wake"
        );
        // And A is still a Duplicate for any further launch.
        match acquire_or_wake_named(&tx_a, &names_a) {
            InstanceAcquire::Duplicate => {}
            InstanceAcquire::Owner(_) => panic!("A must still be owned"),
        }
        assert!(recv_second_instance(&rx_a));
        drop(guard_a);
        drop(guard_b);
    }

    #[test]
    fn names_are_injectable_and_never_production() {
        let names = test_names("names");
        assert!(names.mutex.starts_with(r"Local\GraceVault.Test."));
        assert!(names.wake_event.starts_with(r"Local\GraceVault.Test."));
        assert!(names.mutex.ends_with(".SingleInstance.v1"));
        assert!(names.wake_event.ends_with(".SecondLaunch.v1"));
        // Production defaults are still exposed for main.rs.
        let prod = default_instance_names();
        assert_eq!(prod.mutex, DEFAULT_INSTANCE_MUTEX);
        assert_eq!(prod.wake_event, DEFAULT_INSTANCE_EVENT);
        assert_eq!(production_names_summary().0, DEFAULT_INSTANCE_MUTEX);
    }
}

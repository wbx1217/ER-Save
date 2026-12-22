//! Injectable clock.
//!
//! `storage` and the service layer must never call `Utc::now()` directly: the
//! 30-day recycle boundary, retry timers and snapshot timestamps all need fake
//! time in tests and deterministic replay in failure-injection tests.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch (UTC). Implementations are thread-safe.
pub trait Clock: Send + Sync {
    fn now_secs(&self) -> i64;

    /// Nanoseconds since the Unix epoch, used only to build unique blob ids.
    fn now_nanos(&self) -> i128 {
        i128::from(self.now_secs()) * 1_000_000_000
    }

    /// Milliseconds since the Unix epoch. The service layer uses this for the
    /// 1.5s manual-save cooldown so tests can advance fake time without sleeping.
    fn now_millis(&self) -> i64 {
        self.now_secs().saturating_mul(1_000)
    }
}

/// Real system clock (production).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    fn now_nanos(&self) -> i128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i128::from(d.as_secs()) * 1_000_000_000 + i128::from(d.subsec_nanos()))
            .unwrap_or(0)
    }

    fn now_millis(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// Manually controlled clock for tests. `set`/`advance` are intentionally
/// explicit so a test can prove the exact boundary (`T0 + 30d - 1s` vs `+30d`).
#[derive(Debug, Clone)]
pub struct FakeClock {
    /// Milliseconds since the epoch.
    now_ms: Arc<AtomicI64>,
}

impl FakeClock {
    pub fn new(secs: i64) -> Self {
        Self {
            now_ms: Arc::new(AtomicI64::new(secs.saturating_mul(1_000))),
        }
    }

    pub fn set(&self, secs: i64) {
        self.now_ms
            .store(secs.saturating_mul(1_000), Ordering::SeqCst);
    }

    pub fn advance(&self, secs: i64) {
        self.now_ms
            .fetch_add(secs.saturating_mul(1_000), Ordering::SeqCst);
    }

    pub fn set_millis(&self, millis: i64) {
        self.now_ms.store(millis, Ordering::SeqCst);
    }

    pub fn advance_millis(&self, millis: i64) {
        self.now_ms.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_secs(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst).div_euclid(1_000)
    }

    fn now_nanos(&self) -> i128 {
        // Nanos are only used to disambiguate blob ids; millisecond precision is
        // deterministic and enough (the storage layer also appends a counter).
        i128::from(self.now_ms.load(Ordering::SeqCst)) * 1_000_000
    }

    fn now_millis(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn now_secs(&self) -> i64 {
        (**self).now_secs()
    }

    fn now_nanos(&self) -> i128 {
        (**self).now_nanos()
    }

    fn now_millis(&self) -> i64 {
        (**self).now_millis()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_advances_deterministically() {
        let c = FakeClock::new(1_000);
        assert_eq!(c.now_secs(), 1_000);
        assert_eq!(c.now_millis(), 1_000_000);
        c.set(2_000_000);
        c.advance(86_400);
        assert_eq!(c.now_secs(), 2_086_400);
        assert_eq!(c.now_nanos(), 2_086_400_000_000_000);
        c.advance_millis(1_500);
        assert_eq!(c.now_millis(), 2_086_401_500);
        assert_eq!(c.now_secs(), 2_086_401);
    }

    #[test]
    fn fake_clock_subsecond_advance_does_not_skip_seconds() {
        let c = FakeClock::new(100);
        c.advance_millis(999);
        assert_eq!(c.now_secs(), 100);
        c.advance_millis(1);
        assert_eq!(c.now_secs(), 101);
    }
}

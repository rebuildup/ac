//! Clock abstraction: local wall time vs `AtCoder` server time (C-02).
//!
//! Contest start/end detection must follow the server clock, not the
//! possibly-skewed local clock. The network layer (#19) measures the
//! offset and hands a sample to [`crate::registry::SessionRegistry`],
//! which swaps in a [`SyncedClock`]; until then sessions run on
//! [`LocalClock`].

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Source of "now" for lifecycle timestamps and schedule decisions.
pub trait Clock: Send + Sync {
    /// Returns the current time on this clock.
    fn now(&self) -> SystemTime;

    /// Returns the unsynced local time this clock is based on. Server
    /// sync measurements ([`ClockSync::from_sample`]) must pair the
    /// server timestamp with this value, not with [`Clock::now`], so a
    /// re-sync while already synced measures against real local time.
    /// Clocks that are not server-shifted can use the default.
    fn local_now(&self) -> SystemTime {
        self.now()
    }
}

/// Wall-clock time of the local machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalClock;

impl Clock for LocalClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Signed offset between the `AtCoder` server clock and the local clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockOffset {
    magnitude: Duration,
    server_ahead: bool,
}

impl ClockOffset {
    /// Returns `true` when server and local clocks agree.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.magnitude.is_zero()
    }

    /// Absolute size of the offset.
    #[must_use]
    pub fn magnitude(&self) -> Duration {
        self.magnitude
    }

    /// `true` when the server clock is ahead of the local clock.
    #[must_use]
    pub fn server_ahead(&self) -> bool {
        self.server_ahead
    }
}

/// A measured server↔local clock offset.
///
/// Built from a single `(server_time, local_time)` sample; re-measure
/// periodically because both clocks drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSync {
    offset: ClockOffset,
}

impl ClockSync {
    /// Computes the offset from one paired sample.
    #[must_use]
    pub fn from_sample(server_time: SystemTime, local_time: SystemTime) -> Self {
        let offset = match server_time.duration_since(local_time) {
            Ok(magnitude) => ClockOffset {
                magnitude,
                server_ahead: true,
            },
            Err(err) => ClockOffset {
                magnitude: err.duration(),
                server_ahead: false,
            },
        };
        Self { offset }
    }

    /// The measured offset.
    #[must_use]
    pub fn offset(&self) -> ClockOffset {
        self.offset
    }

    /// Returns the server time corresponding to `local`.
    #[must_use]
    pub fn server_time(&self, local: SystemTime) -> SystemTime {
        if self.offset.server_ahead {
            local.checked_add(self.offset.magnitude).unwrap_or(local)
        } else {
            local.checked_sub(self.offset.magnitude).unwrap_or(local)
        }
    }
}

/// Clock that reports server-synced time by applying a [`ClockSync`]
/// offset to the local wall clock.
#[derive(Clone, Copy, Debug)]
pub struct SyncedClock {
    sync: ClockSync,
}

impl SyncedClock {
    /// Creates a synced clock from a measured offset.
    #[must_use]
    pub fn new(sync: ClockSync) -> Self {
        Self { sync }
    }

    /// The offset this clock applies.
    #[must_use]
    pub fn sync(&self) -> ClockSync {
        self.sync
    }
}

impl Clock for SyncedClock {
    fn now(&self) -> SystemTime {
        self.sync.server_time(LocalClock.now())
    }

    fn local_now(&self) -> SystemTime {
        LocalClock.now()
    }
}

/// Manually controlled clock for tests and embedded use.
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<SystemTime>,
}

impl ManualClock {
    /// Creates a clock fixed at `now`.
    #[must_use]
    pub fn new(now: SystemTime) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    /// Sets the current time.
    pub fn set(&self, now: SystemTime) {
        *self.lock() = now;
    }

    /// Moves the current time forward by `by`.
    pub fn advance(&self, by: Duration) {
        let current = *self.lock();
        // SystemTime overflow is unreachable in practice; keep the last
        // value rather than panicking inside a clock read path.
        if let Some(next) = current.checked_add(by) {
            *self.lock() = next;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SystemTime> {
        self.now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> SystemTime {
        *self.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_applies_in_both_directions() {
        let local = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);

        let ahead = ClockSync::from_sample(local + Duration::from_secs(30), local);
        assert!(ahead.offset().server_ahead());
        assert_eq!(ahead.offset().magnitude(), Duration::from_secs(30));
        assert_eq!(
            ahead.server_time(local + Duration::from_secs(10)),
            local + Duration::from_secs(40)
        );

        let behind = ClockSync::from_sample(local - Duration::from_secs(5), local);
        assert!(!behind.offset().server_ahead());
        assert_eq!(
            behind.server_time(local + Duration::from_secs(10)),
            local + Duration::from_secs(5)
        );
    }

    #[test]
    fn identical_sample_is_zero_offset() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(42);
        let sync = ClockSync::from_sample(t, t);
        assert!(sync.offset().is_zero());
        assert_eq!(sync.server_time(t), t);
    }

    #[test]
    fn manual_clock_advances() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let clock = ManualClock::new(start);
        assert_eq!(clock.now(), start);
        clock.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), start + Duration::from_secs(5));
        clock.set(start);
        assert_eq!(clock.now(), start);
    }

    #[test]
    fn local_clock_returns_current_time() {
        let before = SystemTime::now();
        let now = LocalClock.now();
        assert!(now >= before);
    }
}

//! The current time, which tests can move with the application's travel helpers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned, ZonedArithmetic};

use crate::context::Context;

/// The current time in UTC.
///
/// The system's time, unless a test has [traveled](crate::Application::travel) to another.
///
/// Laravel Omega reads the time through it, for signed URLs and sessions, and your code should too,
/// so tests can move it rather than wait.
///
/// It's a [`Zoned`](crate::time::Zoned), from [`laravel::time`](crate::time),
/// which formats, compares and does calendar math:
///
/// ```
/// use laravel::time::ToSpan;
///
/// # fn example() -> Result<(), laravel::time::Error> {
/// let next_week = laravel::now().checked_add(1.week())?;
/// let today = laravel::now().strftime("%B %-d").to_string();
/// # Ok(())
/// # }
/// ```
///
/// # Panics
///
/// Panics outside of the application, such as in a task spawned without its
/// [`Context`], whose time a test can't move.
#[track_caller]
#[must_use]
pub fn now() -> Zoned {
    utc(Context::expect("laravel::now()").clock().now())
}

/// The application's time as an instant, for the framework's own expiry
/// checks, which need no timezone. Stores, sessions and configuration may be
/// used outside of the application, where it's the system's time.
pub fn system_now() -> SystemTime {
    Context::current().map_or_else(SystemTime::now, |context| context.clock().now())
}

/// A lifetime as an exact duration from now, on the application's clock. Calendar units count
/// in UTC; a negative lifetime is zero, and one too long to represent is the longest duration.
pub fn exact_duration(lifetime: impl Into<ZonedArithmetic>) -> Duration {
    let now = utc(system_now());
    let Ok(later) = now.checked_add(lifetime) else {
        return Duration::MAX;
    };

    Duration::try_from(later.timestamp().duration_since(now.timestamp())).unwrap_or(Duration::ZERO)
}

fn utc(time: SystemTime) -> Zoned {
    Timestamp::try_from(time)
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned(TimeZone::UTC)
}

/// An application's clock: the system's, or a time a test stopped it at.
#[derive(Debug, Default)]
pub struct Clock {
    /// Nanoseconds since the Unix epoch, or `0` for the system's time. An
    /// atomic, rather than a lock, since every request reads it.
    stopped_at: AtomicU64,
}

impl Clock {
    pub(crate) fn now(&self) -> SystemTime {
        match self.stopped_at.load(Ordering::Relaxed) {
            0 => SystemTime::now(),
            nanos => UNIX_EPOCH + Duration::from_nanos(nanos),
        }
    }

    /// Stop the clock at a time, or start it again with `None`.
    ///
    /// # Panics
    ///
    /// Panics for a time before 1970, or after 2554.
    #[track_caller]
    pub(crate) fn stop_at(&self, time: Option<SystemTime>) {
        // Match outside the closure so panics report the caller's location...
        let since_epoch = time.map(|time| {
            time.duration_since(UNIX_EPOCH)
                .map(|since| u64::try_from(since.as_nanos()))
        });
        let nanos = match since_epoch {
            None => 0,
            Some(Ok(Ok(nanos))) if nanos > 0 => nanos,
            Some(_) => panic!("tests can only travel to times between 1970 and 2554"),
        };

        self.stopped_at.store(nanos, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_is_the_systems_until_its_stopped() {
        let clock = Clock::default();
        let before = SystemTime::now();
        assert!(clock.now() >= before);

        let stopped = UNIX_EPOCH + Duration::from_secs(1_000_000);
        clock.stop_at(Some(stopped));
        assert_eq!(clock.now(), stopped);

        clock.stop_at(None);
        assert!(clock.now() >= before);
    }

    #[test]
    #[should_panic(expected = "`laravel::now()` can only be used inside the application")]
    fn outside_the_application_there_is_no_time() {
        let _ = now();
    }
}

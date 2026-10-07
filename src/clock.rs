//! The current time, which tests can move: PHP Laravel's `now()` and its
//! `travel` helpers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

use crate::context::Context;

/// The current time, in the application's timezone (`APP_TIMEZONE`), like
/// PHP Laravel's `now()`: the system's time, unless a test has
/// [traveled](crate::Application::travel) to another. Laravel Omega reads the
/// time through it, for signed URLs and sessions, and your code should too,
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
/// Outside the application, such as in a task spawned without its
/// [`Context`], it's the system's time, in UTC.
pub fn now() -> Zoned {
    let zone = Context::current().map_or(TimeZone::UTC, |context| context.config().app.timezone.zone().clone());

    Timestamp::try_from(system_now())
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned(zone)
}

/// The application's time as an instant, for the framework's own expiry
/// checks, which need no timezone.
pub(crate) fn system_now() -> SystemTime {
    Context::current().map_or_else(SystemTime::now, |context| context.clock().now())
}

/// An application's clock: the system's, or a time a test stopped it at.
#[derive(Debug, Default)]
pub(crate) struct Clock {
    /// Nanoseconds since the Unix epoch, or `0` for the system's time. An
    /// atomic, rather than a lock, since every request reads it.
    stopped_at: AtomicU64,
}

impl Clock {
    /// The time a test stopped the clock at, or `None` for the system's.
    pub(crate) fn stopped_at(&self) -> Option<SystemTime> {
        match self.stopped_at.load(Ordering::Relaxed) {
            0 => None,
            nanos => Some(UNIX_EPOCH + Duration::from_nanos(nanos)),
        }
    }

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
        // A `match`, not `map_or`: a panic in a closure reports the
        // closure's location, not the caller's.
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
    fn outside_the_application_its_the_systems_time_in_utc() {
        let before = Timestamp::now();
        let now = now();

        assert!(now.timestamp() >= before);
        assert_eq!(now.time_zone(), &TimeZone::UTC);
    }
}

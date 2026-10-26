use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned, ZonedArithmetic};

use crate::context::Context;

/// The current time in UTC.
///
/// It's the system's time, unless a test has [traveled](crate::Application::travel) to another.
///
/// Laravel Omega reads the time through `now` for signed URLs and sessions. Your code should too,
/// so tests can move the time rather than wait.
///
/// The result is a [`Zoned`](crate::time::Zoned), from [`laravel::time`](crate::time),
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
/// [`Context`]. A test can't move the time in such a task.
#[track_caller]
#[must_use]
pub fn now() -> Zoned {
    utc(Context::expect("laravel::now()").clock().now())
}

pub fn system_now() -> SystemTime {
    Context::current().map_or_else(SystemTime::now, |context| context.clock().now())
}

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

#[derive(Debug, Default)]
pub struct Clock {
    // Nanoseconds since the epoch plus one, so `0` means running and the clock can stop at the epoch...
    stopped_at: AtomicU64,
}

impl Clock {
    pub(crate) fn now(&self) -> SystemTime {
        match self.stopped_at.load(Ordering::Relaxed) {
            0 => SystemTime::now(),
            stored => UNIX_EPOCH + Duration::from_nanos(stored - 1),
        }
    }

    #[track_caller]
    pub(crate) fn stop_at(&self, time: Option<Timestamp>) {
        let stored = match time {
            None => 0,
            Some(time) => match u64::try_from(time.as_nanosecond())
                .ok()
                .and_then(|nanos| nanos.checked_add(1))
            {
                Some(stored) => stored,
                None => panic!("tests can only travel to times between 1970 and 2554, not {time}"),
            },
        };

        self.stopped_at.store(stored, Ordering::Relaxed);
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

        let stopped = Timestamp::from_second(1_000_000).unwrap();
        clock.stop_at(Some(stopped));
        assert_eq!(clock.now(), SystemTime::from(stopped));

        clock.stop_at(None);
        assert!(clock.now() >= before);
    }

    #[test]
    #[should_panic(expected = "`laravel::now()` can only be used inside the application")]
    fn outside_the_application_there_is_no_time() {
        let _ = now();
    }
}

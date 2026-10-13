use std::sync::Arc;
use std::time::Duration;

use jiff::ZonedArithmetic;

use super::Error;
use crate::cache::exact_duration;

/// How long to wait between a request's attempts: the same delay each time, from a span such
/// as `100.milliseconds()` or a `std::time::Duration`, or a growing one.
///
/// ```
/// use laravel::http::client::Backoff;
/// use laravel::time::ToSpan;
///
/// let fixed = Backoff::from(100.milliseconds());
/// let growing = Backoff::exponential(100.milliseconds()); // 100ms, 200ms, 400ms...
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    exponential: bool,
}

impl Backoff {
    /// Wait `base` after the first attempt, then double the wait after each one.
    pub fn exponential(base: impl Into<ZonedArithmetic>) -> Self {
        Self {
            base: exact_duration(base),
            exponential: true,
        }
    }

    /// The wait after the given attempt, counting from 1.
    pub(super) fn delay(self, attempt: u32) -> Duration {
        if !self.exponential {
            return self.base;
        }

        let factor = 2_u32.saturating_pow(attempt.saturating_sub(1));
        self.base.saturating_mul(factor)
    }
}

/// The same wait after every attempt.
impl<T: Into<ZonedArithmetic>> From<T> for Backoff {
    fn from(base: T) -> Self {
        Self {
            base: exact_duration(base),
            exponential: false,
        }
    }
}

/// A request's attempts, and the wait between them.
#[derive(Debug, Clone, Copy)]
pub(super) struct Retry {
    pub(super) times: u32,
    pub(super) backoff: Backoff,
}

/// Decides whether a failed attempt is retried, given its error and number.
pub(super) type RetryWhen = Arc<dyn Fn(&Error, u32) -> bool + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::ToSpan;

    #[test]
    fn a_fixed_backoff_waits_the_same_each_time() {
        let backoff = Backoff::from(Duration::from_millis(100));

        assert_eq!(backoff.delay(1), Duration::from_millis(100));
        assert_eq!(backoff.delay(5), Duration::from_millis(100));
        assert_eq!(Backoff::from(2.seconds()).delay(3), Duration::from_secs(2));
    }

    #[test]
    fn an_exponential_backoff_doubles_and_saturates() {
        let backoff = Backoff::exponential(Duration::from_millis(100));

        assert_eq!(backoff.delay(1), Duration::from_millis(100));
        assert_eq!(backoff.delay(2), Duration::from_millis(200));
        assert_eq!(backoff.delay(4), Duration::from_millis(800));
        assert_eq!(backoff.delay(u32::MAX), Duration::from_millis(100) * u32::MAX);
    }
}

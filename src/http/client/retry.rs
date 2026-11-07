use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::{HeaderMap, StatusCode, header};
use jiff::{Timestamp, ZonedArithmetic};

use super::Error;
use crate::clock::exact_duration;

/// How long to wait between a request's attempts: the same wait each time, from a span such as
/// `100.milliseconds()`, or one that doubles with [`exponential`](Self::exponential). Add
/// [`jitter`](Self::jitter) so clients that failed together don't retry together.
///
/// ```
/// use laravel::http::client::Backoff;
/// use laravel::time::ToSpan;
///
/// let fixed = Backoff::from(100.milliseconds());
/// let growing = Backoff::exponential(100.milliseconds()); // 100ms, 200ms, 400ms...
/// let spread = Backoff::exponential(100.milliseconds()).jitter(); // 75-125ms, 150-250ms...
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    exponential: bool,
    jitter: bool,
}

impl Backoff {
    /// Wait `base` after the first attempt, then double the wait after each one.
    pub fn exponential(base: impl Into<ZonedArithmetic>) -> Self {
        Self {
            base: exact_duration(base),
            exponential: true,
            jitter: false,
        }
    }

    /// Wait a random amount within 25% of each delay, either way: a 100 millisecond delay
    /// becomes a wait between 75 and 125 milliseconds.
    #[must_use]
    pub fn jitter(mut self) -> Self {
        self.jitter = true;
        self
    }

    pub(super) fn delay(self, attempt: u32) -> Duration {
        // Jitter only spreads retries out, so without a random source the delay stays exact...
        let fraction = getrandom::u32().map_or(0.5, |random| f64::from(random) / f64::from(u32::MAX));

        self.delay_with(attempt, fraction)
    }

    /// The delay after `attempt`, spread by `fraction`, from 0 to 1, when jittered.
    fn delay_with(self, attempt: u32, fraction: f64) -> Duration {
        let delay = if self.exponential {
            self.base
                .saturating_mul(2_u32.saturating_pow(attempt.saturating_sub(1)))
        } else {
            self.base
        };
        if !self.jitter {
            return delay;
        }

        Duration::try_from_secs_f64(delay.as_secs_f64() * (0.75 + fraction * 0.5)).unwrap_or(delay)
    }
}

/// The same wait after every attempt.
impl<T: Into<ZonedArithmetic>> From<T> for Backoff {
    fn from(base: T) -> Self {
        Self {
            base: exact_duration(base),
            exponential: false,
            jitter: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Retry {
    pub(super) times: u32,
    pub(super) backoff: Backoff,
}

pub(super) type RetryWhen = Arc<dyn Fn(&Error, u32) -> bool + Send + Sync>;

/// How long a `429` or `503` response asks clients to wait, from its `Retry-After` header: a
/// number of seconds, or an HTTP date.
pub(super) fn retry_after(status: StatusCode, headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    if status != StatusCode::TOO_MANY_REQUESTS && status != StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }

    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let date = jiff::fmt::rfc2822::DateTimeParser::new().parse_timestamp(value).ok()?;

    Some(Duration::try_from(date.duration_since(Timestamp::try_from(now).ok()?)).unwrap_or(Duration::ZERO))
}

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

    #[test]
    fn jitter_spreads_each_delay_within_a_quarter_either_way() {
        let backoff = Backoff::exponential(Duration::from_millis(100)).jitter();

        assert_eq!(backoff.delay_with(1, 0.0), Duration::from_millis(75));
        assert_eq!(backoff.delay_with(1, 1.0), Duration::from_millis(125));
        assert_eq!(backoff.delay_with(3, 0.5), Duration::from_millis(400));
        assert_eq!(Backoff::from(Duration::MAX).jitter().delay_with(1, 1.0), Duration::MAX);
        assert!((Duration::from_millis(150)..=Duration::from_millis(250)).contains(&backoff.delay(2)));
    }

    #[test]
    fn retry_after_reads_seconds_or_a_date_on_429_and_503() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_445_412_480);
        let headers = |value: &str| HeaderMap::from_iter([(header::RETRY_AFTER, value.parse().unwrap())]);
        let date = |value: &str| retry_after(StatusCode::SERVICE_UNAVAILABLE, &headers(value), now);

        assert_eq!(
            retry_after(StatusCode::TOO_MANY_REQUESTS, &headers("7"), now),
            Some(Duration::from_secs(7))
        );
        assert_eq!(date("Wed, 21 Oct 2015 07:28:30 GMT"), Some(Duration::from_secs(30)));
        assert_eq!(date("Wed, 21 Oct 2015 07:27:00 GMT"), Some(Duration::ZERO));
        assert_eq!(retry_after(StatusCode::INTERNAL_SERVER_ERROR, &headers("7"), now), None);
        assert_eq!(retry_after(StatusCode::TOO_MANY_REQUESTS, &headers("soon"), now), None);
    }
}

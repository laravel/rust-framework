//! How long a cached value is kept.

use std::time::Duration;

use jiff::{SignedDuration, Span, Timestamp, Zoned};

use crate::clock::{now, system_now};
use crate::error::Result;

/// How long a value is kept: a [`Duration`], a [`Span`] such as
/// `10.minutes()` or a time it expires at, such as
/// `laravel::now().checked_add(1.day())?`.
///
/// ```no_run
/// use std::time::Duration;
///
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// laravel::cache::put("a", &1, Duration::from_secs(60)).await?;
/// laravel::cache::put("b", &2, 10.minutes()).await?;
/// laravel::cache::put("c", &3, laravel::now().checked_add(1.day())?).await?;
/// # Ok(())
/// # }
/// ```
///
/// Spans and times are measured from [`laravel::now`](crate::now), so they
/// move with tests' time travel, and calendar units such as days follow
/// the application's timezone. A value with no time left is forgotten
/// rather than kept.
#[derive(Debug, Clone)]
pub struct Ttl(Repr);

#[derive(Debug, Clone)]
enum Repr {
    For(SignedDuration),
    Span(Span),
    Until(Timestamp),
}

impl Ttl {
    /// The time left, or `None` when there's none.
    pub(crate) fn remaining(&self) -> Result<Option<Duration>> {
        let remaining = match &self.0 {
            Repr::For(duration) => *duration,
            Repr::Span(span) => {
                let now = now();
                now.checked_add(*span)?.timestamp().duration_since(now.timestamp())
            }
            Repr::Until(expires) => expires.duration_since(Timestamp::try_from(system_now())?),
        };

        Ok(Duration::try_from(remaining)
            .ok()
            .filter(|remaining| !remaining.is_zero()))
    }
}

impl From<Duration> for Ttl {
    fn from(duration: Duration) -> Self {
        Self(Repr::For(
            SignedDuration::try_from(duration).unwrap_or(SignedDuration::MAX),
        ))
    }
}

impl From<SignedDuration> for Ttl {
    fn from(duration: SignedDuration) -> Self {
        Self(Repr::For(duration))
    }
}

impl From<Span> for Ttl {
    fn from(span: Span) -> Self {
        Self(Repr::Span(span))
    }
}

impl From<Timestamp> for Ttl {
    fn from(expires: Timestamp) -> Self {
        Self(Repr::Until(expires))
    }
}

impl From<Zoned> for Ttl {
    fn from(expires: Zoned) -> Self {
        Self(Repr::Until(expires.timestamp()))
    }
}

impl From<&Zoned> for Ttl {
    fn from(expires: &Zoned) -> Self {
        Self(Repr::Until(expires.timestamp()))
    }
}

#[cfg(test)]
mod tests {
    use jiff::ToSpan;

    use super::*;

    #[test]
    fn durations_are_kept_as_they_are() {
        assert_eq!(
            Ttl::from(Duration::from_secs(60)).remaining().unwrap(),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn spans_are_measured_from_now() {
        let remaining = Ttl::from(10.minutes()).remaining().unwrap().unwrap();

        assert_eq!(remaining, Duration::from_secs(600));
    }

    #[test]
    fn times_in_the_past_leave_no_time() {
        assert_eq!(Ttl::from(Timestamp::UNIX_EPOCH).remaining().unwrap(), None);
        assert_eq!(Ttl::from(SignedDuration::from_secs(-5)).remaining().unwrap(), None);
        assert_eq!(Ttl::from(Duration::ZERO).remaining().unwrap(), None);
    }
}

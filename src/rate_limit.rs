//! Rate limits for your own code, such as how many messages a user may send a minute or how many
//! times someone may guess a password.
//!
//! [`attempt`] counts an attempt for a key and says whether it was within a [`Limit`]. [`check`],
//! [`hit`], and [`clear`] split that into steps, for counting only some attempts. Counts live in
//! the default cache store. To limit requests to a route, use the
//! [`Throttle`](crate::http::middleware::Throttle) middleware. See the
//! [rate limiting guide](https://github.com/laravel/rust-framework/blob/1.x/docs/rate-limiting.md).
//!
//! ```no_run
//! use laravel::rate_limit::{self, Limit};
//!
//! # async fn send(user_id: u64) -> laravel::Result<()> {
//! let quota = rate_limit::attempt(&format!("messages:{user_id}"), Limit::per_minute(5)).await??;
//! # Ok(()) }
//! ```
//!
//! A limit allows at most its attempts within any span of its length, as a sliding window does: a
//! key may use all 60 attempts of a limit of 60 a minute at once, then gets each one back a minute
//! after it was made. A key that uses up `Limit::per_hour(1)` gets its next attempt exactly an hour
//! later. Attempts close together may count up to a sixtieth of the span longer, and up to the
//! skew longer when a server's clock is ahead of the others. An attempt over
//! the limit doesn't count, so retrying doesn't make the wait longer.
//!
//! A key may be any string. The same key with different limits has separate counts.
//!
//! Limits need a store that can [compare and swap](crate::cache::Store::compare_and_swap), as
//! the memory, database, and Redis stores can.

use std::time::{Duration, UNIX_EPOCH};

use http::{HeaderMap, HeaderValue};
use jiff::ZonedDateTimeArithmetic;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::cache;
use crate::exceptions::Status;
use crate::time::ExactDuration;

/// A number of attempts allowed within a span of time, such as 60 a minute.
///
/// ```
/// use laravel::rate_limit::Limit;
/// use laravel::time::ToSpan;
///
/// const LOGIN: Limit = Limit::per_minute(5);
///
/// let exports = Limit::per(100, 5.minutes());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Limit {
    max: u32,
    millis: u64,
}

impl Limit {
    /// `max` attempts a second.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub const fn per_second(max: u32) -> Self {
        Self::new(max, 1_000)
    }

    /// `max` attempts a minute.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub const fn per_minute(max: u32) -> Self {
        Self::new(max, 60 * 1_000)
    }

    /// `max` attempts an hour.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub const fn per_hour(max: u32) -> Self {
        Self::new(max, 60 * 60 * 1_000)
    }

    /// `max` attempts a day.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero.
    #[must_use]
    #[track_caller]
    pub const fn per_day(max: u32) -> Self {
        Self::new(max, 24 * 60 * 60 * 1_000)
    }

    /// `max` attempts within a span, such as `5.minutes()`.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero, or the span is shorter than a millisecond.
    #[must_use]
    #[track_caller]
    pub fn per(max: u32, span: impl Into<ZonedDateTimeArithmetic>) -> Self {
        let millis = crate::clock::exact_duration(span).as_millis();

        Self::new(max, u64::try_from(millis).unwrap_or(u64::MAX))
    }

    #[track_caller]
    const fn new(max: u32, millis: u64) -> Self {
        assert!(max > 0, "a rate limit must allow at least one attempt");
        assert!(millis > 0, "a rate limit's span must be at least a millisecond");

        Self { max, millis }
    }

    pub(crate) const fn max(self) -> u32 {
        self.max
    }

    pub(crate) const fn millis(self) -> u64 {
        self.millis
    }
}

/// What's left of a [`Limit`] after an attempt within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    limit: u32,
    remaining: u32,
}

impl Quota {
    /// The number of attempts the limit allows.
    #[must_use]
    pub const fn limit(&self) -> u32 {
        self.limit
    }

    /// The number of attempts left now.
    #[must_use]
    pub const fn remaining(&self) -> u32 {
        self.remaining
    }
}

/// The error for an attempt over a [`Limit`]. It responds with a `429 Too Many Requests` and the
/// `Retry-After`, `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and `X-RateLimit-Reset` headers.
/// `Retry-After` is the number of seconds until the next attempt is allowed, and
/// `X-RateLimit-Reset` is that time as a Unix timestamp.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status)]
#[error("Too Many Attempts.")]
#[status(429)]
pub struct TooManyAttempts {
    limit: u32,
    retry_after: Duration,
}

impl TooManyAttempts {
    /// The number of attempts the limit allows.
    #[must_use]
    pub const fn limit(&self) -> u32 {
        self.limit
    }

    /// How long until the limit allows the next attempt.
    #[must_use]
    pub fn retry_after(&self) -> ExactDuration {
        self.retry_after.into()
    }

    /// The headers of the error's response.
    pub(crate) fn headers(&self) -> HeaderMap {
        let seconds = self.retry_after.as_millis().div_ceil(1_000).max(1);
        let now = crate::clock::system_now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let reset = now.as_secs() + u64::try_from(seconds).unwrap_or(u64::MAX);

        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::RETRY_AFTER,
            HeaderValue::from(u64::try_from(seconds).unwrap_or(u64::MAX)),
        );
        headers.insert("x-ratelimit-limit", HeaderValue::from(self.limit));
        headers.insert("x-ratelimit-remaining", HeaderValue::from(0));
        headers.insert("x-ratelimit-reset", HeaderValue::from(reset));
        headers
    }
}

/// Count an attempt for the key if it's within the limit.
///
/// Returns the [`Quota`] left after the attempt, or [`TooManyAttempts`] without counting it. In a
/// handler, `??` turns an attempt over the limit into a `429` response:
///
/// ```no_run
/// use laravel::rate_limit::{self, Limit};
///
/// # async fn store() -> laravel::Result<&'static str> {
/// rate_limit::attempt("imports", Limit::per_hour(10)).await??;
/// # Ok("") }
/// ```
///
/// # Errors
///
/// Fails when the cache store can't be read or written, when it can't compare and swap, or with
/// a `500` when other attempts for the key keep changing the count after 100 tries.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn attempt(key: &str, limit: Limit) -> Result<Result<Quota, TooManyAttempts>> {
    Ok(Bucket::new(key, limit).take(Take::IfAllowed).await?.0)
}

/// Say whether an attempt for the key would be within the limit, without counting one.
///
/// Returns the [`Quota`] left now, or [`TooManyAttempts`]. Count the attempt later with [`hit`],
/// such as only when a login fails.
///
/// # Errors
///
/// Fails when the cache store can't be read.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn check(key: &str, limit: Limit) -> Result<Result<Quota, TooManyAttempts>> {
    Ok(Bucket::new(key, limit).take(Take::Never).await?.0)
}

/// Count an attempt for the key, whether or not it's within the limit.
///
/// # Errors
///
/// Fails when the cache store can't be read or written, when it can't compare and swap, or with
/// a `500` when other attempts for the key keep changing the count after 100 tries.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn hit(key: &str, limit: Limit) -> Result<()> {
    let _ = Bucket::new(key, limit).take(Take::Always).await?;

    Ok(())
}

/// Forget the key's attempts against this limit, such as after a successful login. The key's
/// counts for other limits stay.
///
/// # Errors
///
/// Fails when the cache store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn clear(key: &str, limit: Limit) -> Result<()> {
    cache::forget(&Bucket::new(key, limit).key).await?;

    Ok(())
}

/// How many times to read and swap a bucket before giving up, when other attempts keep changing it.
const TRIES: u32 = 100;

/// How many slots a bucket splits its span into. More slots wait less past the span after a burst,
/// and make each bucket's cached value longer.
const SLOTS: u64 = 60;

/// A key's bucket for a limit, which allows up to `max` attempts within any span of the limit's
/// length. The cache keeps the attempts of the last span in [`Slot`]s, as a sliding window does. A
/// key without a value has no attempts.
pub(crate) struct Bucket {
    key: String,
    rate: Rate,
}

/// An attempt that [`Bucket::attempt`] took, which [`give_back`](Self::give_back) can return.
pub(crate) struct Taken {
    bucket: Bucket,
    /// When the attempt counted, in nanoseconds since the Unix epoch.
    at: u64,
}

/// Whether reading a bucket takes an attempt from it.
#[derive(Clone, Copy)]
enum Take {
    /// Only when the attempt is within the limit, as [`attempt`] does.
    IfAllowed,
    /// Never, as [`check`] does.
    Never,
    /// Even when it's over the limit, as [`hit`] does.
    Always,
}

impl Bucket {
    pub(crate) fn new(key: &str, limit: Limit) -> Self {
        let hash = Sha256::digest(key.as_bytes());

        Self {
            key: format!(
                "rate_limit_window:{}:{}/{}",
                hex::encode(&hash[..16]),
                limit.max,
                limit.millis
            ),
            rate: Rate::of(limit),
        }
    }

    /// Take an attempt from the bucket when it's within the limit, and return it, so the caller
    /// can [give it back](Taken::give_back).
    pub(crate) async fn attempt(self) -> Result<Result<(Quota, Taken), TooManyAttempts>> {
        let (decision, at) = self.take(Take::IfAllowed).await?;

        Ok(decision.map(|quota| {
            let at = at.expect("an attempt within the limit is taken");

            (quota, Taken { bucket: self, at })
        }))
    }

    async fn take(&self, take: Take) -> Result<(Result<Quota, TooManyAttempts>, Option<u64>)> {
        let cache = cache::manager().default_store()?;

        for lost in 0..TRIES {
            let now = now();
            let stored = cache.get::<Vec<Slot>>(&self.key).await?;
            let window = self.rate.window(stored.as_deref().unwrap_or_default(), now);
            let decision = self.rate.decide(&window, now);
            let taken = match take {
                Take::IfAllowed => decision.is_ok(),
                Take::Never => false,
                Take::Always => true,
            };
            if !taken {
                let quota = self.rate.quota(&window);

                return Ok((decision.map(|()| quota).map_err(|wait| self.too_many(wait)), None));
            }

            let (window, at) = self.rate.after_taking(window, now);
            if self.swap(&cache, stored.as_deref(), &window, now).await? {
                let quota = self.rate.quota(&window);

                return Ok((decision.map(|()| quota).map_err(|wait| self.too_many(wait)), Some(at)));
            }
            back_off(lost).await;
        }

        Err(self.contended())
    }

    /// Store `window` in place of `stored`, unless another attempt changed the bucket meanwhile.
    async fn swap(
        &self,
        cache: &cache::Repository,
        stored: Option<&[Slot]>,
        window: &[Slot],
        now: u64,
    ) -> Result<bool> {
        let current = stored.map(serde_json::to_string).transpose()?;
        let expiry = window.last().map_or(now, |newest| self.rate.expiry(newest));

        cache
            .compare_and_swap(
                &self.key,
                current.as_deref(),
                serde_json::to_string(window)?,
                lifetime(expiry, now),
            )
            .await
    }

    fn too_many(&self, wait: u64) -> TooManyAttempts {
        TooManyAttempts {
            limit: self.rate.max,
            retry_after: Duration::from_nanos(wait),
        }
    }

    fn contended(&self) -> crate::Error {
        crate::error::fail(format!(
            "the rate limit `{}` kept changing while it was counted",
            self.key
        ))
    }
}

impl Taken {
    /// Give the attempt back, so it doesn't count.
    pub(crate) async fn give_back(&self) -> Result<()> {
        let bucket = &self.bucket;
        let cache = cache::manager().default_store()?;

        for lost in 0..TRIES {
            let now = now();
            let Some(stored) = cache.get::<Vec<Slot>>(&bucket.key).await? else {
                return Ok(());
            };
            let window = bucket.rate.window(&stored, now);
            let given_back = bucket.rate.after_giving_back(window, self.at);
            if bucket.swap(&cache, Some(&stored), &given_back, now).await? {
                return Ok(());
            }
            back_off(lost).await;
        }

        Err(bucket.contended())
    }
}

/// The attempts of one slot of a bucket: how many it holds, and the time of the latest one, in
/// nanoseconds since the Unix epoch. Each attempt counts until a span after its slot's latest
/// attempt, so no attempt counts for less than a span. The cache stores a slot as a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "(u32, u64)", into = "(u32, u64)")]
struct Slot {
    attempts: u32,
    latest: u64,
}

impl From<(u32, u64)> for Slot {
    fn from((attempts, latest): (u32, u64)) -> Self {
        Self { attempts, latest }
    }
}

impl From<Slot> for (u32, u64) {
    fn from(slot: Slot) -> Self {
        (slot.attempts, slot.latest)
    }
}

/// A limit's rate, in nanoseconds.
#[derive(Debug, Clone, Copy)]
struct Rate {
    max: u32,
    /// How long the limit counts each attempt.
    span: u64,
    /// How long one slot of the bucket lasts.
    slot: u64,
}

impl Rate {
    fn of(limit: Limit) -> Self {
        let span = limit.millis.saturating_mul(1_000_000);

        Self {
            max: limit.max,
            span,
            slot: (span / SLOTS).max(1),
        }
    }

    /// The slots of `stored` that still count at `now`, oldest first.
    fn window(self, stored: &[Slot], now: u64) -> Vec<Slot> {
        stored
            .iter()
            .copied()
            .filter(|slot| slot.attempts > 0 && self.expiry(slot) > now)
            .collect()
    }

    /// When the attempts of a slot stop counting.
    fn expiry(self, slot: &Slot) -> u64 {
        slot.latest.saturating_add(self.span)
    }

    /// The slot that holds the attempts at `time`.
    fn index(self, time: u64) -> u64 {
        time / self.slot
    }

    /// The window with one more attempt at `now`, and the time the attempt counts at. An attempt never
    /// lands before the newest slot's latest attempt, so the slots stay oldest first even when
    /// the clocks of two servers differ.
    fn after_taking(self, mut window: Vec<Slot>, now: u64) -> (Vec<Slot>, u64) {
        let at = window.last().map_or(now, |newest| newest.latest.max(now));
        match window.last_mut() {
            Some(newest) if self.index(newest.latest) == self.index(at) => {
                newest.attempts = newest.attempts.saturating_add(1);
                newest.latest = at;
            }
            _ => window.push(Slot {
                attempts: 1,
                latest: at,
            }),
        }

        (window, at)
    }

    /// The window without the attempt taken `at`. Its slot keeps its latest attempt, because a
    /// different attempt may have counted at the same time, so the slot's other attempts may count
    /// up to a slot longer.
    fn after_giving_back(self, mut window: Vec<Slot>, at: u64) -> Vec<Slot> {
        let Some(position) = window.iter().position(|slot| self.index(slot.latest) == self.index(at)) else {
            return window;
        };

        let slot = &mut window[position];
        slot.attempts = slot.attempts.saturating_sub(1);
        if slot.attempts == 0 {
            window.remove(position);
        }

        window
    }

    /// Whether an attempt now is within the limit, or else how many nanoseconds until one is.
    fn decide(self, window: &[Slot], now: u64) -> std::result::Result<(), u64> {
        let mut counted = Self::attempts(window);
        if counted < u64::from(self.max) {
            return Ok(());
        }

        for slot in window {
            counted -= u64::from(slot.attempts);
            if counted < u64::from(self.max) {
                return Err(self.expiry(slot) - now);
            }
        }

        unreachable!("a window over the limit holds an attempt")
    }

    /// The attempts left in a window.
    fn quota(self, window: &[Slot]) -> Quota {
        let left = u64::from(self.max).saturating_sub(Self::attempts(window));

        Quota {
            limit: self.max,
            remaining: u32::try_from(left).unwrap_or(u32::MAX),
        }
    }

    fn attempts(window: &[Slot]) -> u64 {
        window.iter().map(|slot| u64::from(slot.attempts)).sum()
    }
}

/// The current time, in nanoseconds since the Unix epoch.
fn now() -> u64 {
    let since_epoch = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    u64::try_from(since_epoch.as_nanos()).unwrap_or(u64::MAX)
}

/// Wait a random time before reading a bucket again after losing a swap, of up to a limit that
/// doubles with each loss to 64 milliseconds, so attempts that lost to the same swap don't all read
/// and swap again at once.
async fn back_off(lost: u32) {
    let mut bytes = [0; 8];
    let _ = getrandom::fill(&mut bytes);
    let longest = 1 << lost.min(6);

    tokio::time::sleep(Duration::from_millis(u64::from_le_bytes(bytes) % longest)).await;
}

/// How long the cache keeps a bucket: until its newest attempt stops counting, when it's no
/// different from a bucket without a value.
fn lifetime(expiry: u64, now: u64) -> Duration {
    Duration::from_nanos(expiry.saturating_sub(now)).max(Duration::from_millis(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000_000;

    /// Take an attempt at `now` when it's within the limit, and return the new window or the wait.
    fn take(rate: Rate, window: &[Slot], now: u64) -> std::result::Result<Vec<Slot>, u64> {
        let window = rate.window(window, now);
        rate.decide(&window, now)?;

        Ok(rate.after_taking(window, now).0)
    }

    /// Take attempts at `now` until one is over the limit, and return the window and the wait.
    fn burst(rate: Rate, mut window: Vec<Slot>, now: u64) -> (usize, Vec<Slot>, u64) {
        let mut allowed = 0;
        loop {
            match take(rate, &window, now) {
                Ok(taken) => {
                    window = taken;
                    allowed += 1;
                }
                Err(wait) => return (allowed, window, wait),
            }
        }
    }

    #[test]
    fn a_burst_of_the_limit_waits_a_whole_span() {
        let rate = Rate::of(Limit::per_minute(60));

        let (allowed, window, wait) = burst(rate, Vec::new(), 0);
        assert_eq!((allowed, wait), (60, 60 * SECOND));
        assert_eq!(rate.quota(&window).remaining, 0);

        let (allowed, window, _) = burst(rate, window, 59 * SECOND);
        assert_eq!(allowed, 0);

        let (allowed, _, _) = burst(rate, window, 60 * SECOND);
        assert_eq!(allowed, 60);
    }

    #[test]
    fn no_span_holds_more_than_the_limit() {
        let rate = Rate::of(Limit::per_minute(5));
        let mut window = Vec::new();
        let mut taken_at = Vec::new();

        for second in 0..300 {
            if let Ok(taken) = take(rate, &window, second * SECOND) {
                window = taken;
                taken_at.push(second);
            }
        }

        for (i, first) in taken_at.iter().enumerate() {
            let within = taken_at[i..].iter().filter(|at| **at < first + 60).count();
            assert!(within <= 5, "{within} attempts in the minute after {first}s");
        }
        assert_eq!(taken_at.len(), 25);
    }

    #[test]
    fn a_sixth_attempt_within_a_minute_waits_for_the_first() {
        let rate = Rate::of(Limit::per_minute(5));
        let mut window = Vec::new();
        for second in [0, 5, 10, 15, 20] {
            window = take(rate, &window, second * SECOND).expect("within the limit");
        }

        assert_eq!(take(rate, &window, 33 * SECOND), Err(27 * SECOND));
        assert_eq!(take(rate, &window, 59 * SECOND), Err(SECOND));
        assert!(take(rate, &window, 60 * SECOND).is_ok());
    }

    #[test]
    fn a_limit_of_one_waits_exactly_its_span() {
        let rate = Rate::of(Limit::per_hour(1));

        let (allowed, window, wait) = burst(rate, Vec::new(), 0);
        assert_eq!((allowed, wait), (1, 3_600 * SECOND));
        assert!(take(rate, &window, 3_600 * SECOND - 1).is_err());
        assert!(take(rate, &window, 3_600 * SECOND).is_ok());
    }

    #[test]
    fn limits_that_dont_divide_their_span_still_allow_exactly_the_limit() {
        for max in [3, 7, 1_000] {
            let rate = Rate::of(Limit::per_second(max));

            assert_eq!(burst(rate, Vec::new(), 0).0, max as usize, "per_second({max})");
        }
    }

    #[test]
    fn an_attempt_from_a_clock_behind_counts_at_the_newest_attempt() {
        let rate = Rate::of(Limit::per_second(14));
        let window = take(rate, &[], 10 * SECOND).expect("within the limit");

        let behind = take(rate, &window, 10 * SECOND - 20_000_000).expect("within the limit");
        assert_eq!(
            behind,
            vec![Slot {
                attempts: 2,
                latest: 10 * SECOND
            }]
        );
    }

    #[test]
    fn giving_back_keeps_the_latest_attempt_of_its_slot() {
        let rate = Rate::of(Limit::per_hour(100));
        let (window, _) = rate.after_taking(Vec::new(), 0);
        let (window, at) = rate.after_taking(window, 50 * SECOND);

        let given_back = rate.after_giving_back(window, at);
        assert_eq!(
            given_back,
            vec![Slot {
                attempts: 1,
                latest: 50 * SECOND
            }]
        );
    }

    #[test]
    fn giving_back_never_shortens_an_attempt_at_the_same_time() {
        let rate = Rate::of(Limit::per_minute(2));
        let (window, _) = rate.after_taking(Vec::new(), 0);
        let (window, at) = rate.after_taking(window, 500_000_000);
        let (window, _) = rate.after_taking(window, 500_000_000 - 1_000);

        let window = rate.after_giving_back(window, at);
        assert_eq!(
            window,
            vec![Slot {
                attempts: 2,
                latest: 500_000_000
            }]
        );
        assert!(take(rate, &window, 60 * SECOND).is_err());
        assert!(take(rate, &window, 60 * SECOND + 500_000_000).is_ok());
    }

    #[test]
    fn attempts_within_one_slot_never_exceed_the_limit_and_wait_at_most_a_slot_past_the_span() {
        let rate = Rate::of(Limit::per_minute(5));
        let step = 250_000_000;
        let mut window = Vec::new();
        let mut taken_at = Vec::new();

        for i in 0..2_400 {
            let now = i * step;
            match take(rate, &window, now) {
                Ok(taken) => {
                    window = taken;
                    taken_at.push(now);
                }
                Err(wait) => {
                    let oldest = taken_at[taken_at.len() - 5];
                    assert!(now + wait <= oldest + 60 * SECOND + rate.slot, "waits past a slot");
                }
            }
        }

        for (i, first) in taken_at.iter().enumerate() {
            let within = taken_at[i..].iter().filter(|at| **at < first + 60 * SECOND).count();
            assert!(within <= 5, "{within} attempts in the minute after {first}ns");
        }
        assert!(taken_at.len() >= 45, "{} attempts in 10 minutes", taken_at.len());
    }

    #[test]
    fn hits_far_over_the_limit_wait_for_the_attempt_that_brings_the_count_under_it() {
        let rate = Rate::of(Limit::per_minute(3));
        let mut window = Vec::new();
        for second in 0..10 {
            window = rate
                .after_taking(rate.window(&window, second * SECOND), second * SECOND)
                .0;
        }

        assert_eq!(
            rate.decide(&rate.window(&window, 10 * SECOND), 10 * SECOND),
            Err(57 * SECOND)
        );
        assert!(take(rate, &window, 67 * SECOND).is_ok());
    }

    #[test]
    fn giving_back_the_only_attempt_of_a_slot_removes_the_slot() {
        let rate = Rate::of(Limit::per_minute(2));
        let (window, _) = rate.after_taking(Vec::new(), 0);
        let (window, at) = rate.after_taking(window, 30 * SECOND);

        let given_back = rate.after_giving_back(window, at);
        assert_eq!(given_back, vec![Slot { attempts: 1, latest: 0 }]);
    }

    #[test]
    fn a_slot_without_attempts_doesnt_count() {
        let rate = Rate::of(Limit::per_minute(2));
        let stored = [Slot { attempts: 0, latest: 0 }];

        assert!(rate.window(&stored, SECOND).is_empty());
    }

    #[test]
    fn the_cache_stores_each_slot_as_a_pair() {
        let window = [Slot { attempts: 3, latest: 7 }];

        assert_eq!(serde_json::to_string(&window).unwrap(), "[[3,7]]");
    }
}

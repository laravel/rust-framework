//! Events the cache dispatches as values are read, written and removed.
//!
//! Listen for them like any other [event](crate::event). They're only built when a listener
//! or an event fake would receive them, so caching costs nothing extra without one.
//!
//! ```
//! use laravel::Application;
//! use laravel::cache::events::{CacheHit, CacheMissed};
//! use laravel::event::Event;
//!
//! async fn record_hit(event: Event<CacheHit>) {
//!     tracing::debug!(store = %event.store, key = %event.key, duration = ?event.duration, "cache hit");
//! }
//!
//! async fn record_miss(event: Event<CacheMissed>) {
//!     tracing::debug!(store = %event.store, key = %event.key, "cache miss");
//! }
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(record_hit).listen(record_miss);
//! });
//! ```
//!
//! Keys are as the application wrote them, without the cache prefix. Durations measure the
//! store's operation; for `many` and `put_many`, each key's event carries the whole batch's.
//! Events are dispatched and awaited before the cache operation returns, so a listener's
//! error is the operation's error, after the store has already changed.

use std::time::Duration;

/// A key read from the cache had a value.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheHit {
    /// The store's name.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
    /// The value, as the JSON the store keeps.
    pub value: String,
    /// How long the store took to read it.
    pub duration: Duration,
}

/// A key read from the cache was missing or expired.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheMissed {
    /// The store's name.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
    /// How long the store took to read it.
    pub duration: Duration,
}

/// A value was written to the cache.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct KeyWritten {
    /// The store's name.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
    /// The value, as the JSON the store keeps.
    pub value: String,
    /// The value's lifetime.
    pub ttl: Duration,
    /// How long the store took to write it.
    pub duration: Duration,
}

/// A key was removed from the cache.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct KeyForgotten {
    /// The store's name.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
    /// How long the store took to remove it.
    pub duration: Duration,
}

/// Every value in a store was removed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheFlushed {
    /// The store's name.
    pub store: String,
    /// How long the store took to flush.
    pub duration: Duration,
}

/// A failover store's operation failed in one of its stores, which it then skipped. Dispatched
/// when a store starts failing, not again while it keeps failing.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheFailedOver {
    /// The failover store's name.
    pub store: String,
    /// The name of the store that failed.
    pub failed_store: String,
    /// What went wrong.
    pub error: String,
}

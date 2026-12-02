//! Events that the cache dispatches as it reads, writes, and removes keys.
//!
//! A [`Repository`](super::Repository) dispatches these events where it writes its `debug` log
//! lines: for each key that a read finds or misses, each key it writes, and each key it removes.
//! Reads of memoized values, counters, `touch`, locks, flushes, and the keys that `flexible` keeps
//! for itself don't dispatch events. The events carry the store's name and the key without the
//! cache prefix, but never the cached value.
//!
//! Listeners run as soon as the cache dispatches an event, even inside a database transaction,
//! since the cache doesn't take part in the transaction. A listener's error or panic is reported
//! and doesn't fail the cache operation. When nothing listens for an event, the cache doesn't
//! build it.
//!
//! ```
//! use laravel::Application;
//! use laravel::cache::events::{CacheHit, CacheMissed};
//! use laravel::event::Event;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<CacheHit>| async move {
//!         tracing::info!(store = %event.store, key = %event.key, "Cache hit");
//!     });
//!     events.listen(|event: Event<CacheMissed>| async move {
//!         tracing::info!(store = %event.store, key = %event.key, "Cache missed");
//!     });
//! });
//! ```

use crate::time::ExactDuration;

/// The event dispatched when a read finds a value for a key.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheHit {
    /// The store's name, as configured.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
}

/// The event dispatched when a read finds no value for a key, or only an expired one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheMissed {
    /// The store's name, as configured.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
}

/// The event dispatched after a value is stored for a key.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyWritten {
    /// The store's name, as configured.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
    /// How long the value stays cached.
    pub ttl: ExactDuration,
}

/// The event dispatched after a key that had a value is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyForgotten {
    /// The store's name, as configured.
    pub store: String,
    /// The key, without the cache prefix.
    pub key: String,
}

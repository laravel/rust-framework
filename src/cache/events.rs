//! Events the cache dispatches as values are read, written and removed.
//!
//! Listen for them like any other [event](crate::event). They're only built when a listener
//! or an event fake would receive them.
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
//! Value notifications are awaited before the operation returns. Listener errors and panics
//! are reported without changing the operation's result or stopping later listeners.
//! Before-events run before touching the store; they cannot reject the operation.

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

/// A fallback successfully completed an operation after another store failed. Dispatched
/// once per failing store until a successful operation resets its announcement state.
/// All-store failures do not emit this event or change that state.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheFailedOver {
    /// The failover store's name.
    pub store: String,
    /// The name of the store that failed.
    pub failed_store: String,
    /// The store that successfully completed the operation.
    pub fallback_store: String,
    /// What went wrong.
    pub error: String,
}

/// A key is about to be read from the store.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RetrievingKey {
    /// The store's name.
    pub store: String,
    /// The key without its prefix.
    pub key: String,
}

/// A batch of keys is about to be read from the store.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RetrievingManyKeys {
    /// The store's name.
    pub store: String,
    /// The application keys being read, without their prefixes.
    pub keys: Vec<String>,
}

/// A value is about to be written, including a conditional `add` attempt.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WritingKey {
    /// The store's name.
    pub store: String,
    /// The key without its prefix.
    pub key: String,
    /// The encoded JSON value.
    pub value: String,
    /// The requested lifetime.
    pub ttl: Duration,
}

/// A batch of values is about to be written.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WritingManyKeys {
    /// The store's name.
    pub store: String,
    /// Application keys and encoded JSON values, in input order.
    pub values: Vec<(String, String)>,
    /// The requested lifetime.
    pub ttl: Duration,
}

/// A store returned an error while writing a key. A rejected `add` is not a failure.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct KeyWriteFailed {
    /// The store's name.
    pub store: String,
    /// The key without its prefix.
    pub key: String,
    /// The attempted encoded JSON value.
    pub value: String,
    /// The requested lifetime.
    pub ttl: Duration,
    /// How long the store operation took, including the whole batch for batch writes.
    pub duration: Duration,
    /// The store error's message.
    pub error: String,
}

/// A key is about to be removed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ForgettingKey {
    /// The store's name.
    pub store: String,
    /// The key without its prefix.
    pub key: String,
}

/// Removing a key returned `false` or an error.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct KeyForgetFailed {
    /// The store's name.
    pub store: String,
    /// The key without its prefix.
    pub key: String,
    /// How long removal took.
    pub duration: Duration,
    /// The store error, or `None` when no unexpired value existed.
    pub error: Option<String>,
}

/// Every cached value is about to be flushed from a store.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheFlushing {
    /// The store's name.
    pub store: String,
}

/// A store returned an error while flushing its values.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheFlushFailed {
    /// The store's name.
    pub store: String,
    /// How long flushing took.
    pub duration: Duration,
    /// The store error's message.
    pub error: String,
}

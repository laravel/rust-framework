//! The `failover` driver: other stores, in order, using the first that works.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::events::CacheFailedOver;
use super::store::{ErasedStore, Store};
use crate::error::{Error, Result};

/// Runs each operation on its stores in order, returning the first that doesn't fail.
///
/// Keys arrive already prefixed, so the stores are used directly. A store that starts failing
/// is announced once, with [`CacheFailedOver`] and a warning, until it works again.
pub(super) struct FailoverStore {
    name: String,
    stores: Vec<(String, Arc<dyn ErasedStore>)>,
    /// The stores that failed during the latest operation, or in one under way.
    failing: Mutex<HashSet<String>>,
}

impl FailoverStore {
    pub(super) fn new(name: &str, stores: Vec<(String, Arc<dyn ErasedStore>)>) -> Self {
        Self {
            name: name.to_owned(),
            stores,
            failing: Mutex::default(),
        }
    }

    /// Run an operation on each store in turn until one succeeds, or return the last failure.
    async fn attempt<'a, T>(
        &'a self,
        operation: impl Fn(&'a dyn ErasedStore) -> BoxFuture<'a, Result<T>>,
    ) -> Result<T> {
        let mut failed = HashSet::new();
        let mut last_error = None;

        for (name, store) in &self.stores {
            match operation(store.as_ref()).await {
                Ok(value) => {
                    self.record_failures(failed);
                    return Ok(value);
                }
                Err(error) => {
                    self.announce(name, &error).await;
                    failed.insert(name.clone());
                    last_error = Some(error);
                }
            }
        }

        self.record_failures(failed);

        Err(last_error
            .unwrap_or_else(|| Error::msg(500, format!("The failover cache store `{}` has no stores", self.name))))
    }

    /// Announce a store that wasn't already failing.
    async fn announce(&self, failed_store: &str, error: &Error) {
        // Marked before listeners run, so a listener using this store doesn't announce it again...
        let started_failing = self
            .failing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(failed_store.to_owned());
        if !started_failing {
            return;
        }

        tracing::warn!(store = %self.name, failed_store, %error, "The cache failed over to its next store");
        // A listener's failure mustn't stop the cache from failing over...
        let _ = crate::event::dispatch_observed(|| CacheFailedOver {
            store: self.name.clone(),
            failed_store: failed_store.to_owned(),
            error: error.to_string(),
        })
        .await;
    }

    fn record_failures(&self, failed: HashSet<String>) {
        *self.failing.lock().unwrap_or_else(PoisonError::into_inner) = failed;
    }
}

impl Store for FailoverStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        self.attempt(|store| store.get(key)).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<()> {
        self.attempt(|store| store.put(key, value.clone(), ttl)).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        self.attempt(|store| store.add(key, value.clone(), ttl)).await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        self.attempt(|store| store.increment(key, by)).await
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        self.attempt(|store| store.forget(key)).await
    }

    async fn flush(&self) -> Result<()> {
        self.attempt(|store| store.flush()).await
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> Result<i64> {
        self.attempt(|store| store.increment_or_add(key, by, ttl)).await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        self.attempt(|store| store.touch(key, ttl)).await
    }

    async fn many(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        self.attempt(|store| store.many(keys)).await
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> Result<()> {
        self.attempt(|store| store.put_many(values.clone(), ttl)).await
    }

    async fn prune(&self) -> Result<()> {
        self.attempt(|store| store.prune()).await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        self.attempt(|store| store.acquire_lock(name, owner, ttl)).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        self.attempt(|store| store.release_lock(name, owner)).await
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        self.attempt(|store| store.force_release_lock(name)).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        self.attempt(|store| store.refresh_lock(name, owner, ttl)).await
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        self.attempt(|store| store.lock_owner(name)).await
    }
}

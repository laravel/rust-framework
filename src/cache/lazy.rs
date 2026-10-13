//! A store a driver's factory creates on its first operation.

use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::OnceCell;

use super::drivers::{Factory, StoreDefinition};
use super::store::ErasedStore;
use crate::container::Resolver;
use crate::error::Result;

/// Stands in for a driver's store until its first operation creates it. A failed creation
/// isn't kept, so the next operation calls the factory again.
pub(super) struct LazyStore {
    definition: StoreDefinition,
    factory: Factory,
    services: Resolver,
    store: OnceCell<std::sync::Arc<dyn ErasedStore>>,
}

impl LazyStore {
    pub(super) fn new(definition: StoreDefinition, factory: Factory, services: Resolver) -> Self {
        Self {
            definition,
            factory,
            services,
            store: OnceCell::new(),
        }
    }

    /// The driver's store, created first if it isn't yet.
    async fn store(&self) -> Result<&dyn ErasedStore> {
        let store = self
            .store
            .get_or_try_init(|| async {
                (self.factory)(self.services.clone(), self.definition.clone())
                    .await
                    .map_err(|error| {
                        error.for_boot(format!("Failed to create the cache store `{}`", self.definition.name()))
                    })
            })
            .await?;

        Ok(store.as_ref())
    }
}

impl ErasedStore for LazyStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { self.store().await?.get(key).await })
    }

    fn put<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.store().await?.put(key, value, ttl).await })
    }

    fn add<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.add(key, value, ttl).await })
    }

    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<Option<i64>>> {
        Box::pin(async move { self.store().await?.increment(key, by).await })
    }

    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.forget(key).await })
    }

    fn flush(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.store().await?.flush().await })
    }

    fn increment_or_add<'a>(&'a self, key: &'a str, by: i64, ttl: Duration) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move { self.store().await?.increment_or_add(key, by, ttl).await })
    }

    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.touch(key, ttl).await })
    }

    fn many<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>> {
        Box::pin(async move { self.store().await?.many(keys).await })
    }

    fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.store().await?.put_many(values, ttl).await })
    }

    fn prune(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.store().await?.prune().await })
    }

    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.acquire_lock(name, owner, ttl).await })
    }

    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.release_lock(name, owner).await })
    }

    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.store().await?.force_release_lock(name).await })
    }

    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.store().await?.refresh_lock(name, owner, ttl).await })
    }

    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { self.store().await?.lock_owner(name).await })
    }
}

//! A store a driver's factory creates on its first operation.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

use super::drivers::{Factory, StoreDefinition};
use super::store::ErasedStore;
use crate::container::{self, Resolver};
use crate::context::Context;
use crate::error::Result;

/// Stands in for a driver's store until its first operation creates it. The factory runs as a
/// service's does, in a context of its own; a failed creation isn't kept, so the next
/// operation calls the factory again.
pub(super) struct LazyStore {
    definition: StoreDefinition,
    factory: Factory,
    services: Resolver,
    /// The store as the container's wait graph and errors name it.
    work: Arc<str>,
    state: Arc<Mutex<State>>,
}

enum State {
    Idle,
    /// Every operation awaits the same creation, kept here rather than owned by the first,
    /// so an operation that stops waiting doesn't cancel it for the others.
    Creating(Creation),
    Created(Arc<dyn ErasedStore>),
}

type Creation = Shared<BoxFuture<'static, Result<Arc<dyn ErasedStore>>>>;

impl LazyStore {
    pub(super) fn new(definition: StoreDefinition, factory: Factory, services: Resolver) -> Self {
        Self {
            work: format!("the cache store `{}`", definition.name()).into(),
            definition,
            factory,
            services,
            state: Arc::new(Mutex::new(State::Idle)),
        }
    }

    /// The driver's store, created first if it isn't yet.
    async fn store(&self) -> Result<Arc<dyn ErasedStore>> {
        if let State::Created(store) = &*self.state() {
            return Ok(Arc::clone(store));
        }

        // A factory using the store waits for its creation, so a creation needing that factory's service fails...
        let _waiting = container::wait_for_work(&Context::expect("laravel::cache"), &self.work)?;
        let creation = {
            let mut state = self.state();

            match &*state {
                State::Created(store) => return Ok(Arc::clone(store)),
                State::Creating(creation) => creation.clone(),
                State::Idle => {
                    let creation = self.create().boxed().shared();
                    *state = State::Creating(creation.clone());

                    creation
                }
            }
        };

        creation.await
    }

    fn create(&self) -> impl Future<Output = Result<Arc<dyn ErasedStore>>> + Send + 'static {
        let (factory, definition) = (Arc::clone(&self.factory), self.definition.clone());
        let name = definition.name().to_owned();
        let create = self
            .services
            .build_work(&self.work, move |services| factory(services, definition));
        let state = Arc::downgrade(&self.state);

        async move {
            let created = create
                .await
                .map_err(|error| error.for_boot(format!("Failed to create the cache store `{name}`")));

            // A failure isn't kept, so the next operation calls the factory again...
            if let Some(state) = state.upgrade() {
                *state.lock().unwrap_or_else(PoisonError::into_inner) = match &created {
                    Ok(store) => State::Created(Arc::clone(store)),
                    Err(_) => State::Idle,
                };
            }

            created
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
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

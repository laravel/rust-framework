use std::any::Any;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use sqlx::Pool;
use sqlx::pool::{PoolConnection, PoolOptions};
use tokio::sync::OnceCell;

use crate::config::database::{Endpoint, Source};
use crate::{Error, Result};

use super::routing::RoutingState;
use super::{Backend, Entry};

trait ManagedPools: Any + Send + Sync {
    fn retire(&self);
    fn close(&self) -> BoxFuture<'_, ()>;
    fn drained(&self) -> bool;
}

impl<DB: Backend> ManagedPools for Vec<Pool<DB>> {
    fn retire(&self) {
        for pool in self {
            let closing = pool.is_closed();
            // Initiate closure even if there is no runtime available to await the drain...
            drop(pool.close());
            if !closing && let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let pool = pool.clone();
                runtime.spawn(async move { pool.close().await });
            }
        }
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            join_all(self.iter().map(Pool::close)).await;
        })
    }

    fn drained(&self) -> bool {
        self.iter().all(|pool| pool.is_closed() && pool.size() == 0)
    }
}

/// Own initialized pools independently of names and escaped native handles...
#[derive(Default)]
pub(super) struct Lifecycle(Mutex<Resources>);

#[derive(Default)]
struct Resources {
    closed: bool,
    pools: Vec<Arc<dyn ManagedPools>>,
}

impl Lifecycle {
    fn register(&self, pools: &Arc<dyn ManagedPools>) -> Result<()> {
        let accepted = {
            let mut resources = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if resources.closed {
                false
            } else {
                resources.pools.retain(|pool| !pool.drained());
                resources.pools.push(Arc::clone(pools));
                true
            }
        };
        if !accepted {
            pools.retire();
            return Err(sqlx::Error::PoolClosed.into());
        }
        Ok(())
    }

    /// Stop tracking pools whose native clones now belong to the application alone.
    fn forget(&self, pools: &Arc<dyn ManagedPools>) {
        let mut resources = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        resources
            .pools
            .retain(|tracked| !std::ptr::addr_eq(Arc::as_ptr(tracked), Arc::as_ptr(pools)));
    }

    fn is_closed(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).closed
    }

    pub(super) fn shutdown(&self) -> impl Future<Output = ()> + Send + use<> {
        let pools = {
            let mut resources = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            resources.closed = true;
            resources.pools.clone()
        };
        // Close every pool before waiting for any connection, so cancellation cannot reopen admission...
        for pool in &pools {
            pool.retire();
        }
        async move {
            join_all(pools.iter().map(|pool| pool.close())).await;
        }
    }
}

#[derive(Default)]
pub(super) struct Pools {
    pub(super) writer: Group,
    pub(super) reader: Group,
}

impl Pools {
    pub(super) fn retire(&self) {
        self.writer.retire();
        self.reader.retire();
    }

    /// Close the pools of a logical connection that no handle can reach anymore.
    pub(super) fn release(&self, lifecycle: &Lifecycle) {
        self.writer.release(lifecycle);
        self.reader.release(lifecycle);
    }

    pub(super) async fn close(&self) {
        self.retire();
        for group in [&self.writer, &self.reader] {
            if let Some(pools) = group.pools.get() {
                pools.close().await;
            }
        }
    }
}

pub(super) struct Group {
    id: u64,
    pools: OnceCell<Arc<dyn ManagedPools>>,
    preferred: AtomicUsize,
    retired: AtomicBool,
    shared: AtomicBool,
}

impl Default for Group {
    fn default() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            pools: OnceCell::new(),
            preferred: AtomicUsize::new(0),
            retired: AtomicBool::new(false),
            shared: AtomicBool::new(false),
        }
    }
}

impl Group {
    async fn pools<DB: Backend>(&self, entry: &Entry, endpoint: Option<&Endpoint>) -> Result<&Vec<Pool<DB>>> {
        if entry.lifecycle.is_closed() || self.retired.load(Ordering::Acquire) {
            return Err(sqlx::Error::PoolClosed.into());
        }
        let pools = self
            .pools
            .get_or_try_init(|| async {
                let pools = Arc::new(lazy_pools::<DB>(entry, endpoint)?) as Arc<dyn ManagedPools>;
                entry.lifecycle.register(&pools)?;
                Ok::<_, Error>(pools)
            })
            .await?;

        // A concurrent disconnect must also retire a generation that was still initializing...
        if self.retired.load(Ordering::Acquire) || entry.lifecycle.is_closed() {
            pools.retire();
            return Err(sqlx::Error::PoolClosed.into());
        }

        (&**pools as &dyn Any)
            .downcast_ref::<Vec<Pool<DB>>>()
            .ok_or_else(|| Error::msg(500, "Database pool backend mismatch"))
    }

    fn preferred(&self, state: Option<&RoutingState>, count: usize) -> Result<usize> {
        let Some(state) = state else {
            return Ok(self.preferred.load(Ordering::Acquire));
        };
        let mut reader = state.reader.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((id, index)) = *reader
            && id == self.id
        {
            return Ok(index);
        }
        let index = random_index(count)?;
        *reader = Some((self.id, index));
        Ok(index)
    }

    pub(super) async fn pool<DB: Backend>(
        &self,
        entry: &Entry,
        endpoint: Option<&Endpoint>,
        state: Option<&RoutingState>,
    ) -> Result<Pool<DB>> {
        let pools = self.pools::<DB>(entry, endpoint).await?;
        self.shared.store(true, Ordering::Release);
        Ok(pools[self.preferred(state, pools.len())?].clone())
    }

    pub(super) async fn acquire<DB: Backend>(
        &self,
        entry: &Entry,
        endpoint: Option<&Endpoint>,
        state: Option<&RoutingState>,
    ) -> Result<PoolConnection<DB>> {
        let pools = self.pools::<DB>(entry, endpoint).await?;
        let start = self.preferred(state, pools.len())?;
        let mut last_error = sqlx::Error::PoolClosed;
        for offset in 0..pools.len() {
            let index = (start + offset) % pools.len();
            match open(&pools[index], entry.config.acquire_timeout).await {
                Ok(connection) => {
                    if let Some(state) = state {
                        *state.reader.lock().unwrap_or_else(PoisonError::into_inner) = Some((self.id, index));
                    } else {
                        self.preferred.store(index, Ordering::Release);
                    }
                    return Ok(connection);
                }
                Err(error) => last_error = error,
            }
            if self.retired.load(Ordering::Acquire) {
                break;
            }
        }

        let context = format!("Could not acquire a connection to database `{}`", entry.name);
        Err(anyhow::Error::new(last_error).context(context).into())
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        if let Some(pools) = self.pools.get() {
            pools.retire();
        }
    }

    fn release(&self, lifecycle: &Lifecycle) {
        let Some(pools) = self.pools.get() else {
            return;
        };
        if self.shared.load(Ordering::Acquire) {
            // Closing would fail the application's native clones, which close when it drops the last one...
            lifecycle.forget(pools);
        } else {
            pools.retire();
        }
    }
}

/// Acquire from a pool, first checking that its host is reachable when it has no connection yet. The
/// pool would otherwise retry a refused host until the acquire timeout.
async fn open<DB: Backend>(pool: &Pool<DB>, timeout: Duration) -> sqlx::Result<PoolConnection<DB>> {
    if pool.size() == 0 {
        let options = pool.connect_options();
        match tokio::time::timeout(timeout, DB::reach(&options)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(sqlx::Error::Io(error)),
            Err(_) => return Err(sqlx::Error::PoolTimedOut),
        }
    }
    pool.acquire().await
}

/// One lazy pool per endpoint host, in random order, with the connection's pool settings and initialization SQL.
fn lazy_pools<DB: Backend>(entry: &Entry, endpoint: Option<&Endpoint>) -> Result<Vec<Pool<DB>>> {
    let config = &entry.config;
    let source = match endpoint.and_then(|endpoint| endpoint.url.as_ref()) {
        Some(url) => Cow::Owned(Source::Url(url.clone())),
        None => Cow::Borrowed(&config.source),
    };
    if !DB::accepts(&source) {
        return Err(Error::msg(
            500,
            format!("Database endpoint for `{}` does not use {}", entry.name, DB::NAME),
        ));
    }
    if config.max_connections == 0 {
        return Err(Error::msg(500, "Database max_connections must be greater than zero"));
    }

    shuffled_hosts(endpoint)?
        .into_iter()
        .map(|host| {
            let options = DB::options(&source, &entry.base_path, host)?;
            let statements = Arc::new(config.init_sql.clone());
            Ok(PoolOptions::<DB>::new()
                .max_connections(config.max_connections)
                .min_connections(0)
                .acquire_timeout(config.acquire_timeout)
                .idle_timeout(config.idle_timeout)
                .max_lifetime(config.max_lifetime)
                .after_connect(move |connection, _| {
                    let statements = statements.clone();
                    Box::pin(async move { DB::initialize(connection, &statements).await })
                })
                .connect_lazy_with(options))
        })
        .collect()
}

/// The endpoint's host overrides in random order, or the source's own host.
fn shuffled_hosts(endpoint: Option<&Endpoint>) -> Result<Vec<Option<&str>>> {
    let mut hosts: Vec<Option<&str>> = match endpoint {
        Some(endpoint) if !endpoint.hosts.is_empty() => endpoint.hosts.iter().map(|host| Some(host.as_str())).collect(),
        _ => vec![None],
    };
    for last in (1..hosts.len()).rev() {
        hosts.swap(last, random_index(last + 1)?);
    }

    Ok(hosts)
}

fn random_index(count: usize) -> Result<usize> {
    if count == 1 {
        return Ok(0);
    }
    let mut bytes = [0; size_of::<usize>()];
    getrandom::fill(&mut bytes).map_err(|_| Error::msg(500, "Could not randomize database hosts"))?;
    Ok(usize::from_ne_bytes(bytes) % count)
}

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};

use sqlx::Pool;
use sqlx::pool::{PoolConnection, PoolOptions};
use tokio::sync::OnceCell;

use crate::config::database::Endpoint;
use crate::{Error, Result};

use super::routing::RoutingState;
use super::{Backend, Entry};

trait ManagedPools: Any + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn retire(&self);
}

impl<DB: Backend> ManagedPools for Vec<Pool<DB>> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn retire(&self) {
        for pool in self {
            // Calling close retires the pool immediately without waiting for active transactions...
            drop(pool.close());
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

    pub(super) async fn close<DB: Backend>(&self) {
        self.retire();
        for group in [&self.writer, &self.reader] {
            if let Some(pools) = group
                .pools
                .get()
                .and_then(|pools| pools.as_any().downcast_ref::<Vec<Pool<DB>>>())
            {
                for pool in pools {
                    pool.close().await;
                }
            }
        }
    }
}

pub(super) struct Group {
    id: u64,
    pools: OnceCell<Arc<dyn ManagedPools>>,
    preferred: AtomicUsize,
    retired: AtomicBool,
}

impl Default for Group {
    fn default() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            pools: OnceCell::new(),
            preferred: AtomicUsize::new(0),
            retired: AtomicBool::new(false),
        }
    }
}

impl Group {
    async fn pools<DB: Backend>(&self, entry: &Entry, endpoint: Option<&Endpoint>) -> Result<&Vec<Pool<DB>>> {
        let pools = self
            .pools
            .get_or_try_init(|| async {
                let mut config = entry.config.clone();
                if let Some(url) = endpoint.and_then(|endpoint| endpoint.url.as_ref()) {
                    config.url = url.clone();
                    config.native_options = None;
                }
                if !DB::accepts(&config.url) {
                    return Err(Error::msg(
                        500,
                        format!("Database endpoint for `{}` does not use {}", entry.name, DB::NAME),
                    ));
                }
                if config.max_connections == 0 {
                    return Err(Error::msg(500, "Database max_connections must be greater than zero"));
                }

                let mut hosts: Vec<Option<&str>> = endpoint
                    .filter(|endpoint| !endpoint.hosts.is_empty())
                    .map(|endpoint| endpoint.hosts.iter().map(|host| Some(host.as_str())).collect())
                    .unwrap_or_else(|| vec![None]);
                for last in (1..hosts.len()).rev() {
                    hosts.swap(last, random_index(last + 1)?);
                }
                let pools = hosts
                    .into_iter()
                    .map(|host| {
                        let options = DB::options(&config, &entry.base_path, host)?;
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
                    .collect::<Result<Vec<_>>>()?;

                Ok::<_, Error>(Arc::new(pools) as Arc<dyn ManagedPools>)
            })
            .await?;

        // A concurrent disconnect must also retire a generation that was still initializing...
        if self.retired.load(Ordering::Acquire) {
            pools.retire();
            return Err(sqlx::Error::PoolClosed.into());
        }

        pools
            .as_any()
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
            match pools[index].acquire().await {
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

        Err(last_error.into())
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        if let Some(pools) = self.pools.get() {
            pools.retire();
        }
    }
}

fn random_index(count: usize) -> Result<usize> {
    if count == 1 {
        return Ok(0);
    }
    let mut bytes = [0; size_of::<usize>()];
    getrandom::fill(&mut bytes).map_err(|_| Error::msg(500, "Could not randomize database hosts"))?;
    Ok(usize::from_ne_bytes(bytes) % count)
}

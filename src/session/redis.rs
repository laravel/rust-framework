//! The `redis` driver: sessions in Redis, through the application's Redis connections.

use std::sync::Arc;
use std::time::Duration;

use super::middleware::Backend;
use super::{Identity, SessionStore};
use crate::container::Registrar;
use crate::error::Result;
use crate::redis::{Commands, Connection, RedisManager, milliseconds};

/// Keeps each session's payload under the cache prefix and the session's ID. The key lasts for the session's
/// lifetime, and every write renews it. Redis expires idle sessions, so there's no garbage to collect.
///
/// The store looks up the connection for each operation, so replaced definitions apply.
struct RedisStore {
    redis: Arc<RedisManager>,
    connection: Option<String>,
    prefix: String,
}

/// Register the store, built from the Redis manager when a request first uses the session.
pub(super) fn register(app: &mut Registrar) {
    let config = app.config();
    let (connection, prefix) = (config.session.connection.clone(), config.cache.prefix.clone());

    app.singleton(move |app| {
        let (connection, prefix) = (connection.clone(), prefix.clone());
        async move {
            let redis = app.resolve::<RedisManager>().await?;
            Ok(Backend::Store(Box::new(RedisStore {
                redis,
                connection,
                prefix,
            })))
        }
    });
}

impl RedisStore {
    fn connection(&self) -> Result<Connection> {
        match &self.connection {
            Some(name) => self.redis.connection(name),
            None => self.redis.default_connection(),
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }
}

impl SessionStore for RedisStore {
    async fn read(&self, id: &str, _lifetime: Duration) -> Result<Option<String>> {
        Ok(self.connection()?.get(self.key(id)).await?)
    }

    async fn write(&self, id: &str, payload: String, lifetime: Duration, _identity: &Identity) -> Result<()> {
        Ok(self
            .connection()?
            .pset_ex(self.key(id), payload, milliseconds(lifetime))
            .await?)
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.connection()?.del(self.key(id)).await?;

        Ok(())
    }
}

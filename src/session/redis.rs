//! The `redis` session driver.
//!
//! Keys are `{slug(app name)}-session:{id}` on [`Session::connection`](crate::config::session::Session::connection).
//! Redis expires them, so garbage collection does nothing.

use std::sync::Arc;
use std::time::Duration;

use ::redis::AsyncCommands;

use super::store::SessionStore;
use crate::config::cache::slug;
use crate::error::{Error, Result};
use crate::redis::{Connections, Lazy, px_millis};

/// Sessions on one Redis connection. `collect_garbage` stays a no-op.
pub(crate) struct RedisSessionStore {
    connection: Arc<Lazy>,
    prefix: String,
}

impl RedisSessionStore {
    pub(crate) fn new(app_name: &str, connection: &str, connections: &Connections) -> Self {
        Self {
            connection: connections.required(connection, "SESSION_CONNECTION"),
            prefix: format!("{}-session:", slug(app_name)),
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }
}

impl SessionStore for RedisSessionStore {
    async fn read(&self, id: &str, _lifetime: Duration) -> Result<Option<String>> {
        let connection = Arc::clone(&self.connection);
        let key = self.key(id);

        crate::redis::read(move || {
            let connection = Arc::clone(&connection);
            let key = key.clone();
            async move {
                let mut manager = connection.manager().await?;
                manager.get(key).await.map_err(Error::from)
            }
        })
        .await
    }

    async fn write(&self, id: &str, payload: String, lifetime: Duration) -> Result<()> {
        let mut manager = self.connection.manager().await?;
        set(&self.key(id), &payload, lifetime)
            .query_async::<()>(&mut manager)
            .await
            .map_err(Error::from)
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        let mut manager = self.connection.manager().await?;
        let _: () = manager.del(self.key(id)).await?;
        Ok(())
    }
}

/// `SET` with `PX` when the lifetime fits. A lifetime that doesn't is stored
/// with no expiry.
fn set(key: &str, payload: &str, lifetime: Duration) -> ::redis::Cmd {
    let mut command = ::redis::cmd("SET");
    command.arg(key).arg(payload);
    if let Some(millis) = px_millis(lifetime) {
        command.arg("PX").arg(millis);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_slug_the_app_name() {
        let store = RedisSessionStore::new(
            "Omega Test 12",
            "default",
            &Connections::from_config(&crate::config::Config::default()),
        );

        assert_eq!(store.key("abc"), "omega-test-12-session:abc");
    }

    #[tokio::test]
    async fn an_unknown_connection_names_the_variable() {
        let store = RedisSessionStore::new(
            "Laravel",
            "missing",
            &Connections::from_config(&crate::config::Config::default()),
        );
        let message = store.read("abc", Duration::from_secs(1)).await.unwrap_err().to_string();

        assert!(message.contains("missing"), "{message}");
        assert!(message.contains("SESSION_CONNECTION"), "{message}");
    }
}

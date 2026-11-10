use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use super::middleware::Backend;
use super::{Identity, SessionStore, Write};
use crate::container::Registrar;
use crate::db::identifier::is_identifier_path;
use crate::db::{self, Builder, DatabaseManager, Value, col, values};
use crate::error::Result;

struct DatabaseStore {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
}

pub(super) fn register(app: &mut Registrar) -> Result<()> {
    let config = &app.config().session;
    let (connection, table) = (config.connection.clone(), config.table.clone());
    if !is_identifier_path(&table) {
        return Err(crate::abort_with(
            500,
            format!("the session table `{table}` must be letters, digits and underscores, optionally schema-qualified"),
        ));
    }

    app.singleton(move |app| {
        let (connection, table) = (connection.clone(), table.clone());
        async move {
            let database = app.resolve::<DatabaseManager>().await?;
            Ok(Backend::Store(Box::new(DatabaseStore {
                database,
                connection,
                table,
            })))
        }
    });

    Ok(())
}

impl DatabaseStore {
    fn sessions(&self) -> Result<Builder> {
        let connection = match &self.connection {
            Some(name) => self.database.connection(name)?,
            None => self.database.default_connection()?,
        };

        Ok(connection.table(self.table.as_str()))
    }
}

impl SessionStore for DatabaseStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        // A replica may not have the previous request's write yet...
        self.sessions()?
            .select(["payload"])
            .filter(col("id").eq(id) & col("last_activity").ge(idle_since(lifetime)))
            .use_write_connection()
            .into_query()
            .retry_on_lost_connection()
            .scalar()
            .await
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        _lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let sessions = self.sessions()?;
        // A guest's ID is a literal NULL, which fits whatever type the column has. A bound NULL needs a type, and
        // PostgreSQL rejects one that doesn't match the column...
        let row = values! {
            user_id: identity.user_id().map(|user_id| db::expr(bindable(user_id))),
            ip_address: identity.ip_address().map(|ip| ip.to_string()),
            user_agent: identity.user_agent(),
            payload: payload,
            last_activity: now(),
        };

        // Only update a session that was read, so a request in flight during a logout can't store it again...
        match write {
            Write::Existing => sessions.filter(col("id").eq(id)).update(row).await?,
            Write::New => {
                let updates = ["user_id", "ip_address", "user_agent", "payload", "last_activity"];
                sessions.upsert(row.set("id", id), ["id"], updates).await?
            }
        };

        Ok(())
    }

    async fn destroy_others(&self, user_id: &serde_json::Value, except: &str) -> Result<()> {
        self.sessions()?
            .filter(col("user_id").eq(bindable(user_id)) & col("id").ne(except))
            .delete()
            .await?;

        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.sessions()?.filter(col("id").eq(id)).delete().await?;

        Ok(())
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.sessions()?
            .filter(col("last_activity").lt(idle_since(lifetime)))
            .delete()
            .await?;

        Ok(())
    }
}

fn now() -> i64 {
    let elapsed = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
}

fn idle_since(lifetime: Duration) -> i64 {
    now().saturating_sub(i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX))
}

/// Bind a user's ID as the column type it most likely has: integers for a `BIGINT`, UUIDs for a PostgreSQL `UUID`,
/// and other strings as text.
fn bindable(user_id: &serde_json::Value) -> Value<'_> {
    match user_id {
        serde_json::Value::Number(id) if id.is_i64() => Value::BigInteger(id.as_i64()),
        serde_json::Value::Number(id) if id.is_u64() => Value::UnsignedInteger(id.as_u64()),
        serde_json::Value::String(id) => match uuid::Uuid::parse_str(id) {
            Ok(uuid) => Value::Uuid(Some(uuid)),
            Err(_) => Value::Text(Some(id.as_str().into())),
        },
        other => Value::Text(Some(other.to_string().into())),
    }
}

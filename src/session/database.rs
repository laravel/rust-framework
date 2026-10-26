use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use super::middleware::Backend;
use super::{Identity, SessionStore, Write};
use crate::container::Registrar;
use crate::db::template::{is_identifier_path, prepare};
use crate::db::{AnyConnection, AnyQuery, DatabaseManager, Driver, Value};
use crate::error::{Error, Result};

struct DatabaseStore {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
}

pub(super) fn register(app: &mut Registrar) -> Result<()> {
    let config = &app.config().session;
    let (connection, table) = (config.connection.clone(), config.table.clone());
    if !is_identifier_path(&table) {
        return Err(Error::msg(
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
    fn connection(&self) -> Result<AnyConnection> {
        match &self.connection {
            Some(name) => self.database.connection(name),
            None => self.database.default_connection(),
        }
    }

    fn query(&self, connection: &AnyConnection, template: &str) -> AnyQuery<'static> {
        prepare(
            connection,
            template,
            &[
                ("table", &self.table),
                ("id", "id"),
                ("user_id", "user_id"),
                ("ip_address", "ip_address"),
                ("user_agent", "user_agent"),
                ("payload", "payload"),
                ("last_activity", "last_activity"),
            ],
        )
    }
}

impl SessionStore for DatabaseStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        let connection = self.connection()?;

        // A replica may not have the previous request's write yet...
        let row = self
            .query(
                &connection,
                "SELECT {payload} FROM {table} WHERE {id} = ? AND {last_activity} >= ?",
            )
            .bind(id)
            .bind(idle_since(lifetime))
            .use_write_connection()
            .retry_on_lost_connection()
            .select_one()
            .await?;

        row.map(|row| row.try_get(0_usize)).transpose()
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        _lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let connection = self.connection()?;

        // Only update a session that was read, so a request in flight during a logout can't store it again...
        let template = match (write, connection.driver()) {
            (Write::Existing, _) => {
                "UPDATE {table} SET {user_id} = {user_id_value}, {ip_address} = ?, {user_agent} = ?, {payload} = ?, \
                 {last_activity} = ? WHERE {id} = ?"
            }
            (Write::New, Driver::MySql) => {
                "INSERT INTO {table} ({user_id}, {ip_address}, {user_agent}, {payload}, {last_activity}, {id}) \
                 VALUES ({user_id_value}, ?, ?, ?, ?, ?) ON DUPLICATE KEY UPDATE {user_id} = VALUES({user_id}), \
                 {ip_address} = VALUES({ip_address}), \
                 {user_agent} = VALUES({user_agent}), {payload} = VALUES({payload}), \
                 {last_activity} = VALUES({last_activity})"
            }
            (Write::New, _) => {
                "INSERT INTO {table} ({user_id}, {ip_address}, {user_agent}, {payload}, {last_activity}, {id}) \
                 VALUES ({user_id_value}, ?, ?, ?, ?, ?) ON CONFLICT ({id}) DO UPDATE SET {user_id} = excluded.{user_id}, \
                 {ip_address} = excluded.{ip_address}, \
                 {user_agent} = excluded.{user_agent}, {payload} = excluded.{payload}, \
                 {last_activity} = excluded.{last_activity}"
            }
        };

        // A guest's ID is a literal NULL, which fits whatever type the column has. A bound NULL needs a type, and
        // PostgreSQL rejects one that doesn't match the column...
        let user_id = identity.user_id().map(bindable);
        let template = template.replace("{user_id_value}", if user_id.is_some() { "?" } else { "NULL" });
        let mut query = self.query(&connection, &template);
        if let Some(user_id) = user_id {
            query = query.bind(user_id);
        }

        query
            .bind(identity.ip_address().map(|ip| ip.to_string()))
            .bind(identity.user_agent())
            .bind(payload)
            .bind(now())
            .bind(id)
            .statement()
            .await?;

        Ok(())
    }

    async fn destroy_others(&self, user_id: &serde_json::Value, except: &str) -> Result<()> {
        let connection = self.connection()?;
        self.query(&connection, "DELETE FROM {table} WHERE {user_id} = ? AND {id} <> ?")
            .bind(bindable(user_id))
            .bind(except)
            .delete()
            .await?;

        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        let connection = self.connection()?;
        self.query(&connection, "DELETE FROM {table} WHERE {id} = ?")
            .bind(id)
            .delete()
            .await?;

        Ok(())
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        let connection = self.connection()?;
        self.query(&connection, "DELETE FROM {table} WHERE {last_activity} < ?")
            .bind(idle_since(lifetime))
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

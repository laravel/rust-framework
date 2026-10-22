//! The `database` driver: sessions in a table, through the application's database connections.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use super::middleware::Backend;
use super::{Identity, SessionStore};
use crate::container::Registrar;
use crate::db::template::{is_identifier_path, prepare};
use crate::db::{AnyConnection, AnyQuery, DatabaseManager, Driver};
use crate::error::{Error, Result};

/// Keeps sessions in a table with `id`, `user_id`, `ip_address`, `user_agent`, `payload` and
/// `last_activity` columns. Writes leave `user_id` alone.
///
/// The store looks up the connection for each operation, so scoped default connections and replaced
/// definitions apply. Last activity is a Unix timestamp in seconds.
struct DatabaseStore {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
}

/// Register the store, built from the database manager when a request first uses the session.
/// `register` checks the table name now, because the SQL contains the name rather than binding it.
pub(super) fn register(app: &mut Registrar) -> Result<()> {
    let config = &app.config().session;
    let (connection, table) = (config.connection.clone(), config.table.clone());
    if !is_identifier_path(&table) {
        return Err(Error::msg(
            500,
            format!("The session table `{table}` must be letters, digits and underscores, optionally schema-qualified"),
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

    /// Prepare SQL written with the `{table}` table, `{id}`, `{ip_address}`, `{user_agent}`,
    /// `{payload}` and `{last_activity}` columns, and `?` placeholders.
    fn query(&self, connection: &AnyConnection, template: &str) -> AnyQuery<'static> {
        prepare(
            connection,
            template,
            &[
                ("table", &self.table),
                ("id", "id"),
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

    async fn write(&self, id: &str, payload: String, _lifetime: Duration, identity: &Identity) -> Result<()> {
        let connection = self.connection()?;
        let upsert = match connection.driver() {
            Driver::MySql => {
                "INSERT INTO {table} ({id}, {ip_address}, {user_agent}, {payload}, {last_activity}) \
                 VALUES (?, ?, ?, ?, ?) ON DUPLICATE KEY UPDATE {ip_address} = VALUES({ip_address}), \
                 {user_agent} = VALUES({user_agent}), {payload} = VALUES({payload}), \
                 {last_activity} = VALUES({last_activity})"
            }
            _ => {
                "INSERT INTO {table} ({id}, {ip_address}, {user_agent}, {payload}, {last_activity}) \
                 VALUES (?, ?, ?, ?, ?) ON CONFLICT ({id}) DO UPDATE SET {ip_address} = excluded.{ip_address}, \
                 {user_agent} = excluded.{user_agent}, {payload} = excluded.{payload}, \
                 {last_activity} = excluded.{last_activity}"
            }
        };

        self.query(&connection, upsert)
            .bind(id)
            .bind(identity.ip_address().map(|ip| ip.to_string()))
            .bind(identity.user_agent())
            .bind(payload)
            .bind(now())
            .insert()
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

/// The application's time, in whole seconds since the Unix epoch.
fn now() -> i64 {
    let elapsed = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
}

/// The earliest last activity of a session that hasn't been idle longer than `lifetime`.
fn idle_since(lifetime: Duration) -> i64 {
    now().saturating_sub(i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX))
}

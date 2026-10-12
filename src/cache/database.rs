//! The `database` driver: values in a table, through the application's database connections.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use super::store::{Store, add_to_integer};
use crate::config::cache::DatabaseStore as DatabaseStoreConfig;
use crate::db::sqlx::AssertSqlSafe;
use crate::db::{AnyConnection, AnyQuery, DatabaseManager, Driver};
use crate::error::{Error, Result};

/// Keeps values in a table with `key`, `value` and nullable `expiration` columns, and locks
/// in a table with `key`, `owner` and `expiration` columns.
///
/// Connections are looked up for each operation, so scoped default connections and
/// replaced definitions apply. Expirations are Unix timestamps in seconds, and `NULL`
/// for values kept until they're forgotten.
pub(super) struct DatabaseStore {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
    lock_connection: Option<String>,
    lock_table: String,
    lock_acquisitions: AtomicU64,
}

impl DatabaseStore {
    /// A store using the configured tables. They're checked here, since they're written
    /// into SQL rather than bound.
    pub(super) fn new(database: Arc<DatabaseManager>, config: &DatabaseStoreConfig) -> Result<Self> {
        for table in [&config.table, &config.lock_table] {
            if !is_identifier_path(table) {
                return Err(Error::msg(
                    500,
                    format!(
                        "The cache table `{table}` must be letters, digits and underscores, optionally schema-qualified"
                    ),
                ));
            }
        }

        Ok(Self {
            database,
            connection: config.connection.clone(),
            table: config.table.clone(),
            lock_connection: config.lock_connection.clone(),
            lock_table: config.lock_table.clone(),
            lock_acquisitions: AtomicU64::new(0),
        })
    }

    fn connection(&self) -> Result<AnyConnection> {
        match &self.connection {
            Some(name) => self.database.named(name),
            None => self.database.connection(),
        }
    }

    fn lock_connection(&self) -> Result<AnyConnection> {
        match &self.lock_connection {
            Some(name) => self.database.named(name),
            None => self.connection(),
        }
    }

    /// Prepare SQL written with `{table}` and `{locks}` tables, `{key}`, `{value}`, `{owner}` and
    /// `{expiration}` columns, and `?` placeholders.
    fn query(&self, connection: &AnyConnection, template: &str) -> AnyQuery<'static> {
        let driver = connection.driver();
        let quote = |identifier: &str| match driver {
            Driver::MySql => format!("`{identifier}`"),
            _ => format!("\"{identifier}\""),
        };
        let quote_table = |table: &str| table.split('.').map(quote).collect::<Vec<_>>().join(".");

        let mut sql = template
            .replace("{table}", &quote_table(&self.table))
            .replace("{locks}", &quote_table(&self.lock_table))
            .replace("{key}", &quote("key"))
            .replace("{value}", &quote("value"))
            .replace("{owner}", &quote("owner"))
            .replace("{expiration}", &quote("expiration"));
        if driver == Driver::Postgres {
            sql = numbered_placeholders(&sql);
        }

        connection.query(AssertSqlSafe(sql))
    }

    /// Remove expired locks now and then, since an abandoned lock is only replaced when it's acquired again...
    async fn prune_expired_locks(&self, connection: &AnyConnection) -> Result<()> {
        if self.lock_acquisitions.fetch_add(1, Ordering::Relaxed) % 50 != 49 {
            return Ok(());
        }

        self.query(connection, "DELETE FROM {locks} WHERE {expiration} <= ?")
            .bind(now())
            .delete()
            .await?;

        Ok(())
    }
}

impl Store for DatabaseStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        let connection = self.connection()?;
        let row = self
            .query(&connection, "SELECT {value}, {expiration} FROM {table} WHERE {key} = ?")
            .bind(key)
            .retry_on_lost_connection()
            .select_one()
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };

        let now = now();
        if row
            .try_get::<Option<i64>>(1_usize)?
            .is_some_and(|expiration| expiration <= now)
        {
            self.query(&connection, "DELETE FROM {table} WHERE {key} = ? AND {expiration} <= ?")
                .bind(key)
                .bind(now)
                .delete()
                .await?;
            return Ok(None);
        }

        Ok(Some(row.try_get(0_usize)?))
    }

    async fn put(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<()> {
        let connection = self.connection()?;
        let upsert = match connection.driver() {
            Driver::MySql => {
                "INSERT INTO {table} ({key}, {value}, {expiration}) VALUES (?, ?, ?) \
                 ON DUPLICATE KEY UPDATE {value} = VALUES({value}), {expiration} = VALUES({expiration})"
            }
            _ => {
                "INSERT INTO {table} ({key}, {value}, {expiration}) VALUES (?, ?, ?) \
                 ON CONFLICT ({key}) DO UPDATE SET {value} = excluded.{value}, {expiration} = excluded.{expiration}"
            }
        };

        self.query(&connection, upsert)
            .bind(key)
            .bind(value)
            .bind(expiration(ttl))
            .insert()
            .await?;

        Ok(())
    }

    async fn add(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<bool> {
        let connection = self.connection()?;

        // An expired row would otherwise make the insert below a conflict...
        self.query(&connection, "DELETE FROM {table} WHERE {key} = ? AND {expiration} <= ?")
            .bind(key)
            .bind(now())
            .delete()
            .await?;

        let insert = match connection.driver() {
            Driver::MySql => "INSERT IGNORE INTO {table} ({key}, {value}, {expiration}) VALUES (?, ?, ?)",
            _ => "INSERT INTO {table} ({key}, {value}, {expiration}) VALUES (?, ?, ?) ON CONFLICT ({key}) DO NOTHING",
        };
        let inserted = self
            .query(&connection, insert)
            .bind(key)
            .bind(value)
            .bind(expiration(ttl))
            .insert()
            .await?;

        Ok(inserted.rows_affected() > 0)
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        let connection = self.connection()?;

        // Compare-and-swap rather than lock: an update only lands on the value it was computed from...
        loop {
            let row = self
                .query(&connection, "SELECT {value}, {expiration} FROM {table} WHERE {key} = ?")
                .bind(key)
                .use_write_connection()
                .select_one()
                .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            if row
                .try_get::<Option<i64>>(1_usize)?
                .is_some_and(|expiration| expiration <= now())
            {
                return Ok(None);
            }

            let current: String = row.try_get(0_usize)?;
            let value = add_to_integer(key, &current, by)?;
            if by == 0 {
                return Ok(Some(value));
            }

            let updated = self
                .query(
                    &connection,
                    "UPDATE {table} SET {value} = ? WHERE {key} = ? AND {value} = ?",
                )
                .bind(value.to_string())
                .bind(key)
                .bind(current)
                .update()
                .await?;
            if updated > 0 {
                return Ok(Some(value));
            }
        }
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let connection = self.connection()?;
        let removed = self
            .query(
                &connection,
                "DELETE FROM {table} WHERE {key} = ? AND ({expiration} IS NULL OR {expiration} > ?)",
            )
            .bind(key)
            .bind(now())
            .delete()
            .await?;
        if removed > 0 {
            return Ok(true);
        }

        self.query(&connection, "DELETE FROM {table} WHERE {key} = ?")
            .bind(key)
            .delete()
            .await?;

        Ok(false)
    }

    async fn flush(&self) -> Result<()> {
        let connection = self.connection()?;
        self.query(&connection, "DELETE FROM {table}").delete().await?;

        Ok(())
    }

    async fn many(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let connection = self.connection()?;
        let placeholders = vec!["?"; keys.len()].join(", ");
        let mut query = self.query(
            &connection,
            &format!("SELECT {{key}}, {{value}}, {{expiration}} FROM {{table}} WHERE {{key}} IN ({placeholders})"),
        );
        for key in keys {
            query = query.bind(key);
        }

        let now = now();
        let mut found = HashMap::new();
        for row in query.retry_on_lost_connection().select().await? {
            if row
                .try_get::<Option<i64>>(2_usize)?
                .is_none_or(|expiration| expiration > now)
            {
                found.insert(row.try_get::<String>(0_usize)?, row.try_get::<String>(1_usize)?);
            }
        }

        Ok(keys.iter().map(|key| found.get(key).cloned()).collect())
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Option<Duration>) -> Result<()> {
        // One statement can't change a row twice, so a repeated key keeps its last value...
        let mut unique: Vec<(String, String)> = Vec::with_capacity(values.len());
        let mut positions = HashMap::new();
        for (key, value) in values {
            match positions.get(&key) {
                Some(&position) => unique[position] = (key, value),
                None => {
                    positions.insert(key.clone(), unique.len());
                    unique.push((key, value));
                }
            }
        }
        if unique.is_empty() {
            return Ok(());
        }

        let connection = self.connection()?;
        let rows = vec!["(?, ?, ?)"; unique.len()].join(", ");
        let upsert = match connection.driver() {
            Driver::MySql => "ON DUPLICATE KEY UPDATE {value} = VALUES({value}), {expiration} = VALUES({expiration})",
            _ => "ON CONFLICT ({key}) DO UPDATE SET {value} = excluded.{value}, {expiration} = excluded.{expiration}",
        };
        let mut query = self.query(
            &connection,
            &format!("INSERT INTO {{table}} ({{key}}, {{value}}, {{expiration}}) VALUES {rows} {upsert}"),
        );
        let expiration = expiration(ttl);
        for (key, value) in unique {
            query = query.bind(key).bind(value).bind(expiration);
        }

        query.insert().await?;

        Ok(())
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let connection = self.lock_connection()?;
        let insert = match connection.driver() {
            Driver::MySql => "INSERT IGNORE INTO {locks} ({key}, {owner}, {expiration}) VALUES (?, ?, ?)",
            _ => "INSERT INTO {locks} ({key}, {owner}, {expiration}) VALUES (?, ?, ?) ON CONFLICT ({key}) DO NOTHING",
        };
        let inserted = self
            .query(&connection, insert)
            .bind(name)
            .bind(owner)
            .bind(expiration(Some(ttl)))
            .insert()
            .await?;

        // A lock that's held by no one but still has a row, because it expired, can be taken over...
        let acquired = inserted.rows_affected() > 0
            || self
                .query(
                    &connection,
                    "UPDATE {locks} SET {owner} = ?, {expiration} = ? WHERE {key} = ? AND {expiration} <= ?",
                )
                .bind(owner)
                .bind(expiration(Some(ttl)))
                .bind(name)
                .bind(now())
                .update()
                .await?
                > 0;

        self.prune_expired_locks(&connection).await?;

        Ok(acquired)
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let connection = self.lock_connection()?;
        let released = self
            .query(
                &connection,
                "DELETE FROM {locks} WHERE {key} = ? AND {owner} = ? AND {expiration} > ?",
            )
            .bind(name)
            .bind(owner)
            .bind(now())
            .delete()
            .await?;

        Ok(released > 0)
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        let connection = self.lock_connection()?;
        self.query(&connection, "DELETE FROM {locks} WHERE {key} = ?")
            .bind(name)
            .delete()
            .await?;

        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let connection = self.lock_connection()?;
        let refreshed = self
            .query(
                &connection,
                "UPDATE {locks} SET {expiration} = ? WHERE {key} = ? AND {owner} = ? AND {expiration} > ?",
            )
            .bind(expiration(Some(ttl)))
            .bind(name)
            .bind(owner)
            .bind(now())
            .update()
            .await?;

        Ok(refreshed > 0)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let connection = self.lock_connection()?;
        let row = self
            .query(
                &connection,
                "SELECT {owner} FROM {locks} WHERE {key} = ? AND {expiration} > ?",
            )
            .bind(name)
            .bind(now())
            .use_write_connection()
            .select_one()
            .await?;

        row.map(|row| row.try_get(0_usize)).transpose()
    }
}

/// The application's time, in whole seconds since the Unix epoch.
fn now() -> i64 {
    let elapsed = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
}

/// When a value stored now with `ttl` expires, rounding partial seconds up so it's never already expired.
fn expiration(ttl: Option<Duration>) -> Option<i64> {
    let ttl = ttl?;
    let seconds = ttl.as_secs().saturating_add(u64::from(ttl.subsec_nanos() > 0));

    Some(now().saturating_add(i64::try_from(seconds).unwrap_or(i64::MAX)))
}

/// Whether a table name is safe to quote into SQL: identifiers, optionally schema-qualified.
fn is_identifier_path(table: &str) -> bool {
    let is_identifier = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };

    table.split('.').count() <= 2 && table.split('.').all(is_identifier)
}

/// Rewrite `?` placeholders as PostgreSQL's `$1`, `$2`, ...
fn numbered_placeholders(sql: &str) -> String {
    let mut numbered = String::with_capacity(sql.len() + 8);
    let mut count = 0;
    for c in sql.chars() {
        if c == '?' {
            count += 1;
            let _ = write!(numbered, "${count}");
        } else {
            numbered.push(c);
        }
    }

    numbered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_identifiers_optionally_qualified_by_a_schema() {
        assert!(is_identifier_path("cache"));
        assert!(is_identifier_path("_cache_2"));
        assert!(is_identifier_path("app.cache"));
        assert!(!is_identifier_path(""));
        assert!(!is_identifier_path("2cache"));
        assert!(!is_identifier_path("cache entries"));
        assert!(!is_identifier_path("a.b.c"));
        assert!(!is_identifier_path("cache\"; DROP TABLE users; --"));
        assert!(!is_identifier_path("app."));
    }

    #[test]
    fn postgres_placeholders_are_numbered() {
        assert_eq!(
            numbered_placeholders("WHERE key = ? AND expiration <= ?"),
            "WHERE key = $1 AND expiration <= $2"
        );
    }

    #[test]
    fn partial_seconds_round_up() {
        let now = now();

        assert_eq!(expiration(None), None);
        assert!(expiration(Some(Duration::from_millis(1))).unwrap() > now);
        assert_eq!(expiration(Some(Duration::MAX)), Some(i64::MAX));
    }
}

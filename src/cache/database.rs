//! The `database` driver: values in a table, through the application's database connections.

use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use super::store::{Store, add_to_integer};
use crate::db::sqlx::AssertSqlSafe;
use crate::db::{AnyConnection, AnyQuery, DatabaseManager, Driver};
use crate::error::{Error, Result};

/// Keeps values in a table with `key`, `value` and nullable `expiration` columns.
///
/// The connection is looked up for each operation, so scoped default connections and
/// replaced definitions apply. Expirations are Unix timestamps in seconds, and `NULL`
/// for values kept until they're forgotten.
pub(super) struct DatabaseStore {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
}

impl DatabaseStore {
    /// A store using a table on a named connection, or the default connection. The table
    /// is checked here, since it's written into SQL rather than bound.
    pub(super) fn new(database: Arc<DatabaseManager>, connection: Option<String>, table: &str) -> Result<Self> {
        if !is_identifier_path(table) {
            return Err(Error::msg(
                500,
                format!(
                    "The cache table `{table}` must be letters, digits and underscores, optionally schema-qualified"
                ),
            ));
        }

        Ok(Self {
            database,
            connection,
            table: table.to_owned(),
        })
    }

    fn connection(&self) -> Result<AnyConnection> {
        match &self.connection {
            Some(name) => self.database.named(name),
            None => self.database.connection(),
        }
    }

    /// Prepare SQL written with `{table}`, `{key}`, `{value}` and `{expiration}` identifiers and `?` placeholders.
    fn query(&self, connection: &AnyConnection, template: &str) -> AnyQuery<'static> {
        let driver = connection.driver();
        let quote = |identifier: &str| match driver {
            Driver::MySql => format!("`{identifier}`"),
            _ => format!("\"{identifier}\""),
        };
        let table = self.table.split('.').map(quote).collect::<Vec<_>>().join(".");

        let mut sql = template
            .replace("{table}", &table)
            .replace("{key}", &quote("key"))
            .replace("{value}", &quote("value"))
            .replace("{expiration}", &quote("expiration"));
        if driver == Driver::Postgres {
            sql = numbered_placeholders(&sql);
        }

        connection.query(AssertSqlSafe(sql))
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

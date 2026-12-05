//! Where [`Passwords`](super::Passwords) keeps its tokens: a cache store, or a database table.

use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::cache::{CacheManager, Repository};
use crate::config::passwords::{Passwords as PasswordsConfig, Store};
use crate::config::{Config, cache::Cache};
use crate::container::Services;
use crate::error::Result;

/// A stored token: its HMAC and when it was made.
pub(super) struct Record {
    /// The token's HMAC, keyed with the application key, in hex.
    pub hash: String,
    /// When the token was made, in milliseconds since the Unix epoch, for the resend window.
    pub created: u128,
}

/// A token's cache entry, which expires after the configured lifetime.
#[derive(Serialize, Deserialize)]
struct Entry {
    hash: String,
    created: u128,
}

/// The configured token store. A token belongs to one user, whom the cache store keys by ID and the
/// database store by email.
pub(super) struct Tokens {
    expire: Duration,
    kind: Kind,
}

enum Kind {
    Cache(Repository),
    #[cfg(feature = "database")]
    Database(database::Table),
}

/// Check the settings when the application starts, so a mistake doesn't wait for the first reset.
pub(crate) fn validate(config: &Config) -> Result<()> {
    let passwords = &config.passwords;
    if passwords.expire.is_zero() {
        return Err(crate::error::fail("the password reset expiry must be longer than zero"));
    }

    match passwords.store {
        Store::Cache => check_cache_store(passwords, &config.cache),
        Store::Database => check_database(passwords),
    }
}

fn check_cache_store(passwords: &PasswordsConfig, cache: &Cache) -> Result<()> {
    match &passwords.cache_store {
        Some(name) if !cache.stores.contains_key(name) => Err(crate::error::fail(format!(
            "the password reset cache store `{name}` isn't defined"
        ))),
        _ => Ok(()),
    }
}

#[cfg(feature = "database")]
fn check_database(passwords: &PasswordsConfig) -> Result<()> {
    if !crate::db::identifier::is_identifier_path(&passwords.table) {
        return Err(crate::error::fail(format!(
            "the password reset table `{}` must be letters, digits and underscores, optionally schema-qualified",
            passwords.table
        )));
    }

    Ok(())
}

#[cfg(not(feature = "database"))]
fn check_database(_: &PasswordsConfig) -> Result<()> {
    Err(no_database())
}

#[cfg(not(feature = "database"))]
fn no_database() -> crate::error::Error {
    crate::error::fail(
        "`PASSWORD_RESET_STORE=database` needs the `database` Cargo feature, which this build doesn't enable",
    )
}

impl Tokens {
    pub(super) async fn open(services: &Services, config: &PasswordsConfig) -> Result<Self> {
        let kind = match config.store {
            Store::Cache => {
                let manager = services.resolve::<CacheManager>().await?;
                let cache = match &config.cache_store {
                    Some(name) => manager
                        .store(name)
                        .map_err(|error| error.context(format!("the password reset cache store `{name}`")))?,
                    None => manager.default_store()?,
                };

                Kind::Cache(cache)
            }
            #[cfg(feature = "database")]
            Store::Database => Kind::Database(database::Table::open(services, config).await?),
            #[cfg(not(feature = "database"))]
            Store::Database => return Err(no_database()),
        };

        Ok(Self {
            expire: config.expire.into(),
            kind,
        })
    }

    /// The user's token, unless it has expired.
    #[cfg_attr(not(feature = "database"), allow(unused_variables))]
    pub(super) async fn get(&self, id: &str, email: &str) -> Result<Option<Record>> {
        match &self.kind {
            Kind::Cache(cache) => Ok(cache.get::<Entry>(&cache_key(id)).await?.map(|entry| Record {
                hash: entry.hash,
                created: entry.created,
            })),
            #[cfg(feature = "database")]
            Kind::Database(table) => table.get(email, self.expire).await,
        }
    }

    /// Stores the user's token, replacing the previous one.
    #[cfg_attr(not(feature = "database"), allow(unused_variables))]
    pub(super) async fn put(&self, id: &str, email: &str, record: Record) -> Result<()> {
        match &self.kind {
            Kind::Cache(cache) => {
                let entry = Entry {
                    hash: record.hash,
                    created: record.created,
                };

                cache.put(&cache_key(id), entry, self.expire).await
            }
            #[cfg(feature = "database")]
            Kind::Database(table) => table.put(email, &record, self.expire).await,
        }
    }

    /// Deletes the user's token if it's still `hash`, and returns whether this call deleted it. Of
    /// several callers that delete the same token, only one gets `true`.
    #[cfg_attr(not(feature = "database"), allow(unused_variables))]
    pub(super) async fn forget(&self, id: &str, email: &str, hash: &str) -> Result<bool> {
        match &self.kind {
            Kind::Cache(cache) => cache.forget(&cache_key(id)).await,
            #[cfg(feature = "database")]
            Kind::Database(table) => table.forget(email, hash, self.expire).await,
        }
    }
}

fn cache_key(id: &str) -> String {
    format!("password_reset:web:{id}")
}

#[cfg(feature = "database")]
mod database {
    use std::sync::Arc;
    use std::time::Duration;

    use jiff::Timestamp;

    use super::Record;
    use crate::config::passwords::Passwords as PasswordsConfig;
    use crate::container::Services;
    use crate::db::{AnyConnection, Builder, DatabaseManager, col, values};
    use crate::error::{Error, Result};

    /// The `password_reset_tokens` table, in Laravel's schema: `email` (primary key), `token`, and
    /// `created_at`. `token` holds the token's HMAC, so a bcrypt hash that Laravel's PHP broker
    /// stored in the same table never matches a token.
    pub(super) struct Table {
        database: Arc<DatabaseManager>,
        connection: Option<String>,
        name: String,
    }

    impl Table {
        pub(super) async fn open(services: &Services, config: &PasswordsConfig) -> Result<Self> {
            Ok(Self {
                database: services.resolve::<DatabaseManager>().await?,
                connection: config.connection.clone(),
                name: config.table.clone(),
            })
        }

        fn connection(&self) -> Result<AnyConnection> {
            match &self.connection {
                Some(name) => self.database.connection(name),
                None => self.database.default_connection(),
            }
        }

        // Going through `table` keeps the name subject to the connection's table prefix.
        fn rows(&self) -> Result<Builder> {
            Ok(self.connection()?.table(self.name.as_str()))
        }

        /// Names the table in the error when it doesn't exist, so the fix is clear.
        fn explain(&self, error: Error) -> Error {
            if missing_table(&error) {
                return error.context(format!(
                    "the password reset table `{}` doesn't exist: create it with a migration that calls \
                     `laravel::auth::passwords::table!()`",
                    self.name
                ));
            }

            error
        }

        pub(super) async fn get(&self, email: &str, expire: Duration) -> Result<Option<Record>> {
            // Read the primary, since the token may have just been written...
            let row = self
                .rows()?
                .select(["token", "created_at"])
                .filter(col("email").eq(key(email)))
                .use_write_connection()
                .first::<(String, Option<Timestamp>)>()
                .await
                .map_err(|error| self.explain(error))?;
            let Some((hash, Some(created))) = row else {
                return Ok(None);
            };
            if created <= cutoff(expire) {
                return Ok(None);
            }

            Ok(Some(Record {
                hash,
                created: u128::try_from(created.as_millisecond()).unwrap_or_default(),
            }))
        }

        pub(super) async fn put(&self, email: &str, record: &Record, expire: Duration) -> Result<()> {
            let rows = self.rows()?;
            let precision = self.connection()?.configuration().time_precision;
            let created = round_up(record.created, precision);

            // Expired rows are deleted here, as links are sent, so no console command is needed. The table
            // has no index on `created_at`, so each send scans it: that suits a table of the tokens from the
            // last hour, and an application sending very many should delete expired rows on a schedule...
            rows.clone()
                .filter(col("created_at").lt(cutoff(expire)))
                .delete()
                .await
                .map_err(|error| self.explain(error))?;
            rows.upsert(
                values! { email: key(email), token: record.hash.as_str(), created_at: created },
                ["email"],
                ["token", "created_at"],
            )
            .await
            .map_err(|error| self.explain(error))?;

            Ok(())
        }

        /// Deleting is the single-use gate: the database deletes a row for one statement only.
        pub(super) async fn forget(&self, email: &str, hash: &str, expire: Duration) -> Result<bool> {
            let deleted = self
                .rows()?
                .filter(col("email").eq(key(email)) & col("token").eq(hash) & col("created_at").gt(cutoff(expire)))
                .delete()
                .await
                .map_err(|error| self.explain(error))?;

            Ok(deleted > 0)
        }
    }

    /// The row's key. Lowercasing it gives the spellings of an address that differ only in case one row,
    /// and so one resend window, whichever one a request uses.
    fn key(email: &str) -> String {
        email.to_lowercase()
    }

    /// The time before which tokens have expired.
    fn cutoff(expire: Duration) -> Timestamp {
        crate::clock::system_timestamp()
            .checked_sub(expire)
            .unwrap_or(Timestamp::MIN)
    }

    /// The time `millis` after the Unix epoch, rounded up to the connection's `precision`, the fractional
    /// digits of seconds it keeps, so that storing it can't make the token older.
    fn round_up(millis: u128, precision: u8) -> Timestamp {
        let step = 10_i128.pow(9 - u32::from(precision.min(9)));
        let nanoseconds = i128::try_from(millis).unwrap_or(i128::MAX / 2_000_000) * 1_000_000;
        let rounded = nanoseconds + (step - nanoseconds.rem_euclid(step)) % step;

        Timestamp::from_nanosecond(rounded).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    /// Whether the database said the table doesn't exist.
    fn missing_table(error: &Error) -> bool {
        error.chain().any(|cause| {
            let Some(crate::db::sqlx::Error::Database(error)) = cause.downcast_ref::<crate::db::sqlx::Error>() else {
                return false;
            };

            matches!(error.code().as_deref(), Some("42P01" | "42S02")) || error.message().contains("no such table")
        })
    }
}

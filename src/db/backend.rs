use std::path::Path;

use sqlx::Database;

use crate::Result;
use crate::config::database::ConnectionConfig;

/// The supported SQLx backends. Driver implementations are enabled by database features.
pub trait Backend: Database + private::Sealed {
    #[doc(hidden)]
    fn accepts(url: &str) -> bool;
    #[doc(hidden)]
    fn options(
        config: &ConnectionConfig,
        base_path: &Path,
        host: Option<&str>,
    ) -> Result<<Self::Connection as sqlx::Connection>::Options>;
    #[doc(hidden)]
    fn rows_affected(result: &Self::QueryResult) -> u64;
    #[doc(hidden)]
    fn retryable(error: &crate::Error) -> bool;
    #[doc(hidden)]
    fn invalidates_transaction(_: &crate::Error) -> bool {
        false
    }
    #[doc(hidden)]
    fn aborts_transaction_scope(_: &crate::Error) -> bool {
        false
    }
}

mod private {
    pub trait Sealed {}
}

#[cfg(feature = "database-postgres")]
impl private::Sealed for sqlx::Postgres {}
#[cfg(feature = "database-postgres")]
impl Backend for sqlx::Postgres {
    fn accepts(url: &str) -> bool {
        url.starts_with("postgres://") || url.starts_with("postgresql://")
    }
    fn options(config: &ConnectionConfig, _: &Path, host: Option<&str>) -> Result<sqlx::postgres::PgConnectOptions> {
        let options: sqlx::postgres::PgConnectOptions = config.url.parse()?;
        Ok(match host {
            Some(host) => options.host(host),
            None => options,
        })
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
    fn retryable(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::postgres::PgDatabaseError>())
            .is_some_and(|error| matches!(error.code(), "40001" | "40P01"))
    }
    fn aborts_transaction_scope(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .is_some()
    }
}

#[cfg(feature = "database-mysql")]
impl private::Sealed for sqlx::MySql {}
#[cfg(feature = "database-mysql")]
impl Backend for sqlx::MySql {
    fn accepts(url: &str) -> bool {
        url.starts_with("mysql://")
    }
    fn options(config: &ConnectionConfig, _: &Path, host: Option<&str>) -> Result<sqlx::mysql::MySqlConnectOptions> {
        let options: sqlx::mysql::MySqlConnectOptions = config.url.parse()?;
        Ok(match host {
            Some(host) => options.host(host),
            None => options,
        })
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
    fn retryable(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
            .is_some_and(|error| matches!(error.number(), 1205 | 1213))
    }
    fn invalidates_transaction(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
            .is_some_and(|error| error.number() == 1213)
    }
}

#[cfg(feature = "database-sqlite")]
impl private::Sealed for sqlx::Sqlite {}
#[cfg(feature = "database-sqlite")]
impl Backend for sqlx::Sqlite {
    fn accepts(url: &str) -> bool {
        url.starts_with("sqlite:")
    }
    fn options(
        config: &ConnectionConfig,
        base_path: &Path,
        host: Option<&str>,
    ) -> Result<sqlx::sqlite::SqliteConnectOptions> {
        if host.is_some() {
            return Err(crate::Error::msg(
                500,
                "SQLite does not support database host overrides",
            ));
        }
        let options: sqlx::sqlite::SqliteConnectOptions = config.url.parse()?;
        let path = options.get_filename();
        if path == Path::new(":memory:") || path.is_absolute() {
            return Ok(options);
        }

        let path = base_path.join(path);
        Ok(options.filename(path))
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
    fn retryable(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::sqlite::SqliteError>())
            .and_then(sqlx::error::DatabaseError::code)
            .and_then(|code| code.parse::<u32>().ok())
            .is_some_and(|code| code & 0xff == 5)
    }
}

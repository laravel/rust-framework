use std::path::Path;

use sqlx::Database;

use crate::Result;
use crate::config::database::ConnectionConfig;
#[cfg(any(
    feature = "database-sqlite",
    feature = "database-postgres",
    feature = "database-mysql"
))]
use crate::config::database::NativeOptions;

/// The supported `SQLx` backends. Driver implementations are enabled by database features.
pub trait Backend: Database<Connection: Sync> + Sync + private::Sealed {
    #[doc(hidden)]
    const INSERT_ID_FROM_RESULT: bool = false;
    #[doc(hidden)]
    fn clone_arguments(arguments: &Self::Arguments) -> Self::Arguments;
    #[doc(hidden)]
    fn initialize<'c>(
        connection: &'c mut Self::Connection,
        statements: &'c [sqlx::SqlStr],
    ) -> futures_util::future::BoxFuture<'c, sqlx::Result<()>>;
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
    fn last_insert_id(_: &Self::QueryResult) -> Result<Option<i64>> {
        Ok(None)
    }
    #[doc(hidden)]
    fn retryable(error: &crate::Error) -> bool;
    #[doc(hidden)]
    #[must_use]
    fn invalidates_transaction(_: &crate::Error) -> bool {
        false
    }
    #[doc(hidden)]
    #[must_use]
    fn aborts_transaction_scope(_: &crate::Error) -> bool {
        false
    }
}

mod private {
    pub trait Sealed {}
}

#[allow(unused_macros)]
macro_rules! connection_methods {
    () => {
        fn clone_arguments(arguments: &Self::Arguments) -> Self::Arguments {
            arguments.clone()
        }

        fn initialize<'c>(
            connection: &'c mut Self::Connection,
            statements: &'c [sqlx::SqlStr],
        ) -> futures_util::future::BoxFuture<'c, sqlx::Result<()>> {
            Box::pin(async move {
                for statement in statements {
                    sqlx::raw_sql(statement.clone()).execute(&mut *connection).await?;
                }
                Ok(())
            })
        }
    };
}

#[cfg(feature = "database-postgres")]
impl private::Sealed for sqlx::Postgres {}
#[cfg(feature = "database-postgres")]
impl Backend for sqlx::Postgres {
    connection_methods!();

    fn accepts(url: &str) -> bool {
        url.starts_with("postgres://") || url.starts_with("postgresql://")
    }
    fn options(config: &ConnectionConfig, _: &Path, host: Option<&str>) -> Result<sqlx::postgres::PgConnectOptions> {
        let options = match &config.native_options {
            Some(NativeOptions::Postgres(options)) => options.clone(),
            None => config.url.parse()?,
            #[allow(unreachable_patterns)]
            _ => return Err(crate::Error::msg(500, "Database native options do not use PostgreSQL")),
        };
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
    const INSERT_ID_FROM_RESULT: bool = true;

    connection_methods!();

    fn accepts(url: &str) -> bool {
        url.starts_with("mysql://")
    }
    fn options(config: &ConnectionConfig, _: &Path, host: Option<&str>) -> Result<sqlx::mysql::MySqlConnectOptions> {
        let options = match &config.native_options {
            Some(NativeOptions::MySql(options)) => options.clone(),
            None => config.url.parse()?,
            #[allow(unreachable_patterns)]
            _ => return Err(crate::Error::msg(500, "Database native options do not use MySQL")),
        };
        Ok(match host {
            Some(host) => options.host(host),
            None => options,
        })
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
    fn last_insert_id(result: &Self::QueryResult) -> Result<Option<i64>> {
        match result.last_insert_id() {
            0 => Ok(None),
            id => i64::try_from(id).map(Some).map_err(Into::into),
        }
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
    connection_methods!();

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
        let options = match &config.native_options {
            Some(NativeOptions::Sqlite(options)) => options.clone(),
            None => config.url.parse()?,
            #[allow(unreachable_patterns)]
            _ => return Err(crate::Error::msg(500, "Database native options do not use SQLite")),
        };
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
    fn last_insert_id(result: &Self::QueryResult) -> Result<Option<i64>> {
        Ok(Some(result.last_insert_rowid()))
    }
    fn retryable(error: &crate::Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::sqlite::SqliteError>())
            .and_then(sqlx::error::DatabaseError::code)
            .and_then(|code| code.parse::<u32>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6))
    }
}

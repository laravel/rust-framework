use std::io;
use std::path::Path;

use futures_util::future::BoxFuture;
use sqlx::Database;

use crate::config::database::Source;
use crate::{Error, Result};

/// The supported `SQLx` backends. Database features enable the driver implementations.
pub trait Backend: Database<Connection: Sync> + Sync + private::Sealed {
    #[doc(hidden)]
    const INSERT_ID_FROM_RESULT: bool = false;
    #[doc(hidden)]
    fn clone_arguments(arguments: &Self::Arguments) -> Self::Arguments;
    #[doc(hidden)]
    fn initialize<'c>(
        connection: &'c mut Self::Connection,
        statements: &'c [sqlx::SqlStr],
    ) -> BoxFuture<'c, sqlx::Result<()>>;
    #[doc(hidden)]
    fn native(source: &Source) -> Option<&<Self::Connection as sqlx::Connection>::Options>;
    #[doc(hidden)]
    #[must_use]
    fn accepts(source: &Source) -> bool {
        Self::native(source).is_some() || matches!(source, Source::Url(url) if has_scheme(url, Self::URL_SCHEMES))
    }
    #[doc(hidden)]
    fn options(
        source: &Source,
        base_path: &Path,
        host: Option<&str>,
    ) -> Result<<Self::Connection as sqlx::Connection>::Options>;
    /// Check that the host accepts TCP connections. The pool retries a refused host until its
    /// acquire timeout, as if the server were starting up, so this runs before the pool opens its
    /// first connection to fail at once instead, and lets another host be tried.
    #[doc(hidden)]
    fn reach(_: &<Self::Connection as sqlx::Connection>::Options) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    #[doc(hidden)]
    fn rows_affected(result: &Self::QueryResult) -> u64;
    #[doc(hidden)]
    fn last_insert_id(_: &Self::QueryResult) -> Result<Option<i64>> {
        Ok(None)
    }
    #[doc(hidden)]
    fn retryable(error: &Error) -> bool;
    #[doc(hidden)]
    #[must_use]
    fn invalidates_transaction(_: &Error) -> bool {
        false
    }
    #[doc(hidden)]
    #[must_use]
    fn aborts_transaction_scope(_: &Error) -> bool {
        false
    }
}

mod private {
    pub trait Sealed {}
}

fn has_scheme(url: &str, schemes: &[&str]) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| schemes.contains(&scheme))
}

#[cfg(feature = "database")]
fn connect_options<DB: Backend>(source: &Source) -> Result<<DB::Connection as sqlx::Connection>::Options> {
    match source {
        Source::Url(url) => Ok(url.parse()?),
        native => DB::native(native)
            .cloned()
            .ok_or_else(|| Error::msg(500, format!("Database options do not use {}", DB::NAME))),
    }
}

/// Open and drop a TCP connection to the host. A socket needs no check: the pool doesn't retry a missing one.
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
fn reach_tcp(address: Option<(&str, u16)>) -> BoxFuture<'_, io::Result<()>> {
    Box::pin(async move {
        if let Some(address) = address {
            tokio::net::TcpStream::connect(address).await?;
        }
        Ok(())
    })
}

macro_rules! connection_methods {
    () => {
        fn clone_arguments(arguments: &Self::Arguments) -> Self::Arguments {
            arguments.clone()
        }

        fn initialize<'c>(
            connection: &'c mut Self::Connection,
            statements: &'c [sqlx::SqlStr],
        ) -> BoxFuture<'c, sqlx::Result<()>> {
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

    fn native(source: &Source) -> Option<&sqlx::postgres::PgConnectOptions> {
        match source {
            Source::Postgres(options) => Some(options),
            _ => None,
        }
    }
    fn options(source: &Source, _: &Path, host: Option<&str>) -> Result<sqlx::postgres::PgConnectOptions> {
        let options = connect_options::<Self>(source)?;
        Ok(match host {
            Some(host) => options.host(host),
            None => options,
        })
    }
    fn reach(options: &sqlx::postgres::PgConnectOptions) -> BoxFuture<'_, io::Result<()>> {
        let tcp = options.get_socket().is_none() && !options.get_host().starts_with('/');
        reach_tcp(tcp.then(|| (options.get_host(), options.get_port())))
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
    fn retryable(error: &Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::postgres::PgDatabaseError>())
            .is_some_and(|error| matches!(error.code(), "40001" | "40P01"))
    }
    fn aborts_transaction_scope(error: &Error) -> bool {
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

    fn native(source: &Source) -> Option<&sqlx::mysql::MySqlConnectOptions> {
        match source {
            Source::MySql(options) => Some(options),
            _ => None,
        }
    }
    fn options(source: &Source, _: &Path, host: Option<&str>) -> Result<sqlx::mysql::MySqlConnectOptions> {
        let options = connect_options::<Self>(source)?;
        Ok(match host {
            Some(host) => options.host(host),
            None => options,
        })
    }
    fn reach(options: &sqlx::mysql::MySqlConnectOptions) -> BoxFuture<'_, io::Result<()>> {
        reach_tcp(
            options
                .get_socket()
                .is_none()
                .then(|| (options.get_host(), options.get_port())),
        )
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
    fn retryable(error: &Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
            .is_some_and(|error| matches!(error.number(), 1205 | 1213))
    }
    fn invalidates_transaction(error: &Error) -> bool {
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

    fn native(source: &Source) -> Option<&sqlx::sqlite::SqliteConnectOptions> {
        match source {
            Source::Sqlite(options) => Some(options),
            _ => None,
        }
    }
    fn options(source: &Source, base_path: &Path, host: Option<&str>) -> Result<sqlx::sqlite::SqliteConnectOptions> {
        if host.is_some() {
            return Err(Error::msg(500, "SQLite does not support database host overrides"));
        }
        let options = connect_options::<Self>(source)?;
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
    fn retryable(error: &Error) -> bool {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|error| error.try_downcast_ref::<sqlx::sqlite::SqliteError>())
            .and_then(sqlx::error::DatabaseError::code)
            .and_then(|code| code.parse::<u32>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6))
    }
}

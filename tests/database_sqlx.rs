use std::time::Duration;

use futures_util::TryStreamExt as _;
use laravel::config::database::{CheckoutPing, ConnectionConfig, Database};
use laravel::db::sqlx::{self, Acquire, Executor, Sqlite};
use laravel::db::{Connection, DatabaseManager};

fn connection(config: ConnectionConfig) -> laravel::Result<Connection<Sqlite>> {
    DatabaseManager::new(&Database::default(), ".").connect(config)?.typed()
}

#[test]
fn checkout_policy_preserves_the_idle_default_and_boundary() {
    let policy = ConnectionConfig::new("sqlite::memory:").checkout_ping;
    assert_eq!(policy, CheckoutPing::default());
    assert!(!policy.should_ping(Duration::from_secs(60)));
    assert!(policy.should_ping(Duration::from_secs(61)));
    assert!(CheckoutPing::Always.should_ping(Duration::ZERO));
    assert!(!CheckoutPing::Never.should_ping(Duration::MAX));
}

#[tokio::test]
async fn retained_handle_follows_replacement_and_preserves_explicit_close() -> laravel::Result<()> {
    let connection = connection(ConnectionConfig::new("sqlite::memory:").max_connections(1))?;
    let handle = connection.sqlx();
    let old = connection.native_pool().await?;
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&handle).await?, 1);
    connection.disconnect();
    assert!(matches!(old.acquire().await, Err(sqlx::Error::PoolClosed)));
    let clone = handle.clone();
    let (first, second) = tokio::try_join!(
        sqlx::query_scalar::<_, i32>("SELECT 2").fetch_one(&handle),
        sqlx::query_scalar::<_, i32>("SELECT 3").fetch_one(&clone),
    )?;
    assert_eq!((first, second), (2, 3));
    connection.close().await;
    assert!(matches!(handle.acquire().await, Err(sqlx::Error::PoolClosed)));
    connection.disconnect();
    assert!(handle.acquire().await.is_ok());
    Ok(())
}

#[tokio::test]
async fn acquire_transactions_preparation_and_stream_release_one_connection() -> laravel::Result<()> {
    let connection = connection(ConnectionConfig::new("sqlite::memory:").max_connections(1))?;
    let handle = connection.sqlx();
    async fn generic<'a, A: Acquire<'a, Database = Sqlite>>(acquire: A) -> sqlx::Result<()> {
        let mut connection = acquire.acquire().await?;
        sqlx::query("CREATE TABLE records(value INTEGER)")
            .execute(&mut *connection)
            .await?;
        Ok(())
    }
    generic(&handle).await?;
    let mut tx = Acquire::begin(&handle).await?;
    sqlx::query("INSERT INTO records VALUES (7)").execute(&mut *tx).await?;
    tx.commit().await?;
    let statement = (&handle)
        .prepare(sqlx::SqlStr::from_static("SELECT value FROM records"))
        .await?;
    drop(statement);
    let mut stream = sqlx::query("SELECT value FROM records UNION ALL SELECT 8").fetch(&handle);
    assert!(stream.try_next().await?.is_some());
    drop(stream);
    let mut tx = handle.begin().await?;
    sqlx::query("INSERT INTO records VALUES (9)").execute(&mut *tx).await?;
    tx.rollback().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM records")
            .fetch_one(&handle)
            .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn native_errors_keep_variants_and_shutdown_cannot_reopen() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), ".");
    let connection = manager
        .connect(ConnectionConfig::new("sqlite::memory:").max_connections(1))?
        .typed::<Sqlite>()?;
    let handle = connection.sqlx();
    let error = sqlx::query("SELECT * FROM missing_table")
        .execute(&handle)
        .await
        .unwrap_err();
    assert!(matches!(error, sqlx::Error::Database(_)));
    let missing = sqlx::query("SELECT 1 WHERE 0").fetch_one(&handle).await.unwrap_err();
    assert!(matches!(missing, sqlx::Error::RowNotFound));
    manager.shutdown().await;
    connection.disconnect();
    assert!(matches!(handle.acquire().await, Err(sqlx::Error::PoolClosed)));
    Ok(())
}

#[tokio::test]
async fn native_handle_respects_enclosing_framework_transactions() -> laravel::Result<()> {
    let connection = connection(ConnectionConfig::new("sqlite::memory:").max_connections(2))?;
    connection
        .transaction(async |_| {
            assert!(matches!(
                connection.sqlx().acquire().await,
                Err(sqlx::Error::Configuration(_))
            ));
            assert!(connection.clone().outside_transaction().sqlx().acquire().await.is_ok());
            Ok(())
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn native_acquisition_keeps_timeout_and_configuration_errors_distinct() -> laravel::Result<()> {
    use laravel::time::ToSpan as _;
    let connection = connection(
        ConnectionConfig::new("sqlite::memory:")
            .max_connections(1)
            .acquire_timeout(20.milliseconds()),
    )?;
    let handle = connection.sqlx();
    let held = handle.acquire().await?;
    assert!(matches!(handle.acquire().await, Err(sqlx::Error::PoolTimedOut)));
    drop(held);
    assert!(handle.acquire().await.is_ok());
    let invalid = DatabaseManager::new(&Database::default(), ".")
        .connect(ConnectionConfig::new("sqlite::memory:").max_connections(0))?
        .typed::<Sqlite>()?;
    assert!(matches!(
        invalid.sqlx().acquire().await,
        Err(sqlx::Error::Configuration(_))
    ));
    Ok(())
}

#[tokio::test]
async fn retained_handle_keeps_its_entry_after_registry_reconfiguration() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), ".");
    manager.add_connection("original", ConnectionConfig::new("sqlite::memory:").max_connections(1));
    let connection = manager.connection("original")?.typed::<Sqlite>()?;
    let handle = connection.sqlx();
    sqlx::query("CREATE TABLE original(value INTEGER)")
        .execute(&handle)
        .await?;
    manager.add_connection("original", ConnectionConfig::new("invalid replacement"));
    manager.purge("original");
    sqlx::query("INSERT INTO original VALUES (1)").execute(&handle).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM original")
            .fetch_one(&handle)
            .await?,
        1
    );
    connection.close().await;
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires ISSUE585_MYSQL_URL pointing to an isolated MySQL database"]
async fn mysql_executor_acquire_and_native_transaction_follow_replacement() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), ".");
    let connection = manager
        .connect(
            ConnectionConfig::new(std::env::var("ISSUE585_MYSQL_URL")?)
                .checkout_ping(CheckoutPing::Always)
                .max_connections(1),
        )?
        .typed::<sqlx::MySql>()?;
    let handle = connection.sqlx();
    sqlx::query("CREATE TABLE IF NOT EXISTS issue585_records(value INTEGER)")
        .execute(&handle)
        .await?;
    let mut tx = handle.begin().await?;
    sqlx::query("INSERT INTO issue585_records VALUES (1)")
        .execute(&mut *tx)
        .await?;
    tx.rollback().await?;
    let old = connection.native_pool().await?;
    connection.disconnect();
    assert!(old.is_closed());
    let mut native = Acquire::acquire(&handle).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&mut *native).await?,
        1
    );
    drop(native);
    sqlx::query("DROP TABLE issue585_records").execute(&handle).await?;
    connection.close().await;
    Ok(())
}

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::TryStreamExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::{self, AnyConnection, DatabaseManager, Driver, sqlx::Sqlite};
use laravel::time::Timestamp;
use laravel::time::civil::{Date, DateTime, Time};

fn definition(url: impl Into<String>) -> ConnectionConfig {
    let mut config = ConnectionConfig::new(url);
    config.max_connections = 1;
    config
}

async fn primitive_and_transaction_contract(connection: AnyConnection) -> laravel::Result<()> {
    temporal_and_decimal_contract(&connection).await?;
    let binary_type = match connection.driver() {
        Driver::Postgres => "BYTEA",
        _ => "BLOB",
    };
    connection.query(db::sqlx::AssertSqlSafe(format!(
        "CREATE TEMPORARY TABLE neutral_records (id BIGINT PRIMARY KEY, email TEXT, active BOOLEAN, payload {binary_type}, rating DOUBLE PRECISION, optional_text TEXT)"
    ))).statement().await?;
    let id = 41_i64;
    let mut email = String::from("é' OR 1=1 -- {untrusted}");
    let active = true;
    let payload = vec![0_u8, 255, 39];
    let rating = 1.25_f64;
    let optional_text: Option<String> = None;
    let query = db::query!(
        connection,
        "INSERT INTO neutral_records VALUES ({id}, {email}, {active}, {payload}, {rating}, {optional_text})"
    );
    email.clear();
    let inserted = query.insert().await?;
    assert_eq!(inserted.rows_affected(), 1);
    match connection.driver() {
        Driver::Sqlite => assert_eq!(inserted.last_insert_id()?, Some(1)),
        _ => assert_eq!(inserted.last_insert_id()?, None),
    }
    let ids = [13_i64, id];
    let row = db::query!(connection, "SELECT * FROM neutral_records WHERE id IN ({ids*})")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(
        row.column_names(),
        ["id", "email", "active", "payload", "rating", "optional_text"]
    );
    assert_eq!(row.try_get::<i64>("id")?, 41);
    assert_eq!(row.try_get::<String>("email")?, "é' OR 1=1 -- {untrusted}");
    assert!(row.try_get::<bool>("active")?);
    assert_eq!(row.try_get::<Vec<u8>>("payload")?, payload);
    assert_eq!(row.try_get::<f64>("rating")?, 1.25);
    assert_eq!(row.try_get::<Option<String>>("optional_text")?, None);
    assert!(row.try_get::<String>("optional_text").is_err());
    assert!(row.try_get::<i64>("missing").is_err());
    assert!(row.try_get::<i64>(6_usize).is_err());
    assert!(row.try_get::<String>("id").is_err());
    assert!(email.is_empty());
    assert_eq!(ids, [13, 41]);

    let null = None::<i64>;
    assert_eq!(
        db::query!(connection, "SELECT {null}").scalar::<Option<i64>>().await?,
        Some(None)
    );
    let null_bool = None::<bool>;
    let null_small = None::<i16>;
    let null_integer = None::<i32>;
    let null_real = None::<f32>;
    let null_double = None::<f64>;
    let null_bytes = None::<Vec<u8>>;
    let nullable = db::query!(
        connection,
        "SELECT {null_bool}, {null_small}, {null_integer}, {null_real}, {null_double}, {null_bytes}"
    )
    .select_one()
    .await?
    .unwrap();
    assert_eq!(nullable.try_get::<Option<bool>>(0_usize)?, None);
    assert_eq!(nullable.try_get::<Option<i16>>(1_usize)?, None);
    assert_eq!(nullable.try_get::<Option<i32>>(2_usize)?, None);
    assert_eq!(nullable.try_get::<Option<f32>>(3_usize)?, None);
    assert_eq!(nullable.try_get::<Option<f64>>(4_usize)?, None);
    assert_eq!(nullable.try_get::<Option<Vec<u8>>>(5_usize)?, None);
    assert!(nullable.try_get::<i16>(1_usize).is_err());
    assert!(nullable.try_get::<Vec<u8>>(5_usize).is_err());
    assert_eq!(
        connection
            .query("SELECT id FROM neutral_records WHERE id = 0")
            .scalar::<i64>()
            .await?,
        None
    );
    assert!(
        connection
            .query("SELECT id, email FROM neutral_records")
            .scalar::<i64>()
            .await
            .is_err()
    );
    let number = -129_i16;
    assert!(
        db::query!(connection, "SELECT {number} AS narrow_integer")
            .scalar::<i8>()
            .await
            .is_err()
    );
    let number = 127_i16;
    assert_eq!(
        db::query!(connection, "SELECT {number} AS narrow_integer")
            .scalar::<i8>()
            .await?,
        Some(127)
    );
    let small_float = 2.5_f32;
    assert_eq!(
        db::query!(connection, "SELECT {small_float} AS small_float")
            .scalar::<f64>()
            .await?,
        Some(2.5)
    );
    let empty: Vec<i64> = vec![];
    assert!(
        db::query!(connection, "DELETE FROM neutral_records WHERE id NOT IN ({empty*})")
            .delete()
            .await
            .is_err()
    );
    assert_eq!(
        connection
            .query("SELECT COUNT(*) FROM neutral_records")
            .scalar::<i64>()
            .await?,
        Some(1)
    );

    let callbacks = Arc::new(AtomicUsize::new(0));
    let background = connection.clone();
    assert_eq!(
        tokio::spawn(async move {
            background
                .transaction_with_attempts(1, |tx| {
                    Box::pin(async move { tx.query("SELECT COUNT(*) FROM neutral_records").scalar::<i64>().await })
                })
                .await
        })
        .await??,
        Some(1)
    );
    let committed = Arc::clone(&callbacks);
    connection
        .transaction(move |tx| {
            let committed = Arc::clone(&committed);
            Box::pin(async move {
                let active = false;
                db::query!(tx, "UPDATE neutral_records SET active = {active}")
                    .update()
                    .await?;
                db::after_commit(move || async move {
                    committed.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await?;
                Ok(())
            })
        })
        .await?;
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(
        connection
            .query("SELECT active FROM neutral_records")
            .scalar::<bool>()
            .await?,
        Some(false)
    );
    let mut root = connection.begin().await?;
    let mut child = root.begin().await?;
    assert_eq!(child.level(), 2);
    child.query("DELETE FROM neutral_records").delete().await?;
    let discarded = Arc::clone(&callbacks);
    child
        .after_commit(move || async move {
            discarded.fetch_add(100, Ordering::SeqCst);
            Ok(())
        })
        .await?;
    child.commit().await?;
    root.rollback().await?;
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(
        connection
            .query("SELECT COUNT(*) FROM neutral_records")
            .scalar::<i64>()
            .await?,
        Some(1)
    );

    let rolled_back = Arc::clone(&callbacks);
    let error = connection
        .transaction(move |tx| {
            Box::pin(async move {
                tx.query("DELETE FROM neutral_records").delete().await?;
                tx.after_rollback(move || async move {
                    rolled_back.fetch_add(10, Ordering::SeqCst);
                    Ok(())
                })?;
                Err::<(), _>(laravel::Error::msg(422, "cancel operation"))
            })
        })
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 422);
    assert_eq!(callbacks.load(Ordering::SeqCst), 11);
    assert_eq!(
        connection
            .query("SELECT COUNT(*) FROM neutral_records")
            .scalar::<i64>()
            .await?,
        Some(1)
    );

    let mut cursor = connection.query("SELECT id FROM neutral_records").cursor();
    assert_eq!(cursor.try_next().await?.unwrap().try_get::<i64>(0_usize)?, 41);
    drop(cursor);
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(1),
            connection.query("SELECT COUNT(*) FROM neutral_records").scalar::<i64>()
        )
        .await??,
        Some(1)
    );
    let mut observed = vec![];
    connection
        .query("SELECT id FROM neutral_records")
        .each(|row| {
            let value = row.try_get::<i64>(0_usize);
            observed.push(value.as_ref().copied().unwrap());
            async move {
                value?;
                Ok(())
            }
        })
        .await?;
    assert_eq!(observed, [41]);
    let sets = connection
        .query("SELECT id FROM neutral_records")
        .select_result_sets()
        .await?;
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].rows[0].try_get::<i64>(0_usize)?, 41);
    let native_error = connection
        .query("SELECT missing FROM neutral_records")
        .select()
        .await
        .unwrap_err();
    assert!(native_error.is::<db::sqlx::Error>());
    connection.close().await;

    Ok(())
}

async fn temporal_and_decimal_contract(connection: &AnyConnection) -> laravel::Result<()> {
    let (time_type, datetime_type, timestamp_type, decimal_type) = match connection.driver() {
        Driver::Postgres => ("TIME(6)", "TIMESTAMP(6)", "TIMESTAMPTZ(6)", "NUMERIC(60,30)"),
        Driver::MySql => ("TIME(6)", "DATETIME(6)", "TIMESTAMP(6)", "DECIMAL(60,30)"),
        Driver::Sqlite => ("TEXT", "TEXT", "TEXT", "TEXT"),
    };
    connection.query(db::sqlx::AssertSqlSafe(format!(
        "CREATE TEMPORARY TABLE neutral_temporal (id INTEGER PRIMARY KEY, day DATE, clock {time_type}, local {datetime_type}, instant {timestamp_type}, amount {decimal_type})"
    ))).statement().await?;
    let day: Date = "2024-02-29".parse()?;
    let clock: Time = "23:17:41.123456".parse()?;
    let local: DateTime = "1999-12-31T23:17:41.123456".parse()?;
    let instant: Timestamp = "2024-02-29T23:17:41.654321+05:30".parse()?;
    let amount: db::Decimal = "-123456789012345678901234567890.123456789012345678901234567890".parse()?;
    let borrowed_day = Some(&day);
    let query = db::query!(
        connection,
        "INSERT INTO neutral_temporal VALUES (1, {borrowed_day}, {clock}, {local}, {instant}, {amount})"
    );
    assert_eq!(
        amount.to_string(),
        "-123456789012345678901234567890.123456789012345678901234567890"
    );
    query.insert().await?;
    let row = connection
        .query("SELECT * FROM neutral_temporal WHERE id = 1")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<Date>("day")?, day);
    assert_eq!(row.try_get::<Time>("clock")?, clock);
    assert_eq!(row.try_get::<DateTime>("local")?, local);
    assert_eq!(
        row.try_get::<Timestamp>("instant")?,
        "2024-02-29T17:47:41.654321Z".parse::<Timestamp>()?
    );
    assert_eq!(row.try_get::<db::Decimal>("amount")?, amount);
    assert_eq!(row.try_get::<Option<db::Decimal>>("amount")?, Some(amount.clone()));
    assert!(row.try_get::<f64>("amount").is_err());
    assert!(row.try_get::<Date>("amount").is_err());
    let borrowed = Some(&amount);
    db::query!(
        connection,
        "UPDATE neutral_temporal SET amount = {borrowed} WHERE id = 1"
    )
    .update()
    .await?;
    assert_eq!(
        connection
            .query("SELECT amount FROM neutral_temporal WHERE id = 1")
            .scalar::<db::Decimal>()
            .await?,
        Some(amount)
    );

    let day = None::<Date>;
    let clock = None::<Time>;
    let local = None::<DateTime>;
    let instant = None::<Timestamp>;
    let amount = None::<db::Decimal>;
    let mut tx = connection.begin().await?;
    db::query!(
        tx,
        "INSERT INTO neutral_temporal VALUES (2, {day}, {clock}, {local}, {instant}, {amount})"
    )
    .insert()
    .await?;
    tx.commit().await?;
    let row = connection
        .query("SELECT * FROM neutral_temporal WHERE id = 2")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<Option<Date>>("day")?, None);
    assert_eq!(row.try_get::<Option<Time>>("clock")?, None);
    assert_eq!(row.try_get::<Option<DateTime>>("local")?, None);
    assert_eq!(row.try_get::<Option<Timestamp>>("instant")?, None);
    assert_eq!(row.try_get::<Option<db::Decimal>>("amount")?, None);
    assert!(row.try_get::<Timestamp>("instant").is_err());
    assert!(row.try_get::<db::Decimal>("amount").is_err());

    let past: Timestamp = "1969-12-31T23:59:59.123456Z".parse()?;
    let result = db::query!(connection, "SELECT {past} AS before_epoch")
        .scalar::<Timestamp>()
        .await;
    if connection.driver() == Driver::MySql {
        assert!(result.is_err());
    } else {
        assert_eq!(result?, Some(past));
    }
    let precise: DateTime = "1999-12-31T23:59:59.123456789".parse()?;
    let expected: DateTime = match connection.driver() {
        Driver::Postgres => "1999-12-31T23:59:59.123457".parse()?,
        Driver::MySql => "1999-12-31T23:59:59.123456".parse()?,
        Driver::Sqlite => precise,
    };
    assert_eq!(
        db::query!(connection, "SELECT {precise} AS fractional_datetime")
            .scalar::<DateTime>()
            .await?,
        Some(expected)
    );
    if connection.driver() == Driver::Sqlite {
        assert!(
            connection
                .query("SELECT '2016-12-31T23:59:60Z'")
                .scalar::<Timestamp>()
                .await
                .is_err()
        );
        assert!(connection.query("SELECT 0.1").scalar::<db::Decimal>().await.is_err());
        assert!(
            connection
                .query("SELECT 'not a decimal'")
                .scalar::<db::Decimal>()
                .await
                .is_err()
        );
        assert!(connection.query("SELECT '2024-02-30'").scalar::<Date>().await.is_err());
    }

    Ok(())
}

#[tokio::test]
async fn neutral_sqlite_queries_and_transactions() -> laravel::Result<()> {
    primitive_and_transaction_contract(
        DatabaseManager::new(&Database::default(), "/tmp").connect(definition("sqlite::memory:"))?,
    )
    .await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn neutral_postgres_queries_and_transactions() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let config = definition(std::env::var("OMEGA_TEST_POSTGRES_URL")?);
    let connection = manager.connect(config.clone())?;
    assert_eq!(connection.driver(), Driver::Postgres);
    let row = connection
        .query("SELECT 17::int4 AS id, now() AS unsupported")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<i64>("id")?, 17);
    assert!(row.try_get::<String>("unsupported").is_err());
    for sql in [
        "SELECT 'infinity'::date",
        "SELECT '-infinity'::date",
        "SELECT '50000-01-01'::date",
    ] {
        assert!(
            connection
                .query(db::sqlx::AssertSqlSafe(sql))
                .scalar::<Date>()
                .await
                .is_err()
        );
    }
    for sql in [
        "SELECT 'infinity'::timestamp",
        "SELECT '-infinity'::timestamp",
        "SELECT '294000-01-01'::timestamp",
    ] {
        assert!(
            connection
                .query(db::sqlx::AssertSqlSafe(sql))
                .scalar::<DateTime>()
                .await
                .is_err()
        );
    }
    assert!(
        connection
            .query("SELECT 'infinity'::timestamptz")
            .scalar::<Timestamp>()
            .await
            .is_err()
    );
    assert!(
        connection
            .query("SELECT '24:00:00'::time")
            .scalar::<Time>()
            .await
            .is_err()
    );
    assert!(
        connection
            .query("SELECT 'NaN'::numeric")
            .scalar::<db::Decimal>()
            .await
            .is_err()
    );
    connection.close().await;
    primitive_and_transaction_contract(manager.connect(config)?).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable database"]
async fn neutral_mysql_queries_and_transactions() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let config = definition(std::env::var("OMEGA_TEST_MYSQL_URL")?);
    let connection = manager.connect(config.clone())?;
    let row = connection
        .query("SELECT CAST(18446744073709551615 AS UNSIGNED) AS id, CURRENT_TIMESTAMP AS unsupported")
        .select_one()
        .await?
        .unwrap();
    assert!(row.try_get::<i64>("id").is_err());
    assert!(row.try_get::<String>("unsupported").is_err());
    connection.close().await;
    primitive_and_transaction_contract(manager.connect(config)?).await
}

#[tokio::test]
async fn default_macros_share_typed_pools_capture_identity_and_isolate_scoped_defaults() -> laravel::Result<()> {
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            for name in ["primary", "reporting"] {
                config
                    .database
                    .connections
                    .insert(name.into(), definition("sqlite::memory:"));
            }
        })
        .create();
    let manager = app.resolve::<DatabaseManager>().await;
    let primary = manager.connection()?;
    let typed = primary.typed::<Sqlite>()?;
    assert_eq!(typed.pool().await?.size(), 0);
    for (name, value) in [("primary", 17), ("reporting", 29)] {
        let connection = manager.named(name)?;
        connection
            .query("CREATE TABLE records (value INTEGER)")
            .statement()
            .await?;
        db::query!(connection, "INSERT INTO records VALUES ({value})")
            .insert()
            .await?;
    }
    assert_eq!(typed.pool().await?.size(), 1);
    assert_eq!(
        typed.query("SELECT value FROM records").scalar::<i64>().await?,
        Some(17)
    );
    app.scope(async {
        let captured = db::query!("SELECT value FROM records");
        db::using_connection("reporting", async {
            assert_eq!(captured.scalar::<i64>().await?, Some(17));
            assert_eq!(db::query!("SELECT value FROM records").scalar::<i64>().await?, Some(29));
            Ok::<_, laravel::Error>(())
        })
        .await?;
        let branch = |name, expected| async move {
            db::using_connection(name, async move {
                tokio::task::yield_now().await;
                assert_eq!(db::connection()?.name(), name);
                assert_eq!(
                    db::query!("SELECT value FROM records").scalar::<i64>().await?,
                    Some(expected)
                );
                Ok::<_, laravel::Error>(())
            })
            .await
        };
        let (primary, reporting) = tokio::join!(branch("primary", 17), branch("reporting", 29));
        primary?;
        reporting?;
        let connection = db::connection()?;
        let mut tx = connection.begin().await?;
        assert_eq!(tx.query("SELECT value FROM records").scalar::<i64>().await?, Some(17));
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                db::query!("SELECT value FROM records").scalar::<i64>(),
            )
            .await
            .is_err(),
            "a default query must not borrow the transaction's only lease"
        );
        tx.rollback().await?;
        connection.set_record_modification_state(true);
        assert!(connection.typed::<Sqlite>()?.has_modified_records());
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.scope(async {
        assert!(!db::connection().unwrap().has_modified_records());
    })
    .await;
    manager.add_connection("primary", definition("sqlite::memory:"));
    assert_eq!(
        primary.query("SELECT value FROM records").scalar::<i64>().await?,
        Some(17)
    );
    assert!(
        manager
            .connection()?
            .query("SELECT value FROM records")
            .select()
            .await
            .is_err()
    );
    assert!(manager.named("missing").is_err());
    manager.add_connection("unsupported", definition("unknown://credentials-must-not-leak"));
    assert!(
        !manager
            .named("unsupported")
            .unwrap_err()
            .to_string()
            .contains("credentials")
    );

    Ok(())
}

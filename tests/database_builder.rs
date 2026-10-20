use std::sync::{Arc, Mutex};

use futures_util::TryStreamExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database, Endpoint};
use laravel::db::{self, AnyConnection, AnyRow, DatabaseManager, Decode, Driver, Value, col};
use laravel::numeric::Decimal;
use laravel::time::civil::Date;

#[derive(Debug, PartialEq, db::FromRow)]
struct User {
    id: i64,
    email: String,
    votes: i64,
}

/// A column type of the application's own, decoded through the unsealed trait...
#[derive(Debug, PartialEq)]
struct Email(String);

impl Decode for Email {
    fn decode(row: &AnyRow, index: usize) -> laravel::Result<Self> {
        String::decode(row, index).map(Self)
    }
}

fn definition(url: impl Into<String>) -> ConnectionConfig {
    let mut config = ConnectionConfig::new(url);
    config.max_connections = 1;
    config
}

async fn create_tables(connection: &AnyConnection) -> laravel::Result<()> {
    let (key, json, date) = match connection.driver() {
        Driver::Postgres => ("BIGSERIAL PRIMARY KEY", "JSONB", "DATE"),
        Driver::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "JSON", "DATE"),
        Driver::Sqlite => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    for table in ["builder_archive", "builder_users"] {
        connection
            .query(db::sqlx::AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
            .statement()
            .await?;
    }
    connection
        .query(db::sqlx::AssertSqlSafe(format!(
            "CREATE TABLE builder_users (id {key}, email VARCHAR(255) NOT NULL UNIQUE, votes BIGINT NOT NULL, \
             options {json}, joined_on {date}, team VARCHAR(255))"
        )))
        .statement()
        .await?;
    connection
        .query("CREATE TABLE builder_archive (id BIGINT PRIMARY KEY, email VARCHAR(255) NOT NULL)")
        .statement()
        .await?;

    Ok(())
}

/// Every builder operation, run against a real database of each dialect...
async fn builder_contract(connection: &AnyConnection) -> laravel::Result<()> {
    create_tables(connection).await?;
    let users = || connection.table("builder_users");
    let joined: Date = "2026-03-14".parse()?;

    let taylor: [(&str, Value); 5] = [
        ("email", "Taylor@Laravel.com".into()),
        ("votes", 10_i64.into()),
        (
            "options",
            serde_json::json!({"theme": "dark", "languages": ["en", "nl"]}).into(),
        ),
        ("joined_on", joined.into()),
        ("team", "core".into()),
    ];
    let taylor = users().insert_get_id(taylor).await?;
    let others: [[(&str, Value); 3]; 2] = [
        [
            ("email", "jess@example.com".into()),
            ("votes", 3_i64.into()),
            ("team", "core".into()),
        ],
        [
            ("votes", 7_i64.into()),
            ("email", "50%_off@example.com".into()),
            ("team", None::<&str>.into()),
        ],
    ];
    let inserted = users().insert_many(others).await?;
    assert_eq!(inserted, 2);
    assert_eq!(users().insert_many(Vec::<Vec<(&str, Value)>>::new()).await?, 0);

    let all: Vec<User> = users().select(["id", "email", "votes"]).order_by("id").get_as().await?;
    assert_eq!(all.len(), 3);
    assert_eq!(
        all[0],
        User {
            id: taylor,
            email: "Taylor@Laravel.com".into(),
            votes: 10
        }
    );
    assert_eq!(all[2].email, "50%_off@example.com");

    // Filters, empty lists and grouping by construction...
    let none: Vec<i64> = Vec::new();
    assert_eq!(users().filter(col("id").is_in(none.clone())).count().await?, 0);
    assert_eq!(users().filter(col("id").not_in(none)).count().await?, 3);
    assert_eq!(
        users()
            .filter(col("votes").gt(5))
            .filter(col("team").eq("core").or(col("team").is_null()))
            .count()
            .await?,
        2
    );
    assert_eq!(users().filter(col("team").eq(None::<&str>)).count().await?, 1);
    assert_eq!(users().filter(!col("votes").between(3, 7)).count().await?, 1);
    let threshold = 5_i64;
    assert_eq!(
        users()
            .filter(db::raw!("votes > {threshold} or votes = 0"))
            .count()
            .await?,
        2
    );

    // Matching ignores case everywhere, and the helpers match wildcards literally...
    assert_eq!(users().filter(col("email").like("taylor%")).count().await?, 1);
    assert_eq!(
        users()
            .filter(col("email").like_case_sensitive("taylor%"))
            .count()
            .await?,
        0
    );
    assert_eq!(
        users()
            .filter(col("email").like_case_sensitive("Taylor%"))
            .count()
            .await?,
        1
    );
    assert_eq!(users().filter(col("email").starts_with("50%_")).count().await?, 1);
    assert_eq!(users().filter(col("email").starts_with("5")).count().await?, 1);
    assert_eq!(users().filter(col("email").contains("%")).count().await?, 1);
    assert_eq!(users().filter(col("email").ends_with("LARAVEL.COM")).count().await?, 1);

    // Dates and JSON...
    assert_eq!(users().filter(col("joined_on").year().eq(2026)).count().await?, 1);
    assert_eq!(users().filter(col("joined_on").month().eq(3)).count().await?, 1);
    assert_eq!(users().filter(col("joined_on").date().eq(joined)).count().await?, 1);
    assert_eq!(
        users().filter(col("options").json("theme").eq("dark")).count().await?,
        1
    );
    assert_eq!(
        users()
            .filter(col("options").json("languages->1").eq("nl"))
            .count()
            .await?,
        1
    );
    assert_eq!(
        users()
            .filter(col("options").json("languages").json_contains("nl"))
            .count()
            .await?,
        1
    );
    assert_eq!(
        users()
            .filter(col("options").json("languages").json_contains("fr"))
            .count()
            .await?,
        0
    );

    // Reads and aggregates...
    let email: Option<Email> = users().filter(col("id").eq(taylor)).value("email").await?;
    assert_eq!(email, Some(Email("Taylor@Laravel.com".into())));
    let missing: Option<String> = users().filter(col("id").eq(-1)).value("email").await?;
    assert_eq!(missing, None);
    let votes: Vec<i64> = users().order_by(col("votes").desc()).pluck("votes").await?;
    assert_eq!(votes, [10, 7, 3]);
    let teams: Vec<Option<String>> = users().order_by("id").pluck("team").await?;
    assert_eq!(teams, [Some("core".into()), Some("core".into()), None]);
    assert!(users().filter(col("votes").gt(9)).exists().await?);
    assert!(!users().filter(col("votes").gt(99)).exists().await?);
    assert_eq!(users().max::<i64>("votes").await?, Some(10));
    assert_eq!(users().min::<i64>("votes").await?, Some(3));
    assert_eq!(users().filter(col("votes").gt(99)).max::<i64>("votes").await?, None);
    assert_eq!(users().sum("votes").await?, Decimal::from(20));
    assert_eq!(
        users().filter(col("votes").gt(99)).sum("votes").await?,
        Decimal::from(0)
    );
    let average = users().filter(col("votes").ne(3)).avg("votes").await?.unwrap();
    assert_eq!(average.with_scale(2), "8.50".parse::<Decimal>()?);
    assert_eq!(users().select(["team"]).group_by(["team"]).count().await?, 2);
    assert_eq!(users().select(["team"]).distinct().count().await?, 2);
    assert_eq!(users().order_by("id").limit(2).count().await?, 2);
    assert_eq!(
        users()
            .order_by("id")
            .offset(1)
            .first_as::<User>()
            .await?
            .unwrap()
            .votes,
        3
    );
    let first = users().order_by(col("votes").desc()).first().await?.unwrap();
    assert_eq!(first.try_get::<i64>("id")?, taylor);

    // Joins, subqueries, unions and sorts...
    connection
        .table("builder_archive")
        .insert_using(
            ["id", "email"],
            users().select(["id", "email"]).filter(col("team").is_null()),
        )
        .await?;
    let archived = users()
        .join("builder_archive as a", col("a.id").eq(col("builder_users.id")))
        .select(["builder_users.email"])
        .pluck::<String>("builder_users.email")
        .await?;
    assert_eq!(archived, ["50%_off@example.com"]);
    let unarchived = users()
        .left_join("builder_archive", col("builder_archive.id").eq(col("builder_users.id")))
        .filter(col("builder_archive.id").is_null())
        .count()
        .await?;
    assert_eq!(unarchived, 2);
    let archive_ids = connection.table("builder_archive").select(["id"]);
    assert_eq!(users().filter(col("id").is_in(archive_ids)).count().await?, 1);
    let combined: Vec<String> = users()
        .select(["email"])
        .filter(col("votes").gt(5))
        .union(connection.table("builder_archive").select(["email"]))
        .order_by("email")
        .pluck("email")
        .await?;
    assert_eq!(combined, ["50%_off@example.com", "Taylor@Laravel.com"]);
    let totals = users()
        .select([col("team"), db::raw!("count(*) as total")])
        .group_by(["team"])
        .having(db::raw!("count(*)").gt(1))
        .get()
        .await?;
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].try_get::<i64>("total")?, 2);
    let latest = connection
        .table("builder_archive")
        .select(["email"])
        .filter(col("builder_archive.id").eq(col("builder_users.id")))
        .limit(1);
    let row = users()
        .select(["id"])
        .add_select_as(latest, "archived_email")
        .filter(col("votes").eq(7))
        .first()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<String>("archived_email")?, "50%_off@example.com");
    assert_eq!(users().in_random_order().get().await?.len(), 3);

    // Writes...
    assert_eq!(users().filter(col("id").eq(taylor)).increment("votes", 5).await?, 1);
    assert_eq!(users().filter(col("id").eq(taylor)).decrement("votes", 1_i64).await?, 1);
    assert!(users().increment("votes", "five").await.is_err());
    assert_eq!(
        users().filter(col("id").eq(taylor)).value::<i64>("votes").await?,
        Some(14)
    );
    assert_eq!(
        users()
            .filter(col("team").is_null())
            .update([("team", "growth")])
            .await?,
        1
    );
    let limited = users()
        .order_by(col("votes").desc())
        .limit(2)
        .update([("votes", 1_i64)])
        .await?;
    assert_eq!(limited, 2);
    assert_eq!(users().filter(col("votes").eq(1)).count().await?, 2);

    let rows: [[(&str, Value); 2]; 2] = [
        [("email", "jess@example.com".into()), ("votes", 99_i64.into())],
        [("email", "new@example.com".into()), ("votes", 4_i64.into())],
    ];
    let ignored = users().insert_or_ignore(rows).await?;
    assert_eq!(ignored, 1);
    let rows: [[(&str, Value); 2]; 2] = [
        [("email", "jess@example.com".into()), ("votes", 42_i64.into())],
        [("email", "upserted@example.com".into()), ("votes", 5_i64.into())],
    ];
    users().upsert(rows, ["email"], ["votes"]).await?;
    assert_eq!(
        users()
            .filter(col("email").eq("jess@example.com"))
            .value::<i64>("votes")
            .await?,
        Some(42)
    );
    assert_eq!(users().count().await?, 5);
    assert!(
        users()
            .upsert([[("email", "x")]], Vec::<&str>::new(), ["votes"])
            .await
            .is_err()
    );

    // Keyset streams page through every row, respecting the query's own limit...
    let ids: Vec<i64> = users()
        .lazy_by_id(2)
        .and_then(|row| async move { row.try_get::<i64>("id") })
        .try_collect()
        .await?;
    assert_eq!(ids.len(), 5);
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    let limited: Vec<AnyRow> = users()
        .order_by(col("id").desc())
        .limit(3)
        .lazy_by_id(2)
        .try_collect()
        .await?;
    assert_eq!(limited.len(), 3);
    let mut sizes = Vec::new();
    users()
        .chunk_by_id(2, async |rows| {
            sizes.push(rows.len());
            Ok(())
        })
        .await?;
    assert_eq!(sizes, [2, 2, 1]);
    let missing_key: laravel::Result<Vec<AnyRow>> = users().select(["email"]).lazy_by_id(1).try_collect().await;
    assert!(missing_key.is_err());
    let mut cursor = users().order_by("id").cursor_as::<User>();
    assert_eq!(cursor.try_next().await?.unwrap().id, taylor);
    drop(cursor);

    // Transactions borrow the builder's receiver...
    let result: laravel::Result<()> = connection
        .transaction(async |tx| {
            tx.table("builder_users").filter(col("id").eq(taylor)).delete().await?;
            assert_eq!(tx.table("builder_users").count().await?, 4);
            Err(laravel::Error::msg(500, "roll back"))
        })
        .await;
    assert!(result.is_err());
    assert_eq!(users().count().await?, 5);
    connection
        .transaction(async |tx| {
            let locked = tx
                .table("builder_users")
                .filter(col("id").eq(taylor))
                .lock_for_update()
                .first()
                .await?;
            assert!(locked.is_some());
            tx.table("builder_users").filter(col("id").eq(taylor)).delete().await?;
            Ok(())
        })
        .await?;
    assert_eq!(users().count().await?, 4);
    assert_eq!(users().filter(col("votes").lt(5)).delete().await?, 2);

    Ok(())
}

#[tokio::test]
async fn sqlite_builder_compiles_and_runs_every_operation() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let connection = manager.connect(definition("sqlite::memory:"))?;
    builder_contract(&connection).await?;

    let error = connection
        .table("builder_users")
        .filter(col("email").matches_full_text("taylor"))
        .get()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("full-text search on SQLite"), "{error}");

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_builder_compiles_and_runs_every_operation() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let connection = manager.connect(definition(std::env::var("OMEGA_TEST_POSTGRES_URL")?))?;
    builder_contract(&connection).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable database"]
async fn mysql_builder_compiles_and_runs_every_operation() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let connection = manager.connect(definition(std::env::var("OMEGA_TEST_MYSQL_URL")?))?;
    builder_contract(&connection).await
}

#[tokio::test]
async fn builders_route_reads_to_readers_and_keep_sticky_diagnostics_and_after_commit() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let writer = directory.path().join("writer.sqlite");
    let reader = directory.path().join("reader.sqlite");
    let url = |path: &std::path::Path| format!("sqlite://{}?mode=rwc", path.display());
    let (writer_url, reader_url) = (url(&writer), url(&reader));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            let mut primary = definition(writer_url);
            primary.read = Some(Endpoint::new(reader_url));
            primary.sticky = true;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), primary);
        })
        .create();

    for path in [&writer, &reader] {
        let config = definition(url(path));
        let connection = app.resolve::<DatabaseManager>().await.connect(config)?;
        connection
            .query("CREATE TABLE records (id INTEGER PRIMARY KEY, label TEXT)")
            .statement()
            .await?;
        connection.close().await;
    }
    let queries = Arc::new(Mutex::new(Vec::new()));
    app.resolve::<DatabaseManager>().await.connection()?.listen({
        let queries = Arc::clone(&queries);
        move |query| queries.lock().unwrap().push((query.sql.clone(), query.read))
    });

    app.scope(async {
        let record: [(&str, Value); 2] = [("id", 1_i64.into()), ("label", "written".into())];
        db::table("records").insert(record).await?;
        // Sticky reads follow the write to the writer...
        assert_eq!(db::table("records").count().await?, 1);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.scope(async {
        // A fresh scope reads from the reader, unless a lock forces the writer...
        assert_eq!(db::table("records").count().await?, 0);
        assert!(db::table("records").lock_for_update().first().await?.is_some());
        assert!(!db::connection()?.has_modified_records());

        let committed = Arc::new(Mutex::new(false));
        db::connection()?
            .transaction(async |tx| {
                tx.table("records")
                    .filter(col("id").eq(1))
                    .update([("label", "updated")])
                    .await?;
                let flag = Arc::clone(&committed);
                db::after_commit(move || async move {
                    *flag.lock().unwrap() = true;
                    Ok(())
                })
                .await?;
                assert!(!*committed.lock().unwrap());
                Ok(())
            })
            .await?;
        assert!(*committed.lock().unwrap());
        assert!(db::connection()?.has_modified_records());
        let label: Option<String> = db::table("records").value("label").await?;
        assert_eq!(label.as_deref(), Some("updated"));
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let queries = queries.lock().unwrap();
    assert!(queries.contains(&(r#"insert into "records" ("id", "label") values (?, ?)"#.into(), false)));
    assert!(queries.contains(&(r#"select count(*) as "aggregate" from "records""#.into(), true)));

    Ok(())
}

/// Handlers and spawned tasks require `Send` futures, including builders borrowing a transaction...
#[expect(dead_code, reason = "only compiled, to check the futures' auto traits")]
fn builder_futures_are_send(tx: &mut db::AnyTransaction<'_>) {
    fn send<T: Send>(_: T) {}

    send(db::table("users").get());
    send(db::table("users").update([("votes", 1)]));
    send(db::table("users").lazy_by_id(10));
    send(db::table("users").chunk_by_id(10, async |_rows| Ok(())));
    send(tx.table("users").filter(col("id").eq(1)).delete());
}

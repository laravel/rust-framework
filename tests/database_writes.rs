use crate::support::on_each_database;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

async fn orders() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection.schema().drop_if_exists("orders").await?;
    connection
        .schema()
        .create("orders", |table| {
            table.id();
            table.string("status");
            table.big_integer("customer_id").nullable();
        })
        .await?;
    db::query!(
        "INSERT INTO orders (status, customer_id) VALUES
         ('paid', 1), ('paid', 1), ('open', 2), ('paid', NULL), ('cancelled', 2)"
    )
    .insert()
    .await?;

    Ok(())
}

async fn a_locked_aggregate_keeps_the_lock_on_derived_queries(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        orders().await?;
        let driver = db::default_connection()?.driver();

        db::transaction(async |_| {
            let first_two = db::table("orders")
                .order_by("id")
                .limit(2)
                .lock_for_update()
                .count()
                .await?;
            assert_eq!(first_two, 2);

            if driver != db::Driver::Sqlite {
                let other = db::default_connection()?.outside_transaction();
                assert!(
                    other
                        .table("orders")
                        .filter(col("id").eq(1))
                        .lock_for_update()
                        .no_wait()
                        .count()
                        .await
                        .is_err(),
                    "row 1 should be locked by the limited count"
                );
                assert_eq!(
                    other
                        .table("orders")
                        .filter(col("id").eq(3))
                        .lock_for_update()
                        .no_wait()
                        .count()
                        .await?,
                    1,
                    "row 3 was past the limit and shouldn't be locked"
                );
            }
            Ok(())
        })
        .await?;

        let grouped = || db::table("orders").group_by(["status"]).lock_for_update();
        let distinct = || db::table("orders").select(["customer_id"]).distinct().shared_lock();
        let having = || {
            db::table("orders")
                .select([col("customer_id").sum().alias("total")])
                .having(col("customer_id").sum().gt(1))
                .lock_for_update()
        };

        if driver == db::Driver::Postgres {
            // PostgreSQL rejects row locks with group_by, distinct, and having, just as on `get`...
            assert!(grouped().count().await.is_err());
            assert!(distinct().count().await.is_err());
            assert!(having().count().await.is_err());
        } else {
            db::transaction(async |_| {
                assert_eq!(grouped().count().await?, 3);
                if driver != db::Driver::Sqlite {
                    let other = db::default_connection()?.outside_transaction();
                    assert!(
                        other
                            .table("orders")
                            .filter(col("id").eq(1))
                            .lock_for_update()
                            .no_wait()
                            .count()
                            .await
                            .is_err(),
                        "grouped count should hold its row lock"
                    );
                }
                Ok(())
            })
            .await?;

            db::transaction(async |_| {
                assert_eq!(distinct().count().await?, 3);
                if driver != db::Driver::Sqlite {
                    let other = db::default_connection()?.outside_transaction();
                    assert!(
                        other
                            .table("orders")
                            .filter(col("id").eq(1))
                            .lock_for_update()
                            .no_wait()
                            .count()
                            .await
                            .is_err(),
                        "distinct count should hold its shared lock"
                    );
                }
                Ok(())
            })
            .await?;

            db::transaction(async |_| {
                assert_eq!(having().count().await?, 1);
                if driver != db::Driver::Sqlite {
                    let other = db::default_connection()?.outside_transaction();
                    assert!(
                        other
                            .table("orders")
                            .filter(col("id").eq(1))
                            .lock_for_update()
                            .no_wait()
                            .count()
                            .await
                            .is_err(),
                        "having count should hold its row lock"
                    );
                }
                Ok(())
            })
            .await?;
        }

        let union = db::union([
            db::table("orders").filter(col("status").eq("paid")),
            db::table("orders").filter(col("status").eq("open")),
        ])
        .lock_for_update();
        let error = union.count().await.expect_err("a union can't lock rows");
        assert!(error.to_string().contains("can't lock rows"), "{error}");

        Ok(())
    })
    .await
}

/// PostgreSQL and SQLite let an upsert's update read the table through its alias, as Laravel
/// Classic does. MySQL has no alias on an insert's table.
async fn upserts_read_the_tables_alias(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        connection.schema().drop_if_exists("page_views").await?;
        connection
            .schema()
            .create("page_views", |table| {
                table.string("path").primary();
                table.integer("views");
            })
            .await?;
        let record = |views: i64| {
            db::table("page_views as pv").upsert(
                [
                    values! { path: "/", views: views },
                    values! { path: "/about", views: views },
                ],
                ["path"],
                values! { views: col("pv.views") + db::excluded("views") },
            )
        };
        let inserted = record(2).await;
        if matches!(connection.driver(), db::Driver::MySql | db::Driver::MariaDb) {
            assert!(inserted.is_err(), "MySQL has no alias on an insert's table");
            return Ok(());
        }
        inserted?;
        record(3).await?;
        let views: Vec<(String, i64)> = db::table("page_views")
            .select(["path", "views"])
            .order_by("path")
            .get()
            .await?;
        assert_eq!(views, [("/".to_owned(), 5), ("/about".to_owned(), 5)]);

        Ok(())
    })
    .await
}

/// PostgreSQL rejects a lock beside an aggregate, so a locked aggregate reads its rows from a
/// locked derived table: the lock holds the rows it reads until the transaction ends, without
/// letting a prior `select` change what the aggregate computes.
async fn a_locked_aggregate_locks_the_rows_it_reads(app: Application) -> laravel::Result<()> {
    use std::sync::{Arc, Mutex};

    app.scope(async || {
        orders().await?;
        let driver = db::default_connection()?.driver();
        let statements = Arc::new(Mutex::new(Vec::new()));
        db::listen({
            let statements = Arc::clone(&statements);
            move |query| statements.lock().unwrap().push(query.sql.clone())
        });

        let paid = || db::table("orders").filter(col("status").eq("paid"));
        let check_exclusive_lock = || async move {
            if driver != db::Driver::Sqlite {
                let other = db::default_connection()?.outside_transaction();
                let taken = other
                    .table("orders")
                    .filter(col("status").eq("paid"))
                    .lock_for_update()
                    .no_wait()
                    .count()
                    .await;
                assert!(taken.is_err(), "the locked rows can't be locked again: {taken:?}");
            }
            laravel::Result::Ok(())
        };

        db::transaction(async |_| {
            assert_eq!(paid().lock_for_update().count().await?, 3);
            check_exclusive_lock().await
        })
        .await?;

        db::transaction(async |_| {
            assert_eq!(paid().lock_for_update().max::<i64>("customer_id").await?, Some(1));
            check_exclusive_lock().await
        })
        .await?;

        db::transaction(async |_| {
            assert_eq!(paid().shared_lock().sum::<i64>("customer_id").await?, Some(2));
            if driver != db::Driver::Sqlite {
                let other = db::default_connection()?.outside_transaction();
                assert_eq!(
                    other
                        .table("orders")
                        .filter(col("status").eq("paid"))
                        .shared_lock()
                        .no_wait()
                        .count()
                        .await?,
                    3,
                    "a shared lock should still allow another shared lock"
                );
                let taken = other
                    .table("orders")
                    .filter(col("status").eq("paid"))
                    .lock_for_update()
                    .no_wait()
                    .count()
                    .await;
                assert!(
                    taken.is_err(),
                    "a shared lock should block an exclusive lock: {taken:?}"
                );
            }
            Ok(())
        })
        .await?;

        // Prior `select` projections don't change what a plain locked aggregate reads...
        db::transaction(async |_| {
            assert_eq!(
                paid()
                    .select(["id"])
                    .lock_for_update()
                    .max::<i64>("customer_id")
                    .await?,
                Some(1)
            );
            assert_eq!(
                paid()
                    .select(["id as customer_id"])
                    .lock_for_update()
                    .max::<i64>("customer_id")
                    .await?,
                Some(1)
            );
            assert_eq!(
                paid()
                    .select([col("customer_id").sum().alias("total")])
                    .lock_for_update()
                    .count()
                    .await?,
                3
            );
            Ok(())
        })
        .await?;

        let statements = statements.lock().unwrap().clone();
        let aggregates: Vec<&String> = statements.iter().filter(|sql| sql.contains("aggregate")).collect();
        let expected = if driver == db::Driver::Sqlite { 6 } else { 7 };
        assert_eq!(aggregates.len(), expected, "{statements:#?}");
        let locks =
            |sql: &str| sql.contains("for update") || sql.contains("for share") || sql.contains("lock in share mode");
        for sql in aggregates {
            assert_eq!(locks(sql), driver != db::Driver::Sqlite, "{sql}");
            assert_eq!(sql.contains("aggregate_table"), driver != db::Driver::Sqlite, "{sql}");
        }
        Ok(())
    })
    .await
}

/// A table of rows with a unique key, for the inserts of more rows than one statement binds.
async fn entries() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection.schema().drop_if_exists("entries").await?;
    connection
        .schema()
        .create("entries", |table| {
            table.big_integer("id").primary();
            table.integer("votes");
        })
        .await
}

fn entry_rows(ids: std::ops::Range<i64>, votes: i64) -> Vec<db::Values> {
    ids.map(|id| values! { id: id, votes: votes }).collect()
}

/// The SQL of every statement that runs from now on, in order.
fn statements() -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let statements = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    db::listen({
        let statements = std::sync::Arc::clone(&statements);
        move |query| statements.lock().unwrap().push(query.sql.to_lowercase())
    });
    statements
}

async fn inserts_split_rows_past_the_parameter_limit(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;

        // 80,000 values, where PostgreSQL and MySQL bind 65,535 in a statement and SQLite 32,766.
        let inserted = db::table("entries").insert(entry_rows(0..40_000, 1)).await?;

        assert_eq!(inserted, 40_000);
        assert_eq!(db::table("entries").count().await?, 40_000);
        Ok(())
    })
    .await
}

async fn a_split_insert_is_whole_or_nothing(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        // The last row repeats the first row's key, so the last of the statements fails.
        let rows = || {
            let mut rows = entry_rows(0..39_999, 1);
            rows.push(values! { id: 0, votes: 1 });
            rows
        };

        let failed = db::table("entries").insert(rows()).await;

        assert!(
            repeats_a_key(&failed),
            "the repeated key should fail the insert: {failed:?}"
        );
        assert_eq!(db::table("entries").count().await?, 0);

        db::transaction(async |_| {
            db::table("entries").insert(values! { id: -1, votes: 1 }).await?;
            let failed = db::table("entries").insert(rows()).await;
            assert!(
                repeats_a_key(&failed),
                "the repeated key should fail the insert: {failed:?}"
            );
            Ok(())
        })
        .await?;

        let ids: Vec<i64> = db::table("entries").pluck("id").await?;
        assert_eq!(
            ids,
            [-1],
            "the transaction keeps its own row and none of the failed insert's"
        );
        Ok(())
    })
    .await
}

/// A handle from `outside_transaction` joins no transaction of the task, so its statements must
/// run on the transaction the split insert opens, or each would commit alone.
async fn a_split_insert_outside_the_tasks_transaction_is_whole_or_nothing(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        let mut rows = entry_rows(0..39_999, 1);
        rows.push(values! { id: 0, votes: 1 });
        let outside = db::default_connection()?.outside_transaction();

        let failed = outside.table("entries").insert(rows).await;

        assert!(
            repeats_a_key(&failed),
            "the repeated key should fail the insert: {failed:?}"
        );
        assert_eq!(db::table("entries").count().await?, 0);
        Ok(())
    })
    .await
}

async fn insert_or_ignore_and_upsert_split_rows_too(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        // The last ten rows repeat the keys of the first ten, which an earlier statement inserted.
        let mut rows = entry_rows(0..39_990, 1);
        rows.extend(entry_rows(0..10, 2));

        let inserted = db::table("entries").insert_or_ignore(rows).await?;

        assert_eq!(inserted, 39_990);
        assert_eq!(db::table("entries").count().await?, 39_990);

        entries().await?;
        db::table("entries").insert(entry_rows(0..40_000, 1)).await?;

        db::table("entries")
            .upsert(entry_rows(0..40_000, 7), ["id"], ["votes"])
            .await?;

        assert_eq!(db::table("entries").count().await?, 40_000);
        assert_eq!(db::table("entries").filter(col("votes").eq(7)).count().await?, 40_000);
        Ok(())
    })
    .await
}

async fn a_split_insert_checks_every_row_before_any_statement(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        let mut rows = entry_rows(0..40_000, 1);
        rows[20_000] = values! { id: 20_000, score: 1 };
        let statements = statements();

        let error = db::table("entries").insert(rows).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "row 20001 of the insert has different columns than row 1"
        );
        assert_eq!(error.location().map(|location| location.file()), Some(file!()));
        assert_eq!(*statements.lock().unwrap(), Vec::<String>::new());
        Ok(())
    })
    .await
}

async fn an_insert_splits_at_thirty_thousand_parameters(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        let statements = statements();

        db::table("entries").insert(entry_rows(0..15_000, 1)).await?;

        let one = std::mem::take(&mut *statements.lock().unwrap());
        assert_eq!(one.len(), 1, "30,000 values fit one statement: {:?}", kinds(&one));

        db::table("entries").insert(entry_rows(15_000..30_001, 1)).await?;

        let split = std::mem::take(&mut *statements.lock().unwrap());
        assert_eq!(kinds(&split), ["begin", "insert", "insert", "commit"]);
        Ok(())
    })
    .await
}

async fn an_insert_under_the_limit_is_one_statement(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        entries().await?;
        let statements = statements();

        db::table("entries").insert(entry_rows(0..3, 1)).await?;

        assert_eq!(kinds(&statements.lock().unwrap()), ["insert"]);
        Ok(())
    })
    .await
}

/// Whether an insert failed on a unique index, and not for another reason such as too many parameters.
fn repeats_a_key(result: &laravel::Result<u64>) -> bool {
    result.as_ref().is_err_and(|error| {
        error
            .downcast_ref::<db::sqlx::Error>()
            .and_then(db::sqlx::Error::as_database_error)
            .is_some_and(db::sqlx::error::DatabaseError::is_unique_violation)
    })
}

/// The first word of each statement.
fn kinds(statements: &[String]) -> Vec<&str> {
    statements
        .iter()
        .map(|sql| sql.split_whitespace().next().unwrap_or_default())
        .collect()
}

on_each_database! {
    a_locked_aggregate_keeps_the_lock_on_derived_queries => "laravel_writes_locked_aggregate",
    upserts_read_the_tables_alias => "laravel_writes_upsert_alias",
    a_locked_aggregate_locks_the_rows_it_reads => "laravel_writes_locked_aggregate_rows",
    inserts_split_rows_past_the_parameter_limit => "laravel_writes_split_insert",
    a_split_insert_is_whole_or_nothing => "laravel_writes_split_whole",
    a_split_insert_outside_the_tasks_transaction_is_whole_or_nothing => "laravel_writes_split_outside",
    insert_or_ignore_and_upsert_split_rows_too => "laravel_writes_split_conflicts",
    a_split_insert_checks_every_row_before_any_statement => "laravel_writes_split_checks",
    an_insert_splits_at_thirty_thousand_parameters => "laravel_writes_split_boundary",
    an_insert_under_the_limit_is_one_statement => "laravel_writes_one_statement",
}

//! `db::Array`: native arrays on PostgreSQL, JSON arrays on MySQL and SQLite, in raw SQL and in model columns.

use crate::support::on_each_database;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Array, Driver};
use laravel::model::{create, model};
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

#[model]
pub struct Build {
    pub id: i64,
    pub parents: Array<String>,
    pub shards: Option<Array<i64>>,
}

async fn builds() -> laravel::Result<Driver> {
    let connection = db::default_connection()?;
    let driver = connection.driver();
    connection.schema().drop_if_exists("builds").await?;
    let (id, text, bigint) = match driver {
        Driver::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT[]", "BIGINT[]"),
        Driver::Sqlite => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
        _ => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "JSON", "JSON"),
    };
    let sql = format!("CREATE TABLE builds (id {id}, parents {text} NOT NULL, shards {bigint})");
    connection.query(db::sqlx::AssertSqlSafe(sql)).statement().await?;
    Ok(driver)
}

async fn arrays_bind_and_read_back(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let driver = builds().await?;
        let parents = Array(vec!["a1".to_string(), "b2".to_string()]);
        let shards = Array(vec![1_i64, 2, 3]);
        let unsharded: Option<Array<i64>> = None;
        db::query!("INSERT INTO builds (id, parents, shards) VALUES (1, {parents}, {shards})")
            .insert()
            .await?;
        db::query!("INSERT INTO builds (id, parents, shards) VALUES (2, {parents}, {unsharded})")
            .insert()
            .await?;

        let rows = db::query!("SELECT parents, shards FROM builds ORDER BY id")
            .select()
            .await?;
        assert_eq!(rows[0].try_get::<Array<String>>("parents")?, parents);
        assert_eq!(rows[0].try_get::<Option<Array<i64>>>("shards")?, Some(shards));
        assert_eq!(rows[1].try_get::<Option<Array<i64>>>("shards")?, None);

        // PostgreSQL's array operators take a bound array.
        if driver == Driver::Postgres {
            let wanted = Array(vec!["b2".to_string(), "zz".to_string()]);
            let count = db::query!("SELECT COUNT(*) FROM builds WHERE parents && {wanted}")
                .scalar::<i64>()
                .await?;
            assert_eq!(count, Some(2));
            let parent = "a1".to_string();
            let count = db::query!("SELECT COUNT(*) FROM builds WHERE {parent} = ANY(parents)")
                .scalar::<i64>()
                .await?;
            assert_eq!(count, Some(2));
        }
        Ok(())
    })
    .await
}

async fn models_read_and_write_array_columns(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        builds().await?;
        let build = create!(Build {
            parents: Array(vec!["a1".to_string()]),
            shards: Some(Array(vec![4_i64, 5])),
        })
        .await?;
        let found = Build::find_or_fail(build.id).await?;
        assert_eq!(found.parents, Array(vec!["a1".to_string()]));
        assert_eq!(found.shards, Some(Array(vec![4, 5])));
        assert_eq!(found.parents.len(), 1, "an Array derefs to its Vec");
        Ok(())
    })
    .await
}

on_each_database! {
    arrays_bind_and_read_back => "laravel_test_arrays_raw",
    models_read_and_write_array_columns => "laravel_test_arrays_models",
}

#[cfg(feature = "database-sqlite")]
use std::path::Path;

use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::config::{Config, Env};
use laravel::db::DatabaseManager;
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
use laravel::db::{DatabaseBusy, DatabaseInspectionOptions, Driver};
use laravel::testing::MakesConsoleRequests;
#[cfg(feature = "database-sqlite")]
use laravel::testing::TestCommandResult;

#[cfg(feature = "database-sqlite")]
fn url(path: &Path) -> String {
    format!("sqlite://{}?mode=rwc", path.display())
}

#[cfg(feature = "database-sqlite")]
fn application(primary: &Path, reporting: &Path) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config({
            let primary = url(primary);
            let reporting = url(reporting);
            move |config: &mut Config, _| {
                config.database.default = "primary".into();
                config
                    .database
                    .connections
                    .insert("primary".into(), ConnectionConfig::new(primary));
                config
                    .database
                    .connections
                    .insert("reporting".into(), ConnectionConfig::new(reporting));
            }
        })
        .create()
}

#[cfg(feature = "database-sqlite")]
async fn fixture(app: &Application, connection: &str) -> laravel::Result<()> {
    let manager = app.resolve::<DatabaseManager>().await;
    let db = manager.connection(connection)?;
    db.query(
        "create table teams (tenant_id integer not null, id integer not null, \
         primary key (tenant_id, id))",
    )
    .statement()
    .await?;
    db.query(
        "create table `order items` (`tenant id` integer not null, id integer not null, status text default 'new', \
         note text null, primary key (`tenant id`, id), \
         foreign key (`tenant id`, id) references teams (tenant_id, id) on update restrict on delete cascade)",
    )
    .statement()
    .await?;
    db.query("create unique index `order items_status_unique` on `order items` (status, note)")
        .statement()
        .await?;
    db.query("insert into teams values (1, 1), (1, 2)").insert().await?;
    db.query("insert into `order items` (`tenant id`, id, status) values (1, 1, 'open'), (1, 2, 'closed')")
        .insert()
        .await?;
    db.query("create view open_items as select id from `order items` where status = 'open'")
        .statement()
        .await?;
    Ok(())
}

#[cfg(feature = "database-sqlite")]
fn json(result: &TestCommandResult) -> serde_json::Value {
    result.assert_successful();
    assert!(result.error_output().is_empty(), "{}", result.error_output());
    serde_json::from_str(result.output().trim()).expect("command stdout is one JSON document")
}

#[tokio::test]
#[cfg(feature = "database-sqlite")]
async fn database_show_json_inspects_only_the_named_connection_and_requested_expensive_metadata() -> laravel::Result<()>
{
    let directory = tempfile::tempdir()?;
    let secret = "database-password-marker";
    let app = application(
        &directory.path().join(format!("{secret}-primary.sqlite")),
        &directory.path().join(format!("{secret}-reporting.sqlite")),
    );
    fixture(&app, "primary").await?;
    fixture(&app, "reporting").await?;

    let default = json(&app.command("db:show --json").await);
    assert_eq!(default["platform"]["connection"], "primary");
    assert!(
        default["tables"]
            .as_array()
            .unwrap()
            .iter()
            .all(|table| table["rows"].is_null())
    );
    assert!(default.get("views").is_none());
    assert!(default.get("types").is_none());
    app.command("db:show")
        .await
        .assert_successful()
        .assert_output_contains("SQLite")
        .assert_output_contains("order items")
        .assert_output_contains("Not supported");

    let result = app
        .command("db:show --database=reporting --counts --views --types --json")
        .await;
    let report = json(&result);

    assert_eq!(report["platform"]["connection"], "reporting");
    assert_eq!(report["platform"]["driver"], "SQLite");
    assert_eq!(report["platform"]["open_connections"], serde_json::Value::Null);
    assert_eq!(report["support"]["open_connections"], false);
    assert_eq!(report["support"]["user_defined_types"], false);
    assert_eq!(report["types"], serde_json::json!([]));
    let items = report["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|table| table["table"] == "order items")
        .unwrap();
    assert_eq!(items["rows"], 2);
    assert_eq!(report["views"][0]["view"], "open_items");
    assert_eq!(report["views"][0]["rows"], 1);
    assert!(!result.output().contains(secret));
    Ok(())
}

#[tokio::test]
#[cfg(feature = "database-sqlite")]
async fn database_table_json_reports_composite_keys_indexes_foreign_keys_and_quoted_names() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = application(
        &directory.path().join("primary.sqlite"),
        &directory.path().join("reporting.sqlite"),
    );
    fixture(&app, "primary").await?;

    let result = app.command_args(["db:table", "order items", "--json"]).await;
    let report = json(&result);

    assert_eq!(report["table"]["schema_qualified_name"], "main.order items");
    assert_eq!(report["table"]["columns"], 4);
    assert!(
        report["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|column| { column["name"] == "status" && column["default"] == "'new'" && column["nullable"] == true })
    );
    assert!(
        report["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|index| { index["columns"] == serde_json::json!(["tenant id", "id"]) && index["primary"] == true })
    );
    assert!(
        report["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|index| { index["columns"] == serde_json::json!(["status", "note"]) && index["unique"] == true })
    );
    assert_eq!(
        report["foreign_keys"][0]["columns"],
        serde_json::json!(["tenant id", "id"])
    );
    assert_eq!(report["foreign_keys"][0]["foreign_table"], "teams");
    assert_eq!(report["foreign_keys"][0]["on_update"], "restrict");
    assert_eq!(report["foreign_keys"][0]["on_delete"], "cascade");

    let qualified = json(&app.command_args(["db:table", "main.order items", "--json"]).await);
    assert_eq!(qualified["table"]["name"], "order items");
    Ok(())
}

#[tokio::test]
#[cfg(feature = "database-sqlite")]
async fn table_selection_is_interactive_only_when_interaction_is_available() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = application(
        &directory.path().join("primary.sqlite"),
        &directory.path().join("reporting.sqlite"),
    );
    fixture(&app, "primary").await?;

    app.command("db:table")
        .expects_choice("Which table would you like to inspect?", "main.order items")
        .await
        .assert_successful()
        .assert_output_contains("main.order items");

    app.command("db:table --no-interaction")
        .await
        .assert_failed()
        .assert_error_output_contains("a table name is required");
    app.command("db:table --json")
        .await
        .assert_failed()
        .assert_error_output_contains("a table name is required");
    Ok(())
}

#[tokio::test]
#[cfg(feature = "database-sqlite")]
async fn missing_tables_and_missing_sqlite_files_fail_without_creating_data() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let primary = directory.path().join("primary.sqlite");
    let missing = directory.path().join("missing.sqlite");
    let app = application(&primary, &missing);
    fixture(&app, "primary").await?;

    app.command("db:table absent")
        .await
        .assert_failed()
        .assert_error_output_contains("table `absent` doesn't exist")
        .assert_error_output_contains("db:show");
    app.command("db:show --database=reporting --json")
        .await
        .assert_failed()
        .assert_error_output_contains("doesn't exist");
    app.command("db:show --database=unknown --json")
        .await
        .assert_failed()
        .assert_error_output_contains("unknown");
    assert!(!missing.exists(), "inspection created a missing SQLite database");
    Ok(())
}

#[tokio::test]
#[cfg(feature = "database-sqlite")]
async fn database_monitor_reports_sqlite_as_unsupported() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = application(
        &directory.path().join("primary.sqlite"),
        &directory.path().join("reporting.sqlite"),
    );
    fixture(&app, "primary").await?;

    app.command("db:monitor --databases=primary --max=0")
        .await
        .assert_successful()
        .assert_output_contains("primary")
        .assert_output_contains("UNSUPPORTED");
    Ok(())
}

#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
fn server_application(connection: ConnectionConfig) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config: &mut Config, _| {
            config.database.default = "inspection".into();
            config.database.connections.insert("inspection".into(), connection);
        })
        .create()
}

#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
async fn server_contract(connection: ConnectionConfig) -> laravel::Result<()> {
    let app = server_application(connection);
    let manager = app.resolve::<DatabaseManager>().await;
    let db = manager.default_connection()?;
    let driver = db.driver();

    db.schema()
        .create("inspection_teams", |table| {
            table.id();
            table.string("name").unique().comment("Visible name");
        })
        .await?;
    db.schema()
        .create("inspection_posts", |table| {
            table.id();
            table
                .foreign_id("team_id")
                .references("inspection_teams")
                .cascade_on_delete();
            table.string("title");
            table.index(["team_id", "title"]);
        })
        .await?;
    db.query("insert into inspection_teams (name) values ('Framework')")
        .insert()
        .await?;
    db.query("insert into inspection_posts (team_id, title) values (1, 'Inspection')")
        .insert()
        .await?;
    db.query("create view inspection_titles as select title from inspection_posts")
        .statement()
        .await?;
    if driver == Driver::Postgres {
        db.query("create type inspection_mood as enum ('ready', 'busy')")
            .statement()
            .await?;
    }

    let overview = db
        .inspect_database(DatabaseInspectionOptions {
            counts: true,
            views: true,
            types: true,
        })
        .await?;
    assert_eq!(overview.platform.connection, "inspection");
    assert!(overview.platform.size.is_some());
    assert!(overview.platform.open_connections.is_some());
    let posts = overview
        .tables
        .iter()
        .find(|table| table.table == "inspection_posts")
        .unwrap();
    assert_eq!(posts.rows, Some(1));
    assert!(posts.size.is_some());
    assert_eq!(overview.views.as_ref().unwrap()[0].rows, 1);
    assert_eq!(overview.support.user_defined_types, driver == Driver::Postgres);
    if driver == Driver::Postgres {
        assert!(
            overview
                .types
                .as_ref()
                .unwrap()
                .iter()
                .any(|kind| kind.name == "inspection_mood" && kind.kind == "enum")
        );
    } else {
        assert!(overview.types.as_ref().unwrap().is_empty());
    }

    let table = db.inspect_table("inspection_posts").await?;
    assert!(table.columns.iter().any(|column| column.name == "title"));
    assert!(table.indexes.iter().any(|index| index.columns == ["team_id", "title"]));
    assert!(table.foreign_keys.iter().any(|key| {
        key.columns == ["team_id"] && key.foreign_table == "inspection_teams" && key.on_delete == "cascade"
    }));

    let threshold = db
        .open_connection_count()
        .await?
        .expect("server databases report a count");
    app.scope(async || {
        let events = laravel::event::fake();
        app.command(&format!("db:monitor --max={threshold}"))
            .await
            .assert_successful();
        events
            .assert_dispatched_times::<DatabaseBusy>(1)
            .assert_dispatched_where::<DatabaseBusy>(|event| {
                event.connection_name == "inspection" && event.connections > 0
            });
        app.command("db:monitor --max=18446744073709551615")
            .await
            .assert_successful();
        events.assert_dispatched_times::<DatabaseBusy>(1);
    })
    .await;

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn database_inspection_runs_on_postgres() -> laravel::Result<()> {
    let connection =
        crate::support::fresh_database(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, "laravel_inspection").await?;
    server_contract(connection).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn database_inspection_runs_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    let connection = crate::support::fresh_database(&url, "laravel_inspection").await?;
    server_contract(connection).await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_requires_qualification_for_ambiguous_table_names() -> laravel::Result<()> {
    let mut connection = crate::support::fresh_database(
        &std::env::var("LARAVEL_TEST_POSTGRES_URL")?,
        "laravel_inspection_ambiguous",
    )
    .await?;
    connection.max_connections = 1;
    let app = server_application(connection);
    let manager = app.resolve::<DatabaseManager>().await;
    let db = manager.default_connection()?;
    db.query("create schema reporting").statement().await?;
    db.query("create table public.events (id bigint primary key)")
        .statement()
        .await?;
    db.query("create table reporting.events (id bigint primary key)")
        .statement()
        .await?;
    db.query("set search_path to public, reporting").statement().await?;

    let error = db.inspect_table("events").await.unwrap_err().to_string();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("public.events"), "{error}");
    assert!(error.contains("reporting.events"), "{error}");
    assert_eq!(db.inspect_table("reporting.events").await?.table.schema, "reporting");
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_reports_permissions_required_by_opt_in_counts() -> laravel::Result<()> {
    use laravel::db::sqlx::postgres::PgConnectOptions;

    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let admin = crate::support::fresh_database(&url, "laravel_inspection_permissions").await?;
    let app = server_application(admin);
    let manager = app.resolve::<DatabaseManager>().await;
    let db = manager.default_connection()?;
    db.query("create table private_reports (id bigint primary key)")
        .statement()
        .await?;
    db.query("drop role if exists laravel_inspection_limited")
        .statement()
        .await?;
    db.query("create role laravel_inspection_limited login password 'inspection-limited'")
        .statement()
        .await?;

    let options = url
        .parse::<PgConnectOptions>()?
        .username("laravel_inspection_limited")
        .password("inspection-limited")
        .database("laravel_inspection_permissions");
    let limited = server_application(ConnectionConfig::postgres(options));
    let manager = limited.resolve::<DatabaseManager>().await;
    let db = manager.default_connection()?;
    db.inspect_database(DatabaseInspectionOptions::default()).await?;
    let error = db
        .inspect_database(DatabaseInspectionOptions {
            counts: true,
            ..DatabaseInspectionOptions::default()
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.to_ascii_lowercase().contains("permission denied"), "{error}");
    Ok(())
}

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::testing::MakesConsoleRequests;

use crate::support::TempDir;

fn application(directory: &TempDir, env: Env) -> Application {
    let url = format!("sqlite://{}?mode=rwc", directory.join("tinker.sqlite").display());
    Application::configure()
        .replace_env(env)
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config
                .database
                .connections
                .insert("primary".into(), ConnectionConfig::new(url));
        })
        .create()
}

fn local(directory: &TempDir) -> Application {
    application(directory, Env::from_iter([("APP_ENV", "local")]))
}

#[tokio::test]
async fn statements_persist_on_a_file_database_and_a_sandbox_rolls_them_back() {
    let directory = TempDir::new("tinker");
    let app = local(&directory);

    app.command("tinker -e 'create table notes (body text)' -e \"insert into notes (body) values ('kept')\" -e 'select body from notes'")
        .await
        .assert_successful()
        .assert_output_contains("kept")
        .assert_error_output_contains("Done.")
        .assert_error_output_contains("1 row affected.")
        .assert_error_output_contains("(1 row)");

    app.command("tinker -e 'select body from notes'")
        .await
        .assert_successful()
        .assert_output_contains("kept");

    app.command("tinker --sandbox -e \"create table secret (body text); insert into secret (body) values ('temp'); select body from secret;\"")
        .await
        .assert_successful()
        .assert_output_contains("temp")
        .assert_error_output_contains("Rolled back the sandbox transaction.");

    app.command("tinker -e 'select body from secret'")
        .await
        .assert_exit_code(1);
}

#[tokio::test]
async fn a_statement_can_span_prompts_and_a_bad_statement_keeps_the_session_open() {
    let directory = TempDir::new("tinker-prompts");
    let app = local(&directory);

    app.command("tinker")
        .expects_question("local>", "select")
        .expects_question("->", "1 as value;")
        .expects_question("local>", "select from;")
        .expects_question("local>", "select 2 as value;")
        .expects_question("local>", ".exit")
        .await
        .assert_successful()
        .assert_output_contains("1")
        .assert_output_contains("2")
        .assert_error_output_contains(".help");
}

#[tokio::test]
async fn schema_and_connection_commands_use_the_open_database() {
    let directory = TempDir::new("tinker-schema");
    let app = local(&directory);

    app.command("tinker -e 'create table notes (body text)' -e .tables -e '.schema notes' -e .connection")
        .await
        .assert_successful()
        .assert_output_contains("notes")
        .assert_output_contains("body")
        .assert_output_contains("primary")
        .assert_output_contains("SQLite");

    app.command("tinker")
        .expects_question("local>", ".connection missing")
        .expects_question("local>", ".connection")
        .expects_question("local>", ".schema")
        .expects_question("local>", ".exit")
        .await
        .assert_successful()
        .assert_error_output_contains("missing")
        .assert_error_output_contains(".schema users")
        .assert_output_contains("primary");

    app.command("tinker --sandbox -e '.connection other'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("sandbox");
}

#[tokio::test]
async fn transaction_statements_are_refused_and_returning_prints_rows() {
    let directory = TempDir::new("tinker-returning");
    let app = local(&directory);

    app.command("tinker -e commit")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("--sandbox");

    app.command("tinker --sandbox -e commit")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("rolls back");

    app.command(
        "tinker -e 'create table notes (id integer primary key, body text)' -e \"insert into notes (body) values ('hello') returning body\"",
    )
    .await
    .assert_successful()
    .assert_output_contains("hello")
    .assert_error_output_contains("(1 row)");
}

#[tokio::test]
async fn sandbox_still_asks_in_production() {
    let directory = TempDir::new("tinker-production");
    let app = application(&directory, Env::default());

    app.command("tinker --sandbox -e .connection")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Command cancelled.")
        .assert_output_missing("primary");
}

#[tokio::test]
async fn sandbox_force_skips_the_production_confirmation() {
    let directory = TempDir::new("tinker-production-force");
    let app = application(&directory, Env::default());

    app.command("tinker --sandbox --force -e .connection")
        .await
        .assert_successful()
        .assert_output_contains("primary")
        .assert_error_output_contains("Rolled back the sandbox transaction.");
}

#[tokio::test]
async fn sandbox_refuses_cache_writes() {
    let directory = TempDir::new("tinker-cache");
    let app = local(&directory);
    let refused = "cache writes are not rolled back; disabled in --sandbox";

    app.command("tinker --sandbox -e '.cache put name Taylor'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(refused);

    app.command("tinker --sandbox -e '.cache forget name'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(refused);
}

#[tokio::test]
async fn a_with_query_that_calls_replace_prints_the_row() {
    let directory = TempDir::new("tinker-replace");
    let app = local(&directory);

    app.command("tinker -e \"with x as (select 'abc' as a) select replace(a,'a','z') from x\"")
        .await
        .assert_successful()
        .assert_output_contains("zbc")
        .assert_error_output_contains("(1 row)")
        .assert_error_output_missing("affected");
}

#[tokio::test]
async fn a_parenthesized_union_prints_both_rows() {
    let directory = TempDir::new("tinker-union");
    let app = local(&directory);

    // SQLite rejects a statement that starts with `(`, so this is the same union in a form it runs.
    app.command("tinker -e 'select * from (select 1) union select * from (select 2)'")
        .await
        .assert_successful()
        .assert_output_contains("1")
        .assert_output_contains("2")
        .assert_error_output_contains("(2 rows)")
        .assert_error_output_missing("affected");
}

async fn sandbox_continues_after_a_failed_statement(app: Application, before_insert: &[&str]) {
    app.command("tinker -e 'create table notes (body text)'")
        .await
        .assert_successful();

    app.command("tinker --sandbox -e 'savepoint user_sp'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Transaction statements stay out of the sandbox");

    let mut session = app
        .command("tinker --sandbox")
        .expects_question("local*>", "select missing_column from notes;");
    for sql in before_insert {
        session = session.expects_question("local*>", *sql);
    }
    session
        .expects_question("local*>", "insert into notes (body) values ('kept');")
        .expects_question("local*>", "select body from notes;")
        .expects_question("local*>", ".exit")
        .await
        .assert_successful()
        .assert_output_contains("kept")
        .assert_error_output_contains("missing_column")
        .assert_error_output_contains("Rolled back the sandbox transaction.");

    app.command("tinker -e 'select body from notes'")
        .await
        .assert_successful()
        .assert_output_missing("kept")
        .assert_error_output_contains("0 rows");
}

#[tokio::test]
async fn a_failed_sandbox_statement_does_not_block_the_next_insert() {
    let directory = TempDir::new("tinker-savepoint");
    sandbox_continues_after_a_failed_statement(local(&directory), &[]).await;
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_sandbox_continues_after_a_failed_statement() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let connection = crate::support::fresh_database(&url, "tinker_savepoint").await?;
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .create();
    sandbox_continues_after_a_failed_statement(app, &["do $$ begin commit; end $$;"]).await;
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_json_path_operator_prints_the_value() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let connection = crate::support::fresh_database(&url, "tinker_json_path").await?;
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .create();

    app.command("tinker --sandbox -e \"select '{\\\"a\\\":\\\"x\\\"}'::jsonb #>> '{a}' as v\"")
        .await
        .assert_successful()
        .assert_output_contains("x")
        .assert_error_output_contains("(1 row)")
        .assert_error_output_contains("Rolled back the sandbox transaction.");
    Ok(())
}

#[tokio::test]
async fn a_large_select_prints_100_rows_and_stops() {
    let directory = TempDir::new("tinker-limit");
    let app = local(&directory);

    app.command(
        "tinker -e 'create table marks (label text)' -e \"with recursive seq(n) as (select 1 union all select n + 1 from seq where n < 1000) insert into marks (label) select printf('n-%04d', n) from seq\" -e 'select label from marks order by label'",
    )
    .await
    .assert_successful()
    .assert_output_contains("n-0001")
    .assert_output_contains("n-0100")
    .assert_output_missing("n-0101")
    .assert_output_missing("n-1000")
    .assert_error_output_contains("more than 100 rows")
    .assert_error_output_contains("Showing the first 100 rows");
}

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
async fn sandbox_skips_the_production_confirmation() {
    let directory = TempDir::new("tinker-production");
    let app = application(&directory, Env::default());

    app.command("tinker --sandbox -e .connection")
        .await
        .assert_successful()
        .assert_output_contains("primary")
        .assert_error_output_contains("Rolled back the sandbox transaction.");
}

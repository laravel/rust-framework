use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesConsoleRequests;

fn application() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .create()
}

fn production() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

#[tokio::test]
async fn tinker_reads_configuration_and_prints_a_banner() {
    application()
        .command("tinker")
        .expects_question("local>", ".config app.name")
        .expects_question("local>", ".exit")
        .await
        .assert_successful()
        .assert_output_contains("Laravel")
        .assert_error_output_contains(&format!("Laravel {} (local)", laravel::VERSION))
        .assert_error_output_contains(".help");
}

#[tokio::test]
async fn console_and_c_run_a_statement_without_a_banner() {
    application()
        .command("console -e '.config app.env'")
        .await
        .assert_successful()
        .assert_output_contains("local")
        .assert_error_output_missing(".help");

    application()
        .command("c -e '.config app.env'")
        .await
        .assert_successful()
        .assert_output_contains("local");
}

#[cfg(not(feature = "database"))]
#[tokio::test]
async fn sql_needs_a_database_driver() {
    application()
        .command("tinker")
        .expects_question("local>", "select 1;")
        .expects_question("local>", ".exit")
        .await
        .assert_successful()
        .assert_error_output_contains("database-sqlite");

    application()
        .command("tinker -e 'select 1;'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("database-sqlite");
}

#[tokio::test]
async fn production_asks_before_opening_the_session() {
    production()
        .command("tinker")
        .expects_confirmation("Are you sure you want to run this command?", false)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Command cancelled.");

    production()
        .command("tinker --force -e '.config app.env'")
        .await
        .assert_successful()
        .assert_output_contains("production");
}

#[tokio::test]
async fn help_describes_tinker_and_its_console_alias() {
    let description = "Open a session against the booted application";

    application()
        .command("help tinker")
        .await
        .assert_successful()
        .assert_output_contains(description);

    application()
        .command("help console")
        .await
        .assert_successful()
        .assert_output_contains(description);
}

#[tokio::test]
async fn cache_commands_round_trip_a_string() {
    application()
        .command("tinker")
        .expects_question("local>", ".cache put name Taylor")
        .expects_question("local>", ".cache get name")
        .expects_question("local>", ".cache forget name")
        .expects_question("local>", ".cache get name")
        .expects_question("local>", ".exit")
        .await
        .assert_successful()
        .assert_output_contains("Taylor")
        .assert_output_contains("(not set)")
        .assert_error_output_contains("60 minutes");
}

#[tokio::test]
async fn config_hides_the_application_key() {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "local"),
            ("APP_KEY", "base64:tinker-secret-key"),
            ("APP_PREVIOUS_KEYS", "prev-key-alpha,prev-key-beta"),
        ]))
        .create();

    app.command("tinker -e '.config app.key' -e '.config app.previous_keys'")
        .await
        .assert_successful()
        .assert_output_contains("(set)")
        .assert_output_contains("2")
        .assert_output_missing("base64:tinker-secret-key")
        .assert_output_missing("prev-key-alpha");

    application()
        .command("tinker -e '.config app.key'")
        .await
        .assert_successful()
        .assert_output_contains("(not set)");

    application()
        .command("tinker -e '.config missing.path'")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("missing.path");
}

#[tokio::test]
async fn routes_are_listed_from_the_booted_application() {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/health", || async { "ok" });
            });
        })
        .create()
        .command("tinker -e .routes")
        .await
        .assert_successful()
        .assert_output_contains("/health")
        .assert_output_contains("GET");

    application()
        .command("tinker -e .routes")
        .await
        .assert_successful()
        .assert_output_contains("/_workflow/resume");
}

#[tokio::test]
async fn no_interaction_without_a_statement_exits() {
    application()
        .command("tinker --no-interaction")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("-e");
}

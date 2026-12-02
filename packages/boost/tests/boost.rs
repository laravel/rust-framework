use std::fs;

use laravel::Application;
use laravel::config::Env;
use laravel::testing::prelude::*;
use laravel_boost::{BoostServiceProvider, Diagnostics, boost_server};
use serde_json::{Value, json};

fn application(root: &std::path::Path) -> Application {
    Application::configure()
        .for_testing(root)
        .with_envs([("APP_NAME", "Bookings"), ("APP_URL", "https://bookings.test")])
        .with_providers(|providers| {
            providers.add(BoostServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/health", || async { "healthy" });
            });
        })
        .create()
}

#[tokio::test]
async fn provider_registers_commands_and_diagnostics_use_the_real_application() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"axum\"\nversion = \"0.8.8\"\n",
    )
    .unwrap();
    let app = application(directory.path());
    Diagnostics::new(&app).unwrap();

    app.scope(async || {
        let diagnostics = Diagnostics::current().unwrap();
        let info = diagnostics.application_info().unwrap();
        assert_eq!(info["name"], "Bookings");
        assert_eq!(info["packages"], json!([{"name": "axum", "version": "0.8.8"}]));
        assert_eq!(
            diagnostics.absolute_url(Some("/dashboard")).unwrap(),
            "https://bookings.test/dashboard"
        );
        assert!(
            diagnostics
                .routes()
                .as_array()
                .unwrap()
                .iter()
                .any(|route| route["uri"] == "/health")
        );

        let commands = diagnostics.commands().await;
        for command in ["boost:install", "boost:update", "mcp:start"] {
            assert!(
                commands
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["name"] == command)
            );
        }
    })
    .await;

    let tools = app.mcp(boost_server).tools().await;
    for tool in [
        "application-info",
        "database-connections",
        "database-schema",
        "get-absolute-url",
        "last-error",
        "list-commands",
        "list-routes",
        "read-log-entries",
    ] {
        tools.assert_listed(tool);
    }
    app.mcp(boost_server)
        .tool_named("application-info", json!({}))
        .await
        .assert_ok()
        .assert_see("Bookings");
}

#[tokio::test]
async fn install_preserves_user_instructions_and_existing_mcp_servers() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"bookings\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(root.join("AGENTS.md"), "Keep our domain rules.\n").unwrap();
    fs::write(
        root.join("opencode.json"),
        serde_json::to_vec_pretty(&json!({
            "$schema": "https://opencode.ai/config.json",
            "model": "custom/model",
            "mcp": {"servers": {"existing": {"type": "local", "command": ["existing"]}}}
        }))
        .unwrap(),
    )
    .unwrap();
    let app = application(root);

    app.command("boost:install").await.assert_successful();
    let first = fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(first.starts_with("Keep our domain rules.\n"));
    assert_eq!(first.matches("<!-- laravel-boost:start -->").count(), 1);

    fs::write(root.join("AGENTS.md"), format!("{first}\nKeep this later decision.\n")).unwrap();
    app.command("boost:update").await.assert_successful();
    let updated = fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(updated.contains("Keep this later decision."));
    assert_eq!(updated.matches("<!-- laravel-boost:start -->").count(), 1);

    let config: Value = serde_json::from_slice(&fs::read(root.join("opencode.json")).unwrap()).unwrap();
    assert_eq!(config["model"], "custom/model");
    assert_eq!(config["mcp"]["servers"]["existing"]["command"], json!(["existing"]));
    assert_eq!(
        config["mcp"]["servers"]["laravel-boost"]["command"],
        json!(["cargo", "run", "--quiet", "--", "mcp:start", "boost"])
    );
    assert!(root.join(".agents/skills/laravel-rust-development/SKILL.md").is_file());
}

#[tokio::test]
async fn install_refuses_jsonc_before_writing_any_managed_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"bookings\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(root.join("opencode.jsonc"), "{ // keep this comment\n}\n").unwrap();
    let app = application(root);

    app.command("boost:install")
        .await
        .assert_failed()
        .assert_error_output_contains("uses JSONC");
    assert!(!root.join("AGENTS.md").exists());
    assert!(!root.join(".agents/skills/laravel-rust-development/SKILL.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("opencode.jsonc")).unwrap(),
        "{ // keep this comment\n}\n"
    );
}

#[tokio::test]
async fn diagnostics_span_log_rotation_and_match_structured_error_levels() {
    let directory = tempfile::tempdir().unwrap();
    let logs = directory.path().join("storage/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("laravel.2026-11-30.log"),
        "{\"level\":\"error\",\"message\":\"first failure\"}\n",
    )
    .unwrap();
    fs::write(
        logs.join("laravel.2026-12-01.log"),
        concat!(
            "{\"level\":\"info\",\"message\":\"replayed ERROR text\"}\n",
            "{\"level\":\"error\",\"message\":\"latest failure\"}\n"
        ),
    )
    .unwrap();
    let app = application(directory.path());
    app.scope(async || {
        let diagnostics = Diagnostics::current().unwrap();
        let recent = diagnostics.read_log_entries(3).unwrap();
        assert_eq!(recent[0]["message"], "first failure");
        assert_eq!(recent[2]["message"], "latest failure");
        assert_eq!(diagnostics.last_error().unwrap().unwrap()["message"], "latest failure");
    })
    .await;
}

#[tokio::test]
async fn last_error_groups_multiline_text_logs_and_ignores_error_words_in_messages() {
    let directory = tempfile::tempdir().unwrap();
    let logs = directory.path().join("storage/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("laravel.2026-12-01.log"),
        concat!(
            "2026-12-01T10:00:00Z ERROR app: connection refused\n",
            "stack frame one\n",
            "stack frame two\n",
            "2026-12-01T10:01:00Z INFO app: replayed ERROR text\n"
        ),
    )
    .unwrap();
    let app = application(directory.path());
    app.scope(async || {
        let diagnostics = Diagnostics::current().unwrap();
        let error = diagnostics.last_error().unwrap().unwrap();
        assert_eq!(error["level"], "error");
        assert!(error["message"].as_str().unwrap().contains("stack frame two"));
    })
    .await;
}

#[tokio::test]
async fn database_schema_reads_metadata_without_accepting_sql() {
    let directory = tempfile::tempdir().unwrap();
    let app = Application::configure()
        .for_testing(directory.path())
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_providers(|providers| {
            providers.add(BoostServiceProvider);
        })
        .create();
    app.scope(async || {
        laravel::db::query!(
            "CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT NOT NULL); \
             CREATE TABLE users (id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL, email TEXT UNIQUE, \
             FOREIGN KEY(team_id) REFERENCES teams(id))"
        )
        .statement()
        .await
        .unwrap();
    })
    .await;

    let schema = app
        .scope(async || {
            Diagnostics::current()
                .unwrap()
                .database_schema(None, Some("users"), false)
                .await
                .unwrap()
        })
        .await;
    assert_eq!(schema["tables"].as_array().unwrap().len(), 1);
    assert_eq!(schema["tables"][0]["name"], "users");
    assert!(
        schema["tables"][0]["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|column| column["name"] == "email")
    );
    assert_eq!(schema["tables"][0]["foreign_keys"][0]["foreign_table"], "teams");
}

#[tokio::test]
async fn boost_fails_closed_outside_local_and_testing() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "production")]))
        .with_providers(|providers| {
            providers.add(BoostServiceProvider);
        })
        .create();
    let error = Diagnostics::new(&app).unwrap_err().to_string();
    assert!(error.contains("development-only"));
    assert!(error.contains("production"));
    app.command("boost:install")
        .await
        .assert_failed()
        .assert_error_output_contains("development-only");
    let tools = app.mcp(boost_server).tools().await;
    assert_eq!(tools.result().unwrap()["tools"], json!([]));
    app.mcp(boost_server)
        .tool_named("application-info", json!({}))
        .await
        .assert_error_code(-32602);
}

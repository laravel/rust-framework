//! Real OTLP export through isolated application processes: the subscriber is process-global.

use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::State;
use http::StatusCode;
use http_body_util::BodyExt;
use laravel::Application;
use laravel::config::{Env, telemetry::Telemetry};
use laravel::console::clap;
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use opentelemetry_proto::tonic::trace::v1::{Span, span::SpanKind, status::StatusCode as TraceStatus};
use prost::Message;
use tokio::sync::mpsc;
use tower::ServiceExt;
use tracing::Instrument;

static RETAINED: Mutex<Option<tracing::Span>> = Mutex::new(None);

#[derive(clap::Parser)]
#[command(name = "probe", alias = "probe-alias")]
struct Probe {
    #[arg(long)]
    fail: bool,
    #[arg(long)]
    panic: bool,
    #[arg(long)]
    cancel: bool,
    #[arg(long)]
    private: Option<String>,
}

#[laravel::console::command]
impl Probe {
    async fn handle(self) -> laravel::Result<u8> {
        async {
            assert!(!self.panic, "private panic detail");
            tracing::error!("private log detail");
            #[cfg(feature = "database-sqlite")]
            if std::env::var("OMEGA_OTEL_TEST").as_deref() == Ok("database-command") {
                database().await?;
            }
            if self.cancel {
                return Err(laravel::console::PromptError::Cancelled.into());
            }
            Ok(if self.fail { 7 } else { 0 })
        }
        .instrument(tracing::info_span!("business.operation"))
        .await
    }
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_process())
        .with_config(|config, _| {
            match std::env::var("OMEGA_OTEL_TEST").as_deref() {
                Ok("headers") => config.telemetry.headers = "authorization=Bearer%20test-token".into(),
                Ok("http-redacted") => {
                    config.telemetry.path_filter = |path| {
                        if path.starts_with("/users/") {
                            Some("/users/REDACTED".into())
                        } else {
                            Some(path.to_owned())
                        }
                    };
                }
                Ok("http-no-path") => config.telemetry.path_filter = |_| None,
                _ => {}
            }
            #[cfg(feature = "database-sqlite")]
            {
                use laravel::config::database::ConnectionConfig;

                config.database.default = "primary".into();
                for name in ["primary", "reporting"] {
                    let mut connection = ConnectionConfig::new("sqlite::memory:");
                    connection.max_connections = 1;
                    config.database.add_connection(name, connection);
                }
                let mut unavailable = ConnectionConfig::new("sqlite:///missing-otel-directory/database.sqlite");
                unavailable.acquire_timeout = Duration::from_millis(30);
                config.database.add_connection("unavailable", unavailable);
            }
        })
        .with_commands(|commands, _| {
            commands.add::<Probe>();
        })
        .with_routing(|routing, _| {
            routing.health("/up");
            routing.routes(|route: &mut Router| {
                route.get("/users/{user}", || async {
                    laravel::task::spawn(async {
                        tokio::task::yield_now()
                            .instrument(tracing::info_span!("business.operation"))
                            .await;
                    })
                    .await
                    .unwrap();
                    tracing::info!("private request log detail");
                    "ok"
                });
                #[cfg(feature = "database-sqlite")]
                route.get("/database", || async {
                    database().await?;
                    Ok::<_, laravel::Error>("queried")
                });
                route.get("/fail", || async {
                    Err::<&str, _>(laravel::Error::msg(500, "private failure detail"))
                });
                route.get("/stream", || async {
                    Body::from_stream(futures_util::stream::once(async {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Ok::<_, std::io::Error>(Bytes::from_static(b"streamed"))
                    }))
                });
                route.get("/disconnect", || async {
                    Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
                });
                route.get("/body-error", || async {
                    Body::from_stream(futures_util::stream::once(async {
                        Err::<Bytes, _>(std::io::Error::other("private body error detail"))
                    }))
                });
                route.get("/retained", || async {
                    *RETAINED.lock().unwrap() = Some(tracing::Span::current());
                    "ok"
                });
            });
        })
        .create()
}

#[cfg(feature = "database-sqlite")]
async fn database() -> laravel::Result<()> {
    use futures_util::TryStreamExt;
    use laravel::db::{self, sqlx::Sqlite};

    let connection = db::connection_for::<Sqlite>()?;
    connection
        .query("CREATE TABLE private_table (value TEXT)")
        .statement()
        .await?;
    connection
        .query("INSERT INTO private_table VALUES (?)")
        .bind_visible("private-binding")
        .insert()
        .await?;
    assert_eq!(
        connection.query("SELECT 'private-literal'").scalar::<String>().await?,
        Some("private-literal".into())
    );
    assert_eq!(
        connection
            .query("/* private-comment */ SELECT 41")
            .scalar::<i64>()
            .await?,
        Some(41)
    );
    let mut transaction = connection.begin().await?;
    assert_eq!(
        transaction
            .query("UPDATE private_table SET value = 'private-update'")
            .update()
            .await?,
        1
    );
    transaction.rollback().await?;

    async {
        let mut cursor = connection.query("SELECT 1 UNION ALL SELECT 2").cursor();
        assert!(cursor.try_next().await?.is_some());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(cursor.try_next().await?.is_some());
        assert!(cursor.try_next().await?.is_none());
        tokio::time::sleep(Duration::from_millis(250)).await;
        drop(cursor);
        Ok::<_, laravel::Error>(())
    }
    .instrument(tracing::info_span!("cursor.consume"))
    .await?;

    let mut cursor = connection.query("SELECT 1 UNION ALL SELECT 2").cursor();
    tokio::spawn(
        async move {
            assert!(cursor.try_next().await?.is_some());
            drop(cursor);
            Ok::<_, laravel::Error>(())
        }
        .instrument(tracing::info_span!("cursor.consumer")),
    )
    .await
    .unwrap()?;
    drop(connection.query("SELECT 'private-unpolled'").cursor());
    let empty: Vec<i64> = Vec::new();
    assert!(
        db::query!(
            connection,
            "SELECT value FROM private_table WHERE rowid IN ({...empty})"
        )
        .select()
        .await
        .is_err()
    );
    assert!(connection.query("SELECT private_missing_table").select().await.is_err());
    let mut cursor = connection.query("SELECT private_missing_cursor").cursor();
    assert!(cursor.try_next().await.is_err());
    assert!(cursor.try_next().await?.is_none());
    drop(cursor);
    assert!(
        db::named_for::<Sqlite>("unavailable")?
            .query("SELECT 1")
            .select()
            .await
            .is_err()
    );
    assert_eq!(
        db::named_for::<Sqlite>("reporting")?
            .query("SELECT 19")
            .scalar::<i64>()
            .await?,
        Some(19)
    );
    Ok(())
}

fn main() -> ExitCode {
    if let Ok(mode) = std::env::var("OMEGA_OTEL_TEST") {
        let app = app();
        if matches!(mode.as_str(), "command" | "database-command") {
            return app.run();
        }

        let mut logs = app.init_logging().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            if matches!(mode.as_str(), "http" | "http-redacted" | "http-no-path") {
                let ambient = tracing::info_span!("ambient");
                async {
                    let (first, second) = tokio::join!(
                        app.get("/users/private-identifier?secret=private-query")
                            .header("traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
                            .header("tracestate", "vendor=value")
                            .header("x-request-id", "private-request-id")
                            .send(),
                        app.get("/users/22").send(),
                    );
                    first.assert_ok();
                    second.assert_ok();
                    app.get("/users/33").header("traceparent", "invalid").await.assert_ok();
                    app.get("/fail").await.assert_status(500);
                    app.get("/private-missing-path").await.assert_status(404);
                    app.get("/up").await.assert_ok();
                    app.request(http::Method::HEAD, "/up").await.assert_ok();
                    app.get("/retained").await.assert_ok();
                    app.get("/stream").await.assert_see("streamed");

                    for path in ["/disconnect", "/body-error"] {
                        let response = app
                            .clone()
                            .into_router()
                            .oneshot(
                                http::Request::get(path)
                                    .header("host", "localhost")
                                    .body(Body::empty())
                                    .unwrap(),
                            )
                            .await
                            .unwrap();
                        if path == "/body-error" {
                            assert!(response.into_body().collect().await.is_err());
                        } else {
                            drop(response);
                        }
                    }
                    app.command("serve").await.assert_failed();
                    app.command("schedule:work").await.assert_failed();
                }
                .instrument(ambient)
                .await;
            } else if mode == "database" {
                app.get("/database").await.assert_ok();
            } else {
                app.get("/users/44").await.assert_ok();
                app.get("/users/55")
                    .header("traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
                    .await
                    .assert_ok();
                app.get("/users/66")
                    .header("traceparent", "00-11111111111111111111111111111111-2222222222222222-00")
                    .await
                    .assert_ok();
            }
        });
        logs.shutdown().unwrap();
        return ExitCode::SUCCESS;
    }

    configuration();
    tokio::runtime::Runtime::new().unwrap().block_on(exports());
    println!(
        "OTLP integration passed: HTTP, propagation, async children, streaming, commands, sampling, disabled and outage"
    );
    ExitCode::SUCCESS
}

fn configuration() {
    let default = Telemetry::default();
    assert!(!default.enabled);
    assert_eq!(default.sample_ratio, 1.0);
    let env = Env::from_iter([
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example/base/"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=private"),
    ]);
    let config = Telemetry::from_env(&env);
    assert_eq!(config.endpoint.as_str(), "https://collector.example/base/v1/traces");
    assert!(!format!("{config:?}").contains("private"));
    let env = Env::from_iter([
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example/base"),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "https://traces.example/custom"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=generic"),
        ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "authorization=specific"),
    ]);
    let config = Telemetry::from_env(&env);
    assert_eq!(config.endpoint.as_str(), "https://traces.example/custom");
    assert_eq!(config.headers, "authorization=specific");
    for (key, value) in [
        ("OTEL_TRACES_SAMPLER_ARG", "NaN"),
        ("OTEL_TRACES_SAMPLER_ARG", "1.01"),
        ("OTEL_TRACES_SAMPLER_ARG", "-0.1"),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_TRACES_SAMPLER", "always_on"),
    ] {
        let env = Env::from_iter([(key, value)]);
        Telemetry::from_env(&env);
        assert!(env.validate().is_err(), "{key}={value} must be rejected");
    }
}

async fn receive(
    State(sender): State<mpsc::UnboundedSender<ExportTraceServiceRequest>>,
    headers: http::HeaderMap,
    body: Bytes,
) -> StatusCode {
    assert_eq!(headers["content-type"], "application/x-protobuf");
    assert_eq!(headers["authorization"], "Bearer test-token");
    assert!(!headers.contains_key("x-stale-secret"));
    sender.send(ExportTraceServiceRequest::decode(body).unwrap()).unwrap();
    StatusCode::OK
}

async fn child(
    endpoint: &str,
    mode: &str,
    enabled: bool,
    ratio: &str,
    arguments: &[&str],
    expected: i32,
) -> std::process::Output {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .kill_on_drop(true)
        .env_clear()
        .env("OMEGA_OTEL_TEST", mode)
        .env("APP_KEY", "")
        .env("LOG_LEVEL", "off")
        .env("OTEL_ENABLED", enabled.to_string())
        .env("OTEL_SERVICE_NAME", "otel-test")
        .env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", endpoint)
        .env("OTEL_EXPORTER_OTLP_HEADERS", "authorization=Bearer%20test-token")
        .env("OTEL_TRACES_SAMPLER_ARG", ratio)
        .args(arguments);
    if mode == "headers" {
        command.env("OTEL_EXPORTER_OTLP_HEADERS", "authorization=wrong,x-stale-secret=wrong");
    }
    if matches!(mode, "http" | "http-redacted" | "http-no-path") {
        command.env("LOG_LEVEL", "info").env("LOG_FORMAT", "json");
    }
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("application export and shutdown must be bounded")
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn spans(receiver: &mut mpsc::UnboundedReceiver<ExportTraceServiceRequest>) -> Vec<Span> {
    let mut spans = Vec::new();
    while let Ok(request) = receiver.try_recv() {
        for resource in request.resource_spans {
            assert_eq!(
                attribute(&resource.resource.unwrap().attributes, "service.name"),
                any_value::Value::StringValue("otel-test".into())
            );
            for scope in resource.scope_spans {
                spans.extend(scope.spans);
            }
        }
    }
    assert!(
        spans.iter().all(|span| span.events.is_empty()),
        "log details must not become trace events"
    );
    spans
}

fn attribute(attributes: &[KeyValue], key: &str) -> any_value::Value {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .unwrap_or_else(|| panic!("missing {key}: {attributes:?}"))
        .value
        .as_ref()
        .unwrap()
        .value
        .clone()
        .unwrap()
}

async fn exports() {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/traces", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new()
                .route("/v1/traces", axum::routing::post(receive))
                .route(
                    "/slow",
                    axum::routing::post(|| async {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        StatusCode::OK
                    }),
                )
                .with_state(sender),
        )
        .await
        .unwrap();
    });

    let output = child(&endpoint, "http", true, "1", &[], 0).await;
    let logs = String::from_utf8_lossy(&output.stderr);
    let line = logs
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| {
            line["fields"]["message"] == "private request log detail"
                && line["spans"]
                    .as_array()
                    .is_some_and(|spans| spans.iter().any(|span| span["path"] == "/users/private-identifier"))
        });
    assert!(
        line.is_some(),
        "request paths must remain available in normal logs: {logs}"
    );
    let exported = spans(&mut receiver);
    let requests: Vec<_> = exported
        .iter()
        .filter(|span| span.kind == SpanKind::Server as i32)
        .collect();
    assert_eq!(requests.len(), 9, "{exported:#?}");
    assert!(!format!("{exported:?}").contains("private-query"));
    assert!(!format!("{exported:?}").contains("private-request-id"));
    assert!(exported.iter().all(|span| !span.name.contains("private")));
    assert!(
        requests
            .iter()
            .all(|span| !span.attributes.iter().any(|attribute| attribute.key == "path"))
    );
    assert!(
        !exported
            .iter()
            .any(|span| span.name.contains("/up") || span.name.starts_with("command:"))
    );
    let users: Vec<_> = requests
        .iter()
        .filter(|span| span.name == "GET /users/{user}")
        .collect();
    assert_eq!(users.len(), 3);
    let upstream = users
        .iter()
        .find(|span| span.trace_id == hex::decode("4bf92f3577b34da6a3ce929d0e0e4736").unwrap())
        .unwrap();
    assert_eq!(
        attribute(&upstream.attributes, "url.path"),
        any_value::Value::StringValue("/users/private-identifier".into())
    );
    assert_eq!(upstream.parent_span_id, hex::decode("00f067aa0ba902b7").unwrap());
    assert_eq!(upstream.trace_state, "vendor=value");
    let roots: Vec<_> = users.iter().filter(|span| span.parent_span_id.is_empty()).collect();
    assert_eq!(
        roots.len(),
        2,
        "new and malformed-header requests must not inherit ambient spans"
    );
    assert_ne!(roots[0].trace_id, roots[1].trace_id);
    for request in users {
        assert_eq!(
            attribute(&request.attributes, "http.route"),
            any_value::Value::StringValue("/users/{user}".into())
        );
        let child = exported
            .iter()
            .find(|span| span.parent_span_id == request.span_id)
            .unwrap();
        assert_eq!(child.name, "business.operation");
        assert_eq!(child.trace_id, request.trace_id);
    }
    for (name, status, error) in [
        ("GET /fail", 500, true),
        ("GET", 404, false),
        ("GET /body-error", 200, true),
    ] {
        let span = requests.iter().find(|span| span.name == name).unwrap();
        assert_eq!(
            attribute(&span.attributes, "http.response.status_code"),
            any_value::Value::IntValue(status)
        );
        assert_eq!(span.status.as_ref().unwrap().code == TraceStatus::Error as i32, error);
    }
    let stream = requests.iter().find(|span| span.name == "GET /stream").unwrap();
    assert!(stream.end_time_unix_nano - stream.start_time_unix_nano >= 70_000_000);

    for mode in ["http-redacted", "http-no-path"] {
        let output = child(&endpoint, mode, true, "1", &[], 0).await;
        assert!(String::from_utf8_lossy(&output.stderr).contains("/users/private-identifier"));
        let exported = spans(&mut receiver);
        assert!(!format!("{exported:?}").contains("private-identifier"));
        let requests: Vec<_> = exported
            .iter()
            .filter(|span| span.kind == SpanKind::Server as i32)
            .collect();
        assert_eq!(requests.len(), 9);
        assert_eq!(
            requests.iter().filter(|span| span.name == "GET /users/{user}").count(),
            3
        );
        for request in requests {
            if mode == "http-no-path" {
                assert!(!request.attributes.iter().any(|attribute| attribute.key == "url.path"));
            } else if request.name == "GET /users/{user}" {
                assert_eq!(
                    attribute(&request.attributes, "url.path"),
                    any_value::Value::StringValue("/users/REDACTED".into())
                );
            } else if request.name == "GET" {
                assert_eq!(
                    attribute(&request.attributes, "url.path"),
                    any_value::Value::StringValue("/private-missing-path".into())
                );
            }
        }
    }

    for (arguments, code) in [
        (vec!["probe-alias", "--private", "private-argument"], 0),
        (vec!["probe", "--fail"], 7),
        (vec!["probe", "--panic"], 1),
        (vec!["probe", "--cancel"], 130),
    ] {
        child(&endpoint, "command", true, "1", &arguments, code).await;
        let exported = spans(&mut receiver);
        let command = exported.iter().find(|span| span.name == "command: probe").unwrap();
        assert!(command.parent_span_id.is_empty());
        assert_eq!(
            attribute(&command.attributes, "command.exit_code"),
            any_value::Value::IntValue(i64::from(code))
        );
        assert_eq!(
            command.status.as_ref().unwrap().code == TraceStatus::Error as i32,
            code != 0
        );
        assert!(!format!("{exported:?}").contains("private-argument"));
        let child = exported.iter().find(|span| span.name == "business.operation").unwrap();
        assert_eq!(child.parent_span_id, command.span_id);
        assert_eq!(child.trace_id, command.trace_id);
    }

    #[cfg(feature = "database-sqlite")]
    for (mode, arguments, parent_name) in [
        ("database", vec![], "GET /database"),
        ("database-command", vec!["probe"], "business.operation"),
    ] {
        child(&endpoint, mode, true, "1", &arguments, 0).await;
        let exported = spans(&mut receiver);
        assert!(!format!("{exported:?}").contains("private"));
        let parent = exported.iter().find(|span| span.name == parent_name).unwrap();
        let queries: Vec<_> = exported
            .iter()
            .filter(|span| span.kind == SpanKind::Client as i32)
            .collect();
        assert_eq!(
            queries.len(),
            12,
            "unpolled cursors must not export spans: {exported:#?}"
        );
        let consuming = exported.iter().find(|span| span.name == "cursor.consume").unwrap();
        for query in &queries {
            assert_eq!(query.trace_id, parent.trace_id);
            assert!(query.parent_span_id == parent.span_id || query.parent_span_id == consuming.span_id);
            assert_eq!(
                attribute(&query.attributes, "db.system.name"),
                any_value::Value::StringValue("sqlite".into())
            );
            assert!(
                !query
                    .attributes
                    .iter()
                    .any(|attribute| attribute.key == "db.query.text" || attribute.key == "db.statement")
            );
            if query.name != "database.query" {
                assert_eq!(
                    attribute(&query.attributes, "db.operation.name"),
                    any_value::Value::StringValue(query.name.clone())
                );
            } else {
                assert!(
                    !query
                        .attributes
                        .iter()
                        .any(|attribute| attribute.key == "db.operation.name")
                );
            }
        }
        assert_eq!(queries.iter().filter(|span| span.name == "SELECT").count(), 8);
        assert_eq!(queries.iter().filter(|span| span.name == "database.query").count(), 1);
        for operation in ["CREATE", "INSERT", "UPDATE"] {
            assert_eq!(queries.iter().filter(|span| span.name == operation).count(), 1);
        }
        let failures: Vec<_> = queries
            .iter()
            .filter(|span| span.status.as_ref().unwrap().code == TraceStatus::Error as i32)
            .collect();
        assert_eq!(failures.len(), 4);
        for failure in failures {
            assert_eq!(
                attribute(&failure.attributes, "error.type"),
                any_value::Value::StringValue("database_error".into())
            );
        }
        for (connection, count) in [("primary", 10), ("reporting", 1), ("unavailable", 1)] {
            assert_eq!(
                queries
                    .iter()
                    .filter(|span| attribute(&span.attributes, "db.connection.name")
                        == any_value::Value::StringValue(connection.into()))
                    .count(),
                count
            );
        }
        let cursor = queries
            .iter()
            .find(|span| span.parent_span_id == consuming.span_id)
            .unwrap();
        assert!(cursor.end_time_unix_nano - cursor.start_time_unix_nano >= 70_000_000);
        assert!(
            consuming.end_time_unix_nano - cursor.end_time_unix_nano >= 200_000_000,
            "an exhausted cursor must end its span before the handle is dropped"
        );
    }
    #[cfg(feature = "database-sqlite")]
    {
        child(&endpoint, "database", false, "1", &[], 0).await;
        assert!(spans(&mut receiver).is_empty());
        println!("Database OTLP passed: parenting, privacy, errors and cursor lifetimes");
    }

    child(&endpoint, "sampling", true, "0", &[], 0).await;
    let sampled = spans(&mut receiver);
    assert_eq!(
        sampled
            .iter()
            .filter(|span| span.kind == SpanKind::Server as i32)
            .count(),
        1
    );
    assert!(
        sampled
            .iter()
            .all(|span| span.trace_id == hex::decode("4bf92f3577b34da6a3ce929d0e0e4736").unwrap())
    );
    child(&endpoint, "disabled", false, "1", &[], 0).await;
    assert!(spans(&mut receiver).is_empty());
    child(&endpoint, "headers", true, "1", &[], 0).await;
    assert!(!spans(&mut receiver).is_empty());

    let started = Instant::now();
    child(
        &endpoint.replace("/v1/traces", "/slow"),
        "command",
        true,
        "1",
        &["probe"],
        0,
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "a slow collector must not hang command exit"
    );

    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/traces", unavailable.local_addr().unwrap());
    drop(unavailable);
    let started = Instant::now();
    child(&endpoint, "command", true, "1", &["probe"], 0).await;
    assert!(started.elapsed() < Duration::from_secs(6));
    server.abort();
}

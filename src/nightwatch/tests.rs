//! Reporting through an application, to a fake agent that reads payloads as Nightwatch's agent does.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing_subscriber::layer::SubscriberExt;

use super::record::xxh128;
use super::transport::token_hash;
use crate::Application;
use crate::config::Env;
use crate::console::{Console, clap};
use crate::routing::Router;
use crate::testing::{MakesConsoleRequests, MakesHttpRequests};

const TOKEN: &str = "secret-token";

/// How the fake agent answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// Acknowledge every payload, as the agent does.
    Acknowledge,
    /// Accept connections, and never read or answer.
    Never,
}

/// A local agent, keeping the payloads it's sent.
struct FakeAgent {
    address: String,
    payloads: Arc<Mutex<Vec<String>>>,
}

impl FakeAgent {
    fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let payloads = Arc::new(Mutex::new(Vec::new()));

        let received = Arc::clone(&payloads);
        std::thread::spawn(move || {
            // Connections that are never answered are kept open...
            let mut kept = Vec::new();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                if answer == Answer::Never {
                    kept.push(stream);
                    continue;
                }
                let received = Arc::clone(&received);
                std::thread::spawn(move || serve(stream, &received));
            }
        });

        Self { address, payloads }
    }

    /// The payloads received so far: what follows the token hash.
    fn payloads(&self) -> Vec<String> {
        self.payloads.lock().unwrap().clone()
    }

    /// The records received so far.
    fn records(&self) -> Vec<Value> {
        self.payloads()
            .iter()
            .filter(|payload| payload.as_str() != "PING")
            .flat_map(|payload| match serde_json::from_str::<Value>(payload).unwrap() {
                Value::Array(records) => records,
                other => panic!("payloads are arrays of records: {other}"),
            })
            .collect()
    }

    /// Wait for records until one of the given type matches, for up to five seconds.
    async fn wait_for(&self, kind: &str, matches: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            if let Some(record) = self
                .records()
                .into_iter()
                .find(|record| record["t"] == kind && matches(record))
            {
                return record;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "no `{kind}` record arrived: {:#?}",
                self.records()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Read one payload as the agent does: `<length>:v1:<token hash>:<payload>`,
/// then acknowledge it.
fn serve(mut stream: TcpStream, received: &Mutex<Vec<String>>) {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    let payload = loop {
        let Ok(read) = stream.read(&mut buffer) else { return };
        if read == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&bytes);
        let Some((length, rest)) = text.split_once(':') else {
            continue;
        };
        let length: usize = length.parse().expect("the payload starts with its length");
        if rest.len() >= length {
            assert_eq!(rest.len(), length, "the length is the payload's, in bytes");
            break rest.to_owned();
        }
    };

    let mut parts = payload.splitn(3, ':');
    assert_eq!(parts.next(), Some("v1"), "the payload version");
    assert_eq!(parts.next(), Some(token_hash(TOKEN).as_str()), "the token hash");
    let payload = parts.next().unwrap().to_owned();

    received.lock().unwrap().push(payload);
    let _ = stream.write_all(b"2:OK");
}

/// An agent address nothing listens on.
fn nowhere() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

/// Run a test on a thread of its own, failing it if it takes too long,
/// rather than hanging the suite.
fn bounded<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(test());
        let _ = done.send(());
    });

    match finished.recv_timeout(Duration::from_secs(20)) {
        Ok(()) => thread.join().unwrap(),
        // The test failed: show its panic...
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            if let Err(panic) = thread.join() {
                std::panic::resume_unwind(panic);
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("the test took too long"),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the payment failed")]
struct PaymentFailed {
    #[source]
    source: std::io::Error,
}

fn payment_failed() -> PaymentFailed {
    PaymentFailed {
        source: std::io::Error::other("the connection was reset"),
    }
}

async fn show_user() -> &'static str {
    crate::context::add("tenant", "acme");
    tracing::info!(user = 42, "Looking up the user");
    tracing::debug!("not reported at the default level");
    "Taylor"
}

async fn charge() -> crate::Result<&'static str> {
    Err(payment_failed())?; // charge fails here
    Ok("charged")
}

async fn recommend() -> &'static str {
    crate::report(payment_failed());
    "nothing to recommend"
}

/// Greet someone.
#[derive(clap::Parser)]
#[command(name = "greet")]
struct Greet {
    name: String,
    #[arg(long)]
    fail: bool,
}

#[crate::console::command]
impl Greet {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        tracing::warn!(name = %self.name, "Greeting");
        if self.fail {
            Err(payment_failed())?;
        }
        console.line(format!("Hello, {}!", self.name));
        Ok(())
    }
}

/// Install the layer that reports log events, as `init_logging` does, on this thread, until the guard drops.
fn logging(app: &Application) -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(tracing_subscriber::registry().with(super::log_layer(&app.config().logging)))
}

fn app(agent: &str, vars: &[(&'static str, &'static str)]) -> Application {
    let agent = agent.to_owned();
    let mut env = vec![
        ("APP_KEY", ""),
        ("NIGHTWATCH_TOKEN", TOKEN),
        ("NIGHTWATCH_SERVER", "web-1"),
        ("NIGHTWATCH_DEPLOY", "v1.2.3"),
    ];
    env.extend_from_slice(vars);

    Application::configure()
        .replace_env(Env::from_iter(env))
        .with_config(move |config, _| {
            config.nightwatch.ingest_uri = agent;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/users/{user}", show_user);
                route.post("/charge", charge);
                route.get("/recommendations", recommend);
            });
        })
        .with_commands(|commands, _| {
            commands.add::<Greet>();
        })
        .create()
}

/// The line of this file a comment is on.
fn line_of(comment: &str) -> u64 {
    let index = include_str!("tests.rs")
        .lines()
        .position(|line| line.ends_with(comment) && !line.contains("line_of"))
        .unwrap();
    index as u64 + 1
}

fn keys(record: &Value) -> Vec<&str> {
    record.as_object().unwrap().keys().map(String::as_str).collect()
}

fn is_uuid(id: &Value) -> bool {
    id.as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .is_some_and(|id| id.get_version_num() == 4)
}

#[test]
fn requests_are_reported_with_nightwatchs_keys() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        app.get("/api/users/42?page=2")
            .header("authorization", "Bearer abc123")
            .header("cookie", "session=abc; theme=dark")
            .with_ip([203, 0, 113, 5])
            .await
            .assert_ok();

        let request = agent.wait_for("request", |_| true).await;
        // Nightwatch's request keys, in their order...
        assert_eq!(
            keys(&request),
            [
                "v",
                "t",
                "timestamp",
                "deploy",
                "server",
                "_group",
                "trace_id",
                "user",
                "method",
                "url",
                "route_name",
                "route_methods",
                "route_domain",
                "route_path",
                "route_action",
                "ip",
                "duration",
                "status_code",
                "request_size",
                "response_size",
                "bootstrap",
                "before_middleware",
                "action",
                "render",
                "after_middleware",
                "sending",
                "terminating",
                "exceptions",
                "logs",
                "queries",
                "lazy_loads",
                "jobs_queued",
                "mail",
                "notifications",
                "outgoing_requests",
                "files_read",
                "files_written",
                "cache_events",
                "hydrated_models",
                "peak_memory_usage",
                "exception_preview",
                "context",
                "headers",
                "payload",
            ]
        );
        assert_eq!(request["v"], 1);
        assert!(request["timestamp"].is_f64());
        assert_eq!(request["deploy"], "v1.2.3");
        assert_eq!(request["server"], "web-1");
        assert_eq!(request["_group"], xxh128("GET|HEAD,,/api/users/{user}"));
        assert!(is_uuid(&request["trace_id"]), "{}", request["trace_id"]);
        assert_eq!(request["user"], "");
        assert_eq!(request["method"], "GET");
        assert_eq!(request["url"], "http://localhost/api/users/42?page=2");
        assert_eq!(request["route_name"], "");
        assert_eq!(request["route_methods"], serde_json::json!(["GET", "HEAD"]));
        assert_eq!(request["route_domain"], "");
        assert_eq!(request["route_path"], "/api/users/{user}");
        assert!(request["route_action"].as_str().unwrap().ends_with("::show_user"));
        assert_eq!(request["ip"], "203.0.113.5");
        assert_eq!(request["status_code"], 200);
        assert_eq!(request["request_size"], 0);
        assert_eq!(request["response_size"], "Taylor".len());
        assert_eq!(request["exceptions"], 0);
        assert_eq!(request["logs"], 1, "the debug line is under the level");
        assert_eq!(request["context"], r#"{"tenant":"acme"}"#);
        assert_eq!(request["payload"], "");
        assert_eq!(request["exception_preview"], "");

        let stages = [
            "bootstrap",
            "before_middleware",
            "action",
            "render",
            "after_middleware",
            "sending",
            "terminating",
        ];
        let total: u64 = stages.iter().map(|stage| request[stage].as_u64().unwrap()).sum();
        assert_eq!(request["duration"], total);

        let headers: Value = serde_json::from_str(request["headers"].as_str().unwrap()).unwrap();
        assert_eq!(
            headers["authorization"],
            serde_json::json!(["Bearer [6 bytes redacted]"])
        );
        assert_eq!(
            headers["cookie"],
            serde_json::json!(["session=[3 bytes redacted]; theme=[4 bytes redacted]"])
        );
        assert!(!request.to_string().contains("abc123"), "secrets never leave");

        let log = agent.wait_for("log", |_| true).await;
        // Nightwatch's log keys...
        assert_eq!(
            keys(&log),
            [
                "v",
                "t",
                "timestamp",
                "deploy",
                "server",
                "trace_id",
                "execution_source",
                "execution_id",
                "execution_preview",
                "execution_stage",
                "user",
                "level",
                "message",
                "context",
                "extra",
            ]
        );
        assert_eq!(log["trace_id"], request["trace_id"]);
        assert_eq!(log["execution_id"], request["trace_id"]);
        assert_eq!(log["execution_source"], "request");
        assert_eq!(log["execution_preview"], "GET /api/users/42");
        assert_eq!(log["execution_stage"], "action");
        assert_eq!(log["level"], "info");
        assert_eq!(log["message"], "Looking up the user");
        assert_eq!(log["context"], r#"{"user":42}"#);
        assert_eq!(log["extra"], r#"{"tenant":"acme"}"#);
    });
}

#[test]
fn failures_are_reported_with_where_they_happened_and_what_caused_them() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        app.post("/api/charge").await.assert_server_error();

        let exception = agent.wait_for("exception", |_| true).await;
        // Nightwatch's exception keys...
        assert_eq!(
            keys(&exception),
            [
                "v",
                "t",
                "timestamp",
                "deploy",
                "server",
                "_group",
                "trace_id",
                "execution_source",
                "execution_id",
                "execution_preview",
                "execution_stage",
                "user",
                "class",
                "file",
                "line",
                "message",
                "code",
                "trace",
                "handled",
                "php_version",
                "laravel_version",
            ]
        );
        let class = std::any::type_name::<PaymentFailed>();
        let line = line_of("// charge fails here");
        assert_eq!(exception["v"], 3);
        assert_eq!(exception["class"], class);
        assert_eq!(exception["file"], "src/nightwatch/tests.rs");
        assert_eq!(exception["line"], line);
        assert_eq!(exception["message"], "the payment failed: the connection was reset");
        assert_eq!(exception["code"], "0");
        assert_eq!(exception["handled"], false);
        assert_eq!(exception["execution_source"], "request");
        assert_eq!(exception["execution_stage"], "action");
        assert_eq!(
            exception["_group"],
            xxh128(&format!("PaymentFailed,0,src/nightwatch/tests.rs,{line}"))
        );
        let trace: Value = serde_json::from_str(exception["trace"].as_str().unwrap()).unwrap();
        assert_eq!(
            trace,
            serde_json::json!([{ "file": format!("src/nightwatch/tests.rs:{line}"), "source": "", "code": null }])
        );

        let request = agent.wait_for("request", |_| true).await;
        assert_eq!(request["trace_id"], exception["trace_id"]);
        assert_eq!(request["status_code"], 500);
        assert_eq!(request["exceptions"], 1);
        assert_eq!(
            request["exception_preview"],
            "the payment failed: the connection was reset"
        );
        assert_eq!(request["payload"], r#"{"_nightwatch_error":"NOT_ENABLED"}"#);
        assert_eq!(request["logs"], 1, "the failure is logged too");
    });
}

#[test]
fn failures_the_application_reports_itself_are_handled() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        app.get("/api/recommendations").await.assert_ok();

        let exception = agent.wait_for("exception", |_| true).await;
        assert_eq!(exception["handled"], true);
        let request = agent.wait_for("request", |_| true).await;
        assert_eq!(request["exceptions"], 1);
        assert_eq!(
            request["exception_preview"], "",
            "only unhandled failures are previewed"
        );
    });
}

#[test]
fn commands_are_reported_and_sent_before_the_invocation_ends() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        app.command("greet Taylor").await.assert_successful();

        // Sent before the invocation returned, as the process may exit...
        let records = agent.records();
        let command = records
            .iter()
            .find(|record| record["t"] == "command")
            .expect("a command record");
        // Nightwatch's command keys...
        assert_eq!(
            keys(command),
            [
                "v",
                "t",
                "timestamp",
                "deploy",
                "server",
                "_group",
                "trace_id",
                "class",
                "name",
                "command",
                "exit_code",
                "duration",
                "bootstrap",
                "action",
                "terminating",
                "exceptions",
                "logs",
                "queries",
                "lazy_loads",
                "jobs_queued",
                "mail",
                "notifications",
                "outgoing_requests",
                "files_read",
                "files_written",
                "cache_events",
                "hydrated_models",
                "peak_memory_usage",
                "exception_preview",
                "context",
            ]
        );
        assert_eq!(command["v"], 1);
        assert_eq!(command["_group"], xxh128("greet"));
        assert!(is_uuid(&command["trace_id"]));
        assert_eq!(command["class"], std::any::type_name::<Greet>());
        assert_eq!(command["name"], "greet");
        assert_eq!(command["command"], "greet Taylor");
        assert_eq!(command["exit_code"], 0);
        assert_eq!(command["logs"], 1);
        let total: u64 = ["bootstrap", "action", "terminating"]
            .iter()
            .map(|stage| command[stage].as_u64().unwrap())
            .sum();
        assert_eq!(command["duration"], total);

        let log = records
            .iter()
            .find(|record| record["t"] == "log")
            .expect("a log record");
        assert_eq!(log["execution_source"], "command");
        assert_eq!(log["execution_id"], command["trace_id"]);
        assert_eq!(log["execution_preview"], "greet");
        assert_eq!(log["execution_stage"], "action");
        assert_eq!(log["level"], "warning");
    });
}

#[test]
fn executions_that_arent_sampled_are_sent_once_they_fail() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[("NIGHTWATCH_REQUEST_SAMPLE_RATE", "0")]);
        let _logs = logging(&app);

        app.get("/api/users/1").await.assert_ok();
        app.post("/api/charge").await.assert_server_error();

        let failed = agent.wait_for("request", |_| true).await;
        assert_eq!(failed["status_code"], 500, "the failure samples its request");
        // Each request's records are queued in order as it ends, so the first request's would arrive first...
        let records = agent.records();
        assert!(
            records.iter().all(|record| record["trace_id"] == failed["trace_id"]),
            "{records:#?}"
        );
    });
}

#[test]
fn a_slow_agent_never_slows_requests_down() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Never);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        let started = Instant::now();
        for _ in 0..20 {
            app.get("/api/users/1").await.assert_ok();
        }
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    });
}

#[test]
fn the_status_command_pings_the_agent() {
    bounded(|| async {
        let agent = FakeAgent::start(Answer::Acknowledge);
        let app = app(&agent.address, &[]);
        let _logs = logging(&app);

        app.command("nightwatch:status")
            .await
            .assert_successful()
            .assert_error_output_contains("is accepting connections");
        assert_eq!(agent.payloads(), ["PING"], "the command itself isn't reported");

        let app = self::app(&nowhere(), &[]);

        let _logs = logging(&app);
        app.command("nightwatch:status")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("can't be reached");
    });
}

#[test]
fn failures_group_by_their_types_name_not_its_module_path() {
    // A type that moves between modules, as `std::io::Error` did, stays in its group...
    assert_eq!(
        super::group("std::io::error::Error", "src/main.rs", 4),
        super::group("core::io::error::Error", "src/main.rs", 4)
    );
    assert_eq!(
        super::group("app::Failed<alloc::string::String>", "src/main.rs", 4),
        xxh128("Failed,0,src/main.rs,4")
    );
    assert_ne!(
        super::group("app::Failed", "src/main.rs", 4),
        super::group("app::Failed", "src/main.rs", 5)
    );
}

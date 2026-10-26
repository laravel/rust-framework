//! Installing the logger sets the process's subscriber, so this file is its own test binary, with
//! one test.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::queue::{ConnectionConfig, FailedJobs};
use laravel::console::Console;
use laravel::http::client;
use laravel::queue::{Driver, Job, Reservation, ReservedJob};
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use opentelemetry::trace::{SpanId, SpanKind, TraceId};
use opentelemetry::{Value, trace::Status};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{BatchConfigBuilder, BatchSpanProcessor, SdkTracerProvider, SpanData, SpanExporter};

#[derive(Debug, Clone, Default)]
struct Exported(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Exported {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        self.0.lock().unwrap().extend(batch);
        Ok(())
    }
}

/// Generate the monthly report.
#[derive(clap::Parser)]
#[command(name = "report")]
struct Report;

#[laravel::console::command]
impl Report {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        console.info("Reported");
        Ok(())
    }
}

#[derive(Clone, Default)]
struct MemoryQueue(Arc<Mutex<VecDeque<String>>>);

struct MemoryJob(String);

impl Driver for MemoryQueue {
    type Job = MemoryJob;

    async fn push(&self, _queue: &str, payload: String, _delay: Duration) -> laravel::Result<()> {
        self.0.lock().unwrap().push_back(payload);
        Ok(())
    }

    async fn reserve(&self, _queues: &[String]) -> laravel::Result<Option<MemoryJob>> {
        Ok(self.0.lock().unwrap().pop_front().map(MemoryJob))
    }

    async fn clear(&self, _queue: &str) -> laravel::Result<u64> {
        Ok(0)
    }
}

impl ReservedJob for MemoryJob {
    fn queue(&self) -> &str {
        "receipts"
    }

    fn payload(&self) -> &str {
        &self.0
    }

    fn attempts(&self) -> u32 {
        1
    }

    async fn renew(&self) -> laravel::Result<Reservation> {
        Ok(Reservation::Held)
    }

    async fn delete(&self) -> laravel::Result<Reservation> {
        Ok(Reservation::Held)
    }

    async fn release(&self, _delay: Duration) -> laravel::Result<Reservation> {
        Ok(Reservation::Held)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SendReceipt;

#[laravel::queue::job(queue = "receipts")]
impl SendReceipt {
    async fn handle(self) -> laravel::Result<()> {
        laravel::cache::put("receipt:7", "sending", Duration::from_secs(60)).await?;
        Err(laravel::Error::msg(500, "The mail server is down"))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RecordCharge;

#[laravel::queue::job]
impl RecordCharge {
    async fn handle(self) {}
}

async fn charge() -> laravel::Result<String> {
    laravel::queue::dispatch(SendReceipt).await?;
    laravel::queue::dispatch(RecordCharge).on_connection("sync").await?;
    laravel::cache::put("order:7", "charging", Duration::from_secs(60)).await?;
    #[cfg(feature = "database-sqlite")]
    {
        use laravel::config::database::{ConnectionConfig, Database};
        use laravel::db::{self, DatabaseManager};

        let connection = DatabaseManager::new(&Database::default(), "/tmp")
            .connect_for::<db::sqlx::Sqlite>(ConnectionConfig::new("sqlite::memory:"))?;
        db::query!(connection, "select 1").select().await?;
    }
    let http = client::fake();
    client::post("https://payments.test/charges?token=secret").await?;

    let sent = &http.sent()[0];
    Ok(format!(
        "{} {}",
        sent.header("traceparent").unwrap_or_default(),
        sent.header("tracestate").unwrap_or_default()
    ))
}

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const CALLER: &str = "00f067aa0ba902b7";

#[tokio::test]
async fn traces_continue_across_services_and_are_exported_as_the_logger_stops() {
    let exported = Exported::default();
    let batch = BatchConfigBuilder::default()
        .with_scheduled_delay(Duration::from_secs(3600))
        .build();
    let provider = SdkTracerProvider::builder()
        .with_span_processor(
            BatchSpanProcessor::builder(exported.clone())
                .with_batch_config(batch)
                .build(),
        )
        .build();

    let app = Application::configure()
        .replace_env(Env::from_iter([("LOG_LEVEL", "warn")]))
        .with_config(|config, _| {
            config
                .queue
                .add_connection("memory", ConnectionConfig::custom("memory").queue("receipts"));
            config.queue.default = "memory".to_owned();
            config.queue.failed = FailedJobs::Discard;
        })
        .with_queue(|queue, _| {
            let jobs = MemoryQueue::default();
            queue.extend("memory", move |_, _| {
                let jobs = jobs.clone();
                async move { Ok(jobs) }
            });
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.post("/orders/{order}/charge", charge);
            });
        })
        .with_commands(|commands, _| {
            commands.add::<Report>();
        })
        .with_logging(move |logging, _| {
            logging.tracer_provider(provider);
        })
        .create();
    let logs = app.init_logging().expect("the logger installs");

    let response = app
        .post("/orders/7/charge")
        .header("traceparent", &format!("00-{TRACE}-{CALLER}-01"))
        .header("tracestate", "vendor=value")
        .await;
    response.assert_ok();
    app.command("report").await.assert_successful();
    app.command("queue:work --stop-when-empty").await.assert_successful();

    assert!(exported.0.lock().unwrap().is_empty(), "the batch isn't due yet");
    drop(logs);
    let spans = exported.0.lock().unwrap().clone();

    let request = find(&spans, "POST /orders/{order}/charge");
    assert_eq!(request.span_kind, SpanKind::Server);
    assert_eq!(request.span_context.trace_id(), TraceId::from_hex(TRACE).unwrap());
    assert_eq!(request.parent_span_id, SpanId::from_hex(CALLER).unwrap());
    assert!(request.parent_span_is_remote);
    let attributes = attributes_of(request);
    assert_eq!(attributes["http.request.method"], Value::from("POST"));
    assert_eq!(attributes["http.route"], Value::from("/orders/{order}/charge"));
    assert_eq!(attributes["url.path"], Value::from("/orders/7/charge"));
    assert_eq!(attributes["url.scheme"], Value::from("http"));
    assert_eq!(attributes["http.response.status_code"], Value::from(200));
    assert_eq!(request.status, Status::Unset);

    let cache = find(&spans, "cache.put");
    assert_eq!(cache.parent_span_id, request.span_context.span_id());
    assert_eq!(attributes_of(cache)["cache.key"], Value::from("order:7"));

    let in_process = find(&spans, <RecordCharge as Job>::NAME);
    assert_eq!(in_process.parent_span_id, request.span_context.span_id());
    assert!(
        !in_process.parent_span_is_remote,
        "a sync job runs inside the request that dispatched it"
    );
    assert_eq!(attributes_of(in_process)["messaging.system"], Value::from("sync"));

    #[cfg(feature = "database-sqlite")]
    {
        let query = find(&spans, "SELECT");
        assert_eq!(query.span_kind, SpanKind::Client);
        assert_eq!(query.parent_span_id, request.span_context.span_id());
        let attributes = attributes_of(query);
        assert_eq!(attributes["db.system.name"], Value::from("sqlite"));
        assert_eq!(attributes["db.query.text"], Value::from("select 1"));
    }

    let outgoing = find(&spans, "POST");
    assert_eq!(outgoing.span_kind, SpanKind::Client);
    assert_eq!(outgoing.parent_span_id, request.span_context.span_id());
    let attributes = attributes_of(outgoing);
    assert_eq!(attributes["url.full"], Value::from("https://payments.test/charges"));
    assert_eq!(attributes["server.address"], Value::from("payments.test"));
    assert_eq!(attributes["server.port"], Value::from(443));
    assert_eq!(attributes["http.response.status_code"], Value::from(200));
    assert_eq!(
        response.text(),
        format!("00-{TRACE}-{}-01 vendor=value", outgoing.span_context.span_id()),
        "the payment service continues the trace from the outgoing request's span",
    );

    let job = find(&spans, <SendReceipt as Job>::NAME);
    assert_eq!(job.span_kind, SpanKind::Consumer);
    assert_eq!(job.span_context.trace_id(), TraceId::from_hex(TRACE).unwrap());
    assert_eq!(job.parent_span_id, request.span_context.span_id());
    assert!(
        job.parent_span_is_remote,
        "the job continues the trace from its payload"
    );
    assert!(
        matches!(job.status, Status::Error { .. }),
        "the failed job's span failed: {:?}",
        job.status
    );
    let attributes = attributes_of(job);
    assert_eq!(attributes["messaging.system"], Value::from("memory"));
    assert_eq!(attributes["messaging.operation.type"], Value::from("process"));
    assert_eq!(attributes["messaging.destination.name"], Value::from("receipts"));
    let receipt = spans
        .iter()
        .find(|span| span.name == "cache.put" && span.parent_span_id == job.span_context.span_id())
        .expect("the job's cache write is its child");
    assert_eq!(attributes_of(receipt)["cache.key"], Value::from("receipt:7"));
    let outside: Vec<_> = spans
        .iter()
        .filter(|span| span.span_context.trace_id() != request.span_context.trace_id() && span.name != "report")
        .map(|span| &span.name)
        .collect();
    assert!(
        outside.is_empty(),
        "the worker has no span of its own, and its polling isn't traced: {outside:?}",
    );

    let command = find(&spans, "report");
    assert_eq!(command.parent_span_id, SpanId::INVALID);
    assert_ne!(command.span_context.trace_id(), request.span_context.trace_id());
    assert_eq!(attributes_of(command)["process.exit.code"], Value::from(0));
}

fn find<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    let names: Vec<_> = spans.iter().map(|span| &span.name).collect();
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("no span is named `{name}`: {names:?}"))
}

fn attributes_of(span: &SpanData) -> HashMap<String, Value> {
    span.attributes
        .iter()
        .map(|attribute| (attribute.key.to_string(), attribute.value.clone()))
        .collect()
}

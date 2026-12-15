use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::queue::ConnectionConfig;
use laravel::queue::{self, Driver, Queueable, Reservation, ReservedJob, job};
use laravel::time::ToSpan;
use serde_json::Value;

use crate::support::Lines;

#[derive(Queueable)]
struct SendReceipt {
    secret: String,
}

#[job(name = "logging.receipt")]
impl SendReceipt {
    async fn handle(self) {}
}

struct Unreserved;

impl ReservedJob for Unreserved {
    fn queue(&self) -> &str {
        ""
    }

    fn payload(&self) -> &str {
        ""
    }

    fn attempts(&self) -> u32 {
        0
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

struct Accepting;

impl Driver for Accepting {
    type Job = Unreserved;

    async fn push(&self, _queue: &str, _payload: String, _delay: Duration) -> laravel::Result<()> {
        Ok(())
    }

    async fn reserve(&self, _queues: &[String]) -> laravel::Result<Option<Unreserved>> {
        Ok(None)
    }

    async fn clear(&self, _queue: &str) -> laravel::Result<u64> {
        Ok(0)
    }
}

fn app(default: &'static str) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.queue.default = default.into();
            config
                .queue
                .add_connection("accepting", ConnectionConfig::custom("Accepting").queue("receipts"));
        })
        .with_services(|services| {
            services
                .queue()
                .extend("accepting", |_app, _definition| async { Ok(Accepting) });
        })
        .create()
}

fn receipt(secret: &str) -> SendReceipt {
    SendReceipt { secret: secret.into() }
}

fn queued(lines: &Lines) -> Vec<Value> {
    lines
        .json()
        .into_iter()
        .filter(|line| line["target"] == "laravel::queue" && line["fields"]["message"] == "Job queued")
        .collect()
}

#[tokio::test]
async fn a_dispatched_job_logs_where_it_was_queued_without_its_payload() -> laravel::Result<()> {
    let (lines, _guard) = Lines::capture();
    app("accepting")
        .scope(async || {
            receipt("card-4242").dispatch().await?;
            receipt("card-4242")
                .dispatch()
                .on_queue("urgent")
                .delay(2.seconds())
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    let queued = queued(&lines);
    assert_eq!(queued.len(), 2);
    let first = &queued[0]["fields"];
    assert_eq!(first["job"], "logging.receipt");
    assert_eq!(first["connection"], "accepting");
    assert_eq!(first["queue"], "receipts");
    assert!(first.get("delay_ms").is_none());
    let second = &queued[1]["fields"];
    assert_eq!(second["queue"], "urgent");
    assert_eq!(second["delay_ms"], 2000);
    assert!(
        !lines.json().iter().any(|line| line.to_string().contains("card-4242")),
        "payloads aren't logged"
    );
    Ok(())
}

#[tokio::test]
async fn a_bulk_dispatch_logs_each_job() -> laravel::Result<()> {
    let (lines, _guard) = Lines::capture();
    app("accepting")
        .scope(async || {
            queue::bulk([receipt("a"), receipt("b"), receipt("c")])
                .on_queue("batch")
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    let queued = queued(&lines);
    assert_eq!(queued.len(), 3);
    for line in &queued {
        assert_eq!(line["fields"]["job"], "logging.receipt");
        assert_eq!(line["fields"]["connection"], "accepting");
        assert_eq!(line["fields"]["queue"], "batch");
    }
    Ok(())
}

#[tokio::test]
async fn a_job_on_the_sync_connection_logs_that_it_was_queued() -> laravel::Result<()> {
    let (lines, _guard) = Lines::capture();
    app("sync")
        .scope(async || {
            receipt("a").dispatch().await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    let queued = queued(&lines);
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["fields"]["connection"], "sync");
    Ok(())
}

#[tokio::test]
async fn a_faked_dispatch_logs_nothing() -> laravel::Result<()> {
    let (lines, _guard) = Lines::capture();
    app("accepting")
        .scope(async || {
            let _fake = queue::fake();
            receipt("a").dispatch().await?;
            queue::bulk([receipt("b")]).await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    assert!(queued(&lines).is_empty());
    Ok(())
}

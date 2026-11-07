//! Health checks: callbacks that check the services the application depends on, such as its
//! database, run by the readiness check that [`Routing::ready`](crate::routing::Routing::ready)
//! answers and by the `health` command.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::Result;
use crate::console::markup::clean;
use crate::console::theme::elapsed;
use crate::console::{Console, clap};
use crate::container::{self, BoxedCall, Callback, CallbackResult, Inject, Requirement};
use crate::context::App;
use crate::exceptions::panic;
use crate::foundation::logging::REQUEST_TARGET;
use crate::time::ExactDuration;

const TARGET: &str = "laravel::health";

/// The application's health checks.
///
/// Add checks with [`ApplicationBuilder::with_health`](crate::foundation::ApplicationBuilder::with_health)
/// or [`Registrar::health`](crate::container::Registrar::health). The readiness check runs every
/// check concurrently, each for up to the `health` section's `timeout`. A check fails when it returns
/// an error, panics, or runs out of time. Laravel logs a warning under `laravel::health` when a check
/// starts failing, and a line at `info` when it passes again. Creating the application fails with
/// `StartupError::Health` when two checks have one name or a check injects an unregistered service.
///
/// ```
/// use laravel::container::Inject;
/// # pub struct Search;
/// # impl Search { async fn ping(&self) -> laravel::Result<()> { Ok(()) } }
///
/// async fn search(search: Inject<Search>) -> laravel::Result<()> {
///     search.ping().await
/// }
///
/// laravel::Application::configure().with_health(|health, _| {
///     health.check("search", search);
/// });
/// ```
#[derive(Default)]
pub struct Checks {
    checks: Vec<Check>,
}

struct Check {
    name: String,
    dependencies: Vec<Requirement>,
    call: BoxedCall,
    failing: AtomicBool,
}

/// How one check went.
struct Outcome<'a> {
    name: &'a str,
    duration: Duration,
    error: Option<String>,
}

impl Checks {
    /// Add a check named `name`. The callback is an async function or closure that returns `()`
    /// or `laravel::Result<()>`, and may take `Inject<T>` services and `Section<T>` config
    /// sections, which are resolved on each run.
    pub fn check<H, Args>(&mut self, name: impl Into<String>, callback: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: CallbackResult,
    {
        self.checks.push(Check {
            name: name.into(),
            dependencies: H::dependencies(),
            call: container::boxed(callback),
            failing: AtomicBool::new(false),
        });
        self
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        for (index, check) in self.checks.iter().enumerate() {
            if self.checks[..index].iter().any(|other| other.name == check.name) {
                return Err(format!(
                    "two health checks are named `{}`: give each a name of its own",
                    check.name
                ));
            }
        }
        Ok(())
    }

    /// Run every check concurrently, in the current context.
    async fn run(&self) -> Vec<Outcome<'_>> {
        let timeout = crate::config().health.timeout;

        futures_util::future::join_all(self.checks.iter().map(|check| check.run(timeout))).await
    }
}

impl Check {
    async fn run(&self, timeout: ExactDuration) -> Outcome<'_> {
        let started = Instant::now();
        let error = match tokio::time::timeout(*timeout, panic::catch((self.call)())).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some(format!("the check didn't finish within {timeout}")),
        };

        let was_failing = self.failing.swap(error.is_some(), Ordering::Relaxed);
        match &error {
            Some(error) if !was_failing => {
                tracing::warn!(target: TARGET, check = self.name, "the `{}` health check failed: {error}", self.name);
            }
            None if was_failing => {
                tracing::info!(target: TARGET, check = self.name, "the `{}` health check passed", self.name)
            }
            _ => {}
        }

        Outcome {
            name: &self.name,
            duration: started.elapsed(),
            error,
        }
    }
}

pub(crate) fn check_dependencies(app: &App) -> Result<(), String> {
    let checks = app
        .services
        .built::<Checks>()
        .expect("the application registers its health checks");

    for check in &checks.checks {
        app.services
            .require(&check.dependencies, &format!("the health check `{}`", check.name))?;
    }
    Ok(())
}

/// Answer the readiness check, in the request's context: `503` while the server stops, when the
/// application can't boot, or when a check fails, and `200` otherwise. In debug mode, the body also
/// holds each failing check's error.
pub(crate) async fn ready(app: &App) -> Response {
    if app.shutdown.is_stopping() {
        return respond(false, Map::new());
    }
    if let Err(error) = app.boot.run().await {
        tracing::error!(target: REQUEST_TARGET, %error, "the readiness check failed: the application can't boot");
        return respond(false, Map::new());
    }

    let checks = app
        .services
        .built::<Checks>()
        .expect("the application registers its health checks");
    let errors: Map<String, Value> = checks
        .run()
        .await
        .into_iter()
        .filter_map(|outcome| Some((outcome.name.to_owned(), Value::String(outcome.error?))))
        .collect();
    let healthy = errors.is_empty();

    respond(healthy, if app.config.app.debug { errors } else { Map::new() })
}

fn respond(healthy: bool, errors: Map<String, Value>) -> Response {
    let (code, status) = if healthy {
        (StatusCode::OK, "healthy")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "unhealthy")
    };
    let mut body = json!({ "status": status });
    if !errors.is_empty() {
        body["errors"] = Value::Object(errors);
    }

    (code, axum::Json(body)).into_response()
}

/// Run the health checks.
#[derive(clap::Parser)]
#[command(name = "health")]
pub(crate) struct Command;

#[crate::console::command]
impl Command {
    async fn handle(self, checks: Inject<Checks>, console: &mut Console) -> Result<u8> {
        let outcomes = checks.run().await;
        if outcomes.is_empty() {
            console.info("No health checks found.");
        }

        let mut failed = false;
        for outcome in outcomes {
            let duration = console.muted(&elapsed(outcome.duration));
            match outcome.error {
                None => console.success(format!("{}  {duration}", outcome.name)),
                Some(error) => {
                    failed = true;
                    console.error(format!("{} failed  {duration}\n{}", outcome.name, clean(&error)));
                }
            }
        }

        Ok(u8::from(failed))
    }
}

impl fmt::Debug for Checks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.checks.iter().map(|check| &check.name))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Application;
    use crate::config::Env;
    use crate::testing::MakesHttpRequests;

    #[tokio::test]
    async fn ready_answers_unavailable_once_the_server_stops() {
        let app = Application::configure()
            .replace_env(Env::default())
            .with_health(|health, _| {
                health.check("search", || async {});
            })
            .with_routing(|routing, _| {
                routing.health("/up").ready("/ready");
            })
            .create();
        app.get("/ready").await.assert_ok();

        app.begin_shutdown();

        app.get("/ready")
            .await
            .assert_status(503)
            .assert_exact_json(json!({ "status": "unhealthy" }));
        app.get("/up").await.assert_ok();
    }
}

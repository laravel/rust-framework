//! Reporting to Laravel Nightwatch: requests, failures, logs and console commands, as the
//! records its agent accepts. A thread of its own sends them, so the application never waits
//! for the agent.

mod agent;
mod execution;
mod layer;
mod record;
mod status;
#[cfg(test)]
mod tests;
mod transport;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use axum::response::Response;
use http::{HeaderMap, Method, StatusCode};
use tracing_subscriber::Layer;

pub(crate) use self::execution::Execution;
use self::execution::{CommandFacts, Kind, Progress, RequestFacts, Route, Stage};
use self::layer::LogLayer;
use self::transport::{Agent, Transport};
use crate::config::Config;
use crate::config::logging::Logging;
use crate::config::nightwatch::Sampling;
use crate::console::Commands;
use crate::context::Context;
use crate::error::Error;
use crate::foundation::logging::BoxedLayer;
use crate::lottery::Lottery;

const TARGET: &str = "laravel::nightwatch";

/// Commands that aren't executions of their own: long-running commands, whose requests, jobs
/// and tasks would be their executions, the agent, and the commands that only help.
const UNREPORTED_COMMANDS: [&str; 7] = [
    "serve",
    "queue:work",
    "schedule:run",
    "schedule:work",
    "nightwatch:agent",
    "nightwatch:status",
    "help",
];

/// Request headers whose values are replaced with their length.
const REDACTED_HEADERS: [&str; 5] = [
    "authorization",
    "cookie",
    "proxy-authorization",
    "x-csrf-token",
    "x-xsrf-token",
];

/// An application's reporting to Nightwatch, and the records on their way to the agent.
#[derive(Debug)]
pub(crate) struct Nightwatch {
    deployment: String,
    server: String,
    sampling: Sampling,
    transport: Transport,
    base_path: PathBuf,
    laravel_cloud: bool,
}

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<agent::NightwatchAgent>();
    commands.add::<status::NightwatchStatus>();
}

impl Nightwatch {
    /// Start reporting, when the application has a token.
    pub(crate) fn start(config: &Config) -> Option<Arc<Self>> {
        let nightwatch = &config.nightwatch;
        let agent = Agent::new(&nightwatch.ingest_uri, nightwatch.token.as_deref()?);

        match Transport::start(agent, transport::QUEUE) {
            Ok(transport) => Some(Arc::new(Self {
                deployment: record::limit(nightwatch.deployment.clone(), record::TINY_TEXT),
                server: record::limit(nightwatch.server.clone(), record::TINY_TEXT),
                sampling: nightwatch.sampling,
                transport,
                base_path: config.app.base_path.clone(),
                laravel_cloud: config.app.laravel_cloud,
            })),
            Err(error) => {
                tracing::error!(target: TARGET, %error, "Nightwatch reporting couldn't start");
                None
            }
        }
    }

    /// Wait for the records sent so far to reach the agent, for as long as one payload may take.
    pub(crate) async fn flush(&self) {
        self.transport.flush().await;
    }

    fn execution(self: &Arc<Self>, kind: Kind, id: String, preview: String, sampled: bool) -> Arc<Execution> {
        Arc::new(Execution::new(Arc::clone(self), kind, id, preview, sampled))
    }

    /// A source file's path, relative to the application when it's in it.
    fn relative(&self, file: &str) -> String {
        match std::path::Path::new(file).strip_prefix(&self.base_path) {
            Ok(relative) if self.base_path.is_absolute() => relative.to_string_lossy().into_owned(),
            _ => file.to_owned(),
        }
    }
}

/// The layer that reports log events at the logging section's level.
pub(crate) fn log_layer(logging: &Logging) -> BoxedLayer {
    LogLayer.with_filter(logging.level.filter()).boxed()
}

pub(crate) fn request_started(context: &Context, request: &axum::extract::Request) {
    let Some(nightwatch) = context.nightwatch() else {
        return;
    };

    let headers = request.headers();
    let id = nightwatch
        .laravel_cloud
        .then(|| headers.get("cloud-request-id")?.to_str().ok())
        .flatten()
        .filter(|id| !id.is_empty())
        .map_or_else(|| crate::str::uuid().to_string(), str::to_owned);
    let path_and_query = request.uri().path_and_query().map_or("/", |path| path.as_str());
    let facts = RequestFacts {
        method: request.method().to_string(),
        url: format!("{}{path_and_query}", context.root()),
        ip: client_ip(request).unwrap_or_default(),
        headers: headers.clone(),
        request_size: headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse().ok())
            .unwrap_or(0),
    };
    let preview = record::limit(
        format!("{} {}", request.method(), request.uri().path()),
        record::TINY_TEXT,
    );
    let sampled = sample(nightwatch.sampling.requests);

    context.set_execution(nightwatch.execution(Kind::Request(facts), id, preview, sampled));
}

fn client_ip(request: &axum::extract::Request) -> Option<String> {
    let extensions = request.extensions();

    extensions
        .get::<crate::http::middleware::TrustedClient>()
        .map(|client| client.0)
        .or_else(|| {
            extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|info| info.0.ip().to_canonical())
        })
        .map(|ip| ip.to_string())
}

pub(crate) fn route_matched(methods: &[String], path: &str, domain: Option<&str>, action: &str) {
    let Some(execution) = current() else {
        return;
    };

    let mut methods = methods.to_vec();
    methods.sort();

    execution.state().progress.route = Some(Route {
        methods,
        domain: domain.unwrap_or_default().to_owned(),
        path: path.to_owned(),
        action: action.to_owned(),
    });
}

/// Time a route's handler, with its error boundary: the request's `action` stage. Middleware
/// before and after it are the `before_middleware` and `after_middleware` stages.
pub(crate) async fn time_action(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let Some(execution) = current() else {
        return next.run(request).await;
    };

    {
        let mut state = execution.state();
        state.progress.action_started = Some(Instant::now());
        state.stage = Stage::Action;
    }
    let response = next.run(request).await;
    {
        let mut state = execution.state();
        state.progress.action_finished = Some(Instant::now());
        state.stage = Stage::AfterMiddleware;
    }

    response
}

/// Note that the kernel has the request's response. Its record is made once the body is sent.
pub(crate) fn responded(context: &Context, status: StatusCode) {
    let Some(execution) = context.execution() else {
        return;
    };

    let routed = {
        let mut state = execution.state();
        state.progress.responded = Some((Instant::now(), status));
        state.stage = Stage::Sending;
        state.progress.route.is_some()
    };

    // Unrouted successes are public files, assets, CORS preflights and `OPTIONS`, but a `404` is reported...
    if !routed && status.as_u16() < 400 {
        execution.discard();
    }
}

/// Report the request, now that its body has been sent, or dropped.
pub(crate) fn sent(context: &Context, sent: u64) {
    if let Some(execution) = context.execution() {
        execution.finish(|progress| request_record(context, execution, progress, sent));
    }
}

fn request_record(context: &Context, execution: &Execution, progress: &Progress, sent: u64) -> Option<String> {
    let Kind::Request(request) = &execution.kind else {
        return None;
    };
    let (responded, status) = progress.responded?;
    let now = Instant::now();
    let since = |from: Instant, to: Instant| record::micros(to.saturating_duration_since(from));

    let stages = match (progress.action_started, progress.action_finished) {
        (Some(started), Some(finished)) => record::RequestStages {
            before_middleware: since(execution.started, started),
            action: since(started, finished),
            after_middleware: since(finished, responded),
            sending: since(responded, now),
            ..Default::default()
        },
        _ => record::RequestStages {
            before_middleware: since(execution.started, responded),
            sending: since(responded, now),
            ..Default::default()
        },
    };
    let duration = stages.before_middleware + stages.action + stages.after_middleware + stages.sending;

    let empty = Route::default();
    let route = progress.route.as_ref().unwrap_or(&empty);
    let method = request.method.as_str();
    let is_safe = [Method::GET, Method::HEAD, Method::OPTIONS, Method::TRACE]
        .iter()
        .any(|safe| safe.as_str() == method);
    // Request bodies are never captured...
    let payload = if status == StatusCode::INTERNAL_SERVER_ERROR && !is_safe {
        r#"{"_nightwatch_error":"NOT_ENABLED"}"#
    } else {
        ""
    };

    record::to_json(&record::Request {
        common: common(execution, "request", 1, execution.timestamp()),
        _group: record::xxh128(&format!("{},{},{}", route.methods.join("|"), route.domain, route.path)),
        trace_id: &execution.id,
        user: "",
        method,
        url: record::limit(request.url.clone(), record::TEXT),
        route_name: "",
        route_methods: &route.methods,
        route_domain: &route.domain,
        route_path: &route.path,
        route_action: &route.action,
        ip: &request.ip,
        duration,
        status_code: status.as_u16(),
        request_size: request.request_size,
        response_size: sent,
        stages,
        counts: progress.counts,
        exception_preview: record::limit(progress.exception_preview.clone(), record::TINY_TEXT),
        context: &logged_values(context),
        headers: record::limit(redacted_headers(&request.headers), record::TEXT),
        payload,
    })
}

/// The request's headers as JSON, by lowercase name, with credentials redacted.
fn redacted_headers(headers: &HeaderMap) -> String {
    let mut json = serde_json::Map::new();
    for name in headers.keys() {
        let redacted = REDACTED_HEADERS.contains(&name.as_str());
        let values = headers
            .get_all(name)
            .iter()
            .map(|value| {
                let value = String::from_utf8_lossy(value.as_bytes());
                let value = if redacted {
                    record::redact_header(name.as_str(), &value)
                } else {
                    value.into_owned()
                };
                serde_json::Value::String(value)
            })
            .collect();
        json.insert(name.as_str().to_owned(), serde_json::Value::Array(values));
    }

    serde_json::Value::Object(json).to_string()
}

/// Report a failure, unless the execution it happened in isn't reported. `handled` failures
/// were reported by the application itself, with [`laravel::report`](crate::report).
pub(crate) fn report(error: &Error, handled: bool) {
    let Some(execution) = current() else {
        return;
    };
    execution.sample_failure();
    if !execution.reporting() {
        return;
    }

    let message: Vec<String> = error.chain().map(ToString::to_string).collect();
    let message = record::limit(message.join(": "), record::TEXT);
    let class = if error.is::<crate::exceptions::panic::Panic>() {
        "panic".to_owned()
    } else {
        error.type_name().to_owned()
    };
    let (file, line) = crate::exceptions::origin(error).map_or_else(Default::default, |(file, line)| {
        (execution.nightwatch.relative(file), line)
    });
    let trace = if file.is_empty() {
        "[]".to_owned()
    } else {
        let frame = record::Frame {
            file: format!("{file}:{line}"),
            source: "",
            code: None,
        };
        record::to_json(&[frame]).unwrap_or_else(|| "[]".to_owned())
    };

    let (stage, preview) = {
        let mut state = execution.state();
        state.progress.counts.exceptions += 1;
        if !handled {
            state.progress.exception_preview.clone_from(&message);
        }
        (state.stage, state.progress.execution_preview.clone())
    };

    let Some(json) = record::to_json(&record::Exception {
        common: common(&execution, "exception", 3, record::timestamp(SystemTime::now())),
        _group: group(&class, &file, line),
        execution: execution_fields(&execution, stage, &preview),
        class: record::limit(class, record::TEXT),
        file: record::limit(file, record::TEXT),
        line,
        message,
        code: "0",
        trace: record::limit(trace, record::MEDIUM_TEXT),
        handled,
        php_version: "",
        laravel_version: "",
    }) else {
        return;
    };

    if handled {
        execution.write(json);
    } else {
        execution.write_now(json);
    }
}

/// The `_group` of a failure: the same failure, made in the same place. A type is grouped by
/// its name without its module path or generics, which can change between compiler releases.
fn group(class: &str, file: &str, line: u32) -> String {
    let name = class.split('<').next().unwrap_or(class);
    let name = name.rsplit("::").next().unwrap_or(name);

    record::xxh128(&format!("{name},0,{file},{line}"))
}

/// The execution a log event in the current context would be reported in, checked before
/// its fields are read.
fn log_target() -> Option<(Context, Arc<Execution>)> {
    let context = Context::current()?;
    let execution = Arc::clone(context.execution()?);

    execution.reporting().then_some((context, execution))
}

fn log(
    (context, execution): (Context, Arc<Execution>),
    level: &'static str,
    message: String,
    fields: &serde_json::Map<String, serde_json::Value>,
) {
    let (stage, preview) = {
        let mut state = execution.state();
        state.progress.counts.logs += 1;
        (state.stage, state.progress.execution_preview.clone())
    };

    if let Some(json) = record::to_json(&record::Log {
        common: common(&execution, "log", 1, record::timestamp(SystemTime::now())),
        execution: execution_fields(&execution, stage, &preview),
        level,
        message: record::limit(message, record::TEXT),
        context: record::limit(serde_json::Value::Object(fields.clone()).to_string(), record::TEXT),
        extra: record::limit(logged_values(&context), record::TEXT),
    }) {
        execution.write(json);
    }
}

/// Start reporting a console invocation, before the application boots. It becomes a command's
/// execution once the command is known.
pub(crate) fn invocation_started(context: &Context) {
    if let Some(nightwatch) = context.nightwatch() {
        let id = crate::str::uuid().to_string();
        context.set_execution(nightwatch.execution(Kind::Command, id, String::new(), false));
    }
}

/// Note the command an invocation runs, with its arguments.
pub(crate) fn command_started(name: &str, class: &'static str, arguments: &[OsString]) {
    let Some(execution) = current() else {
        return;
    };

    if UNREPORTED_COMMANDS.contains(&name) {
        execution.discard();
        return;
    }

    let sampled = sample(execution.nightwatch.sampling.commands);
    let command: Vec<_> = arguments.iter().map(|argument| argument.to_string_lossy()).collect();
    let mut state = execution.state();
    state.sampled |= sampled;
    state.stage = Stage::Action;
    state.progress.action_started = Some(Instant::now());
    state.progress.execution_preview = record::limit(name.to_owned(), record::TINY_TEXT);
    state.progress.command = Some(CommandFacts {
        name: name.to_owned(),
        class,
        command: command.join(" "),
    });
}

pub(crate) fn command_returned() {
    if let Some(execution) = current() {
        execution.state().progress.action_finished = Some(Instant::now());
    }
}

/// End a console invocation, then wait for its records to be sent, since the process is
/// likely to exit.
pub(crate) async fn invocation_finished(context: &Context, exit_code: u8) {
    let Some(execution) = context.execution() else {
        return;
    };

    // An invocation that isn't reported, such as `serve`, has nothing of its own to wait for...
    if execution.finish(|progress| command_record(context, execution, progress, exit_code)) {
        execution.nightwatch.flush().await;
    }
}

fn command_record(context: &Context, execution: &Execution, progress: &Progress, exit_code: u8) -> Option<String> {
    let command = progress.command.as_ref()?;
    let now = Instant::now();
    let started = progress.action_started.unwrap_or(now);
    let finished = progress.action_finished.unwrap_or(now);
    let bootstrap = record::micros(started.saturating_duration_since(execution.started));
    let action = record::micros(finished.saturating_duration_since(started));
    let terminating = record::micros(now.saturating_duration_since(finished));

    record::to_json(&record::Command {
        common: common(execution, "command", 1, execution.timestamp()),
        _group: record::xxh128(&command.name),
        trace_id: &execution.id,
        class: command.class,
        name: &command.name,
        command: &command.command,
        exit_code,
        duration: bootstrap + action + terminating,
        bootstrap,
        action,
        terminating,
        counts: progress.counts,
        exception_preview: record::limit(progress.exception_preview.clone(), record::TINY_TEXT),
        context: &logged_values(context),
    })
}

fn common<'a>(execution: &'a Execution, kind: &'static str, version: u8, timestamp: f64) -> record::Common<'a> {
    record::Common {
        v: version,
        t: kind,
        timestamp,
        deploy: &execution.nightwatch.deployment,
        server: &execution.nightwatch.server,
    }
}

fn execution_fields<'a>(execution: &'a Execution, stage: Stage, preview: &'a str) -> record::Execution<'a> {
    record::Execution {
        trace_id: &execution.id,
        execution_source: execution.source(),
        execution_id: &execution.id,
        execution_preview: preview,
        execution_stage: stage.as_str(),
        user: "",
    }
}

/// The values added to the context, as JSON.
fn logged_values(context: &Context) -> String {
    serde_json::Value::Object(context.values().logged.clone()).to_string()
}

fn current() -> Option<Arc<Execution>> {
    Context::current()?.execution().cloned()
}

/// Whether to report an execution, at a rate from `0.0` to `1.0`.
fn sample(rate: f64) -> bool {
    Lottery::odds((rate * 1_000_000.0).round() as u32, 1_000_000).draw()
}

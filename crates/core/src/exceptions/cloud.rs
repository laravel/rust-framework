//! Reporting errors to Laravel Cloud's exceptions page, with the payload Laravel Classic sends.

use std::cell::Cell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use http::HeaderMap;
use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::config::cloud::Exceptions;
use crate::context::{Context, Internals};
use crate::error::{Error, ErrorInternals as _};
use crate::foundation::cloud::Socket;

tokio::task_local! {
    /// The command, scheduled task, and job that the current task runs, for the errors it reports.
    static EXECUTION: Execution;
}

thread_local! {
    /// Whether the application reports the error itself, with `laravel::report`, rather than
    /// failing the work it does.
    static HANDLED: Cell<bool> = const { Cell::new(false) };
}

/// The hidden context value that carries the trace ID of the request or command that dispatched a
/// job: the request's `Cloud-Request-ID`, or the command's trace ID.
pub const TRACE_ID: &str = "laravel_cloud_trace_id";
/// The hidden context value that carries the logged-in user's ID.
pub const USER_ID: &str = "laravel_cloud_user_id";

/// The work around an error: the innermost scheduled task and job that run it.
#[derive(Debug, Clone, Default)]
pub struct Execution {
    task: Option<Arc<ScheduledTask>>,
    job: Option<Arc<Job>>,
}

/// The command a context runs, which its errors report after the command has returned.
#[derive(Debug, Default)]
struct CurrentCommand(OnceLock<Command>);

/// A console command, with its arguments and options as Laravel Cloud receives them.
#[derive(Debug)]
pub struct Command {
    pub started_at: jiff::Timestamp,
    pub name: String,
    /// The command line, with the configured arguments and options redacted.
    pub line: String,
}

/// A scheduled task, as Laravel Cloud's exceptions page describes it.
#[derive(Debug)]
pub struct ScheduledTask {
    pub started_at: jiff::Timestamp,
    pub name: String,
    pub cron: String,
    pub repeat_seconds: Option<u8>,
    pub without_overlapping: bool,
    pub on_one_server: bool,
}

/// One attempt of a queued job.
#[derive(Debug)]
pub struct Job {
    pub started_at: jiff::Timestamp,
    pub attempt: u32,
    pub attempt_id: String,
    pub uuid: String,
    pub name: String,
    pub connection: String,
    pub queue: String,
}

impl Command {
    /// Records that `context` runs the command `name`, starting now, as `line`. The jobs the
    /// command dispatches carry its trace ID, so Laravel Cloud ties their errors to the command.
    pub fn record(context: &Context, name: String, line: String) {
        let _ = context.local::<CurrentCommand>().0.set(Self {
            started_at: jiff::Timestamp::now(),
            name,
            line,
        });
        if !context.values().hidden().contains_key(TRACE_ID) {
            let trace_id = command_trace_id(context.config());
            context
                .clone()
                .sync_scope(|| crate::context::add_hidden(TRACE_ID, trace_id));
        }
    }
}

/// The trace ID of the process's command: the `LARAVEL_CLOUD_COMMAND_UUID` Laravel Cloud runs it
/// with, or a new ID for the process when Laravel Cloud didn't start it.
fn command_trace_id(config: &Config) -> String {
    static GENERATED: OnceLock<String> = OnceLock::new();

    match &config.cloud.command_uuid {
        Some(uuid) => uuid.strip_prefix("comm-").unwrap_or(uuid).to_owned(),
        None => GENERATED.get_or_init(|| crate::str::uuid7().to_string()).clone(),
    }
}

impl Execution {
    /// Runs `future` as the scheduled task `task`, or changes nothing for `None`.
    pub fn scheduled_task<F: Future>(task: Option<ScheduledTask>, future: F) -> impl Future<Output = F::Output> {
        let mut execution = Self::current();
        if let Some(task) = task {
            execution.task = Some(Arc::new(task));
        }
        EXECUTION.scope(execution, future)
    }

    /// Runs `future` as the job attempt `job`, or changes nothing for `None`.
    pub fn job<F: Future>(job: Option<Job>, future: F) -> impl Future<Output = F::Output> {
        let mut execution = Self::current();
        if let Some(job) = job {
            execution.job = Some(Arc::new(job));
        }
        EXECUTION.scope(execution, future)
    }

    fn current() -> Self {
        EXECUTION.try_with(Clone::clone).unwrap_or_default()
    }
}

/// Runs `report`, marking the errors it reports as ones the application reported itself.
pub fn handled<R>(report: impl FnOnce() -> R) -> R {
    let previous = HANDLED.replace(true);
    let reported = report();
    HANDLED.set(previous);
    reported
}

/// What Laravel Cloud receives about the request an error happened in, which the kernel records
/// when the application reports errors to Laravel Cloud.
#[derive(Debug)]
pub struct Request {
    pub received_at: jiff::Timestamp,
    pub method: String,
    pub url: String,
    pub ip: String,
    pub headers: HeaderMap,
    pub route: OnceLock<Route>,
}

impl Request {
    /// Records the route that matched the request: its methods, domain, URI pattern, and handler.
    pub fn record_route(&self, methods: &[String], domain: Option<&str>, path: &str, action: &str) {
        let _ = self.route.set(Route {
            methods: methods.to_vec(),
            domain: domain.map(str::to_owned),
            path: path.to_owned(),
            action: action.to_owned(),
        });
    }
}

/// The route that matched the request.
#[derive(Debug)]
pub struct Route {
    pub methods: Vec<String>,
    pub domain: Option<String>,
    pub path: String,
    pub action: String,
}

/// Sends reported errors to Laravel Cloud's socket.
#[derive(Debug)]
pub struct CloudReporter {
    socket: Socket,
    config: Exceptions,
    base_path: PathBuf,
    command_trace_id: String,
}

impl CloudReporter {
    /// The reporter for `config`, or `None` when Laravel Cloud doesn't receive errors.
    pub fn new(config: &Config) -> Option<Self> {
        Some(Self {
            socket: Socket::new(&config.cloud.socket),
            config: config.cloud.exceptions.clone()?,
            base_path: config
                .app
                .base_path
                .canonicalize()
                .unwrap_or_else(|_| config.app.base_path.clone()),
            command_trace_id: command_trace_id(config),
        })
    }

    /// Whether Laravel Cloud receives errors instead of the logs, once it has received `error`.
    pub fn report(&self, error: &Error) -> bool {
        let mut line = self.payload(error).to_string();
        line.push('\n');

        self.socket.send(line.as_bytes()).is_ok() && self.config.stop
    }

    fn payload(&self, error: &Error) -> Value {
        let context = Context::current();
        let values = context.as_ref().map(Internals::values);
        let hidden = |key: &str| values.as_ref()?.hidden().get(key)?.as_str().map(str::to_owned);

        let mut payload = Map::new();
        payload.insert("_cloud_event".into(), "exception".into());
        payload.insert("id".into(), error.report_id().to_string().into());
        payload.insert("timestamp".into(), timestamp(jiff::Timestamp::now()).into());
        payload.insert("exception_context".into(), json!({}));
        payload.insert(
            "laravel_context".into(),
            values
                .as_ref()
                .map_or_else(|| json!({}), |values| values.logged.clone().into()),
        );
        let (trace_id, execution_type, execution_context) = self.execution(context.as_ref(), &hidden);
        payload.insert("trace_id".into(), trace_id.into());
        payload.insert("execution_type".into(), execution_type.into());
        payload.insert("execution_context".into(), execution_context);
        payload.insert("user_id".into(), hidden(USER_ID).into());
        payload.insert("handled".into(), HANDLED.get().into());
        payload.insert("class".into(), error.type_name().into());
        payload.insert("code".into(), "0".into());
        payload.insert("message".into(), error.to_string().into());
        payload.insert("trace".into(), self.trace(error).into());
        let previous: Vec<Value> = error
            .chain()
            .skip(1)
            .map(|cause| {
                json!({
                    "class": "std::error::Error",
                    "code": "0",
                    "message": crate::error::message(cause),
                    "trace": [],
                })
            })
            .collect();
        payload.insert("previous".into(), previous.into());

        Value::Object(payload)
    }

    fn execution(
        &self,
        context: Option<&Context>,
        hidden: &dyn Fn(&str) -> Option<String>,
    ) -> (Option<String>, &'static str, Value) {
        let execution = Execution::current();

        if let Some(job) = &execution.job {
            return (
                hidden(TRACE_ID),
                "job",
                json!({
                    "timestamp": timestamp(job.started_at),
                    "attempt": job.attempt,
                    "attempt_id": job.attempt_id,
                    "uuid": job.uuid,
                    "name": job.name,
                    "connection": job.connection,
                    "queue": job.queue,
                }),
            );
        }
        if let Some(task) = &execution.task {
            return (
                Some(self.command_trace_id.clone()),
                "scheduled_task",
                json!({
                    "timestamp": timestamp(task.started_at),
                    "name": task.name,
                    "class": null,
                    "cron": task.cron,
                    "timezone": "UTC",
                    "repeat_seconds": task.repeat_seconds,
                    "without_overlapping": task.without_overlapping,
                    "on_one_server": task.on_one_server,
                    "run_in_background": false,
                    "even_in_maintenance_mode": false,
                }),
            );
        }
        if let Some(request) = context.and_then(Internals::request) {
            let details = request.cloud();
            return (
                request.cloud_request_id().map(str::to_owned),
                "request",
                json!({
                    "timestamp": details.map(|details| timestamp(details.received_at)),
                    "headers": details.map(|details| self.headers(&details.headers)),
                    "method": details.map(|details| &details.method),
                    "url": details.map(|details| &details.url),
                    "ip": details.map(|details| &details.ip),
                    "route": details.and_then(|details| details.route.get()).map(|route| json!({
                        "name": null,
                        "methods": route.methods,
                        "domain": route.domain,
                        "path": route.path,
                        "action": route.action,
                    })),
                    "payload": self.config.capture_request_payload
                        .then(|| request.form_input())
                        .flatten()
                        .map(|input| self.redact_payload(&input)),
                    "files": null,
                }),
            );
        }

        let command = context.map(|context| context.local::<CurrentCommand>());
        let command = command.as_ref().and_then(|command| command.0.get());
        (
            Some(self.command_trace_id.clone()),
            "command",
            json!({
                "timestamp": command.map(|command| timestamp(command.started_at)),
                "name": command.map_or_else(
                    || std::env::args().skip(1).find(|argument| !argument.starts_with('-')),
                    |command| Some(command.name.clone()),
                ),
                "class": null,
                "command": command.map(|command| &command.line),
            }),
        )
    }

    /// The request's headers, with each name's values in a list, and the configured headers redacted.
    fn headers(&self, headers: &HeaderMap) -> Value {
        let mut redacted = Map::new();
        for name in headers.keys() {
            let sensitive = self
                .config
                .redact_headers
                .iter()
                .any(|header| header.eq_ignore_ascii_case(name.as_str()));
            let values = headers
                .get_all(name)
                .iter()
                .map(|value| {
                    let value = String::from_utf8_lossy(value.as_bytes());
                    let value = match name.as_str() {
                        _ if !sensitive => value.into_owned(),
                        "authorization" | "proxy-authorization" => redact_authorization(&value),
                        "cookie" => redact_cookies(&value),
                        _ => redact(&value),
                    };
                    Value::String(value)
                })
                .collect();
            redacted.insert(name.as_str().to_owned(), Value::Array(values));
        }

        Value::Object(redacted)
    }

    fn redact_payload(&self, payload: &Map<String, Value>) -> Value {
        let fields = &self.config.redact_request_payload_fields;
        let redacted = payload
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::Object(object) => self.redact_payload(object),
                    Value::Array(items) => Value::Array(
                        items
                            .iter()
                            .map(|item| match item {
                                Value::Object(object) => self.redact_payload(object),
                                other => other.clone(),
                            })
                            .collect(),
                    ),
                    Value::String(text) if fields.contains(key) => redact(text).into(),
                    Value::Number(number) if fields.contains(key) => redact(&number.to_string()).into(),
                    Value::Bool(flag) if fields.contains(key) => redact(if *flag { "1" } else { "0" }).into(),
                    other => other.clone(),
                };
                (key.clone(), value)
            })
            .collect();

        Value::Object(redacted)
    }

    /// The error's trace in Laravel Classic's frames: where the error was created, then each line
    /// further out in its backtrace with the function called there, without the standard
    /// library's frames, such as its panic machinery and thread start.
    fn trace(&self, error: &Error) -> Vec<Value> {
        let location = error
            .location()
            .map(|location| (location.file().to_owned(), location.line()))
            .or_else(|| {
                let panic = error.downcast_ref::<super::panic::Panic>()?.location()?;
                Some((panic.file.clone(), panic.line))
            });

        let mut sites = Vec::new();
        if let Some(trace) = error.trace() {
            let mut trace = trace.as_ref().clone();
            trace.resolve();
            let symbols = trace.frames().iter().flat_map(backtrace::BacktraceFrame::symbols);
            // Frames without a file are no use on the exceptions page, and an async stack ends in
            // hundreds of the runtime's frames...
            let mut recording = true;
            let found = symbols.filter_map(|symbol| {
                let (file, line) = (symbol.filename()?, symbol.lineno()?);
                // The standard library's frames point into its sources under `/rustc/<hash>/`...
                if file.starts_with("/rustc/") {
                    return None;
                }
                let relative = self.relative(&file.to_string_lossy());
                // Release builds inline these frames under short names, such as `new`, so they're
                // known by their files...
                recording = recording && records_the_trace(file, &relative);
                (!recording).then(|| Site {
                    function: symbol.name().map(|name| format!("{name:#}")),
                    file: relative,
                    line,
                })
            });
            sites.extend(found.take(MAX_FRAMES));
        }

        // The backtrace starts where the error was created, which is its location, unless a
        // `#[track_caller]` function created it for a line further out...
        if let Some((file, line)) = location {
            let file = self.relative(&file);
            match sites.iter().position(|site| site.file == file && site.line == line) {
                Some(at) => drop(sites.drain(..at)),
                None => sites.insert(
                    0,
                    Site {
                        function: None,
                        file,
                        line,
                    },
                ),
            }
        }

        classic_frames(&sites)
    }

    /// The path relative to the application's base path, when it's inside it, or to where Cargo
    /// keeps the dependency it's in.
    fn relative(&self, file: &str) -> String {
        let path = Path::new(file);
        path.strip_prefix(&self.base_path).map_or_else(
            |_| dependency_path(path).unwrap_or_else(|| file.to_owned()),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        )
    }
}

/// A file's path from the dependency it's in under `vendor/`, where Laravel Cloud collapses a
/// trace's frames as it does a PHP application's Composer packages, when Cargo downloaded the
/// dependency: a crate from a registry starts at its name and version, such as
/// `vendor/axum-0.8.9/src/routing/mod.rs`, and a Git repository at its name, such as
/// `vendor/rust-framework/crates/http/src/lib.rs`.
fn dependency_path(path: &Path) -> Option<String> {
    let components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let after = |first: &str, second: &str| {
        components
            .windows(2)
            .rposition(|pair| pair[0] == first && pair[1] == second)
    };

    let parts: Vec<&str> = if let Some(at) = after("registry", "src") {
        // `registry/src/<index>/<crate>-<version>/…`...
        components.get(at + 3..)?.iter().map(String::as_str).collect()
    } else {
        // `git/checkouts/<repository>-<hash>/<revision>/…`...
        let at = after("git", "checkouts")?;
        let checkout = components.get(at + 2)?;
        let repository = checkout.rsplit_once('-').map_or(checkout.as_str(), |(name, _)| name);
        std::iter::once(repository)
            .chain(components.get(at + 4..)?.iter().map(String::as_str))
            .collect()
    };

    (parts.len() > 1).then(|| format!("vendor/{}", parts.join("/")))
}

/// A line of a backtrace, and the function it's in, when the backtrace names it.
struct Site {
    function: Option<String>,
    file: String,
    line: u32,
}

/// Laravel Classic's frames for a backtrace's lines, from the innermost out. A PHP frame names the
/// function called at its line, so Laravel Cloud labels each line with the next frame's function,
/// the one the line is in: the first frame has only where the error was created, each frame after
/// it the function the line before it is in, and a last frame without a file the outermost
/// line's function.
fn classic_frames(sites: &[Site]) -> Vec<Value> {
    let mut frames = Vec::with_capacity(sites.len() + 1);
    let mut called: Option<&str> = None;
    for site in sites {
        let mut frame = json!({ "file": site.file, "line": site.line });
        if let (Some(function), Value::Object(frame)) = (called, &mut frame) {
            frame.extend(callable(function));
        }
        frames.push(frame);
        called = site.function.as_deref();
    }
    if let Some(function) = called {
        frames.push(Value::Object(callable(function)));
    }

    frames
}

/// The `class`, `type`, and `function` of a frame for a demangled Rust function name, such as
/// `app::http::handlers::logs` and `error` for `app::http::handlers::logs::error::{closure#0}`. A
/// closure or async body is known by the function it's in, and generic arguments are left out. A
/// trait method is known by its type, such as `axum::routing::Router` and `call` for
/// `<axum::routing::Router<S> as tower_service::Service<R>>::call`, or by its trait when the type
/// is a function, a closure, or a type without a name of its own, such as `str`.
fn callable(name: &str) -> Map<String, Value> {
    let mut path = path_of(name);
    let mut callable = Map::new();
    match path.pop() {
        Some(function) => {
            if !path.is_empty() {
                callable.insert("class".into(), path.join("::").into());
                callable.insert("type".into(), "::".into());
            }
            callable.insert("function".into(), function.into());
        }
        // A short name, such as `{async_fn#0}`, which line tables alone give an inlined function...
        None => {
            callable.insert("function".into(), "{closure}".into());
        }
    }

    callable
}

/// The named segments of a demangled path, without its closures, async bodies, impl blocks, and
/// generic arguments.
fn path_of(name: &str) -> Vec<String> {
    let mut segments = split_path(name).into_iter();
    let mut path = Vec::new();
    if let Some(first) = segments.next() {
        match first.strip_prefix('<').and_then(|inner| inner.strip_suffix('>')) {
            // `<Type as Trait>` or `<Type>`...
            Some(qualified) => {
                let (ty, r#trait) = split_as(qualified);
                // A type's name starts with a capital, unlike a function's or a closure's...
                let named = !ty.starts_with("dyn ")
                    && split_path(ty)
                        .last()
                        .is_some_and(|last| last.starts_with(|c: char| c.is_uppercase()));
                match r#trait {
                    Some(r#trait) if !named => path.extend(path_of(r#trait)),
                    _ => path.extend(path_of(ty)),
                }
            }
            None => path.extend(named_segment(&first)),
        }
    }
    path.extend(segments.filter_map(|segment| named_segment(&segment)));

    path
}

/// A path segment without its generic arguments, or nothing for a closure, an async body, an impl
/// block, or a turbofish.
fn named_segment(segment: &str) -> Option<String> {
    let end = segment.find(['<', '{']).unwrap_or(segment.len());
    let name = &segment[..end];
    (!name.is_empty()).then(|| name.to_owned())
}

/// A demangled path's segments, split at the `::` outside its generic arguments, parentheses, and
/// brackets. The `>` of a function type's `->` doesn't close anything.
fn split_path(name: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let (mut depth, mut start) = (0_usize, 0);
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'>') => i += 1,
            b'<' | b'(' | b'[' => depth += 1,
            b'>' | b')' | b']' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && bytes.get(i + 1) == Some(&b':') => {
                segments.push(name[start..i].to_owned());
                i += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    segments.push(name[start..].to_owned());

    segments
}

/// A qualified path's type and, after its top-level ` as `, its trait.
fn split_as(qualified: &str) -> (&str, Option<&str>) {
    let bytes = qualified.as_bytes();
    let mut depth = 0_usize;
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' if i > 0 && bytes[i - 1] == b'-' => {}
            b'>' | b')' | b']' => depth = depth.saturating_sub(1),
            b' ' if depth == 0 && qualified[i..].starts_with(" as ") => {
                return (&qualified[..i], Some(&qualified[i + 4..]));
            }
            _ => {}
        }
    }

    (qualified, None)
}

/// The most frames of a backtrace that Laravel Cloud receives.
const MAX_FRAMES: usize = 64;

/// Whether a frame at the top of a backtrace records it: the `backtrace` crate's frames, and the
/// framework's frames that create the error or catch the panic.
fn records_the_trace(file: &Path, relative: &str) -> bool {
    relative.starts_with("vendor/backtrace-")
        || file.ends_with(crate::error::FILE)
        || file.ends_with(super::panic::FILE)
}

/// A value's length in place of the value, as Laravel Classic redacts it.
fn redact(value: &str) -> String {
    match value.len() {
        1 => "[1 byte redacted]".to_owned(),
        length => format!("[{length} bytes redacted]"),
    }
}

/// An `Authorization` header's value, redacted after its scheme when the scheme is a known one.
fn redact_authorization(value: &str) -> String {
    const SCHEMES: [&str; 14] = [
        "basic",
        "bearer",
        "concealed",
        "digest",
        "dpop",
        "gnap",
        "hoba",
        "mutual",
        "negotiate",
        "oauth",
        "privatetoken",
        "scram-sha-1",
        "scram-sha-256",
        "vapid",
    ];

    match value.split_once(' ') {
        Some((scheme, credentials)) if SCHEMES.iter().any(|known| known.eq_ignore_ascii_case(scheme)) => {
            format!("{scheme} {}", redact(credentials))
        }
        _ => redact(value),
    }
}

/// A `Cookie` header's value, with each cookie's name kept and its value redacted.
fn redact_cookies(value: &str) -> String {
    let cookies: Option<Vec<String>> = value
        .split(';')
        .map(|cookie| {
            let (name, value) = cookie.split_once('=')?;
            Some(format!("{}={}", name.trim(), redact(value)))
        })
        .collect();

    cookies.map_or_else(|| redact(value), |cookies| cookies.join("; "))
}

/// A time as Laravel Cloud reads it, such as `2026-11-25 15:02:58.476885`, in UTC.
pub fn timestamp(time: jiff::Timestamp) -> String {
    time.strftime("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// A command line token, quoted for a shell unless it's a plain word, as Symfony's console
/// escapes it.
pub fn escape_token(token: &str) -> String {
    if !token.is_empty() && token.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-')) {
        token.to_owned()
    } else {
        format!("'{}'", token.replace('\'', r"'\''"))
    }
}

/// A command line value, redacted when the argument or option `name` is one the configuration
/// redacts.
pub fn command_value(config: &Exceptions, name: &str, value: &str) -> String {
    if config.redact_command_input_fields.iter().any(|field| field == name) {
        redact(value)
    } else {
        escape_token(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_values_keep_their_length_and_the_parts_cloud_shows() {
        assert_eq!(redact("s"), "[1 byte redacted]");
        assert_eq!(redact_authorization("Bearer abc123"), "Bearer [6 bytes redacted]");
        assert_eq!(redact_authorization("Token abc123"), "[12 bytes redacted]");
        assert_eq!(
            redact_cookies("laravel_session=abcd; XSRF-TOKEN=xy"),
            "laravel_session=[4 bytes redacted]; XSRF-TOKEN=[2 bytes redacted]"
        );
        assert_eq!(redact_cookies("not a cookie"), "[12 bytes redacted]");
    }

    #[test]
    fn dependency_frames_start_at_the_dependency() {
        let path = |path: &str| dependency_path(Path::new(path));
        assert_eq!(
            path("/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/axum-0.8.9/src/handler/mod.rs"),
            Some("vendor/axum-0.8.9/src/handler/mod.rs".to_owned())
        );
        assert_eq!(
            path("/root/.cargo/git/checkouts/rust-framework-3c1f9a2b7d4e5f60/74ec6ce/crates/http/src/lib.rs"),
            Some("vendor/rust-framework/crates/http/src/lib.rs".to_owned())
        );
        assert_eq!(path("/srv/app/src/lib.rs"), None);
        assert_eq!(
            path("/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f"),
            None
        );
    }

    #[test]
    fn each_frame_names_the_function_called_at_its_line() {
        let sites = [
            Site {
                function: Some("app::http::handlers::logs::error::{closure#0}".into()),
                file: "src/http/handlers/logs.rs".into(),
                line: 26,
            },
            Site {
                function: Some(
                    "<app::routes::{closure#2} as laravel::routing::handler::Handler<()>>::into_method_router::{closure#0}"
                        .into(),
                ),
                file: "vendor/rust-framework/crates/http/src/routing/handler.rs".into(),
                line: 85,
            },
        ];

        assert_eq!(
            classic_frames(&sites),
            vec![
                json!({ "file": "src/http/handlers/logs.rs", "line": 26 }),
                json!({
                    "file": "vendor/rust-framework/crates/http/src/routing/handler.rs",
                    "line": 85,
                    "class": "app::http::handlers::logs",
                    "type": "::",
                    "function": "error",
                }),
                json!({ "class": "laravel::routing::handler::Handler", "type": "::", "function": "into_method_router" }),
            ]
        );
    }

    #[test]
    fn functions_are_named_by_their_path_without_closures_or_generics() {
        let label = |name: &str| {
            let callable = callable(name);
            let class = callable
                .get("class")
                .and_then(Value::as_str)
                .map(|class| format!("{class}::"));
            format!(
                "{}{}",
                class.unwrap_or_default(),
                callable["function"].as_str().unwrap()
            )
        };

        assert_eq!(label("app::routes::{closure#1}"), "app::routes");
        assert_eq!(label("<app::ProbeFail>::handle::{closure#0}"), "app::ProbeFail::handle");
        assert_eq!(
            label("<laravel::console::Commands>::add::<app::ProbeFail>::{closure#0}::{closure#0}"),
            "laravel::console::Commands::add"
        );
        assert_eq!(
            label(
                "<futures_util::future::future::map::Map<core::pin::Pin<alloc::boxed::Box<dyn core::future::future::Future<Output = ()> + core::marker::Send>>, fn(()) -> core::result::Result<(), !>> as core::future::Future>::poll"
            ),
            "futures_util::future::future::map::Map::poll"
        );
        assert_eq!(
            label(
                "<<app::routes::{closure#2} as laravel::routing::handler::Handler<()>>::into_method_router::{closure#0} as axum::handler::Handler<((),), ()>>::call::{closure#0}"
            ),
            "axum::handler::Handler::call"
        );
        assert_eq!(
            label("<dyn core::any::Any as core::fmt::Debug>::fmt"),
            "core::fmt::Debug::fmt"
        );
        assert_eq!(
            label("<app::failing_task as laravel::container::callback::Callback<()>>::call::{closure#0}"),
            "laravel::container::callback::Callback::call"
        );
        // Line tables alone name an inlined function without its path...
        assert_eq!(label("poll<core::pin::Pin<alloc::boxed::Box<()>>, fn() -> ()>"), "poll");
        assert_eq!(label("{async_fn#0}"), "{closure}");
        assert_eq!(
            label("{async_block#0}<fn() -> app::failing_task::{async_fn_env#0}, ()>"),
            "{closure}"
        );
    }

    #[test]
    fn tokens_are_quoted_unless_they_are_plain_words() {
        assert_eq!(escape_token("emails"), "emails");
        assert_eq!(escape_token("it's here"), r"'it'\''s here'");
    }
}

use std::fmt;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use tracing::level_filters::LevelFilter;
use tracing::{Event, Metadata, Subscriber};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_appender::rolling::{self, Rotation};
use tracing_log::{AsLog, AsTrace};
use tracing_subscriber::field::{RecordFields, VisitOutput};
use tracing_subscriber::filter::{FilterExt, filter_fn};
use tracing_subscriber::fmt::format::{DefaultVisitor, JsonVisitor, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

use super::Application;
use crate::config::logging::{Destination, LogChannel, LogFormat, Logging};
use crate::context::Context;

pub(crate) type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

/// Extra places for log events to go alongside the configured channels.
/// Each one is a `tracing` [`Layer`], such as Sentry's.
///
/// ```no_run
/// # fn sentry_layer() -> impl tracing_subscriber::Layer<tracing_subscriber::Registry> + Send + Sync { tracing_subscriber::layer::Identity::new() }
/// use tracing_subscriber::Layer;
/// use tracing_subscriber::filter::LevelFilter;
///
/// laravel::Application::configure().with_logging(|logging, _| {
///     logging.layer(sentry_layer().with_filter(LevelFilter::ERROR));
/// });
/// ```
///
/// Service providers add layers too, so a package can bring its own.
#[derive(Default)]
pub struct LogLayers {
    layers: Vec<BoxedLayer>,
    #[cfg(feature = "opentelemetry")]
    tracer_provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl LogLayers {
    /// Send log events to a layer too. Filter the layer itself to choose
    /// which events it gets, such as only errors.
    pub fn layer<L>(&mut self, layer: L) -> &mut Self
    where
        L: Layer<Registry> + Send + Sync + 'static,
    {
        self.layers.push(Box::new(layer));
        self
    }

    /// Export spans to this OpenTelemetry tracer provider, instead of the
    /// OTLP exporter that the `OTEL_*` variables configure. Dropping the
    /// logger's [guard](LogGuard) shuts the provider down, which exports
    /// the spans it holds.
    ///
    /// [`Application::run`](crate::Application::run) installs the logger
    /// before its Tokio runtime starts, and a batch exporter runs on its own
    /// thread. An exporter that needs a Tokio runtime, such as OTLP over gRPC
    /// with `tonic`, panics.
    ///
    /// ```no_run
    /// use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    ///
    /// let exporter = InMemorySpanExporter::default();
    /// let provider = SdkTracerProvider::builder().with_simple_exporter(exporter).build();
    ///
    /// laravel::Application::configure().with_logging(|logging, _| {
    ///     logging.tracer_provider(provider);
    /// });
    /// ```
    #[cfg(feature = "opentelemetry")]
    pub fn tracer_provider(&mut self, provider: opentelemetry_sdk::trace::SdkTracerProvider) -> &mut Self {
        self.tracer_provider = Some(provider);
        self
    }
}

impl fmt::Debug for LogLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogLayers")
            .field("layers", &self.layers.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
pub struct PendingLayers(Mutex<Option<LogLayers>>);

impl PendingLayers {
    pub(crate) const fn new(layers: LogLayers) -> Self {
        Self(Mutex::new(Some(layers)))
    }

    fn take(&self) -> LogLayers {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default()
    }
}

/// Keeps the logger writing. Background threads write the lines, and
/// dropping the guard flushes them. With the `opentelemetry` feature,
/// dropping the guard also exports the spans that are still waiting. Hold the
/// guard for as long as the application runs.
#[derive(Debug)]
#[must_use = "logs stop being written when the guard is dropped"]
pub struct LogGuard {
    #[cfg(feature = "opentelemetry")]
    tracer_provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
    #[expect(dead_code, reason = "they flush when dropped")]
    writers: Vec<WorkerGuard>,
}

// Export spans before the writers flush, so their lines include any export failure...
#[cfg(feature = "opentelemetry")]
impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(provider) = &self.tracer_provider {
            super::opentelemetry::shut_down(provider);
        }
    }
}

/// Why the logger couldn't be installed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoggingError {
    /// The `daily` channel's directory can't be written.
    #[error("log files can't be written in `{}`", path.display())]
    Files {
        /// The directory.
        path: PathBuf,
        /// Why the directory can't be written.
        source: rolling::InitError,
    },
    /// The process already has a `tracing` subscriber, such as one a test installed.
    #[error("a logger is already installed")]
    AlreadyInstalled,
    /// The OpenTelemetry exporter's configuration is invalid, such as an
    /// endpoint that isn't a URL.
    #[cfg(feature = "opentelemetry")]
    #[error("traces can't be exported to OpenTelemetry")]
    OpenTelemetry(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl Application {
    /// Install the application's logger. From then on, the logger writes
    /// every `tracing` event from the application and its packages to each
    /// configured channel, and sends the event to the layers added with
    /// [`with_logging`](super::ApplicationBuilder::with_logging).
    /// [`Application::run`] installs the logger for every command.
    ///
    /// With the `opentelemetry` feature, the logger also exports spans when the
    /// [`opentelemetry`](crate::config::Config::opentelemetry) section
    /// enables exporting or the application gave a
    /// [tracer provider](LogLayers::tracer_provider).
    ///
    /// # Errors
    ///
    /// Fails when the `daily` channel can't write its directory, when the
    /// OpenTelemetry exporter's configuration is invalid, or when the process
    /// already has a `tracing` subscriber.
    pub fn init_logging(&self) -> Result<LogGuard, LoggingError> {
        let config = &self.config().logging;
        let mut layers = Vec::with_capacity(config.channels.len());
        let mut writers = Vec::with_capacity(config.channels.len());

        for channel in &config.channels {
            let (writer, guard, ansi) = self.writer(channel, config)?;
            layers.push(channel_layer(
                channel,
                config,
                writer,
                ansi,
                self.config().app.env.is_local(),
            ));
            writers.push(guard);
        }

        let pending = self.log_layers.take();
        layers.extend(pending.layers);

        #[cfg(feature = "opentelemetry")]
        let tracer_provider = match pending.tracer_provider {
            Some(provider) => Some(provider),
            None => super::opentelemetry::exporter(self.config())?,
        };
        #[cfg(feature = "opentelemetry")]
        if let Some(provider) = &tracer_provider {
            layers.push(super::opentelemetry::layer(provider, self.config()));
        }
        #[cfg(feature = "nightwatch")]
        if self.shared.nightwatch.is_some() {
            layers.push(crate::nightwatch::log_layer(config));
        }

        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layers))
            .map_err(|_| LoggingError::AlreadyInstalled)?;
        // An application that installed its own `log` logger keeps receiving `log` records there.
        if log::set_logger(&LogBridge).is_ok() {
            log::set_max_level(LevelFilter::current().as_log());
        }

        Ok(LogGuard {
            #[cfg(feature = "opentelemetry")]
            tracer_provider,
            writers,
        })
    }

    fn writer(&self, channel: &LogChannel, config: &Logging) -> Result<(NonBlocking, WorkerGuard, bool), LoggingError> {
        Ok(match channel.destination {
            Destination::Stderr => {
                let (writer, guard) = tracing_appender::non_blocking(std::io::stderr());
                (writer, guard, use_ansi(std::io::stderr().is_terminal()))
            }
            Destination::Stdout => {
                let (writer, guard) = tracing_appender::non_blocking(std::io::stdout());
                (writer, guard, use_ansi(std::io::stdout().is_terminal()))
            }
            Destination::Daily => {
                let path = self.config().app.base_path.join(&config.path);
                let files = rolling::Builder::new()
                    .rotation(Rotation::DAILY)
                    .filename_prefix("laravel")
                    .filename_suffix("log")
                    .max_log_files(config.days)
                    .build(&path)
                    .map_err(|source| LoggingError::Files { path, source })?;

                let (writer, guard) = tracing_appender::non_blocking(files);
                (writer, guard, false)
            }
        })
    }
}

/// Sends records from crates that use `log`, such as sqlx, to the logger.
///
/// tracing-log's bridge answers `enabled` by asking the subscriber, and each channel's filter records its decision
/// for the next span or event. `log::log_enabled!` has no next event, so the next event whose callsite is always
/// enabled finds those decisions, and the channels that rejected the check skip it
/// (<https://github.com/tokio-rs/tracing/issues/2519>). sqlx makes that check after every query. This bridge checks
/// only the level, and lets each record's dispatch run the filters before the event that consumes their decisions.
struct LogBridge;

impl log::Log for LogBridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level().as_trace() <= LevelFilter::current()
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            // Always `Ok`: it dispatches rather than writes.
            let _ = tracing_log::format_trace(record);
        }
    }

    fn flush(&self) {}
}

fn use_ansi(is_terminal: bool) -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
        return false;
    }
    std::env::var_os("FORCE_COLOR").map_or(is_terminal, |value| value != "0")
}

fn channel_layer(channel: &LogChannel, config: &Logging, writer: NonBlocking, ansi: bool, local: bool) -> BoxedLayer {
    // Retain the request, command and task spans at every channel level so warning-only channels keep their fields...
    let filter = channel
        .level
        .as_ref()
        .unwrap_or(&config.level)
        .filter()
        .or(filter_fn(|metadata| {
            metadata.is_span()
                && matches!(
                    metadata.target(),
                    REQUEST_TARGET | TICK_TARGET | COMMAND_TARGET | SCHEDULE_TARGET
                )
        }))
        .and(filter_fn(|metadata| !is_operation_span(metadata)));
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);

    match channel.format.unwrap_or(config.format) {
        LogFormat::Text => {
            let layer = layer.with_ansi(ansi).event_format(WithContext {
                // Set ANSI on the format too because WithContext may write through a non-terminal buffer...
                format: tracing_subscriber::fmt::format().with_ansi(ansi),
                json: false,
                ansi,
                console: matches!(channel.destination, Destination::Stderr | Destination::Stdout),
                lean_requests: local && matches!(channel.destination, Destination::Stderr | Destination::Stdout),
            });
            // Use a field-format type per destination to avoid sharing cached span fields between channels...
            match channel.destination {
                Destination::Stderr => layer.fmt_fields(ChannelFields::<0>).with_filter(filter).boxed(),
                Destination::Stdout => layer.fmt_fields(ChannelFields::<1>).with_filter(filter).boxed(),
                Destination::Daily => layer.fmt_fields(ChannelFields::<2>).with_filter(filter).boxed(),
            }
        }
        LogFormat::Json => layer
            .fmt_fields(JsonChannelFields)
            .event_format(WithContext {
                format: tracing_subscriber::fmt::format()
                    .json()
                    .with_current_span(true)
                    .with_span_list(true),
                json: true,
                ansi: false,
                console: matches!(channel.destination, Destination::Stderr | Destination::Stdout),
                lean_requests: false,
            })
            .with_filter(filter)
            .boxed(),
    }
}

struct WithContext<F> {
    format: F,
    json: bool,
    ansi: bool,
    console: bool,
    lean_requests: bool,
}

impl<S, N, F> FormatEvent<S, N> for WithContext<F>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
    N: for<'writer> FormatFields<'writer> + 'static,
    F: FormatEvent<S, N>,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        if self.console && event.metadata().target() == "laravel::exceptions" {
            let mut rendered = ConsoleRendered(false);
            event.record(&mut rendered);
            if rendered.0 {
                return Ok(());
            }
        }

        let fields = event.metadata().fields();
        if self.lean_requests
            && event.metadata().target() == REQUEST_TARGET
            && matches!(*event.metadata().level(), tracing::Level::INFO | tracing::Level::DEBUG)
            && fields.field("status").is_some()
            && fields.field("duration_ms").is_some()
            && fields.field("message").is_some()
        {
            let mut message = RequestMessage(String::new());
            event.record(&mut message);
            return message.write(writer, self.ansi);
        }

        let values = Context::current().map(|context| context.values());
        let Some(values) = values.filter(|values| !values.logged.is_empty()) else {
            return self.format.format_event(ctx, writer, event);
        };

        let mut line = String::new();
        self.format.format_event(ctx, Writer::new(&mut line), event)?;
        let line = line.strip_suffix('\n').unwrap_or(&line);

        if self.json {
            let line = line.strip_suffix('}').unwrap_or(line);
            let values = serde_json::to_string(&values.logged).map_err(|_| fmt::Error)?;
            return writeln!(writer, r#"{line},"context":{values}}}"#);
        }

        writer.write_str(line)?;
        for (key, value) in &values.logged {
            let key = if key.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
                key.clone()
            } else {
                serde_json::to_string(key).map_err(|_| fmt::Error)?
            };
            if self.ansi {
                write!(writer, " \x1b[3m{key}\x1b[0m\x1b[2m=\x1b[0m{value}")?;
            } else {
                write!(writer, " {key}={value}")?;
            }
        }
        writeln!(writer)
    }
}

struct ConsoleRendered(bool);

impl tracing::field::Visit for ConsoleRendered {
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        if field.name() == "console_rendered" {
            self.0 = value;
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn fmt::Debug) {}
}

struct RequestMessage(String);

impl RequestMessage {
    fn write(&self, mut writer: Writer<'_>, ansi: bool) -> fmt::Result {
        let mut parts = self.0.rsplitn(3, ' ');
        let (Some(duration), Some(status), Some(request)) = (parts.next(), parts.next(), parts.next()) else {
            return writeln!(writer, "{}", self.0);
        };
        let Some((method, path)) = request.split_once(' ') else {
            return writeln!(writer, "{}", self.0);
        };
        use crate::console::color::Colors;
        use crate::console::theme::Tone;

        let tone = match status.as_bytes() {
            [b'2', _, _] => Some(Tone::Success),
            [b'3', _, _] => Some(Tone::Info),
            [b'4', _, _] => Some(Tone::Warning),
            [b'5', _, _] => Some(Tone::Error),
            _ => None,
        };
        let colors = Colors::detect(&console::Term::stderr(), ansi);
        let status = tone.map_or_else(|| status.to_owned(), |tone| tone.paint(status, colors));
        let method = Tone::Accent.paint(format!("{method:<7}"), colors);
        let duration = Tone::Muted.paint(duration, colors);
        writeln!(writer, "{method} {path}  {status}  {duration}")
    }
}

impl tracing::field::Visit for RequestMessage {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.0 = value.to_owned();
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

/// How a text channel formats fields: as `fmt`'s default does, without the
/// [OpenTelemetry fields](is_telemetry_field), and as a type of its own.
/// Layers whose field formats have the same type share each span's
/// formatted fields. Each of those layers appends a field recorded later,
/// such as the request's route, to the shared fields, so the field would
/// appear once for every channel. Each destination has its own type, and
/// `try_create` checks that each destination has at most one channel.
/// Channels that share a destination, such as named files, would need
/// another approach.
struct ChannelFields<const CHANNEL: usize>;

impl<'writer, const CHANNEL: usize> FormatFields<'writer> for ChannelFields<CHANNEL> {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut visitor = DefaultVisitor::new(writer, true);
        fields.record(&mut WithoutTelemetry(&mut visitor));
        visitor.finish()
    }

    fn add_fields(
        &self,
        current: &'writer mut FormattedFields<Self>,
        fields: &tracing::span::Record<'_>,
    ) -> fmt::Result {
        let is_empty = current.fields.is_empty();
        let mut visitor = DefaultVisitor::new(current.as_writer(), is_empty);
        fields.record(&mut WithoutTelemetry(&mut visitor));
        visitor.finish()
    }
}

struct JsonChannelFields;

impl<'writer> FormatFields<'writer> for JsonChannelFields {
    fn format_fields<R: RecordFields>(&self, mut writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut object = String::new();
        let mut visitor = JsonVisitor::new(&mut object);
        fields.record(&mut WithoutTelemetry(&mut visitor));
        visitor.finish()?;

        writer.write_str(&object)
    }

    fn add_fields(
        &self,
        current: &'writer mut FormattedFields<Self>,
        fields: &tracing::span::Record<'_>,
    ) -> fmt::Result {
        let mut added = String::new();
        self.format_fields(Writer::new(&mut added), fields)?;
        if current.fields.is_empty() {
            current.fields = added;
            return Ok(());
        }

        let parse = |object: &str| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(object);
        let mut object = parse(&current.fields).map_err(|_| fmt::Error)?;
        object.extend(parse(&added).map_err(|_| fmt::Error)?);
        current.fields = serde_json::to_string(&object).map_err(|_| fmt::Error)?;

        Ok(())
    }
}

struct WithoutTelemetry<'a, V>(&'a mut V);

impl<V: tracing::field::Visit> tracing::field::Visit for WithoutTelemetry<'_, V> {
    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        if !is_telemetry_field(field.name()) {
            self.0.record_f64(field, value);
        }
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        if !is_telemetry_field(field.name()) {
            self.0.record_i64(field, value);
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if !is_telemetry_field(field.name()) {
            self.0.record_u64(field, value);
        }
    }

    fn record_i128(&mut self, field: &tracing::field::Field, value: i128) {
        if !is_telemetry_field(field.name()) {
            self.0.record_i128(field, value);
        }
    }

    fn record_u128(&mut self, field: &tracing::field::Field, value: u128) {
        if !is_telemetry_field(field.name()) {
            self.0.record_u128(field, value);
        }
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        if !is_telemetry_field(field.name()) {
            self.0.record_bool(field, value);
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if !is_telemetry_field(field.name()) {
            self.0.record_str(field, value);
        }
    }

    fn record_bytes(&mut self, field: &tracing::field::Field, value: &[u8]) {
        if !is_telemetry_field(field.name()) {
            self.0.record_bytes(field, value);
        }
    }

    fn record_error(&mut self, field: &tracing::field::Field, value: &(dyn std::error::Error + 'static)) {
        if !is_telemetry_field(field.name()) {
            self.0.record_error(field, value);
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        if !is_telemetry_field(field.name()) {
            self.0.record_debug(field, value);
        }
    }
}

fn is_telemetry_field(name: &str) -> bool {
    matches!(
        name,
        "otel.name"
            | "otel.kind"
            | "otel.status_code"
            | "http.request.method"
            | "http.route"
            | "http.response.status_code"
            | "url.path"
            | "url.scheme"
            | "url.full"
            | "server.address"
            | "server.port"
            | "process.exit.code"
            | "messaging.system"
            | "messaging.operation.type"
            | "messaging.destination.name"
            | "messaging.message.id"
    )
}

fn is_operation_span(metadata: &Metadata<'_>) -> bool {
    metadata.is_span()
        && matches!(
            metadata.target(),
            DB_TARGET | CACHE_TARGET | REDIS_TARGET | MAIL_TARGET | SMS_TARGET | UNTRACED_TARGET
        )
}

pub(crate) fn untraced() -> tracing::Span {
    let span = tracing::debug_span!(target: UNTRACED_TARGET, "untraced");
    #[cfg(feature = "opentelemetry")]
    super::opentelemetry::suppress(&span);

    span
}

pub(crate) fn duration_ms(elapsed: std::time::Duration) -> f64 {
    (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0
}

pub(crate) const REQUEST_TARGET: &str = "laravel::request";

pub(crate) const TICK_TARGET: &str = "laravel::tick";

pub(crate) const COMMAND_TARGET: &str = "laravel::console";

pub(crate) const SCHEDULE_TARGET: &str = "laravel::schedule";

pub(crate) const DB_TARGET: &str = "laravel::db";

pub(crate) const CACHE_TARGET: &str = "laravel::cache";

pub(crate) const REDIS_TARGET: &str = "laravel::redis";

pub(crate) const MAIL_TARGET: &str = "laravel::mail";

pub(crate) const SMS_TARGET: &str = "laravel::sms";

const UNTRACED_TARGET: &str = "laravel::untraced";

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;

    use serde_json::Value;

    use super::*;

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn channels_tag_events_in_spans_of_their_own_with_the_request_or_tick_whatever_their_level() {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let channel = LogChannel::stderr().level("warn").format(LogFormat::Json);
        let layer = channel_layer(&channel, &Logging::default(), writer, false, false);

        tracing::subscriber::with_default(Registry::default().with(layer), || {
            {
                let _request = tracing::info_span!(target: "laravel::request", "request", id = "abc").entered();
                let _charge = tracing::info_span!("charge", cents = 500).entered();

                tracing::info!("charging");
                tracing::warn!("the card was declined");
            }
            let _tick = tracing::info_span!(target: TICK_TARGET, "tick", tick = "flush-view-counts").entered();
            tracing::warn!("the flush failed");
        });
        drop(guard);

        let bytes = lines.0.lock().unwrap();
        let lines: Vec<Value> = String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();

        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["fields"]["message"], "the card was declined");
        assert_eq!(lines[0]["spans"][0]["id"], "abc");
        assert_eq!(lines[1]["fields"]["message"], "the flush failed");
        assert_eq!(lines[1]["spans"][0]["tick"], "flush-view-counts");
    }

    #[test]
    fn fields_recorded_later_are_written_once_by_every_text_channel() {
        let (first, second) = (Lines::default(), Lines::default());
        let (first_writer, first_guard) = tracing_appender::non_blocking(first.clone());
        let (second_writer, second_guard) = tracing_appender::non_blocking(second.clone());
        let config = Logging::default();
        let layers = vec![
            channel_layer(&LogChannel::stderr(), &config, first_writer, false, false),
            channel_layer(&LogChannel::daily(), &config, second_writer, false, false),
        ];

        tracing::subscriber::with_default(Registry::default().with(layers), || {
            let request = tracing::info_span!(target: "laravel::request", "request", route = tracing::field::Empty);
            let _request = request.enter();
            request.record("route", "/users");
            tracing::info!("found");
        });
        drop((first_guard, second_guard));

        for lines in [first, second] {
            let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
            assert_eq!(output.matches("route=").count(), 1, "{output}");
        }
    }

    #[test]
    fn channels_leave_out_opentelemetry_fields_and_operation_spans() {
        let write = |format| {
            let lines = Lines::default();
            let (writer, guard) = tracing_appender::non_blocking(lines.clone());
            let layer = channel_layer(
                &LogChannel::stderr().format(format),
                &Logging::default(),
                writer,
                false,
                false,
            );

            tracing::subscriber::with_default(Registry::default().with(layer), || {
                let request = tracing::info_span!(
                    target: REQUEST_TARGET,
                    "request",
                    method = "GET",
                    route = tracing::field::Empty,
                    otel.name = "GET",
                    http.request.method = "GET",
                    http.route = tracing::field::Empty,
                );
                let _request = request.enter();
                request.record("http.route", "/users");
                request.record("route", "/users");
                let _query = tracing::info_span!(target: DB_TARGET, "db_query", db.query.text = "select 1").entered();
                tracing::info!("found");
            });
            drop(guard);

            String::from_utf8(lines.0.lock().unwrap().clone()).unwrap()
        };

        let text = write(LogFormat::Text);
        assert!(text.contains(r#" request{method="GET" route="/users"}: "#), "{text}");
        assert!(!text.contains("db_query") && !text.contains("select 1"), "{text}");

        let json: Value = serde_json::from_str(&write(LogFormat::Json)).unwrap();
        assert_eq!(
            json["spans"],
            serde_json::json!([{ "name": "request", "method": "GET", "route": "/users" }])
        );
    }

    fn lines_in_context(format: LogFormat, ansi: bool) -> String {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let channel = LogChannel::stderr().format(format);
        let layer = channel_layer(&channel, &Logging::default(), writer, ansi, false);
        let context = Context::new(crate::context::App::empty(), None);

        tracing::subscriber::with_default(Registry::default().with(layer), || {
            tracing::info!("before");
            context.sync_scope(|| {
                tracing::info!("no values yet");
                crate::context::add("user_id", 42);
                crate::context::add("tenant", "acme\nINFO forged");
                crate::context::add("odd key", true);
                crate::context::add_hidden("token", "secret");
                tracing::info!(cents = 500, "charged");
            });
        });
        drop(guard);

        String::from_utf8(lines.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn text_lines_carry_the_contexts_values_after_their_fields() {
        let output = lines_in_context(LogFormat::Text, false);
        let lines: Vec<&str> = output.lines().collect();

        assert_eq!(lines.len(), 3, "{output}");
        assert!(lines[0].ends_with("before"), "{output}");
        assert!(lines[1].ends_with("no values yet"), "{output}");
        assert!(
            lines[2].ends_with(r#"charged cents=500 user_id=42 tenant="acme\nINFO forged" "odd key"=true"#),
            "{output}"
        );
        assert!(!output.contains("secret"), "hidden values aren't logged");
    }

    #[test]
    fn text_lines_style_the_contexts_values_as_fields_in_a_terminal() {
        let output = lines_in_context(LogFormat::Text, true);

        assert!(output.contains("\x1b[3muser_id\x1b[0m\x1b[2m=\x1b[0m42"), "{output:?}");
    }

    #[test]
    fn json_lines_carry_the_contexts_values_as_context() {
        let output = lines_in_context(LogFormat::Json, false);
        let lines: Vec<Value> = output.lines().map(|line| serde_json::from_str(line).unwrap()).collect();

        assert_eq!(lines.len(), 3, "{output}");
        assert!(lines[1].get("context").is_none(), "{output}");
        assert_eq!(lines[2]["fields"]["message"], "charged");
        assert_eq!(
            lines[2]["context"],
            serde_json::json!({ "user_id": 42, "tenant": "acme\nINFO forged", "odd key": true })
        );
    }
}

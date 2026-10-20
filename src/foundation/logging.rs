//! Installing the application's logger, from its `logging` configuration
//! and the layers it was given.

use std::fmt;
use std::io::IsTerminal;
use std::sync::{Mutex, PoisonError};

use tracing::{Event, Subscriber};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_appender::rolling::{self, Rotation};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::filter::{FilterExt, filter_fn};
use tracing_subscriber::fmt::format::{DefaultFields, JsonFields, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, Registry};

use super::Application;
use crate::config::logging::{Destination, LogChannel, LogFormat, Logging};
use crate::context::Context;

/// A `tracing` layer, boxed so layers of different types can be kept together.
type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

/// More places for log events to go, alongside the configured channels:
/// any `tracing` [`Layer`], such as Sentry's.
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
pub struct LogLayers(Vec<BoxedLayer>);

impl LogLayers {
    /// Send log events to a layer too. Filter the layer itself to choose
    /// which events it gets, such as only errors.
    pub fn layer<L>(&mut self, layer: L) -> &mut Self
    where
        L: Layer<Registry> + Send + Sync + 'static,
    {
        self.0.push(Box::new(layer));
        self
    }
}

impl fmt::Debug for LogLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("LogLayers").field(&self.0.len()).finish()
    }
}

/// The layers waiting to be installed: taken by the first install.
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

/// Keeps the logger writing: lines are written on background threads, and
/// dropping the guard flushes them. Hold it for as long as the application
/// runs.
#[derive(Debug)]
#[must_use = "logs stop being written when the guard is dropped"]
pub struct LogGuard(#[expect(dead_code, reason = "they flush when dropped")] Vec<WorkerGuard>);

/// Why the logger couldn't be installed.
#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    /// The `daily` channel's directory can't be written.
    #[error("Log files can't be written in `{path}`: {source}")]
    Files {
        /// The directory.
        path: String,
        /// Why.
        source: rolling::InitError,
    },
    /// The process already has a logger, such as one a test installed.
    #[error("A logger is already installed")]
    AlreadyInstalled,
}

impl Application {
    /// Install the application's logger: every `tracing` event from then
    /// on, the application's and its packages', is written to each of the
    /// configured channels, and sent to the layers added with
    /// [`with_logging`](super::ApplicationBuilder::with_logging).
    /// [`Application::run`] does this for every command.
    ///
    /// # Errors
    ///
    /// Fails when the `daily` channel can't write its directory, or the
    /// process already has a logger.
    pub fn init_logging(&self) -> Result<LogGuard, LoggingError> {
        let config = &self.config().logging;
        let mut layers = Vec::with_capacity(config.channels.len());
        let mut guards = Vec::with_capacity(config.channels.len());

        for channel in &config.channels {
            let (writer, guard, ansi) = self.writer(channel, config)?;
            layers.push(channel_layer(channel, config, writer, ansi));
            guards.push(guard);
        }
        layers.extend(self.log_layers.take().0);

        tracing_subscriber::registry()
            .with(layers)
            .try_init()
            .map_err(|_| LoggingError::AlreadyInstalled)?;

        Ok(LogGuard(guards))
    }

    /// The channel's writer, on a background thread so logging never slows
    /// a request, and whether its output should show colors.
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
                    .map_err(|source| LoggingError::Files {
                        path: path.display().to_string(),
                        source,
                    })?;

                let (writer, guard) = tracing_appender::non_blocking(files);
                (writer, guard, false)
            }
        })
    }
}

fn use_ansi(is_terminal: bool) -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
        return false;
    }
    std::env::var_os("FORCE_COLOR").map_or(is_terminal, |value| value != "0")
}

/// A channel's layer: its format, writing to its writer, filtered to its level.
fn channel_layer(channel: &LogChannel, config: &Logging, writer: NonBlocking, ansi: bool) -> BoxedLayer {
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
        }));
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);

    match channel.format.unwrap_or(config.format) {
        LogFormat::Text => {
            let layer = layer.with_ansi(ansi).event_format(WithContext {
                // Set ANSI on the format too because WithContext may write through a non-terminal buffer...
                format: tracing_subscriber::fmt::format().with_ansi(ansi),
                json: false,
                ansi,
                console: matches!(channel.destination, Destination::Stderr | Destination::Stdout),
            });
            // Use a field-format type per destination to avoid sharing cached span fields between channels...
            match channel.destination {
                Destination::Stderr => layer.fmt_fields(ChannelFields::<0>).with_filter(filter).boxed(),
                Destination::Stdout => layer.fmt_fields(ChannelFields::<1>).with_filter(filter).boxed(),
                Destination::Daily => layer.fmt_fields(ChannelFields::<2>).with_filter(filter).boxed(),
            }
        }
        LogFormat::Json => layer
            .fmt_fields(JsonFields::new())
            .event_format(WithContext {
                format: tracing_subscriber::fmt::format()
                    .json()
                    .with_current_span(true)
                    .with_span_list(true),
                json: true,
                ansi: false,
                console: matches!(channel.destination, Destination::Stderr | Destination::Stdout),
            })
            .with_filter(filter)
            .boxed(),
    }
}

/// A channel's line format, plus the values added to the context the line
/// is written in: after the event's fields in text, and as `context` in
/// JSON.
struct WithContext<F> {
    format: F,
    json: bool,
    ansi: bool,
    console: bool,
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

/// How a text channel formats its spans' fields: as `fmt`'s default does,
/// but as a type of its own. Layers whose field formats are the same type
/// share each span's formatted fields, and each adds a field recorded
/// later, such as the request's route, to them again, so it'd be written
/// once for every channel. There's a type per destination, and each
/// destination may have one channel, which `try_create` checks; channels
/// that share a destination, such as named files, would need another way.
struct ChannelFields<const CHANNEL: usize>;

impl<'writer, const CHANNEL: usize> FormatFields<'writer> for ChannelFields<CHANNEL> {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        DefaultFields::new().format_fields(writer, fields)
    }
}

/// A duration in milliseconds, to the microsecond, for a log line's `duration_ms` field.
pub(crate) fn duration_ms(elapsed: std::time::Duration) -> f64 {
    (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0
}

/// The target of the request's span.
const REQUEST_TARGET: &str = "laravel::request";

/// The target of a tick's span.
pub(crate) const TICK_TARGET: &str = "laravel::tick";

/// The target of a console command's span, and the line written as it finishes.
pub(crate) const COMMAND_TARGET: &str = "laravel::console";

/// The target of a scheduled task's span.
pub(crate) const SCHEDULE_TARGET: &str = "laravel::schedule";

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;

    use serde_json::Value;

    use super::*;

    /// Log lines, written to memory.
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
        let layer = channel_layer(&channel, &Logging::default(), writer, false);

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
            channel_layer(&LogChannel::stderr(), &config, first_writer, false),
            channel_layer(&LogChannel::daily(), &config, second_writer, false),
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

    /// The lines a channel writes, in a context with values.
    fn lines_in_context(format: LogFormat, ansi: bool) -> String {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let channel = LogChannel::stderr().format(format);
        let layer = channel_layer(&channel, &Logging::default(), writer, ansi);
        let context = Context::new(crate::context::Shared::empty(), None);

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

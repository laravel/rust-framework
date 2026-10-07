//! Installing the application's logger, from its `logging` configuration
//! and the layers it was given.

mod cloud;
pub(super) mod panic;
mod pretty;
mod socket;

use std::fmt;
use std::io::IsTerminal;
use std::sync::{Arc, Mutex, PoisonError};

use tracing::{Event, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{self, Rotation};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::filter::{FilterExt, filter_fn};
use tracing_subscriber::fmt::format::{DefaultFields, JsonFields, Writer};
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, Registry};

use self::socket::CloudWriter;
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
pub(crate) struct PendingLayers(Mutex<Option<LogLayers>>);

impl PendingLayers {
    pub(crate) fn new(layers: LogLayers) -> Self {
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
            let (writer, guard, terminal) = self.writer(channel, config)?;
            let ansi = pretty::colors(terminal, std::env::var_os("NO_COLOR").as_deref());
            layers.push(channel_layer(channel, config, writer, ansi));
            guards.extend(guard);
        }
        layers.extend(self.log_layers.take().0);

        tracing_subscriber::registry()
            .with(layers)
            .try_init()
            .map_err(|_| LoggingError::AlreadyInstalled)?;
        panic::enable();

        Ok(LogGuard(guards))
    }

    /// The channel's writer, on a background thread so logging never slows
    /// a request, and whether it's a terminal that shows colors. The `cloud`
    /// channel writes on the logging thread, as its lines must stay whole.
    fn writer(
        &self,
        channel: &LogChannel,
        config: &Logging,
    ) -> Result<(BoxMakeWriter, Option<WorkerGuard>, bool), LoggingError> {
        Ok(match channel.destination {
            Destination::Cloud => (
                BoxMakeWriter::new(Arc::new(CloudWriter::new(&config.cloud_socket))),
                None,
                false,
            ),
            Destination::Stderr => {
                let (writer, guard) = tracing_appender::non_blocking(std::io::stderr());
                (BoxMakeWriter::new(writer), Some(guard), std::io::stderr().is_terminal())
            }
            Destination::Stdout => {
                let (writer, guard) = tracing_appender::non_blocking(std::io::stdout());
                (BoxMakeWriter::new(writer), Some(guard), std::io::stdout().is_terminal())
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
                (BoxMakeWriter::new(writer), Some(guard), false)
            }
        })
    }
}

/// A channel's layer: its format, writing to its writer, filtered to its level.
fn channel_layer<W>(channel: &LogChannel, config: &Logging, writer: W, ansi: bool) -> BoxedLayer
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    // The request's span is kept whatever the channel's level, so a channel
    // that only takes warnings still tags them with the request's fields.
    let filter = channel
        .level
        .as_ref()
        .unwrap_or(&config.level)
        .filter()
        .or(filter_fn(|metadata| {
            metadata.is_span() && metadata.target() == REQUEST_TARGET
        }));
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);

    match channel.format.unwrap_or(config.format) {
        // Its own field format per destination, for the reason of `ChannelFields`.
        LogFormat::Pretty => {
            let format = pretty::Pretty { ansi };
            match channel.destination {
                Destination::Stderr => layer
                    .fmt_fields(pretty::PrettyFields::<0>)
                    .event_format(format)
                    .with_filter(filter)
                    .boxed(),
                Destination::Stdout => layer
                    .fmt_fields(pretty::PrettyFields::<1>)
                    .event_format(format)
                    .with_filter(filter)
                    .boxed(),
                Destination::Daily => layer
                    .fmt_fields(pretty::PrettyFields::<2>)
                    .event_format(format)
                    .with_filter(filter)
                    .boxed(),
                Destination::Cloud => layer
                    .fmt_fields(pretty::PrettyFields::<3>)
                    .event_format(format)
                    .with_filter(filter)
                    .boxed(),
            }
        }
        LogFormat::Text => {
            let layer = layer.with_ansi(ansi).event_format(WithContext {
                // Set on the format too, as `WithContext` may write it to
                // a buffer, which knows nothing of the terminal.
                format: tracing_subscriber::fmt::format().with_ansi(ansi),
                json: false,
                ansi,
            });
            // A type for each destination, as each has at most one channel:
            // see `ChannelFields`.
            match channel.destination {
                Destination::Stderr => layer.fmt_fields(ChannelFields::<0>).with_filter(filter).boxed(),
                Destination::Stdout => layer.fmt_fields(ChannelFields::<1>).with_filter(filter).boxed(),
                Destination::Daily => layer.fmt_fields(ChannelFields::<2>).with_filter(filter).boxed(),
                Destination::Cloud => layer.fmt_fields(ChannelFields::<3>).with_filter(filter).boxed(),
            }
        }
        // Each line carries every span it's in, so an event in a span of
        // the application's own still has the request's fields (its ID,
        // method, path and route), in the first.
        LogFormat::Cloud => cloud::SpanFields
            .and_then(
                layer
                    .fmt_fields(cloud::NoFields)
                    .event_format(cloud::CloudFormat::from_env()),
            )
            .with_filter(filter.or(filter_fn(|metadata| metadata.is_span())))
            .boxed(),
        LogFormat::Json => layer
            .fmt_fields(JsonFields::new())
            .event_format(WithContext {
                format: tracing_subscriber::fmt::format()
                    .json()
                    .with_current_span(true)
                    .with_span_list(true),
                json: true,
                ansi: false,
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
}

impl<S, N, F> FormatEvent<S, N> for WithContext<F>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
    N: for<'writer> FormatFields<'writer> + 'static,
    F: FormatEvent<S, N>,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        // `tracing` formats an event on the thread that logs it, so this is
        // the context of the code that logged it.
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
            // As `tracing` writes fields: the name in italics, `=` dimmed.
            // Values are JSON, so a string's quoted, and can't break the line.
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

/// The target of the request's span.
const REQUEST_TARGET: &str = "laravel::request";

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
    fn channels_tag_events_in_spans_of_their_own_with_the_request_whatever_their_level() {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let channel = LogChannel::stderr().level("warn").format(LogFormat::Json);
        let layer = channel_layer(&channel, &Logging::default(), writer, false);

        tracing::subscriber::with_default(Registry::default().with(layer), || {
            let request = tracing::info_span!(target: "laravel::request", "request", id = "abc");
            let _request = request.enter();
            let charge = tracing::info_span!("charge", cents = 500);
            let _charge = charge.enter();

            tracing::info!("charging");
            tracing::warn!("the card was declined");
        });
        drop(guard);

        let bytes = lines.0.lock().unwrap();
        let lines: Vec<Value> = String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();

        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["fields"]["message"], "the card was declined");
        assert_eq!(lines[0]["spans"][0]["id"], "abc");
    }

    #[test]
    fn fields_recorded_later_are_written_once_by_every_text_channel() {
        let (first, second) = (Lines::default(), Lines::default());
        let (first_writer, first_guard) = tracing_appender::non_blocking(first.clone());
        let (second_writer, second_guard) = tracing_appender::non_blocking(second.clone());
        let config = Logging::default();
        let layers = vec![
            channel_layer(
                &LogChannel::stderr().format(LogFormat::Text),
                &config,
                first_writer,
                false,
            ),
            channel_layer(
                &LogChannel::daily().format(LogFormat::Text),
                &config,
                second_writer,
                false,
            ),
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

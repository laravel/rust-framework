//! The `pretty` format: one readable line per event, for a terminal.
//!
//! ```text
//! 14:03:07 INFO    looking up the user  user_id=42  [7f3a9c21 GET /users/1 route=/users/{user}]
//! 14:03:08 ERROR   error reported
//!     std::io::error::Error: No such file or directory (os error 2)
//!       at src/http/handlers/reports.rs:42:31
//!     Caused by: the disk is full
//! ```
//!
//! The time is local, or UTC where the system's time zone is unknown.

use std::ffi::OsStr;
use std::fmt::{self, Write as _};

use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::span::Record;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields};
use tracing_subscriber::registry::LookupSpan;

use super::REQUEST_TARGET;
use crate::context::Context;

/// Whether a destination shows colors: it's a terminal, and the user hasn't
/// asked for none with `NO_COLOR`, which counts when it's set to something.
pub(super) fn colors(terminal: bool, no_color: Option<&OsStr>) -> bool {
    terminal && no_color.is_none_or(OsStr::is_empty)
}

/// The format of a channel with the `pretty` format.
pub(super) struct Pretty {
    pub(super) ansi: bool,
}

/// What separates the fields of a span: a control character, which a value
/// never contains, as values are escaped.
const SEPARATOR: char = '\u{1f}';

/// How a pretty channel keeps its spans' fields (`key=value`, escaped, and
/// separated by [`SEPARATOR`]), as a type of its own, for the reason
/// [`ChannelFields`](super::ChannelFields) is: every channel that shared
/// the type would add a field recorded later to them again.
pub(super) struct PrettyFields<const CHANNEL: usize>;

impl<'writer, const CHANNEL: usize> FormatFields<'writer> for PrettyFields<CHANNEL> {
    fn format_fields<R: RecordFields>(&self, mut writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut visitor = Fields::default();
        fields.record(&mut visitor);

        for (index, (key, value)) in visitor.0.iter().enumerate() {
            if index > 0 {
                writer.write_char(SEPARATOR)?;
            }
            write!(writer, "{key}={value}")?;
        }
        Ok(())
    }

    fn add_fields(&self, current: &'writer mut FormattedFields<Self>, fields: &Record<'_>) -> fmt::Result {
        if !current.fields.is_empty() {
            current.fields.push(SEPARATOR);
        }
        self.format_fields(current.as_writer(), fields)
    }
}

/// Recorded fields as text: strings as they are, and everything else as
/// JSON writes it, or as its `Debug` does when that isn't JSON.
#[derive(Default)]
struct Fields(Vec<(&'static str, String)>);

impl Fields {
    fn take(&mut self, name: &str) -> Option<String> {
        let index = self.0.iter().position(|(key, _)| *key == name)?;
        Some(self.0.remove(index).1)
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(key, _)| *key == name)
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name(), escape(value)));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0.push((field.name(), escape(&value.to_string())));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.push((field.name(), escape(&format!("{value:?}"))));
    }
}

/// Control characters but newlines print escaped, such as `\x1b`, so a
/// logged value can't drive the terminal.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() && character != '\n' {
            let _ = write!(escaped, "\\x{:02x}", u32::from(character));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

/// A newline in a value is followed by spaces, so it can't pass for a line of its own.
fn indent(text: &str) -> String {
    text.replace('\n', "\n    ")
}

/// The SGR code of a level's name.
fn sgr(level: &str) -> &'static str {
    match level {
        "DEBUG" | "TRACE" => "2",
        "INFO" => "34",
        "NOTICE" => "36",
        "WARNING" => "33",
        "ERROR" => "31",
        "CRITICAL" | "ALERT" => "1;31",
        "EMERGENCY" => "1;37;41",
        _ => "0",
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::TRACE => "TRACE",
        Level::DEBUG => "DEBUG",
        Level::INFO => "INFO",
        Level::WARN => "WARNING",
        Level::ERROR => "ERROR",
    }
}

/// A failure: what the error handler logs for one.
#[derive(Debug, Default, PartialEq, Eq)]
struct Exception {
    kind: String,
    message: String,
    location: Option<String>,
    causes: Vec<String>,
}

/// An event, ready to be written.
#[derive(Debug, Default, PartialEq, Eq)]
struct Line {
    level: &'static str,
    message: String,
    fields: Vec<(String, String)>,
    /// The request's ID, method, path and route.
    request: Option<String>,
    exception: Option<Exception>,
    /// Text for lines of their own, such as a stack.
    blocks: Vec<String>,
}

impl Line {
    fn render(&self, time: &str, ansi: bool) -> String {
        let paint = |text: &str, code: &str| {
            if ansi {
                format!("\x1b[{code}m{text}\x1b[0m")
            } else {
                text.to_owned()
            }
        };

        let level = paint(&format!("{:<7}", self.level), sgr(self.level));
        let mut line = format!("{} {level} {}", paint(time, "2"), indent(&self.message));

        if !self.fields.is_empty() {
            line.push(' ');
            for (key, value) in &self.fields {
                let _ = write!(line, " {}={}", paint(key, "2"), indent(value));
            }
        }
        if let Some(request) = &self.request {
            let _ = write!(line, "  {}", paint(&indent(&format!("[{request}]")), "2"));
        }

        if let Some(exception) = &self.exception {
            let _ = write!(
                line,
                "\n    {}: {}",
                paint(&exception.kind, "31"),
                indent(&exception.message)
            );
            if let Some(location) = &exception.location {
                let _ = write!(line, "\n      at {}", indent(location));
            }
            for cause in &exception.causes {
                let _ = write!(line, "\n    Caused by: {}", indent(cause));
            }
        }
        for block in &self.blocks {
            let _ = write!(line, "\n    {}", indent(block));
        }
        line
    }
}

/// The causes of an error as `tracing` records them, with `?`: the `Debug`
/// of a list of strings. Text that isn't one is a cause of its own.
fn causes(debug: &str) -> Vec<String> {
    parse_causes(debug).unwrap_or_else(|| vec![debug.to_owned()])
}

fn parse_causes(debug: &str) -> Option<Vec<String>> {
    let mut chars = debug.strip_prefix('[')?.strip_suffix(']')?.chars();
    let mut causes = Vec::new();

    loop {
        match chars.next() {
            None => return Some(causes),
            Some(',' | ' ') => continue,
            Some('"') => {}
            Some(_) => return None,
        }

        let mut cause = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => cause.push(match chars.next()? {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    'u' => {
                        let hex: String = chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                        char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
                    }
                    escaped => escaped,
                }),
                character => cause.push(character),
            }
        }
        causes.push(cause);
    }
}

/// The request span's fields, as the line's `[7f3a9c21 GET /users/1 route=/users/{user}]`:
/// its ID in short form.
fn request_tag(fields: &[(String, String)]) -> Option<String> {
    let get = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let mut parts: Vec<String> = Vec::new();

    parts.extend(get("id").map(|id| id.chars().take(8).collect()));
    parts.extend(get("method").map(str::to_owned));
    parts.extend(get("path").map(str::to_owned));
    parts.extend(get("route").map(|route| format!("route={route}")));

    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The key and value of each field a span's recorded.
fn span_fields(stored: &str) -> impl Iterator<Item = (String, String)> {
    stored
        .split(SEPARATOR)
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
}

impl<S, const CHANNEL: usize> FormatEvent<S, PrettyFields<CHANNEL>> for Pretty
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, PrettyFields<CHANNEL>>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut recorded = Fields::default();
        event.record(&mut recorded);

        let mut line = Line {
            level: level_name(*event.metadata().level()),
            message: recorded.take("message").unwrap_or_default(),
            ..Line::default()
        };

        // What the error handler logs for a failure.
        if recorded.has("error") && recorded.has("type") {
            line.exception = Some(Exception {
                message: recorded.take("error").unwrap_or_default(),
                kind: recorded.take("type").unwrap_or_default(),
                location: recorded.take("location"),
                causes: recorded.take("causes").map(|debug| causes(&debug)).unwrap_or_default(),
            });
        }
        line.blocks.extend(
            ["exception", "stack"]
                .into_iter()
                .filter_map(|name| recorded.take(name)),
        );
        line.fields = recorded
            .0
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();

        // The fields of the spans the event is in, the outermost first.
        // The request's are a tag, and the others' come after the event's
        // own, which they don't override.
        let mut spans: Vec<(String, String)> = Vec::new();
        let scope = ctx.event_scope().into_iter().flat_map(|scope| scope.from_root());
        for span in scope {
            let extensions = span.extensions();
            let stored = extensions.get::<FormattedFields<PrettyFields<CHANNEL>>>();
            let fields = stored.into_iter().flat_map(|stored| span_fields(&stored.fields));

            if span.metadata().target() == REQUEST_TARGET {
                line.request = request_tag(&fields.collect::<Vec<_>>());
                continue;
            }
            for (key, value) in fields {
                match spans.iter_mut().find(|(existing, _)| *existing == key) {
                    Some(existing) => existing.1 = value,
                    None => spans.push((key, value)),
                }
            }
        }
        for (key, value) in spans {
            if !line.fields.iter().any(|(existing, _)| *existing == key) {
                line.fields.push((key, value));
            }
        }

        // `tracing` formats an event on the thread that logs it, so this is
        // the context of the code that logged it.
        if let Some(context) = Context::current() {
            for (key, value) in &context.values().logged {
                let value = match value {
                    Value::String(text) => escape(text),
                    other => escape(&other.to_string()),
                };
                line.fields.push((escape(key), value));
            }
        }

        // Where the system has no time zone, `jiff` has UTC.
        let now = jiff::Zoned::now();
        let time = format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second());

        writeln!(writer, "{}", line.render(&time, self.ansi))
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::config::logging::{LogChannel, LogFormat, Logging};
    use crate::foundation::logging::channel_layer;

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

    fn line(level: &'static str, message: &str) -> Line {
        Line {
            level,
            message: message.to_owned(),
            ..Line::default()
        }
    }

    #[test]
    fn levels_are_padded_and_colored_only_in_a_terminal() {
        let cases = [
            ("DEBUG", "2"),
            ("INFO", "34"),
            ("NOTICE", "36"),
            ("WARNING", "33"),
            ("ERROR", "31"),
            ("CRITICAL", "1;31"),
            ("ALERT", "1;31"),
            ("EMERGENCY", "1;37;41"),
        ];

        for (level, code) in cases {
            let line = line(level, "message");

            assert_eq!(line.render("12:00:00", false), format!("12:00:00 {level:<7} message"));
            assert_eq!(
                line.render("12:00:00", true),
                format!("\x1b[2m12:00:00\x1b[0m \x1b[{code}m{level:<7}\x1b[0m message"),
            );
        }
    }

    #[test]
    fn colors_need_a_terminal_and_no_no_color() {
        let cases = [
            (true, None, true),
            (true, Some(""), true),
            (true, Some("1"), false),
            (true, Some("0"), false),
            (false, None, false),
            (false, Some(""), false),
        ];

        for (terminal, no_color, expected) in cases {
            assert_eq!(
                colors(terminal, no_color.map(OsStr::new)),
                expected,
                "{terminal} {no_color:?}"
            );
        }
    }

    #[test]
    fn control_characters_are_escaped_and_newlines_indented() {
        let cases = [
            ("plain", "plain"),
            ("a\x1b[31mred", "a\\x1b[31mred"),
            ("nul\0bell\x07tab\t", "nul\\x00bell\\x07tab\\x09"),
            ("del\x7f c1\u{85}\u{9f}", "del\\x7f c1\\x85\\x9f"),
            ("not c1: \u{a0}é", "not c1: \u{a0}é"),
            ("forged\nINFO line", "forged\n    INFO line"),
            ("cr\rlf\n", "cr\\x0dlf\n    "),
        ];

        for (message, expected) in cases {
            let rendered = line("INFO", &escape(message)).render("12:00:00", false);

            assert_eq!(rendered, format!("12:00:00 INFO    {expected}"));
        }
    }

    #[test]
    fn fields_follow_the_message_and_keys_are_dimmed_in_color() {
        let mut line = line("INFO", "charged");
        line.fields = vec![("cents".into(), "500".into()), ("note".into(), "a\nb".into())];

        assert_eq!(
            line.render("12:00:00", false),
            "12:00:00 INFO    charged  cents=500 note=a\n    b"
        );
        assert!(
            line.render("12:00:00", true)
                .contains("\x1b[2mcents\x1b[0m=500 \x1b[2mnote\x1b[0m=a")
        );
    }

    #[test]
    fn failures_are_blocks_with_their_causes() {
        let mut line = line("ERROR", "error reported");
        line.exception = Some(Exception {
            kind: "app::ReportError".into(),
            message: "the report failed".into(),
            location: Some("src/reports.rs:42:31".into()),
            causes: vec!["no such file".into(), "the disk is full".into()],
        });

        assert_eq!(
            line.render("12:00:00", false),
            "12:00:00 ERROR   error reported\n\
             \x20   app::ReportError: the report failed\n\
             \x20     at src/reports.rs:42:31\n\
             \x20   Caused by: no such file\n\
             \x20   Caused by: the disk is full"
        );
        assert!(
            line.render("12:00:00", true)
                .contains("\n    \x1b[31mapp::ReportError\x1b[0m: the report failed")
        );

        line.exception = Some(Exception {
            kind: "Panic".into(),
            message: "oh no".into(),
            ..Exception::default()
        });
        assert!(line.render("12:00:00", false).ends_with("\n    Panic: oh no"));
    }

    #[test]
    fn causes_are_read_from_their_debug_form() {
        let cases = [
            ("[]", vec![]),
            (r#"["one"]"#, vec!["one"]),
            (
                r#"["one", "two \"quoted\" \\ \n \u{1f600}"]"#,
                vec!["one", "two \"quoted\" \\ \n \u{1f600}"],
            ),
            ("not a list", vec!["not a list"]),
            (r#"["unterminated"#, vec![r#"["unterminated"#]),
        ];

        for (debug, expected) in cases {
            assert_eq!(causes(debug), expected, "{debug}");
        }
    }

    #[test]
    fn requests_are_tagged_compactly() {
        let fields = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect()
        };

        assert_eq!(request_tag(&[]), None);
        assert_eq!(request_tag(&fields(&[("id", "lb-42")])).as_deref(), Some("lb-42"));
        assert_eq!(
            request_tag(&fields(&[
                ("id", "7f3a9c21d4e84b6a9f0e1d2c3b4a5968"),
                ("method", "GET"),
                ("path", "/users/1"),
                ("route", "/users/{user}"),
            ]))
            .as_deref(),
            Some("7f3a9c21 GET /users/1 route=/users/{user}")
        );
    }

    /// The lines a pretty channel writes for what `log` does, after the time.
    fn written(ansi: bool, log: impl FnOnce()) -> Vec<String> {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let channel = LogChannel::stderr().format(LogFormat::Pretty);
        let layer = channel_layer(&channel, &Logging::default(), writer, ansi);

        tracing::subscriber::with_default(Registry::default().with(layer), log);
        drop(guard);

        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        output
            .lines()
            .map(|line| {
                if line.starts_with("    ") {
                    return line.to_owned();
                }
                // The time, which changes, and its color's end.
                let (time, rest) = line.split_once(if ansi { "\x1b[0m " } else { " " }).unwrap();
                assert!(time.len() >= 8, "{line}");
                rest.to_owned()
            })
            .collect()
    }

    #[test]
    fn events_show_their_fields_and_the_requests() {
        let lines = written(false, || {
            let request = tracing::info_span!(
                target: "laravel::request", "request",
                id = "7f3a9c21d4e84b6a", method = "GET", path = "/users/1", route = tracing::field::Empty,
            );
            let _request = request.enter();
            request.record("route", "/users/{user}");

            let charge = tracing::info_span!("charge", cents = 500, plan = "pro");
            let _charge = charge.enter();
            tracing::warn!(plan = "team", ok = true, ratio = 0.5, note = "a b", "charging");
        });

        assert_eq!(
            lines,
            [
                "WARNING charging  plan=team ok=true ratio=0.5 note=a b cents=500  [7f3a9c21 GET /users/1 route=/users/{user}]"
            ]
        );
    }

    #[test]
    fn context_values_are_shown_and_hidden_ones_are_not() {
        let context = Context::new(crate::context::Shared::empty(), None);

        let lines = written(false, || {
            tracing::info!("before");
            context.sync_scope(|| {
                crate::context::add("user_id", 42);
                crate::context::add("tenant", "acme\x1b[0m");
                crate::context::add("flags", vec![true]);
                crate::context::add_hidden("token", "secret");
                tracing::info!(cents = 500, "charged");
            });
        });

        assert_eq!(
            lines,
            [
                "INFO    before",
                r"INFO    charged  cents=500 user_id=42 tenant=acme\x1b[0m flags=[true]"
            ]
        );
    }

    #[test]
    fn failures_logged_by_the_error_handler_are_blocks() {
        let lines = written(false, || {
            let causes = vec!["no such file".to_owned(), "the disk is full".to_owned()];
            tracing::error!(
                error = "the report failed",
                r#type = "app::ReportError",
                location = "src/reports.rs:42:31",
                ?causes,
                exception = "ignored\nbacktrace",
                stack = "frame 1\nframe 2",
                "error reported"
            );
        });

        assert_eq!(
            lines,
            [
                "ERROR   error reported",
                "    app::ReportError: the report failed",
                "      at src/reports.rs:42:31",
                "    Caused by: no such file",
                "    Caused by: the disk is full",
                "    ignored",
                "    backtrace",
                "    frame 1",
                "    frame 2",
            ]
        );
    }

    #[test]
    fn fields_recorded_later_are_written_once_by_every_pretty_channel() {
        let (first, second) = (Lines::default(), Lines::default());
        let (first_writer, first_guard) = tracing_appender::non_blocking(first.clone());
        let (second_writer, second_guard) = tracing_appender::non_blocking(second.clone());
        let config = Logging::default();
        let layers = vec![
            channel_layer(&LogChannel::stderr(), &config, first_writer, false),
            channel_layer(&LogChannel::daily(), &config, second_writer, false),
        ];
        assert_eq!(config.format, LogFormat::Pretty);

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
    fn colored_channels_color_the_line() {
        let lines = written(true, || tracing::error!("down"));

        assert!(lines[0].contains("\x1b[31mERROR  \x1b[0m down"), "{lines:?}");
    }
}

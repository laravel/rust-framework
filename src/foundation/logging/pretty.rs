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
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent};
use tracing_subscriber::registry::LookupSpan;

use super::REQUEST_TARGET;
use super::cloud::{NoFields, StoredFields, trace_frames};
use super::formatting::{LIMIT, chars, json, render};
use crate::context::Context;
use std::sync::Arc;

/// Whether a destination shows colors: it's a terminal, and the user hasn't
/// asked for none with `NO_COLOR`, which counts when it's set to something.
pub(super) fn colors(terminal: bool, no_color: Option<&OsStr>) -> bool {
    terminal && no_color.is_none_or(OsStr::is_empty)
}

/// The format of a channel with the `pretty` format.
pub(super) struct Pretty {
    pub(super) ansi: bool,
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
        let value = chars(value, LIMIT);
        self.0.push((
            field.name(),
            if field.name() == "backtrace" {
                value.to_owned()
            } else {
                escape(value)
            },
        ));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0
            .push((field.name(), escape(&render(&format_args!("{value}"), LIMIT))));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.push((field.name(), escape(&render(&value, LIMIT))));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name(), value.to_string()));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name(), value.to_string()));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name(), value.to_string()));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.push((field.name(), value.to_string()));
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
    frames: Vec<Value>,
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
                let _ = write!(line, "\n    Caused by: {}", indent(&escape(cause)));
            }
            for (index, frame) in exception.frames.iter().take(10).enumerate() {
                let _ = write!(
                    line,
                    "\n      #{index} {}",
                    indent(&escape(frame.as_str().unwrap_or_default()))
                );
            }
            if exception.frames.len() > 10 {
                let _ = write!(line, "\n      ... {} more", exception.frames.len() - 10);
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

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => escape(chars(text, LIMIT)),
        other => escape(&json(other, LIMIT)),
    }
}

impl<S> FormatEvent<S, NoFields> for Pretty
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, NoFields>,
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

        if event.metadata().target() == "laravel::panic" && std::thread::panicking() {
            line.message = "Uncaught exception".to_owned();
        }

        // What the error handler logs for a failure.
        if recorded.has("error") && recorded.has("type") {
            line.exception = Some(Exception {
                message: recorded.take("error").unwrap_or_default(),
                kind: recorded.take("type").unwrap_or_default(),
                location: recorded.take("location"),
                causes: recorded.take("causes").map(|debug| causes(&debug)).unwrap_or_default(),
                frames: recorded
                    .take("backtrace")
                    .map(|trace| trace_frames(&trace))
                    .unwrap_or_default(),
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
            .map(|(key, value)| (key.to_owned(), if key == "backtrace" { escape(&value) } else { value }))
            .collect();

        // The fields of the spans the event is in, the outermost first.
        // The request's are a tag, and the others' come after the event's
        // own, which they don't override.
        let mut spans: Vec<(String, String)> = Vec::new();
        let scope = ctx.event_scope().into_iter().flat_map(|scope| scope.from_root());
        for span in scope {
            let snapshot = span
                .extensions()
                .get::<StoredFields>()
                .map(|stored| Arc::clone(&stored.0));
            let fields = snapshot
                .iter()
                .flat_map(|stored| stored.iter())
                .map(|(key, value)| (key.to_owned(), value_text(value)));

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
                line.fields.push((escape(chars(key, LIMIT)), value_text(value)));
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
            frames: Vec::new(),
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
    fn exception_frames_follow_causes_are_capped_and_escape_controls() {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let layer = channel_layer(
            &LogChannel::stderr().format(LogFormat::Pretty),
            &Logging::default(),
            writer,
            false,
        );
        let trace = "0: app::handler\x1b\n at src/main.rs:42:3\n".repeat(12);
        tracing::subscriber::with_default(Registry::default().with(layer), || {
            tracing::error!(error = "failed", r#type = "AppError", causes = ?vec!["root cause"], backtrace = trace.as_str(), "error reported");
            tracing::info!(backtrace = "0: unrelated\x1b", "ordinary field");
        });
        drop(guard);
        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(
            output.contains("Caused by: root cause\n      #0 src/main.rs:42 in app::handler\\x1b"),
            "{output}"
        );
        assert!(
            output.contains("\n      #9 src/main.rs:42 in app::handler\\x1b\n      ... 2 more"),
            "{output}"
        );
        assert!(!output.contains("#10"));
        assert!(!output.contains('\x1b'));
        assert!(!output.lines().next().unwrap().contains("backtrace="));
        assert!(output.contains("ordinary field  backtrace=0: unrelated\\x1b"));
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

    #[test]
    fn span_debug_can_reenter_pretty_without_a_lock() {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            struct Logging;
            impl fmt::Debug for Logging {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    tracing::info!("from debug");
                    f.write_str("rendered")
                }
            }
            let lines = written(false, || {
                let span = tracing::info_span!("work", value = tracing::field::Empty);
                let _entered = span.enter();
                span.record("value", tracing::field::debug(Logging));
                tracing::info!("after record");
            });
            sent.send(lines).unwrap();
        });
        let lines = received.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(lines.last().unwrap().contains("value=rendered"), "{lines:?}");
    }

    #[test]
    fn pretty_user_formatters_are_bounded_and_panic_safe() {
        crate::exceptions::panic::capture_locations();
        super::super::panic::enable();
        #[derive(Debug)]
        struct Broken;
        impl fmt::Display for Broken {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("broken display")
            }
        }
        impl std::error::Error for Broken {}
        struct Panics;
        impl fmt::Debug for Panics {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("broken debug")
            }
        }
        struct Fails;
        impl fmt::Debug for Fails {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                Err(fmt::Error)
            }
        }
        struct Huge;
        impl fmt::Debug for Huge {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                for _ in 0..500_000 {
                    f.write_str("雪")?;
                }
                Ok(())
            }
        }
        let output = std::panic::catch_unwind(|| {
            written(false, || {
                tracing::info!(display = %Broken, panics = ?Panics, failed = ?Fails, huge = ?Huge, "safe");
                tracing::error!(error = &Broken as &(dyn std::error::Error + 'static), "typed");
            })
        })
        .expect("logging must not panic");
        assert_eq!(output.len(), 2, "{output:?}");
        assert_eq!(output[0].matches("[unprintable ").count(), 3);
        assert!(output[1].contains("[unprintable "));
        assert!(output[0].len() < 1_000_000, "unbounded output: {}", output[0].len());
    }

    #[test]
    fn decoded_causes_cannot_emit_terminal_controls() {
        let lines = written(false, || {
            tracing::error!(
                error = "outer", r#type = "Failure",
                causes = ?vec!["bad\x1b[31m\r\t\0\u{85}\nnext"],
                "error reported"
            );
        });
        let output = lines.join("\n");
        assert!(output.chars().all(|ch| !ch.is_control() || ch == '\n'), "{output:?}");
        assert!(output.contains(r"bad\x1b[31m\x0d\x09\x00\x85"), "{output:?}");
        assert!(output.contains("\n    next"), "{output:?}");
    }

    #[test]
    fn pretty_does_not_call_user_formatters_during_unwinding() {
        const CHILD: &str = "OMEGA_PRETTY_UNWIND_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "foundation::logging::pretty::tests::pretty_does_not_call_user_formatters_during_unwinding",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .current_dir(std::env::temp_dir())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        crate::exceptions::panic::capture_locations();
        super::super::panic::enable();
        struct Panics;
        impl fmt::Debug for Panics {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("must not format while unwinding")
            }
        }
        struct LogOnDrop;
        impl Drop for LogOnDrop {
            fn drop(&mut self) {
                tracing::info!(value = ?Panics, "during unwinding");
            }
        }
        let context = Context::new(crate::context::Shared::empty(), None);
        let lines = written(false, || {
            context.sync_scope(|| {
                crate::context::add("user_id", 42);
                crate::context::add("labels", ["one"]);
                let _ = std::panic::catch_unwind(|| {
                    let _log = LogOnDrop;
                    panic!("original panic")
                });
            });
        });
        assert_eq!(
            lines.iter().filter(|line| line.contains("Uncaught exception")).count(),
            1
        );
        assert!(lines.last().unwrap().contains("value=[unprintable "), "{lines:?}");
        for line in lines
            .iter()
            .filter(|line| line.contains("Uncaught exception") || line.contains("value="))
        {
            assert!(line.contains(r#"user_id=42 labels=["one"]"#), "{lines:?}");
        }
    }
}

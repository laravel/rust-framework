//! Monolog records for Laravel Cloud. Platform fields stay inside `context`.

use std::error::Error;
use std::fmt;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::layer::{Context as LayerContext, Layer};
use tracing_subscriber::registry::LookupSpan;

#[cfg(test)]
use super::formatting::is_formatting;
use super::formatting::{FormattingGuard, chars, render};
use crate::context::Context;

const LINE: usize = super::formatting::LIMIT;
const STRING: usize = 16_384;
const ITEMS: usize = 1000;
const DEPTH: usize = 9;
const BUDGET: usize = 1_048_576;
const OVER: &str = "Over normalization budget, aborting normalization";
const NOTE: &str = "context dropped: record exceeded 256 KiB";
const SUFFIX: &str = " [truncated]";

/// Captures span fields before locking extensions: a Debug implementation may log.
pub(super) struct SpanFields;

#[derive(Default)]
pub(super) struct StoredFields(pub(super) Arc<Map<String, Value>>);

impl<S> Layer<S> for SpanFields
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: LayerContext<'_, S>) {
        let _formatting = FormattingGuard::enter();
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        if let Some(span) = ctx.span(id) {
            let mut extensions = span.extensions_mut();
            // Cloud channels share this capture; don't replace a snapshot twice.
            if extensions.get_mut::<StoredFields>().is_none() {
                extensions.insert(StoredFields(Arc::new(fields.values)));
            }
        }
    }

    fn on_record(&self, id: &Id, record: &Record<'_>, ctx: LayerContext<'_, S>) {
        let _formatting = FormattingGuard::enter();
        let mut fields = Fields::default();
        record.record(&mut fields);
        let Some(span) = ctx.span(id) else {
            return;
        };
        loop {
            let snapshot = span
                .extensions()
                .get::<StoredFields>()
                .map(|stored| Arc::clone(&stored.0));
            let Some(snapshot) = snapshot else {
                return;
            };
            let mut merged = IndexMap::new();
            merge(&mut merged, &snapshot);
            merge(&mut merged, &fields.values);
            let values =
                Normalizer::default().entries(merged.iter().map(|(key, value)| (*key, *value)), merged.len(), 1);
            let mut extensions = span.extensions_mut();
            if let Some(stored) = extensions.get_mut::<StoredFields>()
                && Arc::ptr_eq(&stored.0, &snapshot)
            {
                stored.0 = Arc::new(values);
                return;
            }
        }
    }
}

/// The capture layer owns fields; fmt must not render them again under its lock.
pub(super) struct NoFields;

impl<'a> FormatFields<'a> for NoFields {
    fn format_fields<R: RecordFields>(&self, _writer: Writer<'a>, _fields: R) -> fmt::Result {
        Ok(())
    }
}

/// The format's channel can be overridden without changing the event's target.
pub(super) struct CloudFormat {
    channel: String,
}

impl CloudFormat {
    pub(super) fn new(channel: &str) -> Self {
        Self {
            channel: chars(channel, LINE).to_owned(),
        }
    }
}

impl<S, N> FormatEvent<S, N> for CloudFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        let _formatting = FormattingGuard::enter();
        let build = || {
            let mut fields = Fields::default();
            event.record(&mut fields);
            if event.metadata().target() == "laravel::panic" && std::thread::panicking() {
                fields.values.insert("message".to_owned(), "Uncaught exception".into());
            }
            if fields.failed {
                return None;
            }
            let mut snapshots = Vec::new();
            let mut request_id = None;
            if let Some(scope) = ctx.event_scope() {
                for span in scope.from_root() {
                    let snapshot = span
                        .extensions()
                        .get::<StoredFields>()
                        .map(|stored| Arc::clone(&stored.0));
                    if let Some(snapshot) = snapshot {
                        if span.metadata().target() == super::REQUEST_TARGET {
                            request_id = snapshot
                                .get("cloud_request_id")
                                .cloned()
                                .filter(|value| value.is_string());
                        }
                        snapshots.push(snapshot);
                    }
                }
            }
            let context_values = Context::current().map(|context| context.values());
            let mut sources: Vec<&Map<String, Value>> = snapshots.iter().map(AsRef::as_ref).collect();
            if let Some(context) = &context_values {
                sources.push(&context.logged);
            }
            sources.push(&fields.values);
            let total = sources
                .iter()
                .enumerate()
                .map(|(index, source)| {
                    source
                        .keys()
                        .filter(|key| {
                            key.as_str() != "message"
                                && !sources[..index].iter().any(|earlier| earlier.contains_key(*key))
                        })
                        .count()
                })
                .sum();
            let mut values = IndexMap::new();
            for source in sources {
                merge(&mut values, source);
            }
            let message = fields.values.get("message").and_then(Value::as_str).unwrap_or("");
            values.shift_remove("message");
            let exception = fields
                .exception
                .or_else(|| reported_exception(event.metadata().target(), message, &fields.values));
            let mut normalizer = Normalizer::default();
            let mut context = normalizer.entries(values.iter().map(|(key, value)| (*key, *value)), total, 1);
            // These bypass user budgets and can't be overwritten by event/context fields.
            if let Some(id) = request_id {
                context.insert("cloud_request_id".to_owned(), id);
            }
            if let Some(exception) = exception {
                context.insert("exception".to_owned(), exception);
            }
            let record = CloudRecord::new(
                message,
                context,
                event.metadata().level(),
                &self.channel,
                event.metadata().target(),
            );
            record.encode()
        };
        // While unwinding, visitors avoid user formatting entirely; catching another
        // panic inside a panic hook cannot prevent the runtime's double-panic abort.
        let line = if std::thread::panicking() {
            build()
        } else {
            catch_unwind(AssertUnwindSafe(build)).ok().flatten()
        };
        let line = line.or_else(|| {
            CloudRecord::new(
                "log record formatting failed",
                Map::new(),
                event.metadata().level(),
                &self.channel,
                event.metadata().target(),
            )
            .encode()
        });
        if let Some(line) = line {
            writeln!(writer, "{line}")
        } else {
            // All data is owned JSON and the last ladder step fits by construction.
            Ok(())
        }
    }
}

fn merge<'a>(destination: &mut IndexMap<&'a str, &'a Value>, source: &'a Map<String, Value>) {
    for (key, value) in source {
        if destination.len() < ITEMS + 1 || destination.contains_key(key.as_str()) {
            destination.insert(key.as_str(), value);
        }
    }
}

#[derive(Serialize)]
struct CloudRecord {
    message: String,
    context: Map<String, Value>,
    level: u16,
    level_name: &'static str,
    channel: String,
    datetime: String,
    extra: Extra,
}

#[derive(Serialize)]
struct Extra {
    logger: String,
}

impl CloudRecord {
    fn new(message: &str, context: Map<String, Value>, level: &Level, channel: &str, target: &str) -> Self {
        let (level, level_name) = match *level {
            Level::TRACE | Level::DEBUG => (100, "DEBUG"),
            Level::INFO => (200, "INFO"),
            Level::WARN => (300, "WARNING"),
            Level::ERROR => (400, "ERROR"),
        };
        let (level, level_name) = if target == "laravel::panic" {
            (500, "CRITICAL")
        } else {
            (level, level_name)
        };
        Self {
            message: chars(message, LINE).to_owned(),
            context,
            level,
            level_name,
            channel: chars(channel, LINE).to_owned(),
            datetime: jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%S.%6f+00:00")
                .to_string(),
            extra: Extra {
                logger: chars(target, LINE).to_owned(),
            },
        }
    }

    fn encode(mut self) -> Option<String> {
        if let Some(line) = encode(&self) {
            return Some(line);
        }
        cut(&mut self.message, STRING);
        for value in self.context.values_mut() {
            if let Value::String(value) = value {
                cut(value, STRING);
            }
        }
        if let Some(Value::Object(exception)) = self.context.get_mut("exception")
            && let Some(Value::Array(trace)) = exception.get_mut("trace")
        {
            trace.truncate(20);
            if let Some(Value::String(message)) = exception.get_mut("message") {
                cut(message, STRING);
            }
            exception.remove("previous");
        }
        if let Some(line) = encode(&self) {
            return Some(line);
        }
        let mut keep = Map::new();
        for key in ["exception", "cloud_request_id"] {
            if let Some(value) = self.context.remove(key) {
                keep.insert(key.to_owned(), value);
            }
        }
        self.context = keep;
        self.context.insert("truncated".to_owned(), NOTE.into());
        if let Some(line) = encode(&self) {
            return Some(line);
        }
        self.context.clear();
        self.context.insert("truncated".to_owned(), NOTE.into());
        cut(&mut self.message, STRING / 2);
        cut(&mut self.channel, STRING / 2);
        cut(&mut self.extra.logger, STRING / 2);
        encode(&self)
    }
}

/// Stops serialization as soon as the line is known not to fit.
struct LineBuffer(Vec<u8>);

impl io::Write for LineBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() >= LINE - self.0.len() {
            return Err(io::Error::other("record exceeded Cloud line limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(record: &CloudRecord) -> Option<String> {
    let mut buffer = LineBuffer(Vec::new());
    serde_json::to_writer(&mut buffer, record).ok()?;
    String::from_utf8(buffer.0).ok()
}

fn cut(value: &mut String, bytes: usize) {
    if value.len() <= bytes {
        return;
    }
    let mut end = bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str(SUFFIX);
}

#[derive(Default)]
struct Fields {
    values: Map<String, Value>,
    exception: Option<Value>,
    used: usize,
    failed: bool,
}

impl Fields {
    fn insert(&mut self, field: &Field, value: Value) {
        if self.values.len() <= ITEMS {
            if self.used > BUDGET {
                self.values.entry("...").or_insert_with(|| OVER.into());
            } else {
                self.used += field.name().len() + value.as_str().map_or(1, |value| value.chars().count());
                self.values.insert(field.name().to_owned(), value);
            }
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, chars(value, LINE).into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if self.values.len() <= ITEMS {
            let value = if self.used > BUDGET {
                OVER.to_owned()
            } else {
                render(&value, LINE)
            };
            self.insert(field, value.into());
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, value.into());
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, value.into());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        let value = if value.is_finite() {
            Value::from(value)
        } else {
            Value::from(if value.is_nan() {
                "nan"
            } else if value.is_sign_positive() {
                "inf"
            } else {
                "-inf"
            })
        };
        self.insert(field, value);
    }
    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        if !std::thread::panicking() {
            match catch_unwind(AssertUnwindSafe(|| exception(value, 1, &mut Vec::new()))) {
                Ok(exception) => self.exception = Some(exception),
                Err(_) => self.failed = true,
            }
        }
        self.record_debug(field, &format_args!("{value}"));
    }
}

struct Normalizer {
    chars: usize,
    nodes: usize,
}

impl Default for Normalizer {
    fn default() -> Self {
        Self {
            chars: BUDGET,
            nodes: 10_000,
        }
    }
}

impl Normalizer {
    fn text(&mut self, value: &str) -> String {
        let value = chars(value, LINE);
        let size = value.chars().count();
        if size > self.chars {
            self.chars = 0;
            OVER.to_owned()
        } else {
            self.chars -= size;
            value.to_owned()
        }
    }
    fn clean(&mut self, value: &Value, depth: usize) -> Value {
        if self.nodes == 0 || self.chars == 0 {
            return OVER.into();
        }
        self.nodes -= 1;
        match value {
            Value::String(value) => self.text(value).into(),
            Value::Array(_) | Value::Object(_) if depth > DEPTH => {
                format!("Over {DEPTH} levels deep, aborting normalization").into()
            }
            Value::Array(values) => {
                let mut output: Vec<_> = values
                    .iter()
                    .take(ITEMS)
                    .map(|value| self.clean(value, depth + 1))
                    .collect();
                if values.len() > ITEMS {
                    output.push(over_items(values.len()).into());
                }
                output.into()
            }
            Value::Object(values) => self.object(values, depth).into(),
            value => value.clone(),
        }
    }
    fn object(&mut self, values: &Map<String, Value>, depth: usize) -> Map<String, Value> {
        self.entries(
            values.iter().map(|(key, value)| (key.as_str(), value)),
            values.len(),
            depth,
        )
    }
    fn entries<'a>(
        &mut self,
        entries: impl Iterator<Item = (&'a str, &'a Value)>,
        total: usize,
        depth: usize,
    ) -> Map<String, Value> {
        let mut output = Map::new();
        for (index, (key, value)) in entries.enumerate() {
            if index == ITEMS {
                output.entry("...").or_insert_with(|| over_items(total).into());
                break;
            }
            let key = self.text(key);
            if self.chars == 0 || self.nodes == 0 {
                output.entry("...").or_insert_with(|| OVER.into());
                break;
            }
            output.insert(key, self.clean(value, depth + 1));
        }
        output
    }
}

fn over_items(total: usize) -> String {
    format!("Over {ITEMS} items ({total} total), aborting normalization")
}

fn exception(value: &(dyn Error + 'static), depth: usize, seen: &mut Vec<*const ()>) -> Value {
    seen.push(std::ptr::from_ref(value).cast::<()>());
    let message = render(&format_args!("{value}"), LINE);
    let code = super::formatting::error_code(std::iter::successors(Some(value), |&error| error.source())).unwrap_or(0);
    let mut data = exception_data("Error", &message, code, "", Vec::new());
    if depth < DEPTH
        && let Some(source) = value
            .source()
            .filter(|source| !seen.contains(&std::ptr::from_ref(*source).cast::<()>()))
    {
        data.insert("previous".to_owned(), exception(source, depth + 1, seen));
    }
    data.into()
}

fn exception_data(class: &str, message: &str, code: i32, file: &str, trace: Vec<Value>) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("class".to_owned(), chars(class, LINE).into());
    data.insert("message".to_owned(), chars(message, LINE).into());
    data.insert("code".to_owned(), code.into());
    data.insert("file".to_owned(), chars(file, LINE).into());
    data.insert("trace".to_owned(), trace.into());
    data
}

fn reported_exception(target: &str, message: &str, fields: &Map<String, Value>) -> Option<Value> {
    if !(message == "error reported" && fields.contains_key("type") || target == "laravel::panic") {
        return None;
    }
    let error = fields.get("error").and_then(Value::as_str).unwrap_or(message);
    let mut class = fields.get("type").and_then(Value::as_str).unwrap_or("Error");
    let mut file = fields.get("location").and_then(Value::as_str).unwrap_or("");
    let mut error_message = error;
    // Caught request panics are converted to the framework's private Message error.
    if class.ends_with("::error::Message") {
        if let Some(panic) = error.strip_prefix("Panic at ") {
            if let Some((location, payload)) = panic.split_once(": ") {
                class = "panic";
                file = location;
                error_message = payload;
            }
        } else if let Some(payload) = error.strip_prefix("Panic: ") {
            class = "panic";
            error_message = payload;
        }
    }
    let trace = fields
        .get("backtrace")
        .or_else(|| fields.get("trace"))
        .and_then(Value::as_str)
        .map(trace_frames)
        .unwrap_or_default();
    let trace_file = trace
        .iter()
        .filter_map(Value::as_str)
        .find_map(|frame| frame.split_once(" in ").map(|(file, _)| file))
        .unwrap_or("")
        .to_owned();
    if file.is_empty() && class == "panic" {
        file = &trace_file;
    }
    let code = fields
        .get("code")
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
        .unwrap_or(0);
    let mut data = exception_data(class, error_message, code, file, trace);
    if let Some(causes) = fields.get("causes").and_then(Value::as_str) {
        let causes = debug_strings(causes);
        let mut previous = None;
        for cause in causes.iter().take(DEPTH - 1).rev() {
            let mut node = exception_data("Error", cause, 0, "", Vec::new());
            if let Some(previous) = previous {
                node.insert("previous".to_owned(), previous);
            }
            previous = Some(Value::Object(node));
        }
        if let Some(previous) = previous {
            data.insert("previous".to_owned(), previous);
        }
    }
    Some(data.into())
}

/// Stable Backtrace Display lists frames innermost first. Keep named frames
/// without source information (native or optimized code); only unnamed and
/// `<unknown>` frames without a source are noise. Columns aren't part of a frame.
pub(super) fn trace_frames(trace: &str) -> Vec<Value> {
    let frames = frames(trace, true);
    if frames.is_empty() {
        self::frames(trace, false)
    } else {
        frames
    }
}

/// Whether a symbol belongs to the machinery that captured the backtrace (the hook, `anyhow`,
/// the error conversions) or to the panic's own entry (`core::panicking`, `unwrap_failed`),
/// rather than to the code that failed. Tests of this crate's own modules are the code.
fn is_internal(symbol: &str, location: Option<&str>) -> bool {
    // Inlined frames have bare names, so the file tells: the standard library, `anyhow` and the
    // framework's own error and panic code.
    if let Some(file) = location {
        let framework = file.contains("laravel-omega")
            && (file.contains("/src/error.rs")
                || file.contains("/src/exceptions/panic.rs")
                || file.contains("/src/foundation/logging/"));
        if file.starts_with("/rustc/") || file.contains("/anyhow-") || framework {
            return true;
        }
    }
    let symbol = symbol.trim_start_matches('<');
    if symbol.contains("::tests::") {
        return false;
    }
    [
        "std::",
        "core::",
        "alloc::",
        "anyhow::",
        "rust_begin_unwind",
        "__rustc::",
        "laravel::error::",
        "laravel::exceptions::panic::",
    ]
    .iter()
    .any(|prefix| symbol.starts_with(prefix))
}

/// The frames of a backtrace; with `trim`, without the internal ones before the first of the code's own.
fn frames(trace: &str, trim: bool) -> Vec<Value> {
    let mut frames = Vec::new();
    let mut function = None;
    let push = |frames: &mut Vec<Value>, symbol: &str, location: Option<&str>| {
        if frames.len() == 100 || (trim && frames.is_empty() && is_internal(symbol, location)) {
            return;
        }
        if let Some(location) = location {
            // Strip a column only when both trailing components are numbers;
            // this also preserves drive letters and colons in filenames.
            let location = location
                .rsplit_once(':')
                .and_then(|(prefix, column)| {
                    let (_, line) = prefix.rsplit_once(':')?;
                    (column.parse::<u32>().is_ok() && line.parse::<u32>().is_ok()).then_some(prefix)
                })
                .unwrap_or(location);
            frames.push(format!("{location} in {symbol}").into());
        } else if !symbol.is_empty() && symbol != "<unknown>" {
            frames.push(symbol.into());
        }
    };
    for line in trace.lines().map(str::trim) {
        if frames.len() == 100 {
            break;
        }
        if let Some(location) = line.strip_prefix("at ") {
            if let Some(symbol) = function.take() {
                push(&mut frames, symbol, Some(location));
            }
        } else if let Some((_, symbol)) = line
            .split_once(": ")
            .filter(|(number, _)| number.parse::<usize>().is_ok())
        {
            if let Some(previous) = function.replace(symbol) {
                push(&mut frames, previous, None);
            }
        } else if line.contains(" in ") {
            if let Some(previous) = function.take() {
                push(&mut frames, previous, None);
            }
            if frames.len() < 100 {
                frames.push(line.into());
            }
        }
    }
    if let Some(symbol) = function {
        push(&mut frames, symbol, None);
    }
    frames
}

/// Rust Debug string lists use `\u{...}` and `\0`, unlike JSON string lists.
fn debug_strings(value: &str) -> Vec<String> {
    let mut json = String::new();
    let mut input = value.chars();
    while let Some(ch) = input.next() {
        if ch != '\\' {
            json.push(ch);
            continue;
        }
        match input.next() {
            Some('0') => json.push_str("\\u0000"),
            Some('u') => {
                if input.next() != Some('{') {
                    return Vec::new();
                }
                let mut digits = String::new();
                for ch in input.by_ref() {
                    if ch == '}' {
                        break;
                    }
                    if digits.len() == 6 {
                        return Vec::new();
                    }
                    digits.push(ch);
                }
                let Some(ch) = u32::from_str_radix(&digits, 16).ok().and_then(char::from_u32) else {
                    return Vec::new();
                };
                if let Ok(encoded) = serde_json::to_string(&ch.to_string()) {
                    json.push_str(&encoded[1..encoded.len() - 1]);
                }
            }
            Some(ch) => {
                json.push('\\');
                json.push(ch);
            }
            None => return Vec::new(),
        }
    }
    serde_json::from_str(&json).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use tracing_subscriber::layer::SubscriberExt;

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

    fn capture(action: impl FnOnce()) -> Vec<Value> {
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let format = CloudFormat::new("test");
        let layer = SpanFields.and_then(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .fmt_fields(NoFields)
                .event_format(format),
        );
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), action);
        drop(guard);
        let bytes = lines.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn record() -> CloudRecord {
        let mut record = CloudRecord::new("hello", Map::new(), &Level::INFO, "local", "app");
        record.datetime = "2026-10-05T14:19:23.123456+00:00".to_owned();
        record
    }

    #[test]
    fn records_match_the_python_json_bytes_and_keep_exactly_seven_ordered_keys() {
        assert_eq!(
            record().encode().unwrap(),
            r#"{"message":"hello","context":{},"level":200,"level_name":"INFO","channel":"local","datetime":"2026-10-05T14:19:23.123456+00:00","extra":{"logger":"app"}}"#
        );
        let output = capture(|| {
            let context = Context::new(crate::context::Shared::empty(), None);
            context.sync_scope(|| {
                crate::context::add("cloud_request_id", "context forgery");
                crate::context::add("tenant", "acme");
                let request = tracing::info_span!(target: "laravel::request", "request", cloud_request_id = "platform-id", value = "outer", route = tracing::field::Empty);
                let _request = request.enter();
                request.record("route", "/users");
                let inner = tracing::info_span!("inner", value = "inner", inner = true);
                let _inner = inner.enter();
                tracing::info!(source = "user-source", logger = "user-logger", _cloud_event = "user-event", cloud_request_id = "forged", value = "event", "hello");
            });
        });
        let record = &output[0];
        assert_eq!(
            record
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "message",
                "context",
                "level",
                "level_name",
                "channel",
                "datetime",
                "extra"
            ]
        );
        assert_eq!(record["context"]["cloud_request_id"], "platform-id");
        assert_eq!(record["context"]["source"], "user-source");
        assert_eq!(record["context"]["logger"], "user-logger");
        assert_eq!(record["context"]["_cloud_event"], "user-event");
        assert_eq!(record["context"]["value"], "event");
        assert_eq!(record["context"]["route"], "/users");
        assert_eq!(record["context"]["tenant"], "acme");
        assert_eq!(record["context"]["inner"], true);
        let time = record["datetime"].as_str().unwrap();
        assert_eq!(time.len(), 32);
        assert!(time.ends_with("+00:00"));
        assert_eq!(time.as_bytes()[19], b'.');
    }

    #[test]
    fn every_free_form_field_respects_character_and_escape_boundaries() {
        for ch in ['a', 'é', '雪', '😀', '\0', '"', '\\'] {
            for boundary in [STRING / 4, STRING / 2, STRING, LINE / 6, LINE / 4, LINE] {
                for size in [boundary - 1, boundary, boundary + 1] {
                    let value = ch.to_string().repeat(size);
                    for field in [
                        "message",
                        "channel",
                        "logger",
                        "context",
                        "exception_message",
                        "exception_file",
                        "exception_trace",
                        "exception_class",
                    ] {
                        let mut data = record();
                        match field {
                            "message" => data.message = chars(&value, LINE).to_owned(),
                            "channel" => data.channel = chars(&value, LINE).to_owned(),
                            "logger" => data.extra.logger = chars(&value, LINE).to_owned(),
                            "context" => {
                                data.context.insert("value".to_owned(), chars(&value, LINE).into());
                            }
                            field => {
                                let mut exception = exception_data("Error", "failed", 0, "", Vec::new());
                                let key = field.strip_prefix("exception_").unwrap();
                                exception.insert(
                                    key.to_owned(),
                                    if key == "trace" {
                                        Value::Array(vec![chars(&value, LINE).into()])
                                    } else {
                                        chars(&value, LINE).into()
                                    },
                                );
                                data.context.insert("exception".to_owned(), exception.into());
                            }
                        }
                        let original = encode(&data);
                        let result = data.encode().unwrap();
                        assert!(result.len() < LINE, "{ch:?} {field} {size}: {}", result.len());
                        let parsed: Value = serde_json::from_str(&result).unwrap();
                        assert_eq!(parsed.as_object().unwrap().len(), 7);
                        if let Some(original) = original {
                            assert_eq!(result, original, "fitting {ch:?} {field} {size} was changed");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn records_within_three_bytes_of_the_cap_keep_every_fitting_byte() {
        let overhead = encode(&record()).unwrap().len() - "hello".len();
        for difference in -3_i32..=3 {
            let desired = (LINE as i32 + difference) as usize;
            let mut data = record();
            data.message = "a".repeat(desired - overhead);
            let result = data.encode().unwrap();
            assert!(result.len() < LINE);
            if desired < LINE {
                assert_eq!(result.len(), desired);
            } else {
                assert!(result.contains(SUFFIX));
            }
        }
    }

    #[test]
    fn truncation_keeps_utf8_boundaries_and_marks_only_strings_that_were_cut() {
        for ch in ['a', 'é', '雪', '😀'] {
            for limit in [STRING, STRING / 2] {
                for bytes in [limit - 1, limit, limit + 1] {
                    let mut input = ch.to_string().repeat(bytes / ch.len_utf8());
                    input.push_str(&"a".repeat(bytes % ch.len_utf8()));
                    let original = input.clone();
                    cut(&mut input, limit);
                    if bytes <= limit {
                        assert_eq!(input, original);
                    } else {
                        assert!(input.ends_with(SUFFIX));
                        assert!(input.len() <= limit + SUFFIX.len());
                    }
                }
            }
        }
    }

    #[test]
    fn the_degrade_ladder_cuts_strings_then_drops_context_then_limits_all_free_form_fields() {
        let mut step_two = record();
        step_two.message = "a".repeat(LINE);
        step_two.context.insert("value".to_owned(), "é".repeat(LINE).into());
        step_two
            .context
            .insert("cloud_request_id".to_owned(), "platform-id".into());
        let mut exc = exception_data("Error", &"a".repeat(LINE), 0, "", vec!["frame".into(); 100]);
        exc.insert(
            "previous".to_owned(),
            exception_data("Error", "cause", 0, "", Vec::new()).into(),
        );
        step_two.context.insert("exception".to_owned(), exc.into());
        let data: Value = serde_json::from_str(&step_two.encode().unwrap()).unwrap();
        assert_eq!(data["context"]["exception"]["trace"].as_array().unwrap().len(), 20);
        assert!(data["context"]["exception"].get("previous").is_none());
        assert_eq!(data["context"]["cloud_request_id"], "platform-id");
        assert!(data["context"].get("truncated").is_none());

        let mut step_three = record();
        step_three
            .context
            .insert("nested".to_owned(), serde_json::json!({"huge": "a".repeat(LINE)}));
        step_three
            .context
            .insert("cloud_request_id".to_owned(), "platform-id".into());
        let data: Value = serde_json::from_str(&step_three.encode().unwrap()).unwrap();
        assert_eq!(
            data["context"],
            serde_json::json!({"cloud_request_id": "platform-id", "truncated": NOTE})
        );

        let mut step_four = record();
        step_four.message = "\0".repeat(LINE);
        step_four.channel = "\0".repeat(LINE);
        step_four.extra.logger = "\0".repeat(LINE);
        step_four.context.insert(
            "exception".to_owned(),
            exception_data("Error", "failed", 0, &"a".repeat(LINE), Vec::new()).into(),
        );
        let line = step_four.encode().unwrap();
        assert!(line.len() < LINE);
        let data: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(data["context"], serde_json::json!({"truncated": NOTE}));
        for value in [&data["message"], &data["channel"], &data["extra"]["logger"]] {
            assert_eq!(value.as_str().unwrap().len(), STRING / 2 + SUFFIX.len());
        }
    }

    #[test]
    fn debug_errors_panics_and_enormous_output_remain_bounded() {
        struct Broken;
        impl fmt::Debug for Broken {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                Err(fmt::Error)
            }
        }
        struct Panics;
        impl fmt::Debug for Panics {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("broken debug")
            }
        }
        struct Huge;
        impl fmt::Debug for Huge {
            fn fmt(&self, writer: &mut fmt::Formatter<'_>) -> fmt::Result {
                for _ in 0..12_500_000 {
                    writer.write_str("a")?;
                }
                Ok(())
            }
        }
        assert_eq!(render(&Huge, 100), "a".repeat(100));
        assert!(render(&Broken, LINE).contains("[unprintable "));
        assert!(render(&Broken, LINE).contains("Broken]"));
        assert!(render(&Panics, LINE).contains("Panics]"));
        let lines = capture(|| tracing::info!(broken = ?Broken, panics = ?Panics, huge = ?Huge, "safe"));
        assert_eq!(lines[0]["message"], "safe");
        assert!(
            lines[0]["context"]["broken"]
                .as_str()
                .unwrap()
                .starts_with("[unprintable ")
        );
    }

    #[test]
    fn typed_error_chains_are_cycle_safe_depth_capped_and_always_have_trace_arrays() {
        #[derive(Debug)]
        struct Cycle;
        impl fmt::Display for Cycle {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("cycle")
            }
        }
        impl Error for Cycle {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(self)
            }
        }
        let data = exception(&Cycle, 1, &mut Vec::new());
        assert_eq!(data["message"], "cycle");
        assert_eq!(data["trace"], serde_json::json!([]));
        assert!(data.get("previous").is_none());
        #[derive(Debug)]
        struct Chain(Option<Box<Chain>>);
        impl fmt::Display for Chain {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("cause")
            }
        }
        impl Error for Chain {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                self.0.as_deref().map(|value| value as _)
            }
        }
        let mut chain = Chain(None);
        for _ in 0..20 {
            chain = Chain(Some(Box::new(chain)));
        }
        let data = exception(&chain, 1, &mut Vec::new());
        let mut current = &data;
        let mut depth = 1;
        while let Some(previous) = current.get("previous") {
            assert!(current["trace"].is_array());
            depth += 1;
            current = previous;
        }
        assert_eq!(depth, DEPTH);
        let data = exception(&io::Error::from_raw_os_error(13), 1, &mut Vec::new());
        assert_eq!(data["code"], 13);
    }

    #[test]
    fn framework_reports_reconstruct_exceptions_and_rust_debug_causes() {
        let output = capture(|| {
            let error = crate::Error::from(anyhow::anyhow!("snow 雪\0\u{7f} 😀").context("outer"));
            let causes: Vec<String> = error.chain().skip(1).map(ToString::to_string).collect();
            tracing::error!(error = %error, r#type = error.type_name(), location = error.location().map(tracing::field::display), ?causes, exception = "forged", "error reported");
            let error: &dyn Error = &io::Error::from_raw_os_error(13);
            tracing::error!(error, "typed error");
            tracing::error!(target: "laravel::panic", error = "failed", r#type = "panic", location = "app.rs:10:2", trace = "app.rs:10 in handler\napp.rs:2 in main", "Uncaught exception");
        });
        let exc = &output[0]["context"]["exception"];
        assert_eq!(exc["class"], "anyhow::Error");
        assert_eq!(exc["message"], "outer");
        assert!(exc["file"].as_str().unwrap().contains("cloud.rs:"));
        assert_eq!(exc["trace"], serde_json::json!([]));
        assert_eq!(exc["previous"]["message"], "snow 雪\0\u{7f} 😀");
        assert_eq!(output[1]["context"]["exception"]["code"], 13);
        assert_eq!(output[2]["level"], 500);
        assert_eq!(output[2]["level_name"], "CRITICAL");
        assert_eq!(output[2]["context"]["exception"]["trace"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn normalization_limits_depth_items_strings_and_the_shared_budget() {
        let values: Map<String, Value> = (0..1002).map(|index| (index.to_string(), index.into())).collect();
        let output = Normalizer::default().object(&values, 1);
        assert_eq!(output.len(), ITEMS + 1);
        assert_eq!(output["..."], "Over 1000 items (1002 total), aborting normalization");
        let values = Value::Array(vec![Value::Array(vec![true.into()]); 1001]);
        let output = Normalizer::default().clean(&values, DEPTH);
        assert_eq!(output[0], "Over 9 levels deep, aborting normalization");
        assert_eq!(output[1000], "Over 1000 items (1001 total), aborting normalization");
        let mut normalizer = Normalizer::default();
        assert_eq!(normalizer.text(&"a".repeat(LINE + 1)).len(), LINE);
        for _ in 0..3 {
            normalizer.text(&"a".repeat(LINE));
        }
        assert_eq!(normalizer.text("over"), OVER);
    }

    #[test]
    fn levels_nonfinite_numbers_and_string_escaping_match_monolog() {
        let output = capture(|| {
            tracing::trace!("trace");
            tracing::debug!("debug");
            tracing::info!(
                nan = f64::NAN,
                inf = f64::INFINITY,
                neg = f64::NEG_INFINITY,
                count = 42,
                yes = true,
                "é/雪😀\0\n\r\t\u{8}\u{c}\"\\"
            );
            tracing::warn!("warning");
            tracing::error!("error");
        });
        for (data, (level, name)) in output.iter().zip([
            (100, "DEBUG"),
            (100, "DEBUG"),
            (200, "INFO"),
            (300, "WARNING"),
            (400, "ERROR"),
        ]) {
            assert_eq!(data["level"], level);
            assert_eq!(data["level_name"], name);
        }
        assert_eq!(output[2]["context"]["nan"], "nan");
        assert_eq!(output[2]["context"]["inf"], "inf");
        assert_eq!(output[2]["context"]["neg"], "-inf");
        assert_eq!(output[2]["context"]["count"], 42);
        assert_eq!(output[2]["context"]["yes"], true);
        let mut data = record();
        data.message = "é/雪😀\0\n\r\t\u{8}\u{c}\"\\".to_owned();
        assert!(
            data.encode()
                .unwrap()
                .starts_with(r#"{"message":"é/雪😀\u0000\n\r\t\b\f\"\\""#)
        );
    }

    #[test]
    fn span_debug_can_reenter_logging_without_holding_a_span_lock() {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            struct Logging;
            impl fmt::Debug for Logging {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    tracing::info!("from debug");
                    f.write_str("rendered")
                }
            }
            let output = capture(|| {
                let span = tracing::info_span!("work", value = tracing::field::Empty);
                let _entered = span.enter();
                span.record("value", tracing::field::debug(Logging));
                tracing::info!("after record");
            });
            sent.send(output).unwrap();
        });
        let output = received.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(output.last().unwrap()["context"]["value"], "rendered");
    }

    #[test]
    fn rust_backtraces_become_innermost_source_frames() {
        let frames = trace_frames(
            "0: app::handler\n    at src/main.rs:12:3\n1: app::main\n    at src/main.rs:2:1\n2: runtime::run",
        );
        assert_eq!(
            frames,
            vec![
                Value::from("src/main.rs:12 in app::handler"),
                Value::from("src/main.rs:2 in app::main"),
                Value::from("runtime::run")
            ]
        );
        assert!(trace_frames("disabled backtrace").is_empty());
        assert_eq!(trace_frames(&"app.rs:10 in handler\n".repeat(101)).len(), 100);
    }
    #[test]
    fn backtrace_frames_preserve_named_native_frames_and_skip_unknown_noise() {
        let frames = trace_frames(
            "stack backtrace:\n  0: native::entry\n  1: <unknown>\n  2: app::handler\n             at C:\\app\\main.rs:42:7\n  3: app::caller\n             at src/main.rs:8\n  4: runtime::run",
        );
        assert_eq!(
            frames,
            serde_json::json!([
                "native::entry",
                "C:\\app\\main.rs:42 in app::handler",
                "src/main.rs:8 in app::caller",
                "runtime::run"
            ])
            .as_array()
            .unwrap()
            .clone()
        );
        use std::fmt::Write as _;
        let mut text = String::new();
        for index in 0..105 {
            writeln!(&mut text, "{index}: frame{index}").unwrap();
        }
        let frames = trace_frames(&text);
        assert_eq!(frames.len(), 100);
        assert_eq!(frames[0], "frame0");
        assert_eq!(frames[99], "frame99");
    }

    #[test]
    fn only_panics_without_a_location_use_the_innermost_source_frame() {
        let output = capture(|| {
            tracing::error!(
                error = "failed",
                r#type = "AppError",
                backtrace = "0: handler\n at app.rs:5:2",
                "error reported"
            );
            tracing::error!(target: "laravel::panic", error = "failed", r#type = "panic", backtrace = "0: native\n1: handler\n at app.rs:5:2", "Uncaught exception");
        });
        assert_eq!(output[0]["context"]["exception"]["file"], "");
        assert_eq!(output[1]["context"]["exception"]["file"], "app.rs:5");
    }

    #[test]
    fn handler_errors_report_os_codes_and_captured_backtrace_frames() {
        use crate::testing::MakesHttpRequests;
        async fn handler_error() -> crate::Result<()> {
            let mut error: crate::Error = anyhow::Error::new(io::Error::from_raw_os_error(2))
                .context("report failed")
                .into();
            // Inject a real captured trace without mutating the process environment.
            error.test_backtrace = Some(std::backtrace::Backtrace::force_capture());
            Err(error)
        }
        let output = capture(|| {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::default())
                .with_routing(|routing, _| {
                    routing.api(|route: &mut crate::routing::Router| {
                        route.get("/error", handler_error);
                        route.get("/io", || async {
                            Err::<(), crate::Error>(io::Error::from_raw_os_error(2).into())
                        });
                    });
                })
                .create();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/error").await.assert_status(500);
                    app.get("/api/io").await.assert_status(500);
                });
            let error = anyhow::Error::new(io::Error::from_raw_os_error(2)).context("typed outer");
            let typed: &(dyn Error + 'static) = error.as_ref();
            tracing::error!(error = typed, "typed error");
            let mut plain = crate::Error::msg(500, "plain error");
            plain.test_backtrace = Some(std::backtrace::Backtrace::disabled());
            crate::report(plain);
        });
        let failures: Vec<_> = output
            .iter()
            .filter(|record| record["context"]["exception"].is_object())
            .collect();
        assert_eq!(failures.len(), 4, "{output:?}");
        for record in failures.iter().take(3) {
            assert_eq!(record["context"]["exception"]["code"], 2);
        }
        assert!(!failures[3]["context"].as_object().unwrap().contains_key("code"));
        assert!(!failures[3]["context"].as_object().unwrap().contains_key("backtrace"));
        assert_eq!(failures[3]["context"]["exception"]["trace"], serde_json::json!([]));
        let exception = &failures[0]["context"]["exception"];
        let frames = exception["trace"].as_array().unwrap();
        assert!(!frames.is_empty());
        assert!(
            frames.iter().any(|frame| {
                let text = frame.as_str().unwrap();
                text.contains("cloud.rs:") && text.contains(" in ") && text.contains("handler_error")
            }),
            "{frames:?}"
        );
        assert!(exception["file"].as_str().unwrap().contains("cloud.rs:"));
        assert_eq!(
            exception["previous"]["message"],
            io::Error::from_raw_os_error(2).to_string()
        );
    }

    #[test]
    fn caught_handler_panics_keep_the_hook_backtrace() {
        use crate::testing::MakesHttpRequests;
        // Each subprocess starts with backtraces enabled before Rust caches the
        // setting; no unsafe environment mutation in this multithreaded test suite.
        if std::env::var_os("OMEGA_PANIC_TRACE_TEST").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "foundation::logging::cloud::tests::caught_handler_panics_keep_the_hook_backtrace",
                    "--nocapture",
                ])
                .env("OMEGA_PANIC_TRACE_TEST", "1")
                .env("RUST_BACKTRACE", "1")
                .env("RUST_LIB_BACKTRACE", "1")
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
        super::super::panic::enable();
        async fn handler_panic() -> &'static str {
            panic!("captured handler failed")
        }
        let output = capture(|| {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::default())
                .with_routing(|routing, _| {
                    routing.api(|route: &mut crate::routing::Router| {
                        route.get("/panic", handler_panic);
                    });
                })
                .create();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/panic").await.assert_status(500);
                });
        });
        let failures: Vec<_> = output
            .iter()
            .filter(|record| record["context"]["exception"].is_object())
            .collect();
        assert_eq!(failures.len(), 1, "{output:?}");
        let exception = &failures[0]["context"]["exception"];
        assert_eq!(exception["class"], "panic");
        assert_eq!(exception["message"], "captured handler failed");
        let location = exception["file"].as_str().unwrap();
        assert!(location.starts_with("src/foundation/logging/cloud.rs:"));
        let location_without_column = location.rsplit_once(':').unwrap().0;
        let frames = exception["trace"].as_array().unwrap();
        assert!(
            frames.iter().filter_map(Value::as_str).any(|frame| {
                frame.split_once(" in ").is_some_and(|(file, symbol)| {
                    file.ends_with(location_without_column) && symbol.contains("handler_panic")
                })
            }),
            "panic location {location} must be the handler's frame: {frames:?}"
        );
        assert!(
            frames.iter().any(|frame| {
                let text = frame.as_str().unwrap();
                text.contains("cloud.rs:") && text.contains(" in ") && text.contains("handler_panic")
            }),
            "{frames:?}"
        );
    }

    #[test]
    fn a_failure_building_an_exception_emits_the_fallback_record() {
        #[derive(Debug)]
        struct BrokenSource;
        impl fmt::Display for BrokenSource {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("broken")
            }
        }
        impl Error for BrokenSource {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                panic!("source failed")
            }
        }
        let output = capture(|| {
            let error: &dyn Error = &BrokenSource;
            tracing::warn!(error, user = 42, "original");
        });
        assert_eq!(output[0]["message"], "log record formatting failed");
        assert_eq!(output[0]["context"], serde_json::json!({}));
        assert_eq!(output[0]["level"], 300);
    }

    #[test]
    fn cloud_channels_keep_all_span_fields_and_platform_values_above_the_channel_level() {
        use crate::config::logging::{LogChannel, LogFormat, Logging};
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let layer = super::super::channel_layer(
            &LogChannel::stderr().level("warn").format(LogFormat::Cloud),
            &Logging::default(),
            writer,
            false,
        );
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            let request = tracing::info_span!(target: "laravel::request", "request", cloud_request_id = "platform-id");
            let _request = request.enter();
            let inner = tracing::info_span!("charge", cents = 500);
            let _inner = inner.enter();
            tracing::info!("skipped");
            tracing::warn!("declined");
        });
        drop(guard);
        let bytes = lines.0.lock().unwrap().clone();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["context"]["cloud_request_id"], "platform-id");
        assert_eq!(data["context"]["cents"], 500);
    }
    #[test]
    fn platform_fields_survive_item_and_character_budgets_and_totals_count_all_user_fields() {
        let output = capture(|| {
            let context = Context::new(crate::context::Shared::empty(), None);
            context.sync_scope(|| {
                for index in 0..1002 {
                    crate::context::add(&format!("field{index}"), index);
                }
                let request =
                    tracing::info_span!(target: "laravel::request", "request", cloud_request_id = "platform-id");
                let _entered = request.enter();
                tracing::error!(error = "failed", r#type = "Example", "error reported");
            });
        });
        assert_eq!(output[0]["context"]["cloud_request_id"], "platform-id");
        assert_eq!(output[0]["context"]["exception"]["message"], "failed");
        assert_eq!(
            output[0]["context"]["..."],
            "Over 1000 items (1005 total), aborting normalization"
        );
    }
    #[test]
    fn the_real_panic_hook_is_one_critical_exception_with_a_location() {
        crate::exceptions::panic::capture_locations();
        super::super::panic::enable();
        let output = capture(|| {
            let _ = catch_unwind(|| panic!("actual hook failure"));
        });
        assert_eq!(output.len(), 1);
        assert_eq!(output[0]["message"], "Uncaught exception");
        assert_eq!(output[0]["level"], 500);
        assert_eq!(output[0]["context"]["exception"]["class"], "panic");
        assert_eq!(output[0]["context"]["exception"]["message"], "actual hook failure");
        assert!(
            output[0]["context"]["exception"]["file"]
                .as_str()
                .unwrap()
                .contains("cloud.rs:")
        );
        assert!(output[0]["context"]["exception"]["trace"].is_array());
    }
    #[test]
    fn application_requests_keep_the_cloud_id_through_handler_and_body_logs() {
        use crate::testing::MakesHttpRequests;
        let output = capture(|| {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::from_iter([("LARAVEL_CLOUD", "1")]))
                .with_routing(|routing, _| {
                    routing.api(|route: &mut crate::routing::Router| {
                        route.get("/logs", || async {
                            tracing::info!("from handler");
                            axum::body::Body::from_stream(futures_util::stream::once(async {
                                tracing::info!("from body");
                                Ok::<_, io::Error>(bytes::Bytes::from_static(b"body"))
                            }))
                        });
                    });
                })
                .create();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/logs")
                        .header("cLoUd-ReQuEsT-Id", "platform-id")
                        .header("X-Request-ID", "user-id")
                        .await
                        .assert_ok();
                });
        });
        let records: Vec<_> = output
            .iter()
            .filter(|record| matches!(record["message"].as_str(), Some("from handler" | "from body")))
            .collect();
        assert_eq!(records.len(), 2);
        for record in records {
            assert_eq!(record["context"]["cloud_request_id"], "platform-id");
            assert_eq!(record["context"]["path"], "/api/logs");
        }
    }
    #[test]
    fn caught_debug_panics_do_not_emit_a_second_record_from_the_panic_hook() {
        crate::exceptions::panic::capture_locations();
        super::super::panic::enable();
        struct Panics;
        impl fmt::Debug for Panics {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("caught by formatter")
            }
        }
        let output = capture(|| tracing::info!(broken = ?Panics, "original event"));
        assert_eq!(output.len(), 1);
        assert_eq!(output[0]["message"], "original event");
        assert!(
            output[0]["context"]["broken"]
                .as_str()
                .unwrap()
                .starts_with("[unprintable ")
        );
        assert!(!is_formatting());
    }

    #[test]
    fn cloud_uses_the_app_environment_snapshot() {
        use crate::testing::MakesHttpRequests;
        let app = crate::Application::configure()
            .with_env(crate::config::Env::from_iter([
                ("LARAVEL_CLOUD", "1"),
                ("APP_ENV", "configured-environment"),
            ]))
            .with_routing(|routing, _| {
                routing.api(|route: &mut crate::routing::Router| {
                    route.get("/log", || async {
                        tracing::info!("configured handler");
                        "ok"
                    });
                });
            })
            .create();
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let layer = super::super::channel_layer(
            &crate::config::logging::LogChannel::stdout(),
            &app.config().logging,
            writer,
            false,
        );
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/log")
                        .header("Cloud-Request-ID", "platform-id")
                        .await
                        .assert_ok();
                });
        });
        drop(guard);
        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        let records: Vec<Value> = output.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(records.len(), 2, "{output}");
        for record in records {
            assert_eq!(record["channel"], "configured-environment");
            assert_eq!(record["context"]["cloud_request_id"], "platform-id");
        }
    }

    #[test]
    fn cloud_channel_and_request_trust_honor_config_overrides() {
        use crate::testing::MakesHttpRequests;
        let app = crate::Application::configure()
            .with_env(crate::config::Env::from_iter([
                ("LARAVEL_CLOUD", "1"),
                ("APP_ENV", "staging"),
            ]))
            .with_config(|config, _| {
                config.app.laravel_cloud = false;
                config.logging.cloud_channel = "payments".to_owned();
            })
            .with_routing(|routing, _| {
                routing.api(|route: &mut crate::routing::Router| {
                    route.get("/log", || async { "ok" });
                });
            })
            .create();
        let lines = Lines::default();
        let (writer, guard) = tracing_appender::non_blocking(lines.clone());
        let layer = super::super::channel_layer(
            &crate::config::logging::LogChannel::stdout(),
            &app.config().logging,
            writer,
            false,
        );
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/log")
                        .header("Cloud-Request-ID", "untrusted")
                        .await
                        .assert_ok();
                });
        });
        drop(guard);
        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        let record: Value = serde_json::from_str(output.trim()).unwrap();
        assert_eq!(record["channel"], "payments");
        assert!(record["context"].get("cloud_request_id").is_none());
    }

    #[test]
    fn handler_body_and_scoped_task_panics_each_emit_one_cloud_record() {
        use crate::testing::MakesHttpRequests;
        use tracing::Instrument;
        crate::exceptions::panic::capture_locations();
        super::super::panic::enable();
        let output = capture(|| {
            let app = Arc::new(
                crate::Application::configure()
                    .with_env(crate::config::Env::from_iter([("LARAVEL_CLOUD", "1")]))
                    .with_routing(|routing, _| {
                        routing.api(|route: &mut crate::routing::Router| {
                            async fn handler_panic() -> &'static str {
                                panic!("handler failed")
                            }
                            route.get("/panic", handler_panic);
                            route.get("/task", || async {
                                let context = Context::current().unwrap();
                                let task = context
                                    .scope(async { panic!("task failed") })
                                    .instrument(tracing::Span::current());
                                assert!(tokio::spawn(task).await.unwrap_err().is_panic());
                                "ok"
                            });
                            route.get("/body", || async {
                                axum::body::Body::from_stream(futures_util::stream::once(async {
                                    panic!("body failed");
                                    #[expect(unreachable_code, reason = "the stream's item type")]
                                    Ok::<_, io::Error>(bytes::Bytes::new())
                                }))
                            });
                        });
                    })
                    .create(),
            );
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    app.get("/api/panic")
                        .header("Cloud-Request-ID", "platform-id")
                        .await
                        .assert_status(500);
                    app.get("/api/task")
                        .header("Cloud-Request-ID", "platform-id")
                        .await
                        .assert_ok();
                    let failure = tokio::spawn(async move {
                        app.get("/api/body").header("Cloud-Request-ID", "platform-id").await;
                    })
                    .await
                    .unwrap_err();
                    assert!(failure.is_panic());
                });
        });
        let failures: Vec<_> = output
            .iter()
            .filter(|record| record["context"]["exception"].is_object())
            .collect();
        assert_eq!(failures.len(), 3, "{output:?}");
        for (record, (message, path)) in failures.iter().zip([
            ("handler failed", "/api/panic"),
            ("task failed", "/api/task"),
            ("body failed", "/api/body"),
        ]) {
            assert_eq!(record["context"]["exception"]["message"], message);
            assert_eq!(record["context"]["cloud_request_id"], "platform-id");
            assert_eq!(record["context"]["path"], path);
        }
    }

    #[test]
    fn a_trace_starts_at_the_code_that_failed_not_at_the_machinery_that_captured_it() {
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();

        let first = trace_frames(&backtrace)[0].as_str().unwrap().to_owned();
        assert!(first.contains("a_trace_starts_at_the_code_that_failed"), "{first}");
        assert!(
            frames(&backtrace, false)[0].as_str().unwrap().contains("std::"),
            "untrimmed it starts inside std"
        );
    }

    #[test]
    fn internal_frames_are_dropped_only_before_the_first_frame_of_the_code() {
        let frames = trace_frames(
            "0: std::panicking::begin_panic_handler\n1: core::panicking::panic_fmt\n2: __rustc::rust_begin_unwind\n3: <anyhow::Error as core::convert::From<E>>::from\n4: app::handler\n             at src/a.rs:3:1\n5: core::ops::function::FnOnce::call_once\n6: app::main",
        );
        assert_eq!(
            frames,
            serde_json::json!([
                "src/a.rs:3 in app::handler",
                "core::ops::function::FnOnce::call_once",
                "app::main"
            ])
            .as_array()
            .unwrap()
            .clone()
        );
        // A trace that is all machinery is kept whole rather than shown empty.
        assert_eq!(
            trace_frames("0: std::panicking::begin_panic_handler\n1: core::panicking::panic_fmt").len(),
            2
        );
    }

    #[test]
    fn internal_frames_are_recognized_by_their_files_when_inlining_leaves_bare_names() {
        let frames = trace_frames(
            "0: from<app::X>\n             at /usr/local/cargo/registry/src/index.crates.io-1/anyhow-1.0.104/src/backtrace.rs:10:5\n1: into<app::X, anyhow::Error>\n             at /rustc/48a229/library/core/src/convert/mod.rs:780:9\n2: from_error<app::X>\n             at ./omega/laravel-omega/src/error.rs:92:14\n3: {closure#0}\n             at ./omega/laravel-omega/src/exceptions/panic.rs:51:9\n4: handler\n             at src/http/handlers/logs.rs:122:5\n5: poll\n             at /usr/local/cargo/registry/src/index.crates.io-1/futures-util-0.3/src/map.rs:1:1",
        );
        assert_eq!(
            frames,
            serde_json::json!([
                "src/http/handlers/logs.rs:122 in handler",
                "/usr/local/cargo/registry/src/index.crates.io-1/futures-util-0.3/src/map.rs:1 in poll"
            ])
            .as_array()
            .unwrap()
            .clone()
        );
    }
}

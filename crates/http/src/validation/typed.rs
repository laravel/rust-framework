use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::num::{Saturating, Wrapping};

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};
use serde_json::Value;

use super::messages::Message;
use super::{InvalidInput, Sometimes};
use crate::http::input::{InputObject, InputValue};

const MAX_ERRORS: usize = 1000;
const MAX_READINGS: usize = 256;

/// Why a field failed typed decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeFailure {
    /// The field was missing or `null` for a non-optional type.
    MissingOrNull,
    /// The submitted value couldn't decode into the field's Rust type.
    TypeMismatch,
}

/// One decoding failure recorded before presentation (`label` / `invalid`) is applied.
#[derive(Clone, Debug)]
pub struct DecodeError {
    pub path: Vec<String>,
    pub message: Message,
    pub kind: DecodeFailure,
}

impl DecodeError {
    pub fn key(&self) -> String {
        key(&self.path)
    }
}

/// The result of decoding request or query input before running validation rules.
#[derive(Debug)]
pub struct DecodeOutcome<T> {
    /// The decoded `T`, including when sibling fields failed and were recovered via placeholders.
    pub value: Option<T>,
    /// Unformatted decode errors in discovery order.
    pub errors: Vec<DecodeError>,
    /// Dotted paths that failed decoding, so rules skip placeholder values at those paths.
    pub failed_paths: HashMap<String, DecodeFailure>,
    /// Input-tree paths where `Password` was encountered during decoding.
    pub passwords: Vec<Vec<String>>,
}

/// The most values read, over every reading. Each reading reads the input
/// again, so a large input missing many fields would otherwise be read
/// hundreds of times. Past this limit, the fields found so far are reported. An
/// input of up to 1,024 values is never cut short.
const MAX_VALUES_READ: usize = MAX_READINGS * 1024;

/// The text a placeholder offers in place of a value that failed, one per reading. Serde reports
/// only a struct's first missing field, so a placeholder must decode for the fields after it to be
/// read. The empty text suits most types, and the rest are zero values of common types that parse
/// text: numbers and decimals, dates, timestamps, times, UUIDs, ULIDs, IP addresses, and spans. The
/// field's own error is already recorded, so a placeholder never makes input valid...
const PLACEHOLDER_TEXT: [&str; 11] = [
    "",
    "0",
    "1970-01-01",
    "1970-01-01T00:00:00Z",
    "00:00:00",
    "1970-01-01T00:00:00",
    "00000000-0000-0000-0000-000000000000",
    "00000000000000000000000000",
    "0.0.0.0",
    "::",
    "PT0S",
];

pub fn deserialize_input<T: DeserializeOwned>(input: &InputObject) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &default_message).0
}

pub fn deserialize_input_passwords<T: DeserializeOwned>(
    input: &InputObject,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Object(input), &default_message)
}

pub fn deserialize<T: DeserializeOwned>(value: &InputValue) -> Result<T, InvalidInput> {
    read(Slot::Value(value), &default_message).0
}

pub fn deserialize_passwords<T: DeserializeOwned>(value: &InputValue) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Value(value), &default_message)
}

pub fn deserialize_value<T: DeserializeOwned>(value: &InputValue) -> Result<T, Message> {
    let outcome = decode_slot::<T>(Slot::Value(value));
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return Ok(value);
    }
    Err(outcome
        .errors
        .into_iter()
        .next()
        .map_or_else(|| Message::rule("invalid"), |error| error.message))
}

pub fn deserialize_value_with_passwords<T: DeserializeOwned>(
    value: &InputValue,
) -> (Result<T, Message>, Vec<Vec<String>>) {
    let outcome = decode_slot::<T>(Slot::Value(value));
    let passwords = outcome.passwords;
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), passwords);
    }
    let error = outcome
        .errors
        .into_iter()
        .next()
        .map_or_else(|| Message::rule("invalid"), |error| error.message);
    (Err(error), passwords)
}

pub fn decode_for_validation<T: DeserializeOwned>(input: &InputObject) -> DecodeOutcome<T> {
    decode_slot(Slot::Object(input))
}

pub fn deserialize_key<K: DeserializeOwned>(key: &str) -> Result<K, Failure> {
    crate::numeric::without_private_number_map(|| {
        if is_ulid_target::<K>() && !super::text::ulid(key) {
            return Err(Failure::new(Kind::Invalid));
        }
        if is_decimal_target::<K>() && crate::numeric::validate_decimal_text(key).is_err() {
            return Err(Failure::new(Kind::Invalid));
        }
        K::deserialize(Key(key))
    })
}

fn default_message(path: &[String], message: &Message) -> String {
    message.default_message(&key(path))
}

fn is_wrapped_target<T>(target: &str) -> bool {
    fn peel_prefix<'a>(name: &'a str, wrapper_example: &str) -> Option<&'a str> {
        let open = wrapper_example.find('<')?;
        let prefix = &wrapper_example[..=open];
        let inner = name.strip_prefix(prefix)?.strip_suffix('>')?;
        if let Some((_, rest)) = inner.split_once(',')
            && inner.trim_start().starts_with('\'')
        {
            return Some(rest.trim());
        }
        Some(inner.trim())
    }

    let mut name = std::any::type_name::<T>();
    loop {
        if name == target {
            return true;
        }
        if let Some(inner) = peel_prefix(name, std::any::type_name::<std::marker::PhantomData<()>>())
            .or_else(|| peel_prefix(name, std::any::type_name::<Option<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Box<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Arc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::rc::Rc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Cell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<RefCell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Mutex<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::RwLock<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Wrapping<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Saturating<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::borrow::Cow<'static, ()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Sometimes<()>>()))
        {
            name = inner;
            continue;
        }
        return false;
    }
}

fn is_ulid_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<ulid::Ulid>())
}

fn is_decimal_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::numeric::Decimal>())
        || is_wrapped_target::<T>(crate::numeric::bigdecimal_type_name())
}

fn is_password_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::hash::Password>())
}

fn is_decimal_output<T>() -> bool {
    let name = std::any::type_name::<T>();
    name == std::any::type_name::<crate::numeric::Decimal>() || name == crate::numeric::bigdecimal_type_name()
}

fn check_ulid_slot(slot: Slot<'_>) -> Result<(), Failure> {
    if let Slot::Value(InputValue::String(text)) = slot
        && !super::text::ulid(text)
    {
        return Err(Failure::new(Kind::Invalid));
    }
    Ok(())
}

fn check_decimal_slot(slot: Slot<'_>) -> Result<(), Failure> {
    match slot {
        Slot::Value(InputValue::String(text)) if crate::numeric::validate_decimal_text(text).is_err() => {
            Err(Failure::new(Kind::Invalid))
        }
        Slot::Value(InputValue::Number(number)) if crate::numeric::validate_decimal_text(number.as_str()).is_err() => {
            Err(Failure::new(Kind::Invalid))
        }
        _ => Ok(()),
    }
}

fn read<T: DeserializeOwned>(
    slot: Slot<'_>,
    format: &dyn Fn(&[String], &Message) -> String,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    let outcome = decode_slot::<T>(slot);
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), outcome.passwords);
    }
    let mut invalid = InvalidInput::new();
    for error in outcome.errors {
        if invalid.is_full() {
            break;
        }
        let field = key(&error.path);
        invalid.add(field, format(&error.path, &error.message));
    }
    (Err(invalid), outcome.passwords)
}

fn decode_slot<T: DeserializeOwned>(slot: Slot<'_>) -> DecodeOutcome<T> {
    let mut value = None;
    let (completed, errors, failed_paths, passwords) = crate::numeric::without_private_number_map(|| {
        read_with(slot, &mut |input, probe| {
            if is_ulid_target::<T>() {
                check_ulid_slot(input.slot)?;
            }
            if is_decimal_target::<T>() {
                check_decimal_slot(input.slot)?;
            }
            let decoded = T::deserialize(input)?;
            if !probe {
                value = Some(decoded);
            }
            Ok(())
        })
    });

    DecodeOutcome {
        value: completed
            .then(|| value.unwrap_or_else(|| unreachable!("a reading that succeeds deserialized the value"))),
        errors,
        failed_paths,
        passwords,
    }
}

/// Read the input with `deserialize` until a reading succeeds or a failure can't be worked around.
/// It names no type to read, so it compiles once for every type.
fn read_with(
    slot: Slot<'_>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
) -> (bool, Vec<DecodeError>, HashMap<String, DecodeFailure>, Vec<Vec<String>>) {
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let mut password_paths: Vec<Vec<String>> = Vec::new();
    let values_read = Cell::new(0);
    let empty_sentinels = IndexMap::new();

    loop {
        let state = State {
            errors: RefCell::new(Vec::new()),
            error_fields: RefCell::new(HashSet::new()),
            failed_paths: RefCell::new(HashMap::new()),
            served: RefCell::new(None),
            password_paths: RefCell::new(Vec::new()),
            failed: &failed,
            values_read: &values_read,
        };
        let input = Input {
            slot,
            path: Vec::new(),
            input_path: Vec::new(),
            mismatched_ancestor: None,
            state: &state,
        };

        let (reading, report) = crate::hash::track_password_decoding(|| deserialize(input, false));
        record_direct_passwords(state.password_paths.into_inner(), &mut password_paths);
        record_report_passwords(slot, &report, &empty_sentinels, &mut password_paths);

        let failure = match reading {
            Ok(()) => {
                if report.buffered_empty_seen {
                    probe_empty_passwords(slot, deserialize, &mut password_paths);
                }
                // A field read again as a placeholder was never decoded from its input, so
                // buffered passwords inside it (behind a bad enum tag, say) are still unseen...
                if !failed.is_empty() {
                    probe_failed_passwords(slot, deserialize, &mut password_paths);
                }
                return (
                    true,
                    state.errors.into_inner(),
                    state.failed_paths.into_inner(),
                    password_paths,
                );
            }
            Err(mut failure) => {
                if let Kind::UntaggedMismatch(ref enum_name) = failure.kind {
                    let failure_path = failure.path.as_deref().unwrap_or(&[]);
                    let matching_too_long: Vec<&str> = report
                        .buffered_too_long
                        .iter()
                        .filter(|(path, _)| path.as_slice() == failure_path || path.starts_with(failure_path))
                        .map(|(_, value)| value.as_str())
                        .collect();
                    if !matching_too_long.is_empty()
                        && reprobe_password_too_long(
                            slot,
                            failure_path,
                            enum_name,
                            &matching_too_long,
                            &failed,
                            deserialize,
                        )
                    {
                        failure.kind = Kind::PasswordTooLong;
                    }
                }
                failure
            }
        };

        let served = state.served.into_inner();
        let mut errors = state.errors.into_inner();
        let error_fields = state.error_fields.into_inner();
        let mut failed_paths = state.failed_paths.into_inner();
        let skip_immediately = matches!(failure.kind, Kind::Duplicate);
        let (path, message, kind) = failure.resolve();
        let under_skipped = failed
            .iter()
            .any(|(failed, entry)| entry.skip && path.starts_with(failed));
        let can_read_again =
            !path.is_empty() && !under_skipped && failed.len() < MAX_READINGS && values_read.get() < MAX_VALUES_READ;

        match failed.get_mut(&path) {
            None if can_read_again => {
                let (message, kind) = errors
                    .iter()
                    .find(|error| error.path == path)
                    .map_or((message, kind), |error| (error.message.clone(), error.kind));
                failed.insert(
                    path,
                    Failed {
                        message,
                        kind,
                        attempt: 0,
                        skip: skip_immediately,
                    },
                );
            }
            Some(entry) if !entry.skip => {
                let alternatives = served
                    .filter(|(at, _)| *at == path)
                    .map_or(1, |(_, alternatives)| alternatives);
                if entry.attempt + 1 < alternatives && values_read.get() < MAX_VALUES_READ {
                    entry.attempt += 1;
                } else {
                    entry.skip = true;
                }
            }
            entry => {
                let (message, kind) = entry.map_or((message, kind), |entry| (entry.message.clone(), entry.kind));
                let reported = (0..=path.len()).any(|len| error_fields.contains(&key(&path[..len])));
                if !reported && error_fields.len() < MAX_ERRORS {
                    let field_key = key(&path);
                    failed_paths.entry(field_key).or_insert(kind);
                    errors.push(DecodeError { path, message, kind });
                }
                probe_failed_passwords(slot, deserialize, &mut password_paths);
                return (false, errors, failed_paths, password_paths);
            }
        }
    }
}

const MAX_PASSWORD_PROBES: usize = 16;
const MAX_PROBE_VALUES: usize = 4096;
const MAX_PROBE_EVENTS_PER_RUN: usize = 16;

#[derive(Clone)]
enum OwnedSlot {
    Object(InputObject),
    Value(InputValue),
}

impl OwnedSlot {
    fn from_slot(slot: Slot<'_>) -> Option<Self> {
        match slot {
            Slot::Object(map) => Some(Self::Object(map.clone())),
            Slot::Value(value) => Some(Self::Value(value.clone())),
            Slot::Placeholder(_) => None,
        }
    }

    fn as_slot(&self) -> Slot<'_> {
        match self {
            Self::Object(map) => Slot::Object(map),
            Self::Value(value) => Slot::Value(value),
        }
    }

    fn value_at_mut(&mut self, path: &[String]) -> Option<SlotMut<'_>> {
        if path.is_empty() {
            return Some(match self {
                Self::Object(map) => SlotMut::Object(map),
                Self::Value(value) => SlotMut::Value(value),
            });
        }
        let mut current = match self {
            Self::Object(map) => map.get_mut(&path[0])?,
            Self::Value(value) => step_value_mut(value, &path[0])?,
        };
        for segment in &path[1..] {
            current = step_value_mut(current, segment)?;
        }
        Some(SlotMut::Value(current))
    }
}

enum SlotMut<'a> {
    Object(&'a mut InputObject),
    Value(&'a mut InputValue),
}

impl SlotMut<'_> {
    fn as_object_mut(&mut self) -> Option<&mut InputObject> {
        match self {
            Self::Object(map) => Some(map),
            Self::Value(InputValue::Object(map)) => Some(map),
            Self::Value(_) => None,
        }
    }
}

fn step_value_mut<'a>(value: &'a mut InputValue, segment: &str) -> Option<&'a mut InputValue> {
    match value {
        InputValue::Object(map) => map.get_mut(segment),
        InputValue::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get_mut(index)),
        _ => None,
    }
}

fn step_value<'a>(value: &'a InputValue, segment: &str) -> Option<&'a InputValue> {
    match value {
        InputValue::Object(map) => map.get(segment),
        InputValue::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    }
}

fn slot_exceeds_limit(slot: Slot<'_>, limit: usize) -> bool {
    fn walk_value(value: &InputValue, count: &mut usize, limit: usize) -> bool {
        *count += 1;
        if *count > limit {
            return true;
        }
        match value {
            InputValue::Array(items) => items.iter().any(|item| walk_value(item, count, limit)),
            InputValue::Object(map) => walk_object(map, count, limit),
            _ => false,
        }
    }

    fn walk_object(map: &InputObject, count: &mut usize, limit: usize) -> bool {
        *count += 1;
        if *count > limit {
            return true;
        }
        map.values().any(|value| walk_value(value, count, limit))
    }

    let mut count = 0;
    match slot {
        Slot::Object(map) => walk_object(map, &mut count, limit),
        Slot::Value(value) => walk_value(value, &mut count, limit),
        Slot::Placeholder(_) => false,
    }
}

fn push_unique_path(out: &mut Vec<Vec<String>>, path: Vec<String>) {
    if !path.is_empty() && !out.contains(&path) {
        out.push(path);
    }
}

fn record_direct_passwords(paths: Vec<Vec<String>>, out: &mut Vec<Vec<String>>) {
    for path in paths {
        push_unique_path(out, path);
    }
}

fn record_report_passwords(
    slot: Slot<'_>,
    report: &crate::hash::PasswordDecodingReport,
    sentinels: &IndexMap<String, Vec<String>>,
    out: &mut Vec<Vec<String>>,
) {
    let mut matched_prefixes: Vec<Vec<String>> = Vec::new();
    for (prefix, secret) in &report.buffered_values {
        if let Some(exact) = sentinels.get(secret) {
            push_unique_path(out, exact.clone());
            if !prefix.is_empty() && !matched_prefixes.contains(prefix) {
                matched_prefixes.push(prefix.clone());
            }
            continue;
        }
        let before = out.len();
        collect_matching_string_paths_under(slot, prefix, secret, out);
        if out.len() > before && !prefix.is_empty() && !matched_prefixes.contains(prefix) {
            matched_prefixes.push(prefix.clone());
        }
    }
    for path in &report.buffered_paths {
        if !path.is_empty() && !matched_prefixes.contains(path) {
            push_unique_path(out, path.clone());
        }
    }
}

fn collect_matching_string_paths_under(slot: Slot<'_>, prefix: &[String], secret: &str, out: &mut Vec<Vec<String>>) {
    fn walk_value(value: &InputValue, secret: &str, segments: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            InputValue::String(text) => {
                if !segments.is_empty() && text == secret && !out.contains(segments) {
                    out.push(segments.clone());
                }
            }
            InputValue::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    segments.push(index.to_string());
                    walk_value(item, secret, segments, out);
                    segments.pop();
                }
            }
            InputValue::Object(map) => walk_object(map, secret, segments, out),
            InputValue::Null | InputValue::Bool(_) | InputValue::Number(_) | InputValue::File(_) => {}
        }
    }

    fn walk_object(map: &InputObject, secret: &str, segments: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        for (key, value) in map {
            segments.push(key.clone());
            walk_value(value, secret, segments, out);
            segments.pop();
        }
    }

    if prefix.is_empty() {
        let mut segments = Vec::new();
        match slot {
            Slot::Object(map) => walk_object(map, secret, &mut segments, out),
            Slot::Value(value) => walk_value(value, secret, &mut segments, out),
            Slot::Placeholder(_) => {}
        }
        return;
    }

    let target = match slot {
        Slot::Object(map) => map.get(&prefix[0]).and_then(|mut current| {
            for segment in &prefix[1..] {
                current = step_value(current, segment)?;
            }
            Some(current)
        }),
        Slot::Value(value) => prefix
            .iter()
            .try_fold(value, |current, segment| step_value(current, segment)),
        Slot::Placeholder(_) => None,
    };

    if let Some(value) = target {
        let mut segments = prefix.to_vec();
        walk_value(value, secret, &mut segments, out);
    }
}

/// Verifies that an `UntaggedMismatch` at `failure_path` was genuinely caused by a buffered
/// over-length `Password` rather than an earlier recovered sibling untagged enum.
fn reprobe_password_too_long(
    slot: Slot<'_>,
    failure_path: &[String],
    enum_name: &str,
    too_long_values: &[&str],
    failed: &IndexMap<Vec<String>, Failed>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
) -> bool {
    fn shorten_value(value: &mut InputValue, targets: &[&str]) -> bool {
        match value {
            InputValue::String(text) if targets.contains(&text.as_str()) => {
                *text = "x".to_owned();
                true
            }
            InputValue::Array(items) => items
                .iter_mut()
                .fold(false, |changed, item| shorten_value(item, targets) | changed),
            InputValue::Object(map) => shorten_object(map, targets),
            _ => false,
        }
    }

    fn shorten_object(map: &mut InputObject, targets: &[&str]) -> bool {
        map.values_mut()
            .fold(false, |changed, value| shorten_value(value, targets) | changed)
    }

    if slot_exceeds_limit(slot, MAX_PROBE_VALUES) {
        return false;
    }
    let Some(mut cloned) = OwnedSlot::from_slot(slot) else {
        return false;
    };
    let changed = match cloned.value_at_mut(failure_path) {
        Some(SlotMut::Object(map)) => shorten_object(map, too_long_values),
        Some(SlotMut::Value(value)) => shorten_value(value, too_long_values),
        None => false,
    };
    if !changed {
        return false;
    }

    let values_read = Cell::new(0);
    let state = State {
        errors: RefCell::new(Vec::new()),
        error_fields: RefCell::new(HashSet::new()),
        failed_paths: RefCell::new(HashMap::new()),
        served: RefCell::new(None),
        password_paths: RefCell::new(Vec::new()),
        failed,
        values_read: &values_read,
    };
    let input = Input {
        slot: cloned.as_slot(),
        path: Vec::new(),
        input_path: Vec::new(),
        mismatched_ancestor: None,
        state: &state,
    };
    let (result, _) = crate::hash::track_password_decoding(|| deserialize(input, true));
    match result {
        Ok(()) => true,
        Err(reprobe) => {
            let reprobe_path = reprobe.path.as_deref().unwrap_or(&[]);
            reprobe_path != failure_path
                || !matches!(&reprobe.kind, Kind::UntaggedMismatch(other) if other == enum_name)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProbeExpected {
    Password,
    String,
    Integer,
    Float,
    Bool,
    Seq,
    Map,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProbeUnexpected {
    Null,
    Bool(bool),
    Number,
    String(String),
    Seq,
    Map,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProbeEvent {
    Missing {
        path: Vec<String>,
        field: &'static str,
    },
    InvalidType {
        path: Vec<String>,
        unexpected: ProbeUnexpected,
        expected: ProbeExpected,
    },
    /// An enum tag naming no variant, or a tag the probe patched in for a missing one.
    UnknownVariant {
        path: Vec<String>,
        variant: String,
        expected: &'static [&'static str],
    },
}

thread_local! {
    static PROBE_EVENTS: RefCell<Option<Vec<ProbeEvent>>> = const { RefCell::new(None) };
}

struct ProbeEventsGuard(Option<Vec<ProbeEvent>>);

impl Drop for ProbeEventsGuard {
    fn drop(&mut self) {
        PROBE_EVENTS.with(|cell| {
            *cell.borrow_mut() = self.0.take();
        });
    }
}

fn record_probe_event(event: ProbeEvent) {
    PROBE_EVENTS.with(|cell| {
        if let Some(events) = cell.borrow_mut().as_mut()
            && events.len() < MAX_PROBE_EVENTS_PER_RUN
            && !events.contains(&event)
        {
            events.push(event);
        }
    });
}

fn with_probe_events<T>(run: impl FnOnce() -> T) -> (T, Vec<ProbeEvent>) {
    let previous = PROBE_EVENTS.with(|cell| cell.borrow_mut().replace(Vec::new()));
    let guard = ProbeEventsGuard(previous);
    let result = run();
    let events = PROBE_EVENTS.with(|cell| cell.borrow_mut().as_mut().map(std::mem::take).unwrap_or_default());
    drop(guard);
    (result, events)
}

fn classify_expected(expected: &dyn de::Expected) -> ProbeExpected {
    let text = expected.to_string();
    if text == "a password string" {
        return ProbeExpected::Password;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("string") || lower.contains("str") || lower.contains("character") || lower.contains("char") {
        ProbeExpected::String
    } else if lower.contains("bool") {
        ProbeExpected::Bool
    } else if lower.contains("float") || lower.contains("f32") || lower.contains("f64") {
        ProbeExpected::Float
    } else if lower.contains("integer")
        || lower.contains("i8")
        || lower.contains("i16")
        || lower.contains("i32")
        || lower.contains("i64")
        || lower.contains("i128")
        || lower.contains("u8")
        || lower.contains("u16")
        || lower.contains("u32")
        || lower.contains("u64")
        || lower.contains("u128")
        || lower.contains("usize")
        || lower.contains("isize")
    {
        ProbeExpected::Integer
    } else if lower.contains("sequence") || lower.contains("tuple") || lower.contains("array") {
        ProbeExpected::Seq
    } else if lower.contains("map") || lower.contains("struct") {
        ProbeExpected::Map
    } else {
        ProbeExpected::Other
    }
}

fn classify_unexpected(unexpected: de::Unexpected<'_>) -> ProbeUnexpected {
    match unexpected {
        de::Unexpected::Unit | de::Unexpected::Option => ProbeUnexpected::Null,
        de::Unexpected::Bool(value) => ProbeUnexpected::Bool(value),
        de::Unexpected::Signed(_) | de::Unexpected::Unsigned(_) | de::Unexpected::Float(_) => ProbeUnexpected::Number,
        de::Unexpected::Str(text) => ProbeUnexpected::String(text.to_owned()),
        de::Unexpected::Seq => ProbeUnexpected::Seq,
        de::Unexpected::Map => ProbeUnexpected::Map,
        _ => ProbeUnexpected::Other,
    }
}

fn value_matches_unexpected(value: &InputValue, unexpected: &ProbeUnexpected) -> bool {
    match (value, unexpected) {
        (InputValue::Null, ProbeUnexpected::Null) => true,
        (InputValue::Bool(actual), ProbeUnexpected::Bool(expected)) => actual == expected,
        (InputValue::Number(_), ProbeUnexpected::Number) => true,
        (InputValue::String(actual), ProbeUnexpected::String(expected)) => actual == expected,
        (InputValue::Array(_), ProbeUnexpected::Seq) => true,
        (InputValue::Object(_), ProbeUnexpected::Map) => true,
        _ => false,
    }
}

fn make_sentinel(path: Vec<String>, sentinels: &mut IndexMap<String, Vec<String>>, next_id: &mut usize) -> String {
    let sentinel = format!("__laravel_pw_probe_{}__", *next_id);
    *next_id += 1;
    sentinels.insert(sentinel.clone(), path);
    sentinel
}

fn dummy_value_for(
    expected: &ProbeExpected,
    path: Vec<String>,
    sentinels: &mut IndexMap<String, Vec<String>>,
    next_id: &mut usize,
) -> InputValue {
    match expected {
        ProbeExpected::Password | ProbeExpected::String | ProbeExpected::Other => {
            InputValue::String(make_sentinel(path, sentinels, next_id))
        }
        ProbeExpected::Integer | ProbeExpected::Float => InputValue::Number(serde_json::Number::from(1)),
        ProbeExpected::Bool => InputValue::Bool(false),
        ProbeExpected::Seq => InputValue::Array(Vec::new()),
        ProbeExpected::Map => InputValue::Object(InputObject::new()),
    }
}

fn run_password_probe(
    candidate: &OwnedSlot,
    sentinels: &IndexMap<String, Vec<String>>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
    out: &mut Vec<Vec<String>>,
) -> (bool, Vec<ProbeEvent>) {
    let empty_failed = IndexMap::new();
    let values_read = Cell::new(0);
    let state = State {
        errors: RefCell::new(Vec::new()),
        error_fields: RefCell::new(HashSet::new()),
        failed_paths: RefCell::new(HashMap::new()),
        served: RefCell::new(None),
        password_paths: RefCell::new(Vec::new()),
        failed: &empty_failed,
        values_read: &values_read,
    };
    let input = Input {
        slot: candidate.as_slot(),
        path: Vec::new(),
        input_path: Vec::new(),
        mismatched_ancestor: None,
        state: &state,
    };
    let ((_, report), events) = with_probe_events(|| crate::hash::track_password_decoding(|| deserialize(input, true)));
    record_direct_passwords(state.password_paths.into_inner(), out);
    record_report_passwords(candidate.as_slot(), &report, sentinels, out);
    (report.buffered_empty_seen, events)
}

/// Replaces every empty string in `slot` with a unique sentinel and runs a single probe reading so
/// buffered `Password` fields submitted as `""` are located accurately for confirmation scrubbing.
fn probe_empty_passwords(
    slot: Slot<'_>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
    out: &mut Vec<Vec<String>>,
) {
    if slot_exceeds_limit(slot, MAX_PROBE_VALUES) {
        return;
    }
    let Some(mut cloned) = OwnedSlot::from_slot(slot) else {
        return;
    };
    let mut sentinels = IndexMap::new();
    let mut next_id = 0;
    if replace_empty_strings(&mut cloned, &mut sentinels, &mut next_id) {
        run_password_probe(&cloned, &sentinels, deserialize, out);
    }
}

fn replace_empty_strings(
    slot: &mut OwnedSlot,
    sentinels: &mut IndexMap<String, Vec<String>>,
    next_id: &mut usize,
) -> bool {
    fn walk_value(
        value: &mut InputValue,
        segments: &mut Vec<String>,
        sentinels: &mut IndexMap<String, Vec<String>>,
        next_id: &mut usize,
    ) -> bool {
        match value {
            InputValue::String(text) if text.is_empty() && !segments.is_empty() => {
                *text = make_sentinel(segments.clone(), sentinels, next_id);
                true
            }
            InputValue::Array(items) => {
                let mut changed = false;
                for (index, item) in items.iter_mut().enumerate() {
                    segments.push(index.to_string());
                    changed |= walk_value(item, segments, sentinels, next_id);
                    segments.pop();
                }
                changed
            }
            InputValue::Object(map) => walk_object(map, segments, sentinels, next_id),
            _ => false,
        }
    }

    fn walk_object(
        map: &mut InputObject,
        segments: &mut Vec<String>,
        sentinels: &mut IndexMap<String, Vec<String>>,
        next_id: &mut usize,
    ) -> bool {
        let mut changed = false;
        for (key, value) in map.iter_mut() {
            segments.push(key.clone());
            changed |= walk_value(value, segments, sentinels, next_id);
            segments.pop();
        }
        changed
    }

    let mut segments = Vec::new();
    match slot {
        OwnedSlot::Object(map) => walk_object(map, &mut segments, sentinels, next_id),
        OwnedSlot::Value(value) => walk_value(value, &mut segments, sentinels, next_id),
    }
}

/// On deserialization failure, runs a tightly bounded BFS probe over cloned input trees, patching
/// missing or mistyped sibling fields and null/empty password slots so buffered `Password` fields
/// inside `#[serde(flatten)]`, `#[serde(tag)]`, and `#[serde(untagged)]` still execute and get
/// scrubbed from old input and `Request::Debug`.
fn probe_failed_passwords(
    slot: Slot<'_>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
    out: &mut Vec<Vec<String>>,
) {
    if slot_exceeds_limit(slot, MAX_PROBE_VALUES) {
        return;
    }
    let Some(base) = OwnedSlot::from_slot(slot) else {
        return;
    };

    let mut queue: VecDeque<(OwnedSlot, IndexMap<String, Vec<String>>)> = VecDeque::new();
    queue.push_back((base, IndexMap::new()));
    let mut tried_events: HashSet<ProbeEvent> = HashSet::new();
    let mut next_id = 0;
    let mut runs = 0;

    while let Some((mut candidate, sentinels)) = queue.pop_front() {
        if runs >= MAX_PASSWORD_PROBES {
            break;
        }
        runs += 1;
        let (empty_seen, mut events) = run_password_probe(&candidate, &sentinels, deserialize, out);
        if empty_seen && runs < MAX_PASSWORD_PROBES {
            let mut empty_candidate = candidate.clone();
            let mut empty_sentinels = sentinels.clone();
            if replace_empty_strings(&mut empty_candidate, &mut empty_sentinels, &mut next_id) {
                runs += 1;
                run_password_probe(&empty_candidate, &empty_sentinels, deserialize, out);
            }
        }

        // Prioritize patching mistyped values before fabricating missing fields for other variants...
        events.sort_by_key(|event| match event {
            ProbeEvent::InvalidType {
                expected: ProbeExpected::Password,
                ..
            } => 0,
            ProbeEvent::InvalidType { .. } => 1,
            ProbeEvent::Missing { .. } | ProbeEvent::UnknownVariant { .. } => 2,
        });

        for event in events {
            if !tried_events.insert(event.clone()) {
                continue;
            }
            // Try each variant, so a bad or missing tag still reaches the variants' passwords...
            if let ProbeEvent::UnknownVariant {
                path,
                variant,
                expected,
            } = &event
            {
                match find_variant(&mut candidate, path, variant) {
                    Some(VariantAt::Tag(tag_path)) => {
                        for name in expected.iter().take(MAX_PASSWORD_PROBES) {
                            let mut next_candidate = candidate.clone();
                            if let Some(mut tag) = next_candidate.value_at_mut(&tag_path)
                                && let SlotMut::Value(tag) = &mut tag
                            {
                                **tag = InputValue::String((*name).to_owned());
                                queue.push_back((next_candidate, sentinels.clone()));
                            }
                        }
                    }
                    // Nothing decodes the content under an unknown key, so hide all of it...
                    Some(VariantAt::Key(content_path)) => out.push(content_path),
                    None => {}
                }
                continue;
            }
            let mut next_candidate = candidate.clone();
            let mut next_sentinels = sentinels.clone();
            if apply_probe_patch(&mut next_candidate, &event, &mut next_sentinels, &mut next_id) {
                queue.push_back((next_candidate, next_sentinels));
            }
        }
    }
}

enum VariantAt {
    /// The path of a tag value, for internally and adjacently tagged enums.
    Tag(Vec<String>),
    /// The path of the content under a tag key, for externally tagged enums.
    Key(Vec<String>),
}

/// Finds an unknown enum tag in the object at `path` or the nearest parent that holds it.
fn find_variant(slot: &mut OwnedSlot, path: &[String], variant: &str) -> Option<VariantAt> {
    (0..=path.len()).rev().find_map(|len| {
        let mut target = slot.value_at_mut(&path[..len])?;
        let object = target.as_object_mut()?;
        let at = |key: &str| path[..len].iter().cloned().chain([key.to_owned()]).collect();
        if let Some((key, _)) = object.iter().find(|(_, value)| value.as_str() == Some(variant)) {
            return Some(VariantAt::Tag(at(key)));
        }
        object.contains_key(variant).then(|| VariantAt::Key(at(variant)))
    })
}

fn apply_probe_patch(
    slot: &mut OwnedSlot,
    event: &ProbeEvent,
    sentinels: &mut IndexMap<String, Vec<String>>,
    next_id: &mut usize,
) -> bool {
    match event {
        ProbeEvent::Missing { path, field } => {
            let Some(mut target) = slot.value_at_mut(path) else {
                return false;
            };
            let Some(object) = target.as_object_mut() else {
                return false;
            };
            if object.contains_key(*field) {
                return false;
            }
            let mut field_path = path.clone();
            field_path.push((*field).to_owned());
            let sentinel = make_sentinel(field_path, sentinels, next_id);
            object.insert((*field).to_owned(), InputValue::String(sentinel));
            true
        }
        ProbeEvent::UnknownVariant { .. } => false,
        ProbeEvent::InvalidType {
            path,
            unexpected,
            expected,
        } => {
            let Some(mut target) = slot.value_at_mut(path) else {
                return false;
            };
            if let Some(object) = target.as_object_mut() {
                let mut matching_keys: Vec<String> = object
                    .iter()
                    .filter(|(_, value)| value_matches_unexpected(value, unexpected))
                    .map(|(key, _)| key.clone())
                    .collect();
                if matching_keys.is_empty() {
                    return false;
                }
                if *expected == ProbeExpected::Password {
                    let confirm_keys: Vec<String> = matching_keys
                        .iter()
                        .filter(|key| object.contains_key(&format!("{key}_confirmation")))
                        .cloned()
                        .collect();
                    if !confirm_keys.is_empty() {
                        matching_keys = confirm_keys;
                    }
                }
                let mut patched = false;
                for key in matching_keys.into_iter().take(16) {
                    let mut field_path = path.clone();
                    field_path.push(key.clone());
                    let replacement = dummy_value_for(expected, field_path, sentinels, next_id);
                    if let Some(entry) = object.get_mut(&key) {
                        *entry = replacement;
                        patched = true;
                    }
                }
                return patched;
            }
            if let SlotMut::Value(value) = target
                && value_matches_unexpected(value, unexpected)
            {
                *value = dummy_value_for(expected, path.clone(), sentinels, next_id);
                return true;
            }
            false
        }
    }
}

struct Failed {
    message: Message,
    kind: DecodeFailure,
    /// Which placeholder the next reading offers in place of the value...
    attempt: usize,
    /// Whether the next reading leaves the value out, once no placeholder decodes...
    skip: bool,
}

struct State<'f> {
    errors: RefCell<Vec<DecodeError>>,
    error_fields: RefCell<HashSet<String>>,
    failed_paths: RefCell<HashMap<String, DecodeFailure>>,
    /// The last placeholder a type read, by its path, and how many values it can offer...
    served: RefCell<Option<(Vec<String>, usize)>>,
    /// Input-tree paths where `Password` was deserialized during this reading...
    password_paths: RefCell<Vec<Vec<String>>>,
    failed: &'f IndexMap<Vec<String>, Failed>,
    values_read: &'f Cell<usize>,
}

impl State<'_> {
    fn record(&self, path: &[String], message: &Message, kind: DecodeFailure) {
        let field = key(path);
        self.failed_paths.borrow_mut().entry(field.clone()).or_insert(kind);
        let mut fields = self.error_fields.borrow_mut();
        if !fields.contains(&field) && fields.len() >= MAX_ERRORS {
            return;
        }
        fields.insert(field);
        self.errors.borrow_mut().push(DecodeError {
            path: path.to_vec(),
            message: message.clone(),
            kind,
        });
    }

    fn record_password(&self, path: &[String]) {
        if path.is_empty() {
            return;
        }
        let mut paths = self.password_paths.borrow_mut();
        if !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_vec());
        }
    }

    fn failed(&self, path: &[String]) -> Option<&Failed> {
        self.failed.get(path)
    }
}

fn key(path: &[String]) -> String {
    if path.is_empty() {
        "input".to_owned()
    } else {
        path.join(".")
    }
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Value(&'a InputValue),
    Object(&'a InputObject),
    /// A stand-in for a value that failed, with its attempt: the index into [`PLACEHOLDER_TEXT`]...
    Placeholder(usize),
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Vec<String>,
    /// Exact segment path inside the raw input tree (includes externally tagged enum variant keys)...
    input_path: Vec<String>,
    /// Prefix length of `input_path` whose shape mismatched and fell back to placeholders...
    mismatched_ancestor: Option<usize>,
    state: &'s State<'s>,
}

impl<'a> Input<'a, '_> {
    fn child(&self, segment: impl Into<String>, slot: Slot<'a>) -> Self {
        self.state.values_read.set(self.state.values_read.get() + 1);

        let segment = segment.into();
        let mut path = self.path.clone();
        path.push(segment.clone());
        let mut input_path = self.input_path.clone();
        input_path.push(segment);
        Input {
            slot,
            path,
            input_path,
            mismatched_ancestor: self.mismatched_ancestor,
            state: self.state,
        }
    }

    fn mismatch(&self, message: Message) {
        let (message, kind) = match self.slot {
            Slot::Value(InputValue::Null) => (Message::rule("required"), DecodeFailure::MissingOrNull),
            _ => (message, DecodeFailure::TypeMismatch),
        };
        self.state.record(&self.path, &message, kind);
    }

    fn placeholder(self) -> Self {
        let mismatched_ancestor = self
            .mismatched_ancestor
            .or_else(|| (!matches!(self.slot, Slot::Placeholder(_))).then_some(self.input_path.len()));
        Input {
            slot: Slot::Placeholder(0),
            mismatched_ancestor,
            ..self
        }
    }

    /// Record that this placeholder offers the type one of `alternatives` values...
    fn serve(&self, alternatives: usize) {
        *self.state.served.borrow_mut() = Some((self.path.clone(), alternatives));
    }

    fn at<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|failure| failure.at(&self.path))
    }
}

macro_rules! integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(attempt) => {
                        self.serve(2);
                        Some(Ok(if attempt == 0 { 0 } else { 1 }))
                    }
                    Slot::Value(InputValue::Number(number)) => {
                        number.as_i128()
                            .map(|number| <$kind>::try_from(number).map_err(|_| ()))
                            .or_else(|| number.as_u128().map(|number| <$kind>::try_from(number).map_err(|_| ())))
                    }
                    Slot::Value(InputValue::String(text)) => match text.trim().parse::<$kind>() {
                        Ok(value) => Some(Ok(value)),
                        Err(error) if matches!(
                            error.kind(),
                            std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                        ) => Some(Err(())),
                        Err(_) => None,
                    }
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = match read {
                    Some(Ok(value)) => value,
                    Some(Err(_)) => {
                        self.mismatch(
                            Message::rule("between")
                                .with("min", <$kind>::MIN.to_string())
                                .with("max", <$kind>::MAX.to_string())
                                .implied_by_type(),
                        );
                        0
                    }
                    None => {
                        self.mismatch(Message::rule("integer").implied_by_type());
                        0
                    }
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

macro_rules! float {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(_) => Some(0.0),
                    Slot::Value(InputValue::Number(number)) => number.as_f64(),
                    Slot::Value(InputValue::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = read.unwrap_or_else(|| {
                    self.mismatch(Message::rule("numeric").implied_by_type());
                    0.0
                });
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts, reason = "an `f32` asked for one")]
                let value = value as $kind;
                let value = if value.is_finite() {
                    value
                } else {
                    self.mismatch(Message::rule("finite").implied_by_type());
                    0.0
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Input<'a, '_> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let output = std::any::type_name::<V::Value>();
        let reject_object_for_number = |map: &InputObject| -> Result<(), Failure> {
            // Untrusted maps must never spoof `serde_json::private::Number` for Decimal, Number, or Value...
            if is_decimal_output::<V::Value>()
                || output == std::any::type_name::<serde_json::Number>()
                || (output == std::any::type_name::<Value>()
                    && map.keys().next().map(String::as_str) == Some("$serde_json::private::Number"))
            {
                return Err(Failure::new(Kind::Invalid).at(&self.path));
            }
            Ok(())
        };

        let value = match self.slot {
            Slot::Value(value) => value,
            Slot::Object(map) => {
                reject_object_for_number(map)?;
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
            Slot::Placeholder(_) => return self.at(visitor.visit_unit()),
        };

        let result = match value {
            InputValue::Null => visitor.visit_unit(),
            InputValue::Bool(value) => visitor.visit_bool(*value),
            InputValue::Number(number) => {
                // Decimal's deserialize_any has no exact-number hint, so keep its text out of the float visitor...
                if is_decimal_output::<V::Value>() {
                    if crate::numeric::validate_decimal_text(number.as_str()).is_err() {
                        Err(Failure::new(Kind::Invalid))
                    } else {
                        visitor.visit_str(number.as_str())
                    }
                } else if output == std::any::type_name::<Value>()
                    || output == std::any::type_name::<serde_json::Number>()
                {
                    de::Deserializer::deserialize_any(number, visitor).map_err(de::Error::custom)
                } else if let Some(value) = number.as_u64() {
                    visitor.visit_u64(value)
                } else if let Some(value) = number.as_i64() {
                    visitor.visit_i64(value)
                } else if let Some(value) = number.as_f64().filter(|value| value.is_finite()) {
                    // Untagged enums buffer ordinary numeric tokens, not serde_json's private number map...
                    visitor.visit_f64(value)
                } else {
                    Err(de::Error::custom("JSON number exceeds the finite numeric range"))
                }
            }
            InputValue::File(_) => {
                self.mismatch(Message::rule("invalid"));
                visitor.visit_borrowed_str("")
            }
            InputValue::String(text) => {
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    Err(Failure::new(Kind::Invalid))
                } else {
                    visitor.visit_borrowed_str(text)
                }
            }
            InputValue::Array(items) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                return self.at(visitor.visit_seq(Items::new(&self, items)));
            }
            InputValue::Object(map) => {
                reject_object_for_number(map)?;
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
        };
        self.at(result)
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let read = match self.slot {
            Slot::Placeholder(_) => Some(false),
            Slot::Value(value) => super::presence::parse_bool(value),
            Slot::Object(_) => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("boolean").implied_by_type());
            false
        });
        self.at(visitor.visit_bool(value))
    }

    integer! {
        deserialize_i8 => i8, visit_i8;
        deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32;
        deserialize_i64 => i64, visit_i64;
        deserialize_i128 => i128, visit_i128;
        deserialize_u8 => u8, visit_u8;
        deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32;
        deserialize_u64 => u64, visit_u64;
        deserialize_u128 => u128, visit_u128;
    }

    float! {
        deserialize_f32 => f32, visit_f32;
        deserialize_f64 => f64, visit_f64;
    }

    fn deserialize_char<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let mut chars = match self.slot {
            Slot::Value(InputValue::String(text)) => Some(text.chars()),
            _ => None,
        };
        let read = match chars.as_mut().map(|chars| (chars.next(), chars.next())) {
            Some((Some(char), None)) => Some(char),
            _ if matches!(self.slot, Slot::Placeholder(_)) => Some(' '),
            _ => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("character").implied_by_type());
            ' '
        });
        self.at(visitor.visit_char(value))
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => {
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    return Err(Failure::new(Kind::Invalid).at(&self.path));
                }
                self.at(visitor.visit_borrowed_str(text))
            }
            Slot::Placeholder(attempt) => {
                self.serve(PLACEHOLDER_TEXT.len());
                self.at(visitor.visit_borrowed_str(PLACEHOLDER_TEXT[attempt.min(PLACEHOLDER_TEXT.len() - 1)]))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("string").implied_by_type());
                self.at(visitor.visit_borrowed_str(""))
            }
        }
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => self.at(visitor.visit_borrowed_bytes(text.as_bytes())),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_password_target::<V::Value>() {
            if let Some(ancestor) = self.mismatched_ancestor {
                self.state.record_password(&self.input_path[..ancestor]);
            } else {
                self.state.record_password(&self.input_path);
            }
        }
        if is_ulid_target::<V::Value>() {
            check_ulid_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        if is_decimal_target::<V::Value>() {
            check_decimal_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        match self.slot {
            Slot::Value(InputValue::Null) | Slot::Placeholder(_) => self.at(visitor.visit_none()),
            Slot::Value(_) | Slot::Object(_) => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if !matches!(self.slot, Slot::Value(InputValue::Null) | Slot::Placeholder(_)) {
            self.mismatch(Message::rule("invalid"));
        }
        self.at(visitor.visit_unit())
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        if name == crate::http::upload::UPLOADED_FILE_NEWTYPE {
            return match self.slot {
                Slot::Value(InputValue::File(file)) => self
                    .at(crate::http::upload::with_decoding_file(file.clone(), || {
                        visitor.visit_unit()
                    })),
                Slot::Value(InputValue::Null) => Err(Failure::new(Kind::Required).at(&self.path)),
                _ => Err(Failure::new(Kind::Invalid).at(&self.path)),
            };
        }
        if name == crate::hash::PASSWORD_NEWTYPE {
            if let Some(ancestor) = self.mismatched_ancestor {
                self.state.record_password(&self.input_path[..ancestor]);
            } else {
                self.state.record_password(&self.input_path);
            }
            if let Slot::Value(InputValue::String(text)) = self.slot
                && text.len() > crate::hash::MAX_PASSWORD_BYTES
            {
                self.mismatch(Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()));
            }
            return crate::hash::with_direct_password_decoding(|| visitor.visit_newtype_struct(self));
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Array(items)) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                // Form fields may number entries in any order, so a list follows their indices...
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Items::new(&self, std::iter::empty()))),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Items::new(&placeholder, std::iter::empty())))
            }
        }
    }

    fn deserialize_tuple<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Placeholders::new(&self, len))),
            Slot::Value(InputValue::Array(items)) => {
                if items.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                if map.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Placeholders::new(&placeholder, len)))
            }
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_struct("", &[], visitor)
    }

    fn deserialize_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Object(map)) | Slot::Object(map) => {
                let last_key = Cell::new(None);
                match visitor.visit_map(Fields::new(&self, map, fields, &last_key)) {
                    Ok(value) => Ok(value),
                    Err(failure) if matches!(failure.kind, Kind::Duplicate) => {
                        let path = match last_key.get() {
                            Some(key) => path_of(&self, key),
                            None => self.path.clone(),
                        };
                        Err(failure.at(&path))
                    }
                    Err(failure) => Err(failure.at(&self.path)),
                }
            }
            Slot::Placeholder(_) => {
                let last_key = Cell::new(None);
                self.at(visitor.visit_map(Fields::placeholder(&self, fields, &last_key)))
            }
            Slot::Value(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                let last_key = Cell::new(None);
                placeholder.at(visitor.visit_map(Fields::placeholder(&placeholder, fields, &last_key)))
            }
        }
    }

    fn deserialize_enum<V: Visitor<'a>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        let (variant, content, variant_segment, mismatched_ancestor) = match self.slot {
            Slot::Value(InputValue::String(variant)) => (variant.as_str(), None, None, self.mismatched_ancestor),
            Slot::Value(InputValue::Object(map)) | Slot::Object(map) if map.len() == 1 => {
                let (variant, content) = map.iter().next().expect("one entry");
                (
                    variant.as_str(),
                    Some(Slot::Value(content)),
                    Some(variant.as_str()),
                    self.mismatched_ancestor,
                )
            }
            Slot::Placeholder(_) => (
                variants.first().copied().unwrap_or_default(),
                Some(Slot::Placeholder(0)),
                None,
                self.mismatched_ancestor,
            ),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("invalid"));
                let mismatched = self.mismatched_ancestor.or(Some(self.input_path.len()));
                (
                    variants.first().copied().unwrap_or_default(),
                    Some(Slot::Placeholder(0)),
                    None,
                    mismatched,
                )
            }
        };

        let content = content.map(|slot| {
            let mut input_path = self.input_path.clone();
            if let Some(segment) = variant_segment {
                input_path.push(segment.to_owned());
            }
            Input {
                slot,
                path: self.path.clone(),
                input_path,
                mismatched_ancestor,
                state: self.state,
            }
        });
        self.at(visitor.visit_enum(Variant {
            variant,
            content,
            variant_segment,
        }))
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }
}

struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    items: I,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    const fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
        Self { parent, items }
    }
}

impl<'a, I: Iterator<Item = (String, &'a InputValue)>> de::SeqAccess<'a> for Items<'_, 'a, '_, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        loop {
            let Some((index, item)) = self.items.next() else {
                return Ok(None);
            };

            let child = self.parent.child(&index, Slot::Value(item));
            let child = match self.parent.state.failed(&child.path) {
                Some(failed) => {
                    self.parent.state.record(&child.path, &failed.message, failed.kind);
                    if failed.skip {
                        continue;
                    }
                    Input {
                        slot: Slot::Placeholder(failed.attempt),
                        ..child
                    }
                }
                None => child,
            };
            let path = child.path.clone();
            if is_ulid_target::<T>() {
                check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            if is_decimal_target::<T>() {
                check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            return crate::hash::with_password_decoding_segment(&index, || {
                let result = seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path));
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            });
        }
    }
}

struct Placeholders<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    index: usize,
    len: usize,
}

impl<'p, 'a, 's> Placeholders<'p, 'a, 's> {
    const fn new(parent: &'p Input<'a, 's>, len: usize) -> Self {
        Self { parent, index: 0, len }
    }
}

impl<'a> de::SeqAccess<'a> for Placeholders<'_, 'a, '_> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        if self.index == self.len {
            return Ok(None);
        }
        self.index += 1;
        let child = self.parent.child((self.index - 1).to_string(), Slot::Placeholder(0));
        let path = child.path.clone();
        seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path))
    }
}

/// A map's entries, found one at a time as the visitor asks for them, so a reading that fails
/// early doesn't walk the rest of a large map. Declared fields come first, then the map's others...
struct Fields<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    fields: &'static [&'static str],
    declared: std::slice::Iter<'static, &'static str>,
    source: Source<'a>,
    value: Option<(&'a str, Slot<'a>)>,
    last_key: &'p Cell<Option<&'a str>>,
}

/// What a [`Fields`] reads: a map, with its entries still to read, or a placeholder, which offers
/// only the declared fields...
enum Source<'a> {
    Map(&'a InputObject, indexmap::map::Iter<'a, String, InputValue>),
    Placeholder,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(
        parent: &'p Input<'a, 's>,
        map: &'a InputObject,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Map(map, map.iter()),
            value: None,
            last_key,
        }
    }

    fn placeholder(
        parent: &'p Input<'a, 's>,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Placeholder,
            value: None,
            last_key,
        }
    }

    /// The next entry, with `None` for a value left out of this reading.
    fn next_entry(&mut self) -> Option<(&'a str, Option<Slot<'a>>)> {
        loop {
            let (key, slot) = match (self.declared.next(), &mut self.source) {
                (Some(&field), Source::Map(map, _)) => (field, map.get(field).map(Slot::Value)),
                (Some(&field), Source::Placeholder) => (field, Some(Slot::Placeholder(0))),
                (None, Source::Map(_, others)) => {
                    let fields = self.fields;
                    let (key, value) = others.find(|(key, _)| !fields.contains(&key.as_str()))?;
                    (key.as_str(), Some(Slot::Value(value)))
                }
                (None, Source::Placeholder) => return None,
            };

            match (self.parent.state.failed(&path_of(self.parent, key)), slot) {
                (Some(failed), _) if failed.skip => return Some((key, None)),
                (Some(failed), _) => return Some((key, Some(Slot::Placeholder(failed.attempt)))),
                (None, Some(slot)) => return Some((key, Some(slot))),
                (None, None) => {}
            }
        }
    }
}

fn path_of(parent: &Input<'_, '_>, field: &str) -> Vec<String> {
    let mut path = parent.path.clone();
    path.push(field.to_owned());
    path
}

impl<'a> de::MapAccess<'a> for Fields<'_, 'a, '_> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        let (key, slot) = loop {
            match self.next_entry() {
                None => return Ok(None),
                Some((key, Some(slot))) => break (key, slot),
                Some((key, None)) => {
                    let path = path_of(self.parent, key);
                    if let Some(failed) = self.parent.state.failed(&path)
                        && !matches!(self.parent.slot, Slot::Placeholder(_))
                    {
                        self.parent.state.record(&path, &failed.message, failed.kind);
                    }
                }
            }
        };
        self.last_key.set(Some(key));
        self.value = Some((key, slot));

        if is_ulid_target::<K>() && !super::text::ulid(key) {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }
        if is_decimal_target::<K>() && crate::numeric::validate_decimal_text(key).is_err() {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }

        seed.deserialize(Key(key))
            .map(Some)
            .map_err(|failure| match failure.kind {
                Kind::Unknown(_) => failure.at(&self.parent.path),
                _ => failure.at(&path_of(self.parent, key)),
            })
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let (key, slot) = self.value.take().expect("a key before its value");
        let child = self.parent.child(key, slot);

        // Serde reported this field missing on an earlier reading, and a left-out `Sometimes` field is `Missing`...
        if matches!(self.source, Source::Map(map, _) if !map.contains_key(key)) && is_sometimes::<V::Value>() {
            return seed.deserialize(LeftOut).map_err(|failure| failure.at(&child.path));
        }

        if let Some(failed) = self.parent.state.failed(&child.path)
            && !matches!(self.parent.slot, Slot::Placeholder(_))
        {
            self.parent.state.record(&child.path, &failed.message, failed.kind);
        }
        let path = child.path.clone();
        if is_ulid_target::<V>() {
            check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        if is_decimal_target::<V>() {
            check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        crate::hash::with_password_decoding_segment(key, || {
            let result = seed.deserialize(child).map_err(|failure| failure.at(&path));
            if result.is_ok() {
                crate::hash::clear_buffered_password_too_long();
            }
            result
        })
    }
}

fn is_sometimes<T>() -> bool {
    let sometimes = std::any::type_name::<Sometimes<()>>();
    let generic = sometimes.strip_suffix("()>").expect("a generic type name");
    std::any::type_name::<T>().starts_with(generic)
}

/// The input of a [`Sometimes`] field that the input leaves out, which decodes as `Missing`.
struct LeftOut;

impl<'a> de::Deserializer<'a> for LeftOut {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
        unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

struct Key<'a>(&'a str);

/// Whether `key` is a canonical base-10 integer spelling (no leading `+`, no `-0`, no leading zeros).
fn is_canonical_integer_key(key: &str, signed: bool) -> bool {
    let digits = match key.as_bytes() {
        [b'-', rest @ ..] if signed => {
            if !matches!(rest, [b'1'..=b'9', ..]) {
                return false;
            }
            rest
        }
        bytes => bytes,
    };
    match digits {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

macro_rules! key_integer {
    ($($method:ident => $kind:ty, $visit:ident, $signed:expr;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                if !is_canonical_integer_key(self.0, $signed) {
                    return Err(Failure::new(Kind::Invalid));
                }
                match self.0.parse::<$kind>() {
                    Ok(value) => visitor.$visit(value),
                    Err(_) => Err(Failure::new(Kind::Invalid)),
                }
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Key<'a> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(self.0).is_err() {
            return Err(Failure::new(Kind::Invalid));
        }
        visitor.visit_borrowed_str(self.0)
    }

    key_integer! {
        deserialize_i8 => i8, visit_i8, true;
        deserialize_i16 => i16, visit_i16, true;
        deserialize_i32 => i32, visit_i32, true;
        deserialize_i64 => i64, visit_i64, true;
        deserialize_i128 => i128, visit_i128, true;
        deserialize_u8 => u8, visit_u8, false;
        deserialize_u16 => u16, visit_u16, false;
        deserialize_u32 => u32, visit_u32, false;
        deserialize_u64 => u64, visit_u64, false;
        deserialize_u128 => u128, visit_u128, false;
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool f32 f64 char str string bytes byte_buf option unit unit_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct Variant<'a, 's> {
    variant: &'a str,
    content: Option<Input<'a, 's>>,
    variant_segment: Option<&'a str>,
}

impl<'a, 's> de::EnumAccess<'a> for Variant<'a, 's> {
    type Error = Failure;
    type Variant = Content<'a, 's>;

    fn variant_seed<V: DeserializeSeed<'a>>(self, seed: V) -> Result<(V::Value, Content<'a, 's>), Failure> {
        let variant = seed.deserialize(de::value::StrDeserializer::<Failure>::new(self.variant))?;
        Ok((
            variant,
            Content {
                input: self.content,
                variant_segment: self.variant_segment,
            },
        ))
    }
}

struct Content<'a, 's> {
    input: Option<Input<'a, 's>>,
    variant_segment: Option<&'a str>,
}

impl<'a> de::VariantAccess<'a> for Content<'a, '_> {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        match self.input {
            None
            | Some(Input {
                slot: Slot::Placeholder(_),
                ..
            }) => Ok(()),
            Some(_) => Err(Failure::new(Kind::Invalid)),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, seed: T) -> Result<T::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        if is_ulid_target::<T>() {
            check_ulid_slot(content.slot).map_err(|failure| failure.at(&content.path))?;
        }
        if is_decimal_target::<T>() {
            check_decimal_slot(content.slot).map_err(|failure| failure.at(&content.path))?;
        }
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = seed.deserialize(content);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => seed.deserialize(content),
        }
    }

    fn tuple_variant<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = de::Deserializer::deserialize_tuple(content, len, visitor);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => de::Deserializer::deserialize_tuple(content, len, visitor),
        }
    }

    fn struct_variant<V: Visitor<'a>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = de::Deserializer::deserialize_struct(content, "", fields, visitor);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => de::Deserializer::deserialize_struct(content, "", fields, visitor),
        }
    }
}

#[derive(Debug)]
pub struct Failure {
    path: Option<Vec<String>>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Missing(&'static str),
    Required,
    Unknown(String),
    Selected,
    PasswordTooLong,
    UntaggedMismatch(String),
    Duplicate,
    Invalid,
}

impl Failure {
    const fn new(kind: Kind) -> Self {
        Self { path: None, kind }
    }

    fn at(mut self, path: &[String]) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    fn resolve(self) -> (Vec<String>, Message, DecodeFailure) {
        let mut path = self.path.unwrap_or_default();

        let (message, kind) = match self.kind {
            Kind::Missing(field) => {
                path.push(field.to_owned());
                (Message::rule("required"), DecodeFailure::MissingOrNull)
            }
            Kind::Required => (Message::rule("required"), DecodeFailure::MissingOrNull),
            Kind::Unknown(field) => {
                path.push(field);
                (Message::rule("prohibited"), DecodeFailure::TypeMismatch)
            }
            Kind::Selected => (Message::rule("selected").implied_by_type(), DecodeFailure::TypeMismatch),
            Kind::PasswordTooLong => (
                Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()),
                DecodeFailure::TypeMismatch,
            ),
            Kind::UntaggedMismatch(_) | Kind::Duplicate | Kind::Invalid => {
                (Message::rule("invalid"), DecodeFailure::TypeMismatch)
            }
        };

        (path, message, kind)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Missing(field) => write!(f, "missing field `{field}`"),
            Kind::Required => f.write_str("required value"),
            Kind::Unknown(field) => write!(f, "unknown field `{field}`"),
            Kind::Selected => f.write_str("unknown variant"),
            Kind::PasswordTooLong => f.write_str("password too long"),
            Kind::UntaggedMismatch(_) | Kind::Duplicate | Kind::Invalid => f.write_str("invalid value"),
        }
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    // Hide type-provided messages that may expose submitted values or developer-only details...
    fn custom<T: fmt::Display>(message: T) -> Self {
        if crate::hash::take_just_failed_password_too_long() {
            return Self::new(Kind::PasswordTooLong);
        }
        let text = message.to_string();
        if let Some(enum_name) = text.strip_prefix("data did not match any variant of untagged enum ") {
            return Self::new(Kind::UntaggedMismatch(enum_name.to_owned()));
        }
        Self::new(Kind::Invalid)
    }

    fn invalid_type(unexp: de::Unexpected<'_>, exp: &dyn de::Expected) -> Self {
        record_probe_event(ProbeEvent::InvalidType {
            path: crate::hash::current_password_decoding_path(),
            unexpected: classify_unexpected(unexp),
            expected: classify_expected(exp),
        });
        Self::new(Kind::Invalid)
    }

    fn missing_field(field: &'static str) -> Self {
        record_probe_event(ProbeEvent::Missing {
            path: crate::hash::current_password_decoding_path(),
            field,
        });
        Self::new(Kind::Missing(field))
    }

    fn duplicate_field(_field: &'static str) -> Self {
        Self::new(Kind::Duplicate)
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::new(Kind::Unknown(field.to_owned()))
    }

    fn unknown_variant(variant: &str, expected: &'static [&'static str]) -> Self {
        record_probe_event(ProbeEvent::UnknownVariant {
            path: crate::hash::current_password_decoding_path(),
            variant: variant.to_owned(),
            expected,
        });
        Self::new(Kind::Selected)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    fn read<T: DeserializeOwned>(input: &Value) -> Result<T, InvalidInput> {
        let input = crate::http::input::from_json_map(input.as_object().unwrap().clone());
        deserialize_input(&input)
    }

    fn errors(invalid: &InvalidInput) -> Vec<(&str, &str)> {
        invalid
            .errors()
            .iter()
            .flat_map(|(field, messages)| messages.iter().map(move |message| (field.as_str(), message.as_str())))
            .collect()
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct NewUser {
        name: String,
        age: u8,
    }

    #[test]
    fn values_out_of_the_types_range_say_so() {
        let invalid = read::<NewUser>(&json!({ "name": "Taylor", "age": "300" })).unwrap_err();

        assert_eq!(errors(&invalid), [("age", "The age field must be between 0 and 255.")]);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        Active,
        Archived,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Filter {
        status: Status,
        page: u32,
    }

    #[test]
    fn variants_and_unknown_fields_have_laravels_messages() {
        let invalid = read::<Filter>(&json!({ "status": "deleted", "page": "2", "admin": "1" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("status", "The selected status is invalid."),
                ("admin", "The admin field is prohibited."),
            ]
        );
    }

    #[test]
    fn reading_large_input_again_is_bounded() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Line {
            sku: String,
            quantity: u32,
        }

        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<InputValue> = lines.chain((0..10).map(|_| json!({}))).map(InputValue::from).collect();

        let invalid = deserialize::<Vec<Line>>(&InputValue::Array(lines)).unwrap_err();

        let errors = errors(&invalid);
        assert_eq!(errors[0], ("10000.sku", "The 10000.sku field is required."));
        assert!(errors.len() < 20, "only some missing fields are read again: {errors:?}");
    }

    #[test]
    fn a_value_that_fails_its_type_doesnt_hide_later_missing_fields() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Event {
            starts_on: crate::time::civil::Date,
            address: std::net::IpAddr,
            seats: NonZeroU32,
            title: String,
            remember: bool,
        }

        let invalid =
            read::<Event>(&json!({ "starts_on": "2024-13-01", "address": "nowhere", "seats": "0" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("starts_on", "The starts on field is invalid."),
                ("address", "The address field is invalid."),
                ("seats", "The seats field is invalid."),
                ("title", "The title field is required."),
                ("remember", "The remember field is required."),
            ]
        );
    }

    #[derive(Debug, Deserialize)]
    struct OrderLine {
        #[expect(dead_code, reason = "only decoding is under test")]
        name: String,
    }

    #[derive(Debug, Deserialize)]
    struct BigOrder {
        #[expect(dead_code, reason = "only decoding is under test")]
        items: Vec<OrderLine>,
    }

    #[test]
    fn input_the_type_never_reaches_doesnt_cost_a_reading_each() {
        let mut input = InputObject::new();
        input.insert(
            "items".to_owned(),
            InputValue::Array(vec![InputValue::from(json!({})); MAX_READINGS]),
        );
        input.extend((0..100_000).map(|key| (key.to_string(), InputValue::from(json!(0)))));

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<BigOrder>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let errors = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("each reading reads only the input it reaches");
        assert_eq!(errors, MAX_READINGS);
    }

    #[test]
    fn ulid_target_detects_wrapped_ulids() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        assert!(is_ulid_target::<ulid::Ulid>());
        assert!(is_ulid_target::<PhantomData<ulid::Ulid>>());
        assert!(is_ulid_target::<Option<ulid::Ulid>>());
        assert!(is_ulid_target::<Box<ulid::Ulid>>());
        assert!(is_ulid_target::<Arc<ulid::Ulid>>());
        assert!(is_ulid_target::<Rc<ulid::Ulid>>());
        assert!(is_ulid_target::<Cell<ulid::Ulid>>());
        assert!(is_ulid_target::<RefCell<ulid::Ulid>>());
        assert!(is_ulid_target::<Mutex<ulid::Ulid>>());
        assert!(is_ulid_target::<RwLock<ulid::Ulid>>());
        assert!(is_ulid_target::<Cow<'static, ulid::Ulid>>());
        assert!(is_ulid_target::<Sometimes<ulid::Ulid>>());
        assert!(is_ulid_target::<PhantomData<Option<Box<ulid::Ulid>>>>());
        assert!(is_ulid_target::<PhantomData<Box<ulid::Ulid>>>());
        assert!(!is_ulid_target::<String>());
        assert!(!is_ulid_target::<Option<String>>());
    }

    #[test]
    fn decimal_target_detects_wrapped_decimals() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        use crate::numeric::Decimal;

        assert!(is_decimal_target::<Decimal>());
        assert!(is_decimal_target::<PhantomData<Decimal>>());
        assert!(is_decimal_target::<Option<Decimal>>());
        assert!(is_decimal_target::<Box<Decimal>>());
        assert!(is_decimal_target::<Arc<Decimal>>());
        assert!(is_decimal_target::<Rc<Decimal>>());
        assert!(is_decimal_target::<Cell<Decimal>>());
        assert!(is_decimal_target::<RefCell<Decimal>>());
        assert!(is_decimal_target::<Mutex<Decimal>>());
        assert!(is_decimal_target::<RwLock<Decimal>>());
        assert!(is_decimal_target::<Cow<'static, Decimal>>());
        assert!(is_decimal_target::<Sometimes<Decimal>>());
        assert!(is_decimal_target::<PhantomData<Option<Box<Decimal>>>>());
        assert!(!is_decimal_target::<String>());
        assert!(!is_decimal_target::<Option<String>>());
    }

    #[test]
    fn decimal_index_set_and_index_map_reject_extreme_exponents_without_aborting() {
        use indexmap::{IndexMap, IndexSet};

        use crate::numeric::Decimal;

        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only decoding is under test")]
        struct IndexedDecimals {
            set: IndexSet<Decimal>,
            map: IndexMap<Decimal, String>,
        }

        let payload: Value = serde_json::from_str(
            r#"{"set":["1e9223372036854775807",1e9223372036854775807],"map":{"1e9223372036854775807":"x"}}"#,
        )
        .unwrap();
        let invalid = read::<IndexedDecimals>(&payload).unwrap_err();
        let fields: Vec<&str> = invalid.errors().keys().map(String::as_str).collect();
        assert_eq!(fields, ["set.0", "set.1", "map.1e9223372036854775807"]);
    }

    #[test]
    fn empty_string_buffered_password_discovers_exact_key_without_overwriting_decoded_value() {
        use crate::hash::Password;

        #[derive(Debug, Deserialize)]
        struct Creds {
            secret_pass: Password,
        }

        #[derive(Debug, Deserialize)]
        struct Flat {
            email: String,
            #[serde(flatten)]
            creds: Creds,
        }

        let input = crate::http::input::from_json_map(
            json!({
                "email": "keep@example.com",
                "secret_pass": "",
                "secret_pass_confirmation": "LeakConfirmEmpty!"
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let (decoded, passwords) = deserialize_input_passwords::<Flat>(&input);
        let flat = decoded.expect("empty password string deserializes cleanly");
        assert_eq!(flat.email, "keep@example.com");
        assert_eq!(flat.creds.secret_pass.as_str(), "");
        assert_eq!(passwords, vec![vec!["secret_pass".to_owned()]]);
    }
}

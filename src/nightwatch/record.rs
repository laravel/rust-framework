//! Nightwatch's records, with the keys, types and units its agent accepts.
//! Every record has every key, with empty strings and zeros for values the framework doesn't
//! track, since Nightwatch stores them in columns without nulls.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// The fields every record starts with.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Common<'a> {
    pub(super) v: u8,
    pub(super) t: &'static str,
    pub(super) timestamp: f64,
    pub(super) deploy: &'a str,
    pub(super) server: &'a str,
}

#[derive(Debug, Serialize)]
pub(super) struct Request<'a> {
    #[serde(flatten)]
    pub(super) common: Common<'a>,
    pub(super) _group: String,
    pub(super) trace_id: &'a str,
    pub(super) user: &'a str,
    pub(super) method: &'a str,
    pub(super) url: String,
    pub(super) route_name: &'a str,
    pub(super) route_methods: &'a [String],
    pub(super) route_domain: &'a str,
    pub(super) route_path: &'a str,
    pub(super) route_action: &'a str,
    pub(super) ip: &'a str,
    pub(super) duration: u64,
    pub(super) status_code: u16,
    pub(super) request_size: u64,
    pub(super) response_size: u64,
    #[serde(flatten)]
    pub(super) stages: RequestStages,
    #[serde(flatten)]
    pub(super) counts: Counts,
    pub(super) exception_preview: String,
    pub(super) context: &'a str,
    pub(super) headers: String,
    pub(super) payload: &'static str,
}

/// How long each stage of a request took, in microseconds.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(super) struct RequestStages {
    pub(super) bootstrap: u64,
    pub(super) before_middleware: u64,
    pub(super) action: u64,
    pub(super) render: u64,
    pub(super) after_middleware: u64,
    pub(super) sending: u64,
    pub(super) terminating: u64,
}

/// What happened during an execution. Only failures and logs are counted so far, since
/// they're the only records sent.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(super) struct Counts {
    pub(super) exceptions: u32,
    pub(super) logs: u32,
    pub(super) queries: u32,
    pub(super) lazy_loads: u32,
    pub(super) jobs_queued: u32,
    pub(super) mail: u32,
    pub(super) notifications: u32,
    pub(super) outgoing_requests: u32,
    pub(super) files_read: u32,
    pub(super) files_written: u32,
    pub(super) cache_events: u32,
    pub(super) hydrated_models: u32,
    /// Rust has no portable measure of a process's peak memory.
    pub(super) peak_memory_usage: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct Command<'a> {
    #[serde(flatten)]
    pub(super) common: Common<'a>,
    pub(super) _group: String,
    pub(super) trace_id: &'a str,
    pub(super) class: &'a str,
    pub(super) name: &'a str,
    pub(super) command: &'a str,
    pub(super) exit_code: u8,
    pub(super) duration: u64,
    pub(super) bootstrap: u64,
    pub(super) action: u64,
    pub(super) terminating: u64,
    #[serde(flatten)]
    pub(super) counts: Counts,
    pub(super) exception_preview: String,
    pub(super) context: &'a str,
}

/// Where a record was made: which execution, and how far it had got.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Execution<'a> {
    pub(super) trace_id: &'a str,
    pub(super) execution_source: &'static str,
    pub(super) execution_id: &'a str,
    pub(super) execution_preview: &'a str,
    pub(super) execution_stage: &'static str,
    pub(super) user: &'a str,
}

#[derive(Debug, Serialize)]
pub(super) struct Exception<'a> {
    #[serde(flatten)]
    pub(super) common: Common<'a>,
    pub(super) _group: String,
    #[serde(flatten)]
    pub(super) execution: Execution<'a>,
    pub(super) class: String,
    pub(super) file: String,
    pub(super) line: u32,
    pub(super) message: String,
    pub(super) code: &'static str,
    pub(super) trace: String,
    pub(super) handled: bool,
    pub(super) php_version: &'static str,
    pub(super) laravel_version: &'static str,
}

/// A frame of an exception's `trace`.
#[derive(Debug, Serialize)]
pub(super) struct Frame {
    pub(super) file: String,
    pub(super) source: &'static str,
    pub(super) code: Option<()>,
}

#[derive(Debug, Serialize)]
pub(super) struct Log<'a> {
    #[serde(flatten)]
    pub(super) common: Common<'a>,
    #[serde(flatten)]
    pub(super) execution: Execution<'a>,
    pub(super) level: &'static str,
    pub(super) message: String,
    pub(super) context: String,
    pub(super) extra: String,
}

pub(super) fn to_json(record: &impl Serialize) -> Option<String> {
    serde_json::to_string(record).ok()
}

/// Seconds since the Unix epoch, in whole microseconds, as Nightwatch's timestamps are.
pub(super) fn timestamp(time: SystemTime) -> f64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs() as f64 + f64::from(since.subsec_micros()) / 1_000_000.0
}

/// A duration in microseconds, as Nightwatch's durations are.
pub(super) fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// XXH3's 128-bit hash, as hexadecimal: Nightwatch's `_group` hash.
pub(super) fn xxh128(value: &str) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(value.as_bytes()))
}

/// The most bytes in a short string: a `TINYTEXT`.
pub(super) const TINY_TEXT: usize = 255;
/// The most bytes in a `TEXT`.
pub(super) const TEXT: usize = 65_535;
/// The most bytes in a `MEDIUMTEXT`.
pub(super) const MEDIUM_TEXT: usize = 16_777_215;

/// The string, cut to at most `limit` bytes, at a character's boundary.
pub(super) fn limit(mut value: String, limit: usize) -> String {
    if value.len() > limit {
        let mut end = limit;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
    }
    value
}

/// A redacted header value: its length. An `Authorization` header keeps its scheme, and a
/// `Cookie` header its cookies' names.
pub(super) fn redact_header(name: &str, value: &str) -> String {
    let redacted = |value: &str| format!("[{} bytes redacted]", value.len());

    match name.to_ascii_lowercase().as_str() {
        "authorization" | "proxy-authorization" => match value.split_once(' ') {
            Some((scheme, credentials)) if AUTHORIZATION_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str()) => {
                format!("{scheme} {}", redacted(credentials))
            }
            _ => redacted(value),
        },
        "cookie" => {
            let cookies: Option<Vec<String>> = value
                .split(';')
                .map(|cookie| {
                    let (name, value) = cookie.split_once('=')?;
                    Some(format!("{}={}", name.trim(), redacted(value)))
                })
                .collect();
            cookies.map_or_else(|| redacted(value), |cookies| cookies.join("; "))
        }
        _ => redacted(value),
    }
}

/// The schemes an `Authorization` header keeps.
const AUTHORIZATION_SCHEMES: [&str; 14] = [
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_xxh128_as_hexadecimal() {
        // The hashes Nightwatch groups records by...
        assert_eq!(xxh128(""), "99aa06d3014798d86001c324468d497f");
        assert_eq!(xxh128("abc"), "06b05ab6733a618578af5f94892f3950");
    }

    #[test]
    fn timestamps_are_seconds_with_microseconds() {
        let time = UNIX_EPOCH + Duration::from_micros(1_700_000_000_123_456);
        assert_eq!(serde_json::to_string(&timestamp(time)).unwrap(), "1700000000.123456");
        assert_eq!(
            serde_json::to_string(&timestamp(UNIX_EPOCH + Duration::from_secs(5))).unwrap(),
            "5.0"
        );
    }

    #[test]
    fn headers_are_redacted_to_their_length() {
        assert_eq!(
            redact_header("authorization", "Bearer abc"),
            "Bearer [3 bytes redacted]"
        );
        assert_eq!(redact_header("authorization", "Custom abc"), "[10 bytes redacted]");
        assert_eq!(redact_header("authorization", "abc"), "[3 bytes redacted]");
        assert_eq!(
            redact_header("cookie", "session=abc; theme=dark"),
            "session=[3 bytes redacted]; theme=[4 bytes redacted]"
        );
        assert_eq!(redact_header("cookie", "garbage"), "[7 bytes redacted]");
        assert_eq!(redact_header("x-xsrf-token", "abcd"), "[4 bytes redacted]");
    }
}

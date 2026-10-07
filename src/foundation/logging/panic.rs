//! Panics outside the application's error handling, logged as one record
//! instead of the default hook's lines on standard error.
//!
//! Each of those lines is a log entry of its own on Laravel Cloud. A panic
//! in a request or command is reported by the error handler, with the
//! request's fields, so only panics without an application context, such as
//! a spawned task's, are logged here.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::panic::PanicHookInfo;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::context::Context;

/// What a panic's message, and its backtrace, are cut to, so a huge payload
/// can't make the hook allocate without bound.
const MESSAGE_LIMIT: usize = 8 * 1024;
const BACKTRACE_LIMIT: usize = 32 * 1024;

/// Whether a logger is installed to take over from the default hook.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Take over panic reporting: the application's logger is installed.
pub(super) fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Report a panic from the panic hook. Whether the logger has it: when it
/// doesn't, the hook keeps printing as it did before.
///
/// A panic in the hook aborts the process, so nothing here may panic.
/// (`std::thread::panicking` is always true inside a hook, so it can't tell
/// a panic during unwinding apart.)
pub(crate) fn report(info: &PanicHookInfo<'_>) -> bool {
    if !ENABLED.load(Ordering::Relaxed) {
        return false;
    }

    // A formatter catches user Debug/Display panics and writes its own marker.
    if super::cloud::is_formatting() {
        return true;
    }

    // A panic in a request or command becomes an error, which the error
    // handler reports once, with the request's fields.
    if Context::current().is_none() {
        log(info);
    }
    true
}

fn log(info: &PanicHookInfo<'_>) {
    let message = cut(info.payload_as_str().unwrap_or("Box<dyn Any>"), MESSAGE_LIMIT);
    let location = info.location().map(|location| {
        format!(
            "{}:{}:{}",
            cut(location.file(), MESSAGE_LIMIT),
            location.line(),
            location.column()
        )
    });
    let thread = std::thread::current();
    // The backtrace is only captured when `RUST_BACKTRACE` says so.
    let backtrace = Backtrace::capture();
    let backtrace = (backtrace.status() == BacktraceStatus::Captured).then(|| backtrace.to_string());

    // The fields of an error reported by the error handler, with the
    // severity (a Monolog `CRITICAL`) that tracing's levels have no name for.
    tracing::error!(
        target: "laravel::panic",
        severity = 500,
        error = message,
        r#type = "panic",
        location = location.as_deref(),
        thread = thread.name().unwrap_or("<unnamed>"),
        backtrace = backtrace.as_deref().map(|backtrace| cut(backtrace, BACKTRACE_LIMIT)),
        "Uncaught exception"
    );
}

/// The text, cut to at most this many bytes at a character boundary.
fn cut(text: &str, limit: usize) -> &str {
    let end = (0..=limit.min(text.len()))
        .rev()
        .find(|&end| text.is_char_boundary(end))
        .unwrap_or(0);
    text.get(..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::panic;
    use std::sync::{Arc, Mutex};

    use serde_json::Value;
    use tracing_subscriber::fmt::MakeWriter;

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

    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Self;

        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    /// The records logged while running `function`, in this thread.
    fn records(function: impl FnOnce()) -> Vec<Value> {
        crate::exceptions::panic::capture_locations();
        enable();

        let lines = Lines::default();
        let subscriber = tracing_subscriber::fmt().json().with_writer(lines.clone()).finish();
        tracing::subscriber::with_default(subscriber, function);

        let bytes = lines.0.lock().unwrap();
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_panic_outside_the_application_is_one_critical_record() {
        let records = records(|| {
            let _ = panic::catch_unwind(|| panic!("the task failed"));
        });

        assert_eq!(records.len(), 1, "{records:#?}");
        let fields = &records[0]["fields"];
        assert_eq!(records[0]["level"], "ERROR");
        assert_eq!(fields["message"], "Uncaught exception");
        assert_eq!(fields["severity"], 500);
        assert_eq!(fields["type"], "panic");
        assert_eq!(fields["error"], "the task failed");
        assert!(
            fields["location"]
                .as_str()
                .unwrap()
                .starts_with("src/foundation/logging/panic.rs:")
        );
        assert!(fields["thread"].as_str().is_some());
    }

    #[test]
    fn a_panic_in_the_application_is_left_to_the_error_handler() {
        let context = Context::new(crate::context::Shared::empty(), None);

        let records = records(|| {
            context.sync_scope(|| {
                let _ = panic::catch_unwind(|| panic!("the handler failed"));
            });
        });

        assert!(records.is_empty(), "{records:#?}");
    }

    #[test]
    fn payloads_that_arent_text_are_named() {
        let records = records(|| {
            let _ = panic::catch_unwind(|| panic::panic_any(42));
        });

        assert_eq!(records[0]["fields"]["error"], "Box<dyn Any>");
    }

    #[test]
    fn huge_messages_are_cut() {
        let records = records(|| {
            let _ = panic::catch_unwind(|| panic!("{}", "é".repeat(MESSAGE_LIMIT)));
        });

        let error = records[0]["fields"]["error"].as_str().unwrap();
        assert!(
            error.len() <= MESSAGE_LIMIT && error.len() > MESSAGE_LIMIT - 2,
            "{}",
            error.len()
        );
    }

    #[test]
    fn text_is_cut_at_a_character_boundary() {
        assert_eq!(cut("short", 10), "short");
        assert_eq!(cut("abcdef", 3), "abc");
        assert_eq!(cut("aé", 2), "a");
        assert_eq!(cut("😀", 3), "");
    }
}

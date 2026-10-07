//! Panics outside the application's error handling, logged as one record
//! instead of the default hook's lines on standard error.
//!
//! Each of those lines is a log entry of its own on Laravel Cloud. A panic
//! in a request or command is reported by the error handler, with the
//! request's fields. Other panics, including a body's or spawned task's,
//! are logged here while their context and span are still active.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::panic::PanicHookInfo;
use std::sync::atomic::{AtomicBool, Ordering};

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
    // Without a subscriber nothing would log the panic, so the previous hook keeps it:
    // a test's assertion message, for one.
    if !ENABLED.load(Ordering::Relaxed)
        || tracing::dispatcher::get_default(|dispatch| dispatch.is::<tracing::subscriber::NoSubscriber>())
    {
        return false;
    }

    // A formatter catches user Debug/Display panics and writes its own marker.
    if super::formatting::is_formatting() {
        return true;
    }

    // The catching boundary reports its own panic; context alone doesn't
    // mean a body or spawned task has such a boundary.
    if !crate::exceptions::panic::is_caught() {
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
    use crate::context::Context;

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
    fn a_panic_at_a_reporting_boundary_is_left_to_the_error_handler() {
        let context = Context::new(crate::context::Shared::empty(), None);

        let records = records(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(context.scope(crate::exceptions::panic::catch(async { panic!("the handler failed") })))
                .unwrap_err();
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

    #[test]
    fn scoped_task_panics_are_reported_once() {
        let output = records(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let context = Context::new(crate::context::Shared::empty(), None);
                    context
                        .clone()
                        .scope(crate::exceptions::panic::catch(async {
                            let failure = tokio::spawn(context.scope(async { panic!("scoped task failed") }))
                                .await
                                .unwrap_err();
                            assert!(failure.is_panic());
                        }))
                        .await
                        .unwrap();
                });
        });
        assert_eq!(output.len(), 1, "{output:?}");
        assert_eq!(output[0]["fields"]["error"], "scoped task failed");
    }

    #[test]
    fn streamed_body_panics_are_reported_once() {
        use crate::testing::MakesHttpRequests;
        let output = records(|| {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::default())
                .with_routing(|routing, _| {
                    routing.api(|route: &mut crate::routing::Router| {
                        route.get("/body-panic", || async {
                            axum::body::Body::from_stream(futures_util::stream::once(async {
                                panic!("streamed body failed");
                                #[expect(unreachable_code, reason = "the stream's item type")]
                                Ok::<_, io::Error>(bytes::Bytes::new())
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
                    let failure = tokio::spawn(async move {
                        app.get("/api/body-panic").await;
                    })
                    .await
                    .unwrap_err();
                    assert!(failure.is_panic());
                });
        });
        let failures: Vec<_> = output.iter().filter(|record| record["level"] == "ERROR").collect();
        assert_eq!(failures.len(), 1, "{output:?}");
        assert_eq!(failures[0]["fields"]["error"], "streamed body failed");
        assert_eq!(failures[0]["span"]["path"], "/api/body-panic");
    }

    #[test]
    fn boot_and_command_panics_are_reported_once() {
        use crate::testing::MakesConsoleRequests;
        #[derive(crate::console::clap::Parser)]
        #[command(name = "panic")]
        struct Panics;
        impl crate::console::Command for Panics {
            async fn handle(self, _: &crate::Application, _: &mut crate::console::Console) -> crate::Result<u8> {
                panic!("command failed")
            }
        }
        for boot in [false, true] {
            let output = records(|| {
                let mut builder = crate::Application::configure()
                    .with_env(crate::config::Env::default())
                    .with_commands(|commands, _| {
                        commands.add::<Panics>();
                    });
                if boot {
                    builder = builder.booted(|_| -> () { panic!("boot failed") });
                }
                let app = builder.create();
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        app.command("panic").await.assert_exit_code(1);
                    });
            });
            assert_eq!(output.len(), 1, "{output:?}");
            assert_eq!(output[0]["fields"]["message"], "error reported");
            let error = output[0]["fields"]["error"].as_str().unwrap();
            assert!(
                error.contains(if boot { "boot failed" } else { "command failed" }),
                "{error}"
            );
            assert!(error.contains("src/"), "the panic's location is kept: {error}");
        }
    }
}

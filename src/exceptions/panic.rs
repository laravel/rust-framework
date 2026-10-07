//! Panics, as errors: a handler's or middleware's panic is caught by the
//! nearest error boundary and rendered like any other failure.

use std::any::Any;
use std::backtrace::Backtrace;
use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::sync::Once;

use futures_util::FutureExt;
use http::StatusCode;

use crate::error::Error;

thread_local! {
    /// The latest panic on this thread, before its stack unwinds.
    /// Catching a panic hands over its message but not its location, which
    /// only the panic hook sees.
    static LATEST: RefCell<Option<Panicked>> = const { RefCell::new(None) };
}

pub(crate) struct Panicked {
    location: String,
    message: Option<String>,
    pub(crate) backtrace: Option<String>,
}

tokio::task_local! {
    static CATCHING: ();
}

/// Only a boundary which turns the panic into a reported error suppresses the hook.
pub(crate) fn is_caught() -> bool {
    CATCHING.try_with(|()| ()).is_ok()
}

pub(crate) async fn catch<F: Future>(future: F) -> Result<F::Output, Box<dyn Any + Send>> {
    // Task-local scope is entered for each poll; spawned tasks don't inherit it.
    CATCHING.scope((), AssertUnwindSafe(future).catch_unwind()).await
}

/// Remember where panics happen, keeping whatever the process already does
/// with them, such as printing them, until a logger takes over.
pub(crate) fn capture_locations() {
    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();

        std::panic::set_hook(Box::new(move |info| {
            let backtrace = crate::foundation::format_backtrace(&Backtrace::capture());
            let panicked = Panicked {
                location: info.location().map(ToString::to_string).unwrap_or_default(),
                message: info
                    .payload_as_str()
                    .map(|message| crate::foundation::bounded_message(message).to_owned()),
                backtrace,
            };
            // Reporting can reenter; never invoke logging while holding LATEST.
            let reported = crate::foundation::report_panic(info, panicked.backtrace.as_deref());
            LATEST.with(|latest| *latest.borrow_mut() = Some(panicked));
            if !reported {
                previous(info);
            }
        }));
    });
}

/// The error a caught panic becomes: a `500` whose message says where it
/// happened.
pub(crate) fn into_error(panic: &(dyn Any + Send)) -> Error {
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied());

    // The latest panic on this thread is this one, unless this one skipped
    // the hook, as `resume_unwind` does, and an earlier one was caught where
    // nothing took its location: then their messages differ.
    let captured = LATEST
        .with(|latest| latest.borrow_mut().take())
        .filter(|latest| latest.message.as_deref() == message.map(crate::foundation::bounded_message));
    let location = captured
        .as_ref()
        .map(|latest| latest.location.as_str())
        .filter(|location| !location.is_empty());

    let message = message.unwrap_or("the handler panicked");
    let message = match location {
        Some(location) => format!("Panic at {location}: {message}"),
        None => format!("Panic: {message}"),
    };

    let mut error = Error::msg(StatusCode::INTERNAL_SERVER_ERROR, message).without_location();
    // Even when the hook was skipped, don't log the catch boundary's trace
    // as though it were the panic's stack.
    error.panic = Some(Box::new(captured.unwrap_or(Panicked {
        location: String::new(),
        message: None,
        backtrace: None,
    })));
    error
}

#[cfg(test)]
mod tests {
    use std::panic::{self, AssertUnwindSafe};

    use super::*;

    #[test]
    fn a_panic_that_skipped_the_hook_has_no_location() {
        capture_locations();

        // Caught where nothing takes its location, as a spawned task's
        // panic is by Tokio.
        let _ = panic::catch_unwind(|| panic!("the first"));
        let resumed =
            panic::catch_unwind(AssertUnwindSafe(|| panic::resume_unwind(Box::new("the second")))).unwrap_err();

        assert_eq!(into_error(&*resumed).to_string(), "Panic: the second");
    }

    #[test]
    fn a_panic_has_its_location() {
        capture_locations();

        let panicked = panic::catch_unwind(|| panic!("the handler failed")).unwrap_err();

        let message = into_error(&*panicked).to_string();
        assert!(message.starts_with("Panic at src/exceptions/panic.rs:"), "{message}");
        assert!(message.ends_with(": the handler failed"), "{message}");
    }

    #[test]
    fn a_huge_panic_message_is_bounded_in_the_hook_and_still_has_its_location() {
        capture_locations();
        let huge = "x".repeat(100_000);

        let panicked = panic::catch_unwind(AssertUnwindSafe(|| panic!("{huge}"))).unwrap_err();

        let kept = LATEST.with(|latest| {
            latest
                .borrow()
                .as_ref()
                .and_then(|latest| latest.message.as_ref().map(String::len))
        });
        assert!(kept.unwrap() <= 8 * 1024, "{kept:?}");
        let message = into_error(&*panicked).to_string();
        assert!(message.starts_with("Panic at src/exceptions/panic.rs:"), "{message}");
    }
}

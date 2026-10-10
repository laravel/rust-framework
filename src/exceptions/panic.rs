//! Panics, as errors: a handler's or middleware's panic is caught by the
//! nearest error boundary and rendered like any other failure.

use std::any::Any;
use std::cell::RefCell;
use std::sync::Once;

use http::StatusCode;

use crate::error::Error;

thread_local! {
    /// The latest panic on this thread: where it happened, and its message.
    /// Catching a panic hands over its message but not its location, which
    /// only the panic hook sees.
    static LATEST: RefCell<Option<Panicked>> = const { RefCell::new(None) };
}

struct Panicked {
    location: String,
    message: Option<String>,
}

/// Remember where panics happen, keeping whatever the process already does
/// with them, such as printing them.
pub(crate) fn capture_locations() {
    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();

        std::panic::set_hook(Box::new(move |info| {
            if let Some(location) = info.location() {
                let panicked = Panicked {
                    location: location.to_string(),
                    message: info.payload_as_str().map(str::to_owned),
                };
                LATEST.with(|latest| *latest.borrow_mut() = Some(panicked));
            }
            previous(info);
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

    // Match messages to avoid taking a stale location when resume_unwind bypasses the panic hook...
    let location = LATEST
        .with(|latest| latest.borrow_mut().take())
        .filter(|latest| latest.message.as_deref() == message)
        .map(|latest| latest.location);

    let message = message.unwrap_or("the handler panicked");
    let message = match location {
        Some(location) => format!("Panic at {location}: {message}"),
        None => format!("Panic: {message}"),
    };

    Error::msg(StatusCode::INTERNAL_SERVER_ERROR, message).without_location()
}

#[cfg(test)]
mod tests {
    use std::panic::{self, AssertUnwindSafe};

    use super::*;

    #[test]
    fn a_panic_that_skipped_the_hook_has_no_location() {
        capture_locations();

        // Leave a stale location, as Tokio does when catching a spawned task's panic...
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
}

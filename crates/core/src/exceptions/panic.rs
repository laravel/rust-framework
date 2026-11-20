use std::any::Any;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Once;

use futures_util::FutureExt;
use http::StatusCode;

use crate::error::{Error, Result};

thread_local! {
    /// The latest panic on this thread: where it happened, and its message.
    /// Catching a panic hands over its message but not its location, which
    /// only the panic hook sees.
    static LATEST: RefCell<Option<Panicked>> = const { RefCell::new(None) };

    /// Whether this thread is inside [`catch_quietly`].
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

struct Panicked {
    location: PanicLocation,
    message: Option<String>,
}

#[doc(hidden)]
pub fn capture_locations() {
    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();

        std::panic::set_hook(Box::new(move |info| {
            if let Some(location) = info.location() {
                let panicked = Panicked {
                    location: PanicLocation {
                        file: location.file().to_owned(),
                        line: location.line(),
                        column: location.column(),
                    },
                    message: info.payload_as_str().map(str::to_owned),
                };
                LATEST.with(|latest| *latest.borrow_mut() = Some(panicked));
            }
            if !QUIET.get() {
                previous(info);
            }
        }));
    });
}

/// Runs `fallible`, which reports a failure by panicking, and returns the panic's message.
///
/// The panic isn't printed, because the caller reports the message. The hook is process-wide, but
/// only this thread goes quiet. A panic on another thread in the meantime is still printed.
#[doc(hidden)]
pub fn catch_quietly(fallible: impl FnOnce()) -> Result<(), String> {
    capture_locations();

    QUIET.set(true);
    let result = std::panic::catch_unwind(AssertUnwindSafe(fallible));
    QUIET.set(false);

    result.map_err(|panic| message(&*panic).unwrap_or("it panicked").to_owned())
}

fn message(panic: &(dyn Any + Send)) -> Option<&str> {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
}

/// Runs `future`, turning a panic into an error that points to where it panicked.
#[doc(hidden)]
pub async fn catch<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(future)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(into_error(&*panic)))
}

#[doc(hidden)]
pub fn into_error(panic: &(dyn Any + Send)) -> Error {
    let message = message(panic);

    // Match messages to avoid taking a stale location when resume_unwind bypasses the panic hook...
    let location = LATEST
        .with(|latest| latest.borrow_mut().take())
        .filter(|latest| latest.message.as_deref() == message)
        .map(|latest| latest.location);

    let panic = Panic {
        message: message.unwrap_or("it panicked").to_owned(),
        location,
    };

    Error::new(StatusCode::INTERNAL_SERVER_ERROR, panic).without_location()
}

#[derive(Debug)]
#[doc(hidden)]
pub struct Panic {
    message: String,
    location: Option<PanicLocation>,
}

impl Panic {
    #[doc(hidden)]
    pub const fn location(&self) -> Option<&PanicLocation> {
        self.location.as_ref()
    }
}

impl fmt::Display for Panic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.location {
            Some(location) => write!(f, "panic at {location}: {}", self.message),
            None => write!(f, "panic: {}", self.message),
        }
    }
}

impl std::error::Error for Panic {}

#[derive(Debug)]
#[doc(hidden)]
pub struct PanicLocation {
    #[doc(hidden)]
    pub file: String,
    #[doc(hidden)]
    pub line: u32,
    column: u32,
}

impl fmt::Display for PanicLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{self, AssertUnwindSafe};

    use super::*;

    #[test]
    fn a_panic_that_skipped_the_hook_has_no_location() {
        capture_locations();

        let _ = panic::catch_unwind(|| panic!("the first"));
        let resumed =
            panic::catch_unwind(AssertUnwindSafe(|| panic::resume_unwind(Box::new("the second")))).unwrap_err();

        assert_eq!(into_error(&*resumed).to_string(), "panic: the second");
    }

    #[test]
    fn only_the_catching_thread_is_quiet_and_only_while_it_catches() {
        const CHILD: &str = "OMEGA_TEST_QUIET_PANIC";

        if std::env::var_os(CHILD).is_some() {
            let caught = catch_quietly(|| {
                let _ = std::thread::spawn(|| panic!("on another thread")).join();
                panic!("while catching");
            });
            assert_eq!(caught, Err("while catching".to_owned()));

            let _ = panic::catch_unwind(|| panic!("after catching"));
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "exceptions::panic::tests::only_the_catching_thread_is_quiet_and_only_while_it_catches",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();

        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("on another thread"), "{stderr}");
        assert!(!stderr.contains("while catching"), "{stderr}");
        assert!(stderr.contains("after catching"), "{stderr}");
    }

    #[test]
    fn a_panic_has_its_location() {
        capture_locations();

        let panicked = panic::catch_unwind(|| panic!("the handler failed")).unwrap_err();

        let message = into_error(&*panicked).to_string();
        assert!(message.starts_with("panic at src/exceptions/panic.rs:"), "{message}");
        assert!(message.ends_with(": the handler failed"), "{message}");
    }
}

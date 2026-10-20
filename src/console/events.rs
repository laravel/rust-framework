//! Console lifecycle notifications, dispatched in the invocation's application context.

use std::ffi::OsString;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;

/// The console definition is ready, before command-line parsing.
#[derive(Clone, Debug)]
pub struct ArtisanStarting {
    /// An owned copy of the application's complete command definition.
    pub commands: clap::Command,
}

/// A parsed command is about to execute.
#[derive(Clone, Debug)]
pub struct CommandStarting {
    /// The registered command's canonical name, even when invoked by an alias.
    pub command: String,
    /// The invocation's executable name.
    pub program: OsString,
    /// Original arguments, excluding the executable name.
    pub arguments: Vec<OsString>,
}

/// A command has completed, after its failures have been rendered.
#[derive(Clone, Debug)]
pub struct CommandFinished {
    /// Owned metadata for the invocation that completed.
    pub command: CommandStarting,
    /// The final exit status, including output and handler failures.
    pub exit_code: u8,
}

pub(crate) async fn notify<E: Send + Sync + 'static>(event: impl FnOnce() -> E) {
    let result = AssertUnwindSafe(crate::event::dispatch_observed(event))
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));

    if let Err(error) = result {
        crate::report(error);
    }
}

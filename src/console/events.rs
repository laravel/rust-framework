//! Console lifecycle notifications, dispatched in the invocation's application context.

use std::ffi::OsString;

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

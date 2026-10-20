//! Background observations of logical Redis operations.
use std::time::Duration;

/// A successful command or pipeline, after any safe internal replay.
#[derive(Clone, Debug)]
pub struct CommandExecuted {
    /// The configured connection name.
    pub connection: String,
    /// The command name, or `PIPELINE` for a batch (including transactions).
    pub command: String,
    /// Binary command arguments; pipelines contain their packed RESP payload as one parameter.
    pub parameters: Vec<Vec<u8>>,
    /// Total driver time, including connection setup and replay.
    pub duration: Duration,
}

/// A failed logical operation. Listener failures never change its driver result.
#[derive(Clone, Debug)]
pub struct CommandFailed {
    /// The operation's metadata.
    pub operation: CommandExecuted,
    /// The original transport or server error.
    pub error: crate::redis::client::RedisError,
}

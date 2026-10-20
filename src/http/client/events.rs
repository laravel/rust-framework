//! Owned observations of each outgoing HTTP attempt, including faked attempts.
//!
//! Snapshots contain sensitive request data; redact credentials before logging them.
use super::{ConnectionError, Request, Response};

/// An attempt is about to be sent, after request hooks and defaults.
#[derive(Clone, Debug)]
pub struct RequestSending {
    /// The prepared request. File bodies remain unread and are omitted.
    pub request: Request,
}

/// A response arrived, including responses with unsuccessful HTTP statuses.
#[derive(Clone, Debug)]
pub struct ResponseReceived {
    /// The prepared request.
    pub request: Request,
    /// The response so far. Streaming bodies are not eagerly read.
    pub response: Response,
}

/// A transport failure, including a timeout while sending or reading a buffered body.
///
/// Errors reading a streaming body after it is returned do not emit this event.
#[derive(Clone, Debug)]
pub struct ConnectionFailed {
    /// The prepared request.
    pub request: Request,
    /// The transport error, whose diagnostic URL is redacted.
    pub error: ConnectionError,
}

//! Request IDs: one per request, in its log lines and its response.

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::FromRequestParts;
use http::HeaderMap;
use http::request::Parts;

/// The header a request ID arrives in, and is returned in.
pub const HEADER: &str = "x-request-id";

/// The ID of a request. Every log line written while handling the request
/// carries it, and the response returns it in `X-Request-Id`, so a user's
/// report of a failed request leads straight to its logs.
///
/// A request that arrives with an `X-Request-Id`, such as from a load
/// balancer, keeps it, so the same ID follows the request through every
/// service. Take it as a handler argument, or with [`Request::id`](crate::Request::id).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(Arc<str>);

impl RequestId {
    /// The ID a request arrived with, if it's a reasonable one, or a new one.
    pub(crate) fn of(headers: &HeaderMap) -> Self {
        headers
            .get(HEADER)
            .and_then(|value| value.to_str().ok())
            .filter(|id| is_reasonable(id))
            .map_or_else(Self::generate, |id| Self(id.into()))
    }

    /// A new, random ID: 32 hexadecimal characters.
    fn generate() -> Self {
        let mut bytes = [0_u8; 16];

        // If the operating system can't provide random bytes, a clock-derived ID is still useful...
        if getrandom::fill(&mut bytes).is_err() {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            bytes = nanos.to_be_bytes();
        }

        Self(hex::encode(bytes).into())
    }

    /// The ID.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An ID from a client is written to the logs, so it's only accepted when
/// it can't forge a log line: short, and plain characters only, as Rails does.
fn is_reasonable(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestId {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self::of(&parts.headers)))
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn headers(id: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER, HeaderValue::from_str(id).unwrap());
        headers
    }

    #[test]
    fn new_ids_are_32_hex_characters() {
        let id = RequestId::of(&HeaderMap::new());

        assert_eq!(id.as_str().len(), 32);
        assert!(id.as_str().bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn new_ids_are_unique() {
        assert_ne!(RequestId::of(&HeaderMap::new()), RequestId::of(&HeaderMap::new()));
    }

    #[test]
    fn ids_from_upstream_are_kept() {
        assert_eq!(RequestId::of(&headers("lb-7f3a:42")).as_str(), "lb-7f3a:42");
    }

    #[test]
    fn ids_that_could_forge_log_lines_are_replaced() {
        assert_ne!(RequestId::of(&headers("1 INFO forged")).as_str(), "1 INFO forged");
    }
}

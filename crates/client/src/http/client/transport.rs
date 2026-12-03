use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use super::ConnectionError;

/// Chunks produced by an outbound HTTP transport. Dropping the stream should cancel the body.
pub type TransportBody = BoxStream<'static, Result<Bytes, ConnectionError>>;

/// Sends a prepared in-memory request, returning as soon as response headers are available.
///
/// Laravel owns request preparation, deadlines, retries, hooks, and response decoding.
/// Dropping the returned future should cancel the transport's outstanding request.
pub trait HttpTransport: Send + Sync + 'static {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<TransportBody>, ConnectionError>>;
}

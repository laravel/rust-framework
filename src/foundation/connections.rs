use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// A listener that accepts a connection only while fewer than its limit are open.
///
/// Connections past the limit wait in the operating system's accept queue, where they cost the
/// process no memory, until an open connection closes.
pub(super) struct LimitedListener {
    listener: TcpListener,
    open: Option<Arc<Semaphore>>,
    send_timeout: Option<Duration>,
}

impl LimitedListener {
    /// Accept at most `max` connections at once, or any number when `max` is `0`, and close a
    /// connection whose client takes none of a response for `send_timeout`, unless it's zero.
    pub(super) fn new(listener: TcpListener, max: usize, send_timeout: Duration) -> Self {
        Self {
            listener,
            open: (max > 0).then(|| Arc::new(Semaphore::new(max.min(Semaphore::MAX_PERMITS)))),
            send_timeout: (!send_timeout.is_zero()).then_some(send_timeout),
        }
    }
}

impl Listener for LimitedListener {
    type Io = Connection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Connection, SocketAddr) {
        // The semaphore is never closed, so acquiring only waits...
        let permit = match &self.open {
            Some(open) => Arc::clone(open).acquire_owned().await.ok(),
            None => None,
        };
        let (stream, address) = Listener::accept(&mut self.listener).await;
        // Send each response chunk as soon as it's written, rather than wait to fill a packet...
        let _ = stream.set_nodelay(true);

        (
            Connection {
                stream,
                _permit: permit,
                send_timeout: self.send_timeout,
                stalled: None,
            },
            address,
        )
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// An accepted connection, which frees its place under the limit when hyper drops it, including
/// after an upgrade or a streamed response.
pub(super) struct Connection {
    stream: TcpStream,
    _permit: Option<OwnedSemaphorePermit>,
    send_timeout: Option<Duration>,
    /// Ends the send timeout of a write the client isn't taking.
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Connection {
    /// Returns a write's result, or a `TimedOut` error once the client has taken nothing for the
    /// send timeout, so that hyper drops the connection with its buffers and its place under the
    /// limit.
    fn timed<T>(&mut self, cx: &mut Context<'_>, written: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if written.is_ready() {
            self.stalled = None;
            return written;
        }
        let Some(timeout) = self.send_timeout else {
            return Poll::Pending;
        };
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        ready!(stalled.as_mut().poll(cx));

        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the client stopped reading the response",
        )))
    }
}

impl AsyncRead for Connection {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.timed(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.timed(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accepted_connections_have_nodelay_set() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut listener = LimitedListener::new(listener, 0, Duration::ZERO);

        let _client = TcpStream::connect(address).await.unwrap();
        let (connection, _) = Listener::accept(&mut listener).await;

        assert!(connection.stream.nodelay().unwrap());
    }
}

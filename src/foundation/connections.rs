use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::response::Response;
use axum::serve::Listener;
use futures_util::FutureExt as _;
use http::StatusCode;
use http::header::{CONNECTION, HeaderValue};
use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tower::util::MapResponseLayer;
use tower::{Service as _, ServiceExt};

/// How long a server that hands over waits for its connections to close before it stops as it
/// does on `SIGTERM`, which closes the idle ones.
const HANDOVER: Duration = Duration::from_secs(1);

/// How a server stops.
#[derive(Clone, Copy)]
pub(super) enum Stop {
    /// Stop accepting connections, close the idle ones, and finish the requests in progress.
    Now,
    /// Hand over to a new server that accepts connections on the same socket.
    ///
    /// The server stops accepting connections and asks each client to close its connection after
    /// the response in progress, so the client's next request opens a connection to the new server.
    /// Once the connections close, or after [`HANDOVER`], it stops as it does for [`Stop::Now`].
    /// Closing a connection that a client has just opened, before the server reads its request,
    /// would fail that request, which is why it waits.
    Handover,
}

impl From<()> for Stop {
    fn from((): ()) -> Self {
        Self::Now
    }
}

/// What a server shares with its listener and connections to hand them over.
#[derive(Clone)]
pub(super) struct Handover {
    begun: Arc<watch::Sender<bool>>,
    open: Arc<watch::Sender<usize>>,
}

impl Default for Handover {
    fn default() -> Self {
        Self {
            begun: Arc::new(watch::Sender::new(false)),
            open: Arc::new(watch::Sender::new(0)),
        }
    }
}

impl Handover {
    /// Stop accepting connections, and wait until the open ones close, or [`HANDOVER`] passes.
    pub(super) async fn run(&self) {
        self.begun.send_replace(true);
        let mut open = self.open.subscribe();
        let _ = tokio::time::timeout(HANDOVER, async {
            let _ = open.wait_for(|open| *open == 0).await;
        })
        .await;
    }

    /// Close each connection after its response once the handover begins.
    pub(super) fn layer(&self) -> MapResponseLayer<impl Fn(Response) -> Response + Clone + Send + Sync + 'static> {
        let begun = Arc::clone(&self.begun);
        MapResponseLayer::new(move |mut response: Response| {
            // An upgrade keeps its connection, and a response may already say what happens to it...
            if *begun.borrow()
                && response.status() != StatusCode::SWITCHING_PROTOCOLS
                && !response.headers().contains_key(CONNECTION)
            {
                response
                    .headers_mut()
                    .insert(CONNECTION, HeaderValue::from_static("close"));
            }
            response
        })
    }

    async fn begun(&self) {
        let mut begun = self.begun.subscribe();
        let _ = begun.wait_for(|begun| *begun).await;
    }

    fn open(&self) -> Open {
        self.open.send_modify(|open| *open += 1);
        Open(Arc::clone(&self.open))
    }
}

/// A connection's place in the count of open connections.
struct Open(Arc<watch::Sender<usize>>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}

/// A listener that accepts a connection only while fewer than its limit are open, and stops
/// accepting once a handover begins.
///
/// Connections past the limit wait in the operating system's accept queue, where they cost the
/// process no memory, until an open connection closes.
pub(super) struct LimitedListener {
    listener: TcpListener,
    open: Option<Arc<Semaphore>>,
    handover: Handover,
}

impl LimitedListener {
    /// Accept at most `max` connections at once, or any number when `max` is `0`.
    pub(super) fn new(listener: TcpListener, max: usize, handover: Handover) -> Self {
        Self {
            listener,
            open: (max > 0).then(|| Arc::new(Semaphore::new(max.min(Semaphore::MAX_PERMITS)))),
            handover,
        }
    }

    async fn accept_next(&mut self) -> (Connection, SocketAddr) {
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
                _open: self.handover.open(),
            },
            address,
        )
    }
}

impl Listener for LimitedListener {
    type Io = Connection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Connection, SocketAddr) {
        let handover = self.handover.clone();
        tokio::select! {
            biased;
            // The new server accepts the connections in the queue from now on...
            () = handover.begun() => std::future::pending().await,
            accepted = self.accept_next() => accepted,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// Serve `router` on `listener` until `shutdown` completes, then wait for the open connections to
/// finish their requests.
///
/// A connection that sends no request head within `idle`, or that sits idle between requests for
/// that long, is closed. Pass `None` to wait forever.
pub(super) async fn serve(
    mut listener: LimitedListener,
    router: axum::Router,
    idle: Option<Duration>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let mut make = router.into_make_service_with_connect_info::<SocketAddr>();
    // Only HTTP/1: hyper-util's auto builder reads a connection's first bytes with no time limit...
    let mut builder = http1::Builder::new();
    if let Some(idle) = idle {
        // A huge value would overflow hyper's deadline arithmetic and panic every connection...
        const LONGEST: Duration = Duration::from_secs(365 * 24 * 60 * 60);
        builder.timer(TokioTimer::new()).header_read_timeout(idle.min(LONGEST));
    } else {
        builder.header_read_timeout(None);
    }

    let (signal_tx, signal_rx) = watch::channel(());
    tokio::spawn(async move {
        shutdown.await;
        drop(signal_rx);
    });
    let (close_tx, close_rx) = watch::channel(());

    loop {
        let (io, address) = tokio::select! {
            connection = listener.accept() => connection,
            () = signal_tx.closed() => break,
        };

        ServiceExt::<SocketAddr>::ready(&mut make)
            .await
            .unwrap_or_else(|never| match never {});
        let service = make
            .call(address)
            .await
            .unwrap_or_else(|never| match never {})
            .map_request(|request: Request<Incoming>| request.map(Body::new));
        let service = TowerToHyperService::new(service);
        let builder = builder.clone();
        let signal_tx = signal_tx.clone();
        let close_rx = close_rx.clone();

        tokio::spawn(async move {
            let mut connection = pin!(builder.serve_connection(TokioIo::new(io), service).with_upgrades());
            let mut signal_closed = pin!(signal_tx.closed().fuse());

            loop {
                tokio::select! {
                    _ = connection.as_mut() => break,
                    () = &mut signal_closed => connection.as_mut().graceful_shutdown(),
                }
            }

            drop(close_rx);
        });
    }

    drop(close_rx);
    drop(listener);
    close_tx.closed().await;
    Ok(())
}

/// An accepted connection, which frees its place under the limit when hyper drops it, including
/// after an upgrade or a streamed response.
pub(super) struct Connection {
    stream: TcpStream,
    _permit: Option<OwnedSemaphorePermit>,
    _open: Open,
}

impl AsyncRead for Connection {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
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
        let mut listener = LimitedListener::new(listener, 0, Handover::default());

        let _client = TcpStream::connect(address).await.unwrap();
        let (connection, _) = Listener::accept(&mut listener).await;

        assert!(connection.stream.nodelay().unwrap());
    }

    #[tokio::test]
    async fn a_listener_stops_accepting_once_a_handover_begins() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handover = Handover::default();
        let mut listener = LimitedListener::new(listener, 0, handover.clone());

        handover.run().await;
        let _client = TcpStream::connect(address).await.unwrap();

        let accepted = tokio::time::timeout(Duration::from_millis(100), Listener::accept(&mut listener)).await;
        assert!(accepted.is_err(), "the connection should wait for the new server");
    }

    #[tokio::test(start_paused = true)]
    async fn a_handover_waits_until_the_connections_close() {
        let handover = Handover::default();
        let open = handover.open();
        let started = tokio::time::Instant::now();

        let run = tokio::spawn({
            let handover = handover.clone();
            async move { handover.run().await }
        });
        tokio::task::yield_now().await;
        assert!(!run.is_finished());
        drop(open);
        run.await.unwrap();

        assert!(started.elapsed() < HANDOVER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_handover_closes_idle_connections_in_the_end() {
        let handover = Handover::default();
        let _open = handover.open();
        let started = tokio::time::Instant::now();

        handover.run().await;

        assert!(started.elapsed() >= HANDOVER);
    }

    #[tokio::test]
    async fn responses_close_their_connection_once_a_handover_begins() {
        use axum::routing::get;
        use tower::ServiceExt as _;

        let handover = Handover::default();
        let router = axum::Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/upgrade", get(|| async { StatusCode::SWITCHING_PROTOCOLS }))
            .route("/kept", get(|| async { ([(CONNECTION, "keep-alive")], "ok") }))
            .layer(handover.layer());
        let connection = |uri: &str| {
            let router = router.clone();
            let request = http::Request::get(uri).body(axum::body::Body::empty()).unwrap();
            async move {
                router
                    .oneshot(request)
                    .await
                    .unwrap()
                    .headers()
                    .get(CONNECTION)
                    .cloned()
            }
        };

        assert_eq!(connection("/").await, None);
        handover.run().await;
        assert_eq!(connection("/").await.unwrap(), "close");
        assert_eq!(connection("/upgrade").await, None);
        assert_eq!(connection("/kept").await.unwrap(), "keep-alive");
    }
}

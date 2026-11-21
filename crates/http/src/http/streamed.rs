use std::fmt;
use std::panic::AssertUnwindSafe;

use crate::http::{IntoResponse, Response};
use axum::body::{Body, Bytes};
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, Stream, StreamExt, stream};
use http::{HeaderValue, header};
use serde::Serialize;
use tokio::sync::mpsc;
use tracing::Instrument;

use super::response_headers::PendingHeaders;
use crate::context::{Context, Internals};
use crate::error::{Error, Result};
use laravel_core::exceptions::panic;

/// A response sent as it's made, chunk by chunk, such as an AI model's
/// answer as it arrives. It's compatible with the `useStream` hooks in
/// `@laravel/stream-react` and `@laravel/stream-vue`.
///
/// ```no_run
/// use laravel::http::Streamed;
///
/// # async fn next_token() -> Option<String> { None }
/// async fn answer() -> Streamed {
///     Streamed::channel(|sender| async move {
///         while let Some(token) = next_token().await {
///             sender.send(token).await?;
///         }
///         Ok(())
///     })
/// }
/// ```
///
/// It's `text/plain` unless you set a [`content_type`](Streamed::content_type).
/// It tells proxies such as nginx not to buffer it, so each chunk reaches the
/// client as soon as it's sent. The framework's middleware, including the `web` group's,
/// pass it through without buffering.
///
/// A stream runs in the request's context, so helpers such as `view()` and `url::route` work in
/// it, and its logs are tagged with the request. A stream that panics is reported, and the
/// response ends abruptly.
#[must_use = "a streamed response does nothing unless it's returned"]
pub struct Streamed {
    body: Body,
    producer: Option<BoxFuture<'static, ()>>,
    headers: PendingHeaders,
}

impl Streamed {
    super::response_headers::header_methods!(headers);

    /// Send a stream's chunks as they come. For a producer that can fail or that needs to know
    /// when the client goes, use [`channel`](Self::channel).
    pub fn new<S>(chunks: S) -> Self
    where
        S: Stream + Send + 'static,
        S::Item: Into<Bytes>,
    {
        let chunks = chunks.map(|chunk| Ok::<_, std::convert::Infallible>(chunk.into()));
        Self::with_body(Body::from_stream(chunks))
    }

    /// Send what a producer sends, as it sends it. The producer runs as its own task in the
    /// request's context, so helpers such as `view()` work in it. It starts when the response is
    /// built from this value.
    ///
    /// [`Sender::send`] fails once the client has gone, so `?` stops the
    /// producer without reporting anything. Any other error the
    /// producer returns, or a panic, is [reported](crate::exceptions), and
    /// the response ends abruptly, so the client can tell it was cut short.
    pub fn channel<F, Fut>(produce: F) -> Self
    where
        F: FnOnce(Sender) -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel::<std::result::Result<Bytes, StreamFailed>>(16);
        let failures = sender.clone();
        let produced = produce(Sender(sender));

        let producer = async move {
            let error = match AssertUnwindSafe(produced).catch_unwind().await {
                Ok(Ok(())) => return,
                Ok(Err(error)) if error.is::<ClientGone>() => return,
                Ok(Err(error)) => error,
                Err(panicked) => panic::into_error(&*panicked),
            };

            if let Some(context) = Context::current() {
                context.report(error);
            }
            let _ = failures.send(Err(StreamFailed)).await;
        };

        let chunks = stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|chunk| (chunk, receiver))
        });
        Self {
            producer: Some(producer.boxed()),
            ..Self::with_body(Body::from_stream(chunks))
        }
    }

    /// The response's content type, such as `text/markdown`, rather than `text/plain;
    /// charset=utf-8`. A content type that isn't a valid header value fails the response.
    #[track_caller]
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.headers.content_type(&content_type.into());
        self
    }

    fn with_body(body: Body) -> Self {
        Self {
            body,
            producer: None,
            headers: PendingHeaders::default(),
        }
    }
}

impl IntoResponse for Streamed {
    fn into_response(self) -> Response {
        if let Some(producer) = self.producer {
            let producer = producer.instrument(tracing::Span::current());
            match Context::current() {
                Some(context) => tokio::spawn(context.scope(producer)),
                None => tokio::spawn(producer),
            };
        }

        let mut response = Response::new(self.body);
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        self.headers.finish(response)
    }
}

impl fmt::Debug for Streamed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Streamed").finish_non_exhaustive()
    }
}

/// Sends a [`Streamed::channel`] response's chunks.
#[derive(Debug, Clone)]
pub struct Sender(mpsc::Sender<std::result::Result<Bytes, StreamFailed>>);

impl Sender {
    /// Send a chunk. While 16 earlier chunks are still waiting for the client, it waits.
    ///
    /// # Errors
    ///
    /// Fails with [`ClientGone`], a `499`, once the client has gone, so `?` stops the producer.
    /// [`Streamed::channel`] doesn't report that error.
    pub async fn send(&self, chunk: impl Into<Bytes>) -> Result<()> {
        self.0
            .send(Ok(chunk.into()))
            .await
            .map_err(|_| Error::new(499, ClientGone))
    }
}

/// The error [`Sender::send`] returns once the client of a streamed response has gone.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the client is no longer receiving the response")]
pub struct ClientGone;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the response failed part way")]
pub(super) struct StreamFailed;

/// Report an error a stream produced part way through a response, and end the response.
pub(super) fn failed(error: impl Into<Error>) -> StreamFailed {
    if let Some(context) = Context::current() {
        context.report(error.into());
    }
    StreamFailed
}

/// A JSON array sent as its items are made, such as the rows of a large query, so they don't all
/// have to be in memory at once.
///
/// ```no_run
/// use laravel::http::JsonStream;
/// # use laravel::stream::{self, Stream};
/// # #[derive(serde::Serialize)] struct User { name: String }
/// # fn every_user() -> impl Stream<Item = User> + Send + 'static { stream::empty() }
///
/// async fn users() -> JsonStream {
///     JsonStream::new(every_user()).key("users")    // {"users":[{"name":"Taylor"},...]}...
/// }
/// ```
///
/// For a stream that can fail, such as a model's [`cursor`](crate::db::Builder::cursor), use
/// [`try_new`](Self::try_new). An error from the stream, or an item that can't be serialized, is
/// reported, and the response ends abruptly, so the client sees broken JSON rather than a list
/// that looks complete.
#[must_use = "a JSON stream does nothing unless it's returned"]
pub struct JsonStream {
    items: stream::BoxStream<'static, std::result::Result<Bytes, StreamFailed>>,
    key: Option<String>,
    headers: PendingHeaders,
}

impl JsonStream {
    super::response_headers::header_methods!(headers);

    /// Send the items as a JSON array.
    pub fn new<S>(items: S) -> Self
    where
        S: Stream + Send + 'static,
        S::Item: Serialize,
    {
        Self::try_new(items.map(Ok::<_, Error>))
    }

    /// Send the items of a stream that can fail as a JSON array, such as a model's rows:
    ///
    /// ```no_run
    /// use laravel::http::JsonStream;
    /// # use laravel::stream::{self, Stream};
    /// # #[derive(serde::Serialize)] struct User { name: String }
    /// # fn cursor() -> impl Stream<Item = laravel::Result<User>> + Send + 'static { stream::empty() }
    ///
    /// async fn users() -> JsonStream {
    ///     JsonStream::try_new(cursor()) // User::query().cursor()...
    /// }
    /// ```
    ///
    /// The first error is reported, and the response ends abruptly.
    pub fn try_new<S, T, E>(items: S) -> Self
    where
        S: Stream<Item = std::result::Result<T, E>> + Send + 'static,
        T: Serialize,
        E: Into<Error>,
    {
        let items = items
            .enumerate()
            .map(|(index, item)| {
                let item = item.map_err(failed)?;
                let json = serde_json::to_vec(&item).map_err(|error| {
                    failed(crate::error::fail(format!(
                        "a streamed JSON item can't be serialized: {error}"
                    )))
                })?;

                let mut chunk = Vec::with_capacity(json.len() + 1);
                if index > 0 {
                    chunk.push(b',');
                }
                chunk.extend(json);
                Ok(Bytes::from(chunk))
            })
            .boxed();

        Self {
            items,
            key: None,
            headers: PendingHeaders::default(),
        }
    }

    /// Send the array as the value of a key in an object, such as `{"users":[...]}`.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
}

impl IntoResponse for JsonStream {
    fn into_response(self) -> Response {
        let (open, close) = self.key.as_ref().map_or_else(
            || ("[".to_owned(), "]"),
            |key| {
                let key = serde_json::to_string(key).expect("strings are JSON serializable");
                (format!("{{{key}:["), "]}")
            },
        );

        let chunks = stream::once(async move { Ok(Bytes::from(open)) })
            .chain(self.items)
            .chain(stream::once(async move { Ok(Bytes::from_static(close.as_bytes())) }));

        let mut response = Response::new(Body::from_stream(chunks));
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self.headers.finish(response)
    }
}

impl fmt::Debug for JsonStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonStream")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

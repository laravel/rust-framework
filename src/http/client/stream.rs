use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::stream::{self, Stream, StreamExt};
use http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

use super::error::redact;
use super::{ConnectionError, Error, Response};

/// A response whose body is read as it arrives, from
/// [`PendingRequest::stream`](super::PendingRequest::stream): for large downloads, and for APIs
/// that answer bit by bit, such as server-sent events.
///
/// Its status and headers are known straight away. Read the body once, with
/// [`chunks`](Self::chunks), [`events`](Self::events) or [`into_response`](Self::into_response).
/// The request's [timeout](super::PendingRequest::timeout) limits each wait for more of the
/// body, rather than the whole body, so a long stream that keeps sending isn't cut off.
///
/// ```no_run
/// use laravel::http::client;
/// use laravel::stream::StreamExt;
///
/// # async fn example() -> laravel::Result<()> {
/// let mut events = client::get("https://example.com/updates")
///     .ensure_successful()
///     .stream()
///     .await?
///     .events();
///
/// while let Some(event) = events.next().await {
///     println!("{}", event?.data());
/// }
/// # Ok(()) }
/// ```
pub struct StreamedResponse {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    body: Body,
}

/// A response's body: already read, or still arriving.
pub(super) enum Body {
    Read(Bytes),
    /// The network response, and how long to wait for each chunk; zero waits forever.
    Network(reqwest::Response, Duration),
}

impl StreamedResponse {
    pub(super) fn new(status: StatusCode, headers: HeaderMap, url: Url, body: Body) -> Self {
        Self {
            status,
            headers,
            url,
            body,
        }
    }

    /// The response's status. It compares with numbers: `response.status() == 404`.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// Whether the status is `2xx`.
    pub fn successful(&self) -> bool {
        self.status.is_success()
    }

    /// Whether the status is `3xx`. Redirects are followed, so this is rare.
    pub fn redirect(&self) -> bool {
        self.status.is_redirection()
    }

    /// Whether the status is `4xx` or `5xx`.
    pub fn failed(&self) -> bool {
        self.client_error() || self.server_error()
    }

    /// Whether the status is `4xx`.
    pub fn client_error(&self) -> bool {
        self.status.is_client_error()
    }

    /// Whether the status is `5xx`.
    pub fn server_error(&self) -> bool {
        self.status.is_server_error()
    }

    /// A header's value, if it was sent and is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Every header.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The URL that responded, after any redirects.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// The body as chunks of bytes, as they arrive. A faked body arrives one line per chunk.
    ///
    /// The stream ends with the body, or after an error, such as
    /// [`Error::Connection`] when no more arrives in time.
    pub fn chunks(self) -> impl Stream<Item = Result<Bytes, Error>> + Send + Unpin + 'static {
        let url = self.url;
        let chunks = match self.body {
            Body::Read(body) => Chunks::Read(lines(&body)),
            Body::Network(response, idle) => Chunks::Network(response, idle),
        };

        stream::unfold(Some(chunks), move |chunks| {
            let url = url.clone();
            async move {
                let mut chunks = chunks?;
                match chunks.next(&url).await {
                    Ok(Some(chunk)) => Some((Ok(chunk), Some(chunks))),
                    Ok(None) => None,
                    Err(error) => Some((Err(error), None)),
                }
            }
        })
        .boxed()
    }

    /// The body as [server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html),
    /// as each one is complete. Comments are skipped, and so is an event the body ends before
    /// finishing.
    ///
    /// ```no_run
    /// use laravel::http::client;
    /// use laravel::stream::StreamExt;
    /// use serde_json::{Value, json};
    ///
    /// # async fn example(api_key: &str) -> laravel::Result<()> {
    /// let mut events = client::post("https://api.openai.com/v1/chat/completions")
    ///     .with_token(api_key)
    ///     .json(json!({ "model": "gpt", "stream": true, "messages": [] }))
    ///     .ensure_successful()
    ///     .stream()
    ///     .await?
    ///     .events();
    ///
    /// while let Some(event) = events.next().await {
    ///     let event = event?;
    ///     if event.data() == "[DONE]" {
    ///         break;
    ///     }
    ///     let delta: Value = event.json()?;
    ///     print!("{}", delta["choices"][0]["delta"]["content"].as_str().unwrap_or_default());
    /// }
    /// # Ok(()) }
    /// ```
    pub fn events(self) -> impl Stream<Item = Result<ServerSentEvent, Error>> + Send + Unpin + 'static {
        let state = (self.chunks(), EventParser::default(), VecDeque::new(), false);

        stream::unfold(state, |(mut chunks, mut parser, mut ready, mut ended)| async move {
            loop {
                if let Some(event) = ready.pop_front() {
                    return Some((Ok(event), (chunks, parser, ready, ended)));
                }
                if ended {
                    return None;
                }
                match chunks.next().await {
                    Some(Ok(chunk)) => ready.extend(parser.feed(&chunk)),
                    Some(Err(error)) => return Some((Err(error), (chunks, parser, ready, true))),
                    None => ended = true,
                }
            }
        })
        .boxed()
    }

    /// Read the rest of the body into an ordinary [`Response`].
    ///
    /// # Errors
    ///
    /// Fails when the body stops arriving, or no more arrives in time.
    pub async fn into_response(self) -> Result<Response, Error> {
        let (status, headers, url) = (self.status, self.headers.clone(), self.url.clone());
        let mut body = BytesMut::new();
        let mut chunks = self.chunks();
        while let Some(chunk) = chunks.next().await {
            body.extend_from_slice(&chunk?);
        }

        Ok(Response::new(status, headers, body.freeze(), url))
    }
}

impl fmt::Debug for StreamedResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamedResponse")
            .field("status", &self.status)
            .field("url", &redact(&self.url))
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// A body's remaining chunks.
enum Chunks {
    Read(VecDeque<Bytes>),
    Network(reqwest::Response, Duration),
}

impl Chunks {
    async fn next(&mut self, url: &Url) -> Result<Option<Bytes>, Error> {
        match self {
            Self::Read(chunks) => Ok(chunks.pop_front()),
            Self::Network(response, idle) => within(*idle, url, response.chunk()).await,
        }
    }
}

/// Wait for a network operation for up to `limit`, where zero waits forever.
pub(super) async fn within<T>(
    limit: Duration,
    url: &Url,
    operation: impl Future<Output = reqwest::Result<T>>,
) -> Result<T, Error> {
    let outcome = if limit.is_zero() {
        operation.await
    } else {
        tokio::time::timeout(limit, operation)
            .await
            .map_err(|_| Error::Connection(ConnectionError::timed_out(url)))?
    };

    outcome.map_err(|error| Error::Connection(ConnectionError::new(url, error)))
}

/// A body's lines, each with its line ending, as a faked stream's chunks.
fn lines(body: &Bytes) -> VecDeque<Bytes> {
    let mut lines = VecDeque::new();
    let mut start = 0;
    for (index, byte) in body.iter().enumerate() {
        if *byte == b'\n' {
            lines.push_back(body.slice(start..=index));
            start = index + 1;
        }
    }
    if start < body.len() {
        lines.push_back(body.slice(start..));
    }

    lines
}

/// One server-sent event: its data, and its name and ID when the server sent them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSentEvent {
    name: Option<String>,
    data: String,
    id: Option<String>,
}

impl ServerSentEvent {
    /// The event's name, from its `event:` field.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The event's data, from its `data:` fields, joined by line breaks.
    pub fn data(&self) -> &str {
        &self.data
    }

    /// The last event ID the server sent, from an `id:` field.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The event's data decoded as JSON.
    ///
    /// # Errors
    ///
    /// Fails when the data isn't JSON of this type.
    pub fn json<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_str(&self.data)
    }
}

/// Turns chunks of an event stream into events, whatever lines the chunks split.
#[derive(Default)]
struct EventParser {
    line: Vec<u8>,
    /// Whether the last byte ended a line with `\r`, so a following `\n` belongs to it.
    after_carriage_return: bool,
    name: Option<String>,
    data: String,
    id: Option<String>,
}

impl EventParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<ServerSentEvent> {
        let mut events = Vec::new();
        for &byte in chunk {
            match byte {
                b'\n' if self.after_carriage_return => self.after_carriage_return = false,
                b'\n' | b'\r' => {
                    self.after_carriage_return = byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    events.extend(self.process(&line));
                }
                _ => {
                    self.after_carriage_return = false;
                    self.line.push(byte);
                }
            }
        }

        events
    }

    /// Apply one line: a field, a comment, or the blank line that ends an event.
    fn process(&mut self, line: &[u8]) -> Option<ServerSentEvent> {
        if line.is_empty() {
            return self.dispatch();
        }

        let line = String::from_utf8_lossy(line);
        let (field, value) = match line.split_once(':') {
            Some(("", _)) => return None,
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (&*line, ""),
        };
        match field {
            "event" => self.name = Some(value.to_owned()),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            _ => {}
        }

        None
    }

    fn dispatch(&mut self) -> Option<ServerSentEvent> {
        let name = self.name.take();
        if self.data.is_empty() {
            return None;
        }

        let mut data = std::mem::take(&mut self.data);
        data.pop();
        Some(ServerSentEvent {
            name,
            data,
            id: self.id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(chunks: &[&str]) -> Vec<ServerSentEvent> {
        let mut parser = EventParser::default();
        chunks.iter().flat_map(|chunk| parser.feed(chunk.as_bytes())).collect()
    }

    fn event(name: Option<&str>, data: &str, id: Option<&str>) -> ServerSentEvent {
        ServerSentEvent {
            name: name.map(str::to_owned),
            data: data.to_owned(),
            id: id.map(str::to_owned),
        }
    }

    #[test]
    fn events_are_parsed_across_chunk_boundaries() {
        let events = parse(&["data: {\"a\"", ":1}\n", "\ndata: [DONE]\n\n"]);

        assert_eq!(events, [event(None, "{\"a\":1}", None), event(None, "[DONE]", None)]);
    }

    #[test]
    fn fields_comments_and_line_endings_follow_the_specification() {
        let events = parse(&[
            ": a comment\r\n",
            "event: added\r",
            "\nid: 7\r\ndata: first\r\ndata:second\r\n\r\n",
            "data\n\n",
            "event: ignored\n\n",
            "data: unfinished",
        ]);

        assert_eq!(
            events,
            [
                event(Some("added"), "first\nsecond", Some("7")),
                event(None, "", Some("7")),
            ]
        );
    }

    #[test]
    fn faked_bodies_arrive_one_line_per_chunk() {
        let chunks = lines(&Bytes::from_static(b"one\ntwo\n\nlast"));

        assert_eq!(chunks, ["one\n", "two\n", "\n", "last"]);
    }
}

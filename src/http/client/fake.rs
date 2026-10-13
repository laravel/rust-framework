use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use http::header::{self, HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use serde::Serialize;

use super::{ConnectionError, Error, Request, Response};
use crate::context::Context;
use crate::http::IntoStatusCode;

/// Answer this application's outgoing requests with fakes, and record them for assertions.
///
/// Every request gets an empty `200` unless a [`with`](HttpFake::with) pattern matches its URL.
/// Patterns may match anywhere in the URL, and `*` matches anything: `github.com/*` matches
/// `https://api.github.com/user`. To fail unmatched requests instead, call
/// [`prevent_stray_requests`](HttpFake::prevent_stray_requests).
///
/// Keep the returned handle alive while exercising the application; dropping it removes this
/// fake, and an enclosing fake becomes active again. HTTP requests, console commands and
/// application scopes share the fake, and separate applications never do. Faked requests run
/// through the client's hooks and retries as real ones do, without waiting between attempts.
///
/// # Panics
///
/// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
///
/// ```
/// use laravel::{Application, config::Env, http::client};
/// use serde_json::{Value, json};
///
/// let app = Application::configure().with_env(Env::default()).create();
/// laravel::testing::__run(app.scope(async {
///     let http = client::fake().with("api.github.com/*", json!({ "login": "taylor" }));
///
///     let user: Value = client::get("https://api.github.com/users/taylor")
///         .await
///         .unwrap()
///         .json()
///         .unwrap();
///
///     assert_eq!(user["login"], "taylor");
///     http.assert_sent(|request| request.url() == "https://api.github.com/users/taylor");
/// }));
/// ```
#[track_caller]
pub fn fake() -> HttpFake {
    let context = Context::expect("laravel::http::client::fake()");
    let fakes = Arc::clone(context.http_client_fakes());
    let recording = Arc::new(Recording::default());
    fakes.lock().push(Arc::clone(&recording));

    HttpFake { fakes, recording }
}

/// A fake response, for [`HttpFake::with`]: an empty `200` to start from.
///
/// ```
/// use laravel::http::client;
///
/// let response = client::response()
///     .status(201)
///     .header("x-request-id", "abc")
///     .json(serde_json::json!({ "id": 1 }));
/// ```
pub fn response() -> FakeResponse {
    FakeResponse::default()
}

/// Fake responses to give in order, for [`HttpFake::with`]: one for each request the pattern
/// matches.
///
/// ```
/// use laravel::http::client;
/// use serde_json::json;
///
/// let responses = client::sequence()
///     .push(500)
///     .push(json!({ "id": 1 }))
///     .when_empty(404);
/// ```
pub fn sequence() -> Sequence {
    Sequence::default()
}

/// A fake that fails to connect, as an unreachable host would.
pub fn failed_connection() -> FakeHandler {
    FakeHandler(Kind::FailedConnection)
}

/// An active HTTP fake: its patterns, and the requests it answered.
///
/// The handle isn't cloneable: its lifetime determines when the fake is active.
#[must_use = "Keep the HTTP fake alive while exercising the application; dropping it restores real requests."]
pub struct HttpFake {
    fakes: Arc<Fakes>,
    recording: Arc<Recording>,
}

impl HttpFake {
    /// Answer requests whose URL matches `pattern` with this fake: a status number, a string
    /// body, a JSON value, a [`response`], a [`sequence`], a [`failed_connection`], or a closure
    /// that receives the [`Request`] and returns any of these. The first matching pattern wins.
    ///
    /// ```
    /// # use laravel::{Application, config::Env, http::client};
    /// use laravel::http::client::Request;
    /// use serde_json::json;
    /// # let app = Application::configure().with_env(Env::default()).create();
    /// # laravel::testing::__run(app.scope(async {
    ///
    /// let http = client::fake()
    ///     .with("github.com/*", json!({ "login": "taylor" }))
    ///     .with("stripe.com/*", client::sequence().push(500).push(200))
    ///     .with("example.com/*", client::failed_connection())
    ///     .with("api.example.com/*", |request: &Request| {
    ///         if request.has_header("authorization", "Bearer secret") { 200 } else { 401 }
    ///     })
    ///     .with("*", "Hello World");
    /// # }));
    /// ```
    pub fn with(self, pattern: &str, fake: impl Into<FakeHandler>) -> Self {
        let handler = (pattern.to_owned(), fake.into());
        self.recording.lock().handlers.push(handler);
        self
    }

    /// Fail requests no pattern matches with [`Error::Invalid`], instead of giving them an
    /// empty `200`.
    pub fn prevent_stray_requests(self) -> Self {
        self.recording.lock().prevent_stray_requests = true;
        self
    }

    /// Let requests no pattern matches reach the network when their URL matches one of these
    /// patterns, such as a local service's.
    pub fn allow_stray_requests<S: Into<String>>(self, patterns: impl IntoIterator<Item = S>) -> Self {
        let patterns: Vec<String> = patterns.into_iter().map(Into::into).collect();
        self.recording.lock().allowed.extend(patterns);
        self
    }

    /// The requests sent while this fake was active, in order, including any that got no
    /// response.
    pub fn sent(&self) -> Vec<Request> {
        self.recording
            .lock()
            .sent
            .iter()
            .map(|(request, _)| request.clone())
            .collect()
    }

    /// The requests that got a response while this fake was active, with their responses.
    pub fn recorded(&self) -> Vec<(Request, Response)> {
        self.recording
            .lock()
            .sent
            .iter()
            .filter_map(|(request, response)| Some((request.clone(), response.clone()?)))
            .collect()
    }

    /// Assert that at least one request satisfying the predicate was sent.
    ///
    /// # Panics
    ///
    /// Panics when none was, listing the requests that were.
    #[track_caller]
    pub fn assert_sent(&self, predicate: impl Fn(&Request) -> bool) -> &Self {
        let sent = self.sent();
        assert!(
            sent.iter().any(predicate),
            "Expected a request matching the predicate to be sent. Sent: {}.",
            describe(&sent),
        );
        self
    }

    /// Assert that no request satisfying the predicate was sent.
    ///
    /// # Panics
    ///
    /// Panics when one was, listing the requests that were sent.
    #[track_caller]
    pub fn assert_not_sent(&self, predicate: impl Fn(&Request) -> bool) -> &Self {
        let sent = self.sent();
        assert!(
            !sent.iter().any(predicate),
            "Expected no request matching the predicate to be sent. Sent: {}.",
            describe(&sent),
        );
        self
    }

    /// Assert how many requests were sent, counting each retry.
    ///
    /// # Panics
    ///
    /// Panics when the count differs.
    #[track_caller]
    pub fn assert_sent_count(&self, expected: usize) -> &Self {
        let sent = self.sent();
        assert_eq!(
            sent.len(),
            expected,
            "Expected {expected} request(s) to be sent, but {} were: {}.",
            sent.len(),
            describe(&sent),
        );
        self
    }

    /// Assert that no request was sent.
    ///
    /// # Panics
    ///
    /// Panics when any was, listing them.
    #[track_caller]
    pub fn assert_nothing_sent(&self) -> &Self {
        let sent = self.sent();
        assert!(
            sent.is_empty(),
            "Expected no requests to be sent. Sent: {}.",
            describe(&sent)
        );
        self
    }
}

impl Drop for HttpFake {
    fn drop(&mut self) {
        self.fakes
            .lock()
            .retain(|recording| !Arc::ptr_eq(recording, &self.recording));
    }
}

impl fmt::Debug for HttpFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpFake")
            .field("sent", &describe(&self.sent()))
            .finish_non_exhaustive()
    }
}

fn describe(requests: &[Request]) -> String {
    if requests.is_empty() {
        return "none".to_owned();
    }

    requests
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A fake response: its status, headers and body.
#[derive(Debug, Clone)]
#[must_use = "a fake response does nothing unless it's given to a fake's `with`"]
pub struct FakeResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl FakeResponse {
    /// Respond with this status, as a number or a [`StatusCode`].
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn status(mut self, status: impl IntoStatusCode) -> Self {
        self.status = status.into_status_code();
        self
    }

    /// Respond with a JSON body.
    ///
    /// # Panics
    ///
    /// Panics when the body can't be serialized as JSON.
    #[track_caller]
    pub fn json(self, body: impl Serialize) -> Self {
        let json = serde_json::to_vec(&body).expect("the fake JSON body should serialize");

        self.header(header::CONTENT_TYPE.as_str(), "application/json")
            .body(json)
    }

    /// Respond with a raw body.
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self
    }

    /// Respond with a header, replacing any with the same name.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let name = HeaderName::try_from(name).expect("a valid header name");
        let value = HeaderValue::try_from(value).expect("a valid header value");
        self.headers.insert(name, value);
        self
    }

    fn into_response(self, request: &Request) -> Response {
        Response::new(self.status, self.headers, self.body, request.url.clone())
    }
}

impl Default for FakeResponse {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: Bytes::new(),
        }
    }
}

/// Fake responses given in order. Clones share their place in the sequence.
#[derive(Clone, Default)]
#[must_use = "a sequence does nothing unless it's given to a fake's `with`"]
pub struct Sequence(Arc<Mutex<SequenceState>>);

#[derive(Default)]
struct SequenceState {
    responses: VecDeque<FakeHandler>,
    when_empty: Option<FakeHandler>,
}

impl Sequence {
    /// Give this response next, after those already pushed.
    pub fn push(self, response: impl Into<FakeHandler>) -> Self {
        let response = response.into();
        self.lock().responses.push_back(response);
        self
    }

    /// Give this response once every pushed one is used, rather than failing.
    pub fn when_empty(self, response: impl Into<FakeHandler>) -> Self {
        let response = response.into();
        self.lock().when_empty = Some(response);
        self
    }

    /// Whether every pushed response was used.
    pub fn is_empty(&self) -> bool {
        self.lock().responses.is_empty()
    }

    fn next(&self) -> Option<FakeHandler> {
        let mut state = self.lock();

        state.responses.pop_front().or_else(|| state.when_empty.clone())
    }

    fn lock(&self) -> MutexGuard<'_, SequenceState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for Sequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sequence")
            .field("remaining", &self.lock().responses.len())
            .finish_non_exhaustive()
    }
}

/// A fake for [`HttpFake::with`]. Status numbers, strings, JSON values, [`FakeResponse`]s,
/// [`Sequence`]s and closures receiving the [`Request`] convert into it.
#[derive(Clone)]
pub struct FakeHandler(Kind);

type Respond = Arc<dyn Fn(&Request) -> FakeHandler + Send + Sync>;

#[derive(Clone)]
enum Kind {
    Response(FakeResponse),
    Sequence(Sequence),
    FailedConnection,
    Callback(Respond),
}

impl FakeHandler {
    /// Answer the request. It's called without holding any fake's lock, so callbacks may reenter.
    fn respond(self, request: &Request) -> Result<Response, Error> {
        match self.0 {
            Kind::Response(response) => Ok(response.into_response(request)),
            Kind::FailedConnection => Err(Error::Connection(ConnectionError::faked(&request.url))),
            Kind::Callback(respond) => respond(request).respond(request),
            Kind::Sequence(sequence) => match sequence.next() {
                Some(handler) => handler.respond(request),
                None => Err(Error::Invalid(format!(
                    "The fake response sequence for {} {} has no responses left: add more, or one \
                     to give `when_empty`",
                    request.method(),
                    request.url()
                ))),
            },
        }
    }
}

impl fmt::Debug for FakeHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::Response(response) => f.debug_tuple("FakeHandler").field(response).finish(),
            Kind::Sequence(sequence) => f.debug_tuple("FakeHandler").field(sequence).finish(),
            Kind::FailedConnection => f.write_str("FakeHandler(FailedConnection)"),
            Kind::Callback(_) => f.write_str("FakeHandler(Callback)"),
        }
    }
}

impl From<FakeResponse> for FakeHandler {
    fn from(response: FakeResponse) -> Self {
        Self(Kind::Response(response))
    }
}

impl From<Sequence> for FakeHandler {
    fn from(sequence: Sequence) -> Self {
        Self(Kind::Sequence(sequence))
    }
}

/// An empty response with this status.
impl From<u16> for FakeHandler {
    #[track_caller]
    fn from(status: u16) -> Self {
        response().status(status).into()
    }
}

/// An empty response with this status.
impl From<StatusCode> for FakeHandler {
    fn from(status: StatusCode) -> Self {
        response().status(status).into()
    }
}

/// A `200` with this body.
impl From<&str> for FakeHandler {
    fn from(body: &str) -> Self {
        response().body(body.to_owned()).into()
    }
}

/// A `200` with this body.
impl From<String> for FakeHandler {
    fn from(body: String) -> Self {
        response().body(body).into()
    }
}

/// A `200` with this JSON body.
impl From<serde_json::Value> for FakeHandler {
    fn from(body: serde_json::Value) -> Self {
        response().json(body).into()
    }
}

/// A closure that receives the request and returns a fake.
impl<F, R> From<F> for FakeHandler
where
    F: Fn(&Request) -> R + Send + Sync + 'static,
    R: Into<FakeHandler>,
{
    fn from(respond: F) -> Self {
        Self(Kind::Callback(Arc::new(move |request| respond(request).into())))
    }
}

/// The HTTP fakes of one application, newest last.
#[derive(Default)]
pub(crate) struct Fakes(Mutex<Vec<Arc<Recording>>>);

impl Fakes {
    /// The fake answering requests now, if any.
    pub(super) fn active(&self) -> Option<Arc<Recording>> {
        self.lock().last().cloned()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Recording>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for Fakes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fakes").field("active", &self.lock().len()).finish()
    }
}

/// One fake's patterns and the requests it saw.
#[derive(Default)]
pub(super) struct Recording(Mutex<State>);

#[derive(Default)]
struct State {
    handlers: Vec<(String, FakeHandler)>,
    prevent_stray_requests: bool,
    allowed: Vec<String>,
    sent: Vec<(Request, Option<Response>)>,
}

/// How a fake answers a request.
pub(super) enum Answer {
    Faked(Result<Response, Error>),
    /// Send it over the network, and record it.
    Allowed,
    /// Refuse it without recording it.
    Stray(Error),
}

impl Recording {
    pub(super) fn answer(&self, request: &Request) -> Answer {
        let (handler, allowed, prevent_stray_requests) = {
            let state = self.lock();
            let handler = state
                .handlers
                .iter()
                .find(|(pattern, _)| matches(pattern, request.url()))
                .map(|(_, handler)| handler.clone());
            let allowed = state.allowed.iter().any(|pattern| matches(pattern, request.url()));

            (handler, allowed, state.prevent_stray_requests)
        };

        match handler {
            Some(handler) => Answer::Faked(handler.respond(request)),
            None if allowed => Answer::Allowed,
            None if prevent_stray_requests => Answer::Stray(Error::Invalid(format!(
                "No fake matches the request {} {}, and stray requests are prevented: fake it with \
                 `with`, or allow it to reach the network with `allow_stray_requests`",
                request.method(),
                request.url()
            ))),
            None => Answer::Faked(Ok(response().into_response(request))),
        }
    }

    pub(super) fn record(&self, request: &Request, outcome: &Result<Response, Error>) {
        let response = outcome.as_ref().ok().cloned();
        self.lock().sent.push((request.clone(), response));
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether a URL matches a pattern, where `*` matches anything and the pattern may start
/// anywhere. A URL's root path matches without its slash, so `https://example.com` matches.
fn matches(pattern: &str, url: &str) -> bool {
    let pattern = format!("*{}", pattern.trim_start_matches('*'));

    wildcard(&pattern, url) || url.strip_suffix('/').is_some_and(|url| wildcard(&pattern, url))
}

fn wildcard(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut p, mut t) = (0, 0);
    // The last `*` seen, and where in the text it started matching...
    let mut backtrack = None;

    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            backtrack = Some((p, t));
            p += 1;
        } else if pattern.get(p) == Some(&text[t]) {
            p += 1;
            t += 1;
        } else if let Some((star, start)) = backtrack {
            backtrack = Some((star, start + 1));
            p = star + 1;
            t = start + 1;
        } else {
            return false;
        }
    }

    pattern[p..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn patterns_match_anywhere_in_the_url_with_wildcards() {
        assert!(matches("github.com/*", "https://api.github.com/users/taylor"));
        assert!(matches(
            "https://example.com/users/*/posts",
            "https://example.com/users/1/posts"
        ));
        assert!(matches("*", "https://example.com/"));
        assert!(matches("https://example.com", "https://example.com/"));
        assert!(matches("example.com/users?page=*", "https://example.com/users?page=2"));

        assert!(!matches("github.com/*", "https://gitlab.com/users"));
        assert!(!matches("https://example.com/users", "https://example.com/users/1"));
        assert!(!matches("https://example.com/a*c", "https://example.com/abd"));
    }
}

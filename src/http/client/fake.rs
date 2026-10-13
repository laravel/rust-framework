use std::collections::VecDeque;
use std::fmt;
use std::panic::Location;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use http::header::{self, HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use serde::Serialize;

use super::{Client, ConnectionError, Error, Request, Response};
use crate::http::IntoStatusCode;

/// Answer this application's outgoing requests with fakes, and record them for assertions.
///
/// With no stubs, every request gets an empty `200`. With stubs, each request gets the first
/// stub whose URL pattern matches, where `*` matches anything and the pattern may start
/// anywhere in the URL: `github.com/*` matches `https://api.github.com/user`. A request no
/// stub matches fails with [`Error::Invalid`], unless it's [allowed](HttpFake::allow_stray_requests)
/// to reach the network.
///
/// Keep the returned handle alive while exercising the application; dropping it removes this
/// fake, and an enclosing fake becomes active again. HTTP requests, console commands and
/// application scopes share the fake, and separate applications never do. Faked requests run
/// through the client's hooks and retries as real ones do, without waiting between attempts.
///
/// # Panics
///
/// Panics outside an application context, or when its [`Client`] isn't registered as an
/// instance.
///
/// ```
/// use laravel::{Application, config::Env, http::client};
/// use serde_json::{Value, json};
///
/// let app = Application::configure().with_env(Env::default()).create();
/// laravel::testing::__run(app.scope(async {
///     let http = client::fake().stub("api.github.com/*", json!({ "login": "taylor" }));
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
    let client = Client::current("laravel::http::client::fake()", Location::caller());
    let recording = Arc::new(Recording::default());
    client.fakes.lock().push(Arc::clone(&recording));

    HttpFake {
        fakes: Arc::clone(&client.fakes),
        recording,
    }
}

/// A fake response to stub: an empty `200` to start from.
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

/// Fake responses to give in order, one for each request the stub matches.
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

/// A stub that fails to connect, as an unreachable host would.
pub fn failed_connection() -> Stub {
    Stub(Kind::FailedConnection)
}

/// An active HTTP fake: its stubs, and the requests it answered.
///
/// The handle isn't cloneable: its lifetime determines when the fake is active.
#[must_use = "Keep the HTTP fake alive while exercising the application; dropping it restores real requests."]
pub struct HttpFake {
    fakes: Arc<Fakes>,
    recording: Arc<Recording>,
}

impl HttpFake {
    /// Answer requests whose URL matches `pattern` with this response: a status number, a
    /// string body, a JSON value, a [`response`], a [`sequence`] or a [`failed_connection`].
    ///
    /// ```
    /// # use laravel::{Application, config::Env, http::client};
    /// # use serde_json::json;
    /// # let app = Application::configure().with_env(Env::default()).create();
    /// # laravel::testing::__run(app.scope(async {
    /// let http = client::fake()
    ///     .stub("github.com/*", json!({ "login": "taylor" }))
    ///     .stub("stripe.com/*", client::sequence().push(500).push(200))
    ///     .stub("example.com/*", client::failed_connection())
    ///     .stub("*", "Hello World");
    /// # }));
    /// ```
    pub fn stub(self, pattern: impl Into<String>, response: impl Into<Stub>) -> Self {
        let stub = (pattern.into(), response.into());
        self.recording.lock().stubs.push(stub);
        self
    }

    /// Answer requests whose URL matches `pattern` by calling `respond` with each one.
    ///
    /// ```
    /// # use laravel::{Application, config::Env, http::client};
    /// # let app = Application::configure().with_env(Env::default()).create();
    /// # laravel::testing::__run(app.scope(async {
    /// let http = client::fake().stub_with("api.example.com/*", |request| {
    ///     if request.has_header("authorization", "Bearer secret") { 200 } else { 401 }
    /// });
    /// # }));
    /// ```
    pub fn stub_with<F, R>(self, pattern: impl Into<String>, respond: F) -> Self
    where
        F: Fn(&Request) -> R + Send + Sync + 'static,
        R: Into<Stub>,
    {
        let respond = Arc::new(move |request: &Request| respond(request).into());

        self.stub(pattern, Stub(Kind::Callback(respond)))
    }

    /// Let requests no stub matches reach the network when their URL matches one of these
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
#[must_use = "a fake response does nothing unless it's stubbed"]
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
#[must_use = "a sequence does nothing unless it's stubbed"]
pub struct Sequence(Arc<Mutex<SequenceState>>);

#[derive(Default)]
struct SequenceState {
    responses: VecDeque<Stub>,
    when_empty: Option<Stub>,
}

impl Sequence {
    /// Give this response next, after those already pushed.
    pub fn push(self, response: impl Into<Stub>) -> Self {
        let response = response.into();
        self.lock().responses.push_back(response);
        self
    }

    /// Give this response once every pushed one is used, rather than failing.
    pub fn when_empty(self, response: impl Into<Stub>) -> Self {
        let response = response.into();
        self.lock().when_empty = Some(response);
        self
    }

    /// Whether every pushed response was used.
    pub fn is_empty(&self) -> bool {
        self.lock().responses.is_empty()
    }

    fn next(&self) -> Option<Stub> {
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

/// What a fake answers a request with. Status numbers, strings, JSON values, [`FakeResponse`]s
/// and [`Sequence`]s convert into it.
#[derive(Clone)]
pub struct Stub(Kind);

type Respond = Arc<dyn Fn(&Request) -> Stub + Send + Sync>;

#[derive(Clone)]
enum Kind {
    Response(FakeResponse),
    Sequence(Sequence),
    FailedConnection,
    Callback(Respond),
}

impl Stub {
    /// Answer the request. It's called without holding any fake's lock, so callbacks may reenter.
    fn respond(self, request: &Request) -> Result<Response, Error> {
        match self.0 {
            Kind::Response(response) => Ok(response.into_response(request)),
            Kind::FailedConnection => Err(Error::Connection(ConnectionError::faked(&request.url))),
            Kind::Callback(respond) => respond(request).respond(request),
            Kind::Sequence(sequence) => match sequence.next() {
                Some(stub) => stub.respond(request),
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

impl fmt::Debug for Stub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::Response(response) => f.debug_tuple("Stub").field(response).finish(),
            Kind::Sequence(sequence) => f.debug_tuple("Stub").field(sequence).finish(),
            Kind::FailedConnection => f.write_str("Stub(FailedConnection)"),
            Kind::Callback(_) => f.write_str("Stub(Callback)"),
        }
    }
}

impl From<FakeResponse> for Stub {
    fn from(response: FakeResponse) -> Self {
        Self(Kind::Response(response))
    }
}

impl From<Sequence> for Stub {
    fn from(sequence: Sequence) -> Self {
        Self(Kind::Sequence(sequence))
    }
}

/// An empty response with this status.
impl From<u16> for Stub {
    #[track_caller]
    fn from(status: u16) -> Self {
        response().status(status).into()
    }
}

/// An empty response with this status.
impl From<StatusCode> for Stub {
    fn from(status: StatusCode) -> Self {
        response().status(status).into()
    }
}

/// A `200` with this body.
impl From<&str> for Stub {
    fn from(body: &str) -> Self {
        response().body(body.to_owned()).into()
    }
}

/// A `200` with this body.
impl From<String> for Stub {
    fn from(body: String) -> Self {
        response().body(body).into()
    }
}

/// A `200` with this JSON body.
impl From<serde_json::Value> for Stub {
    fn from(body: serde_json::Value) -> Self {
        response().json(body).into()
    }
}

/// The fakes of one application's client, newest last.
#[derive(Default)]
pub(super) struct Fakes(Mutex<Vec<Arc<Recording>>>);

impl Fakes {
    /// The fake answering requests now, if any.
    pub(super) fn active(&self) -> Option<Arc<Recording>> {
        self.lock().last().cloned()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Recording>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One fake's stubs and the requests it saw.
#[derive(Default)]
pub(super) struct Recording(Mutex<State>);

#[derive(Default)]
struct State {
    stubs: Vec<(String, Stub)>,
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
        let (stub, stubbed, allowed) = {
            let state = self.lock();
            let stub = state
                .stubs
                .iter()
                .find(|(pattern, _)| matches(pattern, request.url()))
                .map(|(_, stub)| stub.clone());
            let allowed = state.allowed.iter().any(|pattern| matches(pattern, request.url()));

            (stub, !state.stubs.is_empty(), allowed)
        };

        match stub {
            Some(stub) => Answer::Faked(stub.respond(request)),
            None if allowed => Answer::Allowed,
            None if !stubbed => Answer::Faked(Ok(response().into_response(request))),
            None => Answer::Stray(Error::Invalid(format!(
                "No fake matches the request {} {}: stub it, or allow it to reach the network \
                 with `allow_stray_requests`",
                request.method(),
                request.url()
            ))),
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

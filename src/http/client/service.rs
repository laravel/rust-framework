use std::fmt;
use std::panic::Location;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::header::{self, HeaderValue};
use http::{Method, StatusCode};
use jiff::ZonedArithmetic;
use tracing::Instrument;

use super::body::Outgoing;
use super::error::redact;
use super::fake::{Answer, Fakes, Recording};
use super::request::SentBody;
use super::retry::{Retry, RetryWhen, retry_after};
use super::stream::{Body, StreamedResponse, within};
use super::{Error, InvalidRequest, PendingRequest, Request, Response};
use crate::clock::{exact_duration, system_now};
use crate::container::Registrar;
use crate::context::Context;
use crate::foundation::ServiceProvider;

type BeforeSending = Arc<dyn Fn(PendingRequest) -> PendingRequest + Send + Sync>;
type AfterResponse = Arc<dyn Fn(&Response) + Send + Sync>;
pub(super) type ConfigureTransport = Arc<dyn Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync>;

const ERROR_BODY_LIMIT: usize = 8 * 1024;

/// An HTTP client: the defaults its outgoing requests start from, hooks that see each one,
/// and the connections they share. Use the application's client through the module helpers,
/// or start requests directly with an explicitly constructed client's [`get`](Self::get) and
/// other methods. Explicit clients have their own settings and hooks, but use the current
/// application's fakes and file paths. Clones share connections until transport settings change.
///
/// | Setting | Default |
/// | --- | --- |
/// | [`timeout`](Self::timeout) | 30 seconds |
/// | [`connect_timeout`](Self::connect_timeout) | 10 seconds |
/// | [`user_agent`](Self::user_agent) | `Laravel-Rust/` and the framework's version |
///
/// The framework registers one with these defaults. Register your own, as an instance, to change
/// them. Requests reach it without waiting for a build, so they work in other services' factories:
///
/// ```
/// use laravel::Application;
/// use laravel::config::Env;
/// use laravel::http::client::Client;
/// use laravel::time::ToSpan;
///
/// let app = Application::configure()
///     .replace_env(Env::default())
///     .with_services(|app| {
///         app.instance(
///             Client::new()
///                 .timeout(10.seconds())
///                 .user_agent("Acme/1.0")
///                 .before_sending(|request| request.header("x-tenant", "acme"))
///                 .after_response(|response| tracing::debug!(status = %response.status())),
///         );
///     })
///     .create();
/// ```
#[derive(Clone)]
pub struct Client {
    timeout: Duration,
    connect_timeout: Duration,
    user_agent: Result<HeaderValue, InvalidRequest>,
    before_sending: Vec<BeforeSending>,
    after_response: Vec<AfterResponse>,
    configure_transport: Vec<ConfigureTransport>,
    transport: Arc<OnceLock<Result<reqwest::Client, InvalidRequest>>>,
}

impl Client {
    /// A client with the default settings.
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            user_agent: Ok(HeaderValue::from_static(concat!(
                "Laravel-Rust/",
                env!("CARGO_PKG_VERSION")
            ))),
            before_sending: Vec::new(),
            after_response: Vec::new(),
            configure_transport: Vec::new(),
            transport: Arc::new(OnceLock::new()),
        }
    }

    /// A client for a provider's API that follows no redirects, so credentials only reach the
    /// provider, and that the transport never retries, so a queued delivery's tries are the only ones.
    pub(crate) fn for_provider() -> Self {
        Self::new().configure_transport(|transport| {
            transport
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
        })
    }

    /// Start a `GET` request using this client's settings, hooks and shared connections.
    /// Requests still use the current application's fakes and file paths.
    ///
    /// ```no_run
    /// use laravel::http::client::Client;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let client = Client::new().user_agent("Acme/1.0");
    /// let response = client.get("https://example.com/users").await?;
    /// # Ok(()) }
    /// ```
    pub fn get(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::GET, url)
    }

    /// Start a `HEAD` request using this client.
    pub fn head(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::HEAD, url)
    }

    /// Start a `POST` request using this client.
    pub fn post(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::POST, url)
    }

    /// Start a `PUT` request using this client.
    pub fn put(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::PUT, url)
    }

    /// Start a `PATCH` request using this client.
    pub fn patch(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::PATCH, url)
    }

    /// Start a `DELETE` request using this client.
    pub fn delete(&self, url: impl Into<String>) -> PendingRequest {
        self.request(Method::DELETE, url)
    }

    /// Start a request with any method using this client. The request owns a shared handle,
    /// so it can outlive this value. Clones of a client share its connection pool. Changing
    /// transport settings on one clone gives that clone a new pool.
    pub fn request(&self, method: Method, url: impl Into<String>) -> PendingRequest {
        PendingRequest {
            method,
            url: Some(url.into()),
            client: Some(Arc::new(self.clone())),
            ..PendingRequest::new()
        }
    }

    /// Start a reusable request template using this client and base URL.
    ///
    /// ```no_run
    /// use laravel::http::client::Client;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let api = Client::new().base_url("https://api.example.com").token("secret");
    /// let response = api.get("/users").await?;
    /// # Ok(()) }
    /// ```
    pub fn base_url(&self, url: impl Into<String>) -> PendingRequest {
        PendingRequest {
            base_url: Some(url.into()),
            client: Some(Arc::new(self.clone())),
            ..PendingRequest::new()
        }
    }

    /// Wait this long for each response, including its body, unless a request sets its own
    /// [`timeout`](PendingRequest::timeout), such as `10.seconds()`. Zero means no limit.
    #[must_use]
    pub fn timeout(mut self, timeout: impl Into<ZonedArithmetic>) -> Self {
        self.timeout = exact_duration(timeout);
        self
    }

    /// Wait this long to connect to a server. Zero means no limit.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: impl Into<ZonedArithmetic>) -> Self {
        self.connect_timeout = exact_duration(timeout);
        self.transport = Arc::new(OnceLock::new());
        self
    }

    /// Configure the underlying reqwest transport, such as its certificates, proxy or redirect
    /// policy. Callbacks run in order when the transport is built, after the client's connect
    /// timeout is set. Concurrent first requests may run them concurrently, so keep them free of
    /// side effects. Request timeouts, hooks, retries and fakes still apply. Set response deadlines
    /// with [`timeout`](Self::timeout): a timeout set on the transport also limits streamed
    /// responses, even when the client's timeout is zero.
    ///
    /// ```
    /// use laravel::http::client::{Client, reqwest};
    ///
    /// let client = Client::new()
    ///     .configure_transport(|transport| transport.redirect(reqwest::redirect::Policy::none()));
    /// ```
    #[must_use]
    pub fn configure_transport(
        mut self,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync + 'static,
    ) -> Self {
        self.configure_transport.push(Arc::new(configure));
        self.transport = Arc::new(OnceLock::new());
        self
    }

    /// Send this `User-Agent` with requests that don't set their own. A value that isn't a valid
    /// header fails each request the client sends with [`Error::Invalid`].
    #[must_use]
    pub fn user_agent(mut self, user_agent: &str) -> Self {
        self.user_agent = HeaderValue::try_from(user_agent)
            .map_err(|_| InvalidRequest::new("the client's user agent isn't a valid header value"));
        self
    }

    /// Change every request before it's sent, such as to add a header. Hooks run in the order
    /// they were added, once for each request, before client defaults and body headers are applied.
    /// Inspect the request's [`url`](PendingRequest::url), [`method`](PendingRequest::method),
    /// [`header_value`](PendingRequest::header_value) or [`body_bytes`](PendingRequest::body_bytes)
    /// to limit a hook to one API or sign its buffered body. Later hooks can still change the
    /// request, so add a signing hook last.
    ///
    /// ```
    /// use laravel::http::client::Client;
    ///
    /// let client = Client::new().before_sending(|request| {
    ///     if request.url().is_ok_and(|url| url.host_str() == Some("api.example.com")) {
    ///         request.token("secret")
    ///     } else {
    ///         request
    ///     }
    /// });
    /// ```
    #[must_use]
    pub fn before_sending(mut self, hook: impl Fn(PendingRequest) -> PendingRequest + Send + Sync + 'static) -> Self {
        self.before_sending.push(Arc::new(hook));
        self
    }

    /// See every response, including each retried attempt's and faked ones, such as to
    /// record metrics. The hook sees a [streamed](PendingRequest::stream) response from the
    /// network as it begins, without its body. If the response's status fails the request, the
    /// hook sees its diagnostic body instead.
    #[must_use]
    pub fn after_response(mut self, hook: impl Fn(&Response) + Send + Sync + 'static) -> Self {
        self.after_response.push(Arc::new(hook));
        self
    }

    async fn open(
        &self,
        pending: PendingRequest,
        context: &Context,
        streaming: bool,
    ) -> Result<StreamedResponse, Error> {
        let pending = self.before_sending.iter().fold(pending, |pending, hook| hook(pending));
        #[cfg_attr(
            not(feature = "opentelemetry"),
            expect(unused_mut, reason = "only propagating traces changes it")
        )]
        let mut request = self.prepare(pending, &context.config().app.base_path, streaming)?;
        let (method, url) = (&request.head.method, &request.head.url);
        let span = tracing::info_span!(
            target: "laravel::http::client",
            "http_client",
            method = %method,
            url = %redact(url),
            status = tracing::field::Empty,
            otel.name = %method,
            otel.kind = "client",
            otel.status_code = tracing::field::Empty,
            http.request.method = %method,
            http.response.status_code = tracing::field::Empty,
            http.request.resend_count = tracing::field::Empty,
            url.full = %redact(url),
            server.address = url.host_str(),
            server.port = url.port_or_known_default().map(i64::from),
        );
        #[cfg(feature = "opentelemetry")]
        crate::foundation::opentelemetry::propagate(&span, &mut request.head.headers);

        let outcome = self
            .attempts(&request, context.http_client_fakes())
            .instrument(span.clone())
            .await;
        if outcome.as_ref().map_or(true, StreamedResponse::failed) {
            span.record("otel.status_code", "error");
        }

        outcome
    }

    fn prepare(&self, pending: PendingRequest, base_path: &Path, streaming: bool) -> Result<Prepared, Error> {
        let user_agent = match (&pending.invalid, &self.user_agent) {
            (Some(invalid), _) | (None, Err(invalid)) => {
                return Err(Error::Invalid(InvalidRequest {
                    message: format!("the HTTP request is invalid: {}", invalid.message),
                    ..invalid.clone()
                }));
            }
            (None, Ok(user_agent)) => user_agent,
        };
        let url = pending.url()?;
        let mut headers = pending.headers;
        headers.entry(header::USER_AGENT).or_insert_with(|| user_agent.clone());
        let body = Outgoing::prepare(&pending.payload, &pending.attachments, &mut headers, base_path)?;

        Ok(Prepared {
            head: Request {
                method: pending.method,
                url,
                headers,
                body: SentBody::Bytes(Bytes::new()),
            },
            body,
            timeout: pending.timeout.unwrap_or(self.timeout),
            total_timeout: pending.total_timeout,
            streaming,
            ensure_successful: pending.ensure_successful,
            retry: pending.retry,
            retry_when: pending.retry_when,
            configure_transport: pending.configure_transport,
            transport: OnceLock::new(),
        })
    }

    async fn attempts(&self, request: &Prepared, fakes: &Fakes) -> Result<StreamedResponse, Error> {
        let deadline = request
            .total_timeout
            .and_then(|total| Instant::now().checked_add(total));
        let mut attempt = 1;
        loop {
            // A zero limit means none, so time that has run out still leaves the shortest limit...
            let limit = match deadline.map(|deadline| deadline.saturating_duration_since(Instant::now())) {
                Some(left) if request.timeout.is_zero() || left < request.timeout => left.max(Duration::from_nanos(1)),
                _ => request.timeout,
            };
            let (outcome, faked) = self.attempt(request, limit, fakes.active().as_deref()).await;

            if let (Some(retry), Err(error @ (Error::Connection(_) | Error::Status(_)))) = (request.retry, &outcome)
                && attempt < retry.times
                && request.retry_when.as_ref().is_none_or(|when| when(error, attempt))
                && let Some(delay) = retry_delay(retry, error, attempt, deadline, request.timeout)
            {
                log_retry(&request.head, error, attempt, delay);
                if !faked {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
                continue;
            }

            return outcome;
        }
    }

    /// Send one attempt, and say whether a fake answered it rather than the network.
    async fn attempt(
        &self,
        request: &Prepared,
        limit: Duration,
        fake: Option<&Recording>,
    ) -> (Result<StreamedResponse, Error>, bool) {
        let started = Instant::now();
        let (outcome, faked, sent) = match fake {
            None => (self.dispatch(request, limit).await, false, None),
            Some(recording) => {
                let sent = match request.body.snapshot(request.head.clone()).await {
                    Ok(sent) => sent,
                    Err(error) => return (Err(error), true),
                };
                let (outcome, faked) = match recording.answer(&sent) {
                    Answer::Faked(outcome) => (outcome.map(StreamedResponse::from), true),
                    Answer::Allowed => (self.dispatch(request, limit).await, false),
                    Answer::Stray(error) => return (Err(error), true),
                };
                (outcome, faked, Some((recording, sent)))
            }
        };
        let outcome = match outcome {
            Ok(response) if request.streaming && request.rejects(&response) => Ok(diagnostic(response).await),
            outcome => outcome,
        };
        if let Some((recording, sent)) = sent {
            recording.record(&sent, outcome.as_ref().ok().map(StreamedResponse::so_far));
        }
        log(&request.head, outcome.as_ref().map(|response| response.status), started);

        if let Ok(response) = &outcome
            && !self.after_response.is_empty()
        {
            let response = response.so_far();
            for hook in &self.after_response {
                hook(&response);
            }
        }

        let outcome = match outcome {
            Ok(response) if request.rejects(&response) => Err(Error::Status(Box::new(response.so_far()))),
            outcome => outcome,
        };

        (outcome, faked)
    }

    /// Send the request over the network, waiting up to `limit` for the response, or for a streamed one to begin.
    async fn dispatch(&self, request: &Prepared, limit: Duration) -> Result<StreamedResponse, Error> {
        let (url, timeout) = (&request.head.url, request.timeout);
        let transport = self
            .transport(request)
            .map_err(|invalid| Error::Invalid(invalid.clone()))?;

        let builder = transport
            .request(request.head.method.clone(), url.clone())
            .headers(request.head.headers.clone());
        let builder = request.body.apply(&request.head, builder).await?;

        // A stream's body is handed over unread, and its timeout limits each wait for more...
        within(limit, url, async {
            let response = builder.send().await?;
            let (status, headers, url) = (response.status(), response.headers().clone(), response.url().clone());
            let body = if request.streaming {
                Body::Network(response, timeout)
            } else {
                Body::Read(response.bytes().await?)
            };

            Ok(StreamedResponse {
                status,
                headers,
                url,
                body,
            })
        })
        .await
    }

    fn transport<'a>(&'a self, request: &'a Prepared) -> Result<&'a reqwest::Client, &'a InvalidRequest> {
        let cache = if request.configure_transport.is_empty() {
            &*self.transport
        } else {
            &request.transport
        };
        if let Some(transport) = cache.get() {
            return transport.as_ref();
        }

        let mut builder = reqwest::Client::builder();
        if !self.connect_timeout.is_zero() {
            builder = builder.connect_timeout(self.connect_timeout);
        }
        for configure in self.configure_transport.iter().chain(&request.configure_transport) {
            builder = configure(builder);
        }
        let transport = builder
            .build()
            .map_err(|error| InvalidRequest::new("the HTTP client couldn't be created").with_source(error));

        cache.get_or_init(|| transport).as_ref()
    }
}

pub(super) async fn open(
    mut pending: PendingRequest,
    caller: &'static Location<'static>,
    streaming: bool,
) -> Result<StreamedResponse, Error> {
    let context = Context::expect_for("laravel::http::client", caller);
    let Some(client) = pending.client.take().or_else(|| context.services().built::<Client>()) else {
        panic!(
            "`laravel::http::client` needs `laravel::http::client::Client` registered with `app.instance(..)` \
             (called at {caller})"
        )
    };

    client.open(pending, &context, streaming).await
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("user_agent", &self.user_agent)
            .field("before_sending", &self.before_sending.len())
            .field("after_response", &self.after_response.len())
            .finish_non_exhaustive()
    }
}

struct Prepared {
    head: Request,
    body: Outgoing,
    timeout: Duration,
    total_timeout: Option<Duration>,
    streaming: bool,
    ensure_successful: bool,
    retry: Option<Retry>,
    retry_when: Option<RetryWhen>,
    configure_transport: Vec<ConfigureTransport>,
    transport: OnceLock<Result<reqwest::Client, InvalidRequest>>,
}

impl Prepared {
    fn rejects(&self, response: &StreamedResponse) -> bool {
        self.ensure_successful && !response.successful()
    }
}

/// Read enough of a rejected streamed response's body to explain the failure.
async fn diagnostic(mut response: StreamedResponse) -> StreamedResponse {
    response.body = match response.body {
        Body::Read(mut body) => {
            body.truncate(ERROR_BODY_LIMIT);
            Body::Read(body)
        }
        Body::Network(mut network, idle) => {
            let mut body = BytesMut::new();
            // A diagnostic body mustn't hide a known status, or grow without a bound...
            let _ = within(idle, &response.url, async {
                while body.len() < ERROR_BODY_LIMIT {
                    let Some(chunk) = network.chunk().await? else {
                        break;
                    };
                    let length = chunk.len().min(ERROR_BODY_LIMIT - body.len());
                    body.extend_from_slice(&chunk[..length]);
                }
                Ok(())
            })
            .await;
            Body::Read(body.freeze())
        }
    };

    response
}

/// How long to wait before the next attempt: what a `429` or `503` response asks for, or else
/// the backoff. `None` when the wait would outlast the request's deadline or, without one, when
/// the response asks for longer than an attempt's timeout.
fn retry_delay(
    retry: Retry,
    error: &Error,
    attempt: u32,
    deadline: Option<Instant>,
    timeout: Duration,
) -> Option<Duration> {
    let asked = error
        .response()
        .and_then(|response| retry_after(response.status(), response.headers(), system_now()));
    let delay = asked.unwrap_or_else(|| retry.backoff.delay(attempt));
    let fits = match deadline {
        Some(deadline) => Instant::now()
            .checked_add(delay)
            .is_some_and(|resume| resume < deadline),
        // Without a deadline, a server asking for an hour mustn't hold the request for one...
        None => asked.is_none_or(|asked| timeout.is_zero() || asked <= timeout),
    };

    fits.then_some(delay)
}

fn log_retry(request: &Request, error: &Error, attempt: u32, delay: Duration) {
    let delay_ms = crate::foundation::logging::duration_ms(delay);
    let (method, url) = (&request.method, redact(&request.url));
    tracing::Span::current().record("http.request.resend_count", i64::from(attempt));

    tracing::info!(target: "laravel::http::client", attempt, %error, delay_ms, "Retrying {method} {url} in {delay:.1?}");
}

fn log(request: &Request, outcome: Result<StatusCode, &Error>, started: Instant) {
    let elapsed = started.elapsed();
    let duration_ms = crate::foundation::logging::duration_ms(elapsed);
    let (method, url) = (&request.method, redact(&request.url));

    match outcome {
        Ok(status) => {
            let status = status.as_u16();
            let span = tracing::Span::current();
            span.record("status", status);
            span.record("http.response.status_code", i64::from(status));
            tracing::debug!(target: "laravel::http::client", status, duration_ms, "{method} {url} {status} {elapsed:.1?}");
        }
        Err(error) => {
            tracing::debug!(target: "laravel::http::client", %error, duration_ms, "{method} {url} failed {elapsed:.1?}");
        }
    }
}

pub(crate) struct ClientServiceProvider;

impl ServiceProvider for ClientServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Client::new());
    }
}

use std::fmt;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::header::{self, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use jiff::ZonedArithmetic;
use tracing::Instrument;
use url::Url;

use super::body::Outgoing;
use super::error::redact;
use super::fake::{Answer, Fakes, Recording};
use super::stream::{Body, StreamedResponse, within};
use super::{ConnectionError, Error, InvalidRequest, PendingRequest, Request, Response};
use crate::clock::exact_duration;
use crate::container::{Inject, Registrar};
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
/// | [`user_agent`](Self::user_agent) | `Laravel-Omega/` and the framework's version |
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
    transport: Arc<OnceLock<Result<reqwest::Client, String>>>,
}

impl Client {
    /// A client with the default settings.
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            user_agent: Ok(HeaderValue::from_static(concat!(
                "Laravel-Omega/",
                env!("CARGO_PKG_VERSION")
            ))),
            before_sending: Vec::new(),
            after_response: Vec::new(),
            configure_transport: Vec::new(),
            transport: Arc::new(OnceLock::new()),
        }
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
    /// [`timeout`](PendingRequest::timeout). Pass a span such as `10.seconds()`, or a
    /// `std::time::Duration`. Zero means no limit.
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
    /// side effects. Request timeouts, hooks, retries and fakes still apply.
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
    /// to limit a hook to one API or sign its buffered body.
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

    pub(super) fn current(helper: &str, caller: &Location<'_>, client: Option<Arc<Client>>) -> Sender {
        let Some(context) = Context::current() else {
            panic!(
                "`{helper}` can only be used inside the application: while it handles a request, \
                 or in `Application::scope` (called at {caller})"
            )
        };
        let Some(client) = client.or_else(|| context.services().built()) else {
            panic!(
                "`{helper}` needs `laravel::http::client::Client` registered with `app.instance(..)` \
                 (called at {caller})"
            )
        };

        Sender {
            client: Inject::new(client),
            fakes: Arc::clone(context.http_client_fakes()),
            base_path: context.config().app.base_path.clone(),
        }
    }

    async fn open(&self, pending: PendingRequest, sender: &Sender, streaming: bool) -> Result<Opened, Error> {
        let pending = self.before_sending.iter().fold(pending, |pending, hook| hook(pending));
        #[cfg_attr(
            not(feature = "opentelemetry"),
            expect(unused_mut, reason = "only propagating traces changes it")
        )]
        let mut request = self.prepare(&pending, &sender.base_path)?;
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
            url.full = %redact(url),
            server.address = url.host_str(),
            server.port = url.port_or_known_default().map(i64::from),
        );
        #[cfg(feature = "opentelemetry")]
        crate::foundation::opentelemetry::propagate(&span, &mut request.head.headers);

        let outcome = self
            .attempts(&pending, &request, &sender.fakes, streaming)
            .instrument(span.clone())
            .await;
        let failed = match &outcome {
            Ok(opened) => opened.status.is_client_error() || opened.status.is_server_error(),
            Err(_) => true,
        };
        if failed {
            span.record("otel.status_code", "error");
        }

        outcome
    }

    fn prepare(&self, pending: &PendingRequest, base_path: &Path) -> Result<Prepared, Error> {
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
        let mut headers = pending.headers.clone();
        headers.entry(header::USER_AGENT).or_insert_with(|| user_agent.clone());
        let body = Outgoing::prepare(&pending.payload, &pending.attachments, &mut headers, base_path)?;

        Ok(Prepared {
            head: Request {
                method: pending.method.clone(),
                url,
                headers,
                body: Bytes::new(),
                fields: Vec::new(),
                files: Vec::new(),
            },
            body,
            configure_transport: pending.configure_transport.clone(),
            transport: OnceLock::new(),
        })
    }

    async fn attempts(
        &self,
        pending: &PendingRequest,
        request: &Prepared,
        fakes: &Fakes,
        streaming: bool,
    ) -> Result<Opened, Error> {
        let times = pending.retry.map_or(1, |retry| retry.times);
        let timeout = pending.timeout.unwrap_or(self.timeout);
        let check_status = pending.ensure_successful || pending.retry.is_some();

        let mut attempt = 1;
        loop {
            let fake = fakes.active();
            let outcome = self
                .attempt(request, timeout, fake.as_deref(), streaming, check_status)
                .await;

            if attempt < times
                && let Some(retry) = pending.retry
                && should_retry(pending, &outcome, attempt)
            {
                if fake.is_none() {
                    tokio::time::sleep(retry.backoff.delay(attempt)).await;
                }
                attempt += 1;
                continue;
            }

            return match outcome {
                Ok(opened) if check_status && !opened.status.is_success() => {
                    Err(Error::Status(Box::new(opened.so_far())))
                }
                outcome => outcome,
            };
        }
    }

    async fn attempt(
        &self,
        request: &Prepared,
        timeout: Duration,
        fake: Option<&Recording>,
        streaming: bool,
        check_status: bool,
    ) -> Result<Opened, Error> {
        let started = Instant::now();
        let outcome = match fake {
            None => self.dispatch(request, timeout, streaming, check_status).await,
            Some(recording) => {
                let sent = request.body.snapshot(request.head.clone()).await?;
                let outcome = match recording.answer(&sent) {
                    Answer::Faked(outcome) => outcome.map(|response| {
                        let mut opened = Opened::from(response);
                        if streaming
                            && check_status
                            && !opened.status.is_success()
                            && let Body::Read(body) = &mut opened.body
                        {
                            body.truncate(ERROR_BODY_LIMIT);
                        }
                        opened
                    }),
                    Answer::Allowed => self.dispatch(request, timeout, streaming, check_status).await,
                    Answer::Stray(error) => return Err(error),
                };
                recording.record(&sent, outcome.as_ref().ok().map(Opened::so_far));
                outcome
            }
        };
        log(&request.head, outcome.as_ref().map(|opened| opened.status), started);

        if let Ok(opened) = &outcome
            && !self.after_response.is_empty()
        {
            let response = opened.so_far();
            for hook in &self.after_response {
                hook(&response);
            }
        }

        outcome
    }

    async fn dispatch(
        &self,
        request: &Prepared,
        timeout: Duration,
        streaming: bool,
        check_status: bool,
    ) -> Result<Opened, Error> {
        let url = &request.head.url;
        let transport = self
            .transport(request)
            .map_err(|reason| Error::Connection(ConnectionError::unavailable(url, reason)))?;

        let mut builder = transport
            .request(request.head.method.clone(), url.clone())
            .headers(request.head.headers.clone());
        if !streaming && !timeout.is_zero() {
            builder = builder.timeout(timeout);
        }
        let builder = request.body.apply(builder).await?;

        let mut response = within(timeout, url, builder.send()).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let final_url = response.url().clone();
        let body = if streaming && check_status && !status.is_success() {
            let mut body = BytesMut::new();
            // A diagnostic body mustn't hide a known status, or grow without a bound...
            let _ = within(timeout, url, async {
                while body.len() < ERROR_BODY_LIMIT {
                    let Some(chunk) = response.chunk().await? else {
                        break;
                    };
                    let length = chunk.len().min(ERROR_BODY_LIMIT - body.len());
                    body.extend_from_slice(&chunk[..length]);
                }
                Ok(())
            })
            .await;
            Body::Read(body.freeze())
        } else if streaming {
            Body::Network(response, timeout)
        } else {
            Body::Read(within(timeout, url, response.bytes()).await?)
        };

        Ok(Opened {
            status,
            headers,
            url: final_url,
            body,
        })
    }

    fn transport<'a>(&'a self, request: &'a Prepared) -> Result<&'a reqwest::Client, String> {
        let cache = if request.configure_transport.is_empty() {
            &*self.transport
        } else {
            &request.transport
        };
        if let Some(transport) = cache.get() {
            return transport.as_ref().map_err(Clone::clone);
        }

        crate::tls::install_crypto_provider();
        let mut builder = reqwest::Client::builder();
        if !self.connect_timeout.is_zero() {
            builder = builder.connect_timeout(self.connect_timeout);
        }
        for configure in self.configure_transport.iter().chain(&request.configure_transport) {
            builder = configure(builder);
        }
        let transport = builder
            .build()
            .map_err(|error| format!("the HTTP client couldn't be created: {error}"));

        cache.get_or_init(|| transport).as_ref().map_err(Clone::clone)
    }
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

pub(super) struct Sender {
    client: Inject<Client>,
    fakes: Arc<Fakes>,
    base_path: PathBuf,
}

impl Sender {
    pub(super) async fn send(self, pending: PendingRequest) -> Result<Response, Error> {
        let opened = self.client.open(pending, &self, false).await?;

        Ok(opened.into_response())
    }

    pub(super) async fn stream(self, pending: PendingRequest) -> Result<StreamedResponse, Error> {
        let Opened {
            status,
            headers,
            url,
            body,
        } = self.client.open(pending, &self, true).await?;

        Ok(StreamedResponse::new(status, headers, url, body))
    }
}

struct Prepared {
    head: Request,
    body: Outgoing,
    configure_transport: Vec<ConfigureTransport>,
    transport: OnceLock<Result<reqwest::Client, String>>,
}

struct Opened {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    body: Body,
}

impl Opened {
    fn so_far(&self) -> Response {
        let body = match &self.body {
            Body::Read(body) => body.clone(),
            Body::Network(..) => Bytes::new(),
        };

        Response::new(self.status, self.headers.clone(), body, self.url.clone())
    }

    fn into_response(self) -> Response {
        let Body::Read(body) = self.body else {
            unreachable!("buffered requests read their body before returning");
        };

        Response::new(self.status, self.headers, body, self.url)
    }
}

impl From<Response> for Opened {
    fn from(response: Response) -> Self {
        let (status, headers, body, url) = response.into_parts();

        Self {
            status,
            headers,
            url,
            body: Body::Read(body),
        }
    }
}

fn should_retry(pending: &PendingRequest, outcome: &Result<Opened, Error>, attempt: u32) -> bool {
    let status;
    let error = match outcome {
        Ok(opened) if opened.status.is_success() => return false,
        Ok(opened) => {
            status = Error::Status(Box::new(opened.so_far()));
            &status
        }
        Err(error @ Error::Connection(_)) => error,
        Err(_) => return false,
    };

    pending.retry_when.as_ref().is_none_or(|when| when(error, attempt))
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

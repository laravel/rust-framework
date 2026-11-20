use std::fmt;
use std::panic::Location;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http::Method;
use http::header::{self, HeaderValue};
use jiff::ZonedDateTimeArithmetic;
use tracing::Instrument;

use super::body::Outgoing;
use super::error::redact;
use super::request::SentBody;
use super::sending::Prepared;
use super::stream::StreamedResponse;
use super::{Error, InvalidRequest, PendingRequest, Request, Response};
use crate::clock::exact_duration;
use crate::container::Registrar;
use crate::context::Context;
use crate::foundation::ServiceProvider;

type BeforeSending = Arc<dyn Fn(PendingRequest) -> PendingRequest + Send + Sync>;
type AfterResponse = Arc<dyn Fn(&Response) + Send + Sync>;
pub(super) type ConfigureTransport = Arc<dyn Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync>;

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
    pub(super) after_response: Vec<AfterResponse>,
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
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.timeout = exact_duration(timeout);
        self
    }

    /// Wait this long to connect to a server. Zero means no limit.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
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
        crate::foundation::telemetry::propagate(&span, &mut request.head.headers);

        let outcome = request
            .send(self, context.part::<crate::http::client::Fakes>())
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

    pub(super) fn transport<'a>(&'a self, request: &'a Prepared) -> Result<&'a reqwest::Client, &'a InvalidRequest> {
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

pub(crate) struct ClientServiceProvider;

impl ServiceProvider for ClientServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Client::new());
    }
}

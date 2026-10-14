use std::fmt;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{self, HeaderValue};
use http::{HeaderMap, StatusCode};
use jiff::ZonedArithmetic;
use tracing::Instrument;
use url::Url;

use super::body::Outgoing;
use super::error::redact;
use super::fake::{Answer, Fakes, Recording};
use super::stream::{Body, StreamedResponse, within};
use super::template;
use super::{ConnectionError, Error, PendingRequest, Request, Response};
use crate::clock::exact_duration;
use crate::container::{Inject, Registrar};
use crate::context::Context;
use crate::foundation::ServiceProvider;

type BeforeSending = Arc<dyn Fn(PendingRequest) -> PendingRequest + Send + Sync>;
type AfterResponse = Arc<dyn Fn(&Response) + Send + Sync>;

/// The application's HTTP client: the defaults every outgoing request starts from, hooks that
/// see each one, and the connections they share.
///
/// | Setting | Default |
/// | --- | --- |
/// | [`timeout`](Self::timeout) | 30 seconds |
/// | [`connect_timeout`](Self::connect_timeout) | 10 seconds |
/// | [`user_agent`](Self::user_agent) | `Laravel-Omega/` and the framework's version |
///
/// The framework registers one with these defaults. Register your own, as an instance, to change
/// them; requests reach it without waiting for a build, so they work in other services' factories:
///
/// ```
/// use laravel::Application;
/// use laravel::config::Env;
/// use laravel::http::client::Client;
/// use laravel::time::ToSpan;
///
/// let app = Application::configure()
///     .with_env(Env::default())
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
pub struct Client {
    timeout: Duration,
    connect_timeout: Duration,
    user_agent: HeaderValue,
    before_sending: Vec<BeforeSending>,
    after_response: Vec<AfterResponse>,
    /// Built on first use, so applications that never send a request never load certificates.
    transport: OnceLock<Result<reqwest::Client, String>>,
}

impl Client {
    /// A client with the default settings.
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            user_agent: HeaderValue::from_static(concat!("Laravel-Omega/", env!("CARGO_PKG_VERSION"))),
            before_sending: Vec::new(),
            after_response: Vec::new(),
            transport: OnceLock::new(),
        }
    }

    /// Wait this long for each response, including its body, unless a request sets its own
    /// [`timeout`](PendingRequest::timeout): a span such as `10.seconds()`, or a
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
        self
    }

    /// Send this `User-Agent` with requests that don't set their own.
    ///
    /// # Panics
    ///
    /// Panics when it isn't a valid header value.
    #[must_use]
    #[track_caller]
    pub fn user_agent(mut self, user_agent: &str) -> Self {
        self.user_agent = HeaderValue::try_from(user_agent).expect("the user agent should be a valid header value");
        self
    }

    /// Change every request before it's sent, such as to add a header. Hooks run in the order
    /// they were added, once for each request, before its URL is resolved.
    #[must_use]
    pub fn before_sending(mut self, hook: impl Fn(PendingRequest) -> PendingRequest + Send + Sync + 'static) -> Self {
        self.before_sending.push(Arc::new(hook));
        self
    }

    /// See every response, including each retried attempt's and faked ones, such as to
    /// record metrics. A [streamed](PendingRequest::stream) response from the network is seen
    /// as it begins, without its body.
    #[must_use]
    pub fn after_response(mut self, hook: impl Fn(&Response) + Send + Sync + 'static) -> Self {
        self.after_response.push(Arc::new(hook));
        self
    }

    /// What sending a request needs from the current application, for a helper called at
    /// `caller`. The client is registered as an instance, so requests reach it without waiting
    /// for a build, including from factories.
    pub(super) fn current(helper: &str, caller: &Location<'_>) -> Sender {
        let Some(context) = Context::current() else {
            panic!(
                "`{helper}` can only be used inside the application: while it handles a request, \
                 or in `Application::scope` (called at {caller})"
            )
        };
        let Some(client) = context.services().built() else {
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

    /// Send the request, through its hooks, fakes and retries, until its response begins: with
    /// `streaming`, a successful response's body is left to arrive.
    async fn open(&self, pending: PendingRequest, sender: &Sender, streaming: bool) -> Result<Opened, Error> {
        let pending = self.before_sending.iter().fold(pending, |pending, hook| hook(pending));
        let request = self.prepare(&pending, &sender.base_path)?;
        let span = tracing::info_span!(
            target: "laravel::http::client",
            "http_client",
            method = %request.head.method,
            url = %redact(&request.head.url),
            status = tracing::field::Empty,
        );

        self.attempts(&pending, &request, &sender.fakes, streaming)
            .instrument(span)
            .await
    }

    /// The request to send: its final URL and body, with the client's headers.
    fn prepare(&self, pending: &PendingRequest, base_path: &Path) -> Result<Prepared, Error> {
        if let Some(reason) = &pending.invalid {
            return Err(Error::Invalid(format!("The HTTP request is invalid: {reason}")));
        }
        let Some(url) = &pending.url else {
            return Err(Error::Invalid(
                "The HTTP request has no URL: start it with a verb, such as `get(url)`".to_owned(),
            ));
        };

        let mut url = resolve(pending.base_url.as_deref(), url, &pending.url_parameters)?;
        append_query(&mut url, &pending.query);
        let mut headers = pending.headers.clone();
        headers
            .entry(header::USER_AGENT)
            .or_insert_with(|| self.user_agent.clone());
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
        })
    }

    /// Send the request until it succeeds, can't be retried or runs out of attempts.
    async fn attempts(
        &self,
        pending: &PendingRequest,
        request: &Prepared,
        fakes: &Fakes,
        streaming: bool,
    ) -> Result<Opened, Error> {
        let times = pending.retry.map_or(1, |retry| retry.times);
        let timeout = pending.timeout.unwrap_or(self.timeout);

        let mut attempt = 1;
        loop {
            let fake = fakes.active();
            let outcome = self.attempt(request, timeout, fake.as_deref(), streaming).await;

            if attempt < times
                && let Some(retry) = pending.retry
                && should_retry(pending, &outcome, attempt)
            {
                // Faked requests don't wait, so tests of retries stay fast...
                if fake.is_none() {
                    tokio::time::sleep(retry.backoff.delay(attempt)).await;
                }
                attempt += 1;
                continue;
            }

            return match outcome {
                Ok(opened) if (pending.ensure_successful || times > 1) && !opened.status.is_success() => {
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
    ) -> Result<Opened, Error> {
        let started = Instant::now();
        let outcome = match fake {
            None => self.dispatch(request, timeout, streaming).await,
            Some(recording) => {
                let sent = request.body.snapshot(request.head.clone()).await?;
                let outcome = match recording.answer(&sent) {
                    Answer::Faked(outcome) => outcome.map(Opened::from),
                    Answer::Allowed => self.dispatch(request, timeout, streaming).await,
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

    /// Send the request over the network. The body is read, unless it's streaming and successful.
    async fn dispatch(&self, request: &Prepared, timeout: Duration, streaming: bool) -> Result<Opened, Error> {
        let url = &request.head.url;
        let transport = self
            .transport()
            .map_err(|reason| Error::Connection(ConnectionError::unavailable(url, reason)))?;

        let mut builder = transport
            .request(request.head.method.clone(), url.clone())
            .headers(request.head.headers.clone());
        // A buffered response's timeout covers its whole body; a stream's covers each wait instead...
        if !streaming && !timeout.is_zero() {
            builder = builder.timeout(timeout);
        }
        let builder = request.body.apply(builder).await?;

        let response = within(timeout, url, builder.send()).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let final_url = response.url().clone();
        let body = if streaming && status.is_success() {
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

    fn transport(&self) -> Result<&reqwest::Client, String> {
        self.transport
            .get_or_init(|| {
                let mut builder = reqwest::Client::builder();
                if !self.connect_timeout.is_zero() {
                    builder = builder.connect_timeout(self.connect_timeout);
                }
                builder
                    .build()
                    .map_err(|error| format!("the HTTP client couldn't be created: {error}"))
            })
            .as_ref()
            .map_err(Clone::clone)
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

/// Resolve a request's URL: absolute URLs are used as they are, others join the base URL, and
/// then its placeholders are filled.
fn resolve(base_url: Option<&str>, url: &str, parameters: &[(String, String)]) -> Result<Url, Error> {
    let joined = match base_url {
        Some(base_url) if !url.starts_with("http://") && !url.starts_with("https://") => {
            format!("{}/{}", base_url.trim_end_matches('/'), url.trim_start_matches('/'))
        }
        _ => url.to_owned(),
    };
    let url = template::expand(&joined, parameters).map_err(Error::Invalid)?;

    Url::parse(&url).map_err(|error| match error {
        url::ParseError::RelativeUrlWithoutBase => Error::Invalid(format!(
            "The HTTP request's URL `{url}` isn't absolute, and the request has no base URL"
        )),
        error => Error::Invalid(format!("The HTTP request's URL `{url}` isn't valid: {error}")),
    })
}

fn append_query(url: &mut Url, query: &[String]) {
    if query.is_empty() {
        return;
    }

    let query: Vec<&str> = url
        .query()
        .filter(|existing| !existing.is_empty())
        .into_iter()
        .chain(query.iter().map(String::as_str))
        .collect();
    url.set_query(Some(&query.join("&")));
}

/// What sending a request needs from its application.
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

/// A request ready to send: its method, URL and headers, and its body, whose files are only
/// read as each attempt sends it.
struct Prepared {
    head: Request,
    body: Outgoing,
}

/// A response as it begins, whose body may still be arriving.
struct Opened {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    body: Body,
}

impl Opened {
    /// The response so far, for hooks, fakes and errors: without a body that's still arriving.
    fn so_far(&self) -> Response {
        let body = match &self.body {
            Body::Read(body) => body.clone(),
            Body::Network(..) => Bytes::new(),
        };

        Response::new(self.status, self.headers.clone(), body, self.url.clone())
    }

    /// The whole response, for a request that read its body.
    fn into_response(self) -> Response {
        let body = match self.body {
            Body::Read(body) => body,
            // Only streaming requests leave a body unread...
            Body::Network(..) => Bytes::new(),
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

/// Whether a failed attempt may be retried: one that got no response or a status outside `2xx`.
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
    let duration_ms = (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0;
    let (method, url) = (&request.method, redact(&request.url));

    match outcome {
        Ok(status) => {
            let status = status.as_u16();
            tracing::Span::current().record("status", status);
            tracing::debug!(target: "laravel::http::client", status, duration_ms, "{method} {url} {status} {elapsed:.1?}");
        }
        Err(error) => {
            tracing::debug!(target: "laravel::http::client", %error, duration_ms, "{method} {url} failed {elapsed:.1?}");
        }
    }
}

/// Registers the default [`Client`]; an application's own registration replaces it.
pub(crate) struct ClientServiceProvider;

impl ServiceProvider for ClientServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Client::new());
    }
}

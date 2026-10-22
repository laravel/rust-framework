//! The incoming request.

use std::error::Error as StdError;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequest, OriginalUri};
use bytes::Bytes;
use http::request::Parts;
use http::{HeaderMap, Method, StatusCode, Uri, header};
use http_body_util::LengthLimitError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sync_wrapper::SyncWrapper;

use super::input::{self, Transforms};
use super::upload::{self, Files, UploadedFile};
use crate::config::Config;
use crate::crypt::{AppEncrypter, Encrypter, KeyError};
use crate::error::{Error, Result};
use crate::http::middleware::TrustedClient;
use crate::routing::{CurrentRoute, Group, RouteHandler, signed};
use crate::session::Session;
use crate::str::resembles;
use crate::url::InvalidSignature;
use crate::validation::PASSWORD_FIELDS;

/// The configuration of requests handled outside of an application, such
/// as in unit tests: the defaults, without reading the environment.
static DEFAULT_CONFIG: LazyLock<Arc<Config>> = LazyLock::new(Arc::default);

/// The configuration of the application handling a request.
pub fn config_of(extensions: &http::Extensions) -> &Arc<Config> {
    extensions.get::<Arc<Config>>().unwrap_or(&DEFAULT_CONFIG)
}

/// An incoming request with typed input, session and URL helpers.
///
/// As a handler argument it reads the body, so input is available right
/// away: query string parameters merged with a JSON or form body. Because it's
/// an extractor that reads the body, it must be the last argument.
///
/// ```no_run
/// async fn store(request: laravel::http::Request) -> laravel::Result<String> {
///     let name = request.string("name").unwrap_or("stranger");
///     let subscribe = request.boolean("subscribe");
///
///     Ok(format!("Hello, {name}! Subscribed: {subscribe}"))
/// }
/// ```
///
/// Middleware receive one too. There, body input is read only once
/// something needs it: [`Request::load_input`], or changing input with
/// [`Request::input_mut`], [`merge`](Request::merge) or
/// [`replace`](Request::replace). Changes made in a middleware are what
/// later middleware and the handler see.
///
/// To change input whenever it's read, without reading the body to do it,
/// use [`Request::transform_input`], as `TrimStrings` does.
pub struct Request {
    parts: Parts,
    // Code reaches the body only by value or through `&mut self`, so wrapping it makes `&Request` sendable...
    body: SyncWrapper<Body>,
    loaded: Option<Loaded>,
    input: Map<String, Value>,
    files: Files,
}

/// Shows the request without its credentials. It redacts the `Cookie`, `Authorization` and
/// `Proxy-Authorization` headers and password fields, and shows the query string only as
/// input.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.parts.method)
            .field("path", &self.parts.uri.path())
            .field("headers", &RedactedHeaders(&self.parts.headers))
            .field("input", &RedactedInput(&self.input))
            .finish_non_exhaustive()
    }
}

const REDACTED: &str = "[redacted]";

struct RedactedHeaders<'a>(&'a HeaderMap);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let credentials = [header::COOKIE, header::AUTHORIZATION, header::PROXY_AUTHORIZATION];
        let headers = self.0.iter().map(|(name, value)| {
            let value: &dyn fmt::Debug = if credentials.contains(name) { &REDACTED } else { value };
            (name, value)
        });
        f.debug_map().entries(headers).finish()
    }
}

struct RedactedInput<'a>(&'a Map<String, Value>);

impl fmt::Debug for RedactedInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let input = self.0.iter().map(|(name, value)| {
            let value: &dyn fmt::Debug = if PASSWORD_FIELDS.contains(&name.as_str()) {
                &REDACTED
            } else {
                value
            };
            (name, value)
        });
        f.debug_map().entries(input).finish()
    }
}

/// The body, once it's read into input.
#[derive(Debug, Clone)]
enum Loaded {
    /// The body's bytes, exactly as sent.
    Bytes(Bytes),
    /// A multipart body, whose files went to disk rather than memory, and
    /// how much of it there was.
    Multipart { length: usize },
}

impl Loaded {
    const fn length(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Multipart { length } => *length,
        }
    }
}

/// Body input that was already read, stashed for handlers further down.
#[derive(Clone)]
struct LoadedInput {
    body: Loaded,
    input: Map<String, Value>,
    files: Files,
}

impl Request {
    /// Wrap an HTTP request.
    pub fn from_http(request: http::Request<Body>) -> Self {
        let (mut parts, body) = request.into_parts();

        let (input, loaded, files) = if let Some(loaded) = parts.extensions.remove::<LoadedInput>() {
            (loaded.input, Some(loaded.body), loaded.files)
        } else {
            let mut input = parts.uri.query().map(input::parse_form).unwrap_or_default();
            if let Some(transforms) = Transforms::of(&parts.extensions) {
                transforms.apply(&mut input);
            }
            (input, None, Files::default())
        };

        Self {
            parts,
            body: SyncWrapper::new(body),
            loaded,
            input,
            files,
        }
    }

    /// Turn back into an HTTP request, keeping any body input already read.
    pub fn into_http(mut self) -> http::Request<Body> {
        let body = match self.loaded.take() {
            Some(loaded) => {
                let replayed = match &loaded {
                    Loaded::Bytes(bytes) => Body::from(bytes.clone()),
                    Loaded::Multipart { .. } => Body::empty(),
                };
                self.parts.extensions.insert(LoadedInput {
                    body: loaded,
                    input: self.input,
                    files: self.files,
                });
                replayed
            }
            None => self.body.into_inner(),
        };

        http::Request::from_parts(self.parts, body)
    }

    /// Whether the body has been read into input.
    pub(crate) const fn is_loaded(&self) -> bool {
        self.loaded.is_some()
    }

    /// The body, for a reader that puts it back with [`Request::set_body`].
    /// The request's head, for extractors that read it, such as a middleware function's arguments.
    pub(crate) const fn parts_mut(&mut self) -> &mut Parts {
        &mut self.parts
    }

    pub(crate) fn take_body(&mut self) -> Body {
        std::mem::take(self.body.get_mut())
    }

    pub(crate) fn set_body(&mut self, body: Body) {
        self.body = SyncWrapper::new(body);
    }

    /// The most bytes the body may have: the closest
    /// [`LimitBody`](crate::http::middleware::LimitBody), or
    /// [`LimitUploads`](crate::http::middleware::LimitUploads) for a
    /// multipart form, set so far, or the default.
    pub(crate) fn max_body(&self) -> Option<usize> {
        crate::http::middleware::limits::max_body(&self.parts.extensions, &self.parts.headers)
    }

    /// Read the body and merge its JSON or form input with the query input.
    ///
    /// # Errors
    ///
    /// Fails with `413 Payload Too Large` when the body is over its
    /// [`LimitBody`](crate::http::middleware::LimitBody), 2 MB unless one says
    /// otherwise. It also fails with `413` when a multipart form is over its
    /// [`LimitUploads`](crate::http::middleware::LimitUploads), 16 MB, when the form's
    /// text fields together are over the `LimitBody`, or when a form has more fields
    /// or files than the `server` section allows. It fails with `400 Bad Request`
    /// when the body can't be read or isn't valid for its content type.
    pub async fn load_input(&mut self) -> Result<()> {
        let limit = self.max_body().unwrap_or(usize::MAX);

        if let Some(loaded) = &self.loaded {
            // Global middleware may have read the body under a larger limit than the route's...
            if loaded.length() > limit {
                return Err(Error::msg(StatusCode::PAYLOAD_TOO_LARGE, "length limit exceeded"));
            }
            return Ok(());
        }

        let body = std::mem::take(self.body.get_mut());
        let media_type = self.media_type().to_ascii_lowercase();

        if media_type == "multipart/form-data" {
            let content_type = self.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
            let server = &config_of(&self.parts.extensions).server;
            let text_limit =
                crate::http::middleware::limits::max_in_memory(&self.parts.extensions).unwrap_or(usize::MAX);
            let (body, files, length) = upload::read(body, &content_type, limit, text_limit, server).await?;
            self.merge_body_input(body);
            self.files = files;
            self.loaded = Some(Loaded::Multipart { length });
            return Ok(());
        }

        let bytes = axum::body::to_bytes(body, limit).await.map_err(|error| {
            if is_over_limit(&error) {
                Error::msg(StatusCode::PAYLOAD_TOO_LARGE, error.to_string())
            } else {
                Error::new(StatusCode::BAD_REQUEST, error)
            }
        })?;

        let max_fields = config_of(&self.parts.extensions).server.max_input_vars;
        let body = body_input(&media_type, &bytes, max_fields)?;

        self.merge_body_input(body);
        self.loaded = Some(Loaded::Bytes(bytes));
        Ok(())
    }

    fn merge_body_input(&mut self, mut body: Map<String, Value>) {
        if let Some(transforms) = Transforms::of(&self.parts.extensions) {
            transforms.apply(&mut body);
        }

        self.input.extend(body);

        // The handler consumes the request, so keep a browser form's input for invalid input to flash back...
        if !self.expects_json()
            && self.session().is_ok()
            && let Some(context) = crate::context::Context::current()
        {
            context.set_form_input(self.input.clone());
        }
    }

    /// Transform existing input and any body input read later, without
    /// loading the body first.
    ///
    /// ```
    /// use laravel::http::{Middleware, Next, Request, Response};
    /// use serde_json::Value;
    ///
    /// struct LowercaseEmails;
    ///
    /// impl Middleware for LowercaseEmails {
    ///     async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
    ///         request.transform_input(|input| {
    ///             if let Some(Value::String(email)) = input.get_mut("email") {
    ///                 *email = email.to_lowercase();
    ///             }
    ///         });
    ///
    ///         Ok(next.run(request).await)
    ///     }
    /// }
    /// ```
    ///
    /// Transforms run in the order they were added, so middleware that run
    /// first transform first.
    pub fn transform_input(&mut self, transform: impl Fn(&mut Map<String, Value>) + Send + Sync + 'static) {
        transform(&mut self.input);

        self.parts
            .extensions
            .get_or_insert_default::<Transforms>()
            .push(Arc::new(transform));
    }

    /// All input, to change for the rest of the request. Reads the body
    /// first, if it hasn't been read.
    ///
    /// # Errors
    ///
    /// Fails as [`Request::load_input`] does.
    pub async fn input_mut(&mut self) -> Result<&mut Map<String, Value>> {
        self.load_input().await?;
        Ok(&mut self.input)
    }

    /// Add input, replacing matching top-level keys. Loads the body first.
    ///
    /// ```
    /// # async fn handle(mut request: laravel::http::Request) -> laravel::Result<()> {
    /// request.merge(serde_json::json!({ "source": "import" })).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`Request::load_input`] does, or with a server error when
    /// the value doesn't serialize to a JSON object.
    pub async fn merge(&mut self, input: impl Serialize) -> Result<()> {
        let input = object(input)?;
        self.input_mut().await?.extend(input);
        Ok(())
    }

    /// Replace all input. Reads the body first, if it hasn't been read, so
    /// it isn't read into the replaced input later.
    ///
    /// # Errors
    ///
    /// Fails as [`Request::load_input`] does, or with a server error when
    /// the value doesn't serialize to a JSON object.
    pub async fn replace(&mut self, input: impl Serialize) -> Result<()> {
        let input = object(input)?;
        *self.input_mut().await? = input;
        Ok(())
    }

    /// The request method.
    pub const fn method(&self) -> &Method {
        &self.parts.method
    }

    /// The request method, to change before routing, as method spoofing does.
    pub(crate) const fn method_mut(&mut self) -> &mut Method {
        &mut self.parts.method
    }

    /// The URI, as the client sent it.
    pub fn uri(&self) -> &Uri {
        self.parts
            .extensions
            .get::<OriginalUri>()
            .map_or(&self.parts.uri, |original| &original.0)
    }

    /// The path, such as `/users/1`.
    pub fn path(&self) -> &str {
        self.uri().path()
    }

    /// The URL without the query string, such as `https://example.com/users`.
    pub fn url(&self) -> String {
        format!("{}{}", self.root(), self.path())
    }

    /// The URL with the query string.
    pub fn full_url(&self) -> String {
        let path_and_query = self.uri().path_and_query().map_or("/", |path| path.as_str());

        format!("{}{path_and_query}", self.root())
    }

    /// The scheme and host, such as `https://example.com`.
    pub fn root(&self) -> String {
        root(self.headers(), self.uri())
    }

    /// The host the request was made to, without its port, such as
    /// `example.com`, as a trusted proxy reports it.
    pub fn host(&self) -> String {
        crate::http::middleware::hosts::host_of(&self.root()).to_owned()
    }

    /// Whether the request was made over HTTPS, as a trusted proxy reports it.
    pub fn is_secure(&self) -> bool {
        self.root().starts_with("https://")
    }

    /// The URL with the given query parameters added, replacing any with
    /// the same names: `full_url_with_query([("sort", "name")])`, or
    /// `[("page", page + 1)]`, for links that change one parameter of the
    /// current page.
    pub fn full_url_with_query<I, K, V>(&self, query: I) -> String
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: fmt::Display,
    {
        let added: Vec<(String, String)> = query
            .into_iter()
            .map(|(key, value)| (key.into(), value.to_string()))
            .collect();
        let mut pairs = self.query_pairs();
        pairs.retain(|(key, _)| !added.iter().any(|(name, _)| is_param(key, name)));
        pairs.extend(added);

        self.url_with(&pairs)
    }

    /// The URL without the given query parameters, such as a filter
    /// being cleared: `full_url_without_query(["page"])`.
    pub fn full_url_without_query<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> String {
        let names: Vec<&str> = names.into_iter().collect();
        let mut pairs = self.query_pairs();
        pairs.retain(|(key, _)| !names.iter().any(|name| is_param(key, name)));

        self.url_with(&pairs)
    }

    fn query_pairs(&self) -> Vec<(String, String)> {
        self.uri()
            .query()
            .and_then(|query| serde_urlencoded::from_str(query).ok())
            .unwrap_or_default()
    }

    fn url_with(&self, pairs: &[(String, String)]) -> String {
        if pairs.is_empty() {
            self.url()
        } else {
            let query = serde_urlencoded::to_string(pairs).expect("string pairs are URL encodable");
            format!("{}?{query}", self.url())
        }
    }

    /// Whether the path matches a pattern, where `*` is a wildcard:
    /// `request.resembles("admin/*")`.
    pub fn resembles(&self, pattern: &str) -> bool {
        resembles(pattern.trim_matches('/'), self.path().trim_matches('/'))
    }

    /// Whether the request's URL is [signed](crate::url::signed_route) by the
    /// application, and hasn't expired.
    pub fn has_valid_signature(&self) -> bool {
        self.validate_signature(&[]).is_ok()
    }

    pub(crate) fn validate_signature(&self, ignore: &[String]) -> std::result::Result<(), InvalidSignature> {
        signed::verify(
            &config_of(&self.parts.extensions).app,
            &self.root(),
            self.path(),
            self.uri().query(),
            ignore,
            crate::clock::system_now(),
        )
    }

    /// A request header.
    pub fn header(&self, name: impl header::AsHeaderName) -> Option<&str> {
        self.parts.headers.get(name).and_then(|value| value.to_str().ok())
    }

    pub(crate) fn media_type(&self) -> &str {
        self.header(header::CONTENT_TYPE)
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
    }

    /// All request headers.
    pub const fn headers(&self) -> &HeaderMap {
        &self.parts.headers
    }

    /// All request headers, to change them for the rest of the request.
    pub const fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.parts.headers
    }

    /// The token of a `Bearer` `Authorization` header, whatever the
    /// scheme's case.
    pub fn bearer_token(&self) -> Option<&str> {
        let (scheme, token) = self.header(header::AUTHORIZATION)?.split_once(' ')?;
        let token = token.trim_start();

        (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
    }

    /// The client's IP address: as reported by a [trusted proxy](crate::http::middleware::TrustProxies),
    /// or the peer the server is talking to. An IPv4 address is IPv4, even
    /// when a server listening on `::` sees it as IPv6, such as `::ffff:203.0.113.5`.
    pub fn ip(&self) -> Option<std::net::IpAddr> {
        self.extension::<TrustedClient>().map(|client| client.0).or_else(|| {
            self.extension::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip().to_canonical())
        })
    }

    /// A cookie's value, as the browser sent it. With the `web` group,
    /// values are already decrypted. Cookies attached to a response do not
    /// change the request's values.
    pub fn cookie(&self, name: &str) -> Option<String> {
        crate::cookie::parse(&self.parts.headers)
            .find(|cookie| cookie.name() == name)
            .map(|cookie| cookie.value().to_owned())
    }

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no valid encryption key.
    pub fn encrypter(&self) -> Result<&Encrypter> {
        let encrypter = self.extension::<AppEncrypter>().ok_or(KeyError::Missing)?;

        Ok(encrypter.get()?)
    }

    /// Whether this is an `XMLHttpRequest`, by its `X-Requested-With` header.
    pub fn ajax(&self) -> bool {
        self.header("x-requested-with") == Some("XMLHttpRequest")
    }

    /// Whether the browser is prefetching the page: `Purpose`, `Sec-Purpose`
    /// or `X-Moz` is `prefetch`, in any case.
    pub fn prefetch(&self) -> bool {
        ["purpose", "sec-purpose", "x-moz"].iter().any(|name| {
            self.header(*name)
                .is_some_and(|value| value.eq_ignore_ascii_case("prefetch"))
        })
    }

    /// Whether the client asked for JSON in its `Accept` header.
    pub fn wants_json(&self) -> bool {
        self.acceptable_types()
            .first()
            .is_some_and(|preferred| preferred.contains("/json") || preferred.contains("+json"))
    }

    /// The content types the `Accept` header lists, most preferred first,
    /// by their quality values. Types it rules out, with `q=0`, aren't
    /// included.
    pub fn acceptable_types(&self) -> Vec<String> {
        let mut types: Vec<(String, f32)> = self
            .parts
            .headers
            .get_all(header::ACCEPT)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|item| {
                let mut parts = item.split(';');
                let kind = parts.next()?.trim().to_ascii_lowercase();
                let quality = parts
                    .filter_map(|parameter| parameter.trim().strip_prefix("q="))
                    .find_map(|quality| quality.trim().parse::<f32>().ok())
                    .unwrap_or(1.0);
                (!kind.is_empty() && quality > 0.0).then_some((kind, quality))
            })
            .collect();

        // A stable sort keeps the header's order among equal qualities...
        types.sort_by(|a, b| b.1.total_cmp(&a.1));
        types.into_iter().map(|(kind, _)| kind).collect()
    }

    /// Whether the client accepts any of the content types, such as
    /// `"text/csv"`, or a short name such as `"csv"`. A request without an
    /// `Accept` header accepts anything.
    pub fn accepts(&self, types: &[&str]) -> bool {
        if !self.parts.headers.contains_key(header::ACCEPT) {
            return true;
        }

        self.acceptable_types().iter().any(|accept| {
            accept == "*/*" || accept == "*" || types.iter().any(|kind| matches_type(accept, &full_type(kind)))
        })
    }

    /// Which of the content types the client prefers, in the order its
    /// `Accept` header gives, for responding in the format a client asks
    /// for, such as Markdown for an agent.
    ///
    /// ```no_run
    /// # fn markdown() -> String { String::new() }
    /// # async fn page(request: laravel::http::Request) -> laravel::Result<laravel::http::Response> {
    /// use laravel::http::Response;
    ///
    /// match request.prefers(&["text/html", "text/markdown"]) {
    ///     Some("text/markdown") => Ok(Response::new(([("content-type", "text/markdown")], markdown()))),
    ///     _ => Ok(Response::new(laravel::view::view("page", ()))),
    /// }
    /// # }
    /// ```
    ///
    /// Types may be short names, such as `"json"`. A client asking for a
    /// more specific type of one, such as `application/vnd.api+json` for
    /// `"json"`, prefers it. It's `None` when the client accepts none of
    /// them, or sent no `Accept` header.
    pub fn prefers<'a>(&self, types: &[&'a str]) -> Option<&'a str> {
        self.acceptable_types().iter().find_map(|accept| {
            if accept == "*/*" || accept == "*" {
                return types.first().copied();
            }
            types
                .iter()
                .find(|kind| {
                    let kind = full_type(kind);
                    matches_type(accept, &kind) || matches_type(&kind, accept)
                })
                .copied()
        })
    }

    /// Whether a JSON response is expected: the request is for a route in
    /// the `api` group, the client asked for JSON, or it made an
    /// `XMLHttpRequest` preferring no type in particular, such as with
    /// `Accept: */*`.
    pub fn expects_json(&self) -> bool {
        if self
            .current_route()
            .is_some_and(|route| route.group() == Some(Group::Api))
        {
            return true;
        }

        let accepts_anything = self
            .acceptable_types()
            .first()
            .is_none_or(|preferred| preferred == "*/*" || preferred == "*");
        let is_inertia = self.header("x-inertia").is_some();

        self.wants_json() || (self.ajax() && !is_inertia && accepts_anything)
    }

    /// The request's [`Inertia`](crate::inertia::Inertia), on routes that
    /// run Inertia's middleware, such as the `web` group's in the skeleton.
    /// It's how an error renderer renders a page:
    /// `request.inertia()?.render("Billing/CardDeclined", props)`.
    #[cfg(feature = "inertia")]
    pub fn inertia(&self) -> Option<crate::inertia::Inertia> {
        self.extension::<crate::inertia::Inertia>().cloned()
    }

    /// The request's session, available on routes in the `web` group:
    ///
    /// ```no_run
    /// use laravel::http::{Redirect, Request};
    ///
    /// async fn store(request: Request) -> laravel::Result<Redirect> {
    ///     request.session()?.flash("status", "Saved!");
    ///
    ///     Ok(Redirect::back())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with a server error when the request has no session. Only
    /// routes in the `web` group have one, which
    /// [`StartSession`](crate::session::StartSession) starts. Global middleware
    /// run first, so they don't see it either.
    pub fn session(&self) -> Result<&Session> {
        self.extension::<Session>().ok_or_else(crate::session::missing)
    }

    /// The application's configuration, to keep beyond the request.
    pub(crate) fn shared_config(&self) -> Arc<Config> {
        Arc::clone(config_of(&self.parts.extensions))
    }

    /// The request's ID, which every log line written while handling it
    /// carries. See [`RequestId`](crate::http::RequestId).
    pub fn id(&self) -> Option<&str> {
        self.extension::<super::RequestId>().map(super::RequestId::as_str)
    }

    /// The matched route, once the request has been routed.
    /// Returns `None` before routing or when no route matched.
    ///
    /// ```
    /// # fn inspect(request: laravel::http::Request) {
    /// if let Some(route) = request.current_route() {
    ///     let uri = route.uri();
    ///     let domain = route.domain();
    ///     # let _ = (uri, domain);
    /// }
    /// # }
    /// ```
    pub fn current_route(&self) -> Option<&CurrentRoute> {
        self.extension::<CurrentRoute>()
    }

    /// Whether the matched route is handled by the given handler:
    /// `route_is(users::show)`. To match several routes, match their paths
    /// with [`resembles`](Self::resembles).
    pub fn route_is<H, T>(&self, handler: H) -> bool
    where
        H: RouteHandler<T>,
    {
        self.current_route().is_some_and(|route| route.is(handler))
    }

    /// A domain or path parameter of the matched route, such as `user` in `/users/{user}`.
    /// Returns `None` when the parameter is absent or no route has matched.
    ///
    /// ```
    /// # fn inspect(request: laravel::http::Request) {
    /// let account = request.route("account");
    /// let user = request.route("user");
    /// # let _ = (account, user);
    /// # }
    /// ```
    pub fn route(&self, name: &str) -> Option<&str> {
        self.current_route()?.param(name)
    }

    /// A value from the request extensions, such as one added by middleware.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.parts.extensions.get()
    }

    /// The request extensions.
    pub const fn extensions_mut(&mut self) -> &mut http::Extensions {
        &mut self.parts.extensions
    }

    /// The body exactly as sent, for checking signatures computed over the
    /// original bytes, or reading a body that isn't a form or JSON.
    ///
    /// ```no_run
    /// # fn verify(payload: &[u8], signature: &str) -> laravel::Result<()> { Ok(()) }
    /// use laravel::OrAbort;
    ///
    /// async fn stripe_webhook(request: laravel::http::Request) -> laravel::Result<&'static str> {
    ///     let signature = request.header("stripe-signature").or_abort(400)?;
    ///     verify(request.content().or_abort(400)?, signature)?;
    ///     Ok("received")
    /// }
    /// ```
    ///
    /// Like input, it's read right away in a handler, and in a middleware
    /// once it calls [`Request::load_input`]. It's `None` until then. A
    /// multipart body's files go to disk rather than memory, so it has none.
    pub const fn content(&self) -> Option<&Bytes> {
        match &self.loaded {
            Some(Loaded::Bytes(bytes)) => Some(bytes),
            Some(Loaded::Multipart { .. }) | None => None,
        }
    }

    /// The body as JSON, deserialized into a type, whatever its shape: an
    /// object, a list such as a batch of items, or a single value. Input
    /// only holds objects, so this is how a handler reads the others.
    ///
    /// ```no_run
    /// # #[derive(serde::Deserialize)] struct Item { sku: String }
    /// async fn import(request: laravel::http::Request) -> laravel::Result<String> {
    ///     let items: Vec<Item> = request.json()?;
    ///     Ok(format!("{} items", items.len()))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with a `400` when the body isn't JSON, and with a `422` naming
    /// the field when it doesn't fit the type, as [`parse`](Request::parse) does.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        let bytes = match &self.loaded {
            Some(Loaded::Bytes(bytes)) => bytes,
            Some(Loaded::Multipart { .. }) => {
                return Err(Error::msg(StatusCode::BAD_REQUEST, "A multipart body isn't JSON"));
            }
            None => {
                return Err(Error::msg(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The body hasn't been read: call `load_input` first in a middleware",
                ));
            }
        };

        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| Error::msg(StatusCode::BAD_REQUEST, format!("Invalid JSON body: {error}")))?;

        super::typed::deserialize(&value, &[]).map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// A file uploaded with a `multipart/form-data` form, by its input
    /// name, in dot notation: `avatar`, `user.avatar` for `user[avatar]`, or
    /// `photos.0` for the first of `photos[]`.
    ///
    /// Like input, files are read with the body: right away in a handler,
    /// and in a middleware once it calls [`Request::load_input`].
    pub fn file(&self, name: &str) -> Option<&UploadedFile> {
        self.files.get(name)
    }

    /// The files uploaded under a name: the one file, or every file of a
    /// list, such as `photos[]`, in order.
    pub fn files(&self, name: &str) -> Vec<&UploadedFile> {
        self.files.list(name)
    }

    /// Whether a file was uploaded under a name, or a list of them.
    /// A file input left empty uploads nothing.
    pub fn has_file(&self, name: &str) -> bool {
        !self.files.list(name).is_empty()
    }

    /// Every uploaded file, with its input name in dot notation.
    pub fn all_files(&self) -> impl Iterator<Item = (&str, &UploadedFile)> {
        self.files.iter()
    }

    /// All input: query string parameters, merged with the body's.
    pub const fn all(&self) -> &Map<String, Value> {
        &self.input
    }

    /// An input value, by dot-notation path: `input("user.name")`.
    pub fn input(&self, path: &str) -> Option<&Value> {
        input::get(&self.input, path)
    }

    /// Input flashed for this request after a previous form submission.
    /// Reads dotted paths without consuming the value. Returns `None` when
    /// the field was absent or this request has no session.
    ///
    /// ```
    /// # fn form(request: laravel::http::Request) {
    /// let name = request.old("name");
    /// let first_tag = request.old("tags.0");
    /// # }
    /// ```
    pub fn old(&self, path: &str) -> Option<Value> {
        self.extension::<Session>()?.old(path)
    }

    /// An input value as a string.
    pub fn string(&self, path: &str) -> Option<&str> {
        self.input(path)?.as_str()
    }

    /// An input value as an integer, parsing strings from forms.
    pub fn integer(&self, path: &str) -> Option<i64> {
        match self.input(path)? {
            Value::Number(number) => number.as_i64(),
            Value::String(string) => string.trim().parse().ok(),
            _ => None,
        }
    }

    /// An input value as a boolean: `true`, `1`, `"1"`, `"true"`, `"on"` and
    /// `"yes"` are true, and everything else, including missing input, is false.
    pub fn boolean(&self, path: &str) -> bool {
        match self.input(path) {
            Some(Value::Bool(value)) => *value,
            Some(Value::Number(number)) => number.as_i64() == Some(1),
            Some(Value::String(string)) => ["1", "true", "on", "yes"]
                .iter()
                .any(|truthy| string.eq_ignore_ascii_case(truthy)),
            _ => false,
        }
    }

    /// Whether the input has a value at the path, even an empty one.
    pub fn has(&self, path: &str) -> bool {
        self.input(path).is_some()
    }

    /// Whether the input has a non-empty value at the path.
    pub fn filled(&self, path: &str) -> bool {
        match self.input(path) {
            None | Some(Value::Null) => false,
            Some(Value::String(string)) => !string.trim().is_empty(),
            Some(Value::Array(items)) => !items.is_empty(),
            Some(_) => true,
        }
    }

    /// Only the given top-level input keys.
    pub fn only(&self, keys: &[&str]) -> Map<String, Value> {
        self.input
            .iter()
            .filter(|(key, _)| keys.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// All input except the given top-level keys.
    pub fn except(&self, keys: &[&str]) -> Map<String, Value> {
        self.input
            .iter()
            .filter(|(key, _)| !keys.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// A query string parameter, ignoring body input. Input middleware such as
    /// `TrimStrings` apply here as they do to [`input`](Request::input).
    pub fn query(&self, key: &str) -> Option<String> {
        let mut query = input::parse_form(self.uri().query()?);
        if let Some(transforms) = Transforms::of(&self.parts.extensions) {
            transforms.apply(&mut query);
        }
        input::get(&query, key).and_then(Value::as_str).map(str::to_owned)
    }

    /// An input value, deserialized into a type: a date, an enum, a float,
    /// a list. It's `None` when the input is missing or empty, and a `422`
    /// naming the field when it doesn't fit the type, as with [`parse`](Request::parse).
    ///
    /// ```no_run
    /// # async fn search(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize)]
    /// #[serde(rename_all = "snake_case")]
    /// enum Status { Active, Archived }
    ///
    /// let status: Option<Status> = request.get("status")?;
    /// let price: f64 = request.get("max_price")?.unwrap_or(100.0);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Forms and query strings send every value as text, so numbers and
    /// booleans are read from it: `?max_price=9.99` is an `f64`.
    ///
    /// # Errors
    ///
    /// Fails with a `422` when the value doesn't fit the type.
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let Some(value) = self
            .input(path)
            .filter(|value| !value.is_null() && value.as_str() != Some(""))
        else {
            return Ok(None);
        };

        let path: Vec<String> = path.split('.').map(str::to_owned).collect();
        super::typed::deserialize(value, &path)
            .map(Some)
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// Decode and validate input with the rules declared on `T`.
    ///
    /// Both rule and decoding errors are collected, even when another field
    /// prevents the type from being constructed. Catch the errors to render
    /// a form with `422`, or use `?` for the normal validation response.
    ///
    /// # Errors
    ///
    /// JSON and API requests receive `422`. Browser requests with a session
    /// redirect back with errors and old input. Passwords aren't flashed.
    /// Operational failures in async rules abort validation and reach the normal
    /// exception handler. Match [`ValidationError::Invalid`](crate::validation::ValidationError::Invalid)
    /// to handle field errors, or use `?` to propagate either kind of failure.
    ///
    /// ```no_run
    /// # async fn store(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// struct Input { #[validate(bail, required)] name: String }
    /// let input: Input = request.validate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate<T: DeserializeOwned + crate::validation::Validate>(
        &self,
    ) -> impl std::future::Future<Output = Result<T, crate::validation::ValidationError>> + Send + '_ {
        use crate::validation::ValidationError;

        let input = &self.input;
        async move {
            let rules = T::rules();
            let mut validation = rules.validate_input(input).await.map_err(ValidationError::Failed)?;
            let decoded = super::typed::deserialize_input_with::<T>(input, &|path, message| {
                validation.decoding_message(path, message)
            });

            let mut errors = std::mem::take(&mut validation.errors);
            if let Err(invalid) = &decoded {
                for (field, messages) in invalid.errors() {
                    let field = validation.submitted_path(field);
                    let has_rule_errors = errors.errors().contains_key(&field);
                    let has_stopped_parent = validation
                        .stopped
                        .iter()
                        .any(|parent| field.strip_prefix(parent).is_some_and(|rest| rest.starts_with('.')));

                    // Failed requirements and bail hide child decoding errors, but other rules still collect them...
                    if has_rule_errors || has_stopped_parent {
                        continue;
                    }
                    for message in messages {
                        errors.add(&field, message);
                    }
                }
            }

            let errors = match decoded {
                Ok(input) if errors.is_empty() => return Ok(input),
                Err(invalid) if errors.is_empty() => invalid,
                _ => errors,
            };
            Err(ValidationError::Invalid(errors.for_form(T::form())))
        }
    }

    /// Deserialize all input into a type. Forms send every value as text,
    /// so numbers and booleans are read from it: `age=42` is a `u32`, and a
    /// checkbox's `on` is `true`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidInput`](crate::validation::InvalidInput), a `422 Unprocessable
    /// Content`, naming every field that doesn't match the type: a missing
    /// `email` is "The email field is required."
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        super::typed::deserialize_input(&self.input)
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }
}

impl<S: Send + Sync> FromRequest<S> for Request {
    type Rejection = Error;

    async fn from_request(request: http::Request<Body>, _state: &S) -> Result<Self> {
        let mut request = Self::from_http(request);
        request.load_input().await?;
        Ok(request)
    }
}

/// A body's input, by its media type: a JSON object's fields, or a form's.
/// Other bodies, and JSON that isn't an object, have none.
fn body_input(media_type: &str, bytes: &[u8], max_fields: usize) -> Result<Map<String, Value>> {
    let is_json = media_type == "application/json" || media_type.ends_with("+json");

    if is_json && !bytes.is_empty() {
        return match serde_json::from_slice(bytes) {
            Ok(Value::Object(object)) => Ok(object),
            Ok(_) => Ok(Map::new()),
            Err(error) => Err(Error::msg(
                StatusCode::BAD_REQUEST,
                format!("Invalid JSON body: {error}"),
            )),
        };
    }
    if media_type == "application/x-www-form-urlencoded" {
        return input::parse_form_body(bytes, max_fields);
    }

    Ok(Map::new())
}

/// Whether reading a body failed because it's over its limit, perhaps
/// beneath other errors.
pub(crate) fn is_over_limit(error: &(dyn StdError + 'static)) -> bool {
    std::iter::successors(Some(error), |&error| error.source()).any(<dyn StdError>::is::<LengthLimitError>)
}

/// Whether a query parameter's name is the given one, or one of its
/// nested or list values: `page`, or `filters[status]` for `filters`.
fn is_param(key: &str, name: &str) -> bool {
    key == name || key.strip_prefix(name).is_some_and(|rest| rest.starts_with('['))
}

/// A content type, from a short name such as `json` too.
fn full_type(kind: &str) -> String {
    if kind.contains('/') {
        kind.to_ascii_lowercase()
    } else {
        mime_guess::from_ext(kind).first_raw().unwrap_or(kind).to_owned()
    }
}

/// Whether an accepted type covers a content type: exactly, as `type/*`,
/// or as a suffix, such as `application/json` for `application/vnd.api+json`.
fn matches_type(accept: &str, kind: &str) -> bool {
    if accept == kind {
        return true;
    }
    let (accept_type, accept_subtype) = accept.split_once('/').unwrap_or((accept, ""));
    let (kind_type, kind_subtype) = kind.split_once('/').unwrap_or((kind, ""));

    accept_type == kind_type && (accept_subtype == "*" || kind_subtype.ends_with(&format!("+{accept_subtype}")))
}

/// A value as input: a JSON object, or nothing.
fn object(value: impl Serialize) -> Result<Map<String, Value>> {
    match serde_json::to_value(value)? {
        Value::Object(object) => Ok(object),
        Value::Null => Ok(Map::new()),
        other => Err(Error::msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Input must be a JSON object, not `{other}`"),
        )),
    }
}

/// The scheme and host a request was made to, such as `https://example.com`.
///
/// Behind a chain of proxies, `X-Forwarded-*` headers list a value per hop.
/// The first is the one the client used.
/// [`TrustProxies`](crate::http::middleware::TrustProxies) already removed untrusted proxies' headers.
///
/// Malformed hosts are skipped, falling back to the next header or URI authority. A host
/// such as `example.com:@evil.com` would otherwise pass for `example.com` in
/// [`TrustHosts`](crate::http::middleware::TrustHosts) while every URL built
/// from it pointed at `evil.com`.
pub fn root(headers: &HeaderMap, uri: &Uri) -> String {
    let forwarded = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };

    let scheme = forwarded("x-forwarded-proto")
        .filter(|scheme| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        .or_else(|| uri.scheme_str())
        .unwrap_or("http")
        .to_ascii_lowercase();
    let host = forwarded("x-forwarded-host")
        .filter(|host| is_valid_host(host))
        .or_else(|| {
            headers
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .filter(|host| is_valid_host(host))
        })
        .or_else(|| {
            uri.authority()
                .map(http::uri::Authority::as_str)
                .filter(|host| is_valid_host(host))
        })
        .unwrap_or("localhost");

    format!("{scheme}://{host}")
}

/// Whether a `Host` value is a name or IP address with an optional numeric
/// port, and nothing else: no user info, path or stray punctuation.
fn is_valid_host(value: &str) -> bool {
    let (host, port) = match value.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((ip, port)) => {
                if ip.parse::<std::net::Ipv6Addr>().is_err() {
                    return false;
                }
                (None, port)
            }
            None => return false,
        },
        None => value
            .rfind(':')
            .map_or((Some(value), ""), |colon| (Some(&value[..colon]), &value[colon..])),
    };

    let host_is_valid = host.is_none_or(|host| {
        !host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    });
    let port_is_valid = port.is_empty()
        || port.strip_prefix(':').is_some_and(|digits| {
            !digits.is_empty() && digits.len() <= 5 && digits.bytes().all(|byte| byte.is_ascii_digit())
        });

    host_is_valid && port_is_valid
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn old_input_reads_the_requests_session_without_context_or_consuming_values() {
        let mut request = Request::from_http(http::Request::get("/?name=Current").body(Body::empty()).unwrap());
        assert_eq!(request.old("name"), None);

        let session = Session::start("old-input-test".to_owned(), Map::new()).unwrap();
        request.extensions_mut().insert(session.clone());
        assert_eq!(request.old("name"), None);
        session.flash(
            "_old_input",
            serde_json::json!({
                "name": "Previous",
                "users": {"7": {"name": "Sparse"}},
                "tags": ["rust"],
                "blank": null,
            }),
        );

        assert_eq!(request.old("name"), Some(Value::from("Previous")));
        assert_eq!(request.old("name"), Some(Value::from("Previous")));
        assert_eq!(request.input("name"), Some(&Value::from("Current")));
        assert_eq!(request.old("users.7.name"), Some(Value::from("Sparse")));
        assert_eq!(request.old("tags.0"), Some(Value::from("rust")));
        assert_eq!(request.old("blank"), Some(Value::Null));
        assert_eq!(request.old("missing"), None);
    }

    #[rstest]
    #[case::name("example.com", true)]
    #[case::name_and_port("example.com:8443", true)]
    #[case::ipv4("10.0.0.5:8000", true)]
    #[case::ipv6("[::1]:8000", true)]
    #[case::user_info("example.com:@evil.com", false)]
    #[case::user_info_without_port("example.com@evil.com", false)]
    #[case::path("example.com/evil", false)]
    #[case::port_not_numeric("example.com:abc", false)]
    #[case::empty_port("example.com:", false)]
    #[case::empty("", false)]
    #[case::bad_ipv6("[evil.com]", false)]
    fn hosts_are_validated(#[case] host: &str, #[case] valid: bool) {
        assert_eq!(is_valid_host(host), valid);
    }

    #[test]
    fn the_root_skips_malformed_hosts_and_schemes() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "example.com:@evil.com".parse().unwrap());
        headers.insert("x-forwarded-proto", "javascript".parse().unwrap());

        assert_eq!(root(&headers, &Uri::from_static("/")), "http://localhost");
    }

    async fn json_request() -> Request {
        let request = http::Request::post("/users?page=2")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"name":"Taylor","admin":true,"age":"40"}"#))
            .unwrap();

        Request::from_request(request, &()).await.unwrap()
    }

    #[tokio::test]
    async fn merges_query_input() {
        assert_eq!(json_request().await.string("page"), Some("2"));
    }

    #[tokio::test]
    async fn parses_integers_from_strings() {
        assert_eq!(json_request().await.integer("age"), Some(40));
    }

    #[tokio::test]
    async fn reads_booleans() {
        assert!(json_request().await.boolean("admin"));
    }

    #[tokio::test]
    async fn missing_booleans_are_false() {
        assert!(!json_request().await.boolean("missing"));
    }

    #[tokio::test]
    async fn query_ignores_body_input() {
        assert_eq!(json_request().await.query("name"), None);
    }

    #[tokio::test]
    async fn loaded_input_survives_a_round_trip() {
        let request = Request::from_http(json_request().await.into_http());

        assert_eq!(request.string("name"), Some("Taylor"));
    }

    #[tokio::test]
    async fn bodies_over_the_limit_are_too_large() {
        let request = http::Request::post("/")
            .header("content-type", "application/json")
            .body(Body::from(vec![
                b' ';
                crate::http::middleware::LimitBody::DEFAULT
                    .max()
                    .unwrap()
                    + 1
            ]))
            .unwrap();

        let error = Request::from_request(request, &()).await.unwrap_err();

        assert_eq!(error.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn unreadable_bodies_are_bad_requests() {
        let stream = futures_util::stream::iter([Err::<bytes::Bytes, _>(std::io::Error::other("connection reset"))]);
        let request = http::Request::post("/").body(Body::from_stream(stream)).unwrap();

        let error = Request::from_request(request, &()).await.unwrap_err();

        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
    }

    /// `?name=Taylor` with the JSON body `{"bio": "Hi"}`.
    fn request_with_body() -> Request {
        Request::from_http(
            http::Request::post("/?name=Taylor")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"bio":"Hi"}"#))
                .unwrap(),
        )
    }

    fn exclaim(input: &mut Map<String, Value>) {
        for value in input.values_mut() {
            if let Value::String(string) = value {
                string.push('!');
            }
        }
    }

    #[tokio::test]
    async fn transforms_apply_to_input_read_now_and_later() {
        let mut request = request_with_body();
        request.transform_input(exclaim);
        assert_eq!(request.string("name"), Some("Taylor!"));

        request.load_input().await.unwrap();
        assert_eq!(request.string("bio"), Some("Hi!"));
    }

    #[tokio::test]
    async fn transforms_apply_once_as_the_request_passes_through_middleware() {
        let mut request = request_with_body();
        request.transform_input(exclaim);

        let mut request = Request::from_http(Request::from_http(request.into_http()).into_http());
        request.load_input().await.unwrap();

        assert_eq!(request.string("name"), Some("Taylor!"));
        assert_eq!(request.string("bio"), Some("Hi!"));
    }

    #[tokio::test]
    async fn merged_input_reaches_the_handler() {
        let mut request = request_with_body();
        request
            .merge(serde_json::json!({ "name": "Abigail", "source": "import" }))
            .await
            .unwrap();

        let request = Request::from_http(request.into_http());

        assert_eq!(request.string("name"), Some("Abigail"));
        assert_eq!(request.string("source"), Some("import"));
        assert_eq!(request.string("bio"), Some("Hi"));
    }

    #[tokio::test]
    async fn replaced_input_keeps_out_the_body() {
        let mut request = request_with_body();
        request.replace(serde_json::json!({ "only": true })).await.unwrap();

        let mut request = Request::from_http(request.into_http());
        request.load_input().await.unwrap();

        assert_eq!(
            Value::Object(request.all().clone()),
            serde_json::json!({ "only": true })
        );
    }

    #[tokio::test]
    async fn merging_something_other_than_an_object_fails() {
        let error = request_with_body().merge([1, 2]).await.unwrap_err();

        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn root_uses_the_first_forwarded_values() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", "https, http".parse().unwrap());
        headers.insert("x-forwarded-host", "example.com, internal".parse().unwrap());

        assert_eq!(root(&headers, &Uri::from_static("/")), "https://example.com");
    }
}

use std::error::Error as StdError;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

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
use crate::crypt::Encrypter;
use crate::error::{Error, Result};
use crate::http::middleware::{TrustedClient, limits};
use crate::routing::{CurrentRoute, Group, RouteHandler, signed};
use crate::session::Session;
use crate::str::Str;
use crate::url::InvalidSignature;
use crate::validation::messages::Message;
use crate::validation::{InvalidInput, PASSWORD_FIELDS};

static DEFAULT_CONFIG: LazyLock<Arc<Config>> = LazyLock::new(Arc::default);

/// The configuration of the application handling a request.
pub fn config_of(extensions: &http::Extensions) -> &Arc<Config> {
    extensions.get::<Arc<Config>>().unwrap_or(&DEFAULT_CONFIG)
}

/// An incoming request: its URL, headers, cookies, input, uploaded files, session, and route.
///
/// As a handler argument it reads the body, so input is available right away: query string
/// parameters merged with a JSON or form body, with body values winning. Because it reads the
/// body, it must be the handler's last argument. Reading the body fails as
/// [`load_input`](Self::load_input) does, and the error becomes the response.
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
/// Middleware receive one too. There, only the query string is input until something reads the
/// body: [`load_input`](Self::load_input), [`merge`](Self::merge), or [`replace`](Self::replace).
/// Later middleware and the handler see the input as a middleware leaves it.
///
/// To change input whenever it's read, without reading the body to do it, use
/// [`transform_input`](Self::transform_input), as
/// [`TrimStrings`](crate::http::middleware::TrimStrings) does.
pub struct Request {
    parts: Parts,
    body: SyncWrapper<Body>,
    loaded: Option<Loaded>,
    input: Map<String, Value>,
    files: Files,
    /// The input paths that validation found holding passwords...
    passwords: Mutex<Vec<String>>,
}

/// Shows the request without its credentials. It redacts the `Cookie`, `Authorization` and
/// `Proxy-Authorization` headers and password fields, and shows the query string only as
/// input. Password fields are the ones named `password`, `password_confirmation`, or
/// `current_password`, and the [`Password`](crate::hash::Password) fields of an input type the
/// request was validated with, with their confirmations.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.parts.method)
            .field("path", &self.parts.uri.path())
            .field("headers", &RedactedHeaders(&self.parts.headers))
            .field("input", &self.redacted_input())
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

/// What a request's body holds, by its `Content-Type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyKind {
    Json,
    Form,
    Multipart,
    Other,
}

impl BodyKind {
    pub(crate) fn of(headers: &HeaderMap) -> Self {
        let media_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        match media_type.as_str() {
            "application/json" => Self::Json,
            "application/x-www-form-urlencoded" => Self::Form,
            "multipart/form-data" => Self::Multipart,
            json if json.ends_with("+json") => Self::Json,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone)]
enum Loaded {
    Bytes(Bytes),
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

#[derive(Clone)]
struct LoadedInput {
    body: Loaded,
    input: Map<String, Value>,
    files: Files,
}

impl Request {
    /// Wrap an HTTP request, with its query string as input. Input that middleware already read
    /// from the body comes along.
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
            passwords: Mutex::default(),
        }
    }

    fn redacted_input(&self) -> Map<String, Value> {
        let passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut input = self.input.clone();
        for path in PASSWORD_FIELDS.into_iter().chain(passwords.iter().map(String::as_str)) {
            if let Some(value) = input::get_mut(&mut input, path) {
                *value = Value::from(REDACTED);
            }
        }
        input
    }

    /// Treat the input at these paths, and their confirmations, as passwords: `Debug` redacts them,
    /// and a validation redirect doesn't flash them as old input.
    fn hide_passwords(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let paths: Vec<String> = paths
            .into_iter()
            .flat_map(|path| [format!("{path}_confirmation"), path])
            .collect();

        self.passwords
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(paths);
        self.publish_form_input();
    }

    /// Publish the input, without its passwords, for a validation redirect to flash as old input.
    fn publish_form_input(&self) {
        if self.expects_json() || self.session().is_err() {
            return;
        }
        let Some(context) = crate::context::Context::current() else {
            return;
        };
        let mut input = self.input.clone();
        for path in self.passwords.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            input::forget(&mut input, path);
        }
        context.set_form_input(input);
    }

    /// Turn back into an HTTP request. Body input already read stays with it, so a later
    /// `from_http` doesn't read the body again.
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

    pub(crate) const fn parts(&self) -> &Parts {
        &self.parts
    }

    pub(crate) const fn parts_mut(&mut self) -> &mut Parts {
        &mut self.parts
    }

    pub(crate) fn body_kind(&self) -> BodyKind {
        BodyKind::of(&self.parts.headers)
    }

    pub(crate) fn has_unread_multipart(&self) -> bool {
        self.loaded.is_none() && self.body_kind() == BodyKind::Multipart
    }

    /// A text field of an unread multipart body, read without consuming the body, so files
    /// aren't written. `None` when the body isn't unread multipart, or has no such field.
    pub(crate) async fn peek_field(&mut self, name: &str) -> Option<String> {
        if !self.has_unread_multipart() {
            return None;
        }
        let content_type = self.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
        let body = std::mem::take(self.body.get_mut());
        let (value, body) = upload::peek_field(body, &content_type, name).await;
        self.body = SyncWrapper::new(body);
        value
    }

    pub(crate) fn max_body(&self) -> Option<usize> {
        limits::max_body(&self.parts.extensions, &self.parts.headers)
    }

    /// Read the body and merge its JSON or form input into the query input, with body values
    /// winning. A multipart form's files become [`file`](Self::file)s. Once the body is read,
    /// later calls do nothing.
    ///
    /// # Errors
    ///
    /// Fails with `413 Content Too Large` when the body is over its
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
                return Err(limits::too_large(self.body_kind(), limit));
            }
            return Ok(());
        }

        let body = std::mem::take(self.body.get_mut());
        let kind = self.body_kind();

        if kind == BodyKind::Multipart {
            let content_type = self.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
            let server = &config_of(&self.parts.extensions).server;
            let text_limit = limits::max_in_memory(&self.parts.extensions).unwrap_or(usize::MAX);
            let (body, files, length) = upload::read(body, &content_type, limit, text_limit, server).await?;
            self.merge_body_input(body);
            self.files = files;
            self.loaded = Some(Loaded::Multipart { length });
            return Ok(());
        }

        let bytes = axum::body::to_bytes(body, limit).await.map_err(|error| {
            if is_over_limit(&error) {
                limits::too_large(kind, limit)
            } else {
                Error::new(StatusCode::BAD_REQUEST, error)
            }
        })?;

        let max_fields = config_of(&self.parts.extensions).server.max_input_vars;
        let body = body_input(kind, &bytes, max_fields)?;

        self.merge_body_input(body);
        self.loaded = Some(Loaded::Bytes(bytes));
        Ok(())
    }

    fn merge_body_input(&mut self, mut body: Map<String, Value>) {
        if let Some(transforms) = Transforms::of(&self.parts.extensions) {
            transforms.apply(&mut body);
        }

        self.input.extend(body);
        self.publish_form_input();
    }

    /// Transform the input now, and any body input read later, without reading the body first.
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
    /// Transforms run in the order they were added, so middleware that run first transform
    /// first. They also apply to [`query`](Self::query).
    pub fn transform_input(&mut self, transform: impl Fn(&mut Map<String, Value>) + Send + Sync + 'static) {
        transform(&mut self.input);
        self.publish_form_input();

        self.parts
            .extensions
            .get_or_insert_default::<Transforms>()
            .push(Arc::new(transform));
    }

    /// Add input, replacing matching top-level keys. Reads the body first, if it hasn't been read.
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
    /// Fails as [`load_input`](Self::load_input) does, or with a `500` when the value doesn't
    /// serialize to a JSON object or `null`.
    pub async fn merge(&mut self, input: impl Serialize) -> Result<()> {
        let input = object(input)?;
        self.load_input().await?;
        self.input.extend(input);
        self.publish_form_input();
        Ok(())
    }

    /// Replace all input. Reads the body first, if it hasn't been read, so
    /// it isn't read into the replaced input later.
    ///
    /// # Errors
    ///
    /// Fails as [`load_input`](Self::load_input) does, or with a `500` when the value doesn't
    /// serialize to a JSON object or `null`.
    pub async fn replace(&mut self, input: impl Serialize) -> Result<()> {
        let input = object(input)?;
        self.load_input().await?;
        self.input = input;
        self.publish_form_input();
        Ok(())
    }

    /// The request method.
    pub const fn method(&self) -> &Method {
        &self.parts.method
    }

    pub(crate) const fn method_mut(&mut self) -> &mut Method {
        &mut self.parts.method
    }

    /// The URI, as the client sent it, before routing strips a nested router's prefix.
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
        format!("{}{}", self.origin(), self.path())
    }

    /// The URL with the query string, such as `https://example.com/users?page=2`.
    pub fn full_url(&self) -> String {
        let path_and_query = self.uri().path_and_query().map_or("/", |path| path.as_str());

        format!("{}{path_and_query}", self.origin())
    }

    /// The scheme and host, with any port, such as `https://example.com`, as a trusted proxy
    /// reports them.
    pub fn origin(&self) -> String {
        origin(self.headers(), self.uri())
    }

    /// The host the request was made to, without its port, such as
    /// `example.com`, as a trusted proxy reports it.
    pub fn host(&self) -> String {
        crate::http::middleware::hosts::host_of(&self.origin()).to_owned()
    }

    /// Whether the request was made over HTTPS, as a trusted proxy reports it.
    pub fn is_secure(&self) -> bool {
        self.origin().starts_with("https://")
    }

    /// The URL with the given query parameters added, replacing any with the same names, for
    /// links that change one parameter of the current page: `full_url_with_query([("sort",
    /// "name")])`. Replacing `tags` also removes `tags[]` and `tags[0]`.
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

    /// The URL without the given query parameters, such as when a filter is cleared:
    /// `full_url_without_query(["page"])`.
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

    /// Whether the path matches a pattern, where `*` is a wildcard, as in
    /// `request.resembles("admin/*")`. Leading and trailing slashes don't matter.
    pub fn resembles(&self, pattern: &str) -> bool {
        self.path().trim_matches('/').resembles(pattern.trim_matches('/'))
    }

    /// Whether the request's URL is [signed](crate::url::signed_route) by the
    /// application, and hasn't expired.
    pub fn has_valid_signature(&self) -> bool {
        self.validate_signature(&[]).is_ok()
    }

    pub(crate) fn validate_signature(&self, ignore: &[String]) -> std::result::Result<(), InvalidSignature> {
        signed::verify(
            &config_of(&self.parts.extensions).app,
            &self.origin(),
            self.path(),
            self.uri().query(),
            ignore,
            crate::clock::system_now(),
        )
    }

    /// A request header's value. `None` when the header is missing, or its value isn't visible
    /// ASCII. With several values, it's the first.
    pub fn header(&self, name: impl header::AsHeaderName) -> Option<&str> {
        self.parts.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// All request headers.
    pub const fn headers(&self) -> &HeaderMap {
        &self.parts.headers
    }

    /// All request headers, to change them for the rest of the request.
    pub const fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.parts.headers
    }

    /// The token of a `Bearer` `Authorization` header, whatever the scheme's case. `None` when
    /// there's no such header or the token is empty.
    pub fn bearer_token(&self) -> Option<&str> {
        let (scheme, token) = self.header(header::AUTHORIZATION)?.split_once(' ')?;
        let token = token.trim_start();

        (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
    }

    /// The client's IP address, as a [trusted proxy](crate::http::MiddlewareConfig::trust_proxies)
    /// reports it, or else the peer the server is talking to. An IPv4 address is IPv4, even when
    /// a server listening on `::` sees it as IPv6, such as `::ffff:203.0.113.5`. `0.0.0.0` when
    /// the server doesn't know the peer, as for a request built by hand.
    pub fn ip(&self) -> IpAddr {
        self.extension::<TrustedClient>()
            .map(|client| client.0)
            .or_else(|| {
                self.extension::<ConnectInfo<SocketAddr>>()
                    .map(|info| info.0.ip().to_canonical())
            })
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    /// A cookie's value, as the browser sent it. On routes in the `web` group, values are already
    /// decrypted, and a value that fails to decrypt is `None`. Cookies attached to a response
    /// don't change the request's values.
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
        Ok(crate::crypt::of_request(&self.parts.extensions)?)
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

    /// Whether the type the `Accept` header prefers most is JSON, such as `application/json` or
    /// `application/vnd.api+json`.
    pub fn wants_json(&self) -> bool {
        self.acceptable_types()
            .first()
            .is_some_and(|preferred| preferred.contains("/json") || preferred.contains("+json"))
    }

    /// The content types the `Accept` header lists, lowercased, most preferred first by their
    /// quality values. Types it rules out, with `q=0`, aren't included.
    pub fn acceptable_types(&self) -> Vec<String> {
        acceptable_types(&self.parts.headers)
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

    /// Which of the content types the client prefers, by its `Accept` header, for responding in
    /// the format a client asks for, such as Markdown for an agent.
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
    /// Types may be short names, such as `"json"`. A client asking for a more specific type of
    /// one, such as `application/vnd.api+json` for `"json"`, prefers it. A client that accepts
    /// `*/*` first prefers the first type you list. It's `None` when the client accepts none of
    /// them, or sent no `Accept` header.
    pub fn prefers<'a>(&self, types: &[&'a str]) -> Option<&'a str> {
        prefers(&self.parts.headers, types)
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

    /// The logged-in user, or `None` for a guest. It's the user that [`Auth`](crate::auth::Auth)
    /// returns, loaded once per request, so it's the same whether you ask here, through `Auth`,
    /// or through [`Authenticated`](crate::auth::Authenticated):
    ///
    /// ```no_run
    /// # use laravel::auth::Authenticatable;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// let user: Option<User> = request.user().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`Auth::user`](crate::auth::Auth::user) does, or when no guard authenticates `U`.
    pub async fn user<U: crate::auth::Authenticatable>(&self) -> Result<Option<U>> {
        crate::auth::Auth::<U>::of(&self.parts).await?.user().await
    }

    /// Whether a user is logged in: one that a [request guard](crate::auth::RequestGuard)
    /// authenticated, or else the session guard's. Unlike [`user`](Self::user), it doesn't need the
    /// user's type.
    ///
    /// ```no_run
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// if request.authenticated().await? {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the session guard can't load the user, such as when its provider's query fails.
    pub async fn authenticated(&self) -> Result<bool> {
        Ok(crate::auth::request_user_id(self).await?.is_some())
    }

    /// Whether the policy method allows the request's user the action, as
    /// [`Authorizable::can`](crate::auth::Authorizable::can) does. A guest is denied unless the
    /// method takes an `Option<&User>`.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authorizable, policy};
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// # pub struct PostPolicy;
    /// # #[policy] impl PostPolicy { pub fn create(user: &User) -> bool { user.id > 0 } }
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// let allowed = request.can(PostPolicy::create, ()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does, or when the method fails.
    pub async fn can<U: crate::auth::Authenticatable, Args: Send, M>(
        &self,
        ability: impl crate::auth::Ability<U, Args, M>,
        args: Args,
    ) -> Result<bool> {
        crate::auth::Auth::<U>::of(&self.parts).await?.can(ability, args).await
    }

    /// `Ok` when the policy method allows the request's user the action, or else the HTTP error
    /// for the denial, as [`Authorizable::authorize`](crate::auth::Authorizable::authorize) does.
    /// A guest gets a `403` unless the method takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// The denial's HTTP error, or the error of [`user`](Self::user) or the method.
    pub async fn authorize<U: crate::auth::Authenticatable, Args: Send, M>(
        &self,
        ability: impl crate::auth::Ability<U, Args, M>,
        args: Args,
    ) -> Result<()> {
        crate::auth::Auth::<U>::of(&self.parts)
            .await?
            .authorize(ability, args)
            .await
    }

    pub(crate) fn shared_config(&self) -> Arc<Config> {
        Arc::clone(config_of(&self.parts.extensions))
    }

    /// The request's ID, which every log line written while handling it carries. `None` for a
    /// request that didn't pass through the application, such as one built by hand. See
    /// [`RequestId`](crate::http::RequestId).
    pub fn id(&self) -> Option<&str> {
        self.extension::<super::RequestId>().map(super::RequestId::as_str)
    }

    /// The matched route, once the request has been routed. `None` before routing, such as in
    /// global middleware, or when no route matched.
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

    /// Whether the matched route's handler is the given one, as in `route_is(users::show)`.
    /// `false` before routing. To match several routes, match their paths with
    /// [`resembles`](Self::resembles).
    pub fn route_is<H, T>(&self, handler: H) -> bool
    where
        H: RouteHandler<T>,
    {
        self.current_route().is_some_and(|route| route.is(handler))
    }

    /// A domain or path parameter of the matched route, such as `user` in `/users/{user}`. `None`
    /// when the parameter is absent or no route has matched.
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

    /// A domain or path parameter of the matched route, parsed into a type, as
    /// [`Params`](crate::routing::Params) parses a handler's parameters.
    ///
    /// ```no_run
    /// # async fn rules(request: &laravel::http::Request) -> laravel::Result<()> {
    /// let team: i64 = request.route_as("team")?;
    /// let month: Option<u8> = request.route_as("month")?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Read an optional parameter as an `Option`, which is `None` when the parameter is absent.
    ///
    /// # Errors
    ///
    /// Fails with a `404` when the parameter doesn't parse, such as `/teams/omega` for an `i64`,
    /// because the URL names no such page. Fails with a `500` when no route has matched, or when
    /// the route has no such parameter and `T` isn't an `Option`.
    #[track_caller]
    pub fn route_as<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        let caller = std::panic::Location::caller();
        let route = self.current_route().ok_or_else(|| {
            crate::error::fail(format!("can't read the `{name}` route parameter: no route has matched")).at(caller)
        })?;
        let param: Vec<(String, String)> = route.params().iter().filter(|(key, _)| key == name).cloned().collect();

        crate::routing::parse_params(&param, |error| {
            if param.is_empty() {
                format!("the route has no `{name}` parameter; read an optional parameter as an `Option`")
            } else {
                format!(
                    "the `{name}` route parameter doesn't fit `{}`: {error}",
                    std::any::type_name::<T>()
                )
            }
        })
    }

    /// The record that a route parameter names, found with its
    /// [`RouteModel`](crate::routing::RouteModel) implementation:
    ///
    /// ```no_run
    /// # #[derive(Clone)] pub struct Post;
    /// # impl laravel::routing::RouteModel for Post {
    /// #     const PARAMETER: &'static str = "post";
    /// #     type Key = i64;
    /// #     async fn find(_: i64) -> laravel::Result<Option<Self>> { Ok(None) }
    /// # }
    /// # async fn authorize(request: &laravel::http::Request) -> laravel::Result<()> {
    /// let post: Post = request.model("post").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The request finds each record once, so a later `model` call or
    /// [`Bound`](crate::routing::Bound) argument for the same parameter gets a copy without another
    /// lookup.
    ///
    /// # Errors
    ///
    /// Fails with a `404` when the parameter doesn't parse as the key, or no record has the key.
    /// Fails with a `500` when the route has no such parameter, and with the lookup's error when
    /// the record can't be looked up.
    ///
    /// # Panics
    ///
    /// Panics outside an application context, as [`laravel::once`](fn@crate::once) does.
    pub async fn model<T: crate::routing::RouteModel>(&self, name: &str) -> Result<T> {
        crate::routing::find_model(&self.parts, name).await
    }

    /// A value from the request extensions by its type, such as one an earlier middleware added.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.parts.extensions.get()
    }

    /// The request extensions, to add values that later middleware and the handler can read.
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
    /// Like input, it's read right away in a handler, and in a middleware once it calls
    /// [`load_input`](Self::load_input). It's `None` until then, and for a multipart body,
    /// whose files go to disk rather than memory.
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
    /// Fails with a `400` when the body isn't JSON or is a multipart form, and with a `422`
    /// naming the field when it doesn't fit the type, as [`parse`](Self::parse) does. Fails with
    /// a `500` in middleware that hasn't read the body with [`load_input`](Self::load_input).
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        let bytes = match &self.loaded {
            Some(Loaded::Bytes(bytes)) => bytes,
            Some(Loaded::Multipart { .. }) => {
                return Err(crate::abort_with(
                    StatusCode::BAD_REQUEST,
                    "A multipart body isn't JSON.",
                ));
            }
            None => {
                return Err(crate::error::fail(
                    "the body hasn't been read: call `load_input` first in a middleware",
                ));
            }
        };

        let mut value: Value = serde_json::from_slice(bytes)
            .map_err(|error| crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid JSON body: {error}")))?;
        if let (Value::Object(body), Some(transforms)) = (&mut value, Transforms::of(&self.parts.extensions)) {
            transforms.apply(body);
        }

        super::typed::deserialize(&value, &[]).map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// A file uploaded with a `multipart/form-data` form, by its input
    /// name, in dot notation: `avatar`, `user.avatar` for `user[avatar]`, or
    /// `photos.0` for the first of `photos[]`.
    ///
    /// Like input, files are read with the body: right away in a handler, and in a middleware
    /// once it calls [`load_input`](Self::load_input).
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

    /// An input value, by dot-notation path: `input("user.name")`. Form fields such as
    /// `user[name]` and `tags[]` nest the same way as JSON, as `user.name` and `tags.0`. Form
    /// fields nested more than 64 levels deep are ignored.
    pub fn input(&self, path: &str) -> Option<&Value> {
        input::get(&self.input, path)
    }

    /// Input flashed for this request after a previous form submission, by dot-notation path.
    /// Reading it doesn't consume it. `None` when the field was absent, its value isn't a `T`,
    /// or this request has no session.
    ///
    /// ```
    /// # fn form(request: laravel::http::Request) {
    /// let name: Option<String> = request.old("name");
    /// let tags = request.old::<Vec<String>>("tags").unwrap_or_default();
    /// # }
    /// ```
    pub fn old<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        self.extension::<Session>()?.old(path)
    }

    /// An input value as a string. `None` when it's missing or isn't a string, such as a JSON
    /// number.
    pub fn string(&self, path: &str) -> Option<&str> {
        self.input(path)?.as_str()
    }

    /// An input value as an integer, parsing strings from forms. `None` when it's missing or
    /// isn't a whole number that fits an `i64`.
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

    /// Whether the input has a value at any of the paths, even an empty one.
    pub fn has_any(&self, paths: &[&str]) -> bool {
        paths.iter().any(|path| self.has(path))
    }

    /// Whether the input has no value at the path. The opposite of [`has`](Self::has).
    pub fn missing(&self, path: &str) -> bool {
        !self.has(path)
    }

    /// Whether the input has a value at the path that isn't `null`, a string of only whitespace,
    /// or an empty list.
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

    /// A query string parameter, by dot-notation path, ignoring body input. `None` when it's
    /// missing or isn't a single value, such as `tags[]`. Input middleware such as `TrimStrings`
    /// apply here as they do to [`input`](Self::input).
    pub fn query(&self, key: &str) -> Option<String> {
        let mut query = input::parse_form(self.uri().query()?);
        if let Some(transforms) = Transforms::of(&self.parts.extensions) {
            transforms.apply(&mut query);
        }
        input::get(&query, key).and_then(Value::as_str).map(str::to_owned)
    }

    /// An input value, deserialized into a type, such as a date, an enum, a float, or a list.
    /// It's `None` when the input is missing, `null`, or an empty string.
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
    /// booleans are read from it: `?max_price=9.99` is an `f64`. Numbers must fit the requested
    /// type, and floats must be finite.
    ///
    /// # Errors
    ///
    /// Fails with a `422` naming the field when the value doesn't fit the type, as
    /// [`parse`](Self::parse) does.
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
    /// First, `T`'s [`authorize`](crate::validation::ValidatesRequest::authorize) runs. Then validation
    /// uses the rules that `T`'s [`rules`](crate::validation::ValidatesRequest::rules) returns. Both rule
    /// and decoding errors are collected, even when another field prevents the type from being
    /// constructed.
    ///
    /// # Errors
    ///
    /// Fails with [`ValidationError::Invalid`](crate::validation::ValidationError::Invalid) when
    /// fields don't pass. As a response, it's a `422` for JSON and API requests, and for browser
    /// requests with a session, a redirect back with the errors and old input, without passwords.
    /// Fails with [`ValidationError::Failed`](crate::validation::ValidationError::Failed) holding
    /// a `403` when `authorize` returns `false`, or the error of `authorize`, `rules`, or an async
    /// rule that couldn't run. Match `Invalid` to render the form yourself, or use `?` for the
    /// standard responses.
    ///
    /// ```no_run
    /// # async fn store(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// #[validate(anyone)]
    /// struct Input { #[validate(bail, required)] name: String }
    /// let input: Input = request.validate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate<T: DeserializeOwned + crate::validation::ValidatesRequest>(
        &self,
    ) -> impl std::future::Future<Output = Result<T, crate::validation::ValidationError>> + Send + '_ {
        self.validate_with(|rules| rules)
    }

    /// Decode and validate input with the rules declared on `T`, plus rules the handler adds, for
    /// a rule that needs a value only the handler has. The closure receives `T`'s rules and
    /// returns them. Added rules run after the field's declared rules.
    ///
    /// # Errors
    ///
    /// Fails as [`validate`](Self::validate) does, with the same responses.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database")]
    /// # async fn update(request: laravel::http::Request, team_id: i64) -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// #[validate(anyone)]
    /// struct UpdateTeam {
    ///     #[validate(required, max_length = 255)]
    ///     name: String,
    /// }
    ///
    /// let team: UpdateTeam = request
    ///     .validate_with(|rules| {
    ///         rules.field("name", [Rule::unique_in::<String>("teams", "name").ignore(team_id)])
    ///     })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate_with<'a, T: DeserializeOwned + crate::validation::ValidatesRequest>(
        &'a self,
        rules: impl FnOnce(crate::validation::Rules) -> crate::validation::Rules + Send + 'a,
    ) -> impl std::future::Future<Output = Result<T, crate::validation::ValidationError>> + Send + 'a {
        use crate::validation::ValidationError;

        let input = &self.input;
        async move {
            if !T::authorize(self).await.map_err(ValidationError::Failed)? {
                return Err(ValidationError::Failed(crate::abort_with(
                    403,
                    "This action is unauthorized.",
                )));
            }
            let rules = rules(
                T::rules(self, T::declared_rules())
                    .await
                    .map_err(ValidationError::Failed)?,
            );
            self.hide_passwords(rules.password_paths(input));
            let validation = rules
                .validate_input(input, Some(self))
                .await
                .map_err(ValidationError::Failed)?;
            let decoded = std::cell::Cell::new(None);
            decode_validated(
                &self.files,
                input,
                &rules,
                validation,
                T::lenient(),
                &|input, message| {
                    decoded.set(Some(super::typed::deserialize_input_with::<T>(input, message)?));
                    Ok(())
                },
            )
            .map_err(|errors| ValidationError::Invalid(errors.for_form(T::form())))?;

            Ok(decoded
                .into_inner()
                .unwrap_or_else(|| unreachable!("input that decodes sets the decoded value")))
        }
    }

    /// Deserialize all input into a type. Forms send every value as text,
    /// so numbers and booleans are read from it: `age=42` is a `u32`, and a
    /// checkbox's `on` is `true`.
    ///
    /// Nested fields such as `address[city]` or `items[0][sku]` deserialize into nested structs
    /// and lists. A list holds its entries in index order, even when the form sends `items[1]`
    /// before `items[0]`. A `null` field counts as missing unless its type is an `Option`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidInput`](crate::validation::InvalidInput), a `422 Unprocessable
    /// Content`, naming each field that doesn't match the type: a missing
    /// `email` is "The email field is required." The error names at most 1,000 fields. In input
    /// of more than about a thousand values, it names only the first missing fields.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        super::typed::deserialize_input(&self.input)
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }
}

/// The message for a value at a path that doesn't decode.
type DecodingMessage<'a> = dyn Fn(&[String], &Message) -> String + 'a;

/// Decodes input into a value that the caller keeps, given the message for a value that doesn't decode.
type Decode<'a> = dyn Fn(&Map<String, Value>, &DecodingMessage<'_>) -> Result<(), InvalidInput> + 'a;

/// Decode validated `input` with `decode`, which takes the input and the message for a value that
/// doesn't decode. A lenient decode leaves out each field that failed. It names no type to decode
/// into, so it compiles once for every validated type.
fn decode_validated(
    files: &Files,
    input: &Map<String, Value>,
    rules: &crate::validation::Rules,
    validation: crate::validation::Validation,
    lenient: bool,
    decode: &Decode<'_>,
) -> Result<(), InvalidInput> {
    files.decode(input, |input| {
        let decode =
            |input: &Map<String, Value>| decode(input, &|path, message| validation.decoding_message(path, message));
        if lenient {
            validation.without_failed_fields(rules, input, decode)
        } else {
            let decoded = decode(input);
            validation.finish(decoded)
        }
    })
}

impl<S: Send + Sync> FromRequest<S> for Request {
    type Rejection = Error;

    async fn from_request(request: http::Request<Body>, _state: &S) -> Result<Self> {
        let mut request = Self::from_http(request);
        request.load_input().await?;
        Ok(request)
    }
}

fn body_input(kind: BodyKind, bytes: &[u8], max_fields: usize) -> Result<Map<String, Value>> {
    match kind {
        BodyKind::Json if !bytes.is_empty() => match serde_json::from_slice(bytes) {
            Ok(Value::Object(object)) => Ok(object),
            Ok(_) => Ok(Map::new()),
            Err(error) => Err(crate::abort_with(
                StatusCode::BAD_REQUEST,
                format!("Invalid JSON body: {error}"),
            )),
        },
        BodyKind::Form => input::parse_form_body(bytes, max_fields),
        _ => Ok(Map::new()),
    }
}

pub(crate) fn is_over_limit(error: &(dyn StdError + 'static)) -> bool {
    std::iter::successors(Some(error), |&error| error.source()).any(<dyn StdError>::is::<LengthLimitError>)
}

fn is_param(key: &str, name: &str) -> bool {
    key == name || key.strip_prefix(name).is_some_and(|rest| rest.starts_with('['))
}

/// The content types an `Accept` header lists, lowercased, most preferred first.
fn acceptable_types(headers: &HeaderMap) -> Vec<String> {
    let mut types: Vec<(String, f32)> = headers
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

    types.sort_by(|a, b| b.1.total_cmp(&a.1));
    types.into_iter().map(|(kind, _)| kind).collect()
}

/// Which of the content types the `Accept` header prefers, as [`Request::prefers`] describes.
pub(crate) fn prefers<'a>(headers: &HeaderMap, types: &[&'a str]) -> Option<&'a str> {
    acceptable_types(headers).iter().find_map(|accept| {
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

fn full_type(kind: &str) -> String {
    if kind.contains('/') {
        kind.to_ascii_lowercase()
    } else {
        mime_guess::from_ext(kind).first_raw().unwrap_or(kind).to_owned()
    }
}

fn matches_type(accept: &str, kind: &str) -> bool {
    if accept == kind {
        return true;
    }
    let (accept_type, accept_subtype) = accept.split_once('/').unwrap_or((accept, ""));
    let (kind_type, kind_subtype) = kind.split_once('/').unwrap_or((kind, ""));

    accept_type == kind_type && (accept_subtype == "*" || kind_subtype.ends_with(&format!("+{accept_subtype}")))
}

fn object(value: impl Serialize) -> Result<Map<String, Value>> {
    match serde_json::to_value(value)? {
        Value::Object(object) => Ok(object),
        Value::Null => Ok(Map::new()),
        other => Err(crate::error::fail(format!(
            "input must be a JSON object, not `{other}`"
        ))),
    }
}

/// The scheme and host a request was made to, such as `https://example.com`.
///
/// Behind a chain of proxies, `X-Forwarded-*` headers list a value per hop.
/// The first is the one the client used.
/// The kernel already removed untrusted proxies' headers.
///
/// Malformed hosts are skipped, falling back to the next header or URI authority. A host
/// such as `example.com:@evil.com` would otherwise pass for `example.com` in
/// [`TrustHosts`](crate::http::middleware::TrustHosts) while every URL built
/// from it pointed at `evil.com`.
pub fn origin(headers: &HeaderMap, uri: &Uri) -> String {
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
        assert_eq!(request.old::<String>("name"), None);

        let session = Session::start("old-input-test".to_owned(), Map::new(), crate::session::Write::New).unwrap();
        request.extensions_mut().insert(session.clone());
        assert_eq!(request.old::<String>("name"), None);
        session.flash(
            "_old_input",
            serde_json::json!({
                "name": "Previous",
                "users": {"7": {"name": "Sparse"}},
                "tags": ["rust"],
                "blank": null,
            }),
        );

        assert_eq!(request.old("name"), Some("Previous".to_owned()));
        assert_eq!(request.old("name"), Some("Previous".to_owned()));
        assert_eq!(request.input("name"), Some(&Value::from("Current")));
        assert_eq!(request.old("users.7.name"), Some("Sparse".to_owned()));
        assert_eq!(request.old("tags"), Some(vec!["rust".to_owned()]));
        assert_eq!(request.old::<u32>("name"), None);
        assert_eq!(request.old("blank"), Some(Value::Null));
        assert_eq!(request.old::<Value>("missing"), None);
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

        assert_eq!(origin(&headers, &Uri::from_static("/")), "http://localhost");
    }

    async fn json_request() -> Request {
        let request = http::Request::post("/users?page=2")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"name":"Taylor","admin":true,"age":"40"}"#))
            .unwrap();

        Request::from_request(request, &()).await.unwrap()
    }

    #[tokio::test]
    async fn input_merges_the_query_and_reads_values_as_types() {
        let request = json_request().await;

        assert_eq!(request.string("page"), Some("2"));
        assert_eq!(request.integer("age"), Some(40));
        assert!(request.boolean("admin"));
        assert!(!request.boolean("missing"));
        assert_eq!(request.query("name"), None);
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
            .body(Body::from(vec![b' '; 2 * 1024 * 1024 + 1]))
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

        assert_eq!(origin(&headers, &Uri::from_static("/")), "https://example.com");
    }
}

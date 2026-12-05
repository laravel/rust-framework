use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::extract::{FromRequest, FromRequestParts};
use axum::handler::Handler;
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};

use super::mercure;
use crate::Result;
use crate::config::broadcasting::{ConnectionConfig, Mercure};
use crate::http::Request;

/// A presence channel subscriber's identity: an ID, plus information that the channel's other
/// subscribers see. A [`Channels::presence`] handler returns it.
#[derive(Clone, Debug)]
pub struct Member {
    id: String,
    info: Value,
}

impl Member {
    /// Creates a member with `id` and `info`. Take both values from the authenticated user, never
    /// from the request's input.
    ///
    /// ```
    /// # fn example() -> laravel::Result<()> {
    /// use laravel::broadcast::Member;
    /// use serde_json::json;
    ///
    /// let member = Member::new("7", json!({ "name": "Taylor" }))?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when `id` is empty, or when `info` can't be serialized.
    pub fn new(id: impl Into<String>, info: impl Serialize) -> Result<Self> {
        let id = id.into();
        if id.is_empty() {
            return Err(crate::error::fail("a presence member requires a nonempty ID"));
        }
        Ok(Self {
            id,
            info: serde_json::to_value(info)?,
        })
    }
}

type Authorize = Arc<
    dyn Fn(axum::extract::Request) -> BoxFuture<'static, std::result::Result<Option<Member>, Response>> + Send + Sync,
>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Private,
    Presence,
}

#[derive(Clone)]
enum Segment {
    Literal(String),
    Parameter(String),
}

#[derive(Clone)]
struct Route {
    kind: Kind,
    pattern: String,
    segments: Vec<Segment>,
    authorize: Authorize,
}

/// The handlers that decide who may subscribe to private and presence channels.
///
/// Register them with [`Routing::channels`](crate::routing::Routing::channels), which adds
/// `POST /broadcasting/auth` to the `web` group with scoped model bindings, where sessions and CSRF
/// protection apply. Your handlers check the user and decide whether they may subscribe. To use
/// another path, other middleware, or another broadcast connection, route a `Channels` as an
/// ordinary `POST` handler instead (chain [`scope_bindings`](crate::routing::Route::scope_bindings)
/// on that route if your channels use nested model bindings).
///
/// Patterns leave out the `private-` or `presence-` prefix. A pattern must match the whole channel
/// name, and matching is case-sensitive. A `{parameter}` matches one nonempty segment between
/// dots, and `Params` reads the channel name's captures, not the endpoint's. A handler that takes
/// a model binds it by the capture named after the model, as a route handler does. The endpoint
/// denies unregistered, unsupported, and encrypted channels with a `403`. It also denies channels
/// whose model has no row or whose capture doesn't parse.
///
/// The endpoint accepts `socket_id` and `channel_name` as form fields or JSON. It returns a `400`
/// for a malformed channel name or socket ID before any handler runs. With a Mercure connection,
/// it instead accepts a `channel_names` list of 1 to 100 channels, runs each channel's handler,
/// marks the denied channels in its response, and grants the others in the hub's cookie. The server builds and signs
/// each response and sends it with `Cache-Control: no-store, private`, so member data that the
/// client submits can't change the response. Authorization requests keep the session's flash
/// data for the next page.
///
/// ```
/// use laravel::{broadcast::Channels, routing::Params};
///
/// fn channels(channel: &mut Channels) {
///     channel.private("orders.{order}", |Params(order): Params<u64>| async move {
///         Ok(order == 42)
///     });
/// }
/// ```
#[derive(Clone, Default)]
pub struct Channels {
    routes: Vec<Route>,
    connection: Option<String>,
}

impl fmt::Debug for Channels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let routes: Vec<_> = self.routes.iter().map(|route| (route.kind, &route.pattern)).collect();
        f.debug_struct("Channels")
            .field("routes", &routes)
            .field("connection", &self.connection)
            .finish()
    }
}

impl Channels {
    /// Authorizes subscriptions to private channels that match `pattern`, such as
    /// `orders.{order}`. The handler returns `bool` or `laravel::Result<bool>`, and `true` allows
    /// the subscription.
    ///
    /// Handlers take the same extractors that route handlers take, such as `Params`, `Inject`,
    /// config sections, and `Request`. An extractor that reads the body must come last. The first
    /// pattern that matches decides, so a denial doesn't fall through to a later pattern.
    ///
    /// # Panics
    ///
    /// Panics for an invalid pattern or a duplicate pattern of the same channel kind.
    #[track_caller]
    pub fn private<H, T>(&mut self, pattern: &str, handler: H) -> &mut Self
    where
        H: ChannelHandler<T, bool>,
        T: 'static,
    {
        self.register(
            Kind::Private,
            pattern,
            Arc::new(move |request| {
                let handler = handler.clone();
                Box::pin(async move {
                    if handler.call(request).await? {
                        Ok(None)
                    } else {
                        Err(crate::abort(403).into_response())
                    }
                })
            }),
        )
    }

    /// Authorizes subscriptions to presence channels that match `pattern`. The handler returns
    /// `Option<Member>` or `laravel::Result<Option<Member>>`. Return the [`Member`] that joins, or
    /// `None` to deny the subscription. Reverb or the Mercure hub tracks who is subscribed. Handlers take the same
    /// extractors as [`private`](Self::private) handlers.
    ///
    /// # Panics
    ///
    /// Panics for an invalid pattern or a duplicate pattern of the same channel kind.
    #[track_caller]
    pub fn presence<H, T>(&mut self, pattern: &str, handler: H) -> &mut Self
    where
        H: ChannelHandler<T, Option<Member>>,
        T: 'static,
    {
        self.register(
            Kind::Presence,
            pattern,
            Arc::new(move |request| {
                let handler = handler.clone();
                Box::pin(async move {
                    handler
                        .call(request)
                        .await?
                        .map(Some)
                        .ok_or_else(|| crate::abort(403).into_response())
                })
            }),
        )
    }

    /// Signs subscription grants with this broadcast connection's credentials instead of the
    /// default connection's. The client can't choose the connection.
    pub fn via(&mut self, connection: impl Into<String>) -> &mut Self {
        self.connection = Some(connection.into());
        self
    }

    #[track_caller]
    fn register(&mut self, kind: Kind, pattern: &str, authorize: Authorize) -> &mut Self {
        assert!(
            !self
                .routes
                .iter()
                .any(|route| route.kind == kind && route.pattern == pattern),
            "duplicate broadcast channel pattern `{pattern}`"
        );
        let mut names = Vec::new();
        let segments = pattern
            .split('.')
            .map(|segment| {
                if let Some(name) = segment.strip_prefix('{').and_then(|name| name.strip_suffix('}')) {
                    assert!(
                        !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
                        "invalid broadcast channel parameter `{name}`"
                    );
                    assert!(!names.contains(&name), "duplicate broadcast channel parameter `{name}`");
                    names.push(name);
                    Segment::Parameter(name.to_owned())
                } else {
                    assert!(
                        super::Channel::public(segment).is_ok(),
                        "invalid broadcast channel pattern `{pattern}`"
                    );
                    Segment::Literal(segment.to_owned())
                }
            })
            .collect();
        self.routes.push(Route {
            kind,
            pattern: pattern.to_owned(),
            segments,
            authorize,
        });
        self
    }

    async fn authorize(self, raw: axum::extract::Request) -> Result<Response> {
        let request = Request::from_request(raw, &()).await?;
        if let Some(session) = request.extension::<crate::session::Session>() {
            session.reflash();
        }
        let config = crate::config();
        let name = self.connection.as_ref().unwrap_or(&config.broadcasting.default);
        if matches!(
            config.broadcasting.connections.get(name),
            Some(ConnectionConfig::Mercure(_))
        ) && let ConnectionConfig::Mercure(settings) = config
            .broadcasting
            .connection(name)
            .map_err(|error| crate::error::fail(error))?
        {
            return self.authorize_mercure(request, settings).await;
        }
        let socket = request
            .input("socket_id")
            .and_then(crate::http::input::InputValue::as_str)
            .ok_or_else(|| crate::abort_with(400, "Broadcast authorization requires a `socket_id` string."))?;
        super::validate_socket(socket)?;
        let wire = request
            .input("channel_name")
            .and_then(crate::http::input::InputValue::as_str)
            .ok_or_else(|| crate::abort_with(400, "Broadcast authorization requires a `channel_name` string."))?;
        let (kind, logical) = requested_channel(wire)?;
        let (route, captures) = self
            .routes
            .iter()
            .filter(|route| route.kind == kind)
            .find_map(|route| route.captures(logical).map(|captures| (route, captures)))
            .ok_or_else(|| crate::abort(403))?;
        let config = crate::config();
        let connection = self.connection.as_ref().unwrap_or(&config.broadcasting.default);
        let settings = match config
            .broadcasting
            .connection(connection)
            .map_err(|error| crate::error::fail(error))?
        {
            ConnectionConfig::Reverb(settings) => settings,
            ConnectionConfig::Log | ConnectionConfig::Discard => return Err(crate::abort(403)),
            _ => unreachable!("every broadcast connection the configuration defines is handled above"),
        };
        let socket = socket.to_owned();
        let wire = wire.to_owned();
        let mut current = request
            .current_route()
            .expect("channels run as a route's handler")
            .clone();
        current.params = captures;
        let mut raw = request.into_http();
        raw.extensions_mut().insert(current);
        let member = match (route.authorize)(raw).await {
            Ok(member) => member,
            Err(response) => return Ok(response),
        };
        let channel_data = member
            .map(|member| {
                serde_json::to_string(&json!({
                    "user_id": member.id,
                    "user_info": member.info,
                }))
            })
            .transpose()?;
        let response = super::grant(settings, &socket, &wire, channel_data);
        Ok(axum::Json(response).into_response())
    }

    /// Authorizes every channel the Echo Mercure connector has joined at once, since one cookie
    /// guards its single connection to the hub. A refused channel is flagged rather than failing
    /// the others.
    async fn authorize_mercure(&self, request: Request, settings: &Mercure) -> Result<Response> {
        let names = mercure_channel_names(&request)?;
        let subject = crate::http::identity::user_key(&request).await.ok().flatten();
        let host = request.host();
        let (parts, body) = request.into_http().into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await?;

        let mut channels = Vec::with_capacity(names.len());
        let mut private = Vec::new();
        let mut presence = Vec::new();
        let mut whispers = Vec::new();
        for name in names {
            let Some((kind, logical)) = mercure_channel(&name) else {
                channels.push(json!({ "name": name }));
                continue;
            };
            let route = logical.and_then(|logical| {
                self.routes
                    .iter()
                    .filter(|route| route.kind == kind)
                    .find_map(|route| route.captures(logical).map(|captures| (route, captures)))
            });
            let Some((route, captures)) = route else {
                channels.push(json!({ "name": name, "denied": true }));
                continue;
            };
            let mut raw = axum::extract::Request::from_parts(parts.clone(), body.clone().into());
            raw.extensions_mut()
                .get_mut::<CurrentRoute>()
                .expect("channels run as a route's handler")
                .params = captures;
            let member = match (route.authorize)(raw).await {
                Ok(member) => member,
                Err(response) if response.status() == http::StatusCode::FORBIDDEN => {
                    channels.push(json!({ "name": name, "denied": true }));
                    continue;
                }
                Err(response) => return Ok(response),
            };

            let topic = mercure::channel_topic(settings, &name);
            match member {
                Some(member) => presence.push(mercure::grant(
                    &["subscribe"],
                    &[topic],
                    &[mercure::subscription_pattern(settings, &name)],
                    Some(json!({ "user_id": member.id, "user_info": member.info })),
                )),
                None => private.push(topic),
            }
            whispers.push(mercure::whisper_topic(settings, &name));
            channels.push(json!({ "name": name }));
        }

        let mut grants = Vec::with_capacity(presence.len() + 2);
        if !private.is_empty() {
            grants.push(mercure::grant(&["subscribe"], &private, &[], None));
        }
        grants.append(&mut presence);
        if settings.client_events && !whispers.is_empty() {
            grants.push(mercure::grant(&["subscribe", "publish"], &whispers, &[], None));
        }

        let lifetime = *settings.subscribe_expiration;
        let token = mercure::token(
            settings,
            settings.subscribe_key(),
            settings.subscribe_url(),
            Some(subject.as_deref().unwrap_or("anonymous")),
            lifetime,
            grants,
        )?;
        // Browsers silently drop a cookie past this size, which would leave every grant unused.
        if settings.cookie().len() + token.len() > MAX_COOKIE_BYTES {
            return Err(crate::error::fail(format!(
                "the Mercure token for these {} channels exceeds the browser's {MAX_COOKIE_BYTES}-byte cookie limit",
                channels.len()
            )));
        }
        let hub = url::Url::parse(settings.subscribe_url()).map_err(|error| crate::error::fail(error.to_string()))?;
        let mut cookie = crate::cookie::Cookie::new(settings.cookie(), token)
            .max_age(lifetime)
            .path(hub.path())
            .secure(hub.scheme() != "http")
            .http_only(true)
            .same_site(crate::cookie::SameSite::Strict);
        if let Some(domain) = mercure_cookie_domain(&host, &hub)? {
            cookie = cookie.domain(domain);
        }

        let mut response = crate::http::Response::new(crate::http::Json(json!({
            "channel_names": channels,
            "expires_in": lifetime.as_secs(),
            "topic_prefix": settings.topic_prefix,
            "client_events": settings.client_events,
        })));
        crate::http::response_headers::attach_as_is(&mut response, cookie);

        Ok(response.into_http())
    }
}

/// The most bytes browsers accept for a cookie's name and value.
const MAX_COOKIE_BYTES: usize = 4096;

/// The deduplicated `channel_names` of a Mercure authorization request, which must hold 1 to 100
/// strings, a cap that bounds the handlers one request runs and keeps the cookie small.
fn mercure_channel_names(request: &Request) -> Result<Vec<String>> {
    let values = request
        .input("channel_names")
        .and_then(crate::http::input::InputValue::as_array)
        .filter(|values| !values.is_empty() && values.len() <= 100)
        .ok_or_else(|| crate::abort(403))?;
    let mut names: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        let name = value.as_str().ok_or_else(|| crate::abort(403))?;
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }

    Ok(names)
}

/// The kind and name of a channel that needs authorization, with no name when the channel is
/// invalid or encrypted and so always denied, or `None` for a public channel.
fn mercure_channel(wire: &str) -> Option<(Kind, Option<&str>)> {
    if wire.starts_with("private-encrypted-") {
        return Some((Kind::Private, None));
    }
    if let Some(name) = wire.strip_prefix("private-") {
        return Some((Kind::Private, super::Channel::private(name).is_ok().then_some(name)));
    }
    if let Some(name) = wire.strip_prefix("presence-") {
        return Some((Kind::Presence, super::Channel::presence(name).is_ok().then_some(name)));
    }

    None
}

/// The `Domain` of the subscriber cookie, so a hub on a sibling or child domain still receives it,
/// or `None` when the hub has the application's host.
fn mercure_cookie_domain(host: &str, hub: &url::Url) -> Result<Option<String>> {
    let Some(hub_host) = hub.host_str() else {
        return Ok(None);
    };
    let hub_host = hub_host.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if hub_host == host {
        return Ok(None);
    }
    if hub_host.ends_with(&format!(".{host}")) {
        return Ok(Some(host));
    }
    let segments: Vec<&str> = host.split('.').collect();
    for start in 0..segments.len().saturating_sub(1) {
        let domain = segments[start..].join(".");
        if hub_host == domain || hub_host.ends_with(&format!(".{domain}")) {
            return Ok(Some(format!(".{domain}")));
        }
    }

    Err(crate::error::fail(format!(
        "the Mercure hub `{hub_host}` doesn't share a registrable domain with the application host `{host}`, so it can't receive the subscriber cookie; adjust the connection's public URL"
    )))
}

/// The kind and name of the channel a subscription asks to join. Only private and presence
/// channels need authorization, and encrypted channels aren't supported, so others are forbidden...
fn requested_channel(wire: &str) -> Result<(Kind, &str)> {
    let (kind, name, channel) = if wire.starts_with("private-encrypted-") {
        return Err(crate::abort(403));
    } else if let Some(name) = wire.strip_prefix("private-") {
        (Kind::Private, name, super::Channel::private(name))
    } else if let Some(name) = wire.strip_prefix("presence-") {
        (Kind::Presence, name, super::Channel::presence(name))
    } else {
        return Err(crate::abort(403));
    };
    channel.map_err(|_| crate::abort_with(400, "Invalid broadcast channel name."))?;

    Ok((kind, name))
}

impl Route {
    fn captures(&self, channel: &str) -> Option<Vec<(String, String)>> {
        let mut values = channel.split('.');
        let mut captures = Vec::new();
        for segment in &self.segments {
            let value = values.next().filter(|value| !value.is_empty())?;
            match segment {
                Segment::Literal(literal) if literal != value => return None,
                Segment::Literal(_) => {}
                Segment::Parameter(name) => captures.push((name.clone(), value.to_owned())),
            }
        }
        values.next().is_none().then_some(captures)
    }
}

impl crate::routing::Handler<(Channels,)> for Channels {
    fn into_method_router(self, filter: axum::routing::MethodFilter) -> axum::routing::MethodRouter {
        axum::routing::on(filter, self)
    }
}

impl Handler<(Channels,), ()> for Channels {
    type Future = BoxFuture<'static, Response>;

    fn call(self, request: axum::extract::Request, (): ()) -> Self::Future {
        Box::pin(async move {
            let mut response = self.authorize(request).await.into_response();
            response.headers_mut().insert(
                http::header::CACHE_CONTROL,
                http::HeaderValue::from_static("no-store, private"),
            );
            response
        })
    }
}

#[doc(hidden)]
pub trait ChannelHandler<T, D>: Clone + Send + Sync + 'static {
    fn call(self, request: axum::extract::Request) -> BoxFuture<'static, std::result::Result<D, Response>>;
}

trait IntoDecision<D> {
    fn into_decision(self) -> Result<D>;
}

impl IntoDecision<bool> for bool {
    fn into_decision(self) -> Result<bool> {
        Ok(self)
    }
}

impl IntoDecision<bool> for Result<bool> {
    fn into_decision(self) -> Result<bool> {
        self
    }
}

impl IntoDecision<Option<Member>> for Option<Member> {
    fn into_decision(self) -> Result<Option<Member>> {
        Ok(self)
    }
}

impl IntoDecision<Option<Member>> for Result<Option<Member>> {
    fn into_decision(self) -> Result<Option<Member>> {
        self
    }
}

impl<F, Fut, D> ChannelHandler<(), D> for F
where
    F: FnOnce() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future + Send + 'static,
    Fut::Output: IntoDecision<D>,
{
    fn call(self, _: axum::extract::Request) -> BoxFuture<'static, std::result::Result<D, Response>> {
        Box::pin(async move { self().await.into_decision().map_err(IntoResponse::into_response) })
    }
}

/// Turns an extractor's `404` or unauthenticated rejection into a `403`, so that a guest, a
/// missing model, or a parameter that doesn't parse denies the subscription. Other rejections pass
/// through unchanged.
fn rejected(rejection: impl IntoResponse) -> Response {
    let response = rejection.into_response();
    if matches!(
        response.status(),
        http::StatusCode::NOT_FOUND | http::StatusCode::UNAUTHORIZED
    ) || response.extensions().get::<crate::auth::GuestRejected>().is_some()
    {
        return crate::abort(403).into_response();
    }

    response
}

macro_rules! channel_handler {
    ($($part:ident : $value:ident,)* ; $last:ident : $last_value:ident) => {
        impl<F, Fut, D, M, $($part,)* $last> ChannelHandler<(M, $($part,)* $last), D> for F
        where
            F: FnOnce($($part,)* $last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future + Send + 'static,
            Fut::Output: IntoDecision<D>,
            $($part: FromRequestParts<()> + Send,)*
            $last: FromRequest<(), M> + Send,
            M: 'static,
        {
            fn call(self, request: axum::extract::Request) -> BoxFuture<'static, std::result::Result<D, Response>> {
                Box::pin(async move {
                    let (mut parts, body) = request.into_parts();
                    $(let $value = $part::from_request_parts(&mut parts, &()).await.map_err(rejected)?;)*
                    let request = axum::extract::Request::from_parts(parts, body);
                    let $last_value = $last::from_request(request, &()).await.map_err(rejected)?;
                    self($($value,)* $last_value).await.into_decision().map_err(IntoResponse::into_response)
                })
            }
        }
    };
}

impl<F, Fut, D, M, A> ChannelHandler<(M, A), D> for F
where
    F: FnOnce(A) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future + Send + 'static,
    Fut::Output: IntoDecision<D>,
    A: FromRequest<(), M> + Send,
    M: 'static,
{
    fn call(self, request: axum::extract::Request) -> BoxFuture<'static, std::result::Result<D, Response>> {
        Box::pin(async move {
            let argument = A::from_request(request, &()).await.map_err(rejected)?;
            self(argument)
                .await
                .into_decision()
                .map_err(IntoResponse::into_response)
        })
    }
}

channel_handler!(A1:a1, ; A2:a2);
channel_handler!(A1:a1, A2:a2, ; A3:a3);
channel_handler!(A1:a1, A2:a2, A3:a3, ; A4:a4);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, ; A5:a5);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, ; A6:a6);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, ; A7:a7);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, ; A8:a8);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, ; A9:a9);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, ; A10:a10);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, ; A11:a11);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, A11:a11, ; A12:a12);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, A11:a11, A12:a12, ; A13:a13);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, A11:a11, A12:a12, A13:a13, ; A14:a14);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, A11:a11, A12:a12, A13:a13, A14:a14, ; A15:a15);
channel_handler!(A1:a1, A2:a2, A3:a3, A4:a4, A5:a5, A6:a6, A7:a7, A8:a8, A9:a9, A10:a10, A11:a11, A12:a12, A13:a13, A14:a14, A15:a15, ; A16:a16);

impl crate::routing::Routing {
    /// Registers broadcast channel authorization at `POST /broadcasting/auth`, in the `web` group
    /// with scoped model bindings.
    ///
    /// Each channel's handler decides who may join the channel. Nested model captures such as
    /// `teams.{team}.orders.{order}` scope the child model to its parent. The endpoint denies a
    /// channel that no handler's pattern matches with a `403`. To use a custom path, middleware, or
    /// connection, register [`Channels`] as an ordinary `POST` handler instead.
    pub fn channels(&mut self, register: impl FnOnce(&mut Channels) + 'static) -> &mut Self {
        self.web(move |routes| {
            let mut channels = Channels::default();
            register(&mut channels);
            routes.post("/broadcasting/auth", channels).scope_bindings();
        })
    }
}

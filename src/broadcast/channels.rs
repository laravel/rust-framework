use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::extract::{FromRequest, FromRequestParts};
use axum::handler::Handler;
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Sha256;

use crate::config::broadcast::ConnectionConfig;
use crate::http::Request;
use crate::routing::CapturedParams;
use crate::{Error, Result};

/// A presence member's server-selected identity and public information.
/// Other subscribers can read this information.
#[derive(Clone, Debug)]
pub struct Member {
    id: String,
    info: Value,
}

impl Member {
    /// Create a member from trusted application data, never from a submitted user ID.
    ///
    /// # Errors
    ///
    /// Fails for an empty ID or when the public information cannot be serialized.
    pub fn new(id: impl Into<String>, info: impl Serialize) -> Result<Self> {
        let id = id.into();
        if id.is_empty() {
            return Err(Error::msg(500, "a presence member requires a nonempty ID"));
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

/// Private and presence channel routes, also usable as an ordinary POST handler.
///
/// Register with [`Routing::channels`](crate::foundation::Routing::channels) to install
/// `POST /broadcasting/auth` in the `web` group. Applications authenticate requests
/// and make access decisions in their handlers or middleware.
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
    /// Register a private-channel handler returning `bool` or `laravel::Result<bool>`.
    ///
    /// Handlers accept ordinary extractors, including `Params`, `Inject`, config sections,
    /// and `Request`. The body-reading extractor, if any, must be last.
    /// The first matching registration decides access; denial never falls through.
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

    /// Register a presence-channel handler returning `Option<Member>` or `laravel::Result<Option<Member>>`.
    /// `None` denies access. The member ID and public information must come from trusted
    /// application state. Presence membership itself is maintained by Reverb.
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

    /// Select the broadcast connection whose credentials sign subscription grants.
    /// Otherwise the configured default is used. The client cannot select this connection.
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
        let socket = request
            .input("socket_id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::msg(400, "Broadcast authorization requires a `socket_id` string."))?;
        super::validate_socket(socket)?;
        let wire = request
            .input("channel_name")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::msg(400, "Broadcast authorization requires a `channel_name` string."))?;
        let (kind, logical) = if wire.starts_with("private-encrypted-") {
            return Err(crate::abort(403));
        } else if let Some(name) = wire.strip_prefix("private-") {
            super::Channel::private(name).map_err(|_| Error::msg(400, "Invalid broadcast channel name."))?;
            (Kind::Private, name)
        } else if let Some(name) = wire.strip_prefix("presence-") {
            super::Channel::presence(name).map_err(|_| Error::msg(400, "Invalid broadcast channel name."))?;
            (Kind::Presence, name)
        } else {
            return Err(crate::abort(403));
        };
        let (route, captures) = self
            .routes
            .iter()
            .filter(|route| route.kind == kind)
            .find_map(|route| route.captures(logical).map(|captures| (route, captures)))
            .ok_or_else(|| crate::abort(403))?;
        let config = crate::config();
        let connection = self.connection.as_ref().unwrap_or(&config.broadcast.default);
        let settings = match config.broadcast.connections.get(connection) {
            Some(ConnectionConfig::Reverb(settings)) => settings,
            Some(ConnectionConfig::Log | ConnectionConfig::Discard) => return Err(crate::abort(403)),
            None => {
                return Err(Error::msg(
                    500,
                    format!("broadcast connection `{connection}` isn't configured"),
                ));
            }
        };
        crate::config::broadcast::validate(settings).map_err(|error| Error::msg(500, error))?;
        let socket = socket.to_owned();
        let wire = wire.to_owned();
        let mut raw = request.into_http();
        raw.extensions_mut().insert(CapturedParams(captures));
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
        let mut signed = format!("{socket}:{wire}");
        if let Some(data) = &channel_data {
            signed.push(':');
            signed.push_str(data);
        }
        let mut mac =
            Hmac::<Sha256>::new_from_slice(settings.secret.as_bytes()).expect("HMAC accepts keys of any length");
        mac.update(signed.as_bytes());
        let mut response = json!({"auth": format!("{}:{}", settings.key, hex::encode(mac.finalize().into_bytes()))});
        if let Some(data) = channel_data {
            response["channel_data"] = Value::String(data);
        }
        Ok(axum::Json(response).into_response())
    }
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
                    $(let $value = $part::from_request_parts(&mut parts, &()).await.map_err(IntoResponse::into_response)?;)*
                    let request = axum::extract::Request::from_parts(parts, body);
                    let $last_value = $last::from_request(request, &()).await.map_err(IntoResponse::into_response)?;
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
            let argument = A::from_request(request, &())
                .await
                .map_err(IntoResponse::into_response)?;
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

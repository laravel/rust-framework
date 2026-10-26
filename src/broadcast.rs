//! Broadcast events to Reverb through the queue, or publish them immediately.
//!
//! `#[derive(Event)]` with `#[event(broadcast(private = "orders.{order_id}"))]`
//! broadcasts public fields automatically. Use `#[event(broadcast)]` and implement
//! [`Broadcast`] when channels or the public payload need application logic.

mod anonymous;
mod channels;
mod fake;
mod reverb;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::IntoFuture;
use std::panic::Location;
use std::sync::LazyLock;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::broadcast::ConnectionConfig;
use crate::context::Context;
use crate::queue::{Attempt, Job, JobOptions};
use crate::{Error, Result};

pub use anonymous::{PendingChannel, PendingSend, presence, private, public};
pub use channels::{ChannelHandler, Channels, Member};
pub(crate) use fake::Fakes;
pub use fake::{BroadcastFake, Broadcasted, fake};
#[doc(hidden)]
pub use serde_json as __serde_json;

/// A destination for a broadcast. Constructors take the logical name, without a
/// `private-` or `presence-` prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel(String);

impl Channel {
    /// A channel anyone may subscribe to.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, an invalid character, or a wire name longer than 200 bytes.
    pub fn public(name: impl Into<String>) -> Result<Self> {
        Self::new("", &name.into())
    }

    /// A channel whose subscriptions require authorization.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, an invalid character, or a wire name longer than 200 bytes.
    pub fn private(name: impl Into<String>) -> Result<Self> {
        Self::new("private-", &name.into())
    }

    /// A channel that shares member information with authorized subscribers.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, an invalid character, or a wire name longer than 200 bytes.
    pub fn presence(name: impl Into<String>) -> Result<Self> {
        Self::new("presence-", &name.into())
    }

    fn new(prefix: &str, name: &str) -> Result<Self> {
        if name.is_empty()
            || prefix.len() + name.len() > 200
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-=@,.;".contains(&byte))
        {
            return Err(Error::msg(
                500,
                format!(
                    "the broadcast channel `{prefix}{}` must contain ASCII letters, digits, or _ - = @ , . ;, up to 200 bytes including its prefix",
                    name.escape_debug()
                ),
            ));
        }
        Ok(Self(format!("{prefix}{name}")))
    }

    /// The complete wire name, including its private or presence prefix.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An event's destinations and browser-visible payload.
///
/// The event derive supplies the default name and public-field payload separately,
/// so an implementation only needs [`broadcast_on`](Self::broadcast_on).
/// Methods run once when the event executes, not on each delivery attempt.
///
/// ```
/// use laravel::broadcast::{Broadcast, Channel};
/// use laravel::event::Event;
///
/// #[derive(Event)]
/// #[event(broadcast)]
/// struct OrderShipped { pub order_id: u64 }
///
/// impl Broadcast for OrderShipped {
///     fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
///         Ok(vec![Channel::private(format!("orders.{}", self.order_id))?])
///     }
/// }
/// ```
pub trait Broadcast: __Event {
    /// Channels to publish to. An empty list skips delivery.
    ///
    /// # Errors
    ///
    /// Returns failures constructing the destinations.
    fn broadcast_on(&self) -> Result<Vec<Channel>>;

    /// The exact wire event name. Defaults to the struct name, without its module path.
    fn broadcast_as(&self) -> &str {
        Self::__NAME
    }

    /// The public JSON object. Defaults to the derive's unrestricted `pub` fields.
    ///
    /// # Errors
    ///
    /// Returns serialization failures. A non-object payload fails dispatch.
    fn broadcast_with(&self) -> Result<Value> {
        self.__payload()
    }

    /// Whether to broadcast this dispatch. Local listeners still run when this is false.
    fn broadcast_when(&self) -> bool {
        true
    }
}

#[doc(hidden)]
pub trait __Event: Send + Sync + 'static {
    const __NAME: &'static str;
    fn __payload(&self) -> Result<Value>;
}

/// Dispatch an event, with optional socket exclusion and broadcast connection overrides.
///
/// Await the returned builder to run the same dispatcher as `event::dispatch`, including
/// local listeners. Dropping the builder does nothing.
///
/// ```no_run
/// use laravel::{broadcast, event::Event};
///
/// #[derive(Event)]
/// #[event(broadcast(private = "orders.{order_id}"))]
/// struct OrderShipped { pub order_id: u64 }
///
/// # async fn example() -> laravel::Result<()> {
/// broadcast::event(OrderShipped { order_id: 42 }).to_others().await?;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// Panics when awaited outside an application context.
#[track_caller]
pub fn event<E: Broadcast>(event: E) -> PendingBroadcast<E> {
    PendingBroadcast {
        event,
        options: Options::default(),
        caller: Location::caller(),
    }
}

/// An event dispatch with broadcast-specific options, sent only when awaited.
#[must_use = "a broadcast event is dispatched only when awaited"]
pub struct PendingBroadcast<E> {
    event: E,
    options: Options,
    caller: &'static Location<'static>,
}

impl<E> fmt::Debug for PendingBroadcast<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingBroadcast")
            .field("event", &std::any::type_name::<E>())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<E: Broadcast> PendingBroadcast<E> {
    /// Exclude the request's `X-Socket-ID` connection. Without a header, nobody is excluded.
    /// A malformed header fails dispatch when awaited. This does not exclude the user's other sockets.
    pub fn to_others(mut self) -> Self {
        self.options.exclude = Exclude::Others;
        self
    }

    /// Exclude one explicit socket, including when dispatching outside HTTP.
    /// An ID without the form `digits.digits` fails dispatch when awaited.
    pub fn except_socket(mut self, socket: impl Into<String>) -> Self {
        self.options.exclude = Exclude::Socket(socket.into());
        self
    }

    /// Select a named broadcast connection, not a queue connection.
    pub fn via(mut self, connection: impl Into<String>) -> Self {
        self.options.connection = Some(connection.into());
        self
    }

    /// Select the queue connection for this event's delivery job.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.options.queue_connection = Some(connection.into());
        self
    }

    /// Select the queue for this event's delivery job.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.options.queue = Some(queue.into());
        self
    }
}

impl<E: Broadcast> IntoFuture for PendingBroadcast<E> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::broadcast::event()", self.caller);
            self.options.resolve_socket(&context)?;
            crate::event::dispatch_with(self.event, self.options).await
        })
    }
}

fn validate_socket(socket: &str) -> Result<()> {
    let valid = socket.len() <= 200
        && socket.split_once('.').is_some_and(|(left, right)| {
            !left.is_empty()
                && !right.is_empty()
                && left.bytes().all(|byte| byte.is_ascii_digit())
                && right.bytes().all(|byte| byte.is_ascii_digit())
        });
    if !valid {
        return Err(Error::msg(
            400,
            "A broadcast socket ID must have the form `digits.digits`.",
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub(crate) struct Options {
    connection: Option<String>,
    exclude: Exclude,
    queue_connection: Option<String>,
    queue: Option<String>,
}

/// The connection a broadcast leaves out.
#[derive(Debug, Default)]
enum Exclude {
    #[default]
    None,
    /// The current request's `X-Socket-ID` connection, resolved when the broadcast is awaited.
    Others,
    Socket(String),
}

impl Options {
    fn resolve_socket(&mut self, context: &Context) -> Result<()> {
        if let Exclude::Others = self.exclude {
            self.exclude = context
                .broadcast_socket()
                .map_or(Exclude::None, |socket| Exclude::Socket(socket.to_owned()));
        }
        match &self.exclude {
            Exclude::Socket(socket) => validate_socket(socket),
            Exclude::None | Exclude::Others => Ok(()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Message {
    pub(crate) name: String,
    pub(crate) channels: Vec<String>,
    pub(crate) data: String,
    pub(crate) socket: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Delivery {
    connection: String,
    message: Message,
}

impl Job for Delivery {
    const NAME: &'static str = "laravel.broadcast.deliver.v1";

    fn options() -> JobOptions {
        JobOptions::new()
            .tries(3)
            .backoff([Duration::from_secs(1), Duration::from_secs(5)])
    }

    async fn handle(self, _: &Attempt) -> Result<()> {
        publish(&self.connection, &self.message).await
    }
}

inventory::submit! { crate::queue::__Registration::new::<Delivery>() }

async fn publish(connection: &str, message: &Message) -> Result<()> {
    let config = crate::config();
    match config.broadcast.connections.get(connection) {
        Some(ConnectionConfig::Reverb(settings)) => {
            crate::config::broadcast::validate(settings).map_err(|error| Error::msg(500, error))?;
            reverb::publish(settings, message).await
        }
        Some(ConnectionConfig::Log) => {
            tracing::info!(
                event = %message.name,
                channels = %message.channels.join(", "),
                payload = %message.data,
                socket_id = message.socket.as_deref(),
                "Broadcasting event"
            );
            Ok(())
        }
        Some(ConnectionConfig::Discard) => Ok(()),
        None => Err(Error::msg(
            500,
            format!("broadcast connection `{connection}` isn't configured"),
        )),
    }
}

pub(crate) fn validate(config: &crate::config::Config) -> std::result::Result<(), String> {
    let connection = &config.broadcast.default;
    match config.broadcast.connections.get(connection) {
        Some(ConnectionConfig::Reverb(settings)) => crate::config::broadcast::validate(settings)?,
        Some(ConnectionConfig::Log | ConnectionConfig::Discard) => {}
        None => return Err(format!("broadcast connection `{connection}` isn't configured")),
    }
    if let Some(connection) = &config.broadcast.queue_connection
        && !config.queue.connections.contains_key(connection)
    {
        return Err(format!("broadcast queue connection `{connection}` isn't configured"));
    }
    Ok(())
}

#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    type_id: fn() -> TypeId,
    prepare: fn(&(dyn Any + Send + Sync)) -> Result<Option<Message>>,
    now: bool,
}

impl __Registration {
    #[doc(hidden)]
    pub const fn new<E: Broadcast>(now: bool) -> Self {
        Self {
            type_id: TypeId::of::<E>,
            prepare: prepare::<E>,
            now,
        }
    }
}

inventory::collect!(__Registration);

fn prepare<E: Broadcast>(event: &(dyn Any + Send + Sync)) -> Result<Option<Message>> {
    let event = event
        .downcast_ref::<E>()
        .expect("broadcast descriptor matches its event type");
    if !event.broadcast_when() {
        return Ok(None);
    }
    let channels = event.broadcast_on()?;
    if channels.is_empty() {
        return Ok(None);
    }
    let name = event.broadcast_as();
    validate_name(name)?;
    Ok(Some(Message {
        name: name.to_owned(),
        channels: channels.into_iter().map(|channel| channel.0).collect(),
        data: encode_payload(event.broadcast_with()?)?,
        socket: None,
    }))
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 200 || name.starts_with("pusher:") || name.chars().any(char::is_control) {
        return Err(Error::msg(
            500,
            format!(
                "the broadcast event name `{}` must contain 1–200 bytes, no control characters, and can't start with `pusher:`",
                name.escape_debug()
            ),
        ));
    }
    Ok(())
}

fn encode_payload(payload: impl Serialize) -> Result<String> {
    let payload = serde_json::to_value(payload)?;
    if !payload.is_object() {
        return Err(Error::msg(
            500,
            format!("a broadcast payload must be a JSON object, not `{payload}`"),
        ));
    }
    Ok(serde_json::to_string(&payload)?)
}

fn registration<E: 'static>() -> Option<&'static __Registration> {
    static REGISTRY: LazyLock<HashMap<TypeId, &'static __Registration>> = LazyLock::new(|| {
        inventory::iter::<__Registration>
            .into_iter()
            .map(|entry| ((entry.type_id)(), entry))
            .collect()
    });
    REGISTRY.get(&TypeId::of::<E>()).copied()
}

#[cfg(feature = "database")]
pub(crate) fn queued<E: 'static>() -> bool {
    registration::<E>().is_some_and(|registration| !registration.now)
}

pub(crate) async fn dispatch<E: 'static>(event: &(dyn Any + Send + Sync), options: Options) -> Result<()> {
    let Some(registration) = registration::<E>() else {
        return Ok(());
    };
    let Some(message) = (registration.prepare)(event)? else {
        return Ok(());
    };
    deliver(message, options, registration.now, Some(TypeId::of::<E>())).await
}

async fn deliver(mut message: Message, options: Options, now: bool, event_type: Option<TypeId>) -> Result<()> {
    message.socket = match options.exclude {
        Exclude::Socket(socket) => Some(socket),
        Exclude::None | Exclude::Others => None,
    };
    let context = Context::expect("broadcast dispatch");
    let config = &context.config().broadcast;
    let connection = options.connection.unwrap_or_else(|| config.default.clone());
    if let Some(recording) = context.broadcast_fakes().active() {
        let record = Broadcasted {
            name: message.name,
            channels: message.channels,
            payload: serde_json::from_str(&message.data)?,
            socket: message.socket,
            connection,
            queued: !now,
        };
        let record = move || async move {
            recording.record(event_type, record);
            Ok(())
        };
        if now {
            return record().await;
        }
        #[cfg(feature = "database")]
        return crate::db::after_commit(record).await;
        #[cfg(not(feature = "database"))]
        return record().await;
    }
    if now {
        return publish(&connection, &message).await;
    }
    match config.connections.get(&connection) {
        Some(ConnectionConfig::Reverb(settings)) => {
            crate::config::broadcast::validate(settings).map_err(|error| Error::msg(500, error))?;
        }
        Some(ConnectionConfig::Log | ConnectionConfig::Discard) => {}
        None => {
            return Err(Error::msg(
                500,
                format!("broadcast connection `{connection}` isn't configured"),
            ));
        }
    }
    let mut dispatch = crate::queue::dispatch(Delivery { connection, message });
    if let Some(connection) = options.queue_connection.or_else(|| config.queue_connection.clone()) {
        dispatch = dispatch.on_connection(connection);
    }
    if let Some(queue) = options.queue.or_else(|| config.queue.clone()) {
        dispatch = dispatch.on_queue(queue);
    }
    dispatch.await.map(drop)
}

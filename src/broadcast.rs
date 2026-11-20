//! Send your application's events to the browser over WebSockets, so a page updates when an order
//! ships or a teammate joins a room.
//!
//! An event with `#[event(broadcast(..))]` publishes its `pub` fields to the channels it names,
//! through a [Reverb](https://reverb.laravel.com) server, each time you dispatch it. Use
//! `#[event(broadcast)]` and implement [`Broadcast`] when the channels or the payload need code.
//! [`event`] dispatches with options such as [`to_others`](PendingBroadcast::to_others), and
//! [`private`] and its siblings publish a message that isn't an event. [`Channels`] authorizes
//! subscriptions to private and presence channels, and [`fake`] records broadcasts in tests.
//!
//! ```no_run
//! use laravel::event::Event;
//!
//! #[derive(Event)]
//! #[event(broadcast(private = "orders.{order_id}"))]
//! pub struct OrderShipped {
//!     pub order_id: i64,
//!     pub tracking_number: String,
//! }
//!
//! # async fn example() -> laravel::Result<()> {
//! OrderShipped { order_id: 42, tracking_number: "TRACK-123".into() }.dispatch().await?;
//! # Ok(()) }
//! ```
//!
//! The [broadcasting guide](https://github.com/laravel/rust-framework/blob/1.x/docs/broadcasting.md)
//! covers configuration, authorization, and receiving broadcasts with Echo.
//!
//! # Delivery
//!
//! Dispatch publishes through a queued delivery job, unless the attribute says `immediately`.
//! Preparing the broadcast and queueing it run before the event's listeners, and an error in either
//! stops the dispatch. Inside a database transaction, they wait for the commit, after the
//! event's `at_dispatch` listeners. A later listener failure doesn't undo a delivery job the
//! queue already accepted. The dispatcher evaluates the event's condition, channels, name, and
//! payload once, and stores them in the delivery job, so every attempt publishes the same values.
//! Credentials come from the worker's configuration. Delivery jobs allow three attempts, with
//! one-second and five-second backoffs, and store the payload in queue storage. When Reverb
//! refuses a broadcast with a `4xx` status other than `408`, `409`, or `429`, such as a `401` for
//! a wrong secret, the job fails without another attempt. The `sync` queue
//! connection publishes in the dispatching process. The `log` and `discard` connections follow
//! the same queue and transaction rules, and issue no subscription grants.
//!
//! With `dispatch_background`, Laravel reports broadcast errors rather than returning them,
//! and a background event isn't durable until its delivery job reaches the queue. A process
//! failure between a database commit and queue submission can lose a broadcast. If a request
//! times out after Reverb accepts it, a retry can deliver the event twice. Publishing to more than
//! 100 channels uses several requests, so a failed later request leaves earlier channels
//! delivered. Concurrent workers can deliver events out of order, so include a revision in the
//! payload when subscribers need to reject stale updates.
//!
//! Channel names allow ASCII letters, digits, and `_ - = @ , . ;`, and the full name, prefix
//! included, may be up to 200 bytes. Event names may be up to 200 bytes and can't start with the
//! reserved `pusher:` prefix. A placeholder in `#[event(broadcast(..))]` names a field, formats it
//! with `Display`, and may name a private field. Broadcast events are structs with named fields,
//! or unit structs, without generic parameters.

mod anonymous;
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

use crate::Result;
use crate::config::broadcasting::ConnectionConfig;
use crate::context::Context;
use crate::queue::{Attempt, Job, JobOptions, Placement, delivery};

pub use anonymous::{PendingChannel, PendingSend, presence, private, public};
pub(crate) use fake::Fakes;
pub use fake::{BroadcastFake, Broadcasted, fake};
#[doc(inline)]
pub use laravel_http::broadcast::*;
/// Dispatch a broadcast event with options, such as leaving out the browser that sent the request.
///
/// Await the returned [`PendingBroadcast`] to dispatch the event as
/// [`event::dispatch`](crate::event::dispatch) does, listeners included. Dropping it dispatches
/// nothing.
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
/// Awaiting it panics outside an application context.
#[track_caller]
pub fn event<E: Broadcast>(event: E) -> PendingBroadcast<E> {
    PendingBroadcast {
        event,
        exclude: Exclude::None,
        options: Options::default(),
        caller: Location::caller(),
    }
}

/// A broadcast event's dispatch, which [`event`] returns. Set its options, then await it.
///
/// Awaiting it fails when a socket to leave out is malformed, and otherwise as the event's
/// dispatch does.
#[must_use = "a broadcast event is dispatched only when awaited"]
pub struct PendingBroadcast<E> {
    event: E,
    exclude: Exclude,
    options: Options,
    caller: &'static Location<'static>,
}

impl<E> fmt::Debug for PendingBroadcast<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingBroadcast")
            .field("event", &std::any::type_name::<E>())
            .field("exclude", &self.exclude)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<E: Broadcast> PendingBroadcast<E> {
    /// Leave out the browser tab that sent the current request, named by its `X-Socket-ID`
    /// header. The user's other tabs still receive the broadcast. Without the header, nobody is
    /// left out. A malformed header fails the dispatch with a `400`.
    pub fn to_others(mut self) -> Self {
        self.exclude = Exclude::Others;
        self
    }

    /// Leave out one socket, such as `123.456`, which works outside a request too. An ID without
    /// the form `digits.digits` fails the dispatch.
    pub fn except_socket(mut self, socket: impl Into<String>) -> Self {
        self.exclude = Exclude::Socket(socket.into());
        self
    }

    /// Publish through this broadcast connection instead of the default. To choose the queue
    /// connection, use [`on_connection`](Self::on_connection).
    pub fn via(mut self, connection: impl Into<String>) -> Self {
        self.options.connection = Some(connection.into());
        self
    }

    /// Queue the delivery job on this queue connection. Defaults to
    /// `config.broadcasting.queue_connection`, or else the default queue connection.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.options.placement.connection = Some(connection.into());
        self
    }

    /// Queue the delivery job on this queue. Defaults to `config.broadcasting.queue`, or else the
    /// connection's default queue.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.options.placement.queue = Some(queue.into());
        self
    }
}

impl<E: Broadcast> IntoFuture for PendingBroadcast<E> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::broadcast::event()", self.caller);
            self.options.socket = self.exclude.resolve(&context)?;
            crate::event::dispatch_with(self.event, self.options).await
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Options {
    connection: Option<String>,
    socket: Option<String>,
    placement: Placement,
}

/// The connection a broadcast leaves out.
#[derive(Debug)]
enum Exclude {
    None,
    /// The current request's `X-Socket-ID` connection.
    Others,
    Socket(String),
}

impl Exclude {
    /// The checked socket ID to leave out, reading the request's header for [`Exclude::Others`].
    fn resolve(self, context: &Context) -> Result<Option<String>> {
        let socket = match self {
            Self::None => None,
            Self::Others => context.broadcast_socket().map(str::to_owned),
            Self::Socket(socket) => Some(socket),
        };
        if let Some(socket) = &socket {
            validate_socket(socket)?;
        }

        Ok(socket)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Message {
    pub(crate) name: String,
    pub(crate) channels: Vec<String>,
    pub(crate) data: String,
    pub(crate) socket: Option<String>,
}

impl Message {
    /// A message with a checked event name and an object payload, before a socket is excluded.
    fn new(name: String, channels: Vec<String>, payload: impl Serialize) -> Result<Self> {
        if name.is_empty() || name.len() > 200 || name.starts_with("pusher:") || name.chars().any(char::is_control) {
            return Err(crate::error::fail(format!(
                "the broadcast event name `{}` must contain 1 to 200 bytes, no control characters, and can't start with `pusher:`",
                name.escape_debug()
            )));
        }
        let payload = serde_json::to_value(payload)?;
        if !payload.is_object() {
            return Err(crate::error::fail(format!(
                "a broadcast payload must be a JSON object, not `{payload}`"
            )));
        }

        Ok(Self {
            name,
            channels,
            data: serde_json::to_string(&payload)?,
            socket: None,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Delivery {
    connection: String,
    message: Message,
}

crate::queue::__queueable::serde_queueable!(Delivery);

impl Job for Delivery {
    const NAME: &'static str = "laravel.broadcast.deliver.v1";

    fn options() -> JobOptions {
        JobOptions::new()
            .tries(3)
            .backoff([Duration::from_secs(1), Duration::from_secs(5)])
    }

    async fn handle(self, attempt: &Attempt) -> Result<()> {
        let config = crate::config();
        let connection = config
            .broadcasting
            .connection(&self.connection)
            .map_err(|error| crate::error::fail(error))?;

        delivery::settle(attempt, publish(connection, &self.message).await)
    }
}

inventory::submit! { crate::queue::__Registration::new::<Delivery>() }

async fn publish(connection: &ConnectionConfig, message: &Message) -> Result<()> {
    match connection {
        ConnectionConfig::Reverb(settings) => reverb::publish(settings, message).await,
        ConnectionConfig::Log => {
            tracing::info!(
                event = %message.name,
                channels = %message.channels.join(", "),
                payload = %message.data,
                socket_id = message.socket.as_deref(),
                "Broadcasting event"
            );
            Ok(())
        }
        ConnectionConfig::Discard => Ok(()),
        _ => unreachable!("every broadcast connection the configuration defines is handled above"),
    }
}

pub(crate) fn validate(config: &crate::config::Config) -> std::result::Result<(), String> {
    config.broadcasting.connection(&config.broadcasting.default)?;
    if let Some(connection) = &config.broadcasting.queue_connection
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
    let channels = channels.into_iter().map(Channel::into_wire_name).collect();

    let payload = event.broadcast_with()?;
    #[cfg(feature = "inertia")]
    let payload = match event.broadcast_props()? {
        Value::Object(props) if props.is_empty() => payload,
        props => ::inertia::broadcast_props(payload, props)?,
    };

    Message::new(event.broadcast_as().to_owned(), channels, payload).map(Some)
}

fn registration(id: TypeId) -> Option<&'static __Registration> {
    static REGISTRY: LazyLock<HashMap<TypeId, &'static __Registration>> = LazyLock::new(|| {
        inventory::iter::<__Registration>
            .into_iter()
            .map(|entry| ((entry.type_id)(), entry))
            .collect()
    });
    REGISTRY.get(&id).copied()
}

pub(crate) async fn dispatch(
    id: TypeId,
    name: &'static str,
    event: &(dyn Any + Send + Sync),
    options: Options,
) -> Result<()> {
    let Some(registration) = registration(id) else {
        return Ok(());
    };
    let Some(message) = (registration.prepare)(event)? else {
        return Ok(());
    };
    let event = (id, name);
    deliver(message, options, registration.now, Some(event)).await
}

// Erased so broadcasting's HTTP and Redis client types stay out of every dispatching future's type...
fn deliver(
    mut message: Message,
    options: Options,
    now: bool,
    event: Option<(TypeId, &'static str)>,
) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        message.socket = options.socket;
        let context = Context::expect("broadcast dispatch");
        let config = &context.config().broadcasting;
        let name = options.connection.unwrap_or_else(|| config.default.clone());
        let connection = config.connection(&name).map_err(|error| crate::error::fail(error))?;
        let queue = (!now)
            .then(|| {
                let placement = &options.placement;
                placement.resolve(
                    context.services(),
                    config.queue_connection.as_deref(),
                    config.queue.as_deref(),
                )
            })
            .transpose()?;
        if let Some(recording) = context.part::<crate::broadcast::Fakes>().active() {
            let record = Broadcasted {
                name: message.name,
                channels: message.channels,
                payload: serde_json::from_str(&message.data)?,
                socket: message.socket,
                connection: name,
                queued: !now,
            };
            let record = move || async move {
                recording.record(event.map(|(event_type, _)| event_type), record);
                Ok(())
            };
            if now {
                return record().await;
            }
            return delivery::record(record).await;
        }
        let Some((queue_connection, queue)) = queue else {
            return publish(connection, &message).await;
        };
        // An anonymous broadcast has no event type, so its job shows the broadcast's name...
        let display_name = event.map_or_else(|| message.name.clone(), |(_, event_name)| event_name.to_owned());
        let job = Delivery {
            connection: name,
            message,
        };
        delivery::dispatch(job, Some(&display_name), queue_connection, queue, None).await
    })
}

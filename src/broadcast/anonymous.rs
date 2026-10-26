use std::fmt;
use std::future::IntoFuture;
use std::marker::PhantomData;
use std::panic::Location;

use futures_util::future::BoxFuture;
use serde::Serialize;

use super::{Channel, Exclude, Message, Options, deliver, encode_payload, validate_name};
use crate::Result;
use crate::context::Context;

/// Prepare a one-off broadcast to a public channel.
/// Invalid channel names fail when [`PendingChannel::send`] or [`PendingChannel::send_now`] is awaited.
#[track_caller]
pub fn public(name: impl Into<String>) -> PendingChannel {
    PendingChannel::new(Channel::public(name))
}

/// Prepare a one-off broadcast to a private channel, without the `private-` prefix.
/// Invalid channel names fail when [`PendingChannel::send`] or [`PendingChannel::send_now`] is awaited.
///
/// ```no_run
/// use laravel::broadcast;
/// use serde_json::json;
///
/// # async fn example() -> laravel::Result<()> {
/// broadcast::private("exports.42")
///     .send("export.progress", json!({"percent": 75}))
///     .to_others()
///     .await?;
/// # Ok(()) }
/// ```
#[track_caller]
pub fn private(name: impl Into<String>) -> PendingChannel {
    PendingChannel::new(Channel::private(name))
}

/// Prepare a one-off broadcast to a presence channel, without the `presence-` prefix.
/// Invalid channel names fail when [`PendingChannel::send`] or [`PendingChannel::send_now`] is awaited.
#[track_caller]
pub fn presence(name: impl Into<String>) -> PendingChannel {
    PendingChannel::new(Channel::presence(name))
}

/// A channel for a one-off message. Call [`send`](Self::send) or [`send_now`](Self::send_now),
/// then set delivery options on the returned [`PendingSend`].
#[derive(Debug)]
#[must_use = "a channel broadcast is sent only when send or send_now is awaited"]
pub struct PendingChannel {
    channel: Result<Channel>,
    caller: &'static Location<'static>,
}

impl PendingChannel {
    #[track_caller]
    fn new(channel: Result<Channel>) -> Self {
        Self {
            channel,
            caller: Location::caller(),
        }
    }

    /// Queue a message with an exact event name and an object-shaped serializable payload.
    /// The payload is serialized when polled, before transaction commit deferral.
    ///
    /// # Errors
    ///
    /// Returns invalid channel, event name, socket, payload, configuration, or delivery errors.
    ///
    /// # Panics
    ///
    /// Panics when polled outside an application context.
    pub fn send<'a, P: Serialize + Send + 'a>(self, name: impl Into<String>, payload: P) -> PendingSend<'a, P> {
        PendingSend {
            channel: self.channel,
            caller: self.caller,
            name: name.into(),
            payload,
            now: false,
            options: Options::default(),
            lifetime: PhantomData,
        }
    }

    /// Publish immediately, without queueing or waiting for a transaction to commit.
    ///
    /// # Errors
    ///
    /// Returns invalid channel, event name, socket, payload, configuration, or delivery errors.
    ///
    /// # Panics
    ///
    /// Panics when polled outside an application context.
    pub fn send_now<'a, P: Serialize + Send + 'a>(self, name: impl Into<String>, payload: P) -> PendingSend<'a, P> {
        PendingSend {
            now: true,
            ..self.send(name, payload)
        }
    }
}

/// An awaitable one-off message with optional delivery options.
/// Local event listeners and event fakes do not see it.
/// Dropping the builder or its unpolled future does nothing.
#[must_use = "a broadcast is sent only when awaited"]
pub struct PendingSend<'a, P> {
    channel: Result<Channel>,
    caller: &'static Location<'static>,
    name: String,
    payload: P,
    now: bool,
    options: Options,
    lifetime: PhantomData<&'a ()>,
}

impl<P> fmt::Debug for PendingSend<'_, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingSend")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("now", &self.now)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<P> PendingSend<'_, P> {
    /// Exclude the request's `X-Socket-ID` connection when awaited.
    /// Without a header, nobody is excluded. A malformed header fails the send.
    /// Overrides a previous call to `except_socket`.
    pub fn to_others(mut self) -> Self {
        self.options.exclude = Exclude::Others;
        self
    }

    /// Exclude one explicit socket, including outside HTTP requests.
    /// Overrides a previous call to `to_others`. An ID without the form
    /// `digits.digits` fails the send when awaited.
    pub fn except_socket(mut self, socket: impl Into<String>) -> Self {
        self.options.exclude = Exclude::Socket(socket.into());
        self
    }

    /// Select a broadcast connection, not a queue connection.
    pub fn via(mut self, connection: impl Into<String>) -> Self {
        self.options.connection = Some(connection.into());
        self
    }

    /// Select the queue connection for queued delivery. Has no effect on `send_now`.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.options.queue_connection = Some(connection.into());
        self
    }

    /// Select the queue for queued delivery. Has no effect on `send_now`.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.options.queue = Some(queue.into());
        self
    }
}

impl<'a, P: Serialize + Send + 'a> IntoFuture for PendingSend<'a, P> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::broadcast::send()", self.caller);
            let channel = self.channel?;
            self.options.resolve_socket(&context)?;
            validate_name(&self.name)?;
            let message = Message {
                name: self.name,
                channels: vec![channel.0],
                data: encode_payload(self.payload)?,
                socket: None,
            };
            deliver(message, self.options, self.now, None).await
        })
    }
}

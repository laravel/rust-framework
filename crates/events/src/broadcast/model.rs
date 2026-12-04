//! Broadcasting a model's writes, as `#[model(broadcasts)]` declares.

use std::any::{Any, TypeId};
use std::fmt;

use serde::Serialize;
use serde_json::{Value, json};

use super::{__Registration, Channel, Message};
use crate::Result;
use crate::model::{Created, Deleted, Model, Updated};

/// A write that a model broadcasts, which [`BroadcastsEvents`] receives to choose the channels,
/// name, and payload of its broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModelEvent {
    /// A `create!` inserted the model.
    Created,
    /// An update changed the model.
    Updated,
    /// `delete` or `destroy` deleted the model.
    Deleted,
}

impl ModelEvent {
    /// The event's name, as a broadcast's default name ends with it: `Created`, `Updated`, or
    /// `Deleted`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Updated => "Updated",
            Self::Deleted => "Deleted",
        }
    }
}

impl fmt::Display for ModelEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The channels, name, and payload that a model broadcasts each write with, so the pages that
/// show it update when it changes.
///
/// Mark the model `#[model(broadcasts)]` and implement this trait for it. Each method has a
/// default, so an empty implementation broadcasts `PostCreated`, `PostUpdated`, and `PostDeleted`
/// with the model as `model` on the private channel `App.Models.Post.{id}`, which Echo's
/// `useEchoModel` hook listens on:
///
/// ```no_run
/// use laravel::model::{BroadcastsEvents, model};
///
/// #[model(broadcasts)]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
/// }
///
/// impl BroadcastsEvents for Post {}
/// ```
///
/// The broadcasts follow the model's events: they wait for the transaction around the write to
/// commit, and a write made [`quietly`](crate::model::without_events) broadcasts nothing.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is marked `#[model(broadcasts)]` but doesn't implement `BroadcastsEvents`",
    note = "add `impl laravel::model::BroadcastsEvents for {Self} {{}}`, overriding the methods to change \
            the channels, name, or payload"
)]
pub trait BroadcastsEvents: Model + Serialize {
    /// The channels that `event` publishes to. An empty list skips the broadcast. Defaults to
    /// the private channel of [`broadcast_channel`](Self::broadcast_channel).
    ///
    /// # Errors
    ///
    /// Return an error, such as an invalid [`Channel`] name, to fail the write's dispatch.
    fn broadcast_on(&self, event: ModelEvent) -> Result<Vec<Channel>> {
        let _ = event;
        Ok(vec![Channel::private(self.broadcast_channel())?])
    }

    /// The name that subscribers listen for, such as `PostUpdated`: the struct's name followed by
    /// the event's.
    fn broadcast_as(&self, event: ModelEvent) -> String {
        format!("{}{event}", Self::META.name)
    }

    /// The payload, a JSON object. Defaults to the model's serialized fields as `model`, beside
    /// the `connection`, `queue`, and `afterCommit` fields that Laravel's model broadcasts carry.
    ///
    /// # Errors
    ///
    /// Return an error, such as a serialization failure, to fail the write's dispatch. A value
    /// that isn't an object also fails it.
    fn broadcast_with(&self, event: ModelEvent) -> Result<Value> {
        let _ = event;
        Ok(json!({
            "model": serde_json::to_value(self)?,
            "connection": null,
            "queue": null,
            "afterCommit": true,
        }))
    }

    /// The name of the model's own channel, such as `App.Models.Post.1`: `App.Models`, the
    /// struct's name, and the model's key.
    fn broadcast_channel(&self) -> String {
        format!("App.Models.{}.{}", Self::META.name, Self::META.key.get(self))
    }
}

/// A model event that a model with [`BroadcastsEvents`] broadcasts.
#[doc(hidden)]
pub trait __ModelEvent<M>: Send + Sync + 'static {
    const EVENT: ModelEvent;

    fn model(&self) -> &M;
}

impl<M: Model> __ModelEvent<M> for Created<M> {
    const EVENT: ModelEvent = ModelEvent::Created;

    fn model(&self) -> &M {
        &self.model
    }
}

impl<M: Model> __ModelEvent<M> for Updated<M> {
    const EVENT: ModelEvent = ModelEvent::Updated;

    fn model(&self) -> &M {
        &self.model
    }
}

impl<M: Model> __ModelEvent<M> for Deleted<M> {
    const EVENT: ModelEvent = ModelEvent::Deleted;

    fn model(&self) -> &M {
        &self.model
    }
}

impl __Registration {
    /// Broadcasts the model event `E` of `M`, as `#[model(broadcasts)]` registers it.
    #[doc(hidden)]
    pub const fn model<M: BroadcastsEvents, E: __ModelEvent<M>>() -> Self {
        Self {
            type_id: TypeId::of::<E>,
            prepare: prepare::<M, E>,
            now: false,
        }
    }
}

fn prepare<M: BroadcastsEvents, E: __ModelEvent<M>>(event: &(dyn Any + Send + Sync)) -> Result<Option<Message>> {
    let model = event
        .downcast_ref::<E>()
        .expect("broadcast descriptor matches its event type")
        .model();
    let channels = model.broadcast_on(E::EVENT)?;
    if channels.is_empty() {
        return Ok(None);
    }
    let channels = channels.into_iter().map(Channel::into_wire_name).collect();
    let payload = model.broadcast_with(E::EVENT)?;

    Message::new(model.broadcast_as(E::EVENT), channels, payload).map(Some)
}

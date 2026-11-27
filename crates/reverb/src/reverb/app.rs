//! One application's open connections and channels.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value};
use tokio::sync::{Notify, mpsc};

use super::channel::{Channel, Info, Kind, SocketId, Subscriber, user_key, vacant_info};
use super::frame::{self, Frame, PusherError};
use super::message::{ClientEvent, Subscription};
use super::{Activity, Log};
use crate::config::reverb::{App as Settings, ClientEvents};
use crate::crypt::hmac;

/// The longest channel name a connection may subscribe to.
const MAX_CHANNEL_NAME: usize = 164;

/// An application's connections and channels. Every change happens under one lock that is held
/// only to update the maps and queue messages, so each change is atomic, and the subscribers of
/// a channel receive its messages in the order the server handled them.
pub(super) struct App {
    pub(super) settings: Settings,
    registry: Mutex<Registry>,
    pub(super) log: Log,
}

#[derive(Default)]
struct Registry {
    connections: HashMap<SocketId, Peer>,
    channels: HashMap<String, Channel>,
}

/// The server's handle on an open connection.
struct Peer {
    outbox: mpsc::Sender<Frame>,
    closer: Arc<Notify>,
    channels: HashSet<String>,
}

impl Peer {
    /// Queues `frame` for the connection. A connection whose queue is full isn't reading its
    /// messages, so the server closes it rather than buffer without limit...
    fn send(&self, frame: Frame) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.outbox.try_send(frame) {
            self.closer.notify_one();
        }
    }
}

/// Sends `frame` to the subscribers of `channel` other than `except`, and returns how many it
/// reached.
fn broadcast(connections: &HashMap<SocketId, Peer>, channel: &Channel, frame: &Frame, except: Option<&str>) -> usize {
    let mut recipients = 0;
    for socket in channel.subscribers.keys() {
        if except == Some(socket.as_str()) {
            continue;
        }
        if let Some(peer) = connections.get(socket) {
            peer.send(frame.clone());
            recipients += 1;
        }
    }

    recipients
}

impl App {
    pub(super) fn new(settings: Settings, log: Log) -> Self {
        Self {
            settings,
            registry: Mutex::default(),
            log,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a new connection and queues its `pusher:connection_established` message.
    pub(super) fn open(&self, outbox: mpsc::Sender<Frame>, closer: Arc<Notify>) -> Result<SocketId, PusherError> {
        let activity_timeout = self.settings.activity_timeout.as_secs();
        let mut registry = self.lock();
        if self
            .settings
            .max_connections
            .is_some_and(|max| registry.connections.len() >= max)
        {
            return Err(PusherError::OverConnectionQuota);
        }

        let socket = std::iter::repeat_with(SocketId::random)
            .find(|socket| !registry.connections.contains_key(socket))
            .expect("random socket IDs are unbounded");
        let peer = Peer {
            outbox,
            closer,
            channels: HashSet::new(),
        };
        peer.send(frame::connection_established(&socket.to_string(), activity_timeout));
        registry.connections.insert(socket.clone(), peer);
        drop(registry);

        self.log.record(|| Activity::Opened { socket: socket.clone() });

        Ok(socket)
    }

    /// Queues `frame` for one connection.
    pub(super) fn send(&self, socket: &SocketId, frame: Frame) {
        if let Some(peer) = self.lock().connections.get(socket) {
            peer.send(frame);
        }
    }

    /// Unsubscribes a closed connection from its channels and forgets it.
    pub(super) fn close(&self, socket: &SocketId) {
        let mut registry = self.lock();
        let Some(peer) = registry.connections.remove(socket) else {
            return;
        };
        for channel in &peer.channels {
            registry.leave(socket, channel);
        }
        drop(registry);

        self.log.record(|| Activity::Closed { socket: socket.clone() });
    }

    pub(super) fn subscribe(&self, socket: &SocketId, subscription: Subscription) -> Result<(), PusherError> {
        let Subscription {
            channel: name,
            auth,
            channel_data,
        } = subscription;
        if name.chars().count() > MAX_CHANNEL_NAME {
            self.send(
                socket,
                frame::subscription_error(&name, "InvalidChannelName", "Channel name is too long"),
            );
            return Ok(());
        }
        if Channel::kind_of(&name) != Kind::Public {
            self.authorize(socket, &name, auth.as_deref(), channel_data.as_deref())?;
        }
        let data = match channel_data.as_deref().map(serde_json::from_str) {
            Some(Ok(Value::Object(data))) => data,
            Some(_) => return Err(PusherError::InvalidMessage),
            None => Map::new(),
        };

        let mut registry = self.lock();
        let Registry { connections, channels } = &mut *registry;
        let Some(peer) = connections.get_mut(socket) else {
            return Ok(());
        };
        if !peer.channels.contains(&name) && peer.channels.len() >= self.settings.max_channels_per_connection {
            peer.send(frame::subscription_error(
                &name,
                "LimitReached",
                "Connection is over channel quota",
            ));
            return Ok(());
        }

        peer.channels.insert(name.clone());
        let channel = channels.entry(name.clone()).or_insert_with(|| Channel::new(&name));
        let subscriber = Subscriber { data };
        let joins =
            channel.kind == Kind::Presence && !subscriber.user_id().is_some_and(|id| channel.has_user(&user_key(id)));
        let member = joins.then(|| frame::member_added(&name, &subscriber.data));
        channel.subscribers.insert(socket.clone(), subscriber);

        let peer = &connections[socket];
        peer.send(frame::subscription_succeeded(&name, &channel.subscription_data()));
        if let Some(replay) = channel.replay(&name) {
            peer.send(replay);
        }
        if let Some(member) = member {
            broadcast(connections, channel, &member, Some(socket.as_str()));
        }
        drop(registry);

        self.log.record(|| Activity::Subscribed {
            socket: socket.clone(),
            channel: name,
        });

        Ok(())
    }

    /// Checks a private or presence subscription's signature, which the application's channel
    /// authorization endpoint made with the secret.
    fn authorize(
        &self,
        socket: &SocketId,
        channel: &str,
        auth: Option<&str>,
        channel_data: Option<&str>,
    ) -> Result<(), PusherError> {
        let signature = auth.map_or("", |auth| auth.split_once(':').map_or(auth, |(_, signature)| signature));
        let mut message = vec![socket.as_str(), ":", channel];
        if let Some(data) = channel_data {
            message.extend([":", data]);
        }

        hmac::verify(self.settings.secret.as_bytes(), message, signature)
            .then_some(())
            .ok_or(PusherError::Unauthorized)
    }

    pub(super) fn unsubscribe(&self, socket: &SocketId, channel: &str) {
        let mut registry = self.lock();
        if let Some(peer) = registry.connections.get_mut(socket) {
            peer.channels.remove(channel);
        }
        let left = registry.leave(socket, channel);
        drop(registry);

        if left {
            self.log.record(|| Activity::Unsubscribed {
                socket: socket.clone(),
                channel: channel.to_owned(),
            });
        }
    }

    /// Relays a client event, such as a whisper, to the channel's other subscribers.
    pub(super) fn whisper(&self, socket: &SocketId, event: ClientEvent) -> Result<(), PusherError> {
        let mut registry = self.lock();
        let Registry { connections, channels } = &mut *registry;
        let message = match self.settings.client_events {
            ClientEvents::None => return Err(PusherError::ClientEventsDisabled),
            ClientEvents::All => event.message,
            ClientEvents::Members => {
                let subscriber = channels
                    .get(&event.channel)
                    .and_then(|channel| channel.subscribers.get(socket))
                    .ok_or(PusherError::NotAMember)?;
                // Rebuild the event so a member can't claim another member's user ID...
                let mut message = Map::new();
                message.insert("event".into(), event.event.clone().into());
                message.insert("channel".into(), event.channel.clone().into());
                message.insert("data".into(), event.data);
                if let Some(id) = subscriber.user_id() {
                    message.insert("user_id".into(), id.clone());
                }

                message
            }
        };
        let Some(channel) = channels.get_mut(&event.channel) else {
            return Ok(());
        };

        let frame = frame::client_event(&message);
        channel.remember(&frame);
        let recipients = broadcast(connections, channel, &frame, Some(socket.as_str()));
        drop(registry);

        self.log.record(|| Activity::Whispered {
            socket: socket.clone(),
            event: event.event,
            channel: event.channel,
            recipients,
        });

        Ok(())
    }

    /// Sends an event the application published to the subscribers of each channel, except the
    /// connection with the socket ID `except`.
    pub(super) fn publish(&self, event: &str, data: &str, channels: &[String], except: Option<&str>) {
        let mut published = Vec::new();
        let mut registry = self.lock();
        let Registry {
            connections,
            channels: open,
        } = &mut *registry;
        for name in channels {
            let Some(channel) = open.get_mut(name) else {
                continue;
            };
            let frame = frame::event(event, data, name);
            // Cache channels replay the application's events, not the server's own...
            if !event.starts_with("pusher_internal:") {
                channel.remember(&frame);
            }
            published.push((name, broadcast(connections, channel, &frame, except)));
        }
        drop(registry);

        for (channel, recipients) in published {
            self.log.record(|| Activity::Published {
                event: event.to_owned(),
                channel: channel.clone(),
                recipients,
            });
        }
    }

    /// The details of each named channel.
    pub(super) fn info(&self, channels: &[String], info: &Info) -> Map<String, Value> {
        let registry = self.lock();

        channels
            .iter()
            .map(|name| {
                let details = registry
                    .channels
                    .get(name)
                    .map_or_else(|| vacant_info(info), |channel| channel.info(info));

                (name.clone(), Value::Object(details))
            })
            .collect()
    }

    /// The details of each channel with subscribers whose name starts with `prefix`.
    pub(super) fn channels(&self, prefix: &str, info: &Info) -> Map<String, Value> {
        let registry = self.lock();
        let mut names: Vec<&String> = registry
            .channels
            .keys()
            .filter(|name| name.starts_with(prefix))
            .collect();
        names.sort();

        names
            .into_iter()
            .map(|name| (name.clone(), Value::Object(registry.channels[name].info(info))))
            .collect()
    }

    /// The user IDs subscribed to a presence channel.
    pub(super) fn users(&self, channel: &str) -> Result<Vec<Value>, UsersError> {
        let registry = self.lock();
        let channel = registry.channels.get(channel).ok_or(UsersError::NotFound)?;
        if channel.kind != Kind::Presence {
            return Err(UsersError::NotPresence);
        }

        Ok(channel.user_ids())
    }

    /// How many connections are subscribed to at least one channel.
    pub(super) fn subscribed_connections(&self) -> usize {
        self.lock()
            .connections
            .values()
            .filter(|peer| !peer.channels.is_empty())
            .count()
    }

    /// Closes every connection subscribed as the presence member `user_id`.
    pub(super) fn terminate_user(&self, user_id: &str) {
        let registry = self.lock();
        let sockets: HashSet<&SocketId> = registry
            .channels
            .values()
            .flat_map(|channel| &channel.subscribers)
            .filter(|(_, subscriber)| subscriber.user_id().is_some_and(|id| user_key(id) == user_id))
            .map(|(socket, _)| socket)
            .collect();
        for socket in sockets {
            if let Some(peer) = registry.connections.get(socket) {
                peer.closer.notify_one();
            }
        }
    }
}

/// Why the users of a channel can't be listed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum UsersError {
    NotFound,
    NotPresence,
}

impl Registry {
    /// Removes `socket` from `channel`, telling the channel's other members when a presence
    /// member's last connection leaves, and removes the channel once it's empty. Returns whether
    /// the connection was subscribed.
    fn leave(&mut self, socket: &SocketId, name: &str) -> bool {
        let Self { connections, channels } = self;
        let Some(channel) = channels.get_mut(name) else {
            return false;
        };
        let Some(subscriber) = channel.subscribers.shift_remove(socket) else {
            return false;
        };

        if channel.kind == Kind::Presence
            && let Some(id) = subscriber.user_id()
            && !channel.has_user(&user_key(id))
        {
            broadcast(connections, channel, &frame::member_removed(name, id), None);
        }
        if channel.subscribers.is_empty() {
            channels.remove(name);
        }

        true
    }
}

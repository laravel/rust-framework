//! One application's open connections and channels.
//!
//! Each channel has its own lock, held only to change its subscribers and queue its messages,
//! so connections on different channels never wait for each other. Holding a channel's lock
//! while queueing its messages keeps each change atomic: a new presence member either appears in
//! a subscriber's member list or reaches it as `member_added`, never both, and the subscribers of
//! a channel receive its messages in the order the server handled them.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value};
use tokio::time::Instant;

use super::cache::{Publication, VacantCache};
use super::channel::{Channel, Info, Kind, SocketId, Subscriber, vacant_info};
use super::connection::Outbox;
use super::frame::{self, Frame, PusherError};
use super::message::{ClientEvent, Subscription};
use super::shards::Shards;
use super::{Activity, Log};
use crate::config::reverb::{App as Settings, ClientEvents};
use crate::crypt::hmac;

/// The longest channel name a connection may subscribe to.
const MAX_CHANNEL_NAME: usize = 164;

/// Keep at most this many vacant cache channels per application.
const VACANT_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(1024).unwrap();

fn valid_channel_name(name: &str) -> bool {
    name.chars().take(MAX_CHANNEL_NAME + 1).count() <= MAX_CHANNEL_NAME
}

/// A channel that connections share, behind its own lock.
type SharedChannel = Arc<Mutex<Channel>>;

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An application's connections and channels.
pub(super) struct App {
    pub(super) settings: Settings,
    /// The channels with subscribers, by name. A channel's lock is only ever taken after its
    /// shard's, or with no shard locked.
    channels: Shards<String, SharedChannel>,
    /// Only frames are kept here. Transfers to and from a channel happen under its shard lock.
    vacant: Mutex<VacantCache>,
    /// How many connections are open.
    connections: AtomicUsize,
    /// How many connections are subscribed to at least one channel.
    subscribed: AtomicUsize,
    pub(super) log: Log,
}

impl App {
    pub(super) fn new(settings: Settings, log: Log) -> Self {
        Self {
            settings,
            channels: Shards::new(),
            vacant: Mutex::new(VacantCache::new(VACANT_CACHE_CAPACITY)),
            connections: AtomicUsize::new(0),
            subscribed: AtomicUsize::new(0),
            log,
        }
    }

    /// Admits a new connection, whose messages go to `outbox`, and queues its
    /// `pusher:connection_established` message.
    pub(super) fn open(self: &Arc<Self>, outbox: Outbox) -> Result<Session, PusherError> {
        let admitted = match self.settings.max_connections {
            Some(max) => self
                .connections
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |open| {
                    (open < max).then_some(open + 1)
                })
                .is_ok(),
            None => {
                self.connections.fetch_add(1, Ordering::Relaxed);
                true
            }
        };
        if !admitted {
            return Err(PusherError::OverConnectionQuota);
        }

        let id = SocketId::unique();
        outbox.send(frame::connection_established(
            id.as_str(),
            self.settings.activity_timeout.as_secs(),
        ));
        self.log.record(|| Activity::Opened { socket: id.clone() });

        Ok(Session {
            app: Arc::clone(self),
            id,
            outbox,
            channels: HashMap::new(),
        })
    }

    /// Runs `f` on the channel named `name`, which it creates if it doesn't exist, and returns
    /// the channel.
    fn enter(&self, name: &str, f: impl FnOnce(&mut Channel)) -> SharedChannel {
        let mut shard = self.channels.lock(name);
        let channel = match shard.get(name) {
            Some(channel) => Arc::clone(channel),
            None => {
                let mut channel = Channel::new(name);
                if Channel::is_cache(name)
                    && let Some(publication) = lock(&self.vacant).take(name).filter(|event| event.frame().is_some())
                {
                    channel.remember_publication(publication);
                }
                let channel = Arc::new(Mutex::new(channel));
                shard.insert(name.to_owned(), Arc::clone(&channel));
                channel
            }
        };
        // Lock the channel before the shard lets go of it, so it can't be forgotten first...
        let mut locked = lock(&channel);
        drop(shard);
        f(&mut locked);
        drop(locked);

        channel
    }

    /// Runs `f` on the channel named `name`, if it has subscribers.
    fn with<R>(&self, name: &str, f: impl FnOnce(&mut Channel) -> R) -> Option<R> {
        let channel = Arc::clone(self.channels.lock(name).get(name)?);
        let mut channel = lock(&channel);

        (!channel.is_empty()).then(|| f(&mut channel))
    }

    /// A vacancy can race the first subscription or the last unsubscribe. Recheck it under
    /// the shard lock before consulting or changing the vacant cache.
    fn with_or_vacant<R>(&self, name: &str, present: impl Fn(&mut Channel) -> R, vacant: impl FnOnce() -> R) -> R {
        if let Some(result) = self.with(name, &present) {
            return result;
        }
        let shard = self.channels.lock(name);
        let Some(channel) = shard.get(name).cloned() else {
            return vacant();
        };
        let mut locked = lock(&channel);
        drop(shard);
        present(&mut locked)
    }

    /// Removes `socket` from `channel`, telling the channel's other members when a presence
    /// member's last connection leaves, and moves an empty channel's publication to the vacant cache.
    fn leave(&self, socket: &SocketId, name: &str, channel: &SharedChannel) {
        let mut locked = lock(channel);
        if let Some(Some(user_id)) = locked.unsubscribe(socket) {
            locked.broadcast(&frame::member_removed(name, &user_id), None);
        }
        if !locked.is_empty() {
            return;
        }
        locked.clear_client_event();
        drop(locked);

        // Lock the shard first, as everything else does, then check the channel is still empty
        // and wasn't already forgotten and replaced...
        let mut shard = self.channels.lock(name);
        if shard.get(name).is_some_and(|current| Arc::ptr_eq(current, channel)) {
            let mut locked = lock(channel);
            if locked.is_empty() {
                if let Some(publication) = locked.take_publication() {
                    lock(&self.vacant).insert(name, publication);
                }
                shard.remove(name);
            }
        }
    }

    pub(super) fn prune_cache(&self) {
        let now = Instant::now();
        lock(&self.vacant).prune(now);
        let mut occupied = Vec::new();
        self.channels.for_each(|name, channel| {
            if Channel::is_cache(name) {
                occupied.push(Arc::clone(channel));
            }
        });
        for channel in occupied {
            lock(&channel).expire_publication(now);
        }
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

    /// Sends an event the application published to the subscribers of each channel, except the
    /// connection with the socket ID `except`.
    pub(super) fn publish(&self, event: &str, data: &str, channels: &[String], except: Option<&str>) {
        // Cache channels replay the application's events, not the server's own...
        let remembered = !event.starts_with("pusher_internal:");
        for name in channels {
            let frame = frame::event(event, data, name);
            let recipients = if remembered && Channel::is_cache(name) && valid_channel_name(name) {
                self.with_or_vacant(
                    name,
                    |channel| {
                        channel.remember_publication(Publication::new(&frame));
                        channel.broadcast(&frame, except)
                    },
                    || {
                        lock(&self.vacant).insert(name, Publication::new(&frame));
                        0
                    },
                )
            } else if let Some(recipients) = self.with(name, |channel| channel.broadcast(&frame, except)) {
                recipients
            } else {
                continue;
            };

            self.log.record(|| Activity::Published {
                event: event.to_owned(),
                channel: name.clone(),
                recipients,
            });
        }
    }

    /// The details of each named channel.
    pub(super) fn info(&self, channels: &[String], info: &Info) -> Map<String, Value> {
        channels
            .iter()
            .map(|name| {
                let mut cached = None;
                let details = self.with_or_vacant(
                    name,
                    |channel| Some(channel.info(info)),
                    || {
                        if info.wants("cache") && Channel::is_cache(name) {
                            cached = lock(&self.vacant).frame(name).cloned();
                        }
                        None
                    },
                );
                let details = details.unwrap_or_else(|| vacant_info(info, cached.as_ref()));

                (name.clone(), Value::Object(details))
            })
            .collect()
    }

    /// The details of each channel with subscribers whose name starts with `prefix`.
    pub(super) fn channels(&self, prefix: &str, info: &Info) -> Map<String, Value> {
        let mut channels = Vec::new();
        self.channels.for_each(|name, channel| {
            let channel = lock(channel);
            if name.starts_with(prefix) && !channel.is_empty() {
                channels.push((name.clone(), Value::Object(channel.info(info))));
            }
        });
        channels.sort_by(|(a, _), (b, _)| a.cmp(b));

        channels.into_iter().collect()
    }

    /// The user IDs subscribed to a presence channel.
    pub(super) fn users(&self, channel: &str) -> Result<Vec<Value>, UsersError> {
        self.with(channel, |channel| match channel.kind {
            Kind::Presence => Ok(channel.user_ids()),
            Kind::Public | Kind::Private => Err(UsersError::NotPresence),
        })
        .unwrap_or(Err(UsersError::NotFound))
    }

    /// How many connections are subscribed to at least one channel.
    pub(super) fn subscribed_connections(&self) -> usize {
        self.subscribed.load(Ordering::Relaxed)
    }

    /// Closes every connection subscribed as the user `user_id`.
    pub(super) fn terminate_user(&self, user_id: &str) {
        self.channels.for_each(|_, channel| lock(channel).close_user(user_id));
    }
}

/// Why the users of a channel can't be listed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum UsersError {
    NotFound,
    NotPresence,
}

/// An open connection's place in its application: its socket ID and its subscriptions. Dropping
/// the session unsubscribes the connection from its channels.
pub(super) struct Session {
    app: Arc<App>,
    id: SocketId,
    outbox: Outbox,
    channels: HashMap<String, Membership>,
}

/// A connection's subscription to a channel, which keeps the channel open.
struct Membership {
    channel: SharedChannel,
    /// The user ID the subscription's `channel_data` names.
    user_id: Option<Value>,
}

impl Session {
    pub(super) fn id(&self) -> &SocketId {
        &self.id
    }

    pub(super) fn app(&self) -> &App {
        &self.app
    }

    /// Queues `frame` for this connection, behind the messages already waiting for it.
    pub(super) fn send(&self, frame: Frame) {
        self.outbox.send(frame);
    }

    pub(super) fn subscribe(&mut self, subscription: Subscription) -> Result<(), PusherError> {
        let Subscription {
            channel: name,
            auth,
            channel_data,
            data,
        } = subscription;
        if !valid_channel_name(&name) {
            self.send(frame::subscription_error(
                &name,
                "InvalidChannelName",
                "Channel name is too long",
            ));
            return Ok(());
        }
        let kind = Channel::kind_of(&name);
        if kind != Kind::Public {
            self.app
                .authorize(&self.id, &name, auth.as_deref(), channel_data.as_deref())?;
        }
        if !self.channels.contains_key(&name) && self.channels.len() >= self.app.settings.max_channels_per_connection {
            self.send(frame::subscription_error(
                &name,
                "LimitReached",
                "Connection is over channel quota",
            ));
            return Ok(());
        }

        // Encode what the other members receive before taking the channel's lock...
        let member = (kind == Kind::Presence).then(|| frame::member_added(&name, &data));
        let subscriber = Subscriber::new(self.outbox.clone(), data);
        let user_id = subscriber.user_id().cloned();
        let channel = self.app.enter(&name, |channel| {
            let joins = channel.subscribe(self.id.clone(), subscriber);
            self.outbox
                .send(frame::subscription_succeeded(&name, &channel.subscription_data()));
            if let Some(replay) = channel.replay(&name) {
                self.outbox.send(replay);
            }
            if joins && let Some(member) = &member {
                channel.broadcast(member, Some(self.id.as_str()));
            }
        });

        if self.channels.is_empty() {
            self.app.subscribed.fetch_add(1, Ordering::Relaxed);
        }
        self.channels.insert(name.clone(), Membership { channel, user_id });
        self.app.log.record(|| Activity::Subscribed {
            socket: self.id.clone(),
            channel: name,
        });

        Ok(())
    }

    pub(super) fn unsubscribe(&mut self, name: &str) {
        let Some(membership) = self.channels.remove(name) else {
            return;
        };
        self.app.leave(&self.id, name, &membership.channel);
        if self.channels.is_empty() {
            self.app.subscribed.fetch_sub(1, Ordering::Relaxed);
        }

        self.app.log.record(|| Activity::Unsubscribed {
            socket: self.id.clone(),
            channel: name.to_owned(),
        });
    }

    /// Relays a client event, such as a whisper, to the channel's other subscribers.
    pub(super) fn whisper(&self, event: ClientEvent) -> Result<(), PusherError> {
        let ClientEvent {
            event,
            channel: name,
            mut message,
        } = event;
        let membership = self.channels.get(&name);
        let message = match self.app.settings.client_events {
            ClientEvents::None => return Err(PusherError::ClientEventsDisabled),
            ClientEvents::All => message,
            ClientEvents::Members => {
                let membership = membership.ok_or(PusherError::NotAMember)?;
                // Rebuild the event so a member can't claim another member's user ID...
                let mut rebuilt = Map::new();
                rebuilt.insert("event".into(), event.clone().into());
                rebuilt.insert("channel".into(), name.clone().into());
                rebuilt.insert("data".into(), message.remove("data").unwrap_or(Value::Null));
                if let Some(id) = &membership.user_id {
                    rebuilt.insert("user_id".into(), id.clone());
                }

                rebuilt
            }
        };

        let frame = frame::client_event(&message);
        let relay = |channel: &mut Channel| {
            channel.remember_client_event(&frame);
            channel.broadcast(&frame, Some(self.id.as_str()))
        };
        let recipients = match membership {
            Some(membership) => relay(&mut lock(&membership.channel)),
            None => match self.app.with(&name, relay) {
                Some(recipients) => recipients,
                None => return Ok(()),
            },
        };

        self.app.log.record(|| Activity::Whispered {
            socket: self.id.clone(),
            event,
            channel: name,
            recipients,
        });

        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.channels.is_empty() {
            self.app.subscribed.fetch_sub(1, Ordering::Relaxed);
        }
        for (name, membership) in self.channels.drain() {
            self.app.leave(&self.id, &name, &membership.channel);
        }
        self.app.connections.fetch_sub(1, Ordering::Relaxed);

        self.app.log.record(|| Activity::Closed {
            socket: self.id.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::cache::CACHE_TTL;
    use super::*;

    fn subscription(channel: &str) -> Subscription {
        Subscription {
            channel: channel.to_owned(),
            auth: None,
            channel_data: None,
            data: Map::new(),
        }
    }

    #[test]
    fn a_whisper_only_supersedes_a_publication_while_the_channel_is_occupied() {
        let app = Arc::new(App::new(Settings::new("app", "key", "secret"), Log::default()));
        let name = "cache-prices";
        let names = [name.to_owned()];
        let info = Info::parse("occupied,cache");
        app.publish("First", "1", &names, None);
        let (outbox, _inbox) = Outbox::new();
        let mut session = app.open(outbox).unwrap();
        session.subscribe(subscription(name)).unwrap();
        session
            .whisper(ClientEvent {
                channel: name.to_owned(),
                event: "client-typing".into(),
                message: Map::new(),
            })
            .unwrap();
        assert_eq!(app.info(&names, &info)[name]["cache"]["event"], "client-typing");
        session.unsubscribe(name);
        assert!(app.channels("", &info).is_empty());
        assert_eq!(app.info(&names, &info)[name]["cache"]["event"], "First");

        let (outbox, mut inbox) = Outbox::new();
        let mut next = app.open(outbox).unwrap();
        next.subscribe(subscription(name)).unwrap();
        let replay = std::iter::from_fn(|| inbox.try_recv().ok()).last().unwrap();
        assert_eq!(replay, frame::event("First", "1", name));
    }

    #[tokio::test(start_paused = true)]
    async fn a_vacant_channels_cache_expires_from_its_last_publication() {
        let app = App::new(Settings::new("app", "key", "secret"), Log::default());
        let name = "cache-prices";
        let names = [name.to_owned()];
        let info = Info::parse("occupied,cache");
        app.publish("First", "1", &names, None);

        tokio::time::advance(CACHE_TTL / 2).await;
        app.publish("Last", "2", &names, None);
        app.publish("pusher_internal:member_added", "{}", &names, None);
        tokio::time::advance(CACHE_TTL / 2).await;
        app.prune_cache();
        assert_eq!(
            app.info(&names, &info)[name],
            serde_json::json!({ "occupied": false, "cache": { "event": "Last", "channel": name, "data": "2" } })
        );

        tokio::time::advance(CACHE_TTL / 2).await;
        assert_eq!(app.info(&names, &info)[name], serde_json::json!({ "occupied": false }));
        app.prune_cache();
        assert!(lock(&app.vacant).take(name).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn only_subscribable_cache_channels_use_slots_in_the_vacant_cache() {
        let mut app = App::new(Settings::new("app", "key", "secret"), Log::default());
        *app.vacant.get_mut().unwrap() = VacantCache::new(NonZeroUsize::new(2).unwrap());
        for name in ["cache-a", "cache-b", "cache-a", "cache-c"] {
            app.publish("Tick", "1", &[name.into()], None);
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
        }
        let overlong = format!("cache-{}", "x".repeat(MAX_CHANNEL_NAME));
        app.publish("Tick", "2", &["cacheable-orders".into(), overlong], None);
        app.publish("pusher_internal:member_added", "{}", &["cache-d".into()], None);

        let cache = lock(&app.vacant);
        assert!(cache.frame("cache-a").is_some());
        assert!(cache.frame("cache-b").is_none());
        assert!(cache.frame("cache-c").is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn pruning_an_occupied_channel_frees_the_publication_but_keeps_its_whisper() {
        let app = Arc::new(App::new(Settings::new("app", "key", "secret"), Log::default()));
        let name = "cache-prices";
        let (outbox, _inbox) = Outbox::new();
        let mut session = app.open(outbox).unwrap();
        session.subscribe(subscription(name)).unwrap();
        app.publish("PriceChanged", "1", &[name.into()], None);
        session
            .whisper(ClientEvent {
                channel: name.into(),
                event: "client-typing".into(),
                message: Map::new(),
            })
            .unwrap();

        tokio::time::advance(CACHE_TTL).await;
        app.prune_cache();
        let mut channel = lock(&session.channels[name].channel);
        assert!(channel.take_publication().is_none());
        assert_eq!(channel.info(&Info::parse("cache"))["cache"]["event"], "client-typing");
    }

    #[test]
    fn a_late_leave_from_an_emptied_channel_keeps_its_replacement() {
        let app = Arc::new(App::new(Settings::new("app", "key", "secret"), Log::default()));
        let (outbox, _first_inbox) = Outbox::new();
        let mut first = app.open(outbox).unwrap();
        first.subscribe(subscription("orders")).unwrap();
        let emptied = Arc::clone(&first.channels["orders"].channel);
        first.unsubscribe("orders");

        let (outbox, mut inbox) = Outbox::new();
        let mut second = app.open(outbox).unwrap();
        second.subscribe(subscription("orders")).unwrap();
        // The first connection's leave finishes only now, after the channel came back...
        app.leave(first.id(), "orders", &emptied);

        app.publish("OrderShipped", "{}", &["orders".to_owned()], None);
        let received: Vec<Frame> = std::iter::from_fn(|| inbox.try_recv().ok()).collect();
        assert_eq!(received.len(), 3, "{received:?}");
        assert!(received[2].as_str().contains("OrderShipped"));
    }
}

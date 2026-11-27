//! A channel and its subscribers.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::frame::Frame;

/// A connection's socket ID, such as `123456.654321`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SocketId(Arc<str>);

impl SocketId {
    /// A random ID, in the `digits.digits` form that Pusher clients send back in `X-Socket-ID`.
    pub(super) fn random() -> Self {
        let part = || getrandom::u64().expect("the operating system provides random numbers") % 1_000_000_000 + 1;

        Self(format!("{}.{}", part(), part()).into())
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SocketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Who may subscribe to a channel, decided by its name's prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// Anyone.
    Public,
    /// Connections the application authorized, for a channel whose name starts with `private`.
    Private,
    /// Connections the application authorized as a member, for a channel whose name starts with
    /// `presence`. Subscribers learn who else is subscribed.
    Presence,
}

/// Whether a channel replays its latest event to new subscribers.
#[derive(Debug)]
enum Cache {
    /// The channel doesn't replay events.
    Off,
    /// The channel replays events, but hasn't had one yet.
    Empty,
    /// The latest event, which new subscribers receive.
    Event(Frame),
}

/// A connection's subscription to a channel.
#[derive(Debug)]
pub(super) struct Subscriber {
    /// The subscription's `channel_data`: for a presence channel, the member's `user_id` and
    /// `user_info`.
    pub(super) data: Map<String, Value>,
}

impl Subscriber {
    pub(super) fn user_id(&self) -> Option<&Value> {
        self.data.get("user_id").filter(|id| !id.is_null())
    }
}

/// Compares user IDs by their text, so the number `1` and the string `"1"` name the same user.
pub(super) fn user_key(id: &Value) -> String {
    match id {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    }
}

#[derive(Debug)]
pub(super) struct Channel {
    pub(super) kind: Kind,
    cache: Cache,
    /// The subscribers, in the order they subscribed.
    pub(super) subscribers: IndexMap<SocketId, Subscriber>,
}

impl Channel {
    pub(super) fn new(name: &str) -> Self {
        let (kind, cache) = if name.starts_with("private-cache-") {
            (Kind::Private, true)
        } else if name.starts_with("presence-cache-") {
            (Kind::Presence, true)
        } else if name.starts_with("cache") {
            (Kind::Public, true)
        } else {
            (Self::kind_of(name), false)
        };

        Self {
            kind,
            cache: if cache { Cache::Empty } else { Cache::Off },
            subscribers: IndexMap::new(),
        }
    }

    pub(super) fn kind_of(name: &str) -> Kind {
        if name.starts_with("private") {
            Kind::Private
        } else if name.starts_with("presence") {
            Kind::Presence
        } else {
            Kind::Public
        }
    }

    pub(super) fn has_user(&self, user: &str) -> bool {
        self.subscribers
            .values()
            .filter_map(Subscriber::user_id)
            .any(|id| user_key(id) == user)
    }

    /// Each distinct member, the first subscription of each user ID standing for that user.
    fn members(&self) -> IndexMap<String, &Subscriber> {
        let mut members = IndexMap::new();
        for subscriber in self.subscribers.values() {
            if let Some(id) = subscriber.user_id() {
                members.entry(user_key(id)).or_insert(subscriber);
            }
        }

        members
    }

    pub(super) fn user_count(&self) -> usize {
        self.members().len()
    }

    pub(super) fn user_ids(&self) -> Vec<Value> {
        self.members()
            .values()
            .filter_map(|member| member.user_id().cloned())
            .collect()
    }

    /// The `data` of `pusher_internal:subscription_succeeded`: the members of a presence
    /// channel, or an empty object for other channels.
    pub(super) fn subscription_data(&self) -> Value {
        if self.kind != Kind::Presence {
            return json!({});
        }
        // A subscriber without a user ID makes the member list unknowable, so it's empty...
        if self
            .subscribers
            .values()
            .any(|subscriber| subscriber.user_id().is_none())
        {
            return json!({ "presence": { "count": 0, "ids": [], "hash": {} } });
        }

        let members = self.members();
        let ids: Vec<&Value> = members.values().filter_map(|member| member.user_id()).collect();
        let hash: Map<String, Value> = members
            .iter()
            .map(|(key, member)| {
                let info = member.data.get("user_info").filter(|info| !info.is_null());

                (key.clone(), info.cloned().unwrap_or_else(|| json!({})))
            })
            .collect();

        json!({ "presence": { "count": ids.len(), "ids": ids, "hash": hash } })
    }

    /// Remembers `frame` for later subscribers, if this is a cache channel.
    pub(super) fn remember(&mut self, frame: &Frame) {
        if !matches!(self.cache, Cache::Off) {
            self.cache = Cache::Event(frame.clone());
        }
    }

    /// What a cache channel sends a new subscriber: its latest event, or a `pusher:cache_miss`.
    /// `None` for other channels.
    pub(super) fn replay(&self, name: &str) -> Option<Frame> {
        match &self.cache {
            Cache::Off => None,
            Cache::Empty => Some(super::frame::cache_miss(name)),
            Cache::Event(frame) => Some(frame.clone()),
        }
    }

    /// The channel's details that `info` asks for, from `occupied`, `user_count`,
    /// `subscription_count`, and `cache`.
    pub(super) fn info(&self, info: &Info) -> Map<String, Value> {
        let mut details = Map::new();
        if info.wants("occupied") {
            details.insert("occupied".into(), (!self.subscribers.is_empty()).into());
        }
        if info.wants("user_count") && self.kind == Kind::Presence {
            details.insert("user_count".into(), self.user_count().into());
        }
        if info.wants("subscription_count") && self.kind != Kind::Presence {
            details.insert("subscription_count".into(), self.subscribers.len().into());
        }
        if info.wants("cache")
            && let Cache::Event(frame) = &self.cache
            && let Ok(event) = serde_json::from_str::<Value>(frame.as_str())
        {
            details.insert("cache".into(), event);
        }

        details
    }
}

/// The comma-separated attributes an HTTP API request asks about channels, such as
/// `user_count,subscription_count`.
#[derive(Debug, Default)]
pub(super) struct Info(Vec<String>);

impl Info {
    pub(super) fn parse(info: &str) -> Self {
        Self(info.split(',').map(|attribute| attribute.trim().to_owned()).collect())
    }

    pub(super) fn with(mut self, attribute: &str) -> Self {
        self.0.push(attribute.to_owned());

        self
    }

    fn wants(&self, attribute: &str) -> bool {
        self.0.iter().any(|wanted| wanted == attribute)
    }
}

/// The details of a channel that has no subscribers, and so doesn't exist.
pub(super) fn vacant_info(info: &Info) -> Map<String, Value> {
    let mut details = Map::new();
    if info.wants("occupied") {
        details.insert("occupied".into(), false.into());
    }

    details
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subscribe(channel: &mut Channel, socket: &str, data: Value) {
        let Value::Object(data) = data else {
            panic!("expected an object");
        };
        channel.subscribers.insert(SocketId(socket.into()), Subscriber { data });
    }

    #[test]
    fn names_choose_the_kind_and_cache() {
        let cases = [
            ("orders", Kind::Public, false),
            ("private-orders.1", Kind::Private, false),
            ("presence-team.1", Kind::Presence, false),
            ("cache-prices", Kind::Public, true),
            ("private-cache-prices", Kind::Private, true),
            ("presence-cache-room", Kind::Presence, true),
        ];

        for (name, kind, cached) in cases {
            let channel = Channel::new(name);
            assert_eq!(channel.kind, kind, "{name}");
            assert_eq!(channel.replay(name).is_some(), cached, "{name}");
        }
    }

    #[test]
    fn presence_lists_each_user_once_by_their_first_subscription() {
        let mut channel = Channel::new("presence-team.1");
        subscribe(
            &mut channel,
            "1.1",
            json!({ "user_id": 7, "user_info": { "name": "Taylor" } }),
        );
        subscribe(&mut channel, "2.2", json!({ "user_id": "9" }));
        subscribe(
            &mut channel,
            "3.3",
            json!({ "user_id": "7", "user_info": { "name": "Other tab" } }),
        );

        assert_eq!(
            channel.subscription_data(),
            json!({ "presence": {
                "count": 2,
                "ids": [7, "9"],
                "hash": { "7": { "name": "Taylor" }, "9": {} },
            } })
        );
        assert!(channel.has_user("7"));
        assert_eq!(channel.info(&Info::parse("user_count,subscription_count")), {
            let mut details = Map::new();
            details.insert("user_count".into(), 2.into());
            details
        });
    }

    #[test]
    fn a_subscriber_without_a_user_id_empties_the_member_list() {
        let mut channel = Channel::new("presence-team.1");
        subscribe(&mut channel, "1.1", json!({ "user_id": 7 }));
        subscribe(&mut channel, "2.2", json!({}));

        assert_eq!(
            channel.subscription_data(),
            json!({ "presence": { "count": 0, "ids": [], "hash": {} } })
        );
    }
}

//! Several servers behind a load balancer that act as one, by sharing a Redis pub/sub channel.
//!
//! Each server keeps its own connections and channels, and Redis stores nothing. A message for a
//! channel's subscribers goes through Redis, the sending server's own included, and each server
//! delivers it to the subscribers it holds. Redis puts every message on the channel in one order,
//! so the servers deliver a channel's messages in the same order, and their cache channels
//! remember the same latest event.
//!
//! A question about the whole cluster, such as a presence channel's members, is gathered: the
//! asking server publishes the query, every server answers it on the asking server's own channel,
//! `{channel}:{node}`, and the asking server merges the answers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{Stream, StreamExt as _};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};

use super::Log;
use super::app::{App, SharedChannel, UsersError, lock};
use super::channel::{Channel, Info, Kind, SocketId, Subscriber, details, roster, user_key, vacant_info};
use super::connection::Outbox;
use super::frame::{self, Frame};
use crate::config::reverb::Reverb;
use crate::redis::{Connection, Message, Subscription};

/// How long a gather waits for the servers' answers before it settles for those that arrived. A
/// new presence subscriber waits on a gather for its member list, so this bounds how long a slow
/// or stuck server can hold up `pusher_internal:subscription_succeeded`, while leaving a server
/// busy with a burst of messages time to answer.
const GATHER_TIMEOUT: Duration = Duration::from_secs(5);

/// How many messages from connections, such as whispers, may wait to be published before the
/// server drops new ones.
const OUTGOING_CAPACITY: usize = 4096;

/// This server's place in the cluster.
pub(super) struct Cluster {
    /// This server's random ID, which names the channel its gathers' answers arrive on.
    node: String,
    /// The Redis channel that every server subscribes to.
    channel: String,
    redis: Connection,
    /// The messages that code which can't wait for Redis queued, with the channel each goes to.
    outgoing: mpsc::Sender<(String, String)>,
    gathers: Gathers,
}

impl Cluster {
    /// Joins the servers that share `channel` on `redis`, and returns the subscription that
    /// [`serve`] listens to.
    ///
    /// # Errors
    ///
    /// Fails when the subscription can't be opened, such as when Redis is unreachable or `redis`
    /// is a Redis Cluster.
    pub(super) async fn join(redis: Connection, channel: &str) -> crate::Result<(Arc<Self>, Subscription)> {
        let cluster = Self::new(redis, channel);
        let subscription = cluster
            .redis
            .subscribe(vec![cluster.channel.clone(), cluster.inbox()])
            .await?;

        Ok((cluster, subscription))
    }

    /// A cluster that publishes on `redis`, without the subscription that [`join`](Self::join)
    /// opens.
    pub(super) fn new(redis: Connection, channel: &str) -> Arc<Self> {
        let (outgoing, queue) = mpsc::channel(OUTGOING_CAPACITY);
        tokio::spawn(publish_queued(redis.clone(), queue));
        let node = getrandom::u64().expect("the operating system provides random numbers");

        Arc::new(Self {
            node: hex::encode(node.to_be_bytes()),
            channel: channel.to_owned(),
            redis,
            outgoing,
            gathers: Gathers::default(),
        })
    }

    /// The channel this server's gathers receive their answers on.
    fn inbox(&self) -> String {
        format!("{}:{}", self.channel, self.node)
    }

    /// Publishes `envelope` to every server, and returns how many servers received it.
    async fn publish(&self, envelope: &Envelope) -> Result<usize, Unavailable> {
        self.redis.publish(&self.channel, envelope).await.map_err(|error| {
            crate::report(error.context("the Reverb cluster couldn't publish a message"));
            Unavailable
        })
    }

    /// Queues `envelope` for the servers listening on the channel `to`, for code that can't wait
    /// for Redis. When too many messages are waiting, it drops this one rather than buffer without
    /// limit.
    fn send(&self, to: String, envelope: &Envelope) {
        if self.outgoing.try_send((to, frame::json(envelope))).is_err() {
            crate::report(crate::error::fail(
                "the Reverb cluster dropped a message, since too many were waiting for Redis",
            ));
        }
    }

    /// Sends `frame` to the subscribers of the channel `name` on every server, except the
    /// connection with the socket ID `except`, and has a cache channel remember it when
    /// `remember` is set.
    pub(super) fn relay(&self, app: &str, name: &str, frame: &Frame, except: Option<&SocketId>, remember: bool) {
        let envelope = Envelope::Relay {
            app: app.to_owned(),
            channel: name.to_owned(),
            frame: frame.as_str().to_owned(),
            except: except.map(ToString::to_string),
            remember,
        };
        self.send(self.channel.clone(), &envelope);
    }

    /// Sends a new subscriber of the presence channel `name` the cluster's members, then the
    /// channel's latest event if it's a cache channel. Announces the subscriber with `added` when
    /// it's its member's earliest connection in the cluster.
    pub(super) fn join_presence(
        self: &Arc<Self>,
        app: &str,
        name: &str,
        channel: &SharedChannel,
        socket: &SocketId,
        outbox: &Outbox,
        added: Option<Frame>,
    ) {
        let cluster = Arc::clone(self);
        let (app, name, channel) = (app.to_owned(), name.to_owned(), Arc::clone(channel));
        let (socket, outbox) = (socket.clone(), outbox.clone());
        tokio::spawn(async move {
            let presence = cluster.members(&app, &name, None).await;
            let (data, replay) = {
                let channel = lock(&channel);
                // Without the other servers' members, this server's are the best list there is...
                let data = presence
                    .as_ref()
                    .map_or_else(|| channel.subscription_data(), Presence::roster);
                (data, channel.replay(&name))
            };
            outbox.send(frame::subscription_succeeded(&name, &data));
            if let Some(replay) = replay {
                outbox.send(replay);
            }
            if let Some(added) = added
                && presence.is_none_or(|presence| presence.is_earliest(socket.as_str()))
            {
                cluster.relay(&app, &name, &added, Some(&socket), false);
            }
        });
    }

    /// Announces with `removed` that the member `user_id` left the presence channel `name`,
    /// unless they're still subscribed on another server.
    pub(super) fn leave_presence(self: &Arc<Self>, app: &str, name: &str, user_id: &Value, removed: Frame) {
        // A connection can close as the runtime shuts down, with nothing left to run the gather...
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cluster = Arc::clone(self);
        let (app, name, user) = (app.to_owned(), name.to_owned(), user_key(user_id));
        runtime.spawn(async move {
            let presence = cluster.members(&app, &name, Some(user)).await;
            if presence.is_none_or(|presence| presence.members.is_empty()) {
                cluster.relay(&app, &name, &removed, None, false);
            }
        });
    }

    /// The members of the presence channel `name` across the cluster, or only `user`'s. `None`
    /// when the query can't be published.
    async fn members(&self, app: &str, name: &str, user: Option<String>) -> Option<Presence> {
        let query = Query::Members {
            channel: name.to_owned(),
            user,
        };

        self.gather(app, query).await.ok().map(Presence::merge)
    }

    /// Asks every server `query` about the application `app`, and returns the answers that
    /// arrive within [`GATHER_TIMEOUT`]. This server answers through Redis as the others do, so
    /// the number of servers that received the query is the number of answers to wait for.
    async fn gather<T: DeserializeOwned>(&self, app: &str, query: Query) -> Result<Vec<T>, Unavailable> {
        let waiting = self.gathers.start();
        let envelope = Envelope::Query {
            app: app.to_owned(),
            key: waiting.key,
            node: self.node.clone(),
            query,
        };
        waiting.expect(self.publish(&envelope).await?);

        Ok(waiting
            .answers()
            .await
            .into_iter()
            .filter_map(|answer| serde_json::from_value(answer).ok())
            .collect())
    }

    /// The cluster's facts about the named channels.
    async fn facts(&self, app: &str, names: Vec<String>, info: Info) -> Result<BTreeMap<String, Facts>, Unavailable> {
        let answers = self.gather(app, Query::Channel { names, info }).await?;

        Ok(merge_facts(answers))
    }

    /// `POST /apps/{app}/events` across the cluster.
    pub(super) async fn events(
        &self,
        app: &str,
        event: &str,
        data: &str,
        channels: &[String],
        except: Option<&str>,
        info: Option<&str>,
    ) -> Result<Json<Value>, Unavailable> {
        self.publish(&Envelope::Event {
            app: app.to_owned(),
            event: event.to_owned(),
            data: data.to_owned(),
            channels: channels.to_vec(),
            except: except.map(str::to_owned),
        })
        .await?;
        let Some(info) = info.map(Info::parse) else {
            return Ok(Json(json!({})));
        };

        let facts = self.facts(app, channels.to_vec(), info.clone()).await?;
        let details: Map<String, Value> = channels
            .iter()
            .map(|name| (name.clone(), describe(name, facts.get(name), &info)))
            .collect();

        Ok(Json(json!({ "channels": details })))
    }

    /// `POST /apps/{app}/batch_events` across the cluster, whose items the API validated.
    pub(super) async fn batch(&self, app: &str, batch: &[Value]) -> Result<Json<Value>, Unavailable> {
        let channel = |item: &Value| item["channel"].as_str().unwrap_or_default().to_owned();
        for item in batch {
            self.publish(&Envelope::Event {
                app: app.to_owned(),
                event: item["name"].as_str().unwrap_or_default().to_owned(),
                data: item["data"].as_str().unwrap_or_default().to_owned(),
                channels: vec![channel(item)],
                except: item.get("socket_id").and_then(Value::as_str).map(str::to_owned),
            })
            .await?;
        }
        let infos: Vec<Option<&str>> = batch
            .iter()
            .map(|item| item.get("info").and_then(Value::as_str))
            .collect();
        if infos.iter().all(Option::is_none) {
            return Ok(Json(json!({ "batch": {} })));
        }

        // One gather answers every item, so it asks for each attribute that any item wants...
        let names = batch
            .iter()
            .zip(&infos)
            .filter(|(_, info)| info.is_some())
            .map(|(item, _)| channel(item))
            .collect();
        let wanted = infos.iter().flatten().copied().collect::<Vec<_>>().join(",");
        let facts = self.facts(app, names, Info::parse(&wanted)).await?;
        let batch: Vec<Value> = batch
            .iter()
            .zip(infos)
            .map(|(item, info)| {
                let name = channel(item);
                info.map_or_else(
                    || json!({}),
                    |info| describe(&name, facts.get(&name), &Info::parse(info)),
                )
            })
            .collect();

        Ok(Json(json!({ "batch": batch })))
    }

    /// `GET /apps/{app}/channels` across the cluster.
    pub(super) async fn channels(&self, app: &str, prefix: &str, info: Info) -> Result<Json<Value>, Unavailable> {
        let query = Query::Channels {
            prefix: prefix.to_owned(),
            info: info.clone(),
        };
        let channels: Map<String, Value> = merge_facts(self.gather(app, query).await?)
            .iter()
            .map(|(name, facts)| (name.clone(), describe(name, Some(facts), &info)))
            .collect();

        Ok(Json(json!({ "channels": channels })))
    }

    /// `GET /apps/{app}/channels/{channel}` across the cluster.
    pub(super) async fn channel(&self, app: &str, name: &str, info: Info) -> Result<Json<Value>, Unavailable> {
        let facts = self.facts(app, vec![name.to_owned()], info.clone()).await?;

        Ok(Json(describe(name, facts.get(name), &info)))
    }

    /// `GET /apps/{app}/channels/{channel}/users` across the cluster.
    pub(super) async fn users(&self, app: &str, name: &str) -> Result<Response, Unavailable> {
        // The facts list a presence channel's users when its user count is asked for...
        let facts = self
            .facts(app, vec![name.to_owned()], Info::parse("user_count"))
            .await?;

        Ok(super::api::users(users(name, facts.get(name))))
    }

    /// `GET /apps/{app}/connections` across the cluster.
    pub(super) async fn connections(&self, app: &str) -> Result<Json<Value>, Unavailable> {
        let connections: usize = self.gather::<usize>(app, Query::Connections).await?.iter().sum();

        Ok(Json(json!({ "connections": connections })))
    }

    /// `POST /apps/{app}/users/{user}/terminate_connections` across the cluster.
    pub(super) async fn terminate(&self, app: &str, user_id: &str) -> Result<Json<Value>, Unavailable> {
        self.publish(&Envelope::Terminate {
            app: app.to_owned(),
            user_id: user_id.to_owned(),
        })
        .await?;

        Ok(Json(json!({})))
    }

    /// Handles a message from the cluster's channel or this server's own.
    fn receive(&self, message: &Message, apps: &[Arc<App>]) -> crate::Result<()> {
        let envelope: Envelope = message
            .json()
            .map_err(|error| error.context("the Reverb cluster skipped a message it couldn't read"))?;
        let app = |id: &str| {
            apps.iter().find(|app| app.settings.id == id).ok_or_else(|| {
                crate::error::fail(format!(
                    "the Reverb cluster skipped a message for the unknown application `{id}`"
                ))
            })
        };

        match envelope {
            Envelope::Event {
                app: id,
                event,
                data,
                channels,
                except,
            } => app(&id)?.publish(&event, &data, &channels, except.as_deref()),
            Envelope::Relay {
                app: id,
                channel,
                frame,
                except,
                remember,
            } => {
                app(&id)?.relay(&channel, &frame.into(), except.as_deref(), remember);
            }
            Envelope::Terminate { app: id, user_id } => app(&id)?.terminate_user(&user_id),
            Envelope::Query {
                app: id,
                key,
                node,
                query,
            } => {
                let answer = answer(app(&id)?, query);
                self.send(format!("{}:{node}", self.channel), &Envelope::Reply { key, answer });
            }
            Envelope::Reply { key, answer } => self.gathers.answer(key, answer),
        }

        Ok(())
    }
}

/// Redis couldn't be reached, so the server can't speak for the cluster.
#[derive(Debug)]
pub(super) struct Unavailable;

impl IntoResponse for Unavailable {
    fn into_response(self) -> Response {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "The server couldn't reach the other servers through Redis.",
        )
            .into_response()
    }
}

/// Serves `settings`' applications as [`super::serve`] does, as one of the cluster's servers,
/// until `stop` completes or the cluster's `messages` end.
///
/// # Errors
///
/// Fails when the server fails, or when `messages` end, since the server no longer hears the
/// others then.
pub(super) async fn serve(
    listener: TcpListener,
    settings: &Reverb,
    tls: Option<Arc<rustls::ServerConfig>>,
    log: Log,
    cluster: Arc<Cluster>,
    messages: impl Stream<Item = Message> + Send + 'static,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let apps: Vec<Arc<App>> = settings
        .apps
        .iter()
        .map(|app| Arc::new(App::in_cluster(app.clone(), log.clone(), Arc::clone(&cluster))))
        .collect();
    let listening = listen(cluster, messages, apps.clone());
    let ended = Arc::new(AtomicBool::new(false));
    let stopped = {
        let ended = Arc::clone(&ended);
        async move {
            tokio::select! {
                () = stop => {}
                () = listening => ended.store(true, Ordering::Relaxed),
            }
        }
    };

    super::run(listener, settings, tls, apps, stopped).await?;
    if ended.load(Ordering::Relaxed) {
        return Err(std::io::Error::other(
            "the Reverb server stopped, since its Redis subscription ended",
        ));
    }

    Ok(())
}

/// Delivers the cluster's messages to `apps`' connections, and answers the cluster's queries,
/// until the messages end.
pub(super) async fn listen(cluster: Arc<Cluster>, messages: impl Stream<Item = Message>, apps: Vec<Arc<App>>) {
    let mut messages = std::pin::pin!(messages);
    while let Some(message) = messages.next().await {
        if let Err(error) = cluster.receive(&message, &apps) {
            crate::report(error);
        }
    }
}

/// Publishes the queued messages, one at a time so each connection's stay in order.
async fn publish_queued(redis: Connection, mut queue: mpsc::Receiver<(String, String)>) {
    while let Some((channel, message)) = queue.recv().await {
        if let Err(error) = redis.publish(&channel, message).await {
            crate::report(error.context("the Reverb cluster dropped a message it couldn't publish"));
        }
    }
}

/// This server's answer to `query` about `app`.
fn answer(app: &App, query: Query) -> Value {
    match query {
        Query::Connections => app.subscribed_connections().into(),
        Query::Channels { prefix, info } => {
            let mut facts = BTreeMap::new();
            app.each_channel(&prefix, |name, channel| {
                facts.insert(name.to_owned(), Facts::of(channel, &info));
            });
            to_value(&facts)
        }
        Query::Channel { names, info } => {
            let facts: BTreeMap<&String, Facts> = names
                .iter()
                .filter_map(|name| Some((name, app.with(name, |channel| Facts::of(channel, &info))?)))
                .collect();
            to_value(&facts)
        }
        Query::Members { channel, user } => {
            let presence = app.with(&channel, |channel| Presence::of(channel, user.as_deref()));
            to_value(&presence.unwrap_or_default())
        }
    }
}

fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("the server's messages always serialize")
}

/// A message between the servers, which they publish as JSON. It names its application by ID,
/// and never carries the application's settings or secret.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Envelope {
    /// An event the application published, for the subscribers of each channel except the
    /// connection with the socket ID `except`.
    Event {
        app: String,
        event: String,
        data: String,
        channels: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        except: Option<String>,
    },
    /// A message that the sending server encoded, such as a whisper or a presence member's
    /// arrival, for a channel's subscribers.
    Relay {
        app: String,
        channel: String,
        frame: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        except: Option<String>,
        remember: bool,
    },
    /// Closes each connection subscribed as the user `user_id`.
    Terminate { app: String, user_id: String },
    /// A question that every server answers on `{channel}:{node}`.
    Query {
        app: String,
        key: u64,
        node: String,
        query: Query,
    },
    /// One server's answer to the gather `key`.
    Reply { key: u64, answer: Value },
}

/// A question about an application's connections and channels.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Query {
    /// How many connections are subscribed to a channel.
    Connections,
    /// The [`Facts`] about each channel whose name starts with `prefix`.
    Channels { prefix: String, info: Info },
    /// The [`Facts`] about each named channel.
    Channel { names: Vec<String>, info: Info },
    /// The members of a presence channel, or only the member whose user ID has the key `user`.
    Members { channel: String, user: Option<String> },
}

/// What one server knows of a channel, for the details that an [`Info`] asks for.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Facts {
    subscriptions: usize,
    /// A presence channel's user IDs, when the user count is asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    users: Vec<Value>,
    /// A cache channel's latest event, when it's asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache: Option<Value>,
}

impl Facts {
    fn of(channel: &Channel, info: &Info) -> Self {
        Self {
            subscriptions: channel.subscription_count(),
            users: if info.wants("user_count") {
                channel.user_ids()
            } else {
                Vec::new()
            },
            cache: info.wants("cache").then(|| channel.cached()).flatten(),
        }
    }
}

/// Merges the servers' facts about their channels: subscriptions add up, a user subscribed on
/// several servers counts once, and any server's cached event stands.
fn merge_facts(answers: Vec<BTreeMap<String, Facts>>) -> BTreeMap<String, Facts> {
    let mut merged: BTreeMap<String, Facts> = BTreeMap::new();
    for (name, facts) in answers.into_iter().flatten() {
        let channel = merged.entry(name).or_default();
        channel.subscriptions += facts.subscriptions;
        channel.users.extend(facts.users);
        channel.cache = channel.cache.take().or(facts.cache);
    }
    for facts in merged.values_mut() {
        let mut seen = HashSet::new();
        facts.users.retain(|user| seen.insert(user_key(user)));
    }

    merged
}

/// The details that `info` asks for of the channel `name`, from the cluster's facts about it.
fn describe(name: &str, facts: Option<&Facts>, info: &Info) -> Value {
    Value::Object(match facts {
        Some(facts) => details(
            info,
            Channel::kind_of(name),
            facts.subscriptions,
            facts.users.len(),
            facts.cache.clone(),
        ),
        None => vacant_info(info),
    })
}

/// The users of the presence channel `name`, from the cluster's facts about it.
fn users(name: &str, facts: Option<&Facts>) -> Result<Vec<Value>, UsersError> {
    let facts = facts.ok_or(UsersError::NotFound)?;
    match Channel::kind_of(name) {
        Kind::Presence => Ok(facts.users.clone()),
        Kind::Public | Kind::Private => Err(UsersError::NotPresence),
    }
}

/// A presence channel's members, each by their earliest connection on each server.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Presence {
    members: Vec<Member>,
    /// Whether a subscriber without a user ID makes the member list unknowable.
    #[serde(default)]
    anonymous: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Member {
    socket: String,
    subscribed_at: u64,
    user_id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_info: Option<Value>,
}

impl Presence {
    fn of(channel: &Channel, user: Option<&str>) -> Self {
        let members = channel
            .earliest(user)
            .into_iter()
            .filter_map(|(socket, subscriber)| Member::of(socket, subscriber))
            .collect();

        Self {
            members,
            anonymous: channel.has_anonymous(),
        }
    }

    /// Merges the servers' answers, with the connections in the order they subscribed.
    fn merge(answers: Vec<Self>) -> Self {
        let anonymous = answers.iter().any(|answer| answer.anonymous);
        let mut members: Vec<Member> = answers.into_iter().flat_map(|answer| answer.members).collect();
        members.sort_by(|a, b| (a.subscribed_at, &a.socket).cmp(&(b.subscribed_at, &b.socket)));

        Self { members, anonymous }
    }

    /// The `data` of `pusher_internal:subscription_succeeded`: each member once, by their earliest
    /// connection.
    fn roster(&self) -> String {
        // A subscriber without a user ID makes the member list unknowable, so it's empty...
        if self.anonymous {
            return roster(std::iter::empty());
        }
        let mut seen = HashSet::new();
        let members: Vec<(String, &Member)> = self
            .members
            .iter()
            .map(|member| (user_key(&member.user_id), member))
            .filter(|(user, _)| seen.insert(user.clone()))
            .collect();

        roster(
            members
                .iter()
                .map(|(user, member)| (user.as_str(), &member.user_id, member.user_info.as_ref())),
        )
    }

    /// Whether the connection `socket` is its member's earliest in the cluster. A connection that
    /// no server listed counts as the earliest, so a lost answer announces a member twice rather
    /// than never.
    fn is_earliest(&self, socket: &str) -> bool {
        let Some(mine) = self.members.iter().find(|member| member.socket == socket) else {
            return true;
        };
        let user = user_key(&mine.user_id);

        self.members
            .iter()
            .find(|member| user_key(&member.user_id) == user)
            .is_some_and(|earliest| earliest.socket == socket)
    }
}

impl Member {
    fn of(socket: &SocketId, subscriber: &Subscriber) -> Option<Self> {
        Some(Self {
            socket: socket.to_string(),
            subscribed_at: subscriber.subscribed_at,
            user_id: subscriber.user_id()?.clone(),
            user_info: subscriber.data.get("user_info").cloned(),
        })
    }
}

/// The gathers this server is waiting on, by key.
#[derive(Default)]
struct Gathers {
    pending: Mutex<HashMap<u64, Gather>>,
    next: AtomicU64,
}

/// The answers a gather received so far, and how many it waits for once its query is published.
struct Gather {
    answers: Vec<Value>,
    expected: Option<usize>,
    complete: Arc<Notify>,
}

impl Gather {
    /// Wakes the gather once every server answered, which the last answer or the count can
    /// reveal, whichever arrives last.
    fn settle(&self) {
        if self.expected.is_some_and(|expected| self.answers.len() >= expected) {
            self.complete.notify_one();
        }
    }
}

impl Gathers {
    fn start(&self) -> Waiting<'_> {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        let complete = Arc::new(Notify::new());
        self.lock().insert(
            key,
            Gather {
                answers: Vec::new(),
                expected: None,
                complete: Arc::clone(&complete),
            },
        );

        Waiting {
            gathers: self,
            key,
            complete,
        }
    }

    /// Records a server's answer. A gather that already ended ignores it.
    fn answer(&self, key: u64, answer: Value) {
        if let Some(gather) = self.lock().get_mut(&key) {
            gather.answers.push(answer);
            gather.settle();
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Gather>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A gather this server started. Dropping it forgets the gather, however it ends.
struct Waiting<'a> {
    gathers: &'a Gathers,
    key: u64,
    complete: Arc<Notify>,
}

impl Waiting<'_> {
    /// Waits for `servers` answers, the number of servers that received the query.
    fn expect(&self, servers: usize) {
        if let Some(gather) = self.gathers.lock().get_mut(&self.key) {
            gather.expected = Some(servers);
            gather.settle();
        }
    }

    /// The answers that arrive before every server answers or [`GATHER_TIMEOUT`] passes.
    async fn answers(self) -> Vec<Value> {
        let _ = tokio::time::timeout(GATHER_TIMEOUT, self.complete.notified()).await;

        self.gathers
            .lock()
            .remove(&self.key)
            .map(|gather| gather.answers)
            .unwrap_or_default()
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.gathers.lock().remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(socket: &str, subscribed_at: u64, user_id: Value) -> Member {
        Member {
            socket: socket.into(),
            subscribed_at,
            user_id,
            user_info: None,
        }
    }

    fn facts(subscriptions: usize, users: &[Value]) -> Facts {
        Facts {
            subscriptions,
            users: users.to_vec(),
            cache: None,
        }
    }

    #[test]
    fn envelopes_are_json_tagged_by_type() {
        let cases = [
            (
                Envelope::Event {
                    app: "app".into(),
                    event: "OrderShipped".into(),
                    data: r#"{"id":1}"#.into(),
                    channels: vec!["orders".into()],
                    except: Some("1.2".into()),
                },
                json!({ "type": "event", "app": "app", "event": "OrderShipped", "data": "{\"id\":1}", "channels": ["orders"], "except": "1.2" }),
            ),
            (
                Envelope::Relay {
                    app: "app".into(),
                    channel: "presence-chat".into(),
                    frame: r#"{"event":"client-typing"}"#.into(),
                    except: None,
                    remember: true,
                },
                json!({ "type": "relay", "app": "app", "channel": "presence-chat", "frame": "{\"event\":\"client-typing\"}", "remember": true }),
            ),
            (
                Envelope::Terminate {
                    app: "app".into(),
                    user_id: "7".into(),
                },
                json!({ "type": "terminate", "app": "app", "user_id": "7" }),
            ),
            (
                Envelope::Query {
                    app: "app".into(),
                    key: 3,
                    node: "ab12".into(),
                    query: Query::Channel {
                        names: vec!["orders".into()],
                        info: Info::parse("user_count,cache"),
                    },
                },
                json!({ "type": "query", "app": "app", "key": 3, "node": "ab12", "query": { "type": "channel", "names": ["orders"], "info": ["user_count", "cache"] } }),
            ),
            (
                Envelope::Query {
                    app: "app".into(),
                    key: 4,
                    node: "ab12".into(),
                    query: Query::Members {
                        channel: "presence-chat".into(),
                        user: Some("7".into()),
                    },
                },
                json!({ "type": "query", "app": "app", "key": 4, "node": "ab12", "query": { "type": "members", "channel": "presence-chat", "user": "7" } }),
            ),
            (
                Envelope::Reply {
                    key: 3,
                    answer: json!(2),
                },
                json!({ "type": "reply", "key": 3, "answer": 2 }),
            ),
        ];

        for (envelope, encoded) in cases {
            assert_eq!(to_value(&envelope), encoded);
            assert_eq!(serde_json::from_value::<Envelope>(encoded).unwrap(), envelope);
        }
        assert_eq!(to_value(&Query::Connections), json!({ "type": "connections" }));
    }

    #[test]
    fn channel_facts_add_up_and_count_each_user_once() {
        let mut cached = facts(1, &[]);
        cached.cache = Some(json!({ "event": "PriceChanged" }));
        let merged = merge_facts(vec![
            BTreeMap::from([
                ("presence-team".to_owned(), facts(2, &[json!(1), json!("2")])),
                ("orders".to_owned(), facts(3, &[])),
            ]),
            BTreeMap::from([
                ("presence-team".to_owned(), facts(1, &[json!("1"), json!(3)])),
                ("cache-prices".to_owned(), cached),
            ]),
        ]);

        let info = Info::parse("occupied,user_count,subscription_count,cache");
        assert_eq!(
            describe("presence-team", merged.get("presence-team"), &info),
            json!({ "occupied": true, "user_count": 3 })
        );
        assert_eq!(
            describe("orders", merged.get("orders"), &info),
            json!({ "occupied": true, "subscription_count": 3 })
        );
        assert_eq!(
            describe("cache-prices", merged.get("cache-prices"), &info),
            json!({ "occupied": true, "subscription_count": 1, "cache": { "event": "PriceChanged" } })
        );
        assert_eq!(
            describe("nobody", merged.get("nobody"), &info),
            json!({ "occupied": false })
        );
        assert_eq!(
            users("presence-team", merged.get("presence-team")),
            Ok(vec![json!(1), json!("2"), json!(3)])
        );
        assert_eq!(users("orders", merged.get("orders")), Err(UsersError::NotPresence));
        assert_eq!(users("presence-gone", None), Err(UsersError::NotFound));
    }

    #[test]
    fn the_roster_lists_each_member_once_by_their_earliest_connection() {
        let mut taylor = member("5.1", 20, json!(1));
        taylor.user_info = Some(json!({ "name": "Taylor" }));
        let presence = Presence::merge(vec![
            Presence {
                members: vec![member("9.9", 30, json!(1)), member("4.4", 10, json!(2))],
                anonymous: false,
            },
            Presence {
                members: vec![taylor],
                anonymous: false,
            },
        ]);

        assert_eq!(
            serde_json::from_str::<Value>(&presence.roster()).unwrap(),
            json!({ "presence": { "count": 2, "ids": [2, 1], "hash": { "2": {}, "1": { "name": "Taylor" } } } })
        );

        let anonymous = Presence::merge(vec![
            presence,
            Presence {
                members: vec![],
                anonymous: true,
            },
        ]);
        assert_eq!(
            serde_json::from_str::<Value>(&anonymous.roster()).unwrap(),
            json!({ "presence": { "count": 0, "ids": [], "hash": {} } })
        );
    }

    #[test]
    fn a_member_is_announced_by_their_earliest_connection() {
        let presence = Presence::merge(vec![
            Presence {
                members: vec![member("2.1", 10, json!(7))],
                anonymous: false,
            },
            Presence {
                members: vec![member("1.1", 10, json!("7")), member("3.1", 5, json!(8))],
                anonymous: false,
            },
        ]);

        // Connections that subscribed in the same millisecond are ordered by socket ID...
        assert!(presence.is_earliest("1.1"));
        assert!(!presence.is_earliest("2.1"));
        assert!(presence.is_earliest("3.1"));
        assert!(presence.is_earliest("6.6"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_gather_completes_on_whichever_of_the_count_and_the_last_answer_comes_last() {
        let gathers = Gathers::default();
        let started = tokio::time::Instant::now();

        let waiting = gathers.start();
        waiting.expect(2);
        gathers.answer(waiting.key, json!(1));
        gathers.answer(waiting.key, json!(2));
        assert_eq!(waiting.answers().await, [json!(1), json!(2)]);

        let waiting = gathers.start();
        gathers.answer(waiting.key, json!(3));
        gathers.answer(waiting.key, json!(4));
        waiting.expect(2);
        assert_eq!(waiting.answers().await, [json!(3), json!(4)]);

        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(gathers.lock().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_gather_settles_for_the_answers_it_has_and_forgets_itself() {
        let gathers = Gathers::default();
        let started = tokio::time::Instant::now();

        let waiting = gathers.start();
        let key = waiting.key;
        waiting.expect(3);
        gathers.answer(key, json!(1));
        assert_eq!(waiting.answers().await, [json!(1)]);
        assert_eq!(started.elapsed(), GATHER_TIMEOUT);
        gathers.answer(key, json!(2));
        assert!(gathers.lock().is_empty());

        drop(gathers.start());
        assert!(gathers.lock().is_empty());
    }
}

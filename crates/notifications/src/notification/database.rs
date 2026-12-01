//! The database channel, which stores notifications in the `notifications` table, and the queries
//! that read them back.

use std::any::Any;
use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{Database, Receives};
use crate::Result;
use crate::db::{self, Builder, Condition, Value, Values, col};
use crate::model::Model;
use crate::str::Uuid;
use crate::time::Timestamp;

/// The table that the database channel writes to.
const TABLE: &str = "notifications";

/// Where a notifiable's database notifications are stored: its morph name and its key.
///
/// Every [model](crate::model::Model) receives database notifications under its morph name, such
/// as `user`, and its key, so a notifiable doesn't implement anything for this channel. The
/// morph name defaults to the struct's name in snake case, and `#[model(morph = "..")]` sets
/// another one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseRoute {
    notifiable_type: String,
    notifiable_id: NotifiableId,
}

/// A notifiable's key, bound as the type of the `notifiable_id` column that `morphs`,
/// `uuid_morphs`, or `ulid_morphs` creates.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum NotifiableId {
    Integer(i64),
    Uuid(Uuid),
    Text(String),
}

impl NotifiableId {
    fn value(&self) -> Value<'static> {
        match self {
            Self::Integer(id) => (*id).into(),
            Self::Uuid(id) => (*id).into(),
            Self::Text(id) => id.clone().into(),
        }
    }
}

impl DatabaseRoute {
    /// The route of this model's notifications.
    pub fn of<M: Model>(model: &M) -> Self {
        let key = M::META.key.get(model);
        if let Some(uuid) = (key as &dyn Any).downcast_ref::<Uuid>() {
            return Self {
                notifiable_type: M::META.morph.to_owned(),
                notifiable_id: NotifiableId::Uuid(*uuid),
            };
        }
        let notifiable_id = match serde_json::to_value(key) {
            Ok(serde_json::Value::Number(number)) => number
                .as_i64()
                .map_or_else(|| NotifiableId::Text(number.to_string()), NotifiableId::Integer),
            Ok(serde_json::Value::String(text)) => NotifiableId::Text(text),
            _ => NotifiableId::Text(key.to_string()),
        };

        Self {
            notifiable_type: M::META.morph.to_owned(),
            notifiable_id,
        }
    }

    /// The condition that a row of the `notifications` table belongs to this notifiable.
    fn condition(&self) -> Condition {
        col("notifiable_type").eq(self.notifiable_type.as_str()) & col("notifiable_id").eq(self.notifiable_id.value())
    }

    /// Add the notifiable's columns to a row.
    fn fill(&self, row: Values) -> Values {
        row.set("notifiable_type", self.notifiable_type.as_str())
            .set("notifiable_id", self.notifiable_id.value())
    }
}

impl fmt::Debug for DatabaseRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id: &dyn fmt::Debug = match &self.notifiable_id {
            NotifiableId::Integer(id) => id,
            NotifiableId::Uuid(id) => id,
            NotifiableId::Text(id) => id,
        };

        f.debug_struct("DatabaseRoute")
            .field("notifiable_type", &self.notifiable_type)
            .field("notifiable_id", id)
            .finish()
    }
}

impl<M: Model> Receives<Database> for M {
    fn route(&self) -> Option<DatabaseRoute> {
        Some(DatabaseRoute::of(self))
    }
}

/// A notification's row for one notifiable, which a `database` method in a
/// [`#[notification]`](macro@crate::notification) impl builds from the data it returns.
///
/// The message gets its ID when it's built, so a queued delivery that runs again doesn't store
/// the notification twice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DatabaseMessage {
    id: Uuid,
    #[serde(rename = "type")]
    kind: String,
    data: serde_json::Value,
}

impl DatabaseMessage {
    #[doc(hidden)]
    pub fn __new(kind: &str, data: &impl Serialize) -> Result<Self> {
        Ok(Self {
            id: crate::str::uuid7(),
            kind: kind.to_owned(),
            data: serde_json::to_value(data)?,
        })
    }

    /// The ID the notification is stored under.
    #[must_use]
    pub const fn id(&self) -> Uuid {
        self.id
    }

    /// The notification's type, its struct's name in snake case, such as `invoice_paid`.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The data that the notification's `database` method returned, as JSON.
    #[must_use]
    pub const fn data(&self) -> &serde_json::Value {
        &self.data
    }

    /// The data, deserialized into `T`.
    ///
    /// # Errors
    ///
    /// Fails when the data doesn't deserialize into `T`.
    pub fn data_as<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(T::deserialize(&self.data)?)
    }
}

/// The data a `database` method in a [`#[notification]`](macro@crate::notification) impl
/// returns for notifiable `N`.
#[doc(hidden)]
pub trait __DatabaseData<N> {
    fn data(&self, notifiable: &N) -> Result<impl Serialize>;
}

#[laravel_rust_queue_macros::notification_channel(name = "laravel.database.deliver.v1")]
impl Database {
    async fn send(route: DatabaseRoute, message: DatabaseMessage) -> Result<()> {
        let now = crate::now().timestamp();
        let row = Values::new()
            .set("id", message.id)
            .set("type", message.kind)
            .set("data", serde_json::to_string(&message.data)?)
            .set("created_at", now)
            .set("updated_at", now);

        // A retried delivery reuses the message's ID, so it inserts nothing...
        db::table(TABLE).insert_or_ignore(route.fill(row)).await?;

        Ok(())
    }
}

/// A notification that the database channel stored, as [`DatabaseNotification::of`] reads it.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64 }
/// use laravel::notification::DatabaseNotification;
///
/// # async fn example(user: User) -> laravel::Result<()> {
/// for notification in DatabaseNotification::of(&user).unread().get().await? {
///     println!("{}: {}", notification.kind, notification.data);
/// }
///
/// DatabaseNotification::of(&user).unread().mark_as_read().await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DatabaseNotification {
    /// The notification's ID.
    pub id: Uuid,
    /// The notification's type, such as `invoice_paid`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The data the notification's `database` method returned.
    pub data: serde_json::Value,
    /// When the notifiable read the notification, or `None` while it's unread.
    pub read_at: Option<Timestamp>,
    /// When the notification was stored.
    pub created_at: Timestamp,
}

/// A row of the `notifications` table, before its data is parsed.
#[derive(db::FromRow)]
struct Row {
    id: Uuid,
    #[db(rename = "type")]
    kind: String,
    data: String,
    read_at: Option<Timestamp>,
    created_at: Timestamp,
}

impl TryFrom<Row> for DatabaseNotification {
    type Error = crate::Error;

    fn try_from(row: Row) -> Result<Self> {
        Ok(Self {
            id: row.id,
            kind: row.kind,
            data: serde_json::from_str(&row.data)?,
            read_at: row.read_at,
            created_at: row.created_at,
        })
    }
}

impl DatabaseNotification {
    /// The notifications stored for this model, newest first.
    pub fn of<M: Model>(notifiable: &M) -> DatabaseNotifications {
        DatabaseNotifications {
            route: DatabaseRoute::of(notifiable),
            read: None,
        }
    }

    /// Whether the notifiable has read the notification.
    #[must_use]
    pub const fn is_read(&self) -> bool {
        self.read_at.is_some()
    }

    /// Whether the notifiable hasn't read the notification yet.
    #[must_use]
    pub const fn is_unread(&self) -> bool {
        self.read_at.is_none()
    }

    /// The data, deserialized into `T`, such as the struct the notification's `database` method
    /// returned.
    ///
    /// # Errors
    ///
    /// Fails when the data doesn't deserialize into `T`.
    pub fn data_as<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(T::deserialize(&self.data)?)
    }

    /// Mark the notification as read now, unless it's read already.
    ///
    /// # Errors
    ///
    /// Fails when the update fails.
    pub async fn mark_as_read(&mut self) -> Result<()> {
        if self.read_at.is_some() {
            return Ok(());
        }
        let now = crate::now().timestamp();
        db::table(TABLE)
            .filter(col("id").eq(self.id))
            .update(Values::new().set("read_at", now).set("updated_at", now))
            .await?;
        self.read_at = Some(now);

        Ok(())
    }

    /// Mark the notification as unread.
    ///
    /// # Errors
    ///
    /// Fails when the update fails.
    pub async fn mark_as_unread(&mut self) -> Result<()> {
        if self.read_at.is_none() {
            return Ok(());
        }
        db::table(TABLE)
            .filter(col("id").eq(self.id))
            .update(
                Values::new()
                    .set("read_at", None::<Timestamp>)
                    .set("updated_at", crate::now().timestamp()),
            )
            .await?;
        self.read_at = None;

        Ok(())
    }

    /// Delete the notification.
    ///
    /// # Errors
    ///
    /// Fails when the delete fails.
    pub async fn delete(self) -> Result<()> {
        db::table(TABLE).filter(col("id").eq(self.id)).delete().await?;

        Ok(())
    }
}

/// The stored notifications of one notifiable, from [`DatabaseNotification::of`].
///
/// Narrow them with [`unread`](Self::unread) or [`read`](Self::read), then read them with
/// [`get`](Self::get), [`count`](Self::count), or [`find`](Self::find), or change them all at once
/// with [`mark_as_read`](Self::mark_as_read), [`mark_as_unread`](Self::mark_as_unread), or
/// [`delete`](Self::delete). For pagination or other clauses, start from [`query`](Self::query).
#[derive(Clone, Debug)]
#[must_use = "the notifications are read only by `get`, `count`, `find`, or another method that runs a query"]
pub struct DatabaseNotifications {
    route: DatabaseRoute,
    read: Option<bool>,
}

impl DatabaseNotifications {
    /// Only the notifications the notifiable hasn't read.
    pub fn unread(mut self) -> Self {
        self.read = Some(false);
        self
    }

    /// Only the notifications the notifiable has read.
    pub fn read(mut self) -> Self {
        self.read = Some(true);
        self
    }

    /// The query builder for these notifications' rows, without an order, for clauses such as
    /// `limit` and pagination.
    ///
    /// Rows map to [`DatabaseNotification`] fields, apart from `data`, which the table stores as
    /// JSON text.
    pub fn query(&self) -> Builder {
        let query = db::table(TABLE).filter(self.route.condition());

        match self.read {
            Some(true) => query.filter(col("read_at").is_not_null()),
            Some(false) => query.filter(col("read_at").is_null()),
            None => query,
        }
    }

    /// The notifications, newest first.
    ///
    /// # Errors
    ///
    /// Fails when the query fails or a row's data isn't JSON.
    pub async fn get(&self) -> Result<Vec<DatabaseNotification>> {
        let rows: Vec<Row> = self.newest_first().get().await?;

        rows.into_iter().map(DatabaseNotification::try_from).collect()
    }

    /// The notification with this ID, or `None` when no notification of this notifiable has it.
    ///
    /// The lookup only finds the notifiable's own notifications, so an ID from a request can't
    /// reach someone else's.
    ///
    /// # Errors
    ///
    /// Fails when the query fails or the row's data isn't JSON.
    pub async fn find(&self, id: Uuid) -> Result<Option<DatabaseNotification>> {
        let row: Option<Row> = self.query().filter(col("id").eq(id)).first().await?;

        row.map(DatabaseNotification::try_from).transpose()
    }

    /// How many notifications there are.
    ///
    /// # Errors
    ///
    /// Fails when the query fails.
    pub async fn count(&self) -> Result<u64> {
        self.query().count().await
    }

    /// Mark the notifications as read now, returning how many were unread.
    ///
    /// # Errors
    ///
    /// Fails when the update fails.
    pub async fn mark_as_read(&self) -> Result<u64> {
        let now = crate::now().timestamp();

        self.query()
            .filter(col("read_at").is_null())
            .update(Values::new().set("read_at", now).set("updated_at", now))
            .await
    }

    /// Mark the notifications as unread, returning how many were read.
    ///
    /// # Errors
    ///
    /// Fails when the update fails.
    pub async fn mark_as_unread(&self) -> Result<u64> {
        self.query()
            .filter(col("read_at").is_not_null())
            .update(
                Values::new()
                    .set("read_at", None::<Timestamp>)
                    .set("updated_at", crate::now().timestamp()),
            )
            .await
    }

    /// Delete the notifications, returning how many there were.
    ///
    /// # Errors
    ///
    /// Fails when the delete fails.
    pub async fn delete(&self) -> Result<u64> {
        self.query().delete().await
    }

    fn newest_first(&self) -> Builder {
        self.query()
            .order_by(col("created_at").desc())
            .order_by(col("id").desc())
    }
}

//! Atomic graveyard archiving (`.trash()`) and restoration for models and model queries.
//!
//! Rather than polluting live tables with nullable `deleted_at` columns—which break `UNIQUE`
//! constraints, bypass foreign key actions, and leak through forgotten global scopes—trashing a
//! record atomically deletes it from its live table (`DELETE ... RETURNING *`) and archives its
//! full row as JSONB in the dedicated `graveyard` table keyed by `batch_id`.

use std::borrow::Borrow;
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::panic::Location;

use futures_util::future::BoxFuture;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use ulid::Ulid;
use uuid::Uuid;

use super::lifecycle::{Restored, Trashed, fire, without_events};
use super::morph::{Morph, MorphType};
use super::query::{__query, key_is, on, query_of};
use super::update::single_table;
use super::{ComparableTo, Model, ModelNotFound};
use crate::Result;
use crate::auth::RememberToken;
use crate::crypt::{Encryptable, Encrypted};
use crate::db::{
    AnyConnection, AnyRow, Builder, Driver, FromRow, IntoExpr, Json, On, Value, Values, Vector, col, values,
};
use crate::hash::PasswordHash;
use crate::numeric::Decimal;

/// The name of the framework's graveyard table.
pub const GRAVEYARD_TABLE: &str = "graveyard";

/// One archived row in the `graveyard` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraveyardEntry {
    /// Auto-incrementing entry ID preserving exact insertion order.
    pub id: i64,
    /// Logical batch identifier (`Uuid` v7 by default) grouping related trashed rows.
    pub batch_id: Uuid,
    /// Name of the live table the row was deleted from, such as `"users"`.
    pub table_name: String,
    /// String form of the row's primary key, such as `"42"` or a UUID.
    pub record_key: String,
    /// Complete JSON object of the deleted database row's columns.
    pub payload: JsonValue,
    /// UTC timestamp when the row was trashed.
    pub trashed_at: Timestamp,
}

impl FromRow for GraveyardEntry {
    fn from_row(row: &AnyRow) -> Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            batch_id: row.try_get("batch_id")?,
            table_name: row.try_get("table_name")?,
            record_key: row.try_get("record_key")?,
            payload: row.try_get::<Json<JsonValue>>("payload")?.0,
            trashed_at: row.try_get("trashed_at")?,
        })
    }
}

impl GraveyardEntry {
    /// Hydrates this archived entry back into an in-memory instance of model `M` without
    /// inserting it into the database.
    ///
    /// # Errors
    ///
    /// Returns an error when `self.table_name` does not match `M::META.table`, when `payload` is
    /// not a JSON object, or when a column cannot be decoded into its field type.
    pub fn into_model<M: Model>(&self) -> Result<M> {
        if self.table_name != M::META.table {
            return Err(crate::error::fail(format!(
                "graveyard entry belongs to table `{}`, expected `{}` for model `{}`",
                self.table_name,
                M::META.table,
                M::META.name
            )));
        }
        let JsonValue::Object(map) = &self.payload else {
            return Err(crate::error::fail(format!(
                "graveyard payload for `{}` key `{}` is not a JSON object",
                M::META.name,
                self.record_key
            )));
        };
        M::__from_graveyard(map)
    }
}

/// Summary of a bulk `.trash()` or `Model::trash_many` operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashBatch {
    /// The `batch_id` grouping every row archived in this operation.
    pub batch_id: Uuid,
    /// The number of live rows deleted and archived into `graveyard`.
    pub count: u64,
}

/// Decodes a model column's Rust value from a `graveyard` JSONB column value.
///
/// Handles both Rust-serialized JSON (`Value::to_json`) and PostgreSQL's native `to_jsonb(row.*)`
/// representations (such as `timestamp without time zone` strings without `Z`, `bytea` `\x...` hex
/// strings, and `pgvector` text literals).
#[doc(hidden)]
pub trait __FromGraveyard: Sized {
    /// Whether missing keys or JSON `null` decode as `None`.
    const OPTIONAL: bool = false;

    /// Decodes a non-null JSON value, or `JsonValue::Null` when `OPTIONAL` is `true`.
    fn from_graveyard(value: &JsonValue) -> Result<Self>;
}

/// Reads column `name` from a `graveyard` JSON map into `T`.
#[doc(hidden)]
pub fn __decode_graveyard_field<T: __FromGraveyard>(map: &Map<String, JsonValue>, name: &str) -> Result<T> {
    let value = map.get(name).unwrap_or(&JsonValue::Null);
    if value.is_null() && !T::OPTIONAL {
        return Err(crate::error::fail(format!(
            "graveyard payload column `{name}` is null or missing"
        )));
    }
    T::from_graveyard(value)
        .map_err(|error| crate::error::fail(format!("failed to decode graveyard column `{name}`: {error}")))
}

impl<T: __FromGraveyard> __FromGraveyard for Option<T> {
    const OPTIONAL: bool = true;

    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        if value.is_null() {
            return Ok(None);
        }
        T::from_graveyard(value).map(Some)
    }
}

impl __FromGraveyard for bool {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        match value {
            JsonValue::Bool(flag) => Ok(*flag),
            JsonValue::Number(num) if num.as_i64() == Some(1) => Ok(true),
            JsonValue::Number(num) if num.as_i64() == Some(0) => Ok(false),
            _ => Ok(serde_json::from_value(value.clone())?),
        }
    }
}

macro_rules! serde_from_graveyard {
    ($($ty:ty),* $(,)?) => { $(
        impl __FromGraveyard for $ty {
            fn from_graveyard(value: &JsonValue) -> Result<Self> {
                Ok(serde_json::from_value(value.clone())?)
            }
        }
    )* };
}

serde_from_graveyard!(
    i8, i16, i32, i64, u8, u16, u32, u64, usize, f32, f64, String, Date, Time, Uuid, Ulid, IpAddr, Ipv4Addr, Ipv6Addr,
);

impl __FromGraveyard for Vec<u8> {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        // PostgreSQL `to_jsonb(bytea)` encodes binary columns as `\xdeadbeef`.
        if let JsonValue::String(text) = value
            && let Some(hex_digits) = text.strip_prefix("\\x")
        {
            return Ok(hex::decode(hex_digits)?);
        }
        Ok(serde_json::from_value(value.clone())?)
    }
}

impl __FromGraveyard for Decimal {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        match value {
            JsonValue::String(text) => Ok(text.parse()?),
            JsonValue::Number(number) => Ok(number.to_string().parse()?),
            _ => Ok(serde_json::from_value(value.clone())?),
        }
    }
}

impl __FromGraveyard for DateTime {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        if let JsonValue::String(text) = value {
            let normalized = text.replace(' ', "T");
            if let Ok(dt) = normalized.parse::<DateTime>() {
                return Ok(dt);
            }
            if let Ok(ts) = normalized.parse::<Timestamp>() {
                return Ok(Offset::UTC.to_datetime(ts));
            }
        }
        Ok(serde_json::from_value(value.clone())?)
    }
}

impl __FromGraveyard for Timestamp {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        if let JsonValue::String(text) = value {
            let normalized = text.replace(' ', "T");
            if let Ok(ts) = normalized.parse::<Timestamp>() {
                return Ok(ts);
            }
            // PostgreSQL `timestamp without time zone` in `to_jsonb` omits `Z` and stores UTC.
            let dt: DateTime = normalized.parse()?;
            return Ok(Offset::UTC.to_timestamp(dt)?);
        }
        Ok(serde_json::from_value(value.clone())?)
    }
}

impl __FromGraveyard for JsonValue {
    const OPTIONAL: bool = true;

    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        Ok(value.clone())
    }
}

impl<T: DeserializeOwned> __FromGraveyard for Json<T> {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        Ok(Json(serde_json::from_value(value.clone())?))
    }
}

impl __FromGraveyard for Vector {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        let components: Vec<f32> = match value {
            JsonValue::String(text) => serde_json::from_str(text)?,
            other => serde_json::from_value(other.clone())?,
        };
        Ok(components.into())
    }
}

impl<T: Encryptable> __FromGraveyard for Encrypted<T> {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        let ciphertext: String = serde_json::from_value(value.clone())?;
        Self::__from_ciphertext(ciphertext)
    }
}

impl __FromGraveyard for PasswordHash {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        let hash: String = serde_json::from_value(value.clone())?;
        Ok(Self(hash))
    }
}

impl __FromGraveyard for RememberToken {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        let token: String = serde_json::from_value(value.clone())?;
        Ok(Self::from(token))
    }
}

impl<E: Morph> __FromGraveyard for MorphType<E> {
    fn from_graveyard(value: &JsonValue) -> Result<Self> {
        let name: String = serde_json::from_value(value.clone())?;
        Self::parse(&name).ok_or_else(|| crate::error::fail(format!("unknown morph type `{name}`")))
    }
}

/// Serializes every database column of `model` (including `#[serde(skip)]` secrets and ciphertexts)
/// into a JSON object matching the live table's columns.
fn model_payload<M: Model>(model: &M) -> Result<JsonValue> {
    let mut map = Map::with_capacity(M::META.columns.len());
    for field in M::META.columns {
        map.insert(field.name.to_owned(), (field.value)(model).to_json()?);
    }
    Ok(JsonValue::Object(map))
}

/// Extracts every column of `model` as `Values` for re-inserting into its live table.
fn model_values<M: Model>(model: &M) -> Values {
    M::META.columns.iter().fold(Values::new(), |values, field| {
        values.set(field.name, (field.value)(model).into_owned())
    })
}

/// Inserts archived entries into the `graveyard` table on `connection`.
async fn insert_graveyard_rows(
    connection: &AnyConnection,
    batch_id: Uuid,
    table_name: &str,
    trashed_at: Timestamp,
    records: Vec<(String, JsonValue)>,
    location: &'static Location<'static>,
) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let rows: Vec<Values> = records
        .into_iter()
        .map(|(record_key, payload)| {
            values! {
                batch_id: batch_id,
                table_name: table_name,
                record_key: record_key,
                payload: Value::json(payload),
                trashed_at: trashed_at,
            }
        })
        .collect();
    connection
        .table(GRAVEYARD_TABLE)
        .called_at(location)
        .insert(rows)
        .await?;
    Ok(())
}

/// A pending `.trash()` call on a single model instance.
///
/// Await it to atomically `DELETE ... RETURNING *` the model's row into the `graveyard` table and
/// return the `batch_id` (`Uuid`). Chain [`batch`](Self::batch) to attach the row to an existing
/// batch, or [`quietly`](Self::quietly) to mute the [`Trashed`] event while still running
/// [`Hooks::trashing`](super::Hooks::trashing).
#[must_use = "a trash operation does nothing until it's awaited"]
pub struct TrashBuilder<M: Model> {
    model: M,
    batch_id: Option<Uuid>,
    quietly: bool,
    location: &'static Location<'static>,
}

impl<M: Model> TrashBuilder<M> {
    #[doc(hidden)]
    #[track_caller]
    pub fn __new(model: M) -> Self {
        Self {
            model,
            batch_id: None,
            quietly: false,
            location: Location::caller(),
        }
    }

    /// Archive this model under the given `batch_id` instead of generating a new UUIDv7.
    pub fn batch(mut self, batch_id: Uuid) -> Self {
        self.batch_id = Some(batch_id);
        self
    }

    /// Run without dispatching [`Trashed`]. [`Hooks::trashing`](super::Hooks::trashing) still runs.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }
}

impl<M: Model> std::fmt::Debug for TrashBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrashBuilder")
            .field("model", &M::META.name)
            .field("batch_id", &self.batch_id)
            .field("quietly", &self.quietly)
            .finish()
    }
}

impl<M: Model> IntoFuture for TrashBuilder<M> {
    type Output = Result<Uuid>;
    type IntoFuture = BoxFuture<'static, Result<Uuid>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            model,
            batch_id,
            quietly,
            location,
        } = self;
        let batch_id = batch_id.unwrap_or_else(crate::str::uuid7);
        let work = trash_one(model, batch_id, location);
        if quietly {
            Box::pin(without_events(work))
        } else {
            Box::pin(work)
        }
    }
}

async fn trash_one<M: Model>(model: M, batch_id: Uuid, location: &'static Location<'static>) -> Result<Uuid> {
    model.trashing().await?;
    let key = M::META.key.get(&model).clone();
    let query = query_of(&model).called_at(location).filter(key_is::<M>(key.clone()));
    let connection = query.on.connection()?;
    let precision = connection.configuration().time_precision;
    let trashed_at = crate::db::truncate_timestamp(crate::now().timestamp(), precision);

    let archived_model: M =
        match connection.driver() {
            Driver::Postgres => {
                let (row, reader) = query
                    .model_rows()
                    .trash_returning_pg(batch_id, M::META.table, M::META.key.name(), trashed_at)
                    .await?
                    .ok_or_else(|| crate::Error::from(ModelNotFound::new::<M>(&key)).at(location))?;
                reader.read(&row)?
            }
            Driver::Sqlite | Driver::MariaDb => {
                let query_rows = query.model_rows();
                let key_for_err = key.clone();
                connection
                    .transaction(async move |_| {
                        let (mut rows, reader) = query_rows.delete_returning_rows().await?;
                        let row = rows
                            .pop()
                            .ok_or_else(|| crate::Error::from(ModelNotFound::new::<M>(&key_for_err)).at(location))?;
                        let live: M = reader.read(&row)?;
                        let record_key = M::META.key.get(&live).to_string();
                        let payload = model_payload(&live)?;
                        let conn = query_rows.on.connection()?;
                        insert_graveyard_rows(
                            &conn,
                            batch_id,
                            M::META.table,
                            trashed_at,
                            vec![(record_key, payload)],
                            location,
                        )
                        .await?;
                        Ok(live)
                    })
                    .await?
            }
            Driver::MySql => {
                let query_rows = query.model_rows();
                let key_for_err = key.clone();
                connection
                    .transaction(async move |_| {
                        let (row, reader) =
                            query_rows.clone().lock_for_update().first_row().await?.ok_or_else(|| {
                                crate::Error::from(ModelNotFound::new::<M>(&key_for_err)).at(location)
                            })?;
                        let live: M = reader.read(&row)?;
                        let record_key = M::META.key.get(&live).to_string();
                        let payload = model_payload(&live)?;
                        let conn = query_rows.on.connection()?;
                        insert_graveyard_rows(
                            &conn,
                            batch_id,
                            M::META.table,
                            trashed_at,
                            vec![(record_key, payload)],
                            location,
                        )
                        .await?;
                        query_rows.delete_rows().await?;
                        Ok(live)
                    })
                    .await?
            }
        };

    fire(Trashed {
        model: archived_model,
        batch_id,
    })
    .await?;

    Ok(batch_id)
}

/// A pending `Model::trash_many(keys)` operation, which loads each matching model, runs its
/// [`Hooks::trashing`](super::Hooks::trashing) hook, archives all of them atomically in one
/// transaction under a shared `batch_id`, and dispatches [`Trashed`] for each model.
#[must_use = "a trash_many operation does nothing until it's awaited"]
pub struct TrashManyBuilder<M: Model> {
    keys: Vec<crate::db::Expr>,
    batch_id: Option<Uuid>,
    quietly: bool,
    location: &'static Location<'static>,
    _model: PhantomData<fn() -> M>,
}

impl<M: Model> TrashManyBuilder<M> {
    #[doc(hidden)]
    #[track_caller]
    pub fn __new<K: IntoIterator<Item: Borrow<M::Key> + IntoExpr>>(keys: K) -> Self {
        Self {
            keys: keys.into_iter().map(IntoExpr::into_expr).collect(),
            batch_id: None,
            quietly: false,
            location: Location::caller(),
            _model: PhantomData,
        }
    }

    /// Archive every matching model under `batch_id` instead of generating a new UUIDv7.
    pub fn batch(mut self, batch_id: Uuid) -> Self {
        self.batch_id = Some(batch_id);
        self
    }

    /// Run without dispatching [`Trashed`] events. Hooks still run.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }
}

impl<M: Model> std::fmt::Debug for TrashManyBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrashManyBuilder")
            .field("model", &M::META.name)
            .field("keys", &self.keys.len())
            .field("batch_id", &self.batch_id)
            .field("quietly", &self.quietly)
            .finish()
    }
}

impl<M: Model> IntoFuture for TrashManyBuilder<M> {
    type Output = Result<TrashBatch>;
    type IntoFuture = BoxFuture<'static, Result<TrashBatch>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            keys,
            batch_id,
            quietly,
            location,
            ..
        } = self;
        let batch_id = batch_id.unwrap_or_else(crate::str::uuid7);
        let work = async move {
            if keys.is_empty() {
                return Ok(TrashBatch { batch_id, count: 0 });
            }
            let connection = on::<M>().connection()?;
            let count = connection
                .transaction(async move |_| {
                    let models = __query::<M>()
                        .called_at(location)
                        .use_write_connection()
                        .filter(M::META.key.expr().is_in(keys))
                        .get()
                        .await?;
                    let mut count = 0;
                    for model in models {
                        trash_one(model, batch_id, location).await?;
                        count += 1;
                    }
                    Ok(count)
                })
                .await?;
            Ok(TrashBatch { batch_id, count })
        };
        if quietly {
            Box::pin(without_events(work))
        } else {
            Box::pin(work)
        }
    }
}

/// A pending bulk `.trash()` call on a model query [`Builder<M>`].
///
/// Like [`Builder::delete`], bulk query trashing skips model hooks and events, supports joins,
/// `order_by`, `limit`, and `offset`, and moves every matching row into `graveyard` under a single
/// `batch_id`.
#[must_use = "a query trash operation does nothing until it's awaited"]
pub struct QueryTrashBuilder<M: Model> {
    query: Builder<M>,
    batch_id: Option<Uuid>,
    location: &'static Location<'static>,
}

impl<M: Model> QueryTrashBuilder<M> {
    pub(super) fn new(query: Builder<M>, location: &'static Location<'static>) -> Self {
        Self {
            query,
            batch_id: None,
            location,
        }
    }

    /// Archive every matching row under `batch_id` instead of generating a new UUIDv7.
    pub fn batch(mut self, batch_id: Uuid) -> Self {
        self.batch_id = Some(batch_id);
        self
    }
}

impl<M: Model> std::fmt::Debug for QueryTrashBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QueryTrashBuilder")
            .field("model", &M::META.name)
            .field("batch_id", &self.batch_id)
            .finish()
    }
}

impl<M: Model> IntoFuture for QueryTrashBuilder<M> {
    type Output = Result<TrashBatch>;
    type IntoFuture = BoxFuture<'static, Result<TrashBatch>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            query,
            batch_id,
            location,
        } = self;
        let batch_id = batch_id.unwrap_or_else(crate::str::uuid7);
        let query = single_table(query.called_at(location));
        Box::pin(async move {
            let connection = query.on.connection()?;
            let precision = connection.configuration().time_precision;
            let trashed_at = crate::db::truncate_timestamp(crate::now().timestamp(), precision);

            let count = match connection.driver() {
                Driver::Postgres => {
                    query
                        .retyped::<()>()
                        .trash_rows_pg(batch_id, M::META.table, M::META.key.name(), trashed_at)
                        .await?
                }
                Driver::Sqlite | Driver::MariaDb => {
                    let rows_query = query.model_rows();
                    connection
                        .transaction(async move |_| {
                            let (rows, reader) = rows_query.delete_returning_rows().await?;
                            if rows.is_empty() {
                                return Ok(0);
                            }
                            let mut records = Vec::with_capacity(rows.len());
                            for row in &rows {
                                let model: M = reader.read(row)?;
                                let record_key = M::META.key.get(&model).to_string();
                                records.push((record_key, model_payload(&model)?));
                            }
                            let count = records.len() as u64;
                            let conn = rows_query.on.connection()?;
                            insert_graveyard_rows(&conn, batch_id, M::META.table, trashed_at, records, location)
                                .await?;
                            Ok(count)
                        })
                        .await?
                }
                Driver::MySql => {
                    let rows_query = query.model_rows();
                    connection
                        .transaction(async move |_| {
                            let (rows, reader) = rows_query.clone().lock_for_update().rows().await?;
                            if rows.is_empty() {
                                return Ok(0);
                            }
                            let mut keys = Vec::with_capacity(rows.len());
                            let mut records = Vec::with_capacity(rows.len());
                            for row in &rows {
                                let model: M = reader.read(row)?;
                                let key = M::META.key.get(&model).clone();
                                keys.push(key.clone().into_expr());
                                records.push((key.to_string(), model_payload(&model)?));
                            }
                            let count = records.len() as u64;
                            let conn = rows_query.on.connection()?;
                            insert_graveyard_rows(&conn, batch_id, M::META.table, trashed_at, records, location)
                                .await?;
                            conn.table(M::META.table)
                                .called_at(location)
                                .filter(col(M::META.key.name()).is_in(keys))
                                .delete()
                                .await?;
                            Ok(count)
                        })
                        .await?
                }
            };

            Ok(TrashBatch { batch_id, count })
        })
    }
}

impl<M: Model> Builder<M> {
    /// Atomically deletes every row that this query matches from its live table and archives the
    /// deleted rows as JSONB in the `graveyard` table under a single `batch_id`.
    ///
    /// Like [`Builder::delete`], this runs no model hooks or events, and handles joins,
    /// `order_by`, `limit`, and `offset` by selecting matching keys first.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub votes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let batch = Post::query().filter(Post::votes.lt(-10)).trash().await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn trash(&self) -> QueryTrashBuilder<M> {
        QueryTrashBuilder::new(self.clone(), self.call_site())
    }
}

/// Queries archived [`GraveyardEntry`] rows for a specific model `M` on `M`'s connection.
#[derive(Clone, Debug)]
pub struct GraveyardQuery<M: Model> {
    on: On,
    batch_id: Option<Uuid>,
    record_key: Option<String>,
    location: &'static Location<'static>,
    _model: PhantomData<fn() -> M>,
}

impl<M: Model> GraveyardQuery<M> {
    #[doc(hidden)]
    #[track_caller]
    pub fn __new() -> Self {
        Self {
            on: on::<M>(),
            batch_id: None,
            record_key: None,
            location: Location::caller(),
            _model: PhantomData,
        }
    }

    /// Filter archived rows to a specific `batch_id`.
    #[must_use]
    pub fn batch(mut self, batch_id: Uuid) -> Self {
        self.batch_id = Some(batch_id);
        self
    }

    /// Filter archived rows to a specific primary `key`.
    #[must_use]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass keys by value or reference, matching `find`"
    )]
    pub fn key<K: ComparableTo<M::Key> + ToString>(mut self, key: K) -> Self {
        self.record_key = Some(key.to_string());
        self
    }

    /// Query on a named connection instead of the model's default connection.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.on = On::Named(name.into());
        self
    }

    fn builder(&self) -> Result<Builder> {
        let connection = self.on.connection()?;
        let mut query = connection
            .table(GRAVEYARD_TABLE)
            .called_at(self.location)
            .filter(col("table_name").eq(M::META.table));
        if let Some(batch_id) = self.batch_id {
            query = query.filter(col("batch_id").eq(batch_id));
        }
        if let Some(record_key) = &self.record_key {
            query = query.filter(col("record_key").eq(record_key.as_str()));
        }
        Ok(query)
    }

    /// Returns every matching [`GraveyardEntry`], ordered from oldest to newest (`id ASC`).
    ///
    /// # Errors
    ///
    /// Returns an error when the connection cannot be resolved or the query fails.
    pub async fn get(&self) -> Result<Vec<GraveyardEntry>> {
        self.builder()?.order_by(col("id").asc()).get().await
    }

    /// Hydrates every matching archived entry into `M` without restoring it to the live table.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails or an archived payload cannot be decoded into `M`.
    pub async fn models(&self) -> Result<Vec<M>> {
        let entries = self.get().await?;
        entries.iter().map(GraveyardEntry::into_model::<M>).collect()
    }

    /// Counts matching archived entries in `graveyard`.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection cannot be resolved or the query fails.
    pub async fn count(&self) -> Result<u64> {
        self.builder()?.count().await
    }

    /// Returns whether any matching archived entry exists in `graveyard`.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection cannot be resolved or the query fails.
    pub async fn exists(&self) -> Result<bool> {
        self.builder()?.exists().await
    }
}

/// Inserts a hydrated model back into its live table and returns the stored model.
async fn reinsert_model<M: Model>(
    connection: &AnyConnection,
    on: &On,
    model: &M,
    location: &'static Location<'static>,
) -> Result<M> {
    let values = model_values(model);
    let mut query = __query::<M>().called_at(location);
    query.on = on.clone();
    let rows = query.model_rows();
    if connection.driver().returns_inserted_rows() {
        let (row, reader) = rows.insert_returning(&values).await?;
        return reader.read(&row);
    }
    rows.insert(values).await?;
    let key = M::META.key.get(model).clone();
    let (row, reader) = rows
        .use_write_connection()
        .filter(M::META.key.expr().eq(key))
        .first_row()
        .await?
        .ok_or_else(|| {
            crate::error::fail(format!("can't read the restored `{}` back by its key", M::META.name)).at(location)
        })?;
    reader.read(&row)
}

/// Restores a list of [`GraveyardEntry`] rows in a transaction, deleting them from `graveyard` and
/// re-inserting each into `M`'s live table.
async fn restore_entries<M: Model>(
    connection: &AnyConnection,
    on: &On,
    entries: Vec<GraveyardEntry>,
    location: &'static Location<'static>,
) -> Result<Vec<(M, Uuid)>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let mut restored = Vec::with_capacity(entries.len());
    let ids: Vec<i64> = entries.iter().map(|entry| entry.id).collect();
    for entry in entries {
        let mut model = entry.into_model::<M>().map_err(|error| error.at(location))?;
        model.restoring().await?;
        let inserted = reinsert_model(connection, on, &model, location).await?;
        restored.push((inserted, entry.batch_id));
    }
    connection
        .table(GRAVEYARD_TABLE)
        .called_at(location)
        .filter(col("id").is_in(ids))
        .delete()
        .await?;
    Ok(restored)
}

/// A pending `Model::restore_batch(batch_id)` call.
#[must_use = "a restore_batch operation does nothing until it's awaited"]
pub struct RestoreBatchBuilder<M: Model> {
    batch_id: Uuid,
    on: On,
    quietly: bool,
    location: &'static Location<'static>,
    _model: PhantomData<fn() -> M>,
}

impl<M: Model> RestoreBatchBuilder<M> {
    #[doc(hidden)]
    #[track_caller]
    pub fn __new(batch_id: Uuid) -> Self {
        Self {
            batch_id,
            on: on::<M>(),
            quietly: false,
            location: Location::caller(),
            _model: PhantomData,
        }
    }

    /// Run on a named connection instead of the model's default connection.
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.on = On::Named(name.into());
        self
    }

    /// Restore without dispatching [`Restored`] events. [`Hooks::restoring`](super::Hooks::restoring)
    /// still runs.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }
}

impl<M: Model> std::fmt::Debug for RestoreBatchBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RestoreBatchBuilder")
            .field("model", &M::META.name)
            .field("batch_id", &self.batch_id)
            .field("quietly", &self.quietly)
            .finish()
    }
}

impl<M: Model> IntoFuture for RestoreBatchBuilder<M> {
    type Output = Result<Vec<M>>;
    type IntoFuture = BoxFuture<'static, Result<Vec<M>>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            batch_id,
            on,
            quietly,
            location,
            ..
        } = self;
        let work = async move {
            let connection = on.connection()?;
            let conn = connection.clone();
            let pairs = connection
                .transaction(async move |_| {
                    let entries: Vec<GraveyardEntry> = conn
                        .table(GRAVEYARD_TABLE)
                        .called_at(location)
                        .filter(col("batch_id").eq(batch_id) & col("table_name").eq(M::META.table))
                        .order_by(col("id").asc())
                        .lock_for_update()
                        .get()
                        .await?;
                    restore_entries::<M>(&conn, &on, entries, location).await
                })
                .await?;
            let mut models = Vec::with_capacity(pairs.len());
            for (model, batch) in pairs {
                fire(Restored {
                    model: model.clone(),
                    batch_id: batch,
                })
                .await?;
                models.push(model);
            }
            Ok(models)
        };
        if quietly {
            Box::pin(without_events(work))
        } else {
            Box::pin(work)
        }
    }
}

/// A pending `Model::restore_key(key)` call, which restores the most recently trashed row of `M`
/// with the given primary key.
#[must_use = "a restore_key operation does nothing until it's awaited"]
pub struct RestoreKeyBuilder<M: Model> {
    record_key: String,
    on: On,
    quietly: bool,
    location: &'static Location<'static>,
    _model: PhantomData<fn() -> M>,
}

impl<M: Model> RestoreKeyBuilder<M> {
    #[doc(hidden)]
    #[track_caller]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass keys by value or reference, matching `find`"
    )]
    pub fn __new<K: ComparableTo<M::Key> + ToString>(key: K) -> Self {
        Self {
            record_key: key.to_string(),
            on: on::<M>(),
            quietly: false,
            location: Location::caller(),
            _model: PhantomData,
        }
    }

    /// Run on a named connection instead of the model's default connection.
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.on = On::Named(name.into());
        self
    }

    /// Restore without dispatching [`Restored`]. [`Hooks::restoring`](super::Hooks::restoring)
    /// still runs.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }
}

impl<M: Model> std::fmt::Debug for RestoreKeyBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RestoreKeyBuilder")
            .field("model", &M::META.name)
            .field("record_key", &self.record_key)
            .field("quietly", &self.quietly)
            .finish()
    }
}

impl<M: Model> IntoFuture for RestoreKeyBuilder<M> {
    type Output = Result<Option<M>>;
    type IntoFuture = BoxFuture<'static, Result<Option<M>>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            record_key,
            on,
            quietly,
            location,
            ..
        } = self;
        let work = async move {
            let connection = on.connection()?;
            let conn = connection.clone();
            let mut pairs = connection
                .transaction(async move |_| {
                    let entry: Option<GraveyardEntry> = conn
                        .table(GRAVEYARD_TABLE)
                        .called_at(location)
                        .filter(col("table_name").eq(M::META.table) & col("record_key").eq(record_key.as_str()))
                        .order_by(col("id").desc())
                        .lock_for_update()
                        .first()
                        .await?;
                    restore_entries::<M>(&conn, &on, entry.into_iter().collect(), location).await
                })
                .await?;
            let Some((model, batch_id)) = pairs.pop() else {
                return Ok(None);
            };
            fire(Restored {
                model: model.clone(),
                batch_id,
            })
            .await?;
            Ok(Some(model))
        };
        if quietly {
            Box::pin(without_events(work))
        } else {
            Box::pin(work)
        }
    }
}

/// Permanently deletes archived `graveyard` entries for model `M` in `batch_id`.
#[doc(hidden)]
#[track_caller]
pub fn __purge_batch<M: Model>(batch_id: Uuid) -> impl Future<Output = Result<u64>> + Send {
    let location = Location::caller();
    async move {
        let connection = on::<M>().connection()?;
        connection
            .table(GRAVEYARD_TABLE)
            .called_at(location)
            .filter(col("batch_id").eq(batch_id) & col("table_name").eq(M::META.table))
            .delete()
            .await
    }
}

/// Permanently deletes all `graveyard` entries across every table whose `trashed_at` timestamp is
/// strictly before `cutoff` on the default connection.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::time::ToSpan;
///
/// let purged = laravel::model::purge_graveyard_before(laravel::now().timestamp() - 30.days()).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Returns an error when the default connection cannot be resolved or the delete query fails.
#[track_caller]
pub fn purge_graveyard_before(cutoff: impl Into<Value<'static>>) -> impl Future<Output = Result<u64>> + Send {
    let location = Location::caller();
    let cutoff: Value<'static> = cutoff.into();
    async move {
        let connection = crate::db::default_connection()?;
        connection
            .table(GRAVEYARD_TABLE)
            .called_at(location)
            .filter(col("trashed_at").lt(cutoff))
            .delete()
            .await
    }
}

//! Models on the queue: a model field stored as its key, and the model events that queued
//! listeners take.

use std::collections::{HashMap, HashSet};

use futures_util::future::BoxFuture;
use serde_json::json;

use super::{__query, Changes, Created, Deleted, Model, Updated};
use crate::Result;
use crate::queue::__queueable::{
    self as queueable, __undecodable, DefaultKind, Field, Fields, Group, ModelField, ModelKind, ModelRows, Pending,
};
use crate::queue::{MissingModels, Queueable};

/// The keys of model `M` that a restore needs, and the rows it read for them. A `required` key
/// belongs to a bare or `Option` field, so its missing row fails the restore. A key only `Vec`
/// fields hold may be missing: those fields leave it out.
struct Rows<M: Model> {
    required: Vec<M::Key>,
    optional: Vec<M::Key>,
    found: HashMap<M::Key, M>,
}

impl<M: Model> Default for Rows<M> {
    fn default() -> Self {
        Self {
            required: Vec::new(),
            optional: Vec::new(),
            found: HashMap::new(),
        }
    }
}

impl<M: Model> Rows<M> {
    fn get(&self, key: &M::Key) -> M {
        self.found
            .get(key)
            .cloned()
            .expect("the rows hold every key a model field decoded")
    }
}

impl<M: Model> Group for Rows<M> {
    fn load(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let keys: HashSet<_> = self.required.iter().chain(&self.optional).cloned().collect();
            let models = __query::<M>().use_write_connection().find_many(keys).await?;
            self.found = models
                .into_iter()
                .map(|model| (M::META.key.get(&model).clone(), model))
                .collect();

            let mut missing: Vec<String> = self
                .required
                .iter()
                .filter(|key| !self.found.contains_key(key))
                .map(ToString::to_string)
                .collect();
            missing.sort_unstable();
            missing.dedup();
            if missing.is_empty() {
                return Ok(());
            }

            Err(MissingModels::new(M::META.name, missing).into())
        })
    }
}

fn key<M: Model>(model: &M, name: &str) -> Result<serde_json::Value> {
    serde_json::to_value(M::META.key.get(model)).map_err(|error| __undecodable(format!("field `{name}`: {error}")))
}

fn parse<T: serde::de::DeserializeOwned>(stored: Option<serde_json::Value>, name: &str) -> Result<T> {
    let stored = stored.ok_or_else(|| __undecodable(format!("missing field `{name}`")))?;

    serde_json::from_value(stored).map_err(|error| __undecodable(format!("field `{name}`: {error}")))
}

/// Record `models` without their relationships, as a queue fake reads them back.
fn record<'a, M: Model>(rows: &mut ModelRows, models: impl IntoIterator<Item = &'a M>) {
    let rows = rows.group::<Rows<M>>();
    for model in models {
        rows.found
            .insert(M::META.key.get(model).clone(), model.__without_relations());
    }
}

fn require<M: Model>(rows: &mut ModelRows, keys: impl IntoIterator<Item = M::Key>) {
    rows.group::<Rows<M>>().required.extend(keys);
}

impl<M: Model> ModelField<M> for Field<M> {
    fn store(&self, model: &M, name: &str, rows: &mut ModelRows) -> Result<serde_json::Value> {
        record(rows, [model]);
        key(model, name)
    }

    fn collect(&self, stored: Option<serde_json::Value>, name: &str, rows: &mut ModelRows) -> Result<Pending<M>> {
        let key: M::Key = parse(stored, name)?;
        require::<M>(rows, [key.clone()]);

        Ok(Pending::models(move |rows| rows.loaded::<Rows<M>>().get(&key)))
    }
}

impl<M: Model> ModelField<Option<M>> for Field<Option<M>> {
    fn store(&self, model: &Option<M>, name: &str, rows: &mut ModelRows) -> Result<serde_json::Value> {
        record(rows, model);
        model
            .as_ref()
            .map_or(Ok(serde_json::Value::Null), |model| key(model, name))
    }

    fn collect(
        &self,
        stored: Option<serde_json::Value>,
        name: &str,
        rows: &mut ModelRows,
    ) -> Result<Pending<Option<M>>> {
        let key: Option<M::Key> = parse(Some(stored.unwrap_or_default()), name)?;
        require::<M>(rows, key.clone());

        Ok(Pending::models(move |rows| {
            key.map(|key| rows.loaded::<Rows<M>>().get(&key))
        }))
    }
}

impl<M: Model> ModelField<Vec<M>> for Field<Vec<M>> {
    fn store(&self, models: &Vec<M>, name: &str, rows: &mut ModelRows) -> Result<serde_json::Value> {
        record(rows, models);
        models
            .iter()
            .map(|model| key(model, name))
            .collect::<Result<_>>()
            .map(serde_json::Value::Array)
    }

    fn collect(&self, stored: Option<serde_json::Value>, name: &str, rows: &mut ModelRows) -> Result<Pending<Vec<M>>> {
        let keys: Vec<M::Key> = parse(stored, name)?;
        rows.group::<Rows<M>>().optional.extend(keys.clone());

        Ok(Pending::models(move |rows| {
            let rows = rows.loaded::<Rows<M>>();
            keys.iter().filter_map(|key| rows.found.get(key).cloned()).collect()
        }))
    }
}

impl<M: Model> DefaultKind<Option<M>> for ModelKind {
    fn default_value(self) -> Option<M> {
        None
    }
}

impl<M: Model> DefaultKind<Vec<M>> for ModelKind {
    fn default_value(self) -> Vec<M> {
        Vec::new()
    }
}

/// Stored as `{"model": 42}`, and restored by reading the row again.
impl<M: Model> Queueable for Created<M> {
    fn __store(&self, rows: &mut ModelRows) -> Result<serde_json::Value> {
        record(rows, [&self.model]);
        Ok(json!({ "model": key(&self.model, "model")? }))
    }

    fn __assemble(stored: serde_json::Value, rows: &ModelRows) -> Result<Self> {
        queueable::__assemble(stored, created::<M>, rows)
    }

    async fn __restore(stored: serde_json::Value) -> Result<Self> {
        queueable::__restore(stored, created::<M>).await
    }
}

fn created<M: Model>(stored: serde_json::Value, rows: &mut ModelRows) -> Result<Pending<Created<M>>> {
    let model = Field::<M>::new().collect(Fields::object(stored)?.take("model"), "model", rows)?;

    Ok(model.map(|model| Created { model }))
}

/// Stored as `{"model": 42, "changes": ["email", "updated_at"]}`, with the names of the changed
/// columns but not their values. The worker reads the row again.
impl<M: Model> Queueable for Updated<M> {
    fn __store(&self, rows: &mut ModelRows) -> Result<serde_json::Value> {
        record(rows, [&self.model]);
        let columns: Vec<_> = self.changes.columns().collect();

        Ok(json!({ "model": key(&self.model, "model")?, "changes": columns }))
    }

    fn __assemble(stored: serde_json::Value, rows: &ModelRows) -> Result<Self> {
        queueable::__assemble(stored, updated::<M>, rows)
    }

    async fn __restore(stored: serde_json::Value) -> Result<Self> {
        queueable::__restore(stored, updated::<M>).await
    }
}

fn updated<M: Model>(stored: serde_json::Value, rows: &mut ModelRows) -> Result<Pending<Updated<M>>> {
    let mut fields = Fields::object(stored)?;
    let changes = Changes::columns_only(columns::<M>(parse(fields.take("changes"), "changes")?)?);
    let model = Field::<M>::new().collect(fields.take("model"), "model", rows)?;

    Ok(model.map(|model| Updated { model, changes }))
}

/// Auth events whose user is a model, stored as `{"user": 42}` with their other fields as JSON,
/// and restored by reading the user's row again.
macro_rules! queueable_auth_events {
    ($($event:ident { user: $user:ty $(, $extra:ident: $extra_type:ty)* };)*) => { $(
        impl<M: Model> Queueable for crate::auth::events::$event<M> {
            fn __store(&self, rows: &mut ModelRows) -> Result<serde_json::Value> {
                Ok(json!({
                    "user": Field::<$user>::new().store(&self.user, "user", rows)?,
                    $(stringify!($extra): &self.$extra,)*
                }))
            }

            fn __assemble(stored: serde_json::Value, rows: &ModelRows) -> Result<Self> {
                queueable::__assemble(stored, Self::collect, rows)
            }

            async fn __restore(stored: serde_json::Value) -> Result<Self> {
                queueable::__restore(stored, Self::collect).await
            }
        }

        impl<M: Model> crate::auth::events::$event<M> {
            fn collect(stored: serde_json::Value, rows: &mut ModelRows) -> Result<Pending<Self>> {
                let mut fields = Fields::object(stored)?;
                $(let $extra: $extra_type = parse(fields.take(stringify!($extra)), stringify!($extra))?;)*
                let user = Field::<$user>::new().collect(fields.take("user"), "user", rows)?;

                Ok(user.map(move |user| Self { user $(, $extra)* }))
            }
        }
    )* };
}

queueable_auth_events! {
    Login { user: M, remember: bool };
    Logout { user: M };
    Failed { user: Option<M>, login: String };
    PasswordUpdated { user: M };
    OtherDeviceLogout { user: M };
    PasswordResetLinkSent { user: M };
    PasswordReset { user: M };
    Verified { user: M };
    TwoFactorChallenged { user: M };
    TwoFactorFailed { user: M };
    TwoFactorEnabled { user: M };
    TwoFactorDisabled { user: M };
    RecoveryCodesGenerated { user: M };
    RecoveryCodeUsed { user: M, remaining: usize };
}

/// The stored names of changed columns, each one of `M`'s columns.
fn columns<M: Model>(stored: Vec<String>) -> Result<Vec<&'static str>> {
    stored
        .into_iter()
        .map(|column| {
            M::META
                .columns
                .iter()
                .find(|field| field.name == column)
                .map(|field| field.name)
                .ok_or_else(|| __undecodable(format!("field `changes`: `{}` has no column `{column}`", M::META.name)))
        })
        .collect()
}

/// A queued listener can't take `Deleted<M>`: the event's row is gone before a worker could read
/// it again.
#[diagnostic::on_unimplemented(
    message = "a queued listener can't take `Deleted<{Self}>`, because the row is gone before a worker could read it",
    label = "`Deleted<{Self}>` can't be stored on the queue",
    note = "listen without `queued`, and dispatch a job with the values the work needs"
)]
#[doc(hidden)]
pub trait __RowIsGone {}

impl<M: Model + __RowIsGone> Queueable for Deleted<M> {
    fn __store(&self, _: &mut ModelRows) -> Result<serde_json::Value> {
        unreachable!("no model implements `__RowIsGone`")
    }

    fn __assemble(_: serde_json::Value, _: &ModelRows) -> Result<Self> {
        unreachable!("no model implements `__RowIsGone`")
    }

    async fn __restore(_: serde_json::Value) -> Result<Self> {
        unreachable!("no model implements `__RowIsGone`")
    }
}

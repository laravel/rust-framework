//! The shapes a queued job or event holds models in: one, an `Option` of one, or a `Vec` of them.
//! The queue stores each as its keys and reads the rows again, and it sits above the models, so
//! it reaches the three shapes through this trait.

use std::collections::HashMap;

use serde::de::DeserializeOwned;

use super::Model;
use crate::Result;

/// A value that holds models of one type.
#[doc(hidden)]
#[expect(private_bounds, reason = "sealed: only the three shapes below hold models")]
pub trait __Models: Sized + Sealed + 'static {
    /// The model it holds.
    type Model: Model;

    /// Its models' keys, as the queue stores them.
    type Keys: DeserializeOwned + Send + 'static;

    /// Whether restoring it fails when a row is gone. A `Vec` leaves a missing model out.
    const REQUIRED: bool;

    /// Whether a payload without the field restores it, as `None`.
    const OPTIONAL: bool;

    /// The models it holds.
    fn models(&self) -> impl Iterator<Item = &Self::Model>;

    /// Its stored form, from the stored form of each model's key.
    ///
    /// # Errors
    ///
    /// Fails when `key` does.
    fn store(&self, key: impl FnMut(&Self::Model) -> Result<serde_json::Value>) -> Result<serde_json::Value>;

    /// The keys to read.
    fn keys(keys: &Self::Keys) -> Vec<<Self::Model as Model>::Key>;

    /// The value again, from the rows read for its keys.
    fn restore(keys: Self::Keys, found: &HashMap<<Self::Model as Model>::Key, Self::Model>) -> Self;
}

trait Sealed {}

impl<M: Model> Sealed for M {}
impl<M: Model> Sealed for Option<M> {}
impl<M: Model> Sealed for Vec<M> {}

fn found<M: Model>(key: &M::Key, found: &HashMap<M::Key, M>) -> M {
    found
        .get(key)
        .cloned()
        .expect("the rows hold every key a model field decoded")
}

impl<M: Model> __Models for M {
    type Model = M;
    type Keys = M::Key;

    const REQUIRED: bool = true;
    const OPTIONAL: bool = false;

    fn models(&self) -> impl Iterator<Item = &M> {
        std::iter::once(self)
    }

    fn store(&self, mut key: impl FnMut(&M) -> Result<serde_json::Value>) -> Result<serde_json::Value> {
        key(self)
    }

    fn keys(key: &M::Key) -> Vec<M::Key> {
        vec![key.clone()]
    }

    fn restore(key: M::Key, rows: &HashMap<M::Key, M>) -> Self {
        found(&key, rows)
    }
}

impl<M: Model> __Models for Option<M> {
    type Model = M;
    type Keys = Option<M::Key>;

    const REQUIRED: bool = true;
    const OPTIONAL: bool = true;

    fn models(&self) -> impl Iterator<Item = &M> {
        self.iter()
    }

    fn store(&self, mut key: impl FnMut(&M) -> Result<serde_json::Value>) -> Result<serde_json::Value> {
        self.as_ref().map_or(Ok(serde_json::Value::Null), &mut key)
    }

    fn keys(key: &Option<M::Key>) -> Vec<M::Key> {
        key.iter().cloned().collect()
    }

    fn restore(key: Option<M::Key>, rows: &HashMap<M::Key, M>) -> Self {
        key.map(|key| found(&key, rows))
    }
}

impl<M: Model> __Models for Vec<M> {
    type Model = M;
    type Keys = Vec<M::Key>;

    const REQUIRED: bool = false;
    const OPTIONAL: bool = false;

    fn models(&self) -> impl Iterator<Item = &M> {
        self.iter()
    }

    fn store(&self, key: impl FnMut(&M) -> Result<serde_json::Value>) -> Result<serde_json::Value> {
        self.iter()
            .map(key)
            .collect::<Result<_>>()
            .map(serde_json::Value::Array)
    }

    fn keys(keys: &Vec<M::Key>) -> Vec<M::Key> {
        keys.clone()
    }

    fn restore(keys: Vec<M::Key>, rows: &HashMap<M::Key, M>) -> Self {
        keys.iter().filter_map(|key| rows.get(key).cloned()).collect()
    }
}

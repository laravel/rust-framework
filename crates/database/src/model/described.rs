//! What `#[model]` records about each model, so `model:show` can describe it.

use super::Model;

/// A `#[model]` struct, which `#[model]` submits so `model:show` can find it by name.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    /// The struct's path, such as `app::models::User`.
    pub path: &'static str,
    /// Each field's name and Rust type, in field order.
    pub fields: &'static [(&'static str, &'static str)],
    /// Each relation's field, kind, and related model, such as `("posts", "HasMany", "Post")`.
    pub relations: &'static [(&'static str, &'static str, &'static str)],
    /// Reads the model's [`Meta`](super::Meta).
    pub describe: fn() -> __Description,
}
inventory::collect!(__Registration);

impl __Registration {
    /// The struct's name, such as `User`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.path.rsplit("::").next().unwrap_or(self.path)
    }

    /// Every registered model.
    pub fn all() -> impl Iterator<Item = &'static Self> {
        inventory::iter::<Self>.into_iter()
    }
}

/// A model's [`Meta`](super::Meta), without the functions that read and write its values.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Description {
    pub table: &'static str,
    pub morph: &'static str,
    /// The model's connection, or `None` for the default connection.
    pub connection: Option<&'static str>,
    pub key: &'static str,
    pub route_key: &'static str,
    pub created_at: Option<&'static str>,
    pub updated_at: Option<&'static str>,
    /// Each column's name, the struct field that holds it, and whether a create must set it.
    pub columns: Vec<(&'static str, &'static str, bool)>,
}

/// Describe `M` from its [`Meta`](super::Meta).
#[doc(hidden)]
pub fn __describe<M: Model>() -> __Description {
    let meta = &M::META;
    __Description {
        table: meta.table,
        morph: meta.morph,
        connection: meta.connection,
        key: meta.key.name(),
        route_key: meta.route_key,
        created_at: meta.created_at.as_ref().map(|stamp| stamp.name),
        updated_at: meta.updated_at.as_ref().map(|stamp| stamp.name),
        columns: meta
            .columns
            .iter()
            .map(|column| (column.name, column.field, column.required))
            .collect(),
    }
}

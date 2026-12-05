//! A model's key: one column, such as `id`, or several, such as `(id, tenant_id)`.

use super::{Column, Model};
use crate::db::{Direction, Expr, ExprKind, Order};

/// The key of model `M`, which identifies one of its rows.
///
/// Most models have a key of one column, the `id` field or the field marked `#[key]`. A model
/// whose table has a composite primary key marks each of its columns `#[key]`, and its key is a
/// struct that `#[model]` generates, such as `ProductKey { id, tenant_id }`.
pub struct Key<M: Model> {
    table: &'static str,
    names: &'static [&'static str],
    get: fn(&M) -> M::Key,
    column: Option<Column<M, M::Key>>,
}

impl<M: Model> Clone for Key<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Model> Copy for Key<M> {}

impl<M: Model> std::fmt::Debug for Key<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("Key").field(&self.names).finish()
    }
}

impl<M: Model> Key<M> {
    /// A key of one column.
    #[doc(hidden)]
    pub const fn __single(
        table: &'static str,
        names: &'static [&'static str],
        get: fn(&M) -> M::Key,
        column: Column<M, M::Key>,
    ) -> Self {
        Self {
            table,
            names,
            get,
            column: Some(column),
        }
    }

    /// A key of several columns, `names` in the order of the key struct's fields.
    #[doc(hidden)]
    pub const fn __composite(table: &'static str, names: &'static [&'static str], get: fn(&M) -> M::Key) -> Self {
        Self {
            table,
            names,
            get,
            column: None,
        }
    }

    /// Returns the names of the key's columns, without the table.
    #[must_use]
    pub const fn names(&self) -> &'static [&'static str] {
        self.names
    }

    /// Whether the key has more than one column.
    #[must_use]
    pub const fn is_composite(&self) -> bool {
        self.column.is_none()
    }

    /// Returns the key's only column.
    ///
    /// # Panics
    ///
    /// Panics when the key is composite. In a `const` context, such as the check that `#[model]`
    /// writes for a relation, the panic is a compile error.
    #[must_use]
    pub const fn column(&self) -> Column<M, M::Key> {
        match self.column {
            Some(column) => column,
            None => panic!("a model with a composite key can't be used here yet; only a key of one column can"),
        }
    }

    /// Returns the name of the key's only column, without the table.
    ///
    /// # Panics
    ///
    /// Panics when the key is composite, as [`Key::column`] does.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.column().name()
    }

    /// Returns the model's key.
    #[must_use]
    pub fn get(&self, model: &M) -> M::Key {
        (self.get)(model)
    }

    /// Returns the key's column qualified with its table, or for a composite key the row value of
    /// its columns, such as `("products"."id", "products"."tenant_id")`, which compares with a key
    /// column by column.
    #[must_use]
    pub fn expr(&self) -> Expr {
        match self.column {
            Some(column) => column.expr(),
            None => Expr(ExprKind::Row(
                self.names
                    .iter()
                    .map(|name| Expr::qualified(self.table, name))
                    .collect(),
            )),
        }
    }

    /// Returns the orders by each of the key's columns, smallest first.
    #[must_use]
    pub fn asc(&self) -> Vec<Order> {
        self.orders(Direction::Asc)
    }

    /// Returns the orders by each of the key's columns, largest first.
    #[must_use]
    pub fn desc(&self) -> Vec<Order> {
        self.orders(Direction::Desc)
    }

    fn orders(&self, direction: Direction) -> Vec<Order> {
        match self.column {
            Some(column) => vec![match direction {
                Direction::Asc => column.asc(),
                Direction::Desc => column.desc(),
            }],
            None => self
                .names
                .iter()
                .map(|name| Expr::qualified(self.table, name).order(direction))
                .collect(),
        }
    }
}

//! `laravel::search`, which the `laravel-rust` package documents.

mod commands;
pub mod config;
mod engine;
mod engines;
mod fake;
mod filter;
mod index;
mod query;
mod semantic;
mod sync;

pub use self::commands::register as register_commands;
pub use self::engine::{Drivers, Engine, EngineDefinition, Engines, Hits, Ranking, Search, SyncedIndex, engines};
pub use self::fake::{Fakes, SearchFake, fake};
pub use self::filter::{Filter, Operator, Sort};
#[doc(hidden)]
pub use self::index::{
    __Declared, __Document, __Embedding, __FieldType, __Text, __Values, __document_key, __document_text, __text,
    __with_embedding,
};
pub use self::index::{Document, Field, Index, Kind, Text};
pub use self::query::{HybridSearch, Query, SearchMode, SemanticSearch, TextSearch};
#[doc(hidden)]
pub use self::sync::__Registration;
pub use self::sync::{IntoSync, check_registrations, listen, sync, without_syncing};

use crate::db::{
    Builder, BuilderInternals as _, ConditionInternals as _, ConditionView, ExprInternals as _, ExprView, ListView,
};
use crate::model::{Changes, Model};

/// A model whose rows a search can find, declared with `#[model(searchable)]`.
///
/// Every method has a default, so the implementation may be empty:
///
/// ```no_run
/// use laravel::model::model;
/// use laravel::search::Searchable;
///
/// #[model(searchable)]
/// pub struct Post {
///     pub id: i64,
///     #[search]
///     pub title: String,
///     #[search(filter)]
///     pub published: bool,
/// }
///
/// impl Searchable for Post {}
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is declared `#[model(searchable)]` but doesn't implement `Searchable`",
    label = "expected `impl Searchable for {Self}`",
    note = "add `impl laravel::search::Searchable for {Self} {{}}`, or remove `searchable` from `#[model(..)]`"
)]
pub trait Searchable: Model + __Declared {
    /// Narrow the query that decides which rows the index holds.
    ///
    /// Syncing and importing read rows through this query, and a search on the `database` engine
    /// starts from it. The index holds exactly the rows it returns, so a row that stops matching,
    /// such as a post that's unpublished, leaves the index when it syncs. The default returns the
    /// query unchanged, so the index holds every row.
    ///
    /// The query may also eager-load relations with `with`, which every search's results then
    /// hold.
    fn indexed(query: Builder<Self>) -> Builder<Self> {
        query
    }

    /// Whether an update with `changes` should sync the model.
    ///
    /// The default syncs when the update changes the key, a field marked `#[search(..)]`, or a
    /// column that [`indexed`](Self::indexed) filters on. When `indexed` filters with a condition
    /// whose columns Laravel can't read, such as `db::raw!` or a relation's `has`, every update
    /// syncs. So does every update of a model with a search document, whose `From` may read any
    /// column.
    #[must_use]
    fn needs_reindex(changes: &Changes<Self>) -> bool {
        if Self::__DOCUMENT.is_some() {
            return true;
        }
        let query = Self::indexed(crate::model::__query::<Self>());
        let Some(filtered) = filtered_columns(query.filters()) else {
            return true;
        };

        changes.columns().any(|column| {
            column == Self::META.key.name()
                || Self::__FIELDS.iter().any(|field| field.name == column)
                || filtered.contains(&column)
        })
    }

    /// The text that a sync embeds for this row, for a model with a field marked
    /// `#[search(embedding, dimensions = N)]`.
    ///
    /// The default, `None`, embeds the fields that a search matches as text other than the key,
    /// joined with blank lines and skipping blank ones. Return `Some` to embed other text:
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::search::Searchable;
    /// # #[model(searchable)]
    /// # pub struct Recipe {
    /// #     pub id: i64,
    /// #     #[search]
    /// #     pub title: String,
    /// #     pub ingredients: String,
    /// #     #[search(embedding, dimensions = 1536)]
    /// #     pub embedding: Option<laravel::db::Vector>,
    /// # }
    /// impl Searchable for Recipe {
    ///     fn embedding_input(&self) -> Option<String> {
    ///         Some(format!("{}\n\nIngredients: {}", self.title, self.ingredients))
    ///     }
    /// }
    /// ```
    ///
    /// Blank text stores no embedding, so a semantic search doesn't find the row. Laravel can't
    /// tell which columns your text reads, so a row whose `embedding_input` returns `Some` syncs on
    /// every update.
    ///
    /// Laravel calls it only for a model with an embedding field. A model without one ignores it,
    /// including when a search engine embeds its documents with its own model.
    #[must_use]
    fn embedding_input(&self) -> Option<String> {
        None
    }
}

/// The names of the columns that `conditions` read, or `None` when one of them reads columns that
/// its view doesn't show, such as raw SQL.
fn filtered_columns(conditions: &[crate::db::Condition]) -> Option<Vec<&str>> {
    fn expr<'a>(view: ExprView<'a>, columns: &mut Vec<&'a str>) -> Option<()> {
        match view {
            ExprView::Column(column) => columns.push(column.name),
            ExprView::Value(_) => {}
            ExprView::Sql(_) => return None,
        }
        Some(())
    }
    fn condition<'a>(view: ConditionView<'a>, columns: &mut Vec<&'a str>) -> Option<()> {
        match view {
            ConditionView::All(conditions) | ConditionView::Any(conditions) => {
                conditions.iter().try_for_each(|inner| condition(inner.view(), columns))
            }
            ConditionView::Not(inner) => condition(inner.view(), columns),
            ConditionView::Compare(left, _, right) => {
                expr(left, columns)?;
                expr(right, columns)
            }
            ConditionView::In(left, ListView::Items(items)) => {
                expr(left, columns)?;
                items.iter().try_for_each(|item| expr(item.view(), columns))
            }
            ConditionView::Null(inner) => expr(inner, columns),
            ConditionView::Between(inner, low, high) => {
                expr(inner, columns)?;
                expr(low, columns)?;
                expr(high, columns)
            }
            ConditionView::In(_, ListView::Subquery) | ConditionView::Sql(_) => None,
        }
    }

    let mut columns = Vec::new();
    for filter in conditions {
        condition(filter.view(), &mut columns)?;
    }

    Some(columns)
}

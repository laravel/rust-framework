//! The search that `Post::search(terms)` starts, and the rules its filters and orders follow on
//! every engine.

use std::collections::HashMap;
use std::fmt;

use futures_util::future::BoxFuture;
use serde_json::Value as Json;

use super::Searchable;
use super::engine::{self, Request};
use super::fake::Recording;
use super::index::{Index, key_json};
use crate::Result;
use crate::db::{
    Builder, Condition, ConditionInternals as _, ConditionView, Direction, ExprView, IntoCondition, ListView, Order,
    OrderColumn, OrderInternals as _,
};
use crate::model::{IntoEager, Model};
use crate::pagination::{Paginate, Paginator, SimplePaginator, paginate_with, simple_paginate_with};

/// A search of model `M`'s index, which `Post::search(terms)` starts.
///
/// Narrow it with [`filter`](Self::filter), order it with [`order_by`](Self::order_by), and run it
/// with [`get`](Self::get), [`first`](Self::first), [`keys`](Self::keys),
/// [`paginate`](Self::paginate), or [`simple_paginate`](Self::simple_paginate):
///
/// ```no_run
/// # use laravel::model::model;
/// # use laravel::search::Searchable;
/// # use laravel::time::Timestamp;
/// # #[model(searchable)]
/// # pub struct Post {
/// #     pub id: i64,
/// #     #[search]
/// #     pub title: String,
/// #     #[search(filter)]
/// #     pub published: bool,
/// #     #[search(filter, sort)]
/// #     pub created_at: Timestamp,
/// # }
/// # impl Searchable for Post {}
/// # async fn example() -> laravel::Result<()> {
/// let posts = Post::search("rust")
///     .filter(Post::published.eq(true))
///     .latest(Post::created_at)
///     .limit(20)
///     .get()
///     .await?;
/// # Ok(()) }
/// ```
///
/// A search takes the conditions and orders of a model query, but an engine other than a database
/// can't run SQL. So a filter compares a field marked `#[search(filter)]`, or the key, with a value
/// through `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, `is_not_in`, `between`, `is_null`, and
/// `is_not_null`, joined with `&`, `|`, and `!`. An order names a field marked
/// `#[search(sort)]`. Any other filter or order fails when the search runs, on every engine, with
/// an error that names the mark or the condition to change.
///
/// A search needs terms. Running a search whose terms are empty or blank fails, so list the rows
/// with a model query when there's nothing to search for.
#[must_use = "a search does nothing until it runs"]
pub struct Query<M: Model> {
    terms: String,
    /// `indexed(M::query())` with the relations that `with` loads, which the results come from.
    base: Builder<M>,
    filters: Vec<Condition>,
    orders: Vec<Order>,
    limit: Option<u64>,
}

impl<M: Model> Clone for Query<M> {
    fn clone(&self) -> Self {
        Self {
            terms: self.terms.clone(),
            base: self.base.clone(),
            filters: self.filters.clone(),
            orders: self.orders.clone(),
            limit: self.limit,
        }
    }
}

impl<M: Model> fmt::Debug for Query<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Query")
            .field("model", &M::META.name)
            .field("terms", &self.terms)
            .field("filters", &self.filters)
            .field("orders", &self.orders)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<M: Searchable> Query<M> {
    #[doc(hidden)]
    pub fn __new(terms: impl Into<String>) -> Self {
        Self {
            terms: terms.into(),
            base: M::indexed(crate::model::__query::<M>()),
            filters: Vec::new(),
            orders: Vec::new(),
            limit: None,
        }
    }

    /// Keep the results that meet `condition`. Each call adds to the earlier conditions with
    /// `and`. A `None` adds no condition.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.filters.extend(condition.into_condition());
        self
    }

    /// Order the results by a field marked `#[search(sort)]`, such as
    /// `Post::created_at.desc()`. Each call adds to the earlier orders.
    ///
    /// Without an order, the most relevant results come first.
    pub fn order_by(mut self, order: impl Into<Order>) -> Self {
        self.orders.push(order.into());
        self
    }

    /// Order the results by `column`, newest first.
    pub fn latest(self, column: impl OrderColumn<M>) -> Self {
        self.order_by(column.__order(Direction::Desc))
    }

    /// Order the results by `column`, oldest first.
    pub fn oldest(self, column: impl OrderColumn<M>) -> Self {
        self.order_by(column.__order(Direction::Asc))
    }

    /// Load `relations` into each result, as a model query's `with` does. Pass one relation or a
    /// tuple of relations.
    #[track_caller]
    pub fn with(mut self, relations: impl IntoEager<M>) -> Self {
        self.base = self.base.with(relations);
        self
    }

    /// Return at most `limit` results from [`get`](Self::get) and [`keys`](Self::keys).
    pub const fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Return the results, in the engine's order.
    ///
    /// # Errors
    ///
    /// Fails when the terms are blank, when a filter or an order breaks the rules above, or when
    /// the engine or the database fails.
    pub fn get(&self) -> BoxFuture<'static, Result<Vec<M>>> {
        let search = self.clone();
        Box::pin(async move {
            match search.prepare()? {
                Prepared::Database(query) => query.get().await,
                Prepared::Fake(recording, request) => {
                    let hits = recording.search(&Index::of::<M>(), &request);
                    load(&search.base, hits.keys).await
                }
            }
        })
    }

    /// Return the first result, or `None` when nothing matches.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does.
    pub fn first(&self) -> BoxFuture<'static, Result<Option<M>>> {
        let results = self.clone().limit(1).get();
        Box::pin(async move { Ok(results.await?.into_iter().next()) })
    }

    /// Return the keys of the results, in the engine's order, without loading the models.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does.
    pub fn keys(&self) -> BoxFuture<'static, Result<Vec<M::Key>>> {
        let search = self.clone();
        Box::pin(async move {
            match search.prepare()? {
                Prepared::Database(query) => query.pluck(M::META.key).await,
                Prepared::Fake(recording, request) => decode::<M>(recording.search(&Index::of::<M>(), &request).keys),
            }
        })
    }

    /// Return the page of results that the request's `page` query parameter asks for, with
    /// `per_page` results on each page and the total from the engine.
    ///
    /// The page links keep the request's whole query string, so page 2 of `?q=rust` keeps
    /// `q=rust`. The search ignores [`limit`](Self::limit).
    ///
    /// # Errors
    ///
    /// Awaiting the page fails as [`get`](Self::get) does.
    pub fn paginate(&self, per_page: u64) -> Paginate<Paginator<M>> {
        let search = self.clone();
        paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                match search.unlimited().prepare()? {
                    Prepared::Database(query) => {
                        let total = query.count().await?;
                        let items = if offset < total {
                            query.offset(offset).limit(limit).get().await?
                        } else {
                            Vec::new()
                        };
                        Ok((items, total))
                    }
                    Prepared::Fake(recording, request) => {
                        let hits = recording.search(&Index::of::<M>(), &request.window(offset, limit));
                        Ok((load(&search.base, hits.keys).await?, hits.total))
                    }
                }
            })
        })
    }

    /// Return a page of results that knows only whether another page follows, as
    /// [`paginate`](Self::paginate) does, without counting every result.
    ///
    /// # Errors
    ///
    /// Awaiting the page fails as [`get`](Self::get) does.
    pub fn simple_paginate(&self, per_page: u64) -> Paginate<SimplePaginator<M>> {
        let search = self.clone();
        simple_paginate_with(per_page, move |offset, limit| {
            Box::pin(async move {
                match search.unlimited().prepare()? {
                    Prepared::Database(query) => query.offset(offset).limit(limit).get().await,
                    Prepared::Fake(recording, request) => {
                        let hits = recording.search(&Index::of::<M>(), &request.window(offset, limit));
                        load(&search.base, hits.keys).await
                    }
                }
            })
        })
    }

    fn unlimited(&self) -> Self {
        Self {
            limit: None,
            ..self.clone()
        }
    }

    /// Check the search against the rules every engine follows, then choose what answers it.
    fn prepare(&self) -> Result<Prepared<M>> {
        if self.terms.trim().is_empty() {
            return Err(crate::error::fail(format!(
                "`{}::search` needs search terms, and they're empty; handle an empty query before calling \
                 `search`, such as by listing the rows with `{}::query()`",
                M::META.name,
                M::META.name
            )));
        }
        let index = Index::of::<M>();
        let rules = Rules::<M>::new(&index);
        for filter in &self.filters {
            rules.filter(filter)?;
        }
        for order in &self.orders {
            rules.order(order)?;
        }

        let request = Request {
            terms: self.terms.clone(),
            filters: self.filters.clone(),
            orders: self.orders.clone(),
            offset: 0,
            limit: self.limit,
        };
        if let Some(recording) = super::fake::active() {
            return Ok(Prepared::Fake(recording, request));
        }

        Ok(Prepared::Database(Box::new(engine::database::query(
            self.base.clone(),
            &index,
            &request,
        )?)))
    }
}

/// What answers a search: the model query that the `database` engine runs, or the fake's index.
enum Prepared<M> {
    Database(Box<Builder<M>>),
    Fake(std::sync::Arc<Recording>, Request),
}

/// Load the models that `keys` name through `base`, in the order of `keys`. A key whose row is
/// gone, or that `indexed` no longer returns, has no model.
async fn load<M: Searchable>(base: &Builder<M>, keys: Vec<Json>) -> Result<Vec<M>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let models = base.find_many(decode::<M>(keys.clone())?).await?;
    let mut by_key = HashMap::with_capacity(models.len());
    for model in models {
        by_key.insert(key_json::<M>(M::META.key.get(&model))?.to_string(), model);
    }

    Ok(keys.iter().filter_map(|key| by_key.remove(&key.to_string())).collect())
}

fn decode<M: Model>(keys: Vec<Json>) -> Result<Vec<M::Key>> {
    keys.into_iter().map(|key| Ok(serde_json::from_value(key)?)).collect()
}

/// The filters and orders that every engine can run: comparisons of marked fields with values,
/// and orders by fields marked `sort`.
struct Rules<'a, M> {
    index: &'a Index,
    model: std::marker::PhantomData<M>,
}

impl<'a, M: Searchable> Rules<'a, M> {
    const fn new(index: &'a Index) -> Self {
        Self {
            index,
            model: std::marker::PhantomData,
        }
    }

    fn filter(&self, condition: &Condition) -> Result<()> {
        match condition.view() {
            ConditionView::All(conditions) | ConditionView::Any(conditions) => {
                conditions.iter().try_for_each(|condition| self.filter(condition))
            }
            ConditionView::Not(condition) => self.filter(condition),
            ConditionView::Compare(left, _, right) => match (left, right) {
                (ExprView::Column(_), ExprView::Value(_)) | (ExprView::Value(_), ExprView::Column(_)) => {
                    self.filtered(left_or_right(condition))
                }
                (left, right) => Err(self.compare_values(&left, &right)),
            },
            ConditionView::In(column, ListView::Items(items)) => {
                self.filtered(column)?;
                for item in items {
                    let item = crate::db::ExprInternals::view(item);
                    if !matches!(item, ExprView::Value(_)) {
                        return Err(sql(&describe(&item)));
                    }
                }
                Ok(())
            }
            ConditionView::In(_, ListView::Subquery) => Err(sql("`is_in` with a subquery")),
            ConditionView::Null(column) => self.filtered(column),
            ConditionView::Between(column, low, high) => {
                for bound in [&low, &high] {
                    if !matches!(bound, ExprView::Value(_)) {
                        return Err(sql(&describe(bound)));
                    }
                }
                self.filtered(column)
            }
            ConditionView::Sql(name) => Err(sql(name)),
        }
    }

    fn order(&self, order: &Order) -> Result<()> {
        let (expr, _) = order.view();
        let ExprView::Column(column) = expr else {
            return Err(crate::error::fail(format!(
                "a search of `{}` can't order by {}; order by a field marked `#[search(sort)]`",
                M::META.name,
                describe(&expr)
            )));
        };
        let name = self.own(column.qualifiers, column.name)?;
        if self.index.field(name).is_some_and(|field| field.sort) {
            return Ok(());
        }

        Err(crate::error::fail(format!(
            "a search of `{model}` can't order by `{name}`, which isn't marked `#[search(sort)]`; add `sort` to \
             the `#[search(..)]` of `{model}`'s `{name}` field",
            model = M::META.name,
        )))
    }

    /// Check that `expr` names the key or a field marked `filter`.
    fn filtered(&self, expr: ExprView<'_>) -> Result<()> {
        let ExprView::Column(column) = expr else {
            return Err(sql(&describe(&expr)));
        };
        let name = self.own(column.qualifiers, column.name)?;
        if name == self.index.key || self.index.field(name).is_some_and(|field| field.filter) {
            return Ok(());
        }

        Err(crate::error::fail(format!(
            "a search of `{model}` can't filter on `{name}`, which isn't marked `#[search(filter)]`; add `filter` to \
             the `#[search(..)]` of `{model}`'s `{name}` field",
            model = M::META.name,
        )))
    }

    /// The name of a column of the model's own table.
    fn own<'n>(&self, qualifiers: &[String], name: &'n str) -> Result<&'n str> {
        match qualifiers {
            [] => Ok(name),
            [table] if table == M::META.table => Ok(name),
            _ => Err(crate::error::fail(format!(
                "a search of `{}` can only use the columns of `{}`, not `{}.{name}`",
                M::META.name,
                M::META.table,
                qualifiers.join(".")
            ))),
        }
    }

    fn compare_values(&self, left: &ExprView<'_>, right: &ExprView<'_>) -> crate::Error {
        match (left, right) {
            (ExprView::Sql(name), _) | (_, ExprView::Sql(name)) => sql(name),
            _ => crate::error::fail(format!(
                "a search of `{}` compares a field with a value, not two fields or two values",
                M::META.name
            )),
        }
    }
}

/// The column side of a comparison that the rules already checked has one column and one value.
fn left_or_right(condition: &Condition) -> ExprView<'_> {
    let ConditionView::Compare(left, _, right) = condition.view() else {
        unreachable!("the rules check comparisons only")
    };
    if matches!(left, ExprView::Column(_)) {
        left
    } else {
        right
    }
}

fn describe(expr: &ExprView<'_>) -> String {
    match expr {
        ExprView::Column(column) => format!("`{}`", column.name),
        ExprView::Value(_) => "a value".to_owned(),
        ExprView::Sql(name) => (*name).to_owned(),
    }
}

fn sql(name: &str) -> crate::Error {
    crate::error::fail(format!(
        "a search can't run {name}, which only a database can; filter on fields marked `#[search(filter)]` with \
         `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, `between`, or `is_null`, or run a model query instead"
    ))
}

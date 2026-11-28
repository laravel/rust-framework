//! The search that `Post::search(terms)` starts, and the rules its filters and orders follow on
//! every engine.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value as Json};

use super::Searchable;
use super::engine::{self, ErasedEngine, Hits, Search};
use super::filter::{Filter, Rules};
use super::index::{Index, key_json};
use crate::Result;
use crate::db::{Builder, Condition, Direction, IntoCondition, Order, OrderColumn};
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
    options: Map<String, Json>,
}

impl<M: Model> Clone for Query<M> {
    fn clone(&self) -> Self {
        Self {
            terms: self.terms.clone(),
            base: self.base.clone(),
            filters: self.filters.clone(),
            orders: self.orders.clone(),
            limit: self.limit,
            options: self.options.clone(),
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
            .field("options", &self.options)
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
            options: Map::new(),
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

    /// Merge `options` into the request that the engine sends, such as
    /// `json!({ "matchingStrategy": "all" })` for Meilisearch or `json!({ "num_typos": 0 })` for
    /// Typesense. An option replaces Laravel's value of the same name, and each call adds to the
    /// earlier options. The `database` engine has no request, so it ignores them.
    ///
    /// # Panics
    ///
    /// Panics when `options` isn't a JSON object.
    #[track_caller]
    pub fn options(mut self, options: Json) -> Self {
        let Json::Object(options) = options else {
            panic!("`Query::options` takes a JSON object, such as `json!({{ \"matchingStrategy\": \"all\" }})`");
        };
        self.options.extend(options);
        self
    }

    /// Return the engine's whole response to the search, as JSON, without loading models.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does, and on the `database` engine, which runs a query rather
    /// than sending a request.
    pub fn raw(&self) -> BoxFuture<'static, Result<Json>> {
        let search = self.clone();
        Box::pin(async move {
            match search.prepare().await? {
                Prepared::Database(_) => Err(crate::error::fail(format!(
                    "the `database` engine runs a search of `{}` as a query, so it has no response for `raw`; use \
                     `get` or `keys`",
                    M::META.name
                ))),
                Prepared::Engine(engine, request) => Ok(engine.search(&Index::of::<M>(), &request).await?.raw),
            }
        })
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
            match search.prepare().await? {
                Prepared::Database(query) => query.get().await,
                Prepared::Engine(engine, request) => {
                    let hits = engine.search(&Index::of::<M>(), &request).await?;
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
            match search.prepare().await? {
                Prepared::Database(query) => query.pluck(M::META.key).await,
                Prepared::Engine(engine, request) => {
                    decode::<M>(&engine.search(&Index::of::<M>(), &request).await?.keys)
                }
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
                match search.unlimited().prepare().await? {
                    Prepared::Database(query) => {
                        let total = query.count().await?;
                        let items = if offset < total {
                            query.offset(offset).limit(limit).get().await?
                        } else {
                            Vec::new()
                        };
                        Ok((items, total))
                    }
                    Prepared::Engine(engine, request) => {
                        let hits = engine
                            .search(&Index::of::<M>(), &request.window(offset, limit, true))
                            .await?;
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
                match search.unlimited().prepare().await? {
                    Prepared::Database(query) => query.offset(offset).limit(limit).get().await,
                    Prepared::Engine(engine, request) => {
                        let Hits { keys, .. } = engine
                            .search(&Index::of::<M>(), &request.window(offset, limit, false))
                            .await?;
                        load(&search.base, keys).await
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
    async fn prepare(&self) -> Result<Prepared<M>> {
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
        let mut filters = self
            .filters
            .iter()
            .map(|filter| rules.filter(filter))
            .collect::<Result<Vec<Filter>>>()?;
        let sort = self
            .orders
            .iter()
            .map(|order| rules.order(order))
            .collect::<Result<_>>()?;
        let request = Search {
            terms: self.terms.clone(),
            filter: match filters.len() {
                0 => None,
                1 => filters.pop(),
                _ => Some(Filter::All(filters)),
            },
            sort,
            offset: 0,
            limit: self.limit,
            count: false,
            options: self.options.clone(),
        };

        match engine::current().await? {
            Some(engine) => Ok(Prepared::Engine(engine, Box::new(request))),
            None => Ok(Prepared::Database(Box::new(engine::database::query(
                self.base.clone(),
                &index,
                &self.filters,
                &self.orders,
                &request,
            )?))),
        }
    }
}

/// What answers a search: the model query that the `database` engine runs, or an engine.
enum Prepared<M> {
    Database(Box<Builder<M>>),
    Engine(Arc<dyn ErasedEngine>, Box<Search>),
}

/// Load the models that `keys` name through `base`, in the order of `keys`. A key whose row is
/// gone, or that `indexed` no longer returns, has no model.
async fn load<M: Searchable>(base: &Builder<M>, keys: Vec<Json>) -> Result<Vec<M>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let keys = decode::<M>(&keys)?;
    let order = keys
        .iter()
        .map(|key| Ok(key_json::<M>(key)?.to_string()))
        .collect::<Result<Vec<_>>>()?;
    let models = base.find_many(keys).await?;
    let mut by_key = HashMap::with_capacity(models.len());
    for model in models {
        by_key.insert(key_json::<M>(M::META.key.get(&model))?.to_string(), model);
    }

    Ok(order.iter().filter_map(|key| by_key.remove(key)).collect())
}

/// The model keys that an engine returned. An engine that stores keys as text, such as Typesense, returns `"5"` for the integer key 5.
fn decode<M: Model>(keys: &[Json]) -> Result<Vec<M::Key>> {
    keys.iter().map(decode_key::<M>).collect()
}

fn decode_key<M: Model>(key: &Json) -> Result<M::Key> {
    match serde_json::from_value(key.clone()) {
        Ok(key) => Ok(key),
        Err(error) => match key {
            Json::String(text) => match serde_json::from_str::<Json>(text) {
                Ok(number @ Json::Number(_)) => Ok(serde_json::from_value(number)?),
                _ => Err(error.into()),
            },
            _ => Err(error.into()),
        },
    }
}

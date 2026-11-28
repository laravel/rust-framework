//! The search that `Post::search(terms)` starts, and the rules its filters and orders follow on
//! every engine.

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::panic::Location;
use std::sync::Arc;

use futures_util::TryFutureExt as _;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value as Json};

use super::Searchable;
use super::engine::{self, ErasedEngine, Hits, Ranking, Search};
use super::filter::{Filter, Rules, Sort};
use super::index::{Index, key_json};
use super::semantic;
use crate::Result;
use crate::db::{Builder, Condition, Direction, IntoCondition, Order, OrderColumn};
use crate::error::{ErrorInternals as _, returned_here};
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
/// A search needs terms. Running a search whose terms are empty or blank fails with a 422 error
/// whose response reads "Enter something to search for.", so list the rows with a model query
/// when there's nothing to search for.
///
/// [`semantic`](Self::semantic) and [`hybrid`](Self::hybrid) rank the results by meaning instead,
/// which leaves the orders out: calling `order_by`, `latest`, or `oldest` after either doesn't
/// compile.
///
/// ```compile_fail,E0599
/// # use laravel::model::model;
/// # use laravel::search::Searchable;
/// # use laravel::time::Timestamp;
/// # #[model(searchable)]
/// # pub struct Post {
/// #     pub id: i64,
/// #     #[search]
/// #     pub title: String,
/// #     #[search(sort)]
/// #     pub created_at: Timestamp,
/// #     #[search(embedding, dimensions = 3)]
/// #     pub embedding: Option<laravel::db::Vector>,
/// # }
/// # impl Searchable for Post {}
/// let posts = Post::search("pasta").semantic().latest(Post::created_at);
/// ```
///
/// [`min_similarity`](Query::min_similarity) belongs to a semantic or hybrid search, and
/// [`weights`](Query::weights) to a hybrid one, so neither compiles elsewhere:
///
/// ```compile_fail,E0599
/// # use laravel::model::model;
/// # use laravel::search::Searchable;
/// # #[model(searchable)]
/// # pub struct Post {
/// #     pub id: i64,
/// #     #[search]
/// #     pub title: String,
/// # }
/// # impl Searchable for Post {}
/// let posts = Post::search("pasta").min_similarity(0.7);
/// ```
///
/// ```compile_fail,E0599
/// # use laravel::model::model;
/// # use laravel::search::Searchable;
/// # #[model(searchable)]
/// # pub struct Post {
/// #     pub id: i64,
/// #     #[search]
/// #     pub title: String,
/// #     #[search(embedding, dimensions = 3)]
/// #     pub embedding: Option<laravel::db::Vector>,
/// # }
/// # impl Searchable for Post {}
/// let posts = Post::search("pasta").semantic().weights(1.0, 2.0);
/// ```
#[must_use = "a search does nothing until it runs"]
pub struct Query<M: Model, S: SearchMode = TextSearch> {
    terms: String,
    /// `indexed(M::query())` with the relations that `with` loads, which the results come from.
    base: Builder<M>,
    filters: Vec<Condition>,
    orders: Vec<Order>,
    limit: Option<u64>,
    options: Map<String, Json>,
    /// The private fields don't share the names of `min_similarity` and `weights`, so a call on
    /// the wrong mode points at the method rather than at a field.
    least_similarity: f64,
    ranking_weights: (f64, f64),
    mode: PhantomData<fn() -> S>,
}

/// How a [`Query`] ranks its results: [`TextSearch`], [`SemanticSearch`], or [`HybridSearch`].
pub trait SearchMode: sealed::Mode {}

/// A search that matches the terms against the text fields, which `Post::search(terms)` starts.
#[derive(Debug, Clone, Copy)]
pub struct TextSearch;

/// A search by meaning, which [`Query::semantic`] starts.
#[derive(Debug, Clone, Copy)]
pub struct SemanticSearch;

/// A search by both text and meaning, which [`Query::hybrid`] starts.
#[derive(Debug, Clone, Copy)]
pub struct HybridSearch;

impl SearchMode for TextSearch {}
impl SearchMode for SemanticSearch {}
impl SearchMode for HybridSearch {}

mod sealed {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Text,
        Semantic,
        Hybrid,
    }

    pub trait Mode: Send + Sync + 'static {
        const KIND: Kind;
    }

    impl Mode for super::TextSearch {
        const KIND: Kind = Kind::Text;
    }

    impl Mode for super::SemanticSearch {
        const KIND: Kind = Kind::Semantic;
    }

    impl Mode for super::HybridSearch {
        const KIND: Kind = Kind::Hybrid;
    }
}

use sealed::Kind as ModeKind;

impl<M: Model, S: SearchMode> Clone for Query<M, S> {
    fn clone(&self) -> Self {
        Self {
            terms: self.terms.clone(),
            base: self.base.clone(),
            filters: self.filters.clone(),
            orders: self.orders.clone(),
            limit: self.limit,
            options: self.options.clone(),
            least_similarity: self.least_similarity,
            ranking_weights: self.ranking_weights,
            mode: PhantomData,
        }
    }
}

impl<M: Model, S: SearchMode> fmt::Debug for Query<M, S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("Query");
        debug
            .field("model", &M::META.name)
            .field("mode", &mode_name::<S>())
            .field("terms", &self.terms)
            .field("filters", &self.filters)
            .field("orders", &self.orders)
            .field("limit", &self.limit)
            .field("options", &self.options);
        if S::KIND != ModeKind::Text {
            debug.field("min_similarity", &self.least_similarity);
        }
        if S::KIND == ModeKind::Hybrid {
            debug.field("weights", &self.ranking_weights);
        }
        debug.finish_non_exhaustive()
    }
}

/// The name of a search of mode `S` in messages, such as `semantic search`.
const fn mode_name<S: SearchMode>() -> &'static str {
    match S::KIND {
        ModeKind::Text => "text search",
        ModeKind::Semantic => "semantic search",
        ModeKind::Hybrid => "hybrid search",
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
            least_similarity: semantic::DEFAULT_MIN_SIMILARITY,
            ranking_weights: (1.0, 1.0),
            mode: PhantomData,
        }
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

    /// Rank the results by meaning: by the similarity of each row's embedding to the terms'
    /// embedding, most similar first. A semantic search doesn't match the text fields, so
    /// `"pasta recipes"` finds a post titled "How I make carbonara":
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::search::Searchable;
    /// # #[model(searchable)]
    /// # pub struct Post {
    /// #     pub id: i64,
    /// #     #[search]
    /// #     pub title: String,
    /// #     #[search(embedding, dimensions = 1536)]
    /// #     pub embedding: Option<laravel::db::Vector>,
    /// # }
    /// # impl Searchable for Post {}
    /// # async fn example() -> laravel::Result<()> {
    /// let posts = Post::search("pasta recipes").semantic().min_similarity(0.7).limit(10).get().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The model needs an `Option<db::Vector>` field marked
    /// `#[search(embedding, dimensions = N)]`, and the application an embedder from
    /// `app.search().embed_with(..)`. The results are the rows whose similarity is at least
    /// [`min_similarity`](Query::min_similarity), 0.6 by default. Similarity is the order, so a
    /// search that already has an order fails when it runs.
    pub fn semantic(self) -> Query<M, SemanticSearch> {
        self.into_mode()
    }

    /// Rank the results by both text and meaning: the first 1,000 text matches and the first
    /// 1,000 semantic matches, fused so the rows that both rankings place high come first, each
    /// ranking counting as [`weights`](Query::weights) says.
    ///
    /// It needs what [`semantic`](Self::semantic) needs, and has at most 1,000 results.
    pub fn hybrid(self) -> Query<M, HybridSearch> {
        self.into_mode()
    }

    fn into_mode<T: SearchMode>(self) -> Query<M, T> {
        Query {
            terms: self.terms,
            base: self.base,
            filters: self.filters,
            orders: self.orders,
            limit: self.limit,
            options: self.options,
            least_similarity: self.least_similarity,
            ranking_weights: self.ranking_weights,
            mode: PhantomData,
        }
    }
}

impl<M: Searchable> Query<M, SemanticSearch> {
    /// Keep the results whose cosine similarity to the terms is at least `similarity`, from 0 to
    /// 1. It's 0.6 by default.
    pub const fn min_similarity(mut self, similarity: f64) -> Self {
        self.least_similarity = similarity;
        self
    }
}

impl<M: Searchable> Query<M, HybridSearch> {
    /// Keep the semantic matches whose cosine similarity to the terms is at least `similarity`,
    /// from 0 to 1. It's 0.6 by default.
    pub const fn min_similarity(mut self, similarity: f64) -> Self {
        self.least_similarity = similarity;
        self
    }

    /// Set how much the text ranking and the semantic ranking count, each a positive number. Both
    /// count as 1 by default, so `weights(1.0, 2.0)` counts the semantic ranking twice as much.
    pub const fn weights(mut self, text: f64, semantic: f64) -> Self {
        self.ranking_weights = (text, semantic);
        self
    }
}

impl<M: Searchable, S: SearchMode> Query<M, S> {
    /// Keep the results that meet `condition`. Each call adds to the earlier conditions with
    /// `and`. A `None` adds no condition.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.filters.extend(condition.into_condition());
        self
    }

    /// Apply `clauses` when `condition` holds.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::search::Searchable;
    /// # #[model(searchable)]
    /// # pub struct Post { pub id: i64, #[search] pub title: String, #[search(filter)] pub published: bool }
    /// # impl Searchable for Post {}
    /// # async fn example() -> laravel::Result<()> {
    /// let published_only = true;
    /// let posts = Post::search("rust")
    ///     .when(published_only, |search| search.filter(Post::published.eq(true)))
    ///     .get()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn when(self, condition: bool, clauses: impl FnOnce(Self) -> Self) -> Self {
        if condition { clauses(self) } else { self }
    }

    /// Apply `clauses` when `value` is `Some`, passing them the value inside it.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::search::Searchable;
    /// # #[model(searchable)]
    /// # pub struct Post { pub id: i64, #[search] pub title: String, #[search(filter)] pub category_id: i64 }
    /// # impl Searchable for Post {}
    /// # async fn example() -> laravel::Result<()> {
    /// let category: Option<i64> = Some(3);
    /// let posts = Post::search("rust")
    ///     .when_some(category, |search, category| search.filter(Post::category_id.eq(category)))
    ///     .get()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn when_some<V>(self, value: Option<V>, clauses: impl FnOnce(Self, V) -> Self) -> Self {
        match value {
            Some(value) => clauses(self, value),
            None => self,
        }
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
    /// An engine's filter option, Meilisearch's `filter`, Typesense's `filter_by`, or
    /// Turbopuffer's `filters`, joins the search's own filters with `and` rather than replacing
    /// them, so it can't widen a search past a filter such as a tenant's. A Typesense `query_by`
    /// option leaves out Laravel's `query_by_weights`, `prefix`, and `num_typos`, which name
    /// Laravel's fields, unless the options set them too.
    ///
    /// Laravel pages every search itself, so a search fails when it runs with an option that
    /// pages: `page`, `hitsPerPage`, `per_page`, `offset`, `limit`, or `top_k`. Size the page
    /// with [`limit`](Self::limit) or [`paginate`](Self::paginate) instead.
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
    /// A text or semantic search returns the engine's one answer. A hybrid search sends its text
    /// query and its semantic query in one request, so it returns their answers, the text
    /// answers first, under `results`. Meilisearch and Turbopuffer answer each query once, and
    /// Typesense answers each in four pages of 250:
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::search::Searchable;
    /// # #[model(searchable)]
    /// # pub struct Post {
    /// #     pub id: i64,
    /// #     #[search]
    /// #     pub title: String,
    /// #     #[search(embedding, dimensions = 1536)]
    /// #     pub embedding: Option<laravel::db::Vector>,
    /// # }
    /// # impl Searchable for Post {}
    /// # async fn example() -> laravel::Result<()> {
    /// let response = Post::search("pasta").hybrid().raw().await?;
    ///
    /// // On Meilisearch, the hits of each query...
    /// let text_hits = &response["results"][0]["hits"];
    /// let semantic_hits = &response["results"][1]["hits"];
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does, and on the `database` engine, which runs a query rather
    /// than sending a request.
    #[track_caller]
    pub fn raw(&self) -> BoxFuture<'static, Result<Json>> {
        let search = self.clone();
        Box::pin(returned_here(async move {
            match search.prepare().await? {
                Prepared::Database(_) | Prepared::Fused(_) => Err(crate::error::fail(format!(
                    "the `database` engine runs a search of `{}` as a query, so it has no response for `raw`; use \
                     `get` or `keys`",
                    M::META.name
                ))),
                Prepared::Engine(engine, request) => Ok(engine.search(&Index::of::<M>(), &request).await?.raw),
            }
        }))
    }

    /// Return the results, in the engine's order.
    ///
    /// # Errors
    ///
    /// Fails when the terms are blank, when a filter or an order breaks the rules above, when a
    /// semantic or hybrid search can't run, or when the engine, the embedder, or the database
    /// fails.
    #[track_caller]
    pub fn get(&self) -> BoxFuture<'static, Result<Vec<M>>> {
        let search = self.clone();
        Box::pin(returned_here(async move {
            match search.prepare().await? {
                Prepared::Database(query) => query.get().await,
                Prepared::Fused(rankings) => load(&search.base, rankings.window(0, search.limit).keys).await,
                Prepared::Engine(engine, request) => {
                    let hits = engine.search(&Index::of::<M>(), &request).await?;
                    load(&search.base, hits.keys).await
                }
            }
        }))
    }

    /// Return the first result, or `None` when nothing matches.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does.
    #[track_caller]
    pub fn first(&self) -> BoxFuture<'static, Result<Option<M>>> {
        let results = self.clone().limit(1).get();
        Box::pin(async move { Ok(results.await?.into_iter().next()) })
    }

    /// Return the keys of the results, in the engine's order, without loading the models.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does.
    #[track_caller]
    pub fn keys(&self) -> BoxFuture<'static, Result<Vec<M::Key>>> {
        let search = self.clone();
        Box::pin(returned_here(async move {
            match search.prepare().await? {
                Prepared::Database(query) => query.pluck(M::META.key).await,
                Prepared::Fused(rankings) => decode::<M>(&rankings.window(0, search.limit).keys),
                Prepared::Engine(engine, request) => {
                    decode::<M>(&engine.search(&Index::of::<M>(), &request).await?.keys)
                }
            }
        }))
    }

    /// Return the page of results that the request's `page` query parameter asks for, with
    /// `per_page` results on each page and the total from the engine.
    ///
    /// The page links keep the request's whole query string, so page 2 of `?q=rust` keeps
    /// `q=rust`. The search ignores [`limit`](Self::limit). A hybrid search's pages share its
    /// 1,000 results at most, so a page after them is empty.
    ///
    /// # Errors
    ///
    /// Awaiting the page fails as [`get`](Self::get) does.
    #[track_caller]
    pub fn paginate(&self, per_page: u64) -> Paginate<Paginator<M>> {
        let search = self.clone();
        let caller = Location::caller();
        paginate_with(per_page, move |offset, limit| {
            Box::pin(
                async move {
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
                        Prepared::Fused(rankings) => {
                            let hits = rankings.window(offset, Some(limit));
                            Ok((load(&search.base, hits.keys).await?, hits.total))
                        }
                        Prepared::Engine(engine, request) => {
                            let hits = engine
                                .search(&Index::of::<M>(), &request.window(offset, limit, true))
                                .await?;
                            Ok((load(&search.base, hits.keys).await?, hits.total))
                        }
                    }
                }
                .map_err(move |error: crate::Error| error.returned_at(caller)),
            )
        })
    }

    /// Return a page of results that knows only whether another page follows, as
    /// [`paginate`](Self::paginate) does, without counting every result.
    ///
    /// # Errors
    ///
    /// Awaiting the page fails as [`get`](Self::get) does.
    #[track_caller]
    pub fn simple_paginate(&self, per_page: u64) -> Paginate<SimplePaginator<M>> {
        let search = self.clone();
        let caller = Location::caller();
        simple_paginate_with(per_page, move |offset, limit| {
            Box::pin(
                async move {
                    match search.unlimited().prepare().await? {
                        Prepared::Database(query) => query.offset(offset).limit(limit).get().await,
                        Prepared::Fused(rankings) => {
                            load(&search.base, rankings.window(offset, Some(limit)).keys).await
                        }
                        Prepared::Engine(engine, request) => {
                            let Hits { keys, .. } = engine
                                .search(&Index::of::<M>(), &request.window(offset, limit, false))
                                .await?;
                            load(&search.base, keys).await
                        }
                    }
                }
                .map_err(move |error: crate::Error| error.returned_at(caller)),
            )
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
        let model = M::META.name;
        // The terms usually come from a reader, so the error answers 422 with a sentence for them,
        // and the advice for the developer stays in its context, which the response leaves out...
        if self.terms.trim().is_empty() {
            return Err(
                crate::abort_with(422, "Enter something to search for.").context(format!(
                    "`{model}::search` needs search terms, and they're empty; handle an empty query before calling \
                     `search`, such as by listing the rows with `{model}::query()`"
                )),
            );
        }
        let mut options: Vec<&String> = self.options.keys().collect();
        options.sort();
        if let Some(option) = options.into_iter().find(|option| PAGING.contains(&option.as_str())) {
            return Err(crate::error::fail(format!(
                "a search's `options` sets `{option}`, but Laravel pages every search itself; size the page with \
                 `limit` or `paginate` instead"
            )));
        }
        let index = Index::of::<M>();
        let rules = Rules::<M>::new(&index);
        let mut filters = self
            .filters
            .iter()
            .map(|filter| rules.filter(filter))
            .collect::<Result<Vec<Filter>>>()?;
        let sort: Vec<Sort> = self
            .orders
            .iter()
            .map(|order| rules.order(order))
            .collect::<Result<_>>()?;
        let what = mode_name::<S>();
        if S::KIND != ModeKind::Text {
            self.check_meaning(&sort)?;
        }
        let engine = engine::current().await?;
        if engine.is_none() && S::KIND != ModeKind::Text {
            // The database compares the model's own embeddings. A remote engine may embed the
            // documents itself, and fails when it doesn't...
            if index.embedding().is_none() {
                return Err(semantic::no_embedding_field(what, model));
            }
            engine::database::compares_vectors(&self.base, what)?;
        }
        let ranking = match S::KIND {
            ModeKind::Text => Ranking::Text,
            ModeKind::Semantic | ModeKind::Hybrid => {
                // The `discard` engine finds nothing, so it doesn't embed the terms.
                let vector = match index.embedding() {
                    Some(_) if !engine::discards() => semantic::embed(&index, model, what, vec![self.terms.clone()])
                        .await?
                        .pop(),
                    _ => None,
                };
                if S::KIND == ModeKind::Semantic {
                    Ranking::Semantic {
                        vector,
                        min_similarity: self.least_similarity,
                    }
                } else {
                    Ranking::Hybrid {
                        vector,
                        min_similarity: self.least_similarity,
                        text_weight: self.ranking_weights.0,
                        semantic_weight: self.ranking_weights.1,
                    }
                }
            }
        };
        let request = Search {
            terms: self.terms.clone(),
            ranking,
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

        let Some(engine) = engine else {
            return self.on_database(&index, request).await;
        };
        Ok(Prepared::Engine(engine, Box::new(request)))
    }

    /// Fail unless a semantic or hybrid search has no order, a similarity from 0 to 1, and
    /// positive weights.
    fn check_meaning(&self, sort: &[Sort]) -> Result<()> {
        let (model, what) = (M::META.name, mode_name::<S>());
        if let Some(order) = sort.first() {
            return Err(crate::error::fail(format!(
                "a {what} of `{model}` ranks its matches by similarity, so it can't also order them by `{}`; \
                 remove `order_by`, `latest`, or `oldest`, or search with text alone",
                order.field
            )));
        }
        if !(0.0..=1.0).contains(&self.least_similarity) {
            return Err(crate::error::fail(format!(
                "`min_similarity` takes a cosine similarity from 0 to 1, but the search of `{model}` passed {}",
                self.least_similarity
            )));
        }
        let (text, meaning) = self.ranking_weights;
        if S::KIND == ModeKind::Hybrid && !(text > 0.0 && meaning > 0.0) {
            return Err(crate::error::fail(format!(
                "`weights` takes positive weights, but the search of `{model}` passed {text} and {meaning}"
            )));
        }

        Ok(())
    }

    /// What answers `request` on the `database` engine: a model query for a text or a semantic
    /// search, and the fused keys of a hybrid search.
    async fn on_database(&self, index: &Index, request: Search) -> Result<Prepared<M>> {
        let base = self.base.clone();
        Ok(match &request.ranking {
            Ranking::Semantic {
                vector: Some(vector),
                min_similarity,
            } => Prepared::Database(Box::new(engine::database::semantic(
                base,
                index,
                &self.filters,
                vector,
                *min_similarity,
                &request,
            )?)),
            Ranking::Hybrid {
                vector: Some(vector),
                min_similarity,
                text_weight,
                semantic_weight,
            } => {
                let window = Search {
                    offset: 0,
                    limit: Some(semantic::FUSED as u64),
                    ..request.clone()
                };
                let text = engine::database::query(base.clone(), index, &self.filters, &[], &window)?;
                let meaning = engine::database::semantic(base, index, &self.filters, vector, *min_similarity, &window)?;
                Prepared::Fused(Rankings {
                    first: super::engines::searched_key_value(index, request.terms.trim()),
                    text: keys_of::<M>(&text.pluck(M::META.key).await?)?,
                    text_weight: *text_weight,
                    semantic: keys_of::<M>(&meaning.pluck(M::META.key).await?)?,
                    semantic_weight: *semantic_weight,
                })
            }
            _ => Prepared::Database(Box::new(engine::database::query(
                base,
                index,
                &self.filters,
                &self.orders,
                &request,
            )?)),
        })
    }
}

/// The options that page a search on one engine or another, which `options` can't set.
const PAGING: [&str; 6] = ["hitsPerPage", "limit", "offset", "page", "per_page", "top_k"];

/// What answers a search: the model query that the `database` engine runs, the two rankings of a
/// hybrid search on the `database` engine, or an engine.
enum Prepared<M> {
    Database(Box<Builder<M>>),
    Fused(Rankings),
    Engine(Arc<dyn ErasedEngine>, Box<Search>),
}

/// A hybrid search's text and semantic keys on the `database` engine, best first, with their
/// weights, and the key that the terms are, whose row comes first.
struct Rankings {
    first: Option<Json>,
    text: Vec<Json>,
    text_weight: f64,
    semantic: Vec<Json>,
    semantic_weight: f64,
}

impl Rankings {
    /// The fused keys of `limit` results after `offset`, and how many fused results there are.
    fn window(&self, offset: u64, limit: Option<u64>) -> Hits {
        semantic::fuse(
            &[(&self.text, self.text_weight), (&self.semantic, self.semantic_weight)],
            self.first.as_ref(),
            offset,
            limit,
        )
    }
}

fn keys_of<M: Model>(keys: &[M::Key]) -> Result<Vec<Json>> {
    keys.iter().map(key_json::<M>).collect()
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

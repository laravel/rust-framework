//! Queries that return models: the terminal methods of `Builder<M>`.

use std::borrow::Borrow;
use std::panic::Location;
use std::sync::Arc;

use futures_util::TryStreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use super::relation::{Loader, load_all};
use super::{Column, Model, ModelNotFound, QueryTable, Timestamps};
use crate::Result;
use crate::db::{Builder, ColumnName, Condition, Decode, ExprKind, IntoExpr, col};
use crate::db::{On, Source, read};
use crate::pagination::{CursorPaginator, Paginate, Paginator, SimplePaginator};

/// A query of `M`.
#[doc(hidden)]
pub fn __query<M: Model>() -> Builder<M> {
    let mut query = Builder::new(on::<M>(), Source::from(M::META.table));
    query.timestamps = Timestamps::of::<M>();
    query.model_table = Some(M::META.table);
    query
}

/// The connection that queries of `M` run on.
pub(crate) fn on<M: Model>() -> On {
    match M::META.connection {
        Some(name) => On::Named(name.to_owned()),
        None => On::Default,
    }
}

/// The connection a model was read from, as Laravel Classic models remember theirs, so its writes
/// and the queries of its relations run there too. `#[model]` adds it to the struct as a hidden
/// field. It takes no part in comparing, ordering, or hashing models.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct __Connection(Option<Arc<str>>);

impl __Connection {
    #[doc(hidden)]
    pub fn __read_from(name: &Arc<str>) -> Self {
        Self(Some(Arc::clone(name)))
    }

    /// The name of the connection the model was read from, if it was read from a named one.
    #[doc(hidden)]
    pub fn name(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// `query`, of the models related to a model read from this connection, on this connection,
    /// unless the query names its own, as a related model's `#[model(connection)]` does.
    pub(crate) fn relate<N>(&self, mut query: Builder<N>) -> Builder<N> {
        if let (Some(name), On::Default) = (&self.0, &query.on) {
            query.on = On::Named(name.to_string());
        }
        query
    }
}

/// Whether `model` and `other` are the same row: they have the same key, and their writes go to
/// the same connection.
#[doc(hidden)]
pub fn __is<M: Model>(model: &M, other: &M) -> bool {
    let connection = |model: &M| model.__connection().name().or(M::META.connection).map(str::to_owned);
    let same_connection = match (connection(model), connection(other)) {
        (Some(name), Some(other)) => name == other,
        (None, None) => true,
        // A model that a cache or a request deserialized doesn't know its connection, so its writes
        // go to the default one...
        (Some(name), None) | (None, Some(name)) => name == crate::db::manager().default_connection_name(),
    };
    same_connection && M::META.key.get(model) == M::META.key.get(other)
}

impl PartialEq for __Connection {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for __Connection {}

impl PartialOrd for __Connection {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for __Connection {
    fn cmp(&self, _other: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

impl std::hash::Hash for __Connection {
    fn hash<H: std::hash::Hasher>(&self, _state: &mut H) {}
}

/// `M`'s table as a `db::table` query, on `M`'s connection and with its timestamps, for writes of
/// rows that aren't read back as models.
pub(crate) fn table_of<M: Model>() -> Builder {
    let mut table = __query::<M>().retyped::<()>();
    table.timestamps = Timestamps::of::<M>();
    table
}

/// A query of `M` on the connection `model` was read from, for the model's own writes and reloads.
#[doc(hidden)]
pub fn query_of<M: Model>(model: &M) -> Builder<M> {
    let mut query = __query::<M>();
    if let Some(name) = &model.__connection().0 {
        query.on = On::Named(name.to_string());
    }
    query
}

/// `models` with the relations of `loaders` loaded.
async fn loaded<M>(
    loaders: Vec<Arc<dyn Loader<M>>>,
    mut models: Vec<M>,
    location: &'static Location<'static>,
) -> Result<Vec<M>> {
    load_all(&loaders, &mut models, location).await?;
    Ok(models)
}

/// Select each column of another table that `query` orders by, such as `authors.name`, under an
/// alias such as `authors_name`, and order by the alias, so each row holds the column for the
/// cursor beside the model's own columns, which may share its name.
fn select_joined_orders<M: Model>(query: &mut Builder<M>) {
    for order in &mut query.select.order_by {
        let ExprKind::Column(column) = &order.expr.0 else {
            continue;
        };
        let (Some(table), ColumnName::Named(name)) = (column.qualifiers.last(), &column.name) else {
            continue;
        };
        if column.qualifiers.join(".") == M::META.table {
            continue;
        }
        let alias = format!("{table}_{name}");
        query.select.columns.push(order.expr.clone().alias(alias.clone()));
        order.expr = col(alias);
    }
}

/// The condition that matches the row with `key`.
#[doc(hidden)]
pub fn key_is<M: Model>(key: impl IntoExpr) -> Condition {
    M::META.key.expr().eq(key)
}

/// Methods that map rows into the query's model.
impl<M: Model> Builder<M> {
    /// Run the query and return every matching model.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct User { pub id: i64, pub votes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let users: Vec<User> = User::query().filter(User::votes.gt(100)).get().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn get(&self) -> impl Future<Output = Result<Vec<M>>> + Send + use<M> {
        let location = self.call_site();
        let loaders = self.eager.clone();
        let rows = self.model_rows().rows();
        async move {
            let (rows, reader) = rows.await?;
            let mut models = Vec::with_capacity(rows.len());
            for row in &rows {
                models.push(reader.read(row)?);
            }

            loaded(loaders, models, location).await
        }
    }

    /// Count the matching models, then fetch the requested page of `per_page` models, with the query's
    /// relations loaded. The page comes from the current request's `page` query parameter, and a
    /// page size of 0 is 1. When the page is past the last match, it runs only the count.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub title: String }
    /// # async fn example() -> laravel::Result<()> {
    /// let posts = Post::query().order_by(Post::id.desc()).paginate(15).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn paginate(&self, per_page: u64) -> Paginate<Paginator<M>> {
        let query = self.clone().called_at(self.call_site());
        crate::pagination::paginate(query, per_page, |page| Box::pin(page.get()))
    }

    /// Fetch the requested page of `per_page` models, with the query's relations loaded, without
    /// counting every matching model. It fetches one model more than the page holds, to learn
    /// whether another page follows.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn simple_paginate(&self, per_page: u64) -> Paginate<SimplePaginator<M>> {
        let query = self.clone().called_at(self.call_site());
        crate::pagination::simple_paginate(query, per_page, |page| Box::pin(page.get()))
    }

    /// Fetch the page of `per_page` models after the current request's `cursor` query parameter,
    /// with the query's relations loaded. A page's cursor holds the ordered columns' values of its
    /// last model, so the next page starts after it. A query with no `order_by` is ordered by the
    /// model's key. See [`Builder::cursor_paginate`](crate::db::Builder::cursor_paginate).
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model] pub struct Post { pub id: i64, pub created_at: Timestamp }
    /// # async fn example() -> laravel::Result<()> {
    /// let posts = Post::query()
    ///     .order_by(Post::created_at.desc())
    ///     .order_by(Post::id.desc())
    ///     .cursor_paginate(15)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails before running a query when the query has a `union`, or orders by a column of an
    /// `Option` type, by an expression that isn't a column or a select alias, or by two columns
    /// that a row holds under one name, such as `posts.id` and `users.id`. Fails after the query
    /// when a row lacks an ordered column, such as a joined table's column that the query doesn't
    /// select, or holds NULL in one. Also fails when the connection can't be resolved, or on query
    /// or mapping errors.
    #[track_caller]
    pub fn cursor_paginate(&self, per_page: u64) -> Paginate<CursorPaginator<M>> {
        let location = self.call_site();
        let loaders = self.eager.clone();
        let mut query = self.clone().called_at(location);
        if query.select.order_by.is_empty() {
            query.select.order_by.push(M::META.key.asc());
        }
        select_joined_orders::<M>(&mut query);
        let connection = query.connection_name();
        crate::pagination::cursor_paginate(
            query,
            per_page,
            |page| Box::pin(page.model_rows().into_query().select()),
            move |rows| {
                Box::pin(async move {
                    let models = rows
                        .iter()
                        .map(|row| read(row, connection.as_ref()))
                        .collect::<Result<Vec<_>>>()?;
                    loaded(loaders, models, location).await
                })
            },
        )
    }

    /// The first matching model, or `None` when no row matches.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn first(&self) -> impl Future<Output = Result<Option<M>>> + Send + use<M> {
        let location = self.call_site();
        let loaders = self.eager.clone();
        let row = self.model_rows().first_row();
        async move {
            let mut model: Option<M> = match row.await? {
                Some((row, reader)) => Some(reader.read(&row)?),
                None => None,
            };
            load_all(&loaders, model.as_mut_slice(), location).await?;
            Ok(model)
        }
    }

    /// The first matching model.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Flight { pub id: i64, pub legs: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let flight = Flight::query().filter(Flight::legs.gt(3)).first_or_fail().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails with [`ModelNotFound`], a 404, when no row matches. Also fails when the connection
    /// can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn first_or_fail(&self) -> impl Future<Output = Result<M>> + Send + use<M> {
        let location = self.call_site();
        let first = self.first();
        async move {
            first
                .await?
                .ok_or_else(|| crate::Error::from(ModelNotFound::first::<M>()).at(location))
        }
    }

    /// The model whose key is `key`, or `None`.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct User { pub id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let user: Option<User> = User::query().find(42).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find<K: Borrow<M::Key> + IntoExpr>(
        &self,
        key: K,
    ) -> impl Future<Output = Result<Option<M>>> + Send + use<M, K> {
        self.clone().filter(key_is::<M>(key)).first()
    }

    /// The model whose key is `key`.
    ///
    /// # Errors
    /// Fails with [`ModelNotFound`], a 404, when no row has the key. Also fails when the
    /// connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find_or_fail<K: Borrow<M::Key> + IntoExpr>(
        &self,
        key: K,
    ) -> impl Future<Output = Result<M>> + Send + use<M, K> {
        let location = Location::caller();
        let missing = ModelNotFound::new::<M>(key.borrow());
        let found = self.find(key);
        async move { found.await?.ok_or_else(|| crate::Error::from(missing).at(location)) }
    }

    /// The models whose keys are in `keys`, in the order the database returns them.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find_many<K: IntoIterator<Item: Borrow<M::Key> + IntoExpr>>(
        &self,
        keys: K,
    ) -> impl Future<Output = Result<Vec<M>>> + Send + use<M, K> {
        let keys: Vec<_> = keys.into_iter().map(IntoExpr::into_expr).collect();
        self.clone().filter(M::META.key.expr().is_in(keys)).get()
    }

    /// One column of every matching row, as the column's type. An `Option` column returns a `None`
    /// for each NULL. The query of a `#[belongs_to_many]` relation's related models also plucks a
    /// column of its [`JoinRow`](super::JoinRow), such as `Membership::expires_at`.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub slug: String, pub featured: bool }
    /// # async fn example() -> laravel::Result<()> {
    /// let slugs = Post::query().filter(Post::featured.eq(true)).pluck(Post::slug).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn pluck<C: QueryTable<M>, T: Decode + Send + 'static>(
        &self,
        column: Column<C, T>,
    ) -> BoxFuture<'static, Result<Vec<T>>> {
        self.retyped::<()>().pluck(column)
    }

    /// The first row's value of one column, as the column's type, or `None` when no row matches.
    /// An `Option` column returns `Some(None)` when the value is NULL. It takes a join row's column
    /// as [`pluck`](Self::pluck) does.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub slug: String }
    /// # async fn example() -> laravel::Result<()> {
    /// let slug = Post::query().filter(Post::id.eq(1)).value(Post::slug).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn value<C: QueryTable<M>, T: Decode + Send + 'static>(
        &self,
        column: Column<C, T>,
    ) -> BoxFuture<'static, Result<Option<T>>> {
        let values = self.retyped::<()>().limit(1).pluck(column);
        Box::pin(async move { Ok(values.await?.into_iter().next()) })
    }

    /// The only matching model.
    ///
    /// # Errors
    /// Fails with [`RecordNotFound`](crate::db::RecordNotFound), a 404, when no row matches, and
    /// with [`MultipleRecordsFound`](crate::db::MultipleRecordsFound), a 500, when several rows
    /// match. Also fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn sole(&self) -> impl Future<Output = Result<M>> + Send + use<M> {
        let location = self.call_site();
        let loaders = self.eager.clone();
        let row = self.model_rows().sole::<M>();
        async move {
            let mut model = row.await?;
            load_all(&loaders, std::slice::from_mut(&mut model), location).await?;
            Ok(model)
        }
    }

    /// The query that reads the models' rows: the model's own columns unless the query selects
    /// others, and the columns its loaders match by.
    pub(super) fn model_rows(&self) -> Builder {
        let mut query = self.retyped::<()>();
        // Qualified, because a joined table's columns would replace the model's columns of the same
        // names, such as `id`. Columns from `add_select` follow the model's.
        query
            .select
            .columns
            .insert(0, col(format!("{}.*", M::META.table)).into());
        query
    }

    /// Stream the matching models from one query, without loading them all.
    ///
    /// # Errors
    /// Fails when the query loads relations, which `cursor` can't do because it reads one row at a
    /// time; use [`Self::lazy_by_id`] instead. Also fails as [`Builder::cursor`] does.
    #[track_caller]
    pub fn cursor(&self) -> BoxStream<'static, Result<M>> {
        if !self.eager.is_empty() {
            let message = "`cursor` reads one row at a time, so it can't load relations; use `lazy_by_id` instead";
            let error = crate::error::fail(message).at(Location::caller());
            return Box::pin(futures_util::stream::once(async { Err(error) }));
        }
        self.model_rows().cursor::<M>()
    }

    /// Stream pages of `size` models, fetched with a limit and an offset. The query needs an
    /// `order_by`, as [`Builder::chunk`] does.
    ///
    /// # Errors
    /// Fails as [`Builder::chunk`] does.
    #[track_caller]
    pub fn chunk(&self, size: u64) -> BoxStream<'static, Result<Vec<M>>> {
        self.loading(self.model_rows().chunk::<M>(size))
    }

    /// Stream pages of `size` models ordered by their integer key, each page starting after the
    /// last key of the previous page, so pages stay correct when the loop body updates or deletes
    /// rows. This replaces the query's ordering.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct User { pub id: i64, pub active: bool }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::stream::TryStreamExt;
    ///
    /// let mut pages = User::query().filter(User::active.eq(false)).chunk_by_id(100);
    /// while let Some(users) = pages.try_next().await? {
    ///     for user in users {
    ///         user.delete().await?;
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails as [`Builder::chunk_by_id`] does, and when the key isn't an integer.
    #[track_caller]
    pub fn chunk_by_id(&self, size: u64) -> BoxStream<'static, Result<Vec<M>>> {
        self.loading(self.model_rows().chunk_by_id::<M>(size, M::META.key.expr()))
    }

    /// Stream pages of `size` models as [`Self::chunk_by_id`] does, from the largest key down, so
    /// the newest rows come first.
    ///
    /// # Errors
    /// Fails as [`Self::chunk_by_id`] does.
    #[track_caller]
    pub fn chunk_by_id_desc(&self, size: u64) -> BoxStream<'static, Result<Vec<M>>> {
        self.loading(self.model_rows().chunk_by_id::<M>(size, M::META.key.expr().desc()))
    }

    /// Stream models one at a time, fetched in pages of `size` like [`Self::chunk_by_id`].
    ///
    /// # Errors
    /// Fails as [`Self::chunk_by_id`] does.
    #[track_caller]
    pub fn lazy_by_id(&self, size: u64) -> BoxStream<'static, Result<M>> {
        one_at_a_time(self.chunk_by_id(size))
    }

    /// Stream models one at a time, from the largest key down, fetched in pages of `size` like
    /// [`Self::chunk_by_id_desc`].
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub title: String }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::stream::TryStreamExt;
    ///
    /// let mut newest_first = Post::query().lazy_by_id_desc(500);
    /// while let Some(post) = newest_first.try_next().await? {
    ///     println!("{}", post.title);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails as [`Self::chunk_by_id`] does.
    #[track_caller]
    pub fn lazy_by_id_desc(&self, size: u64) -> BoxStream<'static, Result<M>> {
        one_at_a_time(self.chunk_by_id_desc(size))
    }

    /// `pages` with the query's relations loaded into each page.
    #[track_caller]
    fn loading(&self, pages: BoxStream<'static, Result<Vec<M>>>) -> BoxStream<'static, Result<Vec<M>>> {
        let loaders = self.eager.clone();
        let location = self.call_site();
        Box::pin(pages.and_then(move |models| loaded(loaders.clone(), models, location)))
    }
}

/// The models of `pages`, one at a time.
fn one_at_a_time<M: Send + 'static>(mut pages: BoxStream<'static, Result<Vec<M>>>) -> BoxStream<'static, Result<M>> {
    Box::pin(async_stream::try_stream! {
        while let Some(page) = pages.try_next().await? {
            for model in page {
                yield model;
            }
        }
    })
}

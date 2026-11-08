//! Queries that return models: the terminal methods of `Builder<M>`.

use std::borrow::Borrow;
use std::panic::Location;
use std::sync::Arc;

use futures_util::TryStreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use super::relation::{Loader, load_all};
use super::{Column, Model, ModelNotFound, Timestamps};
use crate::Result;
use crate::db::{Builder, Condition, Decode, IntoExpr, col};
use crate::db::{On, Source};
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

/// `models` with the relations of `loaders` loaded.
async fn loaded<M>(
    loaders: Vec<Arc<dyn Loader<M>>>,
    mut models: Vec<M>,
    location: &'static Location<'static>,
) -> Result<Vec<M>> {
    load_all(&loaders, &mut models, location).await?;
    Ok(models)
}

/// The condition that matches the row with `key`.
pub(crate) fn key_is<M: Model>(key: impl IntoExpr) -> Condition {
    M::META.key.expr().eq(key)
}

/// Methods that map rows into the query's model.
impl<M: Model> Builder<M> {
    /// Run the query and return every matching model.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, pub votes: i64 }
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
        let rows = self.model_rows().get::<M>();
        async move { loaded(loaders, rows.await?, location).await }
    }

    /// Count the matching models, then fetch the requested page of `per_page` models, with the query's
    /// relations loaded. The page comes from the current request's `page` query parameter, and a
    /// page size of 0 is 1. When the page is past the last match, it runs only the count.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone, serde::Serialize)] pub struct Post { pub id: i64, pub title: String }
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
    /// # #[model] #[derive(Clone, serde::Serialize)] pub struct Post { pub id: i64, pub created_at: Timestamp }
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
        crate::pagination::cursor_paginate(
            query,
            per_page,
            |page| Box::pin(page.model_rows().into_query().select()),
            move |rows| {
                Box::pin(async move {
                    let models = rows.iter().map(M::from_row).collect::<Result<Vec<_>>>()?;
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
        let row = self.model_rows().first::<M>();
        async move {
            let mut model = row.await?;
            load_all(&loaders, model.as_mut_slice(), location).await?;
            Ok(model)
        }
    }

    /// The model whose key is `key`, or `None`. The key may be owned or borrowed.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64 }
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

    /// The model whose key is `key`. The key may be owned or borrowed.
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

    /// The models whose keys are in `keys`, in the order the database returns them. The keys may
    /// be owned or borrowed, such as an array of keys or a reference to a vector of keys.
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
    /// for each NULL.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub slug: String, pub featured: bool }
    /// # async fn example() -> laravel::Result<()> {
    /// let slugs = Post::query().filter(Post::featured.eq(true)).pluck(Post::slug).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn pluck<T: Decode + Send + 'static>(&self, column: Column<M, T>) -> BoxFuture<'static, Result<Vec<T>>> {
        self.retyped::<()>().pluck(column)
    }

    /// The first row's value of one column, as the column's type, or `None` when no row matches.
    /// An `Option` column returns `Some(None)` when the value is NULL.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub slug: String }
    /// # async fn example() -> laravel::Result<()> {
    /// let slug = Post::query().filter(Post::id.eq(1)).value(Post::slug).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn value<T: Decode + Send + 'static>(&self, column: Column<M, T>) -> BoxFuture<'static, Result<Option<T>>> {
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
            let error = crate::abort_with(500, message).at(Location::caller());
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
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, pub active: bool }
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

    /// Stream models one at a time, fetched in pages of `size` like [`Self::chunk_by_id`].
    ///
    /// # Errors
    /// Fails as [`Self::chunk_by_id`] does.
    #[track_caller]
    pub fn lazy_by_id(&self, size: u64) -> BoxStream<'static, Result<M>> {
        let mut pages = self.chunk_by_id(size);
        Box::pin(async_stream::try_stream! {
            while let Some(page) = pages.try_next().await? {
                for model in page {
                    yield model;
                }
            }
        })
    }

    /// `pages` with the query's relations loaded into each page.
    #[track_caller]
    fn loading(&self, pages: BoxStream<'static, Result<Vec<M>>>) -> BoxStream<'static, Result<Vec<M>>> {
        let loaders = self.eager.clone();
        let location = self.call_site();
        Box::pin(pages.and_then(move |models| loaded(loaders.clone(), models, location)))
    }
}

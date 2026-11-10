//! Relations: their definitions, eager loading, and the conditions that filter by related rows.

use std::any::{Any, TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::panic::Location;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::future::BoxFuture;

use super::loaded::Slot;
use super::query::__query;
use super::{Column, CreateBuilder, Entries, ManyToMany, Model, Parent};
use crate::Result;
use crate::db::identifier::TableName;
use crate::db::{AnyRow, Builder, Condition, Decode, Expr, FromRow, IntoCondition, IntoExpr, Requalify, Source};
use crate::db::{SourceKind, col, exists, row_number};

/// The most keys that one eager-loading query binds. Larger key lists run as several queries, so
/// none exceeds a database's limit on bound parameters...
const CHUNK: usize = 1000;

const THROUGH: &str = "laravel_through_key";
const ROW: &str = "laravel_row";
const RANKED: &str = "laravel_ranked";
const COUNT: &str = "laravel_count";

/// A relation method used as a value, such as `User::posts`, which names the relation in `with`,
/// `has`, and `with_count`.
///
/// `#[model]` generates a method for each relation field, and the method is the relation. A
/// relation method of `User` takes `&User`, so a `User` query only takes relations of `User`:
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::model::{HasMany, Relation, model};
///
/// #[model]
/// #[derive(Clone)]
/// pub struct User {
///     pub id: i64,
///     #[has_many]
///     pub posts: HasMany<Post>,
/// }
///
/// #[model]
/// #[derive(Clone)]
/// pub struct Post {
///     pub id: i64,
///     pub user_id: i64,
///     pub votes: i64,
///     #[has_many]
///     pub comments: HasMany<Comment>,
/// }
///
/// #[model]
/// #[derive(Clone)]
/// pub struct Comment {
///     pub id: i64,
///     pub post_id: i64,
/// }
///
/// let users = User::query()
///     .filter(User::posts.exists() | User::id.eq(1))
///     .with(User::posts.with(Post::comments))
///     .with(User::posts.query(|posts| posts.filter(Post::votes.gt(10)).limit(3)))
///     .get()
///     .await?;
/// # Ok(()) }
/// ```
///
/// A relation of another model doesn't compile:
///
/// ```compile_fail
/// # use laravel::model::{HasMany, model};
/// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] #[derive(Clone)] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().with(Post::comments);
/// ```
///
/// ```compile_fail
/// # use laravel::model::{HasMany, model};
/// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] #[derive(Clone)] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().has(Post::comments);
/// ```
///
/// ```compile_fail
/// # use laravel::model::{HasMany, model};
/// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] #[derive(Clone)] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().with((User::posts, Post::comments));
/// ```
///
/// A nested relation must be a relation of the related model:
///
/// ```compile_fail
/// # use laravel::model::{HasMany, Relation, model};
/// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64 }
/// let query = User::query().with(User::posts.with(User::posts));
/// ```
///
/// The methods `with`, `query`, and `exists` need this trait in scope. `laravel::prelude` brings
/// it in.
///
/// The trait is implemented for every function from `&M` to a model query, so the compiler checks
/// the parent and related models. A function that `#[model]` didn't generate for a relation field
/// panics when a query takes it.
pub trait Relation<M: Model>: Copy + Send + Sync + 'static {
    /// The model the relation returns.
    type Related: Model;

    /// Load this relation and, into each related model, `relations`: one relation, or a tuple of
    /// them, such as `Post::comments.with((Comment::author, Comment::likes))`.
    ///
    /// # Panics
    /// Panics when `self`, or one of `relations`, isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn with(self, relations: impl IntoEager<Self::Related>) -> Eager<M, Self::Related> {
        Eager::new(self.__relation(), __query::<Self::Related>()).with(relations)
    }

    /// Load this relation with the related query's clauses, such as filters, an ordering, and a
    /// limit. A limit and an offset apply to each parent's models, in the query's order or else by
    /// key. They use the `row_number()` window function, which needs SQLite 3.25, MySQL 8.0, or
    /// MariaDB 10.2 or later.
    ///
    /// # Panics
    /// Panics when `self` isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn query(self, clauses: impl FnOnce(Builder<Self::Related>) -> Builder<Self::Related>) -> Eager<M, Self::Related> {
        Eager::new(self.__relation(), __query::<Self::Related>()).query(clauses)
    }

    /// The condition that a model has at least one related row, as a correlated `exists`
    /// subquery, to combine with `|` or nest in [`Builder::has_where`].
    ///
    /// # Panics
    /// Panics when `self` isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn exists(self) -> Condition {
        self.__relation().exists(__query::<Self::Related>())
    }

    #[doc(hidden)]
    #[track_caller]
    fn __relation(self) -> &'static dyn AnyRelation<M, Self::Related> {
        let relation = M::__relation(TypeId::of::<Self>())
            .and_then(|relation| relation.downcast_ref::<&'static dyn AnyRelation<M, Self::Related>>());
        let Some(relation) = relation else {
            panic!(
                "`{}` isn't a relation of `{}`; pass a method that `#[model]` generates for a relation field",
                type_name::<Self>(),
                M::META.name,
            );
        };
        *relation
    }
}

impl<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> Relation<M> for F {
    type Related = Q::Related;
}

/// Marks a model with a `#[belongs_to]` relation to `N`, which [`Factory::for_`](super::Factory::for_)
/// requires. `#[model]` implements it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `#[belongs_to]` relation to `{N}`",
    label = "expected a `#[belongs_to]` relation",
    note = "`for_` sets a `#[belongs_to]` parent; create other related models with `has`"
)]
pub trait __BelongsTo<N> {}

/// A `#[belongs_to]` relation method of `M`, which [`Factory::for_`](super::Factory::for_) takes.
#[doc(hidden)]
pub trait __BelongsToRelation<M: Model>: Relation<M> {}

impl<M, N, F> __BelongsToRelation<M> for F
where
    M: Model + __BelongsTo<N>,
    N: Model,
    F: Fn(&M) -> Builder<N> + Copy + Send + Sync + 'static,
{
}

/// Marks a model with a `#[has_one]` or `#[has_many]` relation to `N`, which
/// [`Factory::has`](super::Factory::has) requires for a factory of `N`. `#[model]` implements it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `#[has_one]`, `#[has_many]`, or `#[belongs_to_many]` relation to `{N}`",
    label = "expected a relation that creates related models",
    note = "`has` creates the models of a `#[has_one]`, `#[has_many]`, or `#[belongs_to_many]` relation; give a `#[belongs_to]` parent with `for_`"
)]
pub trait __Has<N> {}

/// Marks a model with a `#[has_many]` relation to `N`, which [`Factory::has`](super::Factory::has)
/// requires for `count` of a factory of `N`. `#[model]` implements it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `#[has_many]` relation to `{N}`",
    label = "expected a `#[has_many]` relation",
    note = "through a `#[has_one]` relation, `has` takes one factory, not `count(..)` of one"
)]
pub trait __HasMany<N> {}

/// What a relation method returns: a model query, or a [`ManyToMany`] for `#[belongs_to_many]`.
pub trait RelationQuery {
    /// The model the query returns.
    type Related: Model;

    /// `create` with what creating through the relation sets, such as its foreign key.
    #[doc(hidden)]
    fn __through(self, create: CreateBuilder<Self::Related>) -> CreateBuilder<Self::Related>;
}

impl<N: Model> RelationQuery for Builder<N> {
    type Related = N;

    fn __through(self, create: CreateBuilder<N>) -> CreateBuilder<N> {
        create.with_creates(self.creates)
    }
}

impl<P: Model, N: Model> RelationQuery for ManyToMany<P, N> {
    type Related = N;

    fn __through(self, create: CreateBuilder<N>) -> CreateBuilder<N> {
        self.attaching(create)
    }
}

/// A relation to load into the models of a query, with the clauses of its own query. Build one
/// with [`Relation::with`] or [`Relation::query`].
///
/// When `with` or `load` names one relation more than once, one query loads it. That query loads
/// the nested relations of every mention, and uses the clauses of the last mention that has them.
#[must_use = "an eager load does nothing until a query takes it"]
pub struct Eager<M: Model, N: Model> {
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N>,
    /// Whether `query` has clauses from [`Self::query`], which a later load of the relation keeps
    /// unless it has clauses too.
    has_clauses: bool,
}

impl<M: Model, N: Model> Eager<M, N> {
    const fn new(relation: &'static dyn AnyRelation<M, N>, query: Builder<N>) -> Self {
        Self {
            relation,
            query,
            has_clauses: false,
        }
    }

    /// Also load `relations` into each related model: one relation, or a tuple of them.
    ///
    /// # Panics
    /// Panics when one of `relations` isn't a relation method that `#[model]` generated.
    #[track_caller]
    pub fn with(mut self, relations: impl IntoEager<N>) -> Self {
        self.query = self.query.with(relations);
        self
    }

    /// Add clauses to the related query, as [`Relation::query`] does.
    pub fn query(mut self, clauses: impl FnOnce(Builder<N>) -> Builder<N>) -> Self {
        self.query = clauses(self.query);
        self.has_clauses = true;
        self
    }
}

/// The relations that [`Builder::with`], [`Builder::with_count`], and `load` take: a relation
/// method such as `User::posts`, an [`Eager`] built from one, or a tuple of up to eight of them,
/// such as `(Post::user, Post::comments)`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a relation of `{M}`",
    label = "expected a relation of `{M}`",
    note = "pass a relation method of `{M}`, such as `{M}::posts`, one with `.with(..)` or `.query(..)`, or a tuple of them"
)]
pub trait IntoEager<M: Model> {
    /// `query`, loading these relations too.
    #[doc(hidden)]
    fn __with(self, query: Builder<M>) -> Builder<M>;

    /// `query`, counting the related rows of these relations too.
    #[doc(hidden)]
    fn __with_count(self, query: Builder<M>) -> Builder<M>;
}

impl<M: Model, N: Model> IntoEager<M> for Eager<M, N> {
    fn __with(self, mut query: Builder<M>) -> Builder<M> {
        add(&mut query.eager, Arc::new(self));
        query
    }

    fn __with_count(self, mut query: Builder<M>) -> Builder<M> {
        query.eager.push(Arc::new(Counted(self)));
        query
    }
}

impl<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> IntoEager<M> for F {
    #[track_caller]
    fn __with(self, query: Builder<M>) -> Builder<M> {
        Eager::new(self.__relation(), __query::<Q::Related>()).__with(query)
    }

    #[track_caller]
    fn __with_count(self, query: Builder<M>) -> Builder<M> {
        Eager::new(self.__relation(), __query::<Q::Related>()).__with_count(query)
    }
}

macro_rules! tuple_eager {
    ($($relation:ident $value:ident),+) => {
        impl<M: Model, $($relation: IntoEager<M>),+> IntoEager<M> for ($($relation,)+) {
            #[track_caller]
            fn __with(self, query: Builder<M>) -> Builder<M> {
                let ($($value,)+) = self;
                $(let query = $value.__with(query);)+
                query
            }

            #[track_caller]
            fn __with_count(self, query: Builder<M>) -> Builder<M> {
                let ($($value,)+) = self;
                $(let query = $value.__with_count(query);)+
                query
            }
        }
    };
}

tuple_eager!(A a, B b);
tuple_eager!(A a, B b, C c);
tuple_eager!(A a, B b, C c, D d);
tuple_eager!(A a, B b, C c, D d, E e);
tuple_eager!(A a, B b, C c, D d, E e, F f);
tuple_eager!(A a, B b, C c, D d, E e, F f, G g);
tuple_eager!(A a, B b, C c, D d, E e, F f, G g, H h);

/// Puts what one `with` or `with_count` asked for into the models a query returned.
pub(crate) trait Loader<M>: Send + Sync {
    fn load<'a>(&'a self, models: &'a mut [M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>>;

    /// What `load` puts into the models, put only into the models that don't hold it yet.
    fn load_missing<'a>(
        &'a self,
        models: &'a mut [&mut M],
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// One loader that does what this loader and `later` do, when both load the same relation.
    fn merge(&self, later: &dyn Loader<M>) -> Option<Arc<dyn Loader<M>>>;

    fn as_any(&self) -> &dyn Any;
}

/// Add `loader` to `loaders`, merged into an earlier loader of the same relation.
fn add<M>(loaders: &mut Vec<Arc<dyn Loader<M>>>, loader: Arc<dyn Loader<M>>) {
    for earlier in loaders.iter_mut() {
        if let Some(merged) = earlier.merge(&*loader) {
            *earlier = merged;
            return;
        }
    }
    loaders.push(loader);
}

impl<M: Model, N: Model> Loader<M> for Eager<M, N> {
    fn load<'a>(&'a self, models: &'a mut [M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>> {
        self.relation.load(models, self.query.clone(), location)
    }

    fn load_missing<'a>(
        &'a self,
        models: &'a mut [&mut M],
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        self.relation.load_missing(models, self.query.clone(), location)
    }

    /// The relation loaded once, with the nested loads of both, and the later clauses when both
    /// have clauses.
    fn merge(&self, later: &dyn Loader<M>) -> Option<Arc<dyn Loader<M>>> {
        let later = later.as_any().downcast_ref::<Self>()?;
        if later.relation.name() != self.relation.name() {
            return None;
        }

        let clauses = if later.has_clauses || !self.has_clauses {
            later
        } else {
            self
        };
        let mut query = clauses.query.clone();
        query.eager.clone_from(&self.query.eager);
        for nested in &later.query.eager {
            add(&mut query.eager, Arc::clone(nested));
        }

        Some(Arc::new(Self {
            relation: self.relation,
            query,
            has_clauses: self.has_clauses || later.has_clauses,
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Counted<M: Model, N: Model>(Eager<M, N>);

impl<M: Model, N: Model> Loader<M> for Counted<M, N> {
    fn load<'a>(&'a self, models: &'a mut [M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>> {
        self.0.relation.count(models, self.0.query.clone(), location)
    }

    fn load_missing<'a>(
        &'a self,
        models: &'a mut [&mut M],
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        self.0.relation.count_missing(models, self.0.query.clone(), location)
    }

    fn merge(&self, _: &dyn Loader<M>) -> Option<Arc<dyn Loader<M>>> {
        None
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Methods that load and filter by a model's relations.
impl<M: Model> Builder<M> {
    /// Load `relations` into the models the query returns, with one query per level of each
    /// relation. Pass a relation method, such as `User::posts`, an [`Eager`] built from one, or a
    /// tuple of them, such as `(User::posts, User::roles)`.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post>, #[has_many] pub roles: HasMany<Role> }
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, pub title: String }
    /// # #[model] #[derive(Clone)] pub struct Role { pub id: i64, pub user_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let users = User::query().with((User::posts, User::roles)).get().await?;
    /// let titles: Vec<&str> = users[0].posts.iter().map(|post| post.title.as_str()).collect();
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn with(self, relations: impl IntoEager<M>) -> Self {
        relations.__with(self)
    }

    /// Count the related rows of a relation, or of each relation in a tuple, without loading them.
    /// The relation field's `count()` returns the number, which is 0 or 1 for `BelongsTo` and
    /// `HasOne`.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let user = User::query().with_count(User::posts).find_or_fail(1).await?;
    /// let posts: u64 = user.posts.count();
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn with_count(self, relations: impl IntoEager<M>) -> Self {
        relations.__with_count(self)
    }

    /// Keep the models that have at least one related row.
    pub fn has<R: Relation<M>>(self, relation: R) -> Self {
        self.filter(relation.exists())
    }

    /// Keep the models that have at least one related row that meets `condition`.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, Relation, model};
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, pub votes: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] #[derive(Clone)] pub struct Comment { pub id: i64, pub post_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let users = User::query().has_where(User::posts, Post::votes.gt(10) & Post::comments.exists()).get().await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn has_where<R: Relation<M>>(self, relation: R, condition: impl IntoCondition) -> Self {
        let related = __query::<R::Related>().filter(condition);
        self.filter(relation.__relation().exists(related))
    }

    /// Keep the models that have no related row.
    pub fn doesnt_have<R: Relation<M>>(self, relation: R) -> Self {
        self.filter(!relation.exists())
    }
}

/// Run each loader over `models`.
pub(super) async fn load_all<M>(
    loaders: &[Arc<dyn Loader<M>>],
    models: &mut [M],
    location: &'static Location<'static>,
) -> Result<()> {
    if models.is_empty() {
        return Ok(());
    }
    for loader in loaders {
        loader.load(models, location).await?;
    }

    Ok(())
}

#[doc(hidden)]
#[track_caller]
pub fn __load<M: Model>(models: &mut [M], relations: impl IntoEager<M>) -> BoxFuture<'_, Result<()>> {
    let location = Location::caller();
    let loaders = relations.__with(__query::<M>()).eager;
    Box::pin(async move { load_all(&loaders, models, location).await })
}

/// Methods on a list of models, such as the `Vec` that a query returns: their keys, and loading
/// relations into them.
///
/// ```no_run
/// # use laravel::model::{HasMany, model};
/// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post>, #[has_many] pub roles: HasMany<Role> }
/// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64 }
/// # #[model] #[derive(Clone)] pub struct Role { pub id: i64, pub user_id: i64 }
/// # async fn example() -> laravel::Result<()> {
/// use laravel::model::ModelList;
///
/// let mut users = User::all().await?;
/// users.load((User::posts, User::roles)).await?;
/// # Ok(()) }
/// ```
pub trait ModelList<M: Model> {
    /// The key of each model, in the list's order, whatever the key column is named.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, pub banned: bool }
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::model::ModelList;
    ///
    /// let banned = User::query().filter(User::banned.eq(true)).get().await?;
    /// let posts = Post::query().filter(Post::user_id.is_in(banned.keys())).get().await?;
    /// # Ok(()) }
    /// ```
    fn keys(&self) -> Vec<M::Key>;

    /// Load `relations` into every model: one relation, or a tuple of them. Each level of each
    /// relation runs one query.
    ///
    /// # Errors
    /// Fails on query or mapping errors, and when a relation that isn't an `Option` finds no row,
    /// such as a `BelongsTo<User>` whose user was deleted.
    fn load(&mut self, relations: impl IntoEager<M>) -> BoxFuture<'_, Result<()>>;

    /// Load `relations` into the models that don't hold them yet, as `load` does, and leave the
    /// models that hold them as they are. A model that holds only a count from `with_count`
    /// doesn't hold its relation.
    ///
    /// A nested relation loads the same way into every related model, including the related
    /// models that were already loaded. The clauses of [`Relation::query`] apply only to the
    /// models it loads into. A level where every model holds the relation runs no query.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, Relation, model};
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] #[derive(Clone)] pub struct Comment { pub id: i64, pub post_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::model::ModelList;
    ///
    /// let mut users = User::query().with(User::posts).limit(10).get().await?;
    /// users.extend(User::query().filter(User::id.gt(100)).get().await?);
    ///
    /// users.load_missing(User::posts.with(Post::comments)).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails as `load` does.
    fn load_missing(&mut self, relations: impl IntoEager<M>) -> BoxFuture<'_, Result<()>>;
}

impl<M: Model> ModelList<M> for [M] {
    fn keys(&self) -> Vec<M::Key> {
        self.iter().map(super::write::key_of).collect()
    }

    #[track_caller]
    fn load(&mut self, relations: impl IntoEager<M>) -> BoxFuture<'_, Result<()>> {
        __load(self, relations)
    }

    #[track_caller]
    fn load_missing(&mut self, relations: impl IntoEager<M>) -> BoxFuture<'_, Result<()>> {
        let location = Location::caller();
        let loaders = relations.__with(__query::<M>()).eager;
        Box::pin(async move {
            let mut models: Vec<&mut M> = self.iter_mut().collect();
            for loader in &loaders {
                loader.load_missing(&mut models, location).await?;
            }

            Ok(())
        })
    }
}

/// The type of a relation method, for matching a method with its relation.
#[doc(hidden)]
pub fn __method_id<F: 'static>(_: &F) -> TypeId {
    TypeId::of::<F>()
}

/// A relation of `P` to `N`, with the parent's and related model's types and nothing else.
#[doc(hidden)]
pub trait AnyRelation<P: Model, N: Model>: Send + Sync + 'static {
    /// The relation's name, such as `User::posts`.
    fn name(&self) -> &'static str;

    fn parent_column(&self) -> Expr;

    /// The related rows of one parent.
    fn query(&self, parent: &P) -> Builder<N>;

    fn load<'a>(
        &'a self,
        parents: &'a mut [P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    fn count<'a>(
        &'a self,
        parents: &'a mut [P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// `load` into the parents that don't hold the relation, then the query's own relations into
    /// every related model that doesn't hold them.
    fn load_missing<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// `count` for the parents that hold no count of the relation.
    fn count_missing<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// Whether a parent has a related row that `query` returns.
    fn exists(&self, query: Builder<N>) -> Condition;

    /// The join table of a `#[belongs_to_many]` relation.
    fn join_table(&self) -> Option<&JoinTable>;

    /// Put `related`, the models that a create of `parent` wrote, into the relation's field.
    ///
    /// # Errors
    /// Fails when a relation that always has a row got none.
    fn put(&self, parent: &mut P, related: Vec<N>) -> Result<()>;

    /// Whether [`Self::set_parent`] sets a parent: whether it's a `#[belongs_to]` relation.
    fn sets_parent(&self) -> bool;

    /// `create` with `parent` set, for a `#[belongs_to]` relation, or `None` for another kind.
    fn set_parent(&self, create: CreateBuilder<P>, parent: Parent<N>) -> Option<CreateBuilder<P>>;

    /// Whether the relation's field holds one model, as `#[belongs_to]` and `#[has_one]` do.
    fn holds_one(&self) -> bool;

    /// The related model's `#[belongs_to]` relation back to `P` through the same foreign key, for
    /// a `#[has_one]` or `#[has_many]` relation, if the related model declares one.
    fn inverse(&self) -> Option<&'static dyn AnyRelation<N, P>>;
}

/// How a relation's parent and related rows share a key.
enum Kind<P: Model, N: Model, K> {
    /// The related table's column holds the parent's key. The function puts the key into the
    /// values of a related row, as the column's type.
    Has(fn(&mut Entries<N>, &'static str, K)),
    /// The parent's column holds the related row's key. The function sets the parent on a create.
    BelongsTo(fn(CreateBuilder<P>, Parent<N>) -> CreateBuilder<P>),
    /// A join table's rows hold both keys.
    BelongsToMany(JoinTable),
}

impl<P: Model, N: Model, K> fmt::Debug for Kind<P, N, K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Has(_) => formatter.write_str("Has"),
            Self::BelongsTo(_) => formatter.write_str("BelongsTo"),
            Self::BelongsToMany(table) => formatter.debug_tuple("BelongsToMany").field(table).finish(),
        }
    }
}

fn fill_foreign_key<N, K, F>(entries: &mut Entries<N>, column: &'static str, key: K)
where
    F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
{
    entries.put(column, F::__from_key(key));
}

/// The table that links the rows of a `#[belongs_to_many]` relation.
#[doc(hidden)]
#[derive(Debug)]
pub struct JoinTable {
    pub table: &'static str,
    /// The column that holds the parent's key.
    pub parent_column: &'static str,
    /// The column that holds the related model's key.
    pub related_column: &'static str,
}

/// A relation field, as `#[model]` declares it. `K` is the type of the key the parent and related
/// rows share, and `S` is the field's type.
#[doc(hidden)]
pub struct Definition<P: Model, N: Model, K, S> {
    name: &'static str,
    kind: Kind<P, N, K>,
    /// The column of the parent's table that holds the shared key.
    parent_column: &'static str,
    parent_key: fn(&P) -> Option<&K>,
    /// The column of the related table that holds the shared key, or that the join table refers to.
    related_column: &'static str,
    field: fn(&mut P) -> &mut S,
    related: PhantomData<fn() -> N>,
}

impl<P: Model, N: Model, K, S> fmt::Debug for Definition<P, N, K, S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Definition")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("parent_column", &self.parent_column)
            .field("related_column", &self.related_column)
            .finish()
    }
}

impl<M: Model, N: Model> fmt::Debug for Eager<M, N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Eager")
            .field("relation", &self.relation.name())
            .field("query", &self.query)
            .finish()
    }
}

impl<P: Model, N: Model, K, S> Definition<P, N, K, S> {
    /// `#[has_one]` and `#[has_many]`: `foreign`, a column of the related model, holds the key in
    /// the parent's `local` column.
    pub const fn has<F>(
        name: &'static str,
        local: &'static str,
        parent_key: fn(&P) -> Option<&K>,
        foreign: Column<N, F>,
        field: fn(&mut P) -> &mut S,
    ) -> Self
    where
        F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
    {
        Self {
            name,
            kind: Kind::Has(fill_foreign_key::<N, K, F>),
            parent_column: local,
            parent_key,
            related_column: foreign.name(),
            field,
            related: PhantomData,
        }
    }

    /// `#[belongs_to]`: the parent's `foreign` column holds the key in `owner`, a column of the
    /// related model. `set` sets the related model on a create, as the create builder's setter does.
    pub const fn belongs_to(
        name: &'static str,
        foreign: &'static str,
        parent_key: fn(&P) -> Option<&K>,
        owner: Column<N, K>,
        field: fn(&mut P) -> &mut S,
        set: fn(CreateBuilder<P>, Parent<N>) -> CreateBuilder<P>,
    ) -> Self {
        Self {
            name,
            kind: Kind::BelongsTo(set),
            parent_column: foreign,
            parent_key,
            related_column: owner.name(),
            field,
            related: PhantomData,
        }
    }

    /// `#[belongs_to_many]`: the rows of `join` link the parent's `parent` column to the related
    /// model's `related` column.
    pub const fn belongs_to_many(
        name: &'static str,
        join: JoinTable,
        parent: &'static str,
        parent_key: fn(&P) -> Option<&K>,
        related: &'static str,
        field: fn(&mut P) -> &mut S,
    ) -> Self {
        Self {
            name,
            kind: Kind::BelongsToMany(join),
            parent_column: parent,
            parent_key,
            related_column: related,
            field,
            related: PhantomData,
        }
    }
}

impl<P, N, K, S> Definition<P, N, K, S>
where
    P: Model,
    N: Model,
    K: Clone + Eq + Hash + Decode + IntoExpr + Send + Sync + 'static,
    S: Slot<N>,
{
    /// The related-side column that holds the parent's key.
    fn through(&self) -> Expr {
        match self.kind {
            Kind::Has(_) | Kind::BelongsTo(_) => col(format!("{}.{}", N::META.table, self.related_column)),
            Kind::BelongsToMany(JoinTable {
                table, parent_column, ..
            }) => col(format!("{table}.{parent_column}")),
        }
    }

    /// `query` joined to the join table, for a `#[belongs_to_many]` relation.
    fn related(&self, query: Builder<N>) -> Builder<N> {
        let Kind::BelongsToMany(JoinTable {
            table, related_column, ..
        }) = self.kind
        else {
            return query;
        };
        let on = col(format!("{table}.{related_column}")).eq(col(format!("{}.{}", N::META.table, self.related_column)));
        query.join(table, on)
    }

    /// The distinct keys of `parents`, in order.
    fn keys(&self, parents: &[&mut P]) -> Vec<K> {
        let mut seen = HashSet::new();
        parents
            .iter()
            .filter_map(|parent| (self.parent_key)(parent))
            .filter(|key| seen.insert(*key))
            .cloned()
            .collect()
    }

    /// The parents whose field doesn't meet `holds`.
    fn lacking<'p>(&self, parents: &'p mut [&mut P], holds: impl Fn(&mut S) -> bool) -> Vec<&'p mut P> {
        parents
            .iter_mut()
            .filter_map(|parent| (!holds((self.field)(parent))).then_some(&mut **parent))
            .collect()
    }

    /// Put each parent's related models into its field. Parents that share a key get copies.
    fn distribute(&self, parents: &mut [&mut P], rows: Vec<(K, N)>) -> Result<()> {
        let mut related: HashMap<K, Vec<N>> = HashMap::new();
        for (key, model) in rows {
            related.entry(key).or_default().push(model);
        }
        let mut sharing: HashMap<K, usize> = HashMap::new();
        for key in parents.iter().filter_map(|parent| (self.parent_key)(parent)) {
            *sharing.entry(key.clone()).or_default() += 1;
        }

        for parent in parents {
            let models = match (self.parent_key)(parent).cloned() {
                Some(key) => {
                    let remaining = sharing.get_mut(&key).expect("every parent key is counted");
                    *remaining -= 1;
                    if *remaining == 0 {
                        related.remove(&key).unwrap_or_default()
                    } else {
                        related.get(&key).cloned().unwrap_or_default()
                    }
                }
                None => Vec::new(),
            };
            (self.field)(parent).fill(models, self.name)?;
        }

        Ok(())
    }

    /// Load the relation into `parents`.
    async fn load_into(
        &self,
        parents: &mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> Result<()> {
        let keys = self.keys(parents);
        let rows = related_rows(self.related(query), self.through(), keys, location).await?;
        self.distribute(parents, rows).map_err(|error| error.at(location))
    }

    /// Count the related rows of `parents`.
    async fn count_into(
        &self,
        parents: &mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> Result<()> {
        let through = self.through();
        let mut counting = self.related(query).retyped::<()>().called_at(location);
        counting.select.columns = vec![through.clone().alias(THROUGH), col("*").count().alias(COUNT)];
        counting.select.group_by = vec![through.clone()];
        counting.select.order_by.clear();
        counting.select.limit = None;
        counting.select.offset = None;

        let mut counts = HashMap::new();
        for keys in self.keys(parents).chunks(CHUNK) {
            let chunk = counting.clone().filter(through.clone().is_in(keys.iter().cloned()));
            for Count(key, count) in chunk.get::<Count<K>>().await? {
                counts.insert(key, count);
            }
        }
        for parent in parents {
            let count = (self.parent_key)(parent).and_then(|key| counts.get(key)).copied();
            (self.field)(parent).set_count(count.unwrap_or(0));
        }

        Ok(())
    }
}

impl<P, N, K, S> AnyRelation<P, N> for Definition<P, N, K, S>
where
    P: Model,
    N: Model,
    K: Clone + Eq + Hash + Decode + IntoExpr + Send + Sync + 'static,
    S: Slot<N>,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn parent_column(&self) -> Expr {
        col(format!("{}.{}", P::META.table, self.parent_column))
    }

    fn query(&self, parent: &P) -> Builder<N> {
        let query = self.related(__query::<N>());
        let Some(key) = (self.parent_key)(parent) else {
            return query.filter(Condition::never());
        };
        let mut query = query.filter(self.through().eq(key.clone()));
        if let Kind::Has(fill) = self.kind {
            fill(&mut query.creates, self.related_column, key.clone());
        }

        query
    }

    fn load<'a>(
        &'a self,
        parents: &'a mut [P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut parents: Vec<&mut P> = parents.iter_mut().collect();
            self.load_into(&mut parents, query, location).await
        })
    }

    fn count<'a>(
        &'a self,
        parents: &'a mut [P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut parents: Vec<&mut P> = parents.iter_mut().collect();
            self.count_into(&mut parents, query, location).await
        })
    }

    fn load_missing<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        mut query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // The nested relations load into the related models that were already loaded too, so
            // they load after this relation, into every related model.
            let nested = std::mem::take(&mut query.eager);
            let mut missing = self.lacking(parents, |field| field.loaded_mut().is_some());
            self.load_into(&mut missing, query, location).await?;

            let mut related: Vec<&mut N> = parents
                .iter_mut()
                .filter_map(|parent| (self.field)(parent).loaded_mut())
                .flatten()
                .collect();
            for loader in &nested {
                loader.load_missing(&mut related, location).await?;
            }

            Ok(())
        })
    }

    fn count_missing<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut uncounted = self.lacking(parents, |field| field.is_counted());
            self.count_into(&mut uncounted, query, location).await
        })
    }

    fn exists(&self, query: Builder<N>) -> Condition {
        let mut query = self.related(query);
        let mut through = self.through();
        // A self-relation's subquery reads the outer query's table, so it names it differently, and
        // the outer table's columns stay correlated.
        let parent = TableName::parse(P::META.table);
        if matches!(&query.select.from.0, SourceKind::Table { name, alias: None } if *name == parent) {
            static ALIASES: AtomicU64 = AtomicU64::new(0);
            let alias = format!("laravel_reserved_{}", ALIASES.fetch_add(1, Ordering::Relaxed));
            let table: Vec<String> = P::META.table.split('.').map(str::to_owned).collect();
            let requalify = Requalify {
                table: &table,
                alias: &alias,
            };
            requalify.select(&mut query.select);
            requalify.expr(&mut through);
            query.select.from = Source::from(format!("{} as {alias}", P::META.table));
        }

        exists(query.filter(through.eq(self.parent_column())))
    }

    fn join_table(&self) -> Option<&JoinTable> {
        match &self.kind {
            Kind::BelongsToMany(table) => Some(table),
            Kind::Has(_) | Kind::BelongsTo(_) => None,
        }
    }

    fn put(&self, parent: &mut P, related: Vec<N>) -> Result<()> {
        (self.field)(parent).fill(related, self.name)
    }

    fn sets_parent(&self) -> bool {
        matches!(self.kind, Kind::BelongsTo(_))
    }

    fn set_parent(&self, create: CreateBuilder<P>, parent: Parent<N>) -> Option<CreateBuilder<P>> {
        match self.kind {
            Kind::BelongsTo(set) => Some(set(create, parent)),
            Kind::Has(_) | Kind::BelongsToMany(_) => None,
        }
    }

    fn holds_one(&self) -> bool {
        S::HOLDS_ONE
    }

    fn inverse(&self) -> Option<&'static dyn AnyRelation<N, P>> {
        match self.kind {
            Kind::Has(_) => N::__inverse(TypeId::of::<P>(), self.related_column)?
                .downcast_ref::<&'static dyn AnyRelation<N, P>>()
                .copied(),
            Kind::BelongsTo(_) | Kind::BelongsToMany(_) => None,
        }
    }
}

/// The rows of `query` whose `through` column holds one of `keys`, each with that key, and with
/// the query's own relations loaded.
async fn related_rows<N: Model, K>(
    query: Builder<N>,
    through: Expr,
    keys: Vec<K>,
    location: &'static Location<'static>,
) -> Result<Vec<(K, N)>>
where
    K: Clone + Decode + IntoExpr + Send + 'static,
{
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let loaders = query.eager.clone();
    let mut rows = query.model_rows().called_at(location);
    rows.select.columns.push(through.clone().alias(THROUGH));
    let per_parent = rows.select.limit.is_some() || rows.select.offset.is_some();

    let mut related = Vec::new();
    for keys in keys.chunks(CHUNK) {
        let chunk = rows.clone().filter(through.clone().is_in(keys.iter().cloned()));
        let chunk = if per_parent {
            ranked::<N>(chunk, through.clone())
        } else {
            chunk
        };
        related.extend(chunk.get::<Related<K, N>>().await?);
    }

    let (keys, mut models): (Vec<K>, Vec<N>) = related.into_iter().map(|Related(key, model)| (key, model)).unzip();
    load_all(&loaders, &mut models, location).await?;

    Ok(keys.into_iter().zip(models).collect())
}

/// Apply `query`'s limit and offset to each parent's rows: number the rows of each key in the
/// query's order, then keep the numbers in range.
fn ranked<N: Model>(mut query: Builder, through: Expr) -> Builder {
    let limit = query.select.limit.take();
    let offset = query.select.offset.take().unwrap_or(0);
    let mut order = std::mem::take(&mut query.select.order_by);
    if order.is_empty() {
        order.push(N::META.key.asc());
    }
    query.select.columns.push(row_number(vec![through], order).alias(ROW));

    let row = col(format!("{RANKED}.{ROW}"));
    query
        .wrapped(RANKED)
        .filter(row.clone().gt(offset))
        .filter(limit.map(|limit| row.clone().le(offset.saturating_add(limit))))
        .order_by(row)
}

/// A related model with the parent key it was found by.
struct Related<K, N>(K, N);

impl<K: Decode, N: Model> FromRow for Related<K, N> {
    fn from_row(row: &AnyRow) -> Result<Self> {
        Ok(Self(row.try_get(THROUGH)?, N::from_row(row)?))
    }
}

/// A parent key with the number of its related rows.
struct Count<K>(K, u64);

impl<K: Decode> FromRow for Count<K> {
    fn from_row(row: &AnyRow) -> Result<Self> {
        Ok(Self(row.try_get(THROUGH)?, row.try_get(COUNT)?))
    }
}

/// A foreign key field's value as the key it refers to: a `K`, or an `Option<K>` that holds no key
/// when it's `None`.
#[diagnostic::on_unimplemented(
    message = "a `{Self}` field can't hold a `{K}` key",
    label = "expected a field of the key's type",
    note = "give the foreign key field the type of the key it refers to, or `Option` of it"
)]
pub trait ForeignKey<K> {
    /// The key, or `None` when the field holds none.
    fn key(&self) -> Option<&K>;

    #[doc(hidden)]
    fn __from_key(key: K) -> Self;
}

impl<K> ForeignKey<K> for K {
    fn key(&self) -> Option<&K> {
        Some(self)
    }

    fn __from_key(key: K) -> Self {
        key
    }
}

impl<K> ForeignKey<K> for Option<K> {
    fn key(&self) -> Option<&K> {
        self.as_ref()
    }

    fn __from_key(key: K) -> Self {
        Some(key)
    }
}

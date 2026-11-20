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

use super::aggregate::{Aggregate, Function, Numeric, Ordered, RelationCount};
use super::join_row::{JoinColumn, JoinItem, JoinRow};
use super::loaded::Slot;
use super::morph::{JoinMorphPath, MorphPair, MorphType, Variant, fill_morph};
use super::query::__query;
use super::write::attributes;
use super::{Column, CreateBuilder, Creates, Entries, ManyToMany, Model, Parent, QueryTable};
use crate::Result;
use crate::db::identifier::TableName;
use crate::db::{AnyRow, Builder, Condition, Decode, Expr, FromRow, IntoCondition, IntoExpr, Requalify, Source};
use crate::db::{Direction, SourceKind, col, exists, row_number};

/// The most keys that one eager-loading query binds. Larger key lists run as several queries, so
/// none exceeds a database's limit on bound parameters...
pub(super) const CHUNK: usize = 1000;

const THROUGH: &str = "laravel_through_key";
const ROW: &str = "laravel_row";
const RANKED: &str = "laravel_ranked";
/// The alias of a through relation's intermediate table when the parent or related model reads
/// the same table.
const INTERMEDIATE: &str = "laravel_through";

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
/// pub struct User {
///     pub id: i64,
///     #[has_many]
///     pub posts: HasMany<Post>,
/// }
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub user_id: i64,
///     pub votes: i64,
///     #[has_many]
///     pub comments: HasMany<Comment>,
/// }
///
/// #[model]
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
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().with(Post::comments);
/// ```
///
/// ```compile_fail
/// # use laravel::model::{HasMany, model};
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().has(Post::comments);
/// ```
///
/// ```compile_fail
/// # use laravel::model::{HasMany, model};
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
/// let query = User::query().with((User::posts, Post::comments));
/// ```
///
/// A nested relation must be a relation of the related model:
///
/// ```compile_fail
/// # use laravel::model::{HasMany, Relation, model};
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
/// let query = User::query().with(User::posts.with(User::posts));
/// ```
///
/// The trait's methods need it in scope. `laravel::prelude` brings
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

    /// The condition that a model has at least one related row that meets `condition`, which
    /// [`Builder::has_where`] adds, such as `User::posts.exists_where(Post::votes.gt(10))`.
    ///
    /// # Panics
    /// Panics when `self` isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn exists_where(self, condition: impl IntoCondition) -> Condition {
        let query = __query::<Self::Related>().filter(condition.into_condition());
        self.__relation().exists(query)
    }

    /// The number of a model's related rows, as a correlated subquery to compare with a number,
    /// such as `User::posts.count().ge(3)`, or to order by. The comparison is a condition, so it
    /// combines with `|` and nests in [`Builder::has_where`].
    ///
    /// # Panics
    /// Panics when `self` isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn count(self) -> RelationCount {
        RelationCount::new(self.__relation().count(__query::<Self::Related>()))
    }

    /// The number of a model's related rows that meet `condition`, as [`count`](Self::count)
    /// counts them, such as `User::posts.count_where(Post::votes.gt(10)).ge(3)`.
    ///
    /// # Panics
    /// Panics when `self` isn't a relation method that `#[model]` generated.
    #[track_caller]
    fn count_where(self, condition: impl IntoCondition) -> RelationCount {
        let query = __query::<Self::Related>().filter(condition.into_condition());
        RelationCount::new(self.__relation().count(query))
    }

    #[doc(hidden)]
    #[track_caller]
    fn __relation(self) -> &'static dyn AnyRelation<M, Self::Related> {
        relation_of::<M, Self::Related, Self>()
    }
}

/// The relation of `M` whose method has the type `F`.
#[track_caller]
fn relation_of<M: Model, N: Model, F: 'static>() -> &'static dyn AnyRelation<M, N> {
    let relation =
        M::__relation(TypeId::of::<F>()).and_then(|relation| relation.downcast_ref::<&'static dyn AnyRelation<M, N>>());
    let Some(relation) = relation else {
        panic!(
            "`{}` isn't a relation of `{}`; pass a method that `#[model]` generates for a relation field",
            type_name::<F>(),
            M::META.name,
        );
    };
    *relation
}

/// What a relation method returns, which decides what `with`, `with_count`, `has`, and
/// `doesnt_have` do with the method `F`: a model query, a [`ManyToMany`], or a `#[morph_to]`
/// relation's `MorphQuery`.
#[doc(hidden)]
pub trait __RelationMethod<M: Model> {
    /// The model the relation returns, or a `#[morph]` enum.
    type Related;

    fn __with<F: 'static>(query: Builder<M>) -> Builder<M>;

    /// Whether a model has a related row that meets `condition`.
    fn __exists<F: 'static>(condition: Option<Condition>) -> Condition;
}

impl<M: Model, Q: RelationQuery> __RelationMethod<M> for Q {
    type Related = Q::Related;

    #[track_caller]
    fn __with<F: 'static>(query: Builder<M>) -> Builder<M> {
        Eager::new(relation_of::<M, Q::Related, F>(), __query::<Q::Related>()).__with(query)
    }

    #[track_caller]
    fn __exists<F: 'static>(condition: Option<Condition>) -> Condition {
        relation_of::<M, Q::Related, F>().exists(__query::<Q::Related>().filter(condition))
    }
}

/// The relations that [`Builder::has`], [`Builder::has_where`], [`Builder::doesnt_have`], and
/// [`Builder::doesnt_have_where`] take: a relation method such as `User::posts`, or a `#[morph_to]` relation narrowed to one
/// model, such as `Comment::commentable.of::<Post>()`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a relation of `{M}`",
    label = "expected a relation of `{M}`",
    note = "pass a relation method of `{M}`, such as `{M}::posts`"
)]
pub trait IntoHas<M: Model> {
    /// The model the relation returns, or the `#[morph]` enum of a `#[morph_to]` relation.
    type Related;

    /// Whether a model has a related row that meets `condition`.
    #[doc(hidden)]
    fn __exists(self, condition: Option<Condition>) -> Condition;

    /// Whether a model has no related row that meets `condition`.
    #[doc(hidden)]
    fn __missing(self, condition: Option<Condition>) -> Condition
    where
        Self: Sized,
    {
        !self.__exists(condition)
    }
}

impl<M: Model, Q: __RelationMethod<M>, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> IntoHas<M> for F {
    type Related = Q::Related;

    #[track_caller]
    fn __exists(self, condition: Option<Condition>) -> Condition {
        Q::__exists::<F>(condition)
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
    note = "`for_` sets a `#[belongs_to]` or `#[morph_to]` parent; create other related models with `has`"
)]
pub trait __BelongsTo<N> {}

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

/// The query of a relation whose related rows `with_count` counts. Every relation's query is one,
/// except a `#[morph_to]` relation's, which refers to one row.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`with_count` can't count a `#[morph_to]` relation, which refers to one row",
    label = "a `#[morph_to]` relation",
    note = "filter with `has` instead, such as `has(Comment::commentable)`"
)]
pub trait __Counts: RelationQuery {}

impl<N: Model> __Counts for Builder<N> {}

impl<P: Model, N: Model, J: JoinItem<N>> __Counts for ManyToMany<P, N, J> {}

impl<N: Model> RelationQuery for Builder<N> {
    type Related = N;

    fn __through(self, create: CreateBuilder<N>) -> CreateBuilder<N> {
        create.through_query(self)
    }
}

impl<P: Model, N: Model, J: JoinItem<N>> RelationQuery for ManyToMany<P, N, J> {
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
    related: RelatedQuery<N>,
}

impl<M: Model, N: Model> Eager<M, N> {
    const fn new(relation: &'static dyn AnyRelation<M, N>, query: Builder<N>) -> Self {
        Self {
            relation,
            related: RelatedQuery {
                query,
                has_clauses: false,
            },
        }
    }

    /// Also load `relations` into each related model: one relation, or a tuple of them.
    ///
    /// # Panics
    /// Panics when one of `relations` isn't a relation method that `#[model]` generated.
    #[track_caller]
    pub fn with(mut self, relations: impl IntoEager<N>) -> Self {
        self.related.query = self.related.query.with(relations);
        self
    }

    /// Add clauses to the related query, as [`Relation::query`] does.
    pub fn query(mut self, clauses: impl FnOnce(Builder<N>) -> Builder<N>) -> Self {
        self.related.query = clauses(self.related.query);
        self.related.has_clauses = true;
        self
    }
}

/// The query that loads a relation's rows, with whether it has clauses from
/// [`Relation::query`], which a later load of the relation keeps unless it has clauses too.
pub(super) struct RelatedQuery<N> {
    pub(super) query: Builder<N>,
    pub(super) has_clauses: bool,
}

impl<N> RelatedQuery<N> {
    /// One query that loads what this query and `later` load: the nested relations of both, with
    /// the later clauses when both have clauses.
    pub(super) fn merge(&self, later: &Self) -> Self {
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

        Self {
            query,
            has_clauses: self.has_clauses || later.has_clauses,
        }
    }
}

/// The relations that [`Builder::with`] and `load` take: a relation method such as
/// `User::posts`, an [`Eager`] built from one, or a tuple of up to eight of them, such as
/// `(Post::user, Post::comments)`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a relation of `{M}`",
    label = "expected a relation of `{M}`",
    note = "pass a relation method of `{M}`, such as `{M}::posts`, one with `.with(..)` or `.query(..)`, or a tuple of them"
)]
pub trait IntoEager<M: Model> {
    /// `query`, loading these relations too.
    #[doc(hidden)]
    fn __with(self, query: Builder<M>) -> Builder<M>;
}

/// The relations that [`Builder::with_count`] counts and [`Builder::with_exists`] checks: a
/// relation method such as `User::posts`, an [`Eager`] built from one, or a tuple of up to eight
/// of them. A `#[morph_to]` relation refers to one row, so it has nothing to count.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a relation of `{M}` that `with_count` can count",
    label = "expected a relation of `{M}` that refers to rows it can count",
    note = "pass a relation method of `{M}`, such as `{M}::posts`, or a tuple of them; a `#[morph_to]` relation refers to one row, so filter with `has` instead"
)]
pub trait IntoCount<M: Model> {
    /// `query`, computing `aggregate` from the related rows of these relations too.
    #[doc(hidden)]
    fn __aggregate(self, query: Builder<M>, aggregate: &Aggregate) -> Builder<M>;
}

/// The relation whose rows [`Builder::with_sum`], [`Builder::with_max`], [`Builder::with_min`],
/// and [`Builder::with_avg`] compute over: a relation method such as `User::posts`, or an
/// [`Eager`] built from one with `query`. A `#[morph_to]` relation refers to one row, so it has
/// nothing to compute over.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a relation of `{M}` whose rows a query can sum, average, or pick from",
    label = "expected a relation of `{M}` that refers to rows",
    note = "pass a relation method of `{M}`, such as `{M}::posts`, or one with `.query(..)`; a `#[morph_to]` relation refers to one row"
)]
pub trait IntoAggregate<M: Model> {
    /// The model the relation returns.
    type Related: Model;

    #[doc(hidden)]
    fn __eager(self) -> Eager<M, Self::Related>;
}

impl<M: Model, N: Model> IntoAggregate<M> for Eager<M, N> {
    type Related = N;

    fn __eager(self) -> Self {
        self
    }
}

impl<M: Model, Q: __Counts, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> IntoAggregate<M> for F {
    type Related = Q::Related;

    #[track_caller]
    fn __eager(self) -> Eager<M, Q::Related> {
        Eager::new(relation_of::<M, Q::Related, F>(), __query::<Q::Related>())
    }
}

impl<M: Model, N: Model> IntoEager<M> for Eager<M, N> {
    fn __with(self, mut query: Builder<M>) -> Builder<M> {
        add(&mut query.eager, Arc::new(self));
        query
    }
}

impl<M: Model, N: Model> IntoCount<M> for Eager<M, N> {
    fn __aggregate(self, mut query: Builder<M>, aggregate: &Aggregate) -> Builder<M> {
        query.eager.push(Arc::new(Aggregated {
            eager: self,
            aggregate: aggregate.clone(),
        }));
        query
    }
}

impl<M: Model, Q: __Counts, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> IntoCount<M> for F {
    #[track_caller]
    fn __aggregate(self, query: Builder<M>, aggregate: &Aggregate) -> Builder<M> {
        self.__eager().__aggregate(query, aggregate)
    }
}

impl<M: Model, Q: __RelationMethod<M>, F: Fn(&M) -> Q + Copy + Send + Sync + 'static> IntoEager<M> for F {
    #[track_caller]
    fn __with(self, query: Builder<M>) -> Builder<M> {
        Q::__with::<F>(query)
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
        }

        impl<M: Model, $($relation: IntoCount<M>),+> IntoCount<M> for ($($relation,)+) {
            #[track_caller]
            fn __aggregate(self, query: Builder<M>, aggregate: &Aggregate) -> Builder<M> {
                let ($($value,)+) = self;
                $(let query = $value.__aggregate(query, aggregate);)+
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
    fn load<'a>(&'a self, models: &'a mut [&mut M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>>;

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
pub(super) fn add<M>(loaders: &mut Vec<Arc<dyn Loader<M>>>, loader: Arc<dyn Loader<M>>) {
    for earlier in loaders.iter_mut() {
        if let Some(merged) = earlier.merge(&*loader) {
            *earlier = merged;
            return;
        }
    }
    loaders.push(loader);
}

impl<M: Model, N: Model> Loader<M> for Eager<M, N> {
    fn load<'a>(&'a self, models: &'a mut [&mut M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>> {
        self.relation.load(models, self.related.query.clone(), location)
    }

    fn load_missing<'a>(
        &'a self,
        models: &'a mut [&mut M],
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        self.relation.load_missing(models, self.related.query.clone(), location)
    }

    /// The relation loaded once, as [`RelatedQuery::merge`] loads it.
    fn merge(&self, later: &dyn Loader<M>) -> Option<Arc<dyn Loader<M>>> {
        let later = later.as_any().downcast_ref::<Self>()?;
        if later.relation.name() != self.relation.name() {
            return None;
        }

        Some(Arc::new(Self {
            relation: self.relation,
            related: self.related.merge(&later.related),
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A loader that computes an aggregate of a relation's rows, such as their count.
struct Aggregated<M: Model, N: Model> {
    eager: Eager<M, N>,
    aggregate: Aggregate,
}

impl<M: Model, N: Model> Loader<M> for Aggregated<M, N> {
    fn load<'a>(&'a self, models: &'a mut [&mut M], location: &'static Location<'static>) -> BoxFuture<'a, Result<()>> {
        let query = self.eager.related.query.clone();
        self.eager
            .relation
            .aggregate(models, query, &self.aggregate, false, location)
    }

    fn load_missing<'a>(
        &'a self,
        models: &'a mut [&mut M],
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        let query = self.eager.related.query.clone();
        self.eager
            .relation
            .aggregate(models, query, &self.aggregate, true, location)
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
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post>, #[has_many] pub roles: HasMany<Role> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String }
    /// # #[model] pub struct Role { pub id: i64, pub user_id: i64 }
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
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let user = User::query().with_count(User::posts).find_or_fail(1).await?;
    /// let posts: u64 = user.posts.count();
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn with_count(self, relations: impl IntoCount<M>) -> Self {
        relations.__aggregate(self, &Aggregate::Count)
    }

    /// Check whether each model has related rows of a relation, or of each relation in a tuple,
    /// without loading them. The relation field's `exists()` returns the answer.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let user = User::query().with_exists(User::posts).find_or_fail(1).await?;
    /// let has_posts: bool = user.posts.exists();
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn with_exists(self, relations: impl IntoCount<M>) -> Self {
        relations.__aggregate(self, &Aggregate::Exists)
    }

    /// Add up `column` over each model's related rows, without loading them. The relation field's
    /// `sum(column)` returns the total, which is 0 when the model has no related rows. Integers
    /// add up to an `i64`, floats to an `f64`, and decimals to a `Decimal`.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub votes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let user = User::query().with_sum(User::posts, Post::votes).find_or_fail(1).await?;
    /// let votes: i64 = user.posts.sum(Post::votes);
    /// # Ok(()) }
    /// ```
    ///
    /// A constrained relation, such as `User::posts.query(|posts| ..)`, adds up only the rows
    /// its clauses keep. The column may also be a join row's, for a `#[belongs_to_many]`
    /// relation with one.
    ///
    /// The column must be a number of the related model:
    ///
    /// ```compile_fail
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String }
    /// let query = User::query().with_sum(User::posts, Post::title);
    /// ```
    ///
    /// ```compile_fail
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, pub votes: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
    /// let query = User::query().with_sum(User::posts, User::votes);
    /// ```
    #[track_caller]
    pub fn with_sum<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric,
    {
        relation
            .__eager()
            .__aggregate(self, &Aggregate::sum::<T>(column.name(), column.expr()))
    }

    /// Pick the largest value of `column` among each model's related rows, without loading them.
    /// The relation field's `max(column)` returns it, or `None` when no related row has a value.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # use laravel::time::Timestamp;
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub created_at: Timestamp }
    /// # async fn example() -> laravel::Result<()> {
    /// let user = User::query().with_max(User::posts, Post::created_at).find_or_fail(1).await?;
    /// let latest: Option<Timestamp> = user.posts.max(Post::created_at);
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn with_max<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered,
    {
        let aggregate = Aggregate::extreme::<T>(Function::Max, column.name(), column.expr());
        relation.__eager().__aggregate(self, &aggregate)
    }

    /// Pick the smallest value of `column` among each model's related rows, as
    /// [`with_max`](Self::with_max) picks the largest. The relation field's `min(column)` returns
    /// it.
    #[track_caller]
    pub fn with_min<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered,
    {
        let aggregate = Aggregate::extreme::<T>(Function::Min, column.name(), column.expr());
        relation.__eager().__aggregate(self, &aggregate)
    }

    /// Average `column` over each model's related rows, without loading them. The relation
    /// field's `avg(column)` returns the average as an `f64`, as [`Builder::avg`] does, or `None`
    /// when no related row has a value.
    #[track_caller]
    pub fn with_avg<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric,
    {
        relation
            .__eager()
            .__aggregate(self, &Aggregate::avg(column.name(), column.expr()))
    }

    /// Keep the models that have at least one related row. A `#[morph_to]` relation, such as
    /// `Comment::commentable`, has one when the row it refers to exists, and
    /// `Comment::commentable.of::<Post>()` only when that row is a post.
    #[track_caller]
    pub fn has<R: IntoHas<M>>(self, relation: R) -> Self {
        self.filter(relation.__exists(None))
    }

    /// Keep the models that have at least one related row that meets `condition`.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, Relation, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub votes: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let users = User::query().has_where(User::posts, Post::votes.gt(10) & Post::comments.exists()).get().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// A `#[morph_to]` relation takes the condition through one of the models it may refer to, as
    /// in `has_where(Comment::commentable.of::<Post>(), ..)`.
    #[track_caller]
    pub fn has_where<R: IntoHas<M, Related: Model>>(self, relation: R, condition: impl IntoCondition) -> Self {
        self.filter(relation.__exists(condition.into_condition()))
    }

    /// Keep the models that have no related row.
    #[track_caller]
    pub fn doesnt_have<R: IntoHas<M>>(self, relation: R) -> Self {
        self.filter(relation.__missing(None))
    }

    /// Keep the models that have no related row that meets `condition`, as `whereDoesntHave`
    /// does with a callback. A model with no related rows at all is kept too.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub votes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let unpopular = User::query().doesnt_have_where(User::posts, Post::votes.gt(10)).get().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// A `#[morph_to]` relation takes the condition through one of the models it may refer to, as
    /// in `doesnt_have_where(Comment::commentable.of::<Post>(), ..)`, which keeps the comments on
    /// a post that doesn't meet the condition or is gone, and skips the comments on other models.
    #[track_caller]
    pub fn doesnt_have_where<R: IntoHas<M, Related: Model>>(self, relation: R, condition: impl IntoCondition) -> Self {
        self.filter(relation.__missing(condition.into_condition()))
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
    let mut models: Vec<&mut M> = models.iter_mut().collect();
    for loader in loaders {
        loader.load(&mut models, location).await?;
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
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post>, #[has_many] pub roles: HasMany<Role> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
/// # #[model] pub struct Role { pub id: i64, pub user_id: i64 }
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
    /// # #[model] pub struct User { pub id: i64, pub banned: bool }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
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
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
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

    /// Count the related rows of `relations` for every model, as [`Builder::with_count`] does, in
    /// one query per relation.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct Post { pub id: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] pub struct Comment { pub id: i64, pub post_id: i64, pub likes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::model::ModelList;
    ///
    /// let mut posts = Post::all().await?;
    /// posts.load_count(Post::comments).await?;
    /// posts.load_sum(Post::comments, Comment::likes).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_count(&mut self, relations: impl IntoCount<M>) -> BoxFuture<'_, Result<()>>;

    /// Check whether every model has related rows of `relations`, as [`Builder::with_exists`]
    /// does.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_exists(&mut self, relations: impl IntoCount<M>) -> BoxFuture<'_, Result<()>>;

    /// Add up `column` over every model's related rows, as [`Builder::with_sum`] does.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_sum<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric;

    /// Pick the largest value of `column` among every model's related rows, as
    /// [`Builder::with_max`] does.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_max<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered;

    /// Pick the smallest value of `column` among every model's related rows, as
    /// [`Builder::with_min`] does.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_min<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered;

    /// Average `column` over every model's related rows, as [`Builder::with_avg`] does.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    fn load_avg<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric;
}

/// Run the loaders of `query`, which only `with_count` and its relatives built, over `models`.
#[track_caller]
fn load_aggregates<M: Model>(models: &mut [M], query: Builder<M>) -> BoxFuture<'_, Result<()>> {
    let location = Location::caller();
    Box::pin(async move { load_all(&query.eager, models, location).await })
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

    #[track_caller]
    fn load_count(&mut self, relations: impl IntoCount<M>) -> BoxFuture<'_, Result<()>> {
        load_aggregates(self, __query::<M>().with_count(relations))
    }

    #[track_caller]
    fn load_exists(&mut self, relations: impl IntoCount<M>) -> BoxFuture<'_, Result<()>> {
        load_aggregates(self, __query::<M>().with_exists(relations))
    }

    #[track_caller]
    fn load_sum<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric,
    {
        load_aggregates(self, __query::<M>().with_sum(relation, column))
    }

    #[track_caller]
    fn load_max<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered,
    {
        load_aggregates(self, __query::<M>().with_max(relation, column))
    }

    #[track_caller]
    fn load_min<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Ordered,
    {
        load_aggregates(self, __query::<M>().with_min(relation, column))
    }

    #[track_caller]
    fn load_avg<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> BoxFuture<'_, Result<()>>
    where
        R: IntoAggregate<M>,
        C: QueryTable<R::Related>,
        T: Numeric,
    {
        load_aggregates(self, __query::<M>().with_avg(relation, column))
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
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// Compute `aggregate` from the related rows of `parents`, or, when `missing`, of the parents
    /// that don't hold it yet.
    fn aggregate<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        aggregate: &'a Aggregate,
        missing: bool,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// The number of the related rows that `query` returns, of the parent row of an outer query,
    /// as a correlated subquery.
    fn count(&self, query: Builder<N>) -> Expr;

    /// `load` into the parents that don't hold the relation, then the query's own relations into
    /// every related model that doesn't hold them.
    fn load_missing<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>>;

    /// Whether a parent has a related row that `query` returns.
    fn exists(&self, query: Builder<N>) -> Condition;

    /// The join table of a `#[belongs_to_many]` relation.
    fn join_table(&self) -> Option<&JoinTable>;

    /// The condition of the relation's `filter` option, which every related row meets.
    fn condition(&self) -> Option<Condition>;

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

    /// How the related model holds `P` back: through its `#[belongs_to]` relation with the same
    /// foreign key, for a `#[has_one]` or `#[has_many]` relation, if the related model declares
    /// one, or through the `#[morph_to]` relation that a `#[morph_one]` or `#[morph_many]` names.
    fn inverse(&self) -> Option<Inverse<N, P>>;

    /// `query` joined to the parent's table under `parent`, its name or an alias, when this is
    /// the second relation of a through relation.
    ///
    /// # Panics
    /// Panics unless the relation is a `#[has_one]`, `#[has_many]`, `#[morph_one]`, or
    /// `#[morph_many]` without `of_many`, which are the relations a through relation reaches its
    /// rows by.
    fn join_parent(&self, query: Builder<N>, parent: &str, through: &'static str) -> Builder<N>;
}

/// How a related model `N` holds its parent `P`, which [`AnyRelation::inverse`] returns.
#[doc(hidden)]
pub enum Inverse<N: Model, P: Model> {
    BelongsTo(&'static dyn AnyRelation<N, P>),
    MorphTo(fn(&mut N, P) -> Result<()>),
}

impl<N: Model, P: Model> Inverse<N, P> {
    /// Hold `parent` in `child`'s field.
    ///
    /// # Errors
    /// Fails as the field's `fill` does.
    pub(super) fn hold(self, child: &mut N, parent: P) -> Result<()> {
        match self {
            Self::BelongsTo(relation) => relation.put(child, vec![parent]),
            Self::MorphTo(hold) => hold(child, parent),
        }
    }
}

impl<N: Model, P: Model> Clone for Inverse<N, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<N: Model, P: Model> Copy for Inverse<N, P> {}

impl<N: Model, P: Model> fmt::Debug for Inverse<N, P> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BelongsTo(relation) => formatter.debug_tuple("BelongsTo").field(&relation.name()).finish(),
            Self::MorphTo(_) => formatter.write_str("MorphTo"),
        }
    }
}

/// How a relation's parent and related rows share a key.
enum Kind<P: Model, N: Model, K> {
    /// The related table's column holds the parent's key. `fill` puts the key into the values of
    /// a related row, as the column's type. A `#[morph_one]` or `#[morph_many]` relation's related
    /// table also has a type column, `morph`.
    Has {
        fill: fn(&mut Entries<N>, &'static str, K),
        morph: Option<MorphColumn<P, N>>,
    },
    /// The parent's column holds the related row's key. The function sets the parent on a create.
    BelongsTo(fn(CreateBuilder<P>, Parent<N>) -> CreateBuilder<P>),
    /// A join table's rows hold both keys.
    BelongsToMany(JoinTable),
    /// An intermediate table's column holds the parent's key, and the related rows belong to the
    /// intermediate rows through a second relation.
    Through(Through<N>),
}

impl<P: Model, N: Model, K> fmt::Debug for Kind<P, N, K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Has { .. } => formatter.write_str("Has"),
            Self::BelongsTo(_) => formatter.write_str("BelongsTo"),
            Self::BelongsToMany(table) => formatter.debug_tuple("BelongsToMany").field(table).finish(),
            Self::Through(through) => formatter.debug_tuple("Through").field(&through.second.name()).finish(),
        }
    }
}

/// How a `#[has_one_through]` or `#[has_many_through]` relation reaches its rows from the
/// intermediate table.
struct Through<N: Model> {
    /// The intermediate model's relation to the related rows, such as `Environment::deployments`.
    second: &'static dyn Hop<N>,
    /// The intermediate table's type column, when the first relation is a `#[morph_one]` or
    /// `#[morph_many]`, which holds the parent's morph name.
    morph: Option<&'static str>,
    /// The first relation's `filter`, which names the intermediate model's columns.
    filter: Option<Filter>,
}

/// The second relation of a through relation, from an intermediate model that it doesn't name.
#[doc(hidden)]
pub trait Hop<N: Model>: Send + Sync + 'static {
    /// The relation's name, such as `Environment::deployments`.
    fn name(&self) -> &'static str;

    /// The intermediate model's table.
    fn table(&self) -> &'static str;

    /// `query` joined to the intermediate table under `intermediate`, as
    /// [`AnyRelation::join_parent`] joins it. `through` names the through relation in messages.
    fn join(&self, query: Builder<N>, intermediate: &str, through: &'static str) -> Builder<N>;
}

/// The relation method `F` of the intermediate model `I`, as a [`Hop`].
struct Second<I, N, F>(PhantomData<fn(&I, F) -> N>);

impl<I: Model, N: Model, F: 'static> Hop<N> for Second<I, N, F> {
    fn name(&self) -> &'static str {
        relation_of::<I, N, F>().name()
    }

    fn table(&self) -> &'static str {
        I::META.table
    }

    fn join(&self, query: Builder<N>, intermediate: &str, through: &'static str) -> Builder<N> {
        relation_of::<I, N, F>().join_parent(query, intermediate, through)
    }
}

/// `relation`, a relation method of `I` that returns a query of `N`, as the second relation of
/// a through relation, as `#[has_many_through(Project::environments, Environment::deployments)]`
/// names it.
#[doc(hidden)]
pub const fn __hop<I, N, F, H>(relation: F, kind: H) -> &'static dyn Hop<N>
where
    I: Model,
    N: Model,
    F: Fn(&I) -> Builder<N> + Copy + Send + Sync + 'static,
    H: __Reaches + Copy,
{
    let _ = relation;
    let _ = kind;
    &Second::<I, N, F>(PhantomData)
}

/// What `#[model]` says about a `#[has_one]`, `#[has_many]`, `#[morph_one]`, or `#[morph_many]`
/// relation that doesn't pick one of many rows: a through relation may name it second.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct __ReachesRows;

/// What `#[model]` says about every other relation: a `#[belongs_to]`, which owns no rows, and a
/// relation that picks one of many rows.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct __PicksOrOwns;

/// The relations that a through relation may name second.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a through relation reaches its rows through a `#[has_one]`, `#[has_many]`, `#[morph_one]`, or `#[morph_many]` relation without `of_many`",
    label = "this relation is a `#[belongs_to]`, or picks one of many rows",
    note = "to pick one row of many through another model, give the through attribute the option, as in `#[has_one_through(Project::environments, Environment::deployments, latest_of_many)]`"
)]
pub trait __Reaches {}

impl __Reaches for __ReachesRows {}

/// How a `#[has_one]`, `#[morph_one]`, or `#[has_one_through]` relation with `latest_of_many`,
/// `oldest_of_many`, or `of_many` picks one row of many: the one with the largest or smallest
/// value of a column, ties broken by the key in the same direction. Rows whose column is `NULL`
/// aren't picked, as an SQL `max` and `min` skip them.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct OfMany {
    column: &'static str,
    direction: Direction,
}

impl OfMany {
    /// The row with the largest value of `column`.
    pub const fn max<N, T>(column: Column<N, T>) -> Self {
        Self {
            column: column.name(),
            direction: Direction::Desc,
        }
    }

    /// The row with the smallest value of `column`.
    pub const fn min<N, T>(column: Column<N, T>) -> Self {
        Self {
            column: column.name(),
            direction: Direction::Asc,
        }
    }
}

/// A fresh alias for a table that a subquery reads again, so its columns don't collide with the
/// outer query's.
fn reserved_alias() -> String {
    static ALIASES: AtomicU64 = AtomicU64::new(0);
    format!("laravel_reserved_{}", ALIASES.fetch_add(1, Ordering::Relaxed))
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
    /// The columns of the relation's [`JoinRow`](super::JoinRow), or none.
    pub columns: &'static [JoinColumn],
    /// The join row's column that holds when the row was inserted, if it has one.
    pub created_at: Option<&'static str>,
    /// The join row's column that holds when the row last changed, if it has one.
    pub updated_at: Option<&'static str>,
    /// The type column of a `#[morph_to_many]` or `#[morphed_by_many]` relation's join table, with
    /// the morph name that the relation's rows hold in it.
    pub morph: Option<JoinMorph>,
}

impl JoinTable {
    /// The join table `table` of a `#[belongs_to_many]` relation without a join row.
    pub const fn new(table: &'static str, parent_column: &'static str, related_column: &'static str) -> Self {
        Self {
            table,
            parent_column,
            related_column,
            columns: &[],
            created_at: None,
            updated_at: None,
            morph: None,
        }
    }

    /// The table of the join row `J`, for a `#[belongs_to_many]` relation that reads it.
    pub const fn of<J: JoinRow>(parent_column: &'static str, related_column: &'static str) -> Self {
        Self {
            table: J::TABLE,
            parent_column,
            related_column,
            columns: J::__COLUMNS,
            created_at: J::__CREATED_AT,
            updated_at: J::__UPDATED_AT,
            morph: None,
        }
    }

    /// The table of the join row `J` whose `MorphKey` field `path` names, for
    /// `#[morph_to_many(Tagging::taggable)]`, which holds the parent's morph name and key. The
    /// field's `#[morph]` enum must list the parent `M`. A relation whose field reads a join row, as
    /// `MorphToMany<Tag, Tagging>` does, passes it as `J`, which must be the row of `path`.
    pub const fn morph_to_many<J, M, C>(path: C, related_column: &'static str) -> Self
    where
        J: JoinRow,
        M: Model,
        C: JoinMorphPath<Row = J>,
        C::Enum: Variant<M>,
    {
        Self::morph::<J, M, C>(path, C::ID, related_column)
    }

    /// The table of the join row `J` whose `MorphKey` field `path` names, for
    /// `#[morphed_by_many(Tagging::taggable)]`, which holds the related model's morph name and key.
    /// The field's `#[morph]` enum must list the related model `M`, and `J` is as in
    /// [`morph_to_many`](Self::morph_to_many).
    pub const fn morphed_by_many<J, M, C>(path: C, parent_column: &'static str) -> Self
    where
        J: JoinRow,
        M: Model,
        C: JoinMorphPath<Row = J>,
        C::Enum: Variant<M>,
    {
        Self::morph::<J, M, C>(path, parent_column, C::ID)
    }

    const fn morph<J, M, C>(path: C, parent_column: &'static str, related_column: &'static str) -> Self
    where
        J: JoinRow,
        M: Model,
        C: JoinMorphPath<Row = J>,
    {
        std::mem::forget(path);
        Self {
            morph: Some(JoinMorph {
                column: C::TYPE,
                name: M::META.morph,
            }),
            ..Self::of::<J>(parent_column, related_column)
        }
    }
}

/// A join table's type column, such as `taggable_type`, with the morph name that one relation's
/// rows hold in it, such as `post`.
#[doc(hidden)]
#[derive(Debug)]
pub struct JoinMorph {
    pub column: &'static str,
    pub name: &'static str,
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
    /// How a relation that holds one model picks it from many related rows.
    of_many: Option<OfMany>,
    /// The condition that every related row meets, from the attribute's `filter` option.
    filter: Option<Filter>,
    related: PhantomData<fn() -> N>,
}

/// A relation's `filter` option, such as `filter = !Post::published_at.is_null()`, which builds
/// its condition each time a query needs it.
type Filter = fn() -> Option<Condition>;

/// The type column of a `#[morph_one]` or `#[morph_many]` relation's related table, which holds
/// the parent's morph name, with the function that puts the name into a related row's values and
/// the one that holds the parent in the related model's `#[morph_to]` field.
struct MorphColumn<P: Model, N: Model> {
    name: &'static str,
    fill: fn(&mut Entries<N>, &'static str),
    hold: fn(&mut N, P) -> Result<()>,
}

impl<P: Model, N: Model> MorphColumn<P, N> {
    /// Whether a related row's type column holds the parent's morph name.
    fn condition(&self) -> Condition {
        col(format!("{}.{}", N::META.table, self.name)).eq(P::META.morph)
    }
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
            .field("query", &self.related.query)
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
            kind: Kind::Has {
                fill: fill_foreign_key::<N, K, F>,
                morph: None,
            },
            parent_column: local,
            parent_key,
            related_column: foreign.name(),
            field,
            of_many: None,
            filter: None,
            related: PhantomData,
        }
    }

    /// `#[morph_one]` and `#[morph_many]`: `pair`, the columns of a `#[morph_to]` relation of the
    /// related model, holds the parent's morph name and the key in the parent's `local` column.
    pub const fn morph<E, T, F>(
        name: &'static str,
        local: &'static str,
        parent_key: fn(&P) -> Option<&K>,
        pair: MorphPair<N, P, E, T, F>,
        field: fn(&mut P) -> &mut S,
    ) -> Self
    where
        E: 'static,
        T: ForeignKey<MorphType<E>> + IntoExpr + Clone + Send + Sync + 'static,
        F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
    {
        Self {
            name,
            kind: Kind::Has {
                fill: fill_foreign_key::<N, K, F>,
                morph: Some(MorphColumn {
                    name: pair.type_column.name(),
                    fill: fill_morph::<P, N, E, T>,
                    hold: pair.hold,
                }),
            },
            parent_column: local,
            parent_key,
            related_column: pair.id_column.name(),
            field,
            of_many: None,
            filter: None,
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
            of_many: None,
            filter: None,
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
            of_many: None,
            filter: None,
            related: PhantomData,
        }
    }

    /// `#[has_one_through]` and `#[has_many_through]`: `first`, a `#[has_one]`, `#[has_many]`,
    /// `#[morph_one]`, or `#[morph_many]` relation of the parent, finds the intermediate rows,
    /// and `second`, a relation of the intermediate model, finds the related rows of each.
    pub const fn through<I: Model, S1>(
        name: &'static str,
        first: &Definition<P, I, K, S1>,
        second: &'static dyn Hop<N>,
        field: fn(&mut P) -> &mut S,
    ) -> Self {
        let morph = match &first.kind {
            Kind::Has { morph: Some(morph), .. } => Some(morph.name),
            _ => None,
        };
        Self {
            name,
            kind: Kind::Through(Through {
                second,
                morph,
                filter: first.filter,
            }),
            parent_column: first.parent_column,
            parent_key: first.parent_key,
            related_column: first.related_column,
            field,
            of_many: None,
            filter: None,
            related: PhantomData,
        }
    }

    /// The relation, holding the one related row that `of_many` picks for each parent.
    #[must_use]
    pub const fn of_many(mut self, of_many: OfMany) -> Self {
        self.of_many = Some(of_many);
        self
    }

    /// The relation, reading only the related rows that meet `filter`'s condition.
    #[must_use]
    pub const fn filter(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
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
    fn through_column(&self) -> Expr {
        self.through_on(self.intermediate())
    }

    /// [`Self::through_column`], with a through relation's intermediate table named `intermediate`.
    fn through_on(&self, intermediate: &str) -> Expr {
        match &self.kind {
            Kind::Has { .. } | Kind::BelongsTo(_) => col(format!("{}.{}", N::META.table, self.related_column)),
            Kind::BelongsToMany(JoinTable {
                table, parent_column, ..
            }) => col(format!("{table}.{parent_column}")),
            Kind::Through(_) => col(format!("{intermediate}.{}", self.related_column)),
        }
    }

    /// The name that a through relation's queries give its intermediate table: the table's own
    /// name, or an alias when the parent or related model reads the same table. Other relations
    /// have no intermediate table, and get an empty name they don't read.
    fn intermediate(&self) -> &'static str {
        let Kind::Through(through) = &self.kind else {
            return "";
        };
        let table = through.second.table();
        if table == N::META.table || table == P::META.table {
            INTERMEDIATE
        } else {
            table
        }
    }

    /// `query` with what reaches the related rows from the parent, and, for a relation with
    /// `of_many`, only the row it picks for each parent.
    fn related(&self, query: Builder<N>) -> Builder<N> {
        let query = self.joined(query, self.intermediate());
        match self.of_many {
            Some(of_many) => query.filter(self.picked(of_many)),
            None => query,
        }
    }

    /// `query` joined to the join table, for a `#[belongs_to_many]` relation, or to the
    /// intermediate table, named `intermediate`, for a through relation, or filtered to the
    /// parent's morph name, for a `#[morph_one]` or `#[morph_many]` relation.
    ///
    /// A relation with a `filter` also keeps only the rows that meet it. A through relation keeps
    /// only the intermediate rows that meet its first relation's `filter`.
    fn joined(&self, query: Builder<N>, intermediate: &str) -> Builder<N> {
        let query = query.filter(self.filter.and_then(|filter| filter()));
        match &self.kind {
            Kind::Has { morph: Some(morph), .. } => query.filter(morph.condition()),
            Kind::Has { morph: None, .. } | Kind::BelongsTo(_) => query,
            Kind::BelongsToMany(JoinTable {
                table,
                related_column,
                morph,
                ..
            }) => {
                let on = col(format!("{table}.{related_column}")).eq(col(format!(
                    "{}.{}",
                    N::META.table,
                    self.related_column
                )));
                let query = query.join(*table, on);
                match morph {
                    Some(JoinMorph { column, name }) => query.filter(col(format!("{table}.{column}")).eq(*name)),
                    None => query,
                }
            }
            Kind::Through(Through { second, morph, filter }) => {
                let query = second.join(query, intermediate, self.name);
                let query = match morph {
                    Some(column) => query.filter(col(format!("{intermediate}.{column}")).eq(P::META.morph)),
                    None => query,
                };
                let Some(mut condition) = filter.and_then(|filter| filter()) else {
                    return query;
                };
                if intermediate != second.table() {
                    let table: Vec<String> = second.table().split('.').map(str::to_owned).collect();
                    Requalify {
                        table: &table,
                        alias: intermediate,
                    }
                    .condition(&mut condition);
                }
                query.filter(condition)
            }
        }
    }

    /// Whether a related row is the one that `of_many` picks among its parent's related rows: its
    /// key is the key of the first of them in `of_many`'s order, which a correlated subquery
    /// finds. Conditions that a caller adds apply after the pick.
    fn picked(&self, of_many: OfMany) -> Condition {
        let alias = reserved_alias();
        let intermediate = reserved_alias();
        let mut candidates = self.joined(__query::<N>(), &intermediate);
        let table: Vec<String> = N::META.table.split('.').map(str::to_owned).collect();
        let requalify = Requalify {
            table: &table,
            alias: &alias,
        };
        requalify.select(&mut candidates.select);
        let mut partition = self.through_on(&intermediate);
        requalify.expr(&mut partition);
        candidates.select.from = Source::from(format!("{} as {alias}", N::META.table));

        let key = col(format!("{alias}.{}", N::META.key.name()));
        candidates.select.columns = vec![key.clone().into()];
        let mut candidates = candidates.filter(partition.eq(self.through_column()));
        if of_many.column != N::META.key.name() {
            let column = col(format!("{alias}.{}", of_many.column));
            candidates = candidates
                .filter(!column.clone().is_null())
                .order_by(column.order(of_many.direction));
        }
        let first = candidates.order_by(key.order(of_many.direction)).limit(1);

        col(format!("{}.{}", N::META.table, N::META.key.name())).eq(first)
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
    fn distribute(&self, parents: &mut [&mut P], rows: Vec<(K, N, S::Join)>) -> Result<()> {
        let mut related: HashMap<K, Vec<(N, S::Join)>> = HashMap::new();
        for (key, model, join) in rows {
            related.entry(key).or_default().push((model, join));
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
        let query = self.related(on_parents(query, parents));
        let rows = related_rows::<N, K, S::Join>(query, self.through_column(), keys, location).await?;
        self.distribute(parents, rows).map_err(|error| error.at(location))
    }

    /// Compute `aggregate` from the related rows of `parents`, with one grouped query per chunk
    /// of their keys.
    async fn aggregate_into(
        &self,
        parents: &mut [&mut P],
        query: Builder<N>,
        aggregate: &Aggregate,
        location: &'static Location<'static>,
    ) -> Result<()> {
        let through = self.through_column();
        let mut grouped = self
            .related(on_parents(query, parents))
            .retyped::<()>()
            .called_at(location);
        grouped.select.columns = vec![through.clone().alias(THROUGH), aggregate.select()];
        grouped.select.group_by = vec![through.clone()];
        grouped.select.order_by.clear();
        grouped.select.limit = None;
        grouped.select.offset = None;

        let mut rows = HashMap::new();
        for keys in self.keys(parents).chunks(CHUNK) {
            let chunk = grouped.clone().filter(through.clone().is_in(keys.iter().cloned()));
            for row in chunk.into_query().select().await? {
                rows.insert(row.try_get::<K>(THROUGH)?, row);
            }
        }
        for parent in parents {
            let row = (self.parent_key)(parent).and_then(|key| rows.get(key));
            aggregate
                .put((self.field)(parent).aggregates_mut(), row)
                .map_err(|error| error.at(location))?;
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
        let mut query = self.related(parent.__connection().relate(__query::<N>()));
        if let Kind::Through(through) = &self.kind {
            query.creates = Creates::ReadOnly {
                relation: self.name,
                create_through: through.second.name(),
            };
        }
        let Some(key) = (self.parent_key)(parent) else {
            return query.filter(Condition::never());
        };
        let mut creates = attributes(self.condition().as_ref());
        if let Kind::Has { fill, morph } = &self.kind {
            fill(&mut creates, self.related_column, key.clone());
            if let Some(morph) = morph {
                (morph.fill)(&mut creates, morph.name);
            }
        }
        query.creates.extend(Creates::Sets(creates));

        query.filter(self.through_column().eq(key.clone()))
    }

    fn load<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.load_into(parents, query, location))
    }

    fn aggregate<'a>(
        &'a self,
        parents: &'a mut [&mut P],
        query: Builder<N>,
        aggregate: &'a Aggregate,
        missing: bool,
        location: &'static Location<'static>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if missing {
                let mut lacking = self.lacking(parents, |field| aggregate.held_by(field.aggregates()));
                self.aggregate_into(&mut lacking, query, aggregate, location).await
            } else {
                self.aggregate_into(parents, query, aggregate, location).await
            }
        })
    }

    fn count(&self, query: Builder<N>) -> Expr {
        let mut counting = correlate(
            self.related(query),
            self.through_column(),
            P::META.table,
            self.parent_column(),
        );
        counting.select.columns = vec![col("*").count().into()];
        counting.into_expr()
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

    fn exists(&self, query: Builder<N>) -> Condition {
        correlated(
            self.related(query),
            self.through_column(),
            P::META.table,
            self.parent_column(),
        )
    }

    fn condition(&self) -> Option<Condition> {
        self.filter.and_then(|filter| filter())
    }

    fn join_table(&self) -> Option<&JoinTable> {
        match &self.kind {
            Kind::BelongsToMany(table) => Some(table),
            Kind::Has { .. } | Kind::BelongsTo(_) | Kind::Through(_) => None,
        }
    }

    fn put(&self, parent: &mut P, related: Vec<N>) -> Result<()> {
        let rows = related
            .into_iter()
            .map(|model| Some((model, S::Join::__unwritten()?)))
            .collect::<Option<Vec<_>>>();
        match rows {
            Some(rows) => (self.field)(parent).fill(rows, self.name),
            None => Ok(()),
        }
    }

    fn sets_parent(&self) -> bool {
        matches!(self.kind, Kind::BelongsTo(_))
    }

    fn set_parent(&self, create: CreateBuilder<P>, parent: Parent<N>) -> Option<CreateBuilder<P>> {
        match self.kind {
            Kind::BelongsTo(set) => Some(set(create, parent)),
            Kind::Has { .. } | Kind::BelongsToMany(_) | Kind::Through(_) => None,
        }
    }

    fn holds_one(&self) -> bool {
        S::HOLDS_ONE
    }

    fn inverse(&self) -> Option<Inverse<N, P>> {
        match &self.kind {
            Kind::Has { morph: Some(morph), .. } => Some(Inverse::MorphTo(morph.hold)),
            Kind::Has { morph: None, .. } => N::__inverse(TypeId::of::<P>(), self.related_column)?
                .downcast_ref::<&'static dyn AnyRelation<N, P>>()
                .copied()
                .map(Inverse::BelongsTo),
            Kind::BelongsTo(_) | Kind::BelongsToMany(_) | Kind::Through(_) => None,
        }
    }

    fn join_parent(&self, query: Builder<N>, parent: &str, through: &'static str) -> Builder<N> {
        let (Kind::Has { morph, .. }, None) = (&self.kind, self.of_many) else {
            panic!(
                "{through} reaches its rows through {}, which must be a `#[has_one]`, `#[has_many]`, `#[morph_one]`, \
                 or `#[morph_many]` relation without `of_many`",
                self.name
            );
        };
        let source = if parent == P::META.table {
            Source::from(parent)
        } else {
            Source::from(format!("{} as {parent}", P::META.table))
        };
        let on = col(format!("{parent}.{}", self.parent_column)).eq(col(format!(
            "{}.{}",
            N::META.table,
            self.related_column
        )));
        let query = query.join(source, on).filter(self.condition());
        query.filter(morph.as_ref().map(MorphColumn::condition))
    }
}

/// Whether `query` returns a row whose `through` column holds `parent_column`, a column of the
/// outer query's `parent_table`, as a correlated `exists` subquery.
pub(super) fn correlated<N>(query: Builder<N>, through: Expr, parent_table: &str, parent_column: Expr) -> Condition {
    exists(correlate(query, through, parent_table, parent_column))
}

/// The rows of `query` whose `through` column holds `parent_column`, a column of the outer
/// query's `parent_table`, as a subquery.
fn correlate<N>(mut query: Builder<N>, mut through: Expr, parent_table: &str, parent_column: Expr) -> Builder<N> {
    // A self-relation's subquery reads the outer query's table, so it names it differently, and
    // the outer table's columns stay correlated.
    let parent = TableName::parse(parent_table);
    if matches!(&query.select.from.0, SourceKind::Table { name, alias: None } if *name == parent) {
        let alias = reserved_alias();
        let table: Vec<String> = parent_table.split('.').map(str::to_owned).collect();
        let requalify = Requalify {
            table: &table,
            alias: &alias,
        };
        requalify.select(&mut query.select);
        requalify.expr(&mut through);
        query.select.from = Source::from(format!("{parent_table} as {alias}"));
    }

    query.filter(through.eq(parent_column))
}

/// The rows of `query` whose `through` column holds one of `keys`, each with that key and its join
/// row, and with the query's own relations loaded.
async fn related_rows<N: Model, K, J: JoinItem<N>>(
    query: Builder<N>,
    through: Expr,
    keys: Vec<K>,
    location: &'static Location<'static>,
) -> Result<Vec<(K, N, J)>>
where
    K: Clone + Decode + IntoExpr + Send + 'static,
{
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let loaders = query.eager.clone();
    let mut rows = query.model_rows().called_at(location);
    rows.select.columns.push(through.clone().alias(THROUGH));
    J::__select(&mut rows.select.columns);
    let per_parent = rows.select.limit.is_some() || rows.select.offset.is_some();

    let mut related = Vec::new();
    for keys in keys.chunks(CHUNK) {
        let chunk = rows.clone().filter(through.clone().is_in(keys.iter().cloned()));
        let chunk = if per_parent {
            ranked::<N>(chunk, through.clone())
        } else {
            chunk
        };
        related.extend(chunk.get::<Related<K, N, J>>().await?);
    }

    let (rows, mut models): (Vec<(K, J)>, Vec<N>) = related
        .into_iter()
        .map(|Related(key, model, join)| ((key, join), model))
        .unzip();
    load_all(&loaders, &mut models, location).await?;

    Ok(rows
        .into_iter()
        .zip(models)
        .map(|((key, join), model)| (key, model, join))
        .collect())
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

/// `query`, of the related models of `parents`, on the connection the parents were read from,
/// unless the query names its own.
fn on_parents<P: Model, N>(query: Builder<N>, parents: &[&mut P]) -> Builder<N> {
    match parents.first() {
        Some(parent) => parent.__connection().relate(query),
        None => query,
    }
}

/// A related model with the parent key it was found by, and its join row.
struct Related<K, N, J>(K, N, J);

impl<K: Decode, N: Model, J: JoinItem<N>> FromRow for Related<K, N, J> {
    fn from_row(row: &AnyRow) -> Result<Self> {
        Ok(Self(row.try_get(THROUGH)?, N::from_row(row)?, J::__decode(row)?))
    }

    fn __read_from(&mut self, connection: &Arc<str>) {
        self.1.__read_from(connection);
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

//! Model factories: a model's default row, with states, sequences, and related models, for tests
//! and seeders.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::panic::Location;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use tokio::sync::OnceCell;

use super::create::{CreateBuilder, CreateMany, IntoParent, Parent};
use super::faker::{Faker, UniqueValues};
use super::many_to_many::runs;
use super::query::__query;
use super::relation::{Relation, RelationQuery};
use super::{__BelongsToRelation, __Has, __HasMany, ManyToMany, Model};
use crate::Result;
use crate::context::Context;
use crate::db::{Builder, Values};
use crate::hash::PasswordHash;

/// What factories keep for one application: the values that `unique()` gave out, and the hashes
/// of the passwords that definitions set.
#[derive(Debug, Default)]
pub(crate) struct Factories {
    pub(crate) unique: Arc<UniqueValues>,
    passwords: Mutex<HashMap<String, Arc<OnceCell<PasswordHash>>>>,
}

/// A step that a factory applies to each row's create, in the order the code added it: a state,
/// a sequence, a parent, or children. It gets the row's position among the rows of one `create`.
type Step<M> = Arc<dyn Fn(CreateBuilder<M>, &mut Faker, &Scope, usize) -> CreateBuilder<M> + Send + Sync>;

type Callback<M> = Arc<dyn Fn(M) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The rows of a model `M` that a factory makes, before any are created. `#[factory]` wraps it in
/// the app's factory, such as `UserFactory`, which adds the factory's own states. See
/// [`factory`](macro@super::factory).
#[must_use = "a factory does nothing until it creates its rows"]
pub struct Factory<M: Model> {
    definition: fn(&mut Faker) -> CreateBuilder<M>,
    steps: Vec<Step<M>>,
    callbacks: Vec<Callback<M>>,
    recycled: Recycled,
}

impl<M: Model> Factory<M> {
    #[doc(hidden)]
    pub fn __new(definition: fn(&mut Faker) -> CreateBuilder<M>) -> Self {
        Self {
            definition,
            steps: Vec::new(),
            callbacks: Vec::new(),
            recycled: Recycled::default(),
        }
    }

    /// Change each row's create, after the definition and the earlier states. The closure gets
    /// the create builder and the [`Faker`].
    pub fn state(self, state: impl Fn(M::Create, &mut Faker) -> M::Create + Send + Sync + 'static) -> Self {
        self.step(move |create, fake, _, _| state(create.into(), fake).into())
    }

    /// Create `children` with each row, through `relation`: a factory, or `count` of one through a
    /// `#[has_many]` or `#[belongs_to_many]` relation. Through a `#[belongs_to_many]` relation,
    /// `children` may also be models that exist, and a pair of either and the values of their join
    /// rows, such as `(&tags, db::values! { pinned: true })`. Each created child holds the new row
    /// in its `#[belongs_to]` relation back to it, when its model declares one, before the child's
    /// [`after_creating`](Self::after_creating) callbacks run.
    ///
    /// # Panics
    /// The compiler rejects a relation and children that don't fit, except when the model has
    /// relations of several kinds to the same model. Then this panics when `relation` is a
    /// `#[belongs_to]` relation, or a `#[has_one]` relation and `children` is `count` of a factory.
    #[track_caller]
    pub fn has<R, Q, C>(self, relation: R, children: C) -> Self
    where
        R: Fn(&M) -> Q + Copy + Send + Sync + 'static,
        Q: ChildrenQuery<M>,
        C: IntoChildren<M, Q>,
    {
        let definition = relation.__relation();
        assert!(
            !definition.sets_parent(),
            "`{}` is a `#[belongs_to]` relation, so `has` can't create its model; give the parent with `for_`",
            definition.name()
        );
        let children = children.__children();
        assert!(
            !definition.holds_one() || children.count == 1,
            "`{}` is a `#[has_one]` relation, so `has` takes one factory, not `count({})` of one",
            definition.name(),
            children.count
        );
        self.step(move |create, _, scope, _| Q::__create(create, relation, &children, scope))
    }

    /// Give each row `parent` through `relation`, a `#[belongs_to]` relation: a model, a
    /// reference to one, or a factory, which creates one model for every row of a `create`.
    ///
    /// # Panics
    /// The compiler rejects a relation that isn't `#[belongs_to]`, except when the model also has
    /// a `#[belongs_to]` relation to the same model. Then this panics.
    #[track_caller]
    pub fn for_<R: __BelongsToRelation<M>>(self, relation: R, parent: impl ForParent<R::Related>) -> Self {
        let definition = relation.__relation();
        assert!(
            definition.sets_parent(),
            "`{}` isn't a `#[belongs_to]` relation, so `for_` can't set it; create its models with `has`",
            definition.name()
        );
        static SHARED: AtomicU64 = AtomicU64::new(0);
        let id = SHARED.fetch_add(1, Ordering::Relaxed);
        let parent = Arc::new(parent.__for_parent());
        self.step(move |create, _, scope, _| {
            definition
                .set_parent(create, parent.get(scope, id))
                .expect("`for_` checked that the relation sets a parent")
        })
    }

    /// Use `models` for each parent of their type that a definition or `for_` would create from a
    /// factory, here and in the factories this one runs. A list gives each parent one of its
    /// models, at random.
    pub fn recycle<N: Model>(mut self, models: impl IntoModels<N>) -> Self {
        self.recycled = self.recycled.with(models.__models());
        self
    }

    /// Run `callback` with each model the factory creates, once it holds the related models that
    /// the factory wrote, inside the create's transaction. An error rolls back the create.
    ///
    /// ```no_run
    /// # use laravel::model::{Faker, IntoCreate, create, factory, model};
    /// # #[model] #[derive(Clone)] pub struct User { pub id: i64, pub name: String }
    /// # #[factory(User)] pub struct UserFactory;
    /// # impl UserFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<User> { create!(User { name: fake.name() }) } }
    /// impl UserFactory {
    ///     pub fn announced(self) -> Self {
    ///         self.after_creating(|user| async move {
    ///             tracing::info!(user = user.id, "Created a user");
    ///
    ///             Ok(())
    ///         })
    ///     }
    /// }
    /// ```
    pub fn after_creating<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.callbacks.push(Arc::new(move |model| Box::pin(callback(model))));
        self
    }

    /// `count` rows, created together.
    pub fn count(self, count: usize) -> Many<M> {
        Many { factory: self, count }
    }

    /// The create of one row, from the definition and the factory's states. Await it to create the
    /// row, or call a setter first to change a column.
    ///
    /// # Panics
    /// Panics outside the application, which holds the factory's fake data.
    #[track_caller]
    pub fn create(self) -> M::Create {
        self.build(&Scope::default(), 0).into()
    }

    #[doc(hidden)]
    pub fn __parent(self) -> Parent<M> {
        let scope = Scope::current();
        match scope.recycled.pick::<M>() {
            Some(model) => Parent::Model(model),
            // The factory builds its create once the row needs the parent, so a later value for
            // the column leaves it unbuilt...
            None => Parent::Later(Box::pin(async move { self.build(&scope, 0).run().await })),
        }
    }

    fn step(
        mut self,
        step: impl Fn(CreateBuilder<M>, &mut Faker, &Scope, usize) -> CreateBuilder<M> + Send + Sync + 'static,
    ) -> Self {
        self.steps.push(Arc::new(step));
        self
    }

    /// The create of the row at `index` among the rows of one create.
    #[track_caller]
    fn build(&self, scope: &Scope, index: usize) -> CreateBuilder<M> {
        let scope = scope.recycling(&self.recycled);
        let _building = Building::enter(&scope);
        let mut fake = Faker::current();
        let mut create = (self.definition)(&mut fake);
        for step in &self.steps {
            create = step(create, &mut fake, &scope, index);
        }
        for callback in &self.callbacks {
            let callback = Arc::clone(callback);
            create = create.created(move |model| callback(model.clone()));
        }
        create
    }
}

impl<M: Model> Clone for Factory<M> {
    fn clone(&self) -> Self {
        Self {
            definition: self.definition,
            steps: self.steps.clone(),
            callbacks: self.callbacks.clone(),
            recycled: self.recycled.clone(),
        }
    }
}

impl<M: Model> fmt::Debug for Factory<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Factory")
            .field("model", &M::META.name)
            .field("steps", &self.steps.len())
            .field("callbacks", &self.callbacks.len())
            .finish_non_exhaustive()
    }
}

impl<M: Model> IntoParent<M> for Factory<M> {
    fn __parent(self) -> Parent<M> {
        Factory::__parent(self)
    }
}

/// `count` rows of a factory, which `count` returns. It has the factory's generic methods, and
/// [`sequence`](Self::sequence), but not the states of the app's factory, so call those before
/// `count`.
#[must_use = "a factory does nothing until it creates its rows"]
pub struct Many<M: Model> {
    factory: Factory<M>,
    count: usize,
}

impl<M: Model> Many<M> {
    /// Change each row's create, as [`Factory::state`] does.
    pub fn state(self, state: impl Fn(M::Create, &mut Faker) -> M::Create + Send + Sync + 'static) -> Self {
        self.map(|factory| factory.state(state))
    }

    /// Change each row's create by its position, counting from 0, such as to make every other user
    /// an admin. The closure gets the create builder, the [`Faker`], and the position.
    pub fn sequence(
        self,
        sequence: impl Fn(M::Create, &mut Faker, usize) -> M::Create + Send + Sync + 'static,
    ) -> Self {
        self.map(|factory| factory.step(move |create, fake, _, index| sequence(create.into(), fake, index).into()))
    }

    /// Create `children` with each row, as [`Factory::has`] does.
    ///
    /// # Panics
    /// Panics as [`Factory::has`] does.
    #[track_caller]
    pub fn has<R, Q, C>(self, relation: R, children: C) -> Self
    where
        R: Fn(&M) -> Q + Copy + Send + Sync + 'static,
        Q: ChildrenQuery<M>,
        C: IntoChildren<M, Q>,
    {
        let factory = self.factory.has(relation, children);
        Self { factory, ..self }
    }

    /// Give each row `parent`, as [`Factory::for_`] does. A factory creates one model, which every
    /// row belongs to.
    ///
    /// # Panics
    /// Panics as [`Factory::for_`] does.
    #[track_caller]
    pub fn for_<R: __BelongsToRelation<M>>(self, relation: R, parent: impl ForParent<R::Related>) -> Self {
        let factory = self.factory.for_(relation, parent);
        Self { factory, ..self }
    }

    /// Use `models` for the parents of their type, as [`Factory::recycle`] does.
    pub fn recycle<N: Model>(self, models: impl IntoModels<N>) -> Self {
        self.map(|factory| factory.recycle(models))
    }

    /// Run `callback` with each model, as [`Factory::after_creating`] does.
    pub fn after_creating<F, Fut>(self, callback: F) -> Self
    where
        F: Fn(M) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.map(|factory| factory.after_creating(callback))
    }

    /// The create of the rows, in one transaction. Await it to create them and get them back in order.
    ///
    /// # Panics
    /// Panics outside the application, which holds the factory's fake data.
    #[track_caller]
    pub fn create(self) -> CreateMany<M> {
        CreateMany::new(self.builds())
    }

    /// Insert the rows with as few statements as the driver's limit on parameters allows, without
    /// reading them back. It sets timestamps and generated keys, and runs no hooks, no events, and
    /// no [`after_creating`](Self::after_creating) callbacks, like `upsert`. Give it parents that
    /// exist, with `for_` or `recycle`.
    ///
    /// # Errors
    /// Fails when a row would create related models, when the factory has `after_creating`
    /// callbacks, when a row lacks a required column, or on query errors.
    ///
    /// # Panics
    /// Panics outside the application, which holds the factory's fake data.
    #[track_caller]
    pub fn insert(self) -> impl Future<Output = Result<()>> + Send + 'static {
        let location = Location::caller();
        let creates = self.builds();
        async move {
            let mut rows = Vec::with_capacity(creates.len());
            for create in creates {
                rows.push(create.into_row().await?);
            }
            for run in runs(rows) {
                let per_insert = (PARAMETERS / run[0].len().max(1)).max(1);
                for rows in run.chunks(per_insert) {
                    __query::<M>().called_at(location).insert(rows.to_vec()).await?;
                }
            }
            Ok(())
        }
    }

    #[track_caller]
    fn builds(&self) -> Vec<CreateBuilder<M>> {
        let scope = Scope::default();
        let mut builds = Vec::with_capacity(self.count);
        // A loop rather than `map`, so a missing application names the caller...
        for index in 0..self.count {
            builds.push(self.factory.build(&scope, index));
        }
        builds
    }

    fn map(self, change: impl FnOnce(Factory<M>) -> Factory<M>) -> Self {
        Self {
            factory: change(self.factory),
            count: self.count,
        }
    }
}

/// The most values one insert binds. SQLite allows 32,766, and PostgreSQL and MySQL 65,535.
const PARAMETERS: usize = 30_000;

impl<M: Model> Clone for Many<M> {
    fn clone(&self) -> Self {
        Self {
            factory: self.factory.clone(),
            count: self.count,
        }
    }
}

impl<M: Model> fmt::Debug for Many<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Many")
            .field("factory", &self.factory)
            .field("count", &self.count)
            .finish()
    }
}

/// What one `create` of a factory shares with the factories it runs: the recycled models, and the
/// parents that `for_` created.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Scope {
    recycled: Recycled,
    shared: Arc<Mutex<HashMap<u64, Box<dyn Any + Send>>>>,
}

impl fmt::Debug for Scope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Scope").finish_non_exhaustive()
    }
}

impl Scope {
    /// The scope of the factory whose definition or states are running, if any.
    fn current() -> Self {
        Building::current().unwrap_or_default()
    }

    fn recycling(&self, recycled: &Recycled) -> Self {
        Self {
            recycled: self.recycled.merge(recycled),
            shared: Arc::clone(&self.shared),
        }
    }

    /// The cell that holds the parent of the `for_` call `id`, for the rows of this create. It
    /// starts with a recycled model, when the scope has one.
    fn shared<N: Model>(&self, id: u64) -> Arc<OnceCell<N>> {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let cell = shared
            .entry(id)
            .or_insert_with(|| Box::new(Arc::new(OnceCell::new_with(self.recycled.pick::<N>()))));
        Arc::clone(
            cell.downcast_ref::<Arc<OnceCell<N>>>()
                .expect("each `for_` call holds one model type"),
        )
    }
}

/// The parent that `for_` gives each row.
#[doc(hidden)]
pub enum Shared<N: Model> {
    Model(N),
    /// A factory, which creates one parent for the rows of each create, with that create's scope,
    /// unless the scope recycles one.
    Factory(MakeFactory<N>),
}

/// The create of a factory's model, with the scope of the factory that it runs for.
type MakeFactory<N> = Arc<dyn Fn(&Scope) -> BoxFuture<'static, Result<N>> + Send + Sync>;

impl<N: Model> fmt::Debug for Shared<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(_) => formatter.write_str("Model"),
            Self::Factory(_) => formatter.write_str("Factory"),
        }
    }
}

impl<N: Model> Shared<N> {
    fn get(&self, scope: &Scope, id: u64) -> Parent<N> {
        match self {
            Self::Model(model) => Parent::Model(model.clone()),
            Self::Factory(make) => {
                let cell = scope.shared::<N>(id);
                if let Some(parent) = cell.get() {
                    return Parent::Model(parent.clone());
                }
                let make = Arc::clone(make);
                let scope = scope.clone();
                Parent::Later(Box::pin(
                    async move { cell.get_or_try_init(|| make(&scope)).await.cloned() },
                ))
            }
        }
    }
}

/// A parent that [`Factory::for_`] gives every row: a model, a reference to one, or a factory,
/// which creates one model for the rows of each `create`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the parent of every row",
    label = "expected a model, a reference to one, or a factory",
    note = "a create makes its model once; pass the factory, which `for_` runs for each `create`"
)]
pub trait ForParent<N: Model> {
    #[doc(hidden)]
    fn __for_parent(self) -> Shared<N>;
}

impl<N: Model> ForParent<N> for N {
    fn __for_parent(self) -> Shared<N> {
        Shared::Model(self)
    }
}

impl<N: Model> ForParent<N> for &N {
    fn __for_parent(self) -> Shared<N> {
        Shared::Model(self.clone())
    }
}

impl<N: Model> ForParent<N> for Factory<N> {
    fn __for_parent(self) -> Shared<N> {
        Shared::Factory(Arc::new(move |scope| self.build(scope, 0).run()))
    }
}

/// The recycled models of each type, as an `Arc<Vec<N>>` per model type.
#[derive(Clone, Default)]
struct Recycled(Arc<Vec<(TypeId, Arc<dyn Any + Send + Sync>)>>);

impl Recycled {
    fn with<N: Model>(&self, models: Vec<N>) -> Self {
        let mut recycled = (*self.0).clone();
        recycled.push((TypeId::of::<N>(), Arc::new(models)));
        Self(Arc::new(recycled))
    }

    fn merge(&self, other: &Self) -> Self {
        if other.0.is_empty() {
            return self.clone();
        }
        let mut recycled = (*self.0).clone();
        recycled.extend(other.0.iter().cloned());
        Self(Arc::new(recycled))
    }

    /// One of the recycled models of type `N`, at random.
    fn pick<N: Model>(&self) -> Option<N> {
        let models: Vec<&N> = self
            .0
            .iter()
            .filter(|(model, _)| *model == TypeId::of::<N>())
            .filter_map(|(_, models)| models.downcast_ref::<Vec<N>>())
            .flatten()
            .collect();
        if models.is_empty() {
            return None;
        }
        Some(models[fake::rand::random_range(0..models.len())].clone())
    }
}

thread_local! {
    /// The scopes of the factories whose definitions and states are running on this thread.
    static BUILDING: RefCell<Vec<Scope>> = const { RefCell::new(Vec::new()) };
}

/// While it lives, a factory's definition and states are running with its scope.
struct Building;

impl Building {
    fn enter(scope: &Scope) -> Self {
        BUILDING.with_borrow_mut(|scopes| scopes.push(scope.clone()));
        Self
    }

    fn current() -> Option<Scope> {
        BUILDING.with_borrow(|scopes| scopes.last().cloned())
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        BUILDING.with_borrow_mut(Vec::pop);
    }
}

/// The hash of `password`. A factory's definitions and states share one hash per password in the
/// application, so creating many users hashes their password once.
pub(super) fn hash(password: String) -> BoxFuture<'static, Result<PasswordHash>> {
    let shared = Building::current().and_then(|_| Context::current()).map(|context| {
        let mut passwords = context
            .factories()
            .passwords
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(passwords.entry(password.clone()).or_default())
    });
    Box::pin(async move {
        match shared {
            Some(hash) => hash.get_or_try_init(|| crate::hash::make(password)).await.cloned(),
            None => crate::hash::make(password).await,
        }
    })
}

/// Models of `N` for [`Factory::recycle`]: a model, a reference to one, or a `Vec` or slice of them.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a model or a list of models",
    label = "expected a model, a reference to one, or a `Vec` or slice of them"
)]
pub trait IntoModels<N: Model> {
    #[doc(hidden)]
    fn __models(self) -> Vec<N>;
}

impl<N: Model> IntoModels<N> for N {
    fn __models(self) -> Vec<N> {
        vec![self]
    }
}

impl<N: Model> IntoModels<N> for &N {
    fn __models(self) -> Vec<N> {
        vec![self.clone()]
    }
}

impl<N: Model> IntoModels<N> for Vec<N> {
    fn __models(self) -> Vec<N> {
        self
    }
}

impl<N: Model> IntoModels<N> for &[N] {
    fn __models(self) -> Vec<N> {
        self.to_vec()
    }
}

impl<N: Model> IntoModels<N> for &Vec<N> {
    fn __models(self) -> Vec<N> {
        self.clone()
    }
}

type ChildCreates<N> = Arc<dyn Fn(&Scope) -> Vec<CreateBuilder<N>> + Send + Sync>;

/// The related models that [`Factory::has`] creates or attaches for each row.
#[doc(hidden)]
pub struct Children<N: Model> {
    /// How many related models there are for each row.
    count: usize,
    /// The creates of the related models, for one row.
    creates: Option<ChildCreates<N>>,
    /// Models that exist, to attach.
    existing: Arc<Vec<N>>,
    /// The values of each join row, by the related model's position.
    values: Option<Arc<dyn Fn(usize) -> Values + Send + Sync>>,
}

impl<N: Model> fmt::Debug for Children<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Children")
            .field("existing", &self.existing.len())
            .finish_non_exhaustive()
    }
}

impl<N: Model> Children<N> {
    fn created(count: usize, factory: Factory<N>) -> Self {
        Self {
            count,
            creates: Some(Arc::new(move |scope| {
                (0..count).map(|index| factory.build(scope, index)).collect()
            })),
            existing: Arc::new(Vec::new()),
            values: None,
        }
    }

    fn existing(models: Vec<N>) -> Self {
        Self {
            count: models.len(),
            creates: None,
            existing: Arc::new(models),
            values: None,
        }
    }
}

/// The related models that [`Factory::has`] takes through a relation of `P` whose method returns
/// `Q`: a factory, or `count` of one through a `#[has_many]` relation. Through a
/// `#[belongs_to_many]` relation, also models that exist, and a pair of either and the values of
/// their join rows.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the related models of this relation",
    label = "expected a factory of the related model, or `count` of one",
    note = "through a `#[belongs_to_many]` relation, `has` also takes models that exist, and a pair of either and `db::values!`"
)]
pub trait IntoChildren<P: Model, Q: RelationQuery> {
    #[doc(hidden)]
    fn __children(self) -> Children<Q::Related>;
}

impl<P: Model + __Has<N>, N: Model> IntoChildren<P, Builder<N>> for Factory<N> {
    fn __children(self) -> Children<N> {
        Children::created(1, self)
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for Factory<N> {
    fn __children(self) -> Children<N> {
        Children::created(1, self)
    }
}

impl<P: Model + __HasMany<N>, N: Model> IntoChildren<P, Builder<N>> for Many<N> {
    fn __children(self) -> Children<N> {
        Children::created(self.count, self.factory)
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for Many<N> {
    fn __children(self) -> Children<N> {
        Children::created(self.count, self.factory)
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for &N {
    fn __children(self) -> Children<N> {
        Children::existing(vec![self.clone()])
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for &[N] {
    fn __children(self) -> Children<N> {
        Children::existing(self.to_vec())
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for &Vec<N> {
    fn __children(self) -> Children<N> {
        Children::existing(self.clone())
    }
}

impl<P: Model, N: Model> IntoChildren<P, ManyToMany<P, N>> for Vec<N> {
    fn __children(self) -> Children<N> {
        Children::existing(self)
    }
}

/// Related models with the same values for each of their join rows.
impl<P, N, C> IntoChildren<P, ManyToMany<P, N>> for (C, Values)
where
    P: Model,
    N: Model,
    C: IntoChildren<P, ManyToMany<P, N>>,
{
    fn __children(self) -> Children<N> {
        let (children, values) = self;
        Children {
            values: Some(Arc::new(move |_| values.clone())),
            ..children.__children()
        }
    }
}

/// Related models with the values of each join row by the related model's position.
impl<P, N, C, F> IntoChildren<P, ManyToMany<P, N>> for (C, F)
where
    P: Model,
    N: Model,
    C: IntoChildren<P, ManyToMany<P, N>>,
    F: Fn(usize) -> Values + Send + Sync + 'static,
{
    fn __children(self) -> Children<N> {
        let (children, values) = self;
        Children {
            values: Some(Arc::new(values)),
            ..children.__children()
        }
    }
}

/// A query that a relation of `P` returns, through which [`Factory::has`] writes related models:
/// a model query, or a [`ManyToMany`].
pub trait ChildrenQuery<P: Model>: RelationQuery {
    #[doc(hidden)]
    fn __create<R>(
        create: CreateBuilder<P>,
        relation: R,
        children: &Children<Self::Related>,
        scope: &Scope,
    ) -> CreateBuilder<P>
    where
        R: Fn(&P) -> Self + Copy + Send + Sync + 'static;
}

impl<P: Model, N: Model> ChildrenQuery<P> for Builder<N> {
    fn __create<R>(create: CreateBuilder<P>, relation: R, children: &Children<N>, scope: &Scope) -> CreateBuilder<P>
    where
        R: Fn(&P) -> Self + Copy + Send + Sync + 'static,
    {
        let creates = children
            .creates
            .as_ref()
            .map_or_else(Vec::new, |creates| creates(scope));
        create.children(relation, creates)
    }
}

impl<P: Model, N: Model> ChildrenQuery<P> for ManyToMany<P, N> {
    fn __create<R>(create: CreateBuilder<P>, relation: R, children: &Children<N>, scope: &Scope) -> CreateBuilder<P>
    where
        R: Fn(&P) -> Self + Copy + Send + Sync + 'static,
    {
        let mut create = match &children.creates {
            Some(creates) => {
                let values = children.values.clone();
                create.children_through(relation, creates(scope), move |query: Self, child, index| {
                    query.attaching_with(child, values.as_ref().map(|values| values(index)))
                })
            }
            None => create,
        };
        if children.existing.is_empty() {
            return create;
        }
        let collected = create.collected(relation);
        let existing = Arc::clone(&children.existing);
        let values = children.values.clone();
        let location = create.location();
        create.after(move |parent| {
            let rows = existing
                .iter()
                .enumerate()
                .map(|(index, model)| {
                    let key = N::META.key.get(model).clone();
                    (key, values.as_ref().map(|values| values(index)))
                })
                .collect();
            collected
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(existing.iter().cloned());
            Box::pin(relation(parent).insert_rows(rows, location))
        })
    }
}

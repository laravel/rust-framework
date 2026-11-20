//! Creating models: the builder that `#[model]` wraps, batches, and the insert.

use std::any::{Any, TypeId};
use std::panic::Location;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::factory::Scope;
use super::lifecycle::{ColumnValues, Created, CreatedColumns, Creates, Draft, Entries, fire};
use super::loaded::Slot;
use super::morph::{IntoMorphParent, Morph, MorphField, MorphParent, MorphSlot};
use super::query::{__query, on};
use super::relation::{Relation, RelationQuery};
use super::update::UpdateBuilder;
use super::write::{Assignments, Columns, FillValue, Pending};
use super::{Column, ColumnsOf, Fill, ForeignKey, KeySource, Model, ModelKey, Timestamps};
use crate::Result;
use crate::db::{AnyConnection, AnyRow, Builder, Expr, IntoExpr, On, RowReader, Values};
use futures_util::future::BoxFuture;

/// The values of a row to insert, and what to do around the insert. `#[model]` wraps it in the
/// model's create builder, such as `PostCreate`, which adds a setter per column.
#[doc(hidden)]
#[must_use = "a create does nothing until it's awaited"]
pub struct CreateBuilder<M: Model> {
    /// The columns that a find-or-create's condition compares with values. The values that the
    /// code sets replace them.
    attributes: Entries<M>,
    values: Assignments<M>,
    /// The columns of the relation that the create goes through, such as its foreign key. They
    /// replace the values that the code sets.
    creates: Creates<M>,
    /// What runs with the new model after the insert, such as creating related models.
    after: Vec<After<M>>,
    /// What puts the related models that the create wrote into the new model's relation fields.
    holds: Vec<Hold<M>>,
    /// The related models that the create writes through each relation, by the relation method's
    /// type, as an `Arc<Mutex<Vec<N>>>`.
    collected: Vec<(TypeId, Box<dyn Any + Send>)>,
    /// What runs with the new model once it holds its related models.
    created: Vec<After<M>>,
    /// The connection to insert on: the model's, or that of the query the create goes through.
    on: On,
    quietly: bool,
    /// The scope of the factory that built the create, which `recycle` adds models to.
    pub(super) scope: Option<Scope>,
    location: &'static Location<'static>,
}

type After<M> = Box<dyn FnOnce(&M) -> BoxFuture<'static, Result<()>> + Send>;

type Hold<M> = Box<dyn FnOnce(&mut M) -> Result<()> + Send>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A model that a struct literal nested in `create!` creates, such as `Comment { .. }` in a post's
/// `comments` field. `#[model]` implements it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`create!` reads `{Self} {{ .. }}` as a related model to create, but `{Self}` isn't a model",
    label = "a struct literal in `create!` creates a related model",
    note = "to set a column to a struct value, wrap the value in parentheses, such as `({Self} {{ .. }})`"
)]
pub trait __Related: Model {
    #[track_caller]
    fn __create() -> Self::Create {
        CreateBuilder::new().into()
    }
}

impl<M: Model> CreateBuilder<M> {
    #[track_caller]
    #[expect(
        clippy::new_without_default,
        reason = "`new` records the caller's location, which `Default` can't"
    )]
    pub fn new() -> Self {
        Self::at(Location::caller())
    }

    pub(super) fn at(location: &'static Location<'static>) -> Self {
        Self {
            attributes: Entries::default(),
            values: Assignments::default(),
            creates: Creates::default(),
            after: Vec::new(),
            holds: Vec::new(),
            collected: Vec::new(),
            created: Vec::new(),
            on: on::<M>(),
            quietly: false,
            scope: None,
            location,
        }
    }

    /// Insert `value` into `column`: one column, or each column of a
    /// [`db::Embed`](crate::db::Embed) field.
    pub fn set<C: ColumnsOf<M>, V: FillValue<C::Value>>(mut self, column: C, value: V) -> Self {
        self.values.__set(column, value);
        self
    }

    /// Insert the values of `input`. Pass `&input` to keep `input`, which clones the filled fields.
    pub fn fill(mut self, input: impl Fill<M>) -> Self {
        input.__fill(&mut self.values);
        self
    }

    /// Insert the key of `parent` into `foreign`, the column of a `#[belongs_to]` relation, and
    /// hold the parent in the relation's field, `field`. A parent that's a create is created first.
    pub fn belongs_to<N, K, F, S>(
        mut self,
        foreign: Column<M, F>,
        owner: Column<N, K>,
        parent: impl IntoParent<N>,
        field: fn(&mut M) -> &mut S,
        relation: &'static str,
    ) -> Self
    where
        N: Model,
        K: Clone + PartialEq + Send + Sync + 'static,
        F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
        S: Slot<N, Join = ()>,
    {
        let held = Arc::new(Mutex::new(None));
        match parent.__parent() {
            Parent::Model(parent) => {
                self.values.__set(foreign, F::__from_key(owner.get(&parent).clone()));
                *lock(&held) = Some(parent);
            }
            Parent::Later(parent) => {
                let held = Arc::clone(&held);
                let key = async move {
                    let parent = parent.await?;
                    let key = F::__from_key(owner.get(&parent).clone());
                    *lock(&held) = Some(parent);
                    Ok(key)
                };
                self.values.push(foreign, key, true);
            }
        }
        // A later value for the column replaces this parent, so hold it only when the row has its key...
        self.holds.push(Box::new(move |model| match lock(&held).take() {
            Some(parent) if foreign.get(model).key() == Some(owner.get(&parent)) => {
                field(model).fill(vec![(parent, ())], relation)
            }
            _ => Ok(()),
        }));
        self
    }

    /// Set the type and key columns of the `#[morph_to]` relation `K` to `value`'s, and hold
    /// `value` in the relation's field.
    pub fn morph_to<K: MorphField<Parent = M>>(mut self, value: impl IntoMorphParent<K::Enum>) -> Self {
        let held = Arc::new(Mutex::new(None));
        match value.__morph_parent() {
            MorphParent::Model(value) => {
                let (morph, key) = super::morph::columns::<K>(&value);
                self.values.__set(K::TYPE, morph);
                self.values.__set(K::ID, key);
                *lock(&held) = Some(value);
            }
            MorphParent::Later(morph, value) => {
                self.values.__set(K::TYPE, K::Type::__from_key(morph));
                let held = Arc::clone(&held);
                let key = async move {
                    let value = value.await?;
                    let key = K::Id::__from_key(Morph::key(&value).clone());
                    *lock(&held) = Some(value);
                    Ok(key)
                };
                self.values.push(K::ID, key, true);
            }
        }
        // A later value for a column replaces this model, so hold it only when the row refers to it.
        self.holds.push(Box::new(move |model| match lock(&held).take() {
            Some(value)
                if K::TYPE.get(model).key() == Some(&Morph::morph(&value))
                    && K::ID.get(model).key() == Some(Morph::key(&value)) =>
            {
                MorphSlot::fill(K::field(model), Some(value), K::NAME)
            }
            _ => Ok(()),
        }));
        self
    }

    /// Create each of `children` through `relation` after the insert, such as the posts of a new
    /// user, and hold them in the relation's field.
    pub fn children<N, Q, R>(self, relation: R, children: impl IntoIterator<Item: Into<CreateBuilder<N>>>) -> Self
    where
        N: Model,
        Q: RelationQuery<Related = N>,
        R: Fn(&M) -> Q + Copy + Send + Sync + 'static,
    {
        let children = children.into_iter().map(Into::into).collect();
        self.children_through(relation, children, |query, child, _| query.__through(child))
    }

    /// Create each of `children` after the insert, through `through`, which takes the query of
    /// `relation`, the child, and its position, and hold them in the relation's field.
    pub(super) fn children_through<N, Q, R>(
        mut self,
        relation: R,
        children: Vec<CreateBuilder<N>>,
        through: impl Fn(Q, CreateBuilder<N>, usize) -> CreateBuilder<N> + Send + 'static,
    ) -> Self
    where
        N: Model,
        Q: RelationQuery<Related = N>,
        R: Fn(&M) -> Q + Copy + Send + Sync + 'static,
    {
        let collected = self.collected(relation);
        let inverse = relation.__relation().inverse();
        self.after(move |parent| {
            // Each child holds its parent, without the parent's own relations, which hold the
            // child, before the child's callbacks run...
            let parent_model = inverse.map(|_| parent.__without_relations());
            let children: Vec<CreateBuilder<N>> = children
                .into_iter()
                .enumerate()
                .map(|(index, child)| {
                    let mut child = through(relation(parent), child, index);
                    if let (Some(inverse), Some(parent)) = (inverse, parent_model.clone()) {
                        child.holds.push(Box::new(move |model| inverse.hold(model, parent)));
                    }
                    child
                })
                .collect();
            Box::pin(async move {
                for child in children {
                    let child = child.run().await?;
                    lock(&collected).push(child);
                }
                Ok(())
            })
        })
    }

    /// The list of the models that the create writes through `relation`, which the new model's
    /// relation field holds once they're written.
    pub(super) fn collected<N, Q, R>(&mut self, relation: R) -> Arc<Mutex<Vec<N>>>
    where
        N: Model,
        Q: RelationQuery<Related = N>,
        R: Fn(&M) -> Q + Copy + Send + Sync + 'static,
    {
        let id = TypeId::of::<R>();
        if let Some(list) = self
            .collected
            .iter()
            .find(|(relation, _)| *relation == id)
            .and_then(|(_, list)| list.downcast_ref::<Arc<Mutex<Vec<N>>>>())
        {
            return Arc::clone(list);
        }
        let list = Arc::new(Mutex::new(Vec::new()));
        self.collected.push((id, Box::new(Arc::clone(&list))));
        let definition = relation.__relation();
        let held = Arc::clone(&list);
        self.holds.push(Box::new(move |model| {
            definition.put(model, std::mem::take(&mut *lock(&held)))
        }));
        list
    }

    /// Create without dispatching model events, as [`without_events`](super::without_events) does.
    /// Hooks still run.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }

    /// Start from `attributes`, which the values that the code sets replace.
    pub(super) fn with_attributes(mut self, attributes: Entries<M>) -> Self {
        self.attributes = attributes;
        self
    }

    /// Replace the values of the columns in `creates`, such as a relation's foreign key.
    /// Create through `query`, such as a relation's: on its connection, with the columns it sets.
    pub(super) fn through_query(mut self, query: Builder<M>) -> Self {
        self.creates.extend(query.creates);
        self.on = query.on;
        self
    }

    /// The connection the create inserts on.
    pub(super) fn connection(&self) -> Result<AnyConnection> {
        self.on.connection()
    }

    /// Run `after` with the new model, after the insert.
    pub(super) fn after(mut self, after: impl FnOnce(&M) -> BoxFuture<'static, Result<()>> + Send + 'static) -> Self {
        self.after.push(Box::new(after));
        self
    }

    /// Run `created` with the new model once it holds the related models that the create wrote.
    pub(super) fn created(
        mut self,
        created: impl FnOnce(&M) -> BoxFuture<'static, Result<()>> + Send + 'static,
    ) -> Self {
        self.created.push(Box::new(created));
        self
    }

    pub(super) const fn location(&self) -> &'static Location<'static> {
        self.location
    }

    /// Whether the create writes more than its row, so it runs in a transaction.
    fn writes_related(&self) -> bool {
        self.values.creates_rows(&|column| self.creates.has(column))
            || !self.after.is_empty()
            || !self.created.is_empty()
    }

    /// The update that sets these values on `model`, for a write that finds the row, such as
    /// `update_or_create`.
    pub(super) fn into_update<'a>(self, model: &'a mut M, writer: &str) -> Result<UpdateBuilder<'a, M>> {
        self.reject_related(writer, PASS_PARENTS)?;
        let update = UpdateBuilder::at(model, self.values, self.location);
        Ok(if self.quietly { update.quietly() } else { update })
    }

    /// This create, and a copy of its values for the update of a row that the insert finds taken,
    /// as in `update_or_create`. The values resolve once, so both set the same ones, such as one
    /// password hash. A create that writes related rows has no copy. Resolving its values early
    /// would create its parents outside the create's transaction, and an update can't create its
    /// children.
    pub(super) async fn with_update(mut self) -> Result<(Self, Option<Self>)> {
        if self.writes_related() {
            return Ok((self, None));
        }
        let mut values = std::mem::take(&mut self.values);
        let left_out = std::mem::take(&mut values.left_out);
        let values = values.pending.resolve().await?;
        let mut update = Self::at(self.location);
        update.values = Assignments::resolved(values.iter().map(|value| value.duplicate()).collect());
        update.quietly = self.quietly;
        self.values = Assignments::resolved(values);
        self.values.left_out = left_out;

        Ok((self, Some(update)))
    }

    /// Fail when the create writes related rows, which `writer` can't, and say how to `fix` it.
    fn reject_related(&self, writer: &str, fix: &str) -> Result<()> {
        if !self.writes_related() {
            return Ok(());
        }
        let message = format!(
            "`{writer}` can't create the related models of a `{}`; {fix}",
            M::META.name
        );
        Err(crate::error::fail(message).at(self.location))
    }

    /// The values to insert as a row with the timestamps and a generated key, without the hooks,
    /// for `writer`, which inserts rows without reading them back. Fails when the create writes
    /// related rows, and says how to `fix` it.
    pub(super) async fn into_row(self, writer: &str, fix: &str) -> Result<Values> {
        if !self.created.is_empty() {
            let message = format!(
                "`{writer}` can't run the `after_creating` callbacks of a `{}`; create the rows with `create`",
                M::META.name
            );
            return Err(crate::error::fail(message).at(self.location));
        }
        self.reject_related(writer, fix)?;
        let Assignments { pending, left_out, .. } = self.values;
        let columns = draft(
            self.attributes.into_columns(),
            pending,
            self.creates.into_columns(),
            self.location,
        )
        .await?;
        row(&columns, &left_out, &Shape::of::<M>(), self.location)
    }

    /// Insert the row, then run what comes after, without a transaction of its own.
    pub(super) fn run(self) -> BoxFuture<'static, Result<M>> {
        let Self {
            attributes,
            values,
            creates,
            after,
            holds,
            collected: _,
            created: callbacks,
            on,
            quietly,
            scope: _,
            location,
        } = self;
        let created = async move {
            let Assignments { pending, left_out, .. } = values;
            let columns = draft(attributes.into_columns(), pending, creates.into_columns(), location).await?;
            let mut draft = Draft::of(columns);
            M::creating(&mut draft).await?;
            let mut model = insert(draft, left_out, on, location).await?;
            for after in after {
                after(&model).await?;
            }
            for hold in holds {
                hold(&mut model).map_err(|error| error.at(location))?;
            }
            for callback in callbacks {
                callback(&model).await?;
            }

            Ok(model)
        };
        if quietly {
            Box::pin(super::without_events(created))
        } else {
            Box::pin(created)
        }
    }
}

/// The columns to insert: `attributes`, replaced by `values`, replaced by `creates`. It names no
/// model, so it compiles once for every model.
async fn draft(
    attributes: ColumnValues,
    mut values: Pending,
    creates: CreatedColumns,
    location: &'static Location<'static>,
) -> Result<ColumnValues> {
    let creates = creates.columns(location)?;
    // The relation's values replace these, so they don't resolve, such as a parent that a
    // factory would create...
    values.forget(&|column| creates.has(column));
    let mut draft = attributes;
    for value in values.resolve().await? {
        value.put(&mut draft);
    }
    draft.extend(creates);

    Ok(draft)
}

impl<M: Model> IntoFuture for CreateBuilder<M> {
    type Output = Result<M>;
    type IntoFuture = BoxFuture<'static, Result<M>>;

    fn into_future(self) -> Self::IntoFuture {
        if !self.writes_related() {
            return self.run();
        }

        Box::pin(async move {
            let connection = self.connection()?;
            let mut created = None;
            in_transaction(
                connection,
                Box::pin(async {
                    created = Some(self.run().await?);
                    Ok(())
                }),
            )
            .await?;

            Ok(created.expect("the transaction ran the create"))
        })
    }
}

/// Run `work` in a transaction on `connection`. It names no model, so it compiles once for every
/// model.
async fn in_transaction(connection: AnyConnection, work: BoxFuture<'_, Result<()>>) -> Result<()> {
    connection.transaction(async move |_| work.await).await
}

impl<M: Model> std::fmt::Debug for CreateBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CreateBuilder")
            .field("model", &M::META.name)
            .field("attributes", &self.attributes)
            .field("values", &self.values)
            .field("creates", &self.creates)
            .field("after", &self.after.len())
            .field("holds", &self.holds.len())
            .field("created", &self.created.len())
            .field("quietly", &self.quietly)
            .finish()
    }
}

/// What a create of a model `M` takes: a struct that derives [`Fill`], or a create builder, such
/// as `Post::create().title("Hello")` or `create!(Post { title: "Hello" })`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't create a `{M}`",
    label = "expected a `Fill` struct or a create builder",
    note = "pass a struct that derives `Fill` with `#[fills({M})]`, or a builder from `{M}::create()` or `create!`"
)]
pub trait IntoCreate<M: Model>: Send {
    #[doc(hidden)]
    fn __into_create(self, location: &'static Location<'static>) -> CreateBuilder<M>;
}

impl<M: Model, F: Fill<M>> IntoCreate<M> for F {
    fn __into_create(self, location: &'static Location<'static>) -> CreateBuilder<M> {
        CreateBuilder::at(location).fill(self)
    }
}

/// A row of a model `M` for [`insert`](macro@super::model) and [`upsert`](macro@super::model), which
/// set the timestamps and run no hooks: a row from [`row!`](super::row), or a struct that derives
/// [`Fill`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a row of `{M}`",
    label = "expected `row!({M} {{ .. }})` or a `Fill` struct",
    note = "`insert` and `upsert` run no hooks and create no related models, so write each row with \
            `row!({M} {{ .. }})`, or pass a struct that derives `Fill` with `#[fills({M})]`"
)]
pub trait IntoRow<M: Model>: Send {
    #[doc(hidden)]
    fn __into_row(self, location: &'static Location<'static>) -> CreateBuilder<M>;
}

impl<M: Model, F: Fill<M>> IntoRow<M> for F {
    fn __into_row(self, location: &'static Location<'static>) -> CreateBuilder<M> {
        CreateBuilder::at(location).fill(self)
    }
}

/// The columns of a model to copy into a new row, which the model's `replicate` returns: every
/// column but the key and the timestamps, which the create sets as it does for any row. It fills
/// a create, as in `create!(Post { title: "Copy", ..post.replicate() })`, where the fields
/// replace its values. The new model holds none of the relations that the original loaded.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct Post { pub id: i64, pub title: String, #[default] pub views: i64 }
/// # async fn example(post: Post) -> laravel::Result<()> {
/// use laravel::model::create;
///
/// let copy = create!(Post { title: "Copy", ..post.replicate().except([Post::views]) }).await?;
/// # Ok(()) }
/// ```
#[must_use = "a replica fills a create, such as `create!(Post { ..post.replicate() })`"]
pub struct Replica<'a, M: Model> {
    model: &'a M,
    except: Vec<&'static str>,
}

impl<'a, M: Model> Replica<'a, M> {
    #[doc(hidden)]
    pub const fn __new(model: &'a M) -> Self {
        Self {
            model,
            except: Vec::new(),
        }
    }

    /// Leave out `columns`, so the new row takes their database defaults, or NULL. Pass columns of
    /// one type as an array, or columns of several types as a tuple.
    pub fn except(mut self, columns: impl Columns<M>) -> Self {
        self.except.extend(columns.names());
        self
    }
}

impl<M: Model> Fill<M> for Replica<'_, M> {
    fn __fill(self, values: &mut Assignments<M>) {
        self.model.__replicate(values, &self.except);
    }
}

impl<M: Model> std::fmt::Debug for Replica<'_, M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Replica")
            .field("model", &M::META.name)
            .field("except", &self.except)
            .finish()
    }
}

/// What a `#[belongs_to]` setter of a create builder takes: the related model, by value or by
/// reference, a create builder of one, which is created first, or a factory of one.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a `{N}`",
    label = "expected a `{N}`, a reference to one, a create builder of one, or a factory of one",
    note = "pass the related model, such as `&user`, a builder such as `{N}::create()`, or `{N}::factory()`"
)]
pub trait IntoParent<N: Model>: Send {
    #[doc(hidden)]
    fn __parent(self) -> Parent<N>;
}

/// The parent of a `#[belongs_to]` relation: a model, or the future that creates it.
#[doc(hidden)]
pub enum Parent<N: Model> {
    Model(N),
    Later(BoxFuture<'static, Result<N>>),
}

impl<N: Model> Parent<N> {
    /// The parent that `create` makes, when the row that belongs to it is created.
    pub fn __create(create: CreateBuilder<N>) -> Self {
        Self::Later(create.run())
    }
}

impl<N: Model> std::fmt::Debug for Parent<N> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Model(_) => formatter.write_str("Parent::Model"),
            Self::Later(_) => formatter.write_str("Parent::Later"),
        }
    }
}

impl<N: Model> IntoParent<N> for Parent<N> {
    fn __parent(self) -> Parent<N> {
        self
    }
}

impl<N: Model> IntoParent<N> for N {
    fn __parent(self) -> Parent<N> {
        Parent::Model(self)
    }
}

impl<N: Model> IntoParent<N> for &N {
    fn __parent(self) -> Parent<N> {
        Parent::Model(self.clone())
    }
}

/// How to fix a write that can't create related models.
pub(super) const PASS_PARENTS: &str = "create a parent first and pass it by reference, such as `user: &user`, or pass its \
                            foreign key, and create children on their own";

/// Several creates of a model `M` in one transaction, which returns the models in order. Inside a
/// transaction, they run in a savepoint. Build one with `create!([..])` or a query's
/// [`create_many`](crate::db::Builder::create_many).
///
/// ```no_run
/// # use laravel::model::{HasMany, model};
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String }
/// # async fn example(user: User) -> laravel::Result<()> {
/// use laravel::model::create;
///
/// let posts: Vec<Post> = create!([user.posts() { title: "One" }, user.posts() { title: "Two" }]).await?;
/// # Ok(()) }
/// ```
#[must_use = "a create does nothing until it's awaited"]
pub struct CreateMany<M: Model> {
    creates: Vec<CreateBuilder<M>>,
    quietly: bool,
}

impl<M: Model> CreateMany<M> {
    pub(super) const fn new(creates: Vec<CreateBuilder<M>>) -> Self {
        Self {
            creates,
            quietly: false,
        }
    }

    /// Create without dispatching model events. Hooks still run.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }

    /// Each create, through a relation.
    pub(super) fn through(mut self, through: impl FnMut(CreateBuilder<M>) -> CreateBuilder<M>) -> Self {
        self.creates = self.creates.into_iter().map(through).collect();
        self
    }
}

impl<M: Model> IntoFuture for CreateMany<M> {
    type Output = Result<Vec<M>>;
    type IntoFuture = BoxFuture<'static, Result<Vec<M>>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self { creates, quietly } = self;
        let created = async move {
            let connection = match creates.first() {
                Some(create) => create.connection()?,
                None => on::<M>().connection()?,
            };
            connection
                .transaction(async move |_| {
                    let mut created = Vec::with_capacity(creates.len());
                    for create in creates {
                        created.push(create.run().await?);
                    }
                    Ok(created)
                })
                .await
        };
        if quietly {
            Box::pin(super::without_events(created))
        } else {
            Box::pin(created)
        }
    }
}

impl<M: Model> std::fmt::Debug for CreateMany<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CreateMany")
            .field("creates", &self.creates)
            .field("quietly", &self.quietly)
            .finish()
    }
}

#[doc(hidden)]
#[track_caller]
pub fn __create_many<M: Model, V: IntoCreate<M>>(creates: impl IntoIterator<Item = V>) -> CreateMany<M> {
    let location = Location::caller();
    CreateMany::new(
        creates
            .into_iter()
            .map(|create| create.__into_create(location))
            .collect(),
    )
}

/// Methods that create through a model query, such as the query of a relation.
impl<M: Model> Builder<M> {
    /// Start a create of a row, as the model's `create` does. Through a relation's query, such as
    /// `post.comments()`, the create also sets the foreign key, which replaces a value that the
    /// create sets for the same column.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64 }
    /// # #[model] pub struct Post { pub id: i64, #[has_many] pub comments: HasMany<Comment> }
    /// # #[model] pub struct Comment { pub id: i64, pub post_id: i64, pub user_id: i64, pub body: String }
    /// # async fn example(post: Post, user: User) -> laravel::Result<()> {
    /// let comment = post.comments().create().body("First").user_id(user.id).await?;
    /// assert_eq!(comment.post_id, post.id);
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn create(&self) -> M::Create {
        self.clone().__through(CreateBuilder::new()).into()
    }

    /// Create a row from each of `creates`, as [`Self::create`] does, in one transaction.
    ///
    /// # Errors
    /// Fails as a create does. An error rolls back every row.
    #[track_caller]
    pub fn create_many<V: IntoCreate<M>>(&self, creates: impl IntoIterator<Item = V>) -> CreateMany<M> {
        __create_many(creates).through(|create| self.clone().__through(create))
    }
}

/// Insert the draft with the timestamps and a key, and read the row back, so the model holds the
/// database's defaults, and dispatch `Created`. A driver that returns inserted rows reads it back
/// from the insert. MySQL reads it from the writer by its key. A missing required column whose
/// [`Sometimes`](crate::validation::Sometimes) field the request left out, one of `left_out`, says so.
async fn insert<M: Model>(
    draft: Draft<M>,
    left_out: Vec<&'static str>,
    on: On,
    location: &'static Location<'static>,
) -> Result<M> {
    let mut query = __query::<M>().called_at(location);
    query.on = on;
    let (row, reader) = insert_row(
        query.model_rows(),
        draft.into_columns(),
        left_out,
        Shape::of::<M>(),
        location,
    )
    .await?;
    let model: M = reader.read(&row)?;
    fire(Created { model: model.clone() }).await?;

    Ok(model)
}

/// What an insert needs to know about a model, as values, so the code that inserts compiles once
/// instead of once per model.
struct Shape {
    /// The model's name, for error messages.
    model: &'static str,
    /// The key column's name.
    key: &'static str,
    /// The key column, qualified by its table.
    key_column: fn() -> Expr,
    timestamps: Timestamps,
    /// A key that the application generates, such as a new UUID, when the model has one.
    generated_key: fn() -> Option<Expr>,
    /// The required columns that a row's values leave out.
    missing: fn(&Values) -> Vec<Required>,
}

/// A column that a create must set.
struct Required {
    name: &'static str,
    /// Whether the column itself is required, rather than being a key that the create must give.
    required: bool,
    /// The `#[belongs_to]` relations that set the column.
    relations: &'static [&'static str],
}

impl Shape {
    fn of<M: Model>() -> Self {
        Self {
            model: M::META.name,
            key: M::META.key.name(),
            key_column: || M::META.key.expr(),
            timestamps: Timestamps::of::<M>(),
            generated_key: || match M::Key::source() {
                KeySource::Generated(generated) => Some(generated.into_expr()),
                KeySource::Database | KeySource::Input => None,
            },
            missing: missing_columns::<M>,
        }
    }
}

/// Insert the row of `columns` through `rows`, the query of a model's rows, and read the new row
/// back by its key. It names no model, so it compiles once for every model.
async fn insert_row(
    rows: Builder,
    columns: ColumnValues,
    left_out: Vec<&'static str>,
    shape: Shape,
    location: &'static Location<'static>,
) -> Result<(AnyRow, RowReader)> {
    let values = row(&columns, &left_out, &shape, location)?;
    let (name, model) = (shape.key, shape.model);
    if rows.on.connection()?.driver().returns_inserted_rows() {
        return rows.insert_returning(&values).await;
    }

    let inserted = match values.get(name).cloned() {
        Some(inserted) => {
            rows.insert(values).await?;
            inserted
        }
        None => rows.insert_get_id(values, name).await?.into_expr(),
    };
    rows.use_write_connection()
        .filter((shape.key_column)().eq(inserted))
        .first_row()
        .await?
        .ok_or_else(|| crate::error::fail(format!("can't read the new `{model}` back by its key")).at(location))
}

/// The row that inserts `draft`, with the timestamps and a generated key.
fn row(
    columns: &ColumnValues,
    left_out: &[&'static str],
    shape: &Shape,
    location: &'static Location<'static>,
) -> Result<Values> {
    let mut values = columns.values();
    shape.timestamps.inserting(std::slice::from_mut(&mut values));
    let missing = (shape.missing)(&values);
    if !missing.is_empty() {
        return Err(crate::error::fail(missing_message(shape.model, &missing, left_out)).at(location));
    }
    if values.get(shape.key).is_none()
        && let Some(generated) = (shape.generated_key)()
    {
        values = values.set(shape.key, generated);
    }

    Ok(values)
}

/// The required columns that `values` leaves out, and the key when the values must give it.
fn missing_columns<M: Model>(values: &Values) -> Vec<Required> {
    let key = M::META.key.name();
    let key_required = matches!(M::Key::source(), KeySource::Input);
    let mut missing = Vec::new();
    for field in M::META.columns {
        let needed = field.required || (key_required && field.name == key);
        if needed && values.get(field.name).is_none() {
            missing.push(Required {
                name: field.name,
                required: field.required,
                relations: field.relations,
            });
        }
    }

    missing
}

/// The error for a create without the `missing` columns. It names each as `column`, or as
/// `relation` (or `column`) for a column that a `#[belongs_to]` relation sets, and names the
/// required ones whose [`Sometimes`](crate::validation::Sometimes) field the request left out,
/// one of `left_out`.
fn missing_message(model: &str, missing: &[Required], left_out: &[&str]) -> String {
    let columns: Vec<String> = missing
        .iter()
        .map(|field| match field.relations {
            [] => format!("`{}`", field.name),
            relations => format!("`{}` (or `{}`)", relations.join("` or `"), field.name),
        })
        .collect();
    let message = format!("can't create a `{model}` without {}", listed(&columns));
    let left_out: Vec<String> = left_out
        .iter()
        .filter(|column| missing.iter().any(|field| field.required && field.name == **column))
        .map(|column| format!("`{column}`"))
        .collect();
    if left_out.is_empty() {
        return message;
    }

    format!(
        "{message}; the request left out the `Sometimes` field for {}, so declare a field that a create needs \
         without `Sometimes`",
        listed(&left_out)
    )
}

/// `items` as `a`, `a and b`, or `a, b, and c`.
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// Fail to compile when `listed` leaves out a column of `required`, which pairs each required
/// column with the names of the fields that set it. `create!` and `row!` call it in a constant,
/// and the error says the model can't be `written` without the columns. `None` checks nothing.
#[doc(hidden)]
pub const fn __require_columns(written: &str, model: &str, required: Option<&[(&str, &[&str])]>, listed: &[&str]) {
    const CAPACITY: usize = 1024;
    let Some(required) = required else {
        return;
    };
    let mut message = [0; CAPACITY];
    let mut length = write(&mut message, 0, "can't ");
    length = write(&mut message, length, written);
    length = write(&mut message, length, " a `");
    length = write(&mut message, length, model);
    length = write(&mut message, length, "` without ");

    let mut missing = 0;
    let mut index = 0;
    while index < required.len() {
        if !any_listed(required[index].1, listed) {
            missing += 1;
        }
        index += 1;
    }
    if missing == 0 {
        return;
    }

    let mut written = 0;
    index = 0;
    while index < required.len() {
        let (column, fields) = required[index];
        if !any_listed(fields, listed) {
            if written > 0 {
                let separator = match (written + 1 == missing, missing > 2) {
                    (true, true) => ", and ",
                    (true, false) => " and ",
                    (false, _) => ", ",
                };
                length = write(&mut message, length, separator);
            }
            // The fields after the column's own are the relations that set it...
            let mut relation = 1;
            while relation < fields.len() {
                length = write(&mut message, length, if relation == 1 { "`" } else { " or `" });
                length = write(&mut message, length, fields[relation]);
                length = write(&mut message, length, "`");
                relation += 1;
            }
            length = write(&mut message, length, if fields.len() > 1 { " (or `" } else { "`" });
            length = write(&mut message, length, column);
            length = write(&mut message, length, if fields.len() > 1 { "`)" } else { "`" });
            written += 1;
        }
        index += 1;
    }

    match std::str::from_utf8(message.split_at(length).0) {
        Ok(message) => panic!("{}", message),
        Err(_) => panic!("can't create the model without its required columns"),
    }
}

const fn any_listed(names: &[&str], listed: &[&str]) -> bool {
    let mut name = 0;
    while name < names.len() {
        let mut field = 0;
        while field < listed.len() {
            if same(names[name].as_bytes(), listed[field].as_bytes()) {
                return true;
            }
            field += 1;
        }
        name += 1;
    }
    false
}

const fn same(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// Copy `text` into `buffer` at `length`, as much as fits, and return the new length.
const fn write(buffer: &mut [u8], mut length: usize, text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() && length < buffer.len() {
        buffer[length] = bytes[index];
        length += 1;
        index += 1;
    }
    length
}

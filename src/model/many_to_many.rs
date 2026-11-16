//! Writing a many-to-many relation's join rows: `attach`, `detach`, `sync`, `toggle`, and
//! `update_join_row`.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::Location;

use futures_util::future::BoxFuture;

use super::join_row::{JoinItem, JoinRow, JoinValues, Joined, JoinedQuery};

use super::relation::{AnyRelation, JoinMorph, JoinTable};
use super::{__create_many, CreateBuilder, CreateMany, IntoCreate, Model, Timestamps};
use crate::Result;
use crate::db::{Builder, Condition, Source, Values, col};
use crate::str::Str;

/// The related models of one parent through a `#[belongs_to_many]` relation, such as
/// `post.tags()`: a query of them, and the writes to the join table that links them.
///
/// It derefs to the query, so `post.tags().get()` and `post.tags().count()` work. Call
/// [`query`](Self::query) to add clauses.
///
/// ```no_run
/// use laravel::model::{BelongsToMany, model};
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     #[belongs_to_many]
///     pub tags: BelongsToMany<Tag>,
/// }
///
/// #[model]
/// pub struct Tag {
///     pub id: i64,
///     pub name: String,
/// }
///
/// # async fn example(post: Post) -> laravel::Result<()> {
/// post.tags().attach([1, 2]).await?;
/// let changes = post.tags().sync([2, 3]).await?;
/// assert_eq!((changes.attached, changes.detached), (vec![3], vec![1]));
/// let tags: Vec<Tag> = post.tags().query().order_by(Tag::name).get().await?;
/// # Ok(()) }
/// ```
///
/// The third type parameter is the relation's [`JoinRow`], or `()`. With a join row,
/// [`joined`](Self::joined) queries the related models with their rows.
pub struct ManyToMany<P: Model, N: Model, J = ()> {
    table: &'static JoinTable,
    parent: P::Key,
    query: Builder<N>,
    /// The condition of the relation's `filter` option.
    filter: Option<Condition>,
    /// The join-row columns that the `filter` compares with values, which each inserted join row
    /// takes.
    join_values: Values,
    join: PhantomData<fn() -> J>,
}

/// The related keys that [`ManyToMany::sync`] and [`ManyToMany::toggle`] linked and unlinked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncChanges<K> {
    /// The keys that gained a join row, in the order given.
    pub attached: Vec<K>,
    /// The keys that lost their join row.
    pub detached: Vec<K>,
    /// The keys whose join row `sync` gave new values, from pairs of related models and values.
    pub updated: Vec<K>,
}

impl<P: Model, N: Model, J: JoinItem<N>> ManyToMany<P, N, J> {
    #[doc(hidden)]
    pub fn __new(relation: &'static dyn AnyRelation<P, N>, parent: &P) -> Self {
        let table = relation
            .join_table()
            .expect("`#[model]` gives a `#[belongs_to_many]` relation a join table");

        let filter = relation.condition();
        let join_values = filter
            .as_ref()
            .map_or_else(Values::new, |filter| join_values(filter, table));

        Self {
            table,
            parent: P::META.key.get(parent).clone(),
            query: relation.query(parent),
            filter,
            join_values,
            join: PhantomData,
        }
    }

    /// The query of the related models, to add clauses to.
    pub fn query(self) -> Builder<N> {
        self.query
    }

    /// Start a create of a related row, as [`Builder::create`] does, which attaches the row after
    /// inserting it. The insert and the attach run in one transaction.
    ///
    /// ```no_run
    /// # use laravel::model::{BelongsToMany, model};
    /// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
    /// # #[model] pub struct Tag { pub id: i64, pub name: String }
    /// # async fn example(post: Post) -> laravel::Result<()> {
    /// let tag = post.tags().create().name("Rust").await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn create(&self) -> N::Create {
        self.attaching(CreateBuilder::new()).into()
    }

    /// Create a related row from each of `creates`, and attach each, as [`Self::create`] does, in
    /// one transaction.
    ///
    /// # Errors
    /// Fails as a create and [`Self::attach`] do. An error rolls back every row.
    #[track_caller]
    pub fn create_many<V: IntoCreate<N>>(&self, creates: impl IntoIterator<Item = V>) -> CreateMany<N> {
        __create_many(creates).through(|create| self.attaching(create))
    }

    /// `create` with a join row for the new model, after the insert.
    pub(super) fn attaching(&self, create: CreateBuilder<N>) -> CreateBuilder<N> {
        self.attaching_with(create, None)
    }

    /// `create` with a join row for the new model that has `values` too, after the insert.
    pub(super) fn attaching_with(&self, create: CreateBuilder<N>, values: Option<Values>) -> CreateBuilder<N> {
        let relation = self.clone();
        let location = create.location();
        let create = create.through_query(self.query.clone());
        create.after(move |model| {
            let key = N::META.key.get(model).clone();
            Box::pin(relation.insert_rows(vec![(key, values)], location))
        })
    }

    /// Insert a join row for each of `related`. It doesn't check for existing rows. A pair of
    /// related models and [`Values`] sets the values on their join rows too:
    ///
    /// ```no_run
    /// # use laravel::model::{BelongsToMany, model};
    /// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
    /// # #[model] pub struct Tag { pub id: i64 }
    /// # async fn example(post: Post, rust: Tag, laravel: Tag) -> laravel::Result<()> {
    /// use laravel::db;
    ///
    /// post.tags().attach((&rust, db::values! { pinned: true })).await?;
    /// post.tags().attach([(&rust, db::values! { pinned: true }), (&laravel, db::values! { pinned: false })]).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on query errors, such as when a unique index on the join table already has a row.
    #[track_caller]
    pub fn attach<K: IntoKeys<N, J::Values>>(
        &self,
        related: K,
    ) -> impl Future<Output = Result<()>> + Send + use<P, N, J, K> {
        self.insert_rows(join_rows(related).0, Location::caller())
    }

    /// Insert a join row for each key, with its values and timestamps. Rows with the same columns
    /// go in one statement.
    pub(super) fn insert_rows(
        &self,
        rows: Vec<(N::Key, Option<Values>)>,
        location: &'static Location<'static>,
    ) -> impl Future<Output = Result<()>> + Send + use<P, N, J> {
        let mut rows: Vec<Values> = rows
            .into_iter()
            .map(|(key, values)| self.row(key, values.as_ref()))
            .collect();
        self.timestamps().inserting(&mut rows);
        let missing = self.missing(&rows, location);
        let table = self.table(location);
        async move {
            if let Some(error) = missing {
                return Err(error);
            }
            for rows in runs(rows) {
                table.insert(rows).await?;
            }
            Ok(())
        }
    }

    /// The error for the first of `rows` that lacks a column the join row requires.
    fn missing(&self, rows: &[Values], location: &'static Location<'static>) -> Option<crate::Error> {
        let missing: Vec<&str> = rows.iter().find_map(|row| {
            let missing: Vec<&str> = self
                .table
                .columns
                .iter()
                .filter(|column| column.required && row.get(column.name).is_none())
                .map(|column| column.name)
                .collect();
            (!missing.is_empty()).then_some(missing)
        })?;
        let join_row = std::any::type_name::<J>().rsplit("::").next().unwrap_or_default();
        let named: Vec<String> = missing.iter().map(|column| format!("`{column}`")).collect();
        let values: Vec<String> = missing.iter().map(|column| format!("{column}: ..")).collect();
        let message = format!(
            "can't insert a `{}` row without {}; pass it with `joined!`, as in `attach((&{}, joined!({join_row} {{ {} }})))`",
            self.table.table,
            named.join(", "),
            N::META.name.snake(),
            values.join(", "),
        );
        Some(crate::error::fail(message).at(location))
    }

    /// The join row's timestamp columns, which inserts and updates set when the values don't.
    const fn timestamps(&self) -> Timestamps {
        Timestamps {
            created_at: self.table.created_at,
            updated_at: self.table.updated_at,
        }
    }

    /// Delete the join rows of `related`, and return how many were deleted.
    ///
    /// # Errors
    /// Fails on query errors.
    #[track_caller]
    pub fn detach<K: IntoKeys<N, J::Values>>(
        &self,
        related: K,
    ) -> impl Future<Output = Result<u64>> + Send + use<P, N, J, K> {
        let location = Location::caller();
        let keys = self.in_relation(join_rows(related).keys(), location);
        let relation = self.clone();
        async move {
            let keys = keys.await?;
            if keys.is_empty() {
                return Ok(0);
            }
            relation.rows_of(&keys, location).delete().await
        }
    }

    /// Link exactly `related`: attach the ones that aren't linked, and detach the linked ones that
    /// aren't in `related`. Returns the keys it attached and detached. Two syncs of one parent at
    /// the same time can both attach a key.
    ///
    /// A pair of related models and [`Values`] sets the values on their join rows: on the rows it
    /// attaches, and on the rows that were already linked, which it lists in `updated`.
    ///
    /// # Errors
    /// Fails on query errors. Writes made before the error stay.
    #[track_caller]
    pub fn sync<K: IntoKeys<N, J::Values>>(
        &self,
        related: K,
    ) -> impl Future<Output = Result<SyncChanges<N::Key>>> + Send + use<P, N, J, K> {
        let wanted = join_rows(related).distinct();
        self.change(wanted, move |wanted, linked| {
            let keep: HashSet<&N::Key> = wanted.iter().map(|(key, _)| key).collect();
            let detached = linked.iter().filter(|key| !keep.contains(key)).cloned().collect();
            let linked: HashSet<N::Key> = linked.into_iter().collect();
            let (kept, attached): (Vec<_>, Vec<_>) = wanted.iter().partition(|(key, _)| linked.contains(key));
            SyncChanges {
                attached: attached.into_iter().map(|(key, _)| key.clone()).collect(),
                detached,
                updated: kept
                    .into_iter()
                    .filter(|(_, values)| values.is_some())
                    .map(|(key, _)| key.clone())
                    .collect(),
            }
        })
    }

    /// Detach the linked models of `related`, attach the others, and return the keys of each. A
    /// pair of related models and [`Values`] sets the values on the join rows it attaches.
    ///
    /// # Errors
    /// Fails on query errors. Writes made before the error stay.
    #[track_caller]
    pub fn toggle<K: IntoKeys<N, J::Values>>(
        &self,
        related: K,
    ) -> impl Future<Output = Result<SyncChanges<N::Key>>> + Send + use<P, N, J, K> {
        let wanted = join_rows(related).distinct();
        self.change(wanted, move |wanted, linked| {
            let linked: HashSet<N::Key> = linked.into_iter().collect();
            let (detached, attached) = wanted
                .iter()
                .map(|(key, _)| key.clone())
                .partition(|key| linked.contains(key));
            SyncChanges {
                attached,
                detached,
                updated: Vec::new(),
            }
        })
    }

    /// Set `values` on the join row of `related`, and return how many rows changed. A list sets
    /// them on the join row of each. Values that set no column, such as a fill struct whose
    /// `Sometimes` fields the request all left out, run no query, leave `updated_at` alone, and
    /// return 0.
    ///
    /// ```no_run
    /// # use laravel::model::{BelongsToMany, model};
    /// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
    /// # #[model] pub struct Tag { pub id: i64 }
    /// # async fn example(post: Post, tag: Tag) -> laravel::Result<()> {
    /// post.tags().update_join_row(&tag, laravel::db::values! { pinned: true }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on query errors.
    #[track_caller]
    pub fn update_join_row<K: IntoKeys<N, J::Values>, V: Into<J::Values>>(
        &self,
        related: K,
        values: V,
    ) -> impl Future<Output = Result<u64>> + Send + use<P, N, J, K, V> {
        let location = Location::caller();
        let values = J::__values(values.into());
        let keys = (values.len() > 0).then(|| self.in_relation(join_rows(related).keys(), location));
        let relation = self.clone();
        async move {
            let Some(keys) = keys else { return Ok(0) };
            let keys = keys.await?;
            if keys.is_empty() {
                return Ok(0);
            }
            relation.rows_of(&keys, location).update(values).await
        }
    }

    /// The keys of the related models that the relation links, in order. With a `filter`, these
    /// are the ones that meet it.
    fn linked(&self, location: &'static Location<'static>) -> BoxFuture<'static, Result<Vec<N::Key>>> {
        match self.filter {
            Some(_) => self
                .query
                .clone()
                .called_at(location)
                .order_by(N::META.key)
                .pluck(N::META.key),
            None => self
                .table(location)
                .order_by(self.table.related_column)
                .pluck::<N::Key>(self.table.related_column),
        }
    }

    /// `keys`, without the ones that the relation's `filter` leaves out, so a write to a filtered
    /// relation never touches another join row of the parent.
    fn in_relation(
        &self,
        keys: Vec<N::Key>,
        location: &'static Location<'static>,
    ) -> impl Future<Output = Result<Vec<N::Key>>> + Send + use<P, N, J> {
        let linked = (self.filter.is_some() && !keys.is_empty()).then(|| self.linked(location));
        async move {
            let Some(linked) = linked else { return Ok(keys) };
            let linked: HashSet<N::Key> = linked.await?.into_iter().collect();
            Ok(keys.into_iter().filter(|key| linked.contains(key)).collect())
        }
    }

    /// Read the linked keys in order, let `decide` choose the changes to make for `wanted`, then
    /// write them: delete the detached rows, insert the attached ones with their values, and set
    /// the values of the updated ones.
    #[track_caller]
    fn change<D>(
        &self,
        wanted: Vec<(N::Key, Option<Values>)>,
        decide: D,
    ) -> impl Future<Output = Result<SyncChanges<N::Key>>> + Send + use<P, N, J, D>
    where
        D: FnOnce(&[(N::Key, Option<Values>)], Vec<N::Key>) -> SyncChanges<N::Key> + Send + 'static,
    {
        let location = Location::caller();
        let linked = self.linked(location);
        let relation = self.clone();
        async move {
            let changes = decide(&wanted, linked.await?);
            if !changes.detached.is_empty() {
                relation.rows_of(&changes.detached, location).delete().await?;
            }
            let mut values: HashMap<N::Key, Option<Values>> = wanted.into_iter().collect();
            let attached = changes
                .attached
                .iter()
                .map(|key| (key.clone(), values.remove(key).flatten()))
                .collect();
            relation.insert_rows(attached, location).await?;
            for key in &changes.updated {
                if let Some(Some(values)) = values.remove(key) {
                    relation
                        .rows_of(std::slice::from_ref(key), location)
                        .update(values)
                        .await?;
                }
            }

            Ok(changes)
        }
    }

    /// The parent's join rows, whose updates set the join row's `updated_at`.
    fn table(&self, location: &'static Location<'static>) -> Builder {
        let JoinTable {
            table,
            parent_column,
            morph,
            ..
        } = self.table;
        let mut query = Builder::new(self.query.on.clone(), Source::from(*table))
            .called_at(location)
            .filter(col(format!("{table}.{parent_column}")).eq(self.parent.clone()));
        if let Some(JoinMorph { column, name }) = morph {
            query = query.filter(col(format!("{table}.{column}")).eq(*name));
        }
        query.timestamps = self.timestamps();
        query
    }

    /// The parent's join rows of `keys`.
    fn rows_of(&self, keys: &[N::Key], location: &'static Location<'static>) -> Builder {
        let column = col(format!("{}.{}", self.table.table, self.table.related_column));
        self.table(location).filter(column.is_in(keys.iter().cloned()))
    }

    /// A new join row for `key`, with `values`.
    fn row(&self, key: N::Key, values: Option<&Values>) -> Values {
        let mut row = Values::new()
            .set(self.table.parent_column, self.parent.clone())
            .set(self.table.related_column, key);
        if let Some(JoinMorph { column, name }) = &self.table.morph {
            row = row.set(*column, *name);
        }
        if let Some(values) = values {
            row.merge(values);
        }
        row.merge(&self.join_values);
        row
    }
}

impl<P: Model, N: Model, J: JoinRow> ManyToMany<P, N, J> {
    /// The related models with their join rows, as a query that returns
    /// [`Joined`](super::Joined) items. Add clauses with [`JoinedQuery::query`]:
    ///
    /// ```no_run
    /// # use laravel::model::{BelongsToMany, Joined, join_row, model};
    /// # use laravel::time::Timestamp;
    /// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp> }
    /// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
    /// # #[model] pub struct Role { pub id: i64, pub name: String }
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// let roles: Vec<Joined<Role, Membership>> =
    ///     user.roles().joined().query(|roles| roles.order_by(Role::name)).get().await?;
    /// # Ok(()) }
    /// ```
    pub fn joined(self) -> JoinedQuery<N, J> {
        JoinedQuery::new(self.query)
    }
}

impl<P: Model, N: Model, J> Clone for ManyToMany<P, N, J> {
    fn clone(&self) -> Self {
        Self {
            table: self.table,
            parent: self.parent.clone(),
            query: self.query.clone(),
            filter: self.filter.clone(),
            join_values: self.join_values.clone(),
            join: PhantomData,
        }
    }
}

impl<P: Model, N: Model, J> std::fmt::Debug for ManyToMany<P, N, J> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManyToMany")
            .field("table", &self.table)
            .field("parent", &self.parent)
            .field("query", &self.query)
            .finish()
    }
}

impl<P: Model, N: Model, J> Deref for ManyToMany<P, N, J> {
    type Target = Builder<N>;

    fn deref(&self) -> &Builder<N> {
        &self.query
    }
}

/// Related models of `N` or their keys, which the writes of [`ManyToMany`] take: a model, a
/// reference to one, a key, a reference to one, or an array, `Vec`, or slice of them.
/// `#[model]` implements it for the model, its key, and references to them.
///
/// A pair of any of these and values gives their join rows the values, in `attach`, `sync`, and
/// `toggle`. The values are `V`: [`Values`] from `db::values!` for a relation without a join row,
/// or the [`JoinValues`](super::JoinValues) of the relation's join row from
/// [`joined!`](super::joined). A list of pairs gives each join row its own values:
///
/// ```no_run
/// # use laravel::model::{BelongsToMany, model};
/// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
/// # #[model] pub struct Tag { pub id: i64 }
/// # async fn example(post: Post, laravel: Tag, rust: Tag, tags: Vec<Tag>) -> laravel::Result<()> {
/// use laravel::db;
///
/// post.tags().attach([&laravel, &rust]).await?;
/// post.tags().attach([1, 2]).await?;
/// post.tags().detach(laravel.id).await?;
/// post.tags().sync(&tags).await?;
/// post.tags().sync((&tags, db::values! { pinned: false })).await?;
/// post.tags().attach([(&rust, db::values! { pinned: true }), (&laravel, db::values! { pinned: false })]).await?;
/// # Ok(()) }
/// ```
///
/// A model of another type doesn't compile:
///
/// ```compile_fail
/// # use laravel::model::{BelongsToMany, model};
/// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
/// # #[model] pub struct Tag { pub id: i64 }
/// # async fn example(post: Post, other: Post) -> laravel::Result<()> {
/// post.tags().attach(&other).await?;
/// # Ok(()) }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a `{N}`, a key of `{N}`, or a list of them, alone or paired with `{V}`",
    label = "expected a `{N}`, its key, or an array, `Vec`, or slice of them, alone or paired with `{V}`",
    note = "pass a `{N}` or its key, by value or by reference, alone or in an array, `Vec`, or slice; collect an iterator into a `Vec` first",
    note = "a relation with a join row, such as `BelongsToMany<Role, Membership>`, takes `joined!(Membership {{ .. }})`; other relations take `db::values! {{ .. }}`"
)]
pub trait IntoKeys<N: Model, V = Values> {
    #[doc(hidden)]
    fn __push_keys(self, rows: &mut JoinRows<N>);
}

/// The keys of related models, each with the values for its join row, which [`IntoKeys`] collects.
/// The `column = value` pairs of `table`'s columns that `filter` ANDs together at its top level.
fn join_values(filter: &Condition, table: &JoinTable) -> Values {
    filter
        .equalities()
        .into_iter()
        .filter(|equality| equality.qualifiers.join(".") == table.table)
        .fold(Values::new(), |values, equality| {
            values.set(equality.column, equality.value)
        })
}

#[doc(hidden)]
pub struct JoinRows<N: Model>(Vec<(N::Key, Option<Values>)>);

impl<N: Model> std::fmt::Debug for JoinRows<N> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("JoinRows").field(&self.0.len()).finish()
    }
}

impl<N: Model> JoinRows<N> {
    /// Add `key`, with no values of its own.
    pub fn push(&mut self, key: N::Key) {
        self.0.push((key, None));
    }

    /// Add the keys of `related`, with `values` on each.
    fn push_with_values<V>(&mut self, related: impl IntoKeys<N, V>, values: &Values) {
        let start = self.0.len();
        related.__push_keys(self);
        for (_, row) in &mut self.0[start..] {
            row.get_or_insert_with(Values::new).merge(values);
        }
    }

    fn keys(self) -> Vec<N::Key> {
        self.0.into_iter().map(|(key, _)| key).collect()
    }

    /// The rows without repeated keys, each at its first place with its last values.
    fn distinct(self) -> Vec<(N::Key, Option<Values>)> {
        let mut rows: Vec<(N::Key, Option<Values>)> = Vec::new();
        let mut places = HashMap::new();
        for (key, values) in self.0 {
            match places.get(&key) {
                Some(&place) => rows[place] = (key, values),
                None => {
                    places.insert(key.clone(), rows.len());
                    rows.push((key, values));
                }
            }
        }
        rows
    }
}

impl<N: Model, V, T: IntoKeys<N, V>, const LEN: usize> IntoKeys<N, V> for [T; LEN] {
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        self.into_iter().for_each(|item| item.__push_keys(rows));
    }
}

impl<N: Model, V, T: IntoKeys<N, V>> IntoKeys<N, V> for Vec<T> {
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        self.into_iter().for_each(|item| item.__push_keys(rows));
    }
}

impl<'a, N: Model, V, T> IntoKeys<N, V> for &'a [T]
where
    &'a T: IntoKeys<N, V>,
{
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        self.iter().for_each(|item| item.__push_keys(rows));
    }
}

impl<'a, N: Model, V, T, const LEN: usize> IntoKeys<N, V> for &'a [T; LEN]
where
    &'a T: IntoKeys<N, V>,
{
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        self.as_slice().__push_keys(rows);
    }
}

impl<'a, N: Model, V, T> IntoKeys<N, V> for &'a Vec<T>
where
    &'a T: IntoKeys<N, V>,
{
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        self.as_slice().__push_keys(rows);
    }
}

/// Related models with the values of their join rows, through a relation without a join row.
impl<N: Model, T: IntoKeys<N, Values>> IntoKeys<N, Values> for (T, Values) {
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        let (related, values) = self;
        rows.push_with_values(related, &values);
    }
}

/// Related models with the values of their join rows, through a relation with the join row `J`:
/// the values of `joined!`, or the builder that the join row's `values()` starts. When `W` is
/// neither, the error names `IntoKeys` instead of `From`, whose implementations point at the
/// join row's derive.
#[diagnostic::do_not_recommend]
impl<N, J, T, W> IntoKeys<N, JoinValues<J>> for (T, W)
where
    N: Model,
    J: JoinRow,
    T: IntoKeys<N, JoinValues<J>>,
    W: Into<JoinValues<J>>,
{
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        let (related, values) = self;
        rows.push_with_values(related, &values.into().into_values());
    }
}

/// A related model that a query loaded with its join row.
impl<N: Model, J: JoinRow, V> IntoKeys<N, V> for Joined<N, J> {
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        rows.push(N::META.key.get(&self.model).clone());
    }
}

impl<N: Model, J: JoinRow, V> IntoKeys<N, V> for &Joined<N, J> {
    fn __push_keys(self, rows: &mut JoinRows<N>) {
        rows.push(N::META.key.get(&self.model).clone());
    }
}

/// The keys of `related`, with their values, in order.
fn join_rows<N: Model, V>(related: impl IntoKeys<N, V>) -> JoinRows<N> {
    let mut rows = JoinRows(Vec::new());
    related.__push_keys(&mut rows);
    rows
}

/// `rows` in runs of rows with the same columns, which one insert each can write.
pub(super) fn runs(rows: Vec<Values>) -> Vec<Vec<Values>> {
    let mut runs: Vec<Vec<Values>> = Vec::new();
    for row in rows {
        match runs.last_mut() {
            Some(run) if run[0].same_columns(&row) => run.push(row),
            _ => runs.push(vec![row]),
        }
    }
    runs
}

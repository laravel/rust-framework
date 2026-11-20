//! What runs around a model's writes: hooks and events.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;
use std::panic::Location;
use std::sync::Arc;

use super::{Column, Model};
use crate::Result;
use crate::db::{Expr, IntoExpr, Value, Values};
use futures_util::future::BoxFuture;

/// Code that runs before a model's writes.
///
/// Every method has a default that does nothing. `#[model]` implements the defaults unless the
/// model is declared `#[model(hooks)]`, which says that you implement `Hooks` yourself:
///
/// ```no_run
/// use laravel::model::{Changes, Draft, Hooks, model};
/// use laravel::str::Str;
///
/// #[model(hooks)]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
///     pub slug: String,
///     pub locked: bool,
/// }
///
/// impl Hooks for Post {
///     async fn creating(post: &mut Draft<Self>) -> laravel::Result<()> {
///         if let Some(slug) = post.get(Post::title).map(|title| title.slug()) {
///             post.set(Post::slug, slug);
///         }
///         Ok(())
///     }
///
///     async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
///         if changes.has(Post::title) {
///             self.slug = self.title.slug();
///         }
///         Ok(())
///     }
///
///     async fn deleting(&self) -> laravel::Result<()> {
///         laravel::abort_if(self.locked, 409)
///     }
/// }
/// ```
///
/// An `Err` from `creating`, `updating`, or `deleting` stops the write, and the caller gets the
/// error. Hooks run for one model's writes: creates, updates, `delete`, and `destroy`. Query writes
/// such as `User::query().filter(..).delete()`, `insert`, and `upsert` run no hooks.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is declared `#[model(hooks)]` but doesn't implement `Hooks`",
    label = "expected `impl Hooks for {Self}`",
    note = "implement `laravel::model::Hooks` for `{Self}`, or remove `hooks` from `#[model(..)]`"
)]
pub trait Hooks: Sized + Send + Sync + 'static {
    /// Runs before a create inserts a row, with the columns about to be inserted. Change them
    /// with [`Draft::set`].
    ///
    /// The draft leaves out the timestamps, and the key when the database assigns it or
    /// [`ModelKey`](super::ModelKey) generates it.
    ///
    /// # Errors
    /// An error stops the insert, and the caller gets it.
    fn creating(_draft: &mut Draft<Self>) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Runs before an update writes, with the model as changed and the columns that changed.
    /// Changes the hook makes to `self` are written too. When the hook undoes every change,
    /// nothing is written.
    ///
    /// # Errors
    /// An error stops the write, and the caller gets it. The model keeps its changes.
    fn updating(&mut self, _changes: &Changes<Self>) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Runs before `delete` or `destroy` deletes the model's row.
    ///
    /// # Errors
    /// An error stops the delete, and `delete` or `destroy` returns it. `destroy` keeps the rows
    /// it deleted before the error.
    fn deleting(&self) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }
}

/// The columns that a create is about to insert into a row of a model `M`, which
/// [`Hooks::creating`] reads and changes.
///
/// It holds the columns that the create's setters and `fill` set, and the foreign key when the
/// model is created through a relation, such as `user.posts().create()`.
pub struct Draft<M>(Entries<M>);

/// Values for columns, by name, such as the foreign key that `create` through a relation sets.
pub(crate) struct Entries<M> {
    columns: ColumnValues,
    model: PhantomData<fn() -> M>,
}

/// [`Entries`] without their model's type, so the code that reads and merges them compiles once
/// instead of once per model.
#[derive(Clone, Default)]
pub(crate) struct ColumnValues(Vec<Entry>);

#[derive(Clone)]
struct Entry {
    column: &'static str,
    /// The Rust value, which `Draft::get` reads, or `()` when only the expression is known.
    value: Arc<dyn Any + Send + Sync>,
    expr: Expr,
}

impl<M> Draft<M> {
    /// The value the insert gives `column`, or `None` when it doesn't insert the column. A value
    /// from a find-or-create's condition counts when a typed column compared it, as in
    /// `User::email.eq(email)`, and not when `col(..)` or `db::raw!` did.
    #[must_use]
    pub fn get<T: 'static>(&self, column: Column<M, T>) -> Option<&T> {
        let entry = self.0.columns.find(column.name())?;

        entry.value.downcast_ref()
    }

    /// Insert `value` into `column`, replacing a value the draft already has.
    pub fn set<T>(&mut self, column: Column<M, T>, value: T)
    where
        T: IntoExpr + Clone + Send + Sync + 'static,
    {
        self.0.put(column.name(), value);
    }

    pub(crate) fn of(columns: ColumnValues) -> Self {
        Self(Entries::of(columns))
    }

    pub(crate) fn into_columns(self) -> ColumnValues {
        self.0.columns
    }
}

impl<M> Entries<M> {
    pub(crate) fn of(columns: ColumnValues) -> Self {
        Self {
            columns,
            model: PhantomData,
        }
    }

    pub(crate) fn into_columns(self) -> ColumnValues {
        self.columns
    }

    pub(crate) fn put<T: IntoExpr + Clone + Send + Sync + 'static>(&mut self, column: &'static str, value: T) {
        let expr = value.clone().into_expr();
        self.columns.put(column, expr, Some(Arc::new(value)));
    }

    /// Set `column` to `expr`, with `value`, its Rust value, when it's known.
    pub(crate) fn put_expr(&mut self, column: &'static str, expr: Expr, value: Option<Arc<dyn Any + Send + Sync>>) {
        self.columns.put(column, expr, value);
    }
}

impl ColumnValues {
    /// The values to write, by column.
    pub(crate) fn values(&self) -> Values {
        self.0.iter().fold(Values::new(), |values, entry| {
            values.set(entry.column, entry.expr.clone())
        })
    }

    /// Set `column` to `expr`, with `value`, its Rust value, when it's known.
    fn put(&mut self, column: &'static str, expr: Expr, value: Option<Arc<dyn Any + Send + Sync>>) {
        self.insert(Entry {
            column,
            value: value.unwrap_or_else(|| Arc::new(())),
            expr,
        });
    }

    /// Set each column of `columns`, replacing a column these already have.
    pub(crate) fn extend(&mut self, columns: Self) {
        for entry in columns.0 {
            self.insert(entry);
        }
    }

    /// Whether these set `column`.
    pub(crate) fn has(&self, column: &str) -> bool {
        self.find(column).is_some()
    }

    fn find(&self, column: &str) -> Option<&Entry> {
        self.0.iter().find(|entry| entry.column == column)
    }

    fn insert(&mut self, entry: Entry) {
        match self.0.iter_mut().find(|existing| existing.column == entry.column) {
            Some(existing) => *existing = entry,
            None => self.0.push(entry),
        }
    }
}

/// What a create through a query sets: the columns of the relation the query belongs to, such as
/// its foreign key, or nothing, because the query is a through relation's, which only reads.
pub(crate) struct Creates<M> {
    columns: CreatedColumns,
    model: PhantomData<fn() -> M>,
}

/// [`Creates`] without its model's type.
#[derive(Clone)]
pub(crate) enum CreatedColumns {
    Sets(ColumnValues),
    /// The query of `relation`, a `#[has_many_through]` or `#[has_one_through]` relation, whose
    /// rows a create through `create_through`, the intermediate model's relation, sets up.
    ReadOnly {
        relation: &'static str,
        create_through: &'static str,
    },
}

impl<M> Creates<M> {
    /// The columns of `entries`.
    pub(crate) fn sets(entries: Entries<M>) -> Self {
        Self::of(CreatedColumns::Sets(entries.columns))
    }

    /// Nothing, for the query of `relation`, which only reads.
    pub(crate) const fn read_only(relation: &'static str, create_through: &'static str) -> Self {
        Self::of(CreatedColumns::ReadOnly {
            relation,
            create_through,
        })
    }

    const fn of(columns: CreatedColumns) -> Self {
        Self {
            columns,
            model: PhantomData,
        }
    }

    /// Add what `other` sets, replacing a column these already set. A through relation's query
    /// can't create, whatever else it sets.
    pub(crate) fn extend(&mut self, other: Self) {
        self.columns.extend(other.columns);
    }

    /// Whether a create through the query sets `column`.
    pub(crate) fn has(&self, column: &str) -> bool {
        self.columns.has(column)
    }

    pub(crate) fn into_columns(self) -> CreatedColumns {
        self.columns
    }
}

impl CreatedColumns {
    fn extend(&mut self, other: Self) {
        match other {
            Self::Sets(other) => {
                if let Self::Sets(columns) = self {
                    columns.extend(other);
                }
            }
            read_only @ Self::ReadOnly { .. } => *self = read_only,
        }
    }

    /// Whether a create through the query sets `column`.
    pub(crate) fn has(&self, column: &str) -> bool {
        matches!(self, Self::Sets(columns) if columns.has(column))
    }

    /// The columns to set.
    ///
    /// # Errors
    /// Fails for a through relation's query, naming the relation that creates its rows.
    pub(crate) fn columns(self, location: &'static Location<'static>) -> crate::Result<ColumnValues> {
        match self {
            Self::Sets(columns) => Ok(columns),
            Self::ReadOnly {
                relation,
                create_through,
            } => {
                let message = format!("`{relation}` only reads, so it can't create; create through `{create_through}`");
                Err(crate::error::fail(message).at(location))
            }
        }
    }
}

impl<M> Default for Creates<M> {
    fn default() -> Self {
        Self::of(CreatedColumns::Sets(ColumnValues::default()))
    }
}

impl<M> Clone for Creates<M> {
    fn clone(&self) -> Self {
        Self::of(self.columns.clone())
    }
}

impl<M> fmt::Debug for Creates<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.columns {
            CreatedColumns::Sets(columns) => columns.fmt(formatter),
            CreatedColumns::ReadOnly { relation, .. } => formatter.debug_tuple("ReadOnly").field(relation).finish(),
        }
    }
}

impl<M> Default for Draft<M> {
    fn default() -> Self {
        Self(Entries::default())
    }
}

impl<M> Default for Entries<M> {
    fn default() -> Self {
        Self::of(ColumnValues::default())
    }
}

impl<M> Clone for Entries<M> {
    fn clone(&self) -> Self {
        Self::of(self.columns.clone())
    }
}

impl<M> fmt::Debug for Draft<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.columns.fmt(formatter)
    }
}

impl<M> fmt::Debug for Entries<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.columns.fmt(formatter)
    }
}

impl fmt::Debug for ColumnValues {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_list()
            .entries(self.0.iter().map(|entry| entry.column))
            .finish()
    }
}

/// The columns that an update of a model `M` changes, with the model before and after.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64, pub email: String }
/// use laravel::event::{Event, listener};
/// use laravel::model::Updated;
///
/// #[listener]
/// async fn reverify(event: Event<Updated<User>>) -> laravel::Result<()> {
///     if event.changes.has(User::email) {
///         let previous: &str = event.changes.old(User::email);
///         // ...
///     }
///     Ok(())
/// }
/// ```
///
/// In a queued listener, `Changes` holds only the names of the changed columns. `has`, `columns`
/// and `is_empty` work there, and the methods that read a value panic.
#[derive(Clone)]
pub struct Changes<M>(Recorded<M>);

#[derive(Clone)]
enum Recorded<M> {
    /// An update in this process, with the model before and after it.
    Values { before: M, after: M, changes: Vec<Change> },
    /// A queued `Updated` event's changes, which the queue stored as column names.
    Columns(Vec<&'static str>),
}

/// One column of [`Changes`], with its values as the database stores them.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// The column's name.
    pub column: &'static str,
    /// The value before the update.
    pub old: Value<'static>,
    /// The value the update writes.
    pub new: Value<'static>,
}

impl<M: Model> Changes<M> {
    /// The columns whose values in `after` differ from `before`.
    pub(crate) fn between(before: M, after: M) -> Self {
        let changes = M::META
            .columns
            .iter()
            .filter_map(|field| {
                let (old, new) = ((field.value)(&before), (field.value)(&after));
                (old != new).then(|| Change {
                    column: field.name,
                    old: old.into_owned(),
                    new: new.into_owned(),
                })
            })
            .collect();

        Self(Recorded::Values { before, after, changes })
    }

    /// The changed columns a queued `Updated` event stored.
    pub(super) const fn columns_only(columns: Vec<&'static str>) -> Self {
        Self(Recorded::Columns(columns))
    }

    /// The changes from the same model before to `after`.
    pub(crate) fn to(self, after: M) -> Self {
        let Recorded::Values { before, .. } = self.0 else {
            names_only()
        };
        Self::between(before, after)
    }

    /// Whether every column of `model` has its value from before.
    pub(crate) fn undone_by(&self, model: &M) -> bool {
        M::META.columns.iter().all(|field| !self.differs(field, model))
    }

    /// Whether `model`'s value of `column` differs from its value before.
    pub(crate) fn changed_by(&self, model: &M, column: &str) -> bool {
        M::META
            .columns
            .iter()
            .find(|field| field.name == column)
            .is_some_and(|field| self.differs(field, model))
    }

    fn differs(&self, field: &super::Field<M>, model: &M) -> bool {
        (field.value)(self.before()) != (field.value)(model)
    }
}

impl<M> Changes<M> {
    /// Whether `column` changed.
    #[must_use]
    pub fn has<T>(&self, column: Column<M, T>) -> bool {
        self.columns().any(|name| name == column.name())
    }

    /// The names of the changed columns, in field order.
    pub fn columns(&self) -> impl Iterator<Item = &'static str> + '_ {
        let (changes, columns): (&[Change], &[&'static str]) = match &self.0 {
            Recorded::Values { changes, .. } => (changes, &[]),
            Recorded::Columns(columns) => (&[], columns),
        };

        changes
            .iter()
            .map(|change| change.column)
            .chain(columns.iter().copied())
    }

    /// The value `column` had before the update.
    ///
    /// # Panics
    ///
    /// Panics in a queued listener, whose `Updated` holds only the names of the changed columns.
    #[must_use]
    #[track_caller]
    pub fn old<T>(&self, column: Column<M, T>) -> &T {
        column.get(self.before())
    }

    /// The value `column` has after the update.
    ///
    /// # Panics
    ///
    /// Panics in a queued listener, whose `Updated` holds only the names of the changed columns.
    #[must_use]
    #[track_caller]
    #[expect(
        clippy::new_ret_no_self,
        reason = "`new` reads the new value, as `old` reads the old one"
    )]
    pub fn new<T>(&self, column: Column<M, T>) -> &T {
        match &self.0 {
            Recorded::Values { after, .. } => column.get(after),
            Recorded::Columns(_) => names_only(),
        }
    }

    /// Whether no column changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns().next().is_none()
    }

    /// The changed columns with their values, in field order, such as to record them in an audit
    /// log.
    ///
    /// # Panics
    ///
    /// Panics in a queued listener, whose `Updated` holds only the names of the changed columns.
    #[track_caller]
    pub fn iter(&self) -> std::slice::Iter<'_, Change> {
        match &self.0 {
            Recorded::Values { changes, .. } => changes.iter(),
            Recorded::Columns(_) => names_only(),
        }
    }

    pub(crate) fn values(&self) -> Values {
        self.iter().fold(Values::new(), |values, change| {
            values.set(change.column, change.new.clone())
        })
    }

    #[track_caller]
    fn before(&self) -> &M {
        match &self.0 {
            Recorded::Values { before, .. } => before,
            Recorded::Columns(_) => names_only(),
        }
    }
}

#[track_caller]
fn names_only() -> ! {
    panic!(
        "a queued listener's `Updated` holds only the names of the changed columns; read old and new values in a \
         listener that isn't queued"
    )
}

impl<'a, M> IntoIterator for &'a Changes<M> {
    type Item = &'a Change;
    type IntoIter = std::slice::Iter<'a, Change>;

    #[track_caller]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<M> fmt::Debug for Changes<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Recorded::Values { changes, .. } => formatter.debug_list().entries(changes).finish(),
            Recorded::Columns(columns) => formatter.debug_list().entries(columns).finish(),
        }
    }
}

/// The event that a create dispatches after inserting a model.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64, pub email: String }
/// use laravel::event::{Event, listener};
/// use laravel::model::Created;
///
/// #[listener]
/// async fn send_welcome(event: Event<Created<User>>) -> laravel::Result<()> {
///     let address = &event.model.email;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Created<M> {
    /// The model, as the database stored it.
    pub model: M,
}

/// The event that an update dispatches after writing changes. An update that changes nothing
/// dispatches none.
///
/// In a queued listener, `model` is the row as the worker reads it, and `changes` holds only the
/// names of the changed columns.
#[derive(Clone, Debug)]
pub struct Updated<M> {
    /// The model with its changes.
    pub model: M,
    /// The columns whose values changed, including `updated_at` when the update moved it. A queued
    /// listener gets only their names.
    pub changes: Changes<M>,
}

/// The event that `delete` and `destroy` dispatch after deleting a model's row.
#[derive(Clone, Debug)]
pub struct Deleted<M> {
    /// The model whose row was deleted.
    pub model: M,
}

tokio::task_local! {
    static MUTED: ();
}

/// Run `future` without dispatching model events, such as to seed rows without sending email.
/// Hooks still run.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64, pub name: String }
/// # async fn example() -> laravel::Result<()> {
/// use laravel::model::{self, create};
///
/// model::without_events(async {
///     create!(User { name: "Taylor" }).await?;
///     create!(User { name: "Abigail" }).await?;
///     Ok::<_, laravel::Error>(())
/// })
/// .await?;
/// # Ok(()) }
/// ```
///
/// Work that `future` spawns with `tokio::spawn` dispatches events as usual.
pub fn without_events<F: Future>(future: F) -> impl Future<Output = F::Output> {
    MUTED.scope((), future)
}

/// Dispatch a model event, unless `without_events` muted them.
pub(super) fn fire<E: Send + Sync + 'static>(event: E) -> BoxFuture<'static, Result<()>> {
    Box::pin(unless_muted(crate::event::dispatch_boxed(event)))
}

/// Await `dispatch`, unless `without_events` muted model events. It names no event type, so it
/// compiles once for every model's events.
async fn unless_muted(dispatch: BoxFuture<'static, Result<()>>) -> Result<()> {
    if MUTED.try_with(|()| ()).is_ok() {
        return Ok(());
    }

    dispatch.await
}

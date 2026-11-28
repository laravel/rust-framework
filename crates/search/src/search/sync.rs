//! Keeping each searchable model's index in step with its table.
//!
//! A model event collects the row's key and syncs it, inline or from a debounced job. A sync reads
//! the rows through the model's `indexed` query when it runs: the rows it finds go into the index,
//! and the keys it doesn't find leave it. A late or repeated sync therefore still leaves the index
//! matching the database.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use futures_util::TryStreamExt as _;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::Searchable;
use super::config::Search as Settings;
use std::sync::Arc;

use super::engine::{self, ErasedEngine};
use super::index::{Document, Index, key_json};
use crate::Result;
use crate::db::Builder;
use crate::event::{Dispatcher, Event};
use crate::model::{Created, Deleted, KeySource, Model, ModelKey as _, Updated};
use crate::queue::{Attempt, Job, JobOptions};
use crate::time::ExactDuration;

/// How many rows a bulk sync or an import reads and writes at a time.
const CHUNK: usize = 500;

/// How long a failed sync waits before each retry, so it outlasts an engine that fails for a
/// moment. The last delay repeats.
fn backoff() -> [ExactDuration; 3] {
    [1, 5, 30].map(|seconds| Duration::from_secs(seconds).into())
}

/// How long a sync may hold a row's lock.
const LOCK_TTL: Duration = Duration::from_secs(60);

tokio::task_local! {
    static MUTED: ();
}

/// Run `future` without syncing model writes to their indexes, such as in a seeder that imports
/// afterward.
///
/// Other listeners of model events still run. Work that `future` spawns with `tokio::spawn` still
/// syncs. [`sync`] still syncs inside `future`, because you call it on purpose.
pub fn without_syncing<F: Future>(future: F) -> impl Future<Output = F::Output> {
    MUTED.scope((), future)
}

fn muted() -> bool {
    MUTED.try_with(|()| ()).is_ok()
}

/// Make the index match the database for `rows`: a model, a list of models, or a model query.
///
/// Writes through a query, `insert`, and `upsert` dispatch no model events, so sync their rows
/// yourself. The sync reads each row through the model's `indexed` query, indexes the rows it
/// finds, and removes the others. With `SEARCH_QUEUE=true`, it dispatches a job for each 500
/// rows instead.
///
/// On the `database` engine the index is the table, so there's nothing to sync.
///
/// ```no_run
/// # use laravel::model::{model, BelongsTo};
/// # use laravel::search::Searchable;
/// # #[model(searchable)] pub struct Post { pub id: i64, #[search] pub title: String, pub user_id: i64, pub published: bool }
/// # impl Searchable for Post {}
/// # async fn example() -> laravel::Result<()> {
/// use laravel::search;
///
/// Post::query().filter(Post::user_id.eq(7)).update().published(false).await?;
///
/// search::sync(Post::query().filter(Post::user_id.eq(7))).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the query fails, when the engine fails, or when a job can't be dispatched.
pub async fn sync<M: Searchable>(rows: impl IntoSync<M>) -> Result<()> {
    let keys = rows.__keys().await?;
    let Some(target) = engine::current().await? else {
        return Ok(());
    };
    let queued = Settings::current().queue;
    for chunk in keys.chunks(CHUNK) {
        if queued {
            crate::queue::dispatch(SyncChunk {
                index: M::__INDEX.to_owned(),
                keys: chunk.to_vec(),
            })
            .await?;
        } else {
            write::<M>(&target, chunk.to_vec()).await?;
        }
    }

    Ok(())
}

/// The rows that [`sync`] takes: a model, a list of models, or a model query.
#[diagnostic::on_unimplemented(
    message = "`search::sync` can't sync `{Self}`",
    label = "expected a model, a list of models, or a model query",
    note = "pass a searchable model, such as `&post`, a `Vec` or slice of them, or a query such as `Post::query()`"
)]
pub trait IntoSync<M: Searchable> {
    #[doc(hidden)]
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>>;
}

fn keys_of<'a, M: Searchable>(models: impl IntoIterator<Item = &'a M>) -> BoxFuture<'static, Result<Vec<Json>>> {
    let keys = models
        .into_iter()
        .map(|model| key_json::<M>(M::META.key.get(model)))
        .collect::<Result<Vec<_>>>();
    Box::pin(async move { keys })
}

impl<M: Searchable> IntoSync<M> for M {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        keys_of([&self])
    }
}

impl<M: Searchable> IntoSync<M> for &M {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        keys_of([self])
    }
}

impl<M: Searchable> IntoSync<M> for Vec<M> {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        keys_of(&self)
    }
}

impl<M: Searchable> IntoSync<M> for &[M] {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        keys_of(self)
    }
}

impl<M: Searchable> IntoSync<M> for &Vec<M> {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        keys_of(self)
    }
}

impl<M: Searchable> IntoSync<M> for Builder<M> {
    fn __keys(self) -> BoxFuture<'static, Result<Vec<Json>>> {
        let keys = self.pluck(M::META.key);
        Box::pin(async move { keys.await?.iter().map(key_json::<M>).collect::<Result<Vec<_>>>() })
    }
}

/// A searchable model, which `#[model(searchable)]` registers so that its writes sync, its jobs
/// find it, and the commands can name it.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    index: &'static str,
    model: fn() -> &'static str,
    listen: fn(&mut Dispatcher),
    sync_row: fn(Json, Wait) -> BoxFuture<'static, Result<bool>>,
    sync_chunk: fn(Vec<Json>) -> BoxFuture<'static, Result<()>>,
    import: fn(bool) -> BoxFuture<'static, Result<Option<u64>>>,
    flush: fn() -> BoxFuture<'static, Result<bool>>,
    index_of: fn() -> Index,
}

inventory::collect!(__Registration);

impl __Registration {
    #[must_use]
    pub const fn new<M: Searchable>() -> Self {
        Self {
            index: M::__INDEX,
            model: name::<M>,
            listen: listen_to::<M>,
            sync_row: sync_row::<M>,
            sync_chunk: sync_chunk::<M>,
            import: import::<M>,
            flush: flush::<M>,
            index_of: Index::of::<M>,
        }
    }

    fn find(index: &str) -> Result<&'static Self> {
        inventory::iter::<Self>
            .into_iter()
            .find(|registration| registration.index == index)
            .ok_or_else(|| {
                crate::error::fail(format!(
                    "no searchable model has the index `{index}`: was it renamed after the sync was queued?"
                ))
            })
    }

    /// The searchable model whose struct or index is named `name`.
    pub(crate) fn named(name: &str) -> Option<&'static Self> {
        inventory::iter::<Self>
            .into_iter()
            .find(|registration| (registration.model)() == name || registration.index == name)
    }

    pub(crate) fn model(&self) -> &'static str {
        (self.model)()
    }

    /// Index every row that `indexed` returns, after flushing the index when `fresh`. Returns how
    /// many rows it indexed, or `None` when the engine has no index to fill.
    pub(crate) fn import(&self, fresh: bool) -> BoxFuture<'static, Result<Option<u64>>> {
        (self.import)(fresh)
    }

    /// Remove every document from the index. Returns `false` when the engine has no index.
    pub(crate) fn flush(&self) -> BoxFuture<'static, Result<bool>> {
        (self.flush)()
    }

    /// The model's index, with the current application's prefix.
    pub(crate) fn index_of(&self) -> Index {
        (self.index_of)()
    }

    /// Every searchable model.
    pub(crate) fn all() -> impl Iterator<Item = &'static Self> {
        inventory::iter::<Self>.into_iter()
    }
}

fn name<M: Model>() -> &'static str {
    M::META.name
}

/// Sync every searchable model's writes, as the search service provider does.
pub fn listen(events: &mut Dispatcher) {
    for registration in inventory::iter::<__Registration> {
        (registration.listen)(events);
    }
}

/// Fail when two searchable models share an index, because a queued sync finds its model by the
/// index's name.
///
/// # Errors
///
/// Fails with the two models and the index they share.
pub fn check_registrations() -> Result<()> {
    crate::queue::duplicate_names(
        "searchable models",
        "#[model(searchable(index = \"..\"))]",
        inventory::iter::<__Registration>
            .into_iter()
            .map(|registration| (registration.index, (registration.model)())),
    )
    .map_err(crate::error::fail)
}

fn listen_to<M: Searchable>(events: &mut Dispatcher) {
    events.listen(created::<M>).listen(updated::<M>).listen(deleted::<M>);
}

async fn created<M: Searchable>(event: Event<Created<M>>) -> Result<()> {
    changed::<M>(&event.model).await
}

async fn updated<M: Searchable>(event: Event<Updated<M>>) -> Result<()> {
    if !M::needs_reindex(&event.changes) {
        return Ok(());
    }
    changed::<M>(&event.model).await
}

async fn deleted<M: Searchable>(event: Event<Deleted<M>>) -> Result<()> {
    changed::<M>(&event.model).await
}

/// Sync one written row: inline under its lock, or from a job debounced by its index and key.
async fn changed<M: Searchable>(model: &M) -> Result<()> {
    if muted() || engine::current().await?.is_none() {
        return Ok(());
    }
    let key = key_json::<M>(M::META.key.get(model))?;
    if Settings::current().queue {
        crate::queue::dispatch(SyncRow {
            index: M::__INDEX.to_owned(),
            key,
        })
        .await?;
        return Ok(());
    }

    sync_row::<M>(key, Wait::Block).await.map(drop)
}

/// What a row's sync does when another sync of the row holds its lock.
#[derive(Debug, Clone, Copy)]
enum Wait {
    /// Wait for the other sync to finish, as an inline sync does.
    Block,
    /// Give up, so the job releases itself back onto the queue.
    Skip,
}

/// Sync one row under its lock, so a slow sync that read the row earlier can't overwrite a newer
/// one. Returns `false` when the lock is held and `wait` is `Skip`.
fn sync_row<M: Searchable>(key: Json, wait: Wait) -> BoxFuture<'static, Result<bool>> {
    Box::pin(async move {
        let Some(target) = engine::current().await? else {
            return Ok(true);
        };
        let lock = crate::cache::lock(&format!("laravel:search:{}:{key}", Index::of::<M>().name), LOCK_TTL)?;
        let write = || write::<M>(&target, vec![key]);
        match wait {
            Wait::Block => lock.block(Duration::from_secs(10)).get(write).await.map(|()| true),
            Wait::Skip => Ok(lock.get(write).await?.is_some()),
        }
    })
}

fn sync_chunk<M: Searchable>(keys: Vec<Json>) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        match engine::current().await? {
            Some(target) => write::<M>(&target, keys).await,
            None => Ok(()),
        }
    })
}

/// Read `keys` through `indexed`, upsert the rows it returns, and delete the keys it doesn't.
async fn write<M: Searchable>(target: &Arc<dyn ErasedEngine>, keys: Vec<Json>) -> Result<()> {
    let typed = keys
        .iter()
        .map(|key| Ok(serde_json::from_value::<M::Key>(key.clone())?))
        .collect::<Result<Vec<_>>>()?;
    let models = M::indexed(crate::model::__query::<M>())
        .use_write_connection()
        .find_many(typed)
        .await?;
    let documents = models.iter().map(Document::of).collect::<Result<Vec<_>>>()?;
    let found: HashSet<String> = documents.iter().map(|document| document.key.to_string()).collect();
    let missing: Vec<Json> = keys
        .into_iter()
        .filter(|key| !found.contains(&key.to_string()))
        .collect();

    let index = Index::of::<M>();
    if !documents.is_empty() {
        target.upsert(&index, &documents).await?;
    }
    if !missing.is_empty() {
        target.delete(&index, &missing).await?;
    }

    Ok(())
}

fn import<M: Searchable>(fresh: bool) -> BoxFuture<'static, Result<Option<u64>>> {
    Box::pin(async move {
        let Some(target) = engine::current().await? else {
            return Ok(None);
        };
        let index = Index::of::<M>();
        if fresh {
            target.flush(&index).await?;
        }
        let query = M::indexed(crate::model::__query::<M>());
        let mut chunks = if matches!(M::Key::source(), KeySource::Database) {
            query.chunk_by_id(CHUNK as u64)
        } else {
            query.order_by(M::META.key.expr().asc()).chunk(CHUNK as u64)
        };
        let queued = Settings::current().queue;
        let mut imported = 0;
        while let Some(models) = chunks.try_next().await? {
            imported += models.len() as u64;
            if queued {
                let keys = models
                    .iter()
                    .map(|model| key_json::<M>(M::META.key.get(model)))
                    .collect::<Result<Vec<_>>>()?;
                crate::queue::dispatch(SyncChunk {
                    index: M::__INDEX.to_owned(),
                    keys,
                })
                .await?;
            } else {
                let documents = models.iter().map(Document::of).collect::<Result<Vec<_>>>()?;
                target.upsert(&index, &documents).await?;
            }
        }

        Ok(Some(imported))
    })
}

fn flush<M: Searchable>() -> BoxFuture<'static, Result<bool>> {
    Box::pin(async move {
        let Some(target) = engine::current().await? else {
            return Ok(false);
        };
        target.flush(&Index::of::<M>()).await?;
        Ok(true)
    })
}

/// The queued sync of one written row, debounced by its index and key.
#[derive(Serialize, Deserialize)]
struct SyncRow {
    index: String,
    key: Json,
}

crate::queue::__queueable::serde_queueable!(SyncRow);

impl Job for SyncRow {
    const NAME: &'static str = "laravel.search.sync.v1";

    /// A row's sync releases itself every 2 seconds while another sync of the row holds its lock,
    /// so it keeps retrying for 10 minutes rather than for a number of tries, and fails for good
    /// after 10 errors.
    fn options() -> JobOptions {
        let settings = Settings::current();
        JobOptions::new()
            .retry_for(ExactDuration::from(Duration::from_secs(600)))
            .max_errors(10)
            .backoff(backoff())
            .debounce_for(settings.debounce_for)
            .max_wait(settings.max_wait)
    }

    /// The prefixed index name and the key, so applications with different `SEARCH_PREFIX`es that
    /// share a cache don't debounce each other's syncs.
    fn debounce_id(&self) -> String {
        format!("{}{}:{}", Settings::current().prefix, self.index, self.key)
    }

    async fn handle(self, attempt: &Attempt) -> Result<()> {
        let registration = __Registration::find(&self.index)?;
        if !(registration.sync_row)(self.key, Wait::Skip).await? {
            attempt.release(Duration::from_secs(2));
        }

        Ok(())
    }
}

inventory::submit! { crate::queue::__Registration::new::<SyncRow>() }

/// The queued sync of up to 500 rows, from [`sync`] or `search:import`, which isn't debounced.
#[derive(Serialize, Deserialize)]
struct SyncChunk {
    index: String,
    keys: Vec<Json>,
}

crate::queue::__queueable::serde_queueable!(SyncChunk);

impl Job for SyncChunk {
    const NAME: &'static str = "laravel.search.sync-chunk.v1";

    fn options() -> JobOptions {
        JobOptions::new().tries(10).backoff(backoff())
    }

    async fn handle(self, _attempt: &Attempt) -> Result<()> {
        (__Registration::find(&self.index)?.sync_chunk)(self.keys).await
    }
}

inventory::submit! { crate::queue::__Registration::new::<SyncChunk>() }

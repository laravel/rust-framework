//! Keeping each searchable model's index in step with its table.
//!
//! A model event collects the row's key and syncs it, inline or from a debounced job. A sync reads
//! the rows through the model's `indexed` query when it runs: the rows it finds go into the index,
//! and the keys it doesn't find leave it. A late or repeated sync therefore still leaves the index
//! matching the database.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::Searchable;
use super::config::Search as Settings;
use std::sync::Arc;

use super::engine::{self, ErasedEngine};
use super::index::{Document, Index, Kind, key_json, vector_json};
use super::semantic;
use crate::Result;
use crate::db::{Builder, Values, Vector, col};
use crate::error::{ErrorContext as _, ErrorInternals as _};
use crate::event::{Dispatcher, Event};
use crate::model::{Created, Deleted, Model, Updated};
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

/// Run `callback` without syncing model writes to their indexes, such as in a seeder that imports
/// afterward, and return what it returns.
///
/// A write inside a transaction syncs when the transaction commits, and a write made inside
/// `callback` stays unsynced even when the commit comes after `callback` returns, as in `db:seed`,
/// which runs the seeders in a transaction.
///
/// Other listeners of model events still run. Work that `callback` spawns with `tokio::spawn`
/// still syncs. [`sync`] still syncs inside `callback`, because you call it on purpose.
///
/// ```no_run
/// # use laravel::model::{create, model};
/// # use laravel::search::{self, Searchable};
/// # #[model(searchable)]
/// # pub struct Post {
/// #     pub id: i64,
/// #     #[search]
/// #     pub title: String,
/// # }
/// # impl Searchable for Post {}
/// # async fn seed() -> laravel::Result<()> {
/// search::without_syncing(async || {
///     create!(Post { title: "Hello" }).await?;
///     Ok(())
/// })
/// .await?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns the error that `callback` returns.
pub async fn without_syncing<T>(callback: impl AsyncFnOnce() -> Result<T>) -> Result<T> {
    MUTED.scope((), callback()).await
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
/// On the `database` engine the index is the table, so there's nothing to sync, except a model's
/// embeddings: a model with a field marked `#[search(embedding, dimensions = N)]` embeds the rows
/// on every engine.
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
    let target = engine::current().await?;
    if target.is_none() && !embeds::<M>() {
        return Ok(());
    }
    let queued = Settings::current().queue;
    for chunk in keys.chunks(CHUNK) {
        if queued {
            crate::queue::dispatch(SyncChunk {
                index: M::__INDEX.to_owned(),
                keys: chunk.to_vec(),
                keep_embeddings: false,
            })
            .await?;
        } else {
            write::<M>(target.as_ref(), chunk.to_vec(), false).await?;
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
    sync_chunk: fn(Vec<Json>, bool) -> BoxFuture<'static, Result<()>>,
    import: fn(bool) -> BoxFuture<'static, Result<Imported>>,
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

    /// The searchable model whose struct or index is named `name`. The index's name may include
    /// the configured prefix, as the commands print it, or leave it out.
    pub(crate) fn named(name: &str) -> Option<&'static Self> {
        inventory::iter::<Self>.into_iter().find(|registration| {
            (registration.model)() == name || registration.index == name || registration.index_of().name == name
        })
    }

    pub(crate) fn model(&self) -> &'static str {
        (self.model)()
    }

    /// Index every row that `indexed` returns, after flushing the index when `fresh`, and embed
    /// the rows without an embedding, or every row when `fresh`.
    pub(crate) fn import(&self, fresh: bool) -> BoxFuture<'static, Result<Imported>> {
        (self.import)(fresh)
    }

    /// Remove every document from the index. Returns whether the index existed, which it never
    /// does on the `database` engine.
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

/// Listen at dispatch, inside the write's transaction, so [`without_syncing`] around the write
/// mutes its sync, and sync after the commit.
fn listen_to<M: Searchable>(events: &mut Dispatcher) {
    events
        .listen_at_dispatch(created::<M>)
        .listen_at_dispatch(updated::<M>)
        .listen_at_dispatch(deleted::<M>);
}

async fn created<M: Searchable>(event: Event<Created<M>>) -> Result<()> {
    changed::<M>(&event.model).await
}

async fn updated<M: Searchable>(event: Event<Updated<M>>) -> Result<()> {
    let custom_embedding = embeds::<M>() && event.model.embedding_input().is_some();
    if !custom_embedding && !M::needs_reindex(&event.changes) {
        return Ok(());
    }
    changed::<M>(&event.model).await
}

async fn deleted<M: Searchable>(event: Event<Deleted<M>>) -> Result<()> {
    changed::<M>(&event.model).await
}

/// Sync one written row once its transaction commits: inline under its lock, or from a job
/// debounced by its index and key. A rollback discards the sync.
///
/// The write is already saved, so a sync that fails doesn't fail it: the error is reported at the
/// application's write, and `search:import` or `search::sync` sends the index the rows it missed.
async fn changed<M: Searchable>(model: &M) -> Result<()> {
    if muted() {
        return Ok(());
    }
    let key = key_json::<M>(M::META.key.get(model))?;
    let written_at = laravel_core::event::dispatched_from();
    crate::db::after_commit(move || async move {
        if let Err(error) = sync_written::<M>(key.clone()).await {
            let model = M::META.name;
            // `--fresh` empties the index and embeds every row again, so only an embedding needs it...
            let embeddings = if embeds::<M>() {
                format!(", or `search:import {model} --fresh` to embed every row again")
            } else {
                String::new()
            };
            let error = error.context(format!(
                "the write of `{model}` {key} is saved, but syncing it failed, so the index may be stale; sync the \
                 row again with `search::sync`, or run `search:import {model}`{embeddings}"
            ));
            crate::report(match written_at {
                Some(location) => error.returned_at(location),
                None => error,
            });
        }
        Ok(())
    })
    .await
}

async fn sync_written<M: Searchable>(key: Json) -> Result<()> {
    if engine::current().await?.is_none() && !embeds::<M>() {
        return Ok(());
    }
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
        let target = engine::current().await?;
        if target.is_none() && !embeds::<M>() {
            return Ok(true);
        }
        let lock = crate::cache::lock(&format!("laravel:search:{}:{key}", Index::of::<M>().name), LOCK_TTL)?;
        let write = || write::<M>(target.as_ref(), vec![key], false);
        match wait {
            Wait::Block => lock.block(Duration::from_secs(10)).get(write).await.map(|()| true),
            Wait::Skip => Ok(lock.get(write).await?.is_some()),
        }
    })
}

fn sync_chunk<M: Searchable>(keys: Vec<Json>, keep_embeddings: bool) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let target = engine::current().await?;
        if target.is_none() && !embeds::<M>() {
            return Ok(());
        }
        write::<M>(target.as_ref(), keys, keep_embeddings).await
    })
}

/// Whether `M` has a field marked `#[search(embedding, dimensions = N)]`, whose rows a sync embeds
/// on every engine.
fn embeds<M: Searchable>() -> bool {
    M::__FIELDS
        .iter()
        .any(|field| matches!(field.kind, Kind::Vector { .. }))
}

/// Read `keys` through `indexed`, embed and upsert the rows it returns, and delete the keys it
/// doesn't. `target` is `None` on the `database` engine, which only embeds.
async fn write<M: Searchable>(
    target: Option<&Arc<dyn ErasedEngine>>,
    keys: Vec<Json>,
    keep_embeddings: bool,
) -> Result<()> {
    let typed = keys
        .iter()
        .map(|key| Ok(serde_json::from_value::<M::Key>(key.clone())?))
        .collect::<Result<Vec<_>>>()?;
    let models = M::indexed(crate::model::__query::<M>())
        .use_write_connection()
        .find_many(typed)
        .await?;
    let found = models
        .iter()
        .map(|model| Ok(key_json::<M>(M::META.key.get(model))?.to_string()))
        .collect::<Result<HashSet<String>>>()?;
    let missing: Vec<Json> = keys
        .into_iter()
        .filter(|key| !found.contains(&key.to_string()))
        .collect();

    let index = Index::of::<M>();
    index_rows(target, &index, &models, keep_embeddings).await?;
    if let Some(target) = target
        && !missing.is_empty()
    {
        target.delete(&index, &missing).await?;
    }

    Ok(())
}

/// Embed `models` and upsert their documents, returning how many rows it embedded. With
/// `keep_embeddings`, embed only the rows without an embedding, and send the others' stored
/// embeddings.
async fn index_rows<M: Searchable>(
    target: Option<&Arc<dyn ErasedEngine>>,
    index: &Index,
    models: &[M],
    keep_embeddings: bool,
) -> Result<u64> {
    let mut documents = models.iter().map(Document::of).collect::<Result<Vec<_>>>()?;
    let embedded = embed_rows(index, models, &mut documents, keep_embeddings).await?;
    if let Some(target) = target
        && !documents.is_empty()
    {
        target.upsert(index, &documents).await?;
    }

    Ok(embedded)
}

/// Embed each row's [`embedding_input`](Searchable::embedding_input), store the embedding in the
/// row's embedding column with a query, which dispatches no model events, and put it in the row's
/// document, returning how many rows it embedded. A row with blank text gets no embedding. With
/// `keep_embeddings`, embed only the rows without one. The `discard` engine embeds nothing.
async fn embed_rows<M: Searchable>(
    index: &Index,
    models: &[M],
    documents: &mut [Document],
    keep_embeddings: bool,
) -> Result<u64> {
    let Some((field, _)) = index.embedding() else {
        return Ok(0);
    };
    if super::engine::discards() {
        return Ok(0);
    }
    let mut texts = Vec::new();
    let mut embedded = Vec::new();
    for (position, (model, document)) in models.iter().zip(documents.iter_mut()).enumerate() {
        let stored = document.fields.get(field.name).is_some_and(|value| !value.is_null());
        if keep_embeddings && stored {
            continue;
        }
        let text = model.embedding_input().unwrap_or_else(|| text_of(index, document));
        if text.trim().is_empty() {
            if stored {
                store(model, field.name, None).await?;
                document.fields.insert(field.name.to_owned(), Json::Null);
            }
            continue;
        }
        texts.push(text);
        embedded.push(position);
    }
    if texts.is_empty() {
        return Ok(0);
    }

    let count = texts.len() as u64;
    let vectors = semantic::embed(index, M::META.name, "sync", texts).await?;
    for (position, vector) in embedded.into_iter().zip(vectors) {
        documents[position]
            .fields
            .insert(field.name.to_owned(), vector_json(&vector));
        store(&models[position], field.name, Some(vector)).await?;
    }

    Ok(count)
}

/// The document's text fields that hold text, joined with blank lines, skipping blank ones.
fn text_of(index: &Index, document: &Document) -> String {
    index
        .fields
        .iter()
        .filter(|field| field.text.is_some())
        .filter_map(|field| match document.get(index.key, field.name) {
            Some(Json::String(text)) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Write `vector`, or NULL, to `model`'s `column` with a query on the model's connection, which
/// dispatches no model events and leaves `updated_at` alone.
async fn store<M: Searchable>(model: &M, column: &str, vector: Option<Vector>) -> Result<()> {
    let key = M::META.key.get(model);
    let mut table = crate::db::table(M::META.table);
    if let Some(connection) = M::META.connection {
        table = table.connection(connection);
    }
    table
        .filter(col(M::META.key.name()).eq(key.clone()))
        .update(Values::new().set(column, vector))
        .await
        .with_context(|| format!("storing the embedding of `{}` {key}", M::META.name))?;

    Ok(())
}

/// What `search:import` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Imported {
    /// The `database` engine searches the table, and the model has no embeddings to fill.
    Nothing,
    /// The `discard` engine keeps nothing, so nothing is indexed or embedded.
    Discarded,
    /// The rows went to the index, or to the queue when `queued`.
    Indexed { rows: u64, queued: bool },
    /// On the `database` engine, the rows that were embedded, or queued for it: those without an
    /// embedding, or every row when `fresh`. A row with blank text stays without one, so it's
    /// queued again but not embedded.
    Embedded { rows: u64, queued: bool, fresh: bool },
}

fn import<M: Searchable>(fresh: bool) -> BoxFuture<'static, Result<Imported>> {
    Box::pin(async move {
        if engine::discards() {
            return Ok(Imported::Discarded);
        }
        let target = engine::current().await?;
        let index = Index::of::<M>();
        let mut query = M::indexed(crate::model::__query::<M>());
        match (&target, index.embedding()) {
            (None, None) => return Ok(Imported::Nothing),
            // `--fresh` embeds every row again, such as after a change of embedding model...
            (None, Some(_)) if fresh => {}
            // The table is the index, so only the rows without an embedding need one...
            (None, Some((field, _))) => {
                query = query.filter(col(format!("{}.{}", M::META.table, field.name)).is_null());
            }
            (Some(target), _) if fresh => {
                target.flush(&index).await?;
            }
            (Some(_), _) => {}
        }
        let queued = Settings::current().queue;
        let (mut rows, mut embedded) = (0, 0);
        let mut after: Option<M::Key> = None;
        // Read by key rather than by offset, because embedding a row takes it out of the query
        // above...
        loop {
            let mut page = query.clone();
            if let Some(last) = after.take() {
                page = page.filter(M::META.key.expr().gt(last));
            }
            let models = page
                .order_by(M::META.key.expr().asc())
                .limit(CHUNK as u64)
                .get()
                .await?;
            let Some(last) = models.last() else {
                break;
            };
            after = Some(M::META.key.get(last).clone());
            rows += models.len() as u64;
            if queued {
                let keys = models
                    .iter()
                    .map(|model| key_json::<M>(M::META.key.get(model)))
                    .collect::<Result<Vec<_>>>()?;
                crate::queue::dispatch(SyncChunk {
                    index: M::__INDEX.to_owned(),
                    keys,
                    keep_embeddings: !fresh,
                })
                .await?;
            } else {
                embedded += index_rows(target.as_ref(), &index, &models, !fresh).await?;
            }
            if models.len() < CHUNK {
                break;
            }
        }

        Ok(if target.is_none() {
            Imported::Embedded {
                rows: if queued { rows } else { embedded },
                queued,
                fresh,
            }
        } else {
            Imported::Indexed { rows, queued }
        })
    })
}

fn flush<M: Searchable>() -> BoxFuture<'static, Result<bool>> {
    Box::pin(async move {
        let Some(target) = engine::current().await? else {
            return Ok(false);
        };
        target.flush(&Index::of::<M>()).await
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

    /// A failure names the row, as an inline sync's report does, so the failed job says which row
    /// to sync again.
    async fn handle(self, attempt: &Attempt) -> Result<()> {
        let registration = __Registration::find(&self.index)?;
        let row = format!("syncing `{}` {}", registration.model(), self.key);
        if !(registration.sync_row)(self.key, Wait::Skip).await.context(row)? {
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
    /// Embed only the rows without an embedding, as `search:import` does without `--fresh`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_embeddings: bool,
}

crate::queue::__queueable::serde_queueable!(SyncChunk);

impl Job for SyncChunk {
    const NAME: &'static str = "laravel.search.sync-chunk.v1";

    fn options() -> JobOptions {
        JobOptions::new().tries(10).backoff(backoff())
    }

    /// A failure names the model and the first keys, so the failed job says which rows to sync
    /// again.
    async fn handle(self, _attempt: &Attempt) -> Result<()> {
        let registration = __Registration::find(&self.index)?;
        let mut keys: Vec<String> = self.keys.iter().take(3).map(ToString::to_string).collect();
        if self.keys.len() > 3 {
            keys.push(format!("and {} more", self.keys.len() - 3));
        }
        let (rows, keys) = match self.keys.len() {
            1 => ("row", format!("the key {}", keys.join(", "))),
            _ => ("rows", format!("the keys {}", keys.join(", "))),
        };
        let rows = format!(
            "syncing {} `{}` {rows}, with {keys}",
            self.keys.len(),
            registration.model()
        );
        (registration.sync_chunk)(self.keys, self.keep_embeddings)
            .await
            .context(rows)
    }
}

inventory::submit! { crate::queue::__Registration::new::<SyncChunk>() }

//! Retention policies and bounded, physical deletion of eligible model rows.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures_util::future::BoxFuture;

use super::Model;
use super::lifecycle::{Deleted, fire};
use super::query::{key_is, query_of};
use crate::Result;
use crate::db::{Builder, SourceKind};

/// The rows physically removed and the individual operations that failed.
/// A failed `Deleted` listener increments `failed` even though its row was removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Rows physically deleted, including rows whose subsequent listener failed.
    pub pruned: u64,
    /// Individual rows whose hook, delete, or listener failed.
    pub failed: u64,
}

/// Dispatched after a batch removed rows. `count` is cumulative for this model's run.
#[derive(Clone, Debug)]
pub struct ModelsPruned {
    /// The full Rust type path of the model being pruned.
    pub model: &'static str,
    /// Rows physically deleted so far during this model's run.
    pub count: u64,
}

/// An opt-in retention policy that runs `pruning`, `deleting`, and `Deleted` per row.
/// Register the model for `model:prune` with `#[model(prunable)]`.
#[diagnostic::on_unimplemented(message = "implement `Prunable` for the model marked `#[model(prunable)]`")]
pub trait Prunable: Model {
    /// Rows eligible for physical deletion, including eligible soft-deleted rows.
    fn prunable() -> Builder<Self>;

    /// Clean up resources before deleting this row. An error reports and skips the row.
    fn pruning(&self) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Prune in positive-sized batches. Individual failures are reported and processing continues.
    /// Query and batch-event failures stop the run; earlier writes remain committed.
    fn prune_all(chunk_size: usize) -> impl Future<Output = Result<PruneReport>> + Send {
        prune::<Self>(chunk_size)
    }
}

/// An opt-in retention policy that deletes in bulk without hydrating models or running model events.
/// Register the model for `model:prune` with `#[model(mass_prunable)]`.
#[diagnostic::on_unimplemented(message = "implement `MassPrunable` for the model marked `#[model(mass_prunable)]`")]
pub trait MassPrunable: Model {
    /// Rows eligible for physical deletion, including eligible soft-deleted rows.
    fn prunable() -> Builder<Self>;

    /// Physically delete eligible rows in positive-sized batches, without model hooks or events.
    fn prune_all(chunk_size: usize) -> impl Future<Output = Result<PruneReport>> + Send {
        mass_prune::<Self>(chunk_size)
    }
}

fn policy<M: Model>(query: Builder<M>, chunk_size: usize) -> Result<Builder<M>> {
    if chunk_size == 0 {
        return Err(crate::error::fail("pruning chunk size must be greater than zero"));
    }
    let select = &query.select;
    if select.offset.is_some()
        || !select.group_by.is_empty()
        || !select.having.is_empty()
        || !matches!(select.from.0, SourceKind::Table { alias: None, .. })
    {
        return Err(crate::error::fail(
            "pruning policies cannot use offsets, grouping, having, unions, or aliased sources",
        ));
    }
    let size = select.limit.unwrap_or(u64::MAX).min(chunk_size as u64);
    let mut query = super::soft_delete::unscoped(query).use_write_connection().unordered();
    query.select.columns.clear();
    Ok(query.limit(size))
}

async fn announce<M: Model>(report: &PruneReport, removed: u64) -> Result<()> {
    if removed > 0 {
        crate::event::dispatch(ModelsPruned {
            model: std::any::type_name::<M>(),
            count: report.pruned,
        })
        .await?;
    }
    Ok(())
}

async fn prune<M: Prunable>(chunk_size: usize) -> Result<PruneReport> {
    let query = policy(M::prunable(), chunk_size)?;
    let mut report = PruneReport::default();
    let mut last: Option<M::Key> = None;
    loop {
        let mut batch = query.clone().order_by(M::META.key);
        if let Some(last) = &last {
            batch = batch.filter(M::META.key.expr().gt(last.clone()));
        }
        let keys = batch.distinct().pluck(M::META.key).await?;
        let Some(end) = keys.last() else { break };
        last = Some(end.clone());
        // Hydrate distinct model rows only, even when the policy joins a one-to-many table.
        let models = query
            .clone()
            .filter(M::META.key.expr().is_in(keys))
            .distinct()
            .order_by(M::META.key)
            .get()
            .await?;
        let before = report.pruned;
        for model in models {
            let result = async {
                model.pruning().await?;
                model.deleting().await?;
                let row = query_of(&model).filter(key_is::<M>(M::META.key.get(&model).clone()));
                let removed = super::update::delete_rows(row).await?;
                report.pruned += removed;
                if removed > 0 {
                    fire(Deleted { model }).await?;
                }
                Ok::<_, crate::Error>(())
            }
            .await;
            if let Err(error) = result {
                report.failed += 1;
                crate::error::report(error);
            }
        }
        announce::<M>(&report, report.pruned - before).await?;
    }
    Ok(report)
}

async fn mass_prune<M: MassPrunable>(chunk_size: usize) -> Result<PruneReport> {
    let query = policy(M::prunable(), chunk_size)?.distinct().order_by(M::META.key);
    let mut report = PruneReport::default();
    loop {
        let removed = super::update::delete_rows(query.clone()).await?;
        if removed == 0 {
            break;
        }
        report.pruned += removed;
        announce::<M>(&report, removed).await?;
    }
    Ok(report)
}

async fn count<M: Model>(query: Builder<M>) -> Result<u64> {
    let mut query = policy(query, 1)?;
    // A policy's limit caps each deletion batch, rather than the total eligible population.
    if query.select.limit != Some(0) {
        query.select.limit = None;
    }
    query.select_column(M::META.key).distinct().count().await
}

/// A model registered by the model macro for application-scoped discovery.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Prunable {
    pub crate_name: &'static str,
    pub path: fn() -> &'static str,
    pub run: fn(usize) -> BoxFuture<'static, Result<PruneReport>>,
    pub count: fn() -> BoxFuture<'static, Result<u64>>,
}

inventory::collect!(__Prunable);

impl __Prunable {
    pub const fn individual<M: Prunable>(crate_name: &'static str) -> Self {
        Self {
            crate_name,
            path: std::any::type_name::<M>,
            run: |size| Box::pin(M::prune_all(size)),
            count: || Box::pin(count(M::prunable())),
        }
    }

    pub const fn mass<M: MassPrunable>(crate_name: &'static str) -> Self {
        Self {
            crate_name,
            path: std::any::type_name::<M>,
            run: |size| Box::pin(M::prune_all(size)),
            count: || Box::pin(count(M::prunable())),
        }
    }
}

/// The prunable models discovered for one application through `Registrar::discover`.
#[derive(Debug, Default)]
pub struct PrunableModels {
    models: BTreeMap<&'static str, &'static __Prunable>,
    discovered: HashSet<String>,
}

impl PrunableModels {
    /// Add a crate's opt-in models once. Other applications retain their own registries.
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if self.discovered.insert(crate_name.to_owned()) {
            for model in inventory::iter::<__Prunable> {
                if model.crate_name == crate_name {
                    self.models.insert((model.path)(), model);
                }
            }
        }
        self
    }

    fn resolve(&self, name: &str) -> Result<&'static str> {
        if let Some((&path, _)) = self.models.get_key_value(name) {
            return Ok(path);
        }
        let matches: Vec<_> = self
            .models
            .keys()
            .filter(|path| path.rsplit("::").next() == Some(name))
            .copied()
            .collect();
        match matches.as_slice() {
            [path] => Ok(path),
            [] => Err(crate::error::fail(format!("unknown prunable model `{name}`"))),
            _ => Err(crate::error::fail(format!(
                "ambiguous prunable model `{name}`; use one of {}",
                matches.join(", ")
            ))),
        }
    }

    fn select(&self, models: &[String], except: &[String]) -> Result<Vec<&'static __Prunable>> {
        if !models.is_empty() && !except.is_empty() {
            return Err(crate::error::fail("--model and --except cannot be combined"));
        }
        let excluded: BTreeSet<_> = except.iter().map(|name| self.resolve(name)).collect::<Result<_>>()?;
        let selected = if models.is_empty() {
            self.models.keys().copied().collect()
        } else {
            models
                .iter()
                .map(|name| self.resolve(name))
                .collect::<Result<BTreeSet<_>>>()?
        };
        Ok(selected.difference(&excluded).map(|path| self.models[path]).collect())
    }
}

/// Resolve every selector before executing any policy or database operation.
#[doc(hidden)]
pub fn select_prunable(
    registry: &PrunableModels,
    models: &[String],
    except: &[String],
) -> Result<Vec<&'static __Prunable>> {
    registry.select(models, except)
}

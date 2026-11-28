//! The `search:import`, `search:flush`, `search:index`, and `search:delete-index` commands.

use super::config::Search as Settings;
use super::engine::{self, SyncedIndex};
use super::sync::{__Registration, Imported};
use crate::Result;
use crate::console::{Commands, Console, clap};

pub fn register(commands: &mut Commands) {
    commands
        .add::<Import>()
        .add::<Flush>()
        .add::<SyncIndex>()
        .add::<DeleteIndex>();
}

/// Index every row of a searchable model that its `indexed` query returns.
#[derive(clap::Parser)]
#[command(name = "search:import")]
struct Import {
    /// The model's struct name, such as `Post`, or its index's name.
    #[arg(value_name = "MODEL")]
    model: String,
    /// Remove every document from the index first, and embed every row again rather than only
    /// the rows without an embedding.
    #[arg(long)]
    fresh: bool,
}

#[crate::console::command]
impl Import {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let registration = find(&self.model)?;
        let model = registration.model();
        let rows = |count: u64| if count == 1 { "row" } else { "rows" };
        match registration.import(self.fresh).await? {
            Imported::Nothing => console.info(format!(
                "The `database` engine searches `{model}`'s table, so there's nothing to import."
            )),
            Imported::Discarded => console.info("The `discard` engine keeps no indexes, so there's nothing to import."),
            Imported::Embedded {
                rows: count,
                queued,
                fresh,
            } => console.success(format!(
                "{count} `{model}` {}{} {}{}.",
                rows(count),
                if fresh { "" } else { " without an embedding" },
                if queued { "queued for embedding" } else { "embedded" },
                if fresh { " again" } else { "" }
            )),
            Imported::Indexed { rows: count, queued } => console.success(format!(
                "{count} `{model}` {} {} index `{}`.",
                rows(count),
                if queued { "queued for" } else { "imported into" },
                registration.index_of().name
            )),
        }

        Ok(())
    }
}

/// Remove every document of a searchable model from its index.
#[derive(clap::Parser)]
#[command(name = "search:flush")]
struct Flush {
    /// The model's struct name, such as `Post`, or its index's name.
    #[arg(value_name = "MODEL")]
    model: String,
}

#[crate::console::command]
impl Flush {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let registration = find(&self.model)?;
        let name = registration.index_of().name;
        match indexless().await? {
            Some(engine) => console.info(format!(
                "The `{engine}` engine keeps no indexes, so there's no index `{name}` to flush."
            )),
            None if registration.flush().await? => console.success(format!("Index `{name}` flushed.")),
            None => console.info(format!("Index `{name}` doesn't exist, so there's nothing to flush.")),
        }

        Ok(())
    }
}

/// Create each searchable model's index and update its settings.
///
/// Creates an index that's missing, and brings each index's settings up to date with the model's
/// `#[search]` marks. Run it on every deploy.
#[derive(clap::Parser)]
#[command(name = "search:index")]
struct SyncIndex {
    /// One model's struct name, such as `Post`, or its index's name. Without it, every searchable
    /// model's index.
    #[arg(value_name = "MODEL")]
    model: Option<String>,
}

#[crate::console::command]
impl SyncIndex {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let registrations = match &self.model {
            Some(model) => vec![find(model)?],
            None => __Registration::all().collect(),
        };
        if let Some(engine) = indexless().await? {
            console.info(format!(
                "The `{engine}` engine keeps no indexes, so there's no index to create."
            ));
            return Ok(());
        }
        let Some(engine) = engine::current().await? else {
            return Ok(());
        };
        if registrations.is_empty() {
            console.info("No model is declared `#[model(searchable)]`, so there's no index to create.");
        }
        for registration in registrations {
            let index = registration.index_of();
            match engine.sync_index(&index).await? {
                SyncedIndex::Created => console.success(format!("Index `{}` created.", index.name)),
                SyncedIndex::Updated => console.success(format!("Index `{}` updated.", index.name)),
                SyncedIndex::UpToDate => console.success(format!("Index `{}` is up to date.", index.name)),
            }
        }

        Ok(())
    }
}

/// Delete a search index, with its documents and settings.
#[derive(clap::Parser)]
#[command(name = "search:delete-index")]
struct DeleteIndex {
    /// A searchable model's struct name, such as `Post`, or any index's name, such as
    /// `old_posts`, which gets `SEARCH_PREFIX` unless it already starts with it.
    #[arg(value_name = "NAME")]
    model: String,
}

#[crate::console::command]
impl DeleteIndex {
    async fn handle(self, console: &mut Console) -> Result<()> {
        // An index no model uses any more, such as one left behind by a rename, is deleted by its
        // name.
        let registration = __Registration::named(&self.model);
        if let Some(engine) = indexless().await? {
            // A name that's no model's is a typo here too, as on an engine with indexes...
            let Some(registration) = registration else {
                return Err(crate::error::fail(format!(
                    "no searchable model is called `{}`, and the `{engine}` engine keeps no indexes; the searchable \
                     models are {}",
                    self.model,
                    searchable_models()
                )));
            };
            console.info(format!(
                "The `{engine}` engine keeps no indexes, so there's no index `{}` to delete.",
                registration.index_of().name
            ));
            return Ok(());
        }
        let Some(engine) = engine::current().await? else {
            return Ok(());
        };
        let name = match registration {
            Some(registration) => registration.index_of().name,
            None => {
                let prefix = Settings::current().prefix;
                if self.model.starts_with(&prefix) {
                    self.model.clone()
                } else {
                    format!("{prefix}{}", self.model)
                }
            }
        };
        match (engine.delete_index(&name).await?, registration) {
            (true, _) => console.success(format!("Index `{name}` deleted.")),
            (false, Some(_)) => console.info(format!("Index `{name}` doesn't exist, so there's nothing to delete.")),
            // A typo, such as `Posts`, names no model and no index...
            (false, None) if name == self.model => {
                return Err(crate::error::fail(format!(
                    "no searchable model or index is called `{name}`; the searchable models are {}",
                    searchable_models()
                )));
            }
            (false, None) => {
                return Err(crate::error::fail(format!(
                    "no searchable model is called `{}`, and index `{name}` doesn't exist; the searchable models are {}",
                    self.model,
                    searchable_models()
                )));
            }
        }

        Ok(())
    }
}

/// The searchable models' names, in order, each in backticks.
fn searchable_models() -> String {
    let mut models: Vec<String> = __Registration::all()
        .map(|registration| format!("`{}`", registration.model()))
        .collect();
    models.sort();
    models.join(", ")
}

/// The name of the configured engine when it keeps no indexes: `database`, which searches each
/// model's table, or `discard`, which keeps nothing. A search fake keeps indexes.
async fn indexless() -> Result<Option<&'static str>> {
    Ok(if engine::current().await?.is_none() {
        Some("database")
    } else if engine::discards() {
        Some("discard")
    } else {
        None
    })
}

fn find(model: &str) -> Result<&'static __Registration> {
    __Registration::named(model).ok_or_else(|| {
        crate::error::fail(match searchable_models() {
            models if models.is_empty() => {
                format!("no searchable model is called `{model}`, and no model is declared `#[model(searchable)]`")
            }
            models => format!("no searchable model is called `{model}`; the searchable models are {models}"),
        })
    })
}

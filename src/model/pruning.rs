//! The application command for discovered retention policies.

use crate::Result;
use crate::console::{Commands, Console, clap};
use crate::container::Inject;
use crate::model::{PrunableModels, select_prunable};

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Prune>();
}

/// Physically delete rows eligible under each model's retention policy.
#[derive(clap::Parser)]
#[command(name = "model:prune")]
struct Prune {
    /// Models to prune, by full Rust path or unambiguous short name.
    #[arg(long, value_delimiter = ',', conflicts_with = "except")]
    model: Vec<String>,
    /// Models to exclude from pruning.
    #[arg(long, value_delimiter = ',')]
    except: Vec<String>,
    /// Maximum rows examined or deleted per batch.
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
    chunk: u64,
    /// Count eligible rows without running hooks or deleting anything.
    #[arg(long)]
    pretend: bool,
}

#[crate::console::command]
impl Prune {
    async fn handle(self, models: Inject<PrunableModels>, console: &mut Console) -> Result<u8> {
        let selected = select_prunable(&models, &self.model, &self.except)?;
        let size = usize::try_from(self.chunk).map_err(|_| crate::error::fail("chunk size is too large"))?;
        if selected.is_empty() {
            console.info("No prunable models found.");
            return Ok(0);
        }
        let mut failed = false;
        for model in selected {
            let name = (model.path)();
            if self.pretend {
                let count = (model.count)().await?;
                console.info(format!("{name}: {count} rows would be pruned."));
            } else {
                let report = (model.run)(size).await?;
                failed |= report.failed > 0;
                console.info(format!(
                    "{name}: {} rows pruned; {} failed.",
                    report.pruned, report.failed
                ));
            }
        }
        Ok(u8::from(failed))
    }
}

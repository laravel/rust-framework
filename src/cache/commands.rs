//! The cache's commands: `cache:clear` and `cache:forget`.

use crate::config::Config;
use crate::config::cache::Driver;
use crate::console::{Commands, Console, clap};
use crate::foundation::ServiceProvider;

pub(crate) struct CacheServiceProvider;

impl ServiceProvider for CacheServiceProvider {
    fn commands(&self, commands: &mut Commands, _: &Config) {
        commands.add::<Clear>();
        commands.add::<Forget>();
    }
}

/// Remove every value from a cache store.
///
/// The command runs in its own process, so it clears stores other processes
/// share, such as the file store, but not another process's array store.
#[derive(clap::Parser)]
#[command(name = "cache:clear")]
struct Clear {
    /// The store to clear: array, file or null (defaults to CACHE_STORE).
    store: Option<Driver>,
}

#[crate::console::command]
impl Clear {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        cache(self.store).flush().await?;
        console.info("Application cache cleared successfully.")?;
        Ok(())
    }
}

/// Remove one value from a cache store.
#[derive(clap::Parser)]
#[command(name = "cache:forget")]
struct Forget {
    /// The key to remove.
    key: String,
    /// The store to remove it from: array, file or null (defaults to CACHE_STORE).
    store: Option<Driver>,
}

#[crate::console::command]
impl Forget {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        cache(self.store).forget(&self.key).await?;
        console.info(format!("The [{}] key has been removed from the cache.", self.key))?;
        Ok(())
    }
}

fn cache(store: Option<Driver>) -> super::Cache {
    super::store(store.unwrap_or(crate::config().cache.store))
}

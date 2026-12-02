use laravel::Application;
use laravel::console::{Commands, Console, clap};

use crate::diagnostics::Diagnostics;
use crate::install;

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Install>().add::<Update>();
}

/// Install Boost's agent guidelines, skill, and OpenCode MCP configuration.
#[derive(clap::Parser)]
#[command(name = "boost:install")]
struct Install;

#[laravel::console::command]
impl Install {
    async fn handle(self, app: &Application, console: &mut Console) -> laravel::Result<()> {
        Diagnostics::authorize(app)?;
        install::write(app.config().app.base_path.as_path())?;
        console.info("Laravel Boost installed.");
        Ok(())
    }
}

/// Refresh Boost-managed agent resources while preserving user-owned content.
#[derive(clap::Parser)]
#[command(name = "boost:update")]
struct Update;

#[laravel::console::command]
impl Update {
    async fn handle(self, app: &Application, console: &mut Console) -> laravel::Result<()> {
        Diagnostics::authorize(app)?;
        install::write(app.config().app.base_path.as_path())?;
        console.info("Laravel Boost resources updated.");
        Ok(())
    }
}

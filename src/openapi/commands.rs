use std::path::PathBuf;

use crate::console::{Commands, Console, clap};
use crate::foundation::Application;

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Generate>();
}

/// Write the OpenAPI document of the API routes.
#[derive(clap::Parser)]
#[command(name = "openapi:generate")]
struct Generate {
    /// The file to write, relative to the application's directory.
    #[arg(long, value_name = "PATH", default_value = "openapi.json")]
    path: PathBuf,
}

#[crate::console::command]
impl Generate {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<()> {
        let document = super::document::build(app.routes(), app.config());
        let path = app.config().app.base_path.join(&self.path);

        std::fs::write(&path, format!("{document:#}\n"))
            .map_err(|error| anyhow::Error::new(error).context(format!("failed to write `{}`", path.display())))?;
        console.success(format!("OpenAPI document written to `{}`.", self.path.display()));

        Ok(())
    }
}

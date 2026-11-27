//! The `search:import` and `search:flush` commands.

use super::sync::__Registration;
use crate::Result;
use crate::console::{Commands, Console, clap};

pub fn register(commands: &mut Commands) {
    commands.add::<Import>().add::<Flush>();
}

/// Index every row of a searchable model that its `indexed` query returns.
#[derive(clap::Parser)]
#[command(name = "search:import")]
struct Import {
    /// The model's struct name, such as `Post`, or its index's name.
    #[arg(value_name = "MODEL")]
    model: String,
    /// Remove every document from the index first.
    #[arg(long)]
    fresh: bool,
}

#[crate::console::command]
impl Import {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let registration = find(&self.model)?;
        match registration.import(self.fresh).await? {
            None => console.info(format!(
                "The `database` engine searches `{}`'s table, so there's nothing to import.",
                registration.model()
            )),
            Some(1) => console.success(format!(
                "1 `{}` row imported into index `{}`.",
                registration.model(),
                registration.index()
            )),
            Some(count) => console.success(format!(
                "{count} `{}` rows imported into index `{}`.",
                registration.model(),
                registration.index()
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
        if registration.flush() {
            console.success(format!("Index `{}` flushed.", registration.index()));
        } else {
            console.info(format!(
                "The `database` engine searches `{}`'s table, so there's no index to flush.",
                registration.model()
            ));
        }

        Ok(())
    }
}

fn find(model: &str) -> Result<&'static __Registration> {
    __Registration::named(model).ok_or_else(|| {
        crate::error::fail(format!(
            "no searchable model is named `{model}`; declare it with `#[model(searchable)]`, and pass its struct \
             name, such as `Post`"
        ))
    })
}

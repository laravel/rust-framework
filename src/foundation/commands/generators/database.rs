use super::{Name, parse_name, write};
use crate::Result;
use crate::console::{Commands, Console, clap};

const MODELS: &str = "src/models";
const SEEDERS: &str = "database/seeders";

pub(super) fn register(commands: &mut Commands) {
    commands.add::<MakeModel>().add::<MakeFactory>().add::<MakeSeeder>();
}

/// Create a database model.
#[derive(clap::Parser)]
#[command(name = "make:model")]
struct MakeModel {
    /// The model name, such as `BlogPost`.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeModel {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let module = self.name.module();
        let model = self.name.type_name();
        let contents = format!(
            "use laravel::model::model;

#[model]
pub struct {model} {{
    pub id: i64,
}}
"
        );

        write(console, MODELS, module, "Model", &contents)?;
        registration_hint(console, MODELS, module, &model);
        Ok(())
    }
}

/// Create a model factory.
#[derive(clap::Parser)]
#[command(name = "make:factory")]
struct MakeFactory {
    /// The model or factory name, such as `BlogPost` or `BlogPostFactory`.
    #[arg(value_parser = parse_name)]
    name: Name,
    /// The model to build when specifying a factory name explicitly.
    #[arg(long, value_name = "MODEL", value_parser = parse_name)]
    model: Option<Name>,
}

#[crate::console::command]
impl MakeFactory {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let module = self.name.module();
        let name = self.name.type_name();
        let (module, factory, model) = match (self.model, module.strip_suffix("_factory")) {
            (Some(model), _) => (module.to_owned(), name, model.type_name()),
            (None, Some(model)) => (
                module.to_owned(),
                name,
                parse_name(model).map_err(crate::error::fail)?.type_name(),
            ),
            (None, None) => (format!("{module}_factory"), format!("{name}Factory"), name),
        };
        if factory == model {
            return Err(crate::error::fail("a factory name must differ from its model name"));
        }

        let contents = format!(
            "use laravel::model::factory;

use super::{model};

#[factory({model})]
pub struct {factory};

impl {factory} {{
    fn definition(_fake: &mut laravel::model::Faker) -> impl laravel::model::IntoCreate<{model}> {{
        // Set the model's required attributes on this builder.
        {model}::create()
    }}
}}
"
        );

        write(console, MODELS, &module, "Factory", &contents)?;
        registration_hint(console, MODELS, &module, &factory);
        Ok(())
    }
}

/// Create a database seeder.
#[derive(clap::Parser)]
#[command(name = "make:seeder")]
struct MakeSeeder {
    /// The seeder name, such as `BlogPostsSeeder`.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeSeeder {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = self.name.module();
        let contents = format!(
            "use laravel::db::seeder;

#[seeder]
pub async fn {name}() -> laravel::Result<()> {{
    Ok(())
}}
"
        );

        write(console, SEEDERS, name, "Seeder", &contents)?;
        registration_hint(console, SEEDERS, name, name);
        Ok(())
    }
}

fn registration_hint(console: &mut Console, directory: &str, module: &str, item: &str) {
    console.info(format!(
        "Add `mod {module};` and `pub use {module}::{item};` to `{directory}/mod.rs` (or `{directory}.rs`)."
    ));
}

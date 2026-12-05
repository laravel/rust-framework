//! The `make:model`, `make:middleware`, and `make:seeder` generators.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use crate::ErrorContext as _;
use crate::Result;
use crate::console::{Commands, Console, clap};
use crate::str::Str;

pub(super) fn register(commands: &mut Commands) {
    commands.add::<MakeMiddleware>();
    #[cfg(feature = "database")]
    commands.add::<MakeModel>().add::<MakeSeeder>();
}

/// Rust 2024 strict and reserved keywords, which cannot name a module or function.
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn", "else",
    "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod",
    "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
    "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Check that `value` can name a Rust module and return its snake-case form.
fn module_name(kind: &str, value: &str) -> Result<String> {
    let valid = value.starts_with(|c: char| c.is_ascii_alphabetic())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(crate::error::fail(format!(
            "{kind} name `{value}` must start with a letter and can only have letters, digits, and underscores"
        )));
    }
    let name = value.snake();
    if KEYWORDS.contains(&name.as_str()) {
        return Err(crate::error::fail(format!("{kind} name `{value}` is a Rust keyword")));
    }
    Ok(name)
}

/// Write `contents` to `path` under the base path, refusing to replace a file unless `force`.
fn write_file(path: &str, contents: &str, force: bool) -> Result<()> {
    let file = crate::config().app.base_path.join(path);
    let write = || {
        fs::create_dir_all(file.parent().expect("the path has a directory"))?;
        // Rust rejects a module that exists as both `name.rs` and `name/mod.rs`.
        let directory = file.with_extension("").join("mod.rs");
        if directory.exists() {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                format!("`{}` already exists", relative(&directory)),
            ));
        }
        let mut options = OpenOptions::new();
        if force {
            // Replacing a symlink would write outside the application.
            if fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_symlink()) {
                return Err(std::io::Error::new(ErrorKind::InvalidInput, "the path is a symlink"));
            }
            options.write(true).create(true).truncate(true);
        } else {
            options.write(true).create_new(true);
        }
        options.open(&file)?.write_all(contents.as_bytes())
    };
    write().with_context(|| format!("failed to write `{path}`"))
}

fn relative(path: &Path) -> String {
    path.strip_prefix(&crate::config().app.base_path)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Create a model.
#[cfg(feature = "database")]
#[derive(clap::Parser)]
#[command(name = "make:model")]
struct MakeModel {
    /// The model's name, such as `Post` or `BlogPost`.
    name: String,
    /// Also create a migration for the model's table.
    #[arg(short, long)]
    migration: bool,
    /// Replace the model file if it already exists.
    #[arg(short, long)]
    force: bool,
}

#[cfg(feature = "database")]
#[crate::console::command]
impl MakeModel {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let module = module_name("model", &self.name)?;
        let path = format!("src/models/{module}.rs");
        write_file(&path, &model_stub(&module.studly()), self.force)?;
        console.success(format!("Model created at `{path}`."));

        if self.migration {
            let table = module.plural();
            let stub = crate::db::commands::Stub::Create(table.clone());
            let path = crate::db::commands::write_migration(&format!("create_{table}_table"), &stub)?;
            console.success(format!("Migration created at `{path}`."));
        }

        console.line(format!(
            "Declare it in `src/models/mod.rs` with `mod {module}; pub use {module}::{{{name}, {name}Factory}};`.",
            name = module.studly()
        ));
        Ok(())
    }
}

#[cfg(feature = "database")]
fn model_stub(name: &str) -> String {
    format!(
        "use laravel::model::{{Faker, IntoCreate, create, factory, model}};
use laravel::time::Timestamp;

#[model]
pub struct {name} {{
    pub id: u64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}}

#[factory({name})]
pub struct {name}Factory;

impl {name}Factory {{
    fn definition(_fake: &mut Faker) -> impl IntoCreate<{name}> {{
        create!({name} {{}})
    }}
}}
"
    )
}

/// Create a middleware.
#[derive(clap::Parser)]
#[command(name = "make:middleware")]
struct MakeMiddleware {
    /// The middleware's name, such as `EnsureTokenIsValid`. It becomes a snake-case function.
    name: String,
    /// Replace the middleware file if it already exists.
    #[arg(short, long)]
    force: bool,
}

#[crate::console::command]
impl MakeMiddleware {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let module = module_name("middleware", &self.name)?;
        let path = format!("src/http/middleware/{module}.rs");
        write_file(&path, &middleware_stub(&module), self.force)?;
        console.success(format!("Middleware created at `{path}`."));
        // The macro defines an item named after the function, so re-exporting it would clash with the module.
        console.line(format!(
            "Declare it in `src/http/middleware/mod.rs` with `pub mod {module};`, then register it with \
             `middleware.append({module}::{module})` in `with_middleware`."
        ));
        Ok(())
    }
}

fn middleware_stub(name: &str) -> String {
    format!(
        "use laravel::http::{{Next, middleware}};
use laravel::prelude::*;

#[middleware]
pub async fn {name}(request: Request, next: Next) -> Response {{
    next.run(request).await
}}
"
    )
}

/// Create a seeder.
#[cfg(feature = "database")]
#[derive(clap::Parser)]
#[command(name = "make:seeder")]
struct MakeSeeder {
    /// The seeder's name, such as `Roles`. It becomes a snake-case function that `db:seed` can run.
    name: String,
    /// Replace the seeder file if it already exists.
    #[arg(short, long)]
    force: bool,
}

#[cfg(feature = "database")]
#[crate::console::command]
impl MakeSeeder {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let module = module_name("seeder", &self.name)?;
        let path = format!("database/seeders/{module}.rs");
        write_file(&path, &seeder_stub(&module), self.force)?;
        console.success(format!("Seeder created at `{path}`."));
        console.line(format!(
            "Declare it in `database/seeders/mod.rs` with `mod {module}; pub use {module}::{module};`."
        ));
        Ok(())
    }
}

#[cfg(feature = "database")]
fn seeder_stub(name: &str) -> String {
    format!(
        "use laravel::db::seeder;

#[seeder]
pub async fn {name}() -> laravel::Result<()> {{
    Ok(())
}}
"
    )
}

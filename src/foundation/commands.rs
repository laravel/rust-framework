//! Framework commands registered before package and application commands.

use std::path::{Component, Path, PathBuf};

use super::{Application, ServiceProvider};
use crate::config::Config;
use crate::config::dotenv;
use crate::console::{Commands, Console, clap};
use crate::crypt::Encrypter;
use crate::routing::RouteInfo;

pub(super) struct ConsoleServiceProvider;

impl ServiceProvider for ConsoleServiceProvider {
    fn commands(&self, commands: &mut Commands, _: &Config) {
        commands.add::<Serve>();
        commands.add::<RouteList>();
        commands.add::<WayfinderGenerate>();
        commands.add::<KeyGenerate>();
        commands.add::<List>();
        commands.add::<Help>();
    }
}

/// Serve the application.
#[derive(clap::Parser)]
#[command(name = "serve")]
struct Serve {
    /// The address to listen on (defaults to server configuration).
    #[arg(long)]
    host: Option<String>,
    /// The port to listen on (defaults to server configuration).
    #[arg(long)]
    port: Option<u16>,
}

#[crate::console::command]
impl Serve {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        if console.is_captured() {
            console.error("The serve command requires the application's binary. Use HTTP requests to test the application in-process.")?;
            return Ok(1);
        }
        if app.config().wayfinder.generate && app.config().app.debug {
            generate_route_actions(app, console)?;
        }
        let host = self.host.unwrap_or_else(|| app.config().server.host.clone());
        let port = self.port.unwrap_or(app.config().server.port);
        app.clone()
            .serve_with_output((host.as_str(), port), console)
            .await
            .map_err(|error| anyhow::Error::new(error).context(format!("Failed to serve on {host}:{port}")))?;
        Ok(0)
    }
}

/// List the application's routes.
#[derive(clap::Parser)]
#[command(name = "route:list")]
struct RouteList {
    /// Print the routes as JSON.
    #[arg(long)]
    json: bool,
    /// Only include handlers containing this text.
    #[arg(long)]
    handler: Option<String>,
    /// Only include URIs containing this text.
    #[arg(long)]
    path: Option<String>,
}

#[crate::console::command]
impl RouteList {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<()> {
        route_list(app, &self, console)?;
        Ok(())
    }
}

/// Write TypeScript actions for the application's routes, for the frontend:
/// `resources/js/actions`, with their runtime in `resources/js/wayfinder`.
#[derive(clap::Parser)]
#[command(name = "wayfinder:generate")]
struct WayfinderGenerate {
    /// The directory to write to, relative to the application (defaults to resources/js).
    #[arg(long)]
    path: Option<PathBuf>,
    /// Check that the route actions are up to date, without writing anything.
    #[arg(long)]
    check: bool,
}

#[crate::console::command]
impl WayfinderGenerate {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        let config = app.config();
        let dir = match self.path {
            // Inside the application only: pruning removes files there.
            Some(path)
                if path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)) =>
            {
                config.app.base_path.join(path)
            }
            Some(path) => {
                console.error(format!(
                    "`--path` must be a directory inside the application, such as `resources/js`, not `{}`.",
                    path.display()
                ))?;
                return Ok(1);
            }
            None => config.app.resource_path("js"),
        };
        // A check leaves the learned page types, which aren't committed, alone.
        let output = if self.check {
            crate::wayfinder::render(&app.route_table())
        } else {
            wayfinder(app).map_err(|error| anyhow::Error::new(error).context("Failed to read the page types"))?
        };
        for warning in &output.warnings {
            console.warn(warning)?;
        }

        if self.check {
            let outdated = crate::wayfinder::outdated(&dir, &output)
                .map_err(|error| anyhow::Error::new(error).context("Failed to read the route actions"))?;
            if outdated.is_empty() {
                console.info("The route actions are up to date.")?;
                return Ok(0);
            }
            console.error(format!(
                "The route actions are out of date, so run `wayfinder:generate`: {}",
                outdated
                    .iter()
                    .map(|path| relative(path, &config.app.base_path))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))?;
            return Ok(1);
        }

        crate::wayfinder::write(&dir, &output)
            .map_err(|error| anyhow::Error::new(error).context("Failed to write the route actions"))?;
        console.info(format!(
            "Generated actions for {} handlers in {}.",
            output.actions,
            relative(&dir.join("actions"), &config.app.base_path)
        ))?;
        Ok(0)
    }
}

/// Write the route actions as `serve` starts, so they match the routes
/// being served. A failure is reported without stopping the server.
fn generate_route_actions(app: &Application, console: &mut Console) -> std::io::Result<()> {
    let config = app.config();
    let output = match wayfinder(app) {
        Ok(output) => output,
        Err(error) => return console.warn(format!("The page types couldn't be read: {error}")),
    };
    for warning in &output.warnings {
        console.warn(warning)?;
    }
    match crate::wayfinder::write(&config.app.resource_path("js"), &output) {
        Ok(written) if !written.is_empty() => console.info(format!(
            "Updated the route actions in {}.",
            relative(&config.app.resource_path("js/actions"), &config.app.base_path)
        )),
        Ok(_) => Ok(()),
        Err(error) => console.warn(format!("The route actions couldn't be written: {error}")),
    }
}

/// Everything Wayfinder generates: the route actions, and the types of the
/// pages that have rendered.
#[cfg_attr(
    not(feature = "inertia"),
    expect(clippy::unnecessary_wraps, reason = "reading page types can fail")
)]
fn wayfinder(app: &Application) -> std::io::Result<crate::wayfinder::Output> {
    let routes = app.route_table();
    #[cfg_attr(not(feature = "inertia"), expect(unused_mut, reason = "page types need Inertia"))]
    let mut output = crate::wayfinder::render(&routes);
    #[cfg(feature = "inertia")]
    if let Some(types) = crate::wayfinder::pages::render(app.config(), &routes)? {
        output.files.insert(crate::wayfinder::TYPES.into(), types);
    }
    Ok(output)
}

/// A path relative to the application, for messages.
fn relative(path: &Path, base: &Path) -> String {
    path.strip_prefix(base).unwrap_or(path).display().to_string()
}

/// Set APP_KEY in .env to a new encryption key.
#[derive(clap::Parser)]
#[command(name = "key:generate")]
struct KeyGenerate {
    /// Print the key without changing .env.
    #[arg(long)]
    show: bool,
    /// Replace an existing key, making previously encrypted data unreadable.
    #[arg(long)]
    force: bool,
}

#[crate::console::command]
impl KeyGenerate {
    async fn handle(self, console: &mut Console) -> crate::Result<u8> {
        let key = Encrypter::generate_key(crate::config().app.cipher);
        if self.show {
            console.line(key)?;
            return Ok(0);
        }
        let path = Path::new(".env");
        let contents = read_env_file(path, Path::new(".env.example"))
            .map_err(|error| anyhow::Error::new(error).context("Failed to read .env"))?;
        let contents = match with_key(&contents, &key, self.force) {
            Ok(contents) => contents,
            Err(error) => {
                console.error(error)?;
                return Ok(1);
            }
        };
        std::fs::write(path, contents).map_err(|error| anyhow::Error::new(error).context("Failed to write .env"))?;
        console.info("Application key set successfully.")?;
        Ok(0)
    }
}

/// List the available commands.
#[derive(clap::Parser)]
#[command(name = "list")]
struct List;

#[crate::console::command]
impl List {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        let mut definition = crate::console::commands();
        console.line(definition.render_help().to_string().trim_end())?;
        Ok(())
    }
}

/// Display help for a command.
#[derive(clap::Parser)]
#[command(name = "help")]
struct Help {
    /// The command to describe; omit it to list all commands.
    command: Option<String>,
}

#[crate::console::command]
impl Help {
    async fn handle(self, console: &mut Console) -> crate::Result<u8> {
        let mut definition = crate::console::commands();
        let Some(name) = self.command else {
            console.line(definition.render_help().to_string().trim_end())?;
            return Ok(0);
        };
        match definition.find_subcommand_mut(&name) {
            Some(command) => {
                console.line(command.render_long_help().to_string().trim_end())?;
                Ok(0)
            }
            None => {
                let error = clap::Error::raw(
                    clap::error::ErrorKind::InvalidSubcommand,
                    format!("unrecognized subcommand '{name}'"),
                )
                .format(&mut definition);
                console.error(error.to_string().trim_end())?;
                Ok(2)
            }
        }
    }
}

/// The `.env` file's contents, or the example file's when there's no `.env`
/// yet: a fresh checkout starts from it, as a new PHP Laravel project's
/// Composer scripts copy it.
///
/// Only missing files fall back. Other read failures must not discard the
/// real file's secrets or the example's settings.
fn read_env_file(path: &Path, example: &Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match std::fs::read_to_string(example) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            result => result,
        },
        result => result,
    }
}

/// A `.env` file's contents with `APP_KEY` set to the key, read as the
/// application reads it at startup, so a key written as `export APP_KEY=`
/// or with spaces is found and replaced like any other.
fn with_key(contents: &str, key: &str, force: bool) -> Result<String, String> {
    let vars = dotenv::parse(contents).map_err(|error| format!("Failed to read .env: {error}"))?;

    if dotenv::value(&vars, "APP_KEY").is_some_and(|current| !current.is_empty()) && !force {
        return Err(
            "An application key is already set. Use --force to replace it, which makes existing encrypted data unreadable."
                .to_owned(),
        );
    }

    let line = format!("APP_KEY={key}");
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let contents = if contents.lines().any(|existing| dotenv::assigns(existing, "APP_KEY")) {
        contents
            .lines()
            .map(|existing| {
                if dotenv::assigns(existing, "APP_KEY") {
                    line.as_str()
                } else {
                    existing
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    } else {
        format!("{line}\n{contents}")
    };

    // An assignment inside a multi-line value isn't a line of its own, so
    // check that the key is the one the application will read.
    match dotenv::parse(&contents) {
        Ok(vars) if dotenv::value(&vars, "APP_KEY") == Some(key) => Ok(contents),
        _ => Err("Failed to set the key: write `APP_KEY=` on a line of its own in .env, and try again.".to_owned()),
    }
}

fn route_list(application: &Application, options: &RouteList, console: &mut Console) -> crate::Result<()> {
    let handler = &options.handler;
    let path = &options.path;

    let routes: Vec<&RouteInfo> = application
        .routes()
        .iter()
        .filter(|route| {
            handler
                .as_ref()
                .is_none_or(|handler| route.handler.contains(handler.as_str()))
        })
        .filter(|route| path.as_ref().is_none_or(|path| route.uri.contains(path.as_str())))
        .collect();

    if options.json {
        console.line(serde_json::to_string_pretty(&routes)?)?;
        return Ok(());
    }

    if routes.is_empty() {
        console.line("Your application doesn't have any routes matching the given criteria.")?;
        return Ok(());
    }

    let verbose = console.is_verbose();
    let rows = routes.iter().map(|route| {
        let mut handler = route.handler.clone();
        if verbose {
            for middleware in &route.middleware {
                handler.push_str("\n⇂ ");
                handler.push_str(middleware);
            }
        }
        [
            route.methods.join("|"),
            route.domain.clone().unwrap_or_default(),
            route.uri.clone(),
            handler,
        ]
    });
    console.table(["Method", "Domain", "URI", "Handler"], rows)?;
    console.line(format!("Showing [{}] routes", routes.len()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!("laravel-console-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn keys_are_set_where_theyre_assigned() {
        let contents = with_key("APP_NAME=Laravel\nAPP_KEY=\nAPP_ENV=local\n", "base64:new", false).unwrap();

        assert_eq!(contents, "APP_NAME=Laravel\nAPP_KEY=base64:new\nAPP_ENV=local\n");
    }

    #[test]
    fn keys_are_added_when_missing() {
        assert_eq!(
            with_key("APP_NAME=Laravel\n", "base64:new", false).unwrap(),
            "APP_KEY=base64:new\nAPP_NAME=Laravel\n"
        );
    }

    #[rstest::rstest]
    #[case::plain("APP_KEY=base64:old\n")]
    #[case::exported("export APP_KEY=base64:old\n")]
    #[case::spaced("  APP_KEY = base64:old\n")]
    #[case::quoted("APP_KEY=\"base64:old\"\n")]
    #[case::after_a_byte_order_mark("\u{feff}APP_KEY=base64:old\n")]
    #[case::after_an_empty_one("APP_KEY=base64:old\nAPP_KEY=\n")]
    fn existing_keys_are_only_replaced_by_force(#[case] contents: &str) {
        assert!(with_key(contents, "base64:new", false).is_err());

        let replaced = with_key(contents, "base64:new", true).unwrap();
        let vars = dotenv::parse(&replaced).unwrap();
        assert_eq!(dotenv::value(&vars, "APP_KEY"), Some("base64:new"));
        assert!(!replaced.contains("old"), "{replaced}");
    }

    #[test]
    fn invalid_env_files_are_left_alone() {
        assert!(with_key("APP NAME=Laravel\n", "base64:new", true).is_err());
    }

    #[test]
    fn a_missing_env_file_starts_from_the_example() {
        let directory = directory("missing");
        std::fs::write(directory.join(".env.example"), "APP_NAME=Laravel\n").unwrap();

        let contents = read_env_file(&directory.join(".env"), &directory.join(".env.example")).unwrap();

        assert_eq!(contents, "APP_NAME=Laravel\n");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn an_env_file_that_cant_be_read_is_an_error() {
        let directory = directory("unreadable");
        std::fs::write(directory.join(".env"), b"DB_PASSWORD=secret\n# caf\xe9\n").unwrap();
        std::fs::write(directory.join(".env.example"), "APP_KEY=\n").unwrap();

        let result = read_env_file(&directory.join(".env"), &directory.join(".env.example"));

        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn an_example_file_that_cant_be_read_is_an_error() {
        let directory = directory("unreadable-example");
        std::fs::write(directory.join(".env.example"), b"APP_KEY=\n# caf\xe9\n").unwrap();

        let result = read_env_file(&directory.join(".env"), &directory.join(".env.example"));

        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn missing_env_and_example_files_start_empty() {
        let directory = directory("missing-both");

        let contents = read_env_file(&directory.join(".env"), &directory.join(".env.example")).unwrap();

        assert!(contents.is_empty());
        let _ = std::fs::remove_dir_all(directory);
    }
}

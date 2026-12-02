use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use laravel::Application;
use laravel::config::app::Environment;
use serde_json::{Value, json};

use crate::logs;

const MAX_SCHEMA_TABLES: usize = 200;

/// Transport-independent, read-only diagnostics for the current Laravel application context.
#[derive(Clone, Copy, Debug)]
pub struct Diagnostics;

impl Diagnostics {
    /// Create diagnostics after confirming that the application is local or under test.
    ///
    /// # Errors
    ///
    /// Returns an error when the application is not in the `local` or `testing` environment.
    pub fn new(app: &Application) -> Result<Self> {
        Self::authorize(app)?;
        Ok(Self)
    }

    /// Create diagnostics for the current application context.
    ///
    /// # Errors
    ///
    /// Returns an error when the current application is not in the `local` or `testing`
    /// environment.
    pub fn current() -> Result<Self> {
        authorize_environment(&laravel::config().app.env)?;
        Ok(Self)
    }

    /// Reject access outside explicitly authorized development environments.
    ///
    /// # Errors
    ///
    /// Returns an error when the application is not in the `local` or `testing` environment.
    pub fn authorize(app: &Application) -> Result<()> {
        authorize_environment(&app.config().app.env)
    }

    /// Return application identity and locked Rust package versions without environment secrets.
    ///
    /// # Errors
    ///
    /// Returns an error when an existing `Cargo.lock` cannot be read.
    pub fn application_info(&self) -> Result<Value> {
        let config = laravel::config();
        Ok(json!({
            "name": config.app.name,
            "environment": config.app.env.as_str(),
            "debug": config.app.debug,
            "url": config.app.url,
            "packages": locked_packages(&config.app.base_path.join("Cargo.lock"))?,
        }))
    }

    /// Return the application's registered routes in registration order.
    pub fn routes(&self) -> Value {
        Value::Array(
            laravel::routing::registered()
                .into_iter()
                .map(|route| {
                    json!({
                        "methods": route.methods,
                        "uri": route.uri,
                        "domain": route.domain,
                        "handler": route.handler,
                        "middleware": route.middleware,
                    })
                })
                .collect(),
        )
    }

    /// Return the console commands visible to this application.
    pub async fn commands(&self) -> Value {
        let command = laravel::console::commands();
        let mut entries = command
            .get_subcommands()
            .map(|command| {
                json!({
                    "name": command.get_name(),
                    "description": command.get_about().map(ToString::to_string),
                    "aliases": command.get_all_aliases().collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        entries.sort_unstable_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        Value::Array(entries)
    }

    /// Return the configured database connection names and default connection.
    pub async fn database_connections(&self) -> Value {
        let manager = laravel::db::manager();
        json!({
            "default_connection": manager.default_connection_name(),
            "connections": manager.connection_names(),
        })
    }

    /// Read table, column, index, and foreign-key metadata without returning row data.
    ///
    /// # Errors
    ///
    /// Returns an error for an unknown connection, unavailable database driver, or failed schema
    /// metadata query.
    pub async fn database_schema(
        &self,
        connection_name: Option<&str>,
        filter: Option<&str>,
        summary: bool,
    ) -> Result<Value> {
        let manager = laravel::db::manager();
        let connection_name = connection_name
            .map(str::to_owned)
            .unwrap_or_else(|| manager.default_connection_name());
        let connection = manager
            .connection(&connection_name)
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let filter = filter.map(str::to_ascii_lowercase);
        let tables = connection
            .schema()
            .tables()
            .await
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let selected = tables
            .into_iter()
            .filter(|table| {
                filter
                    .as_ref()
                    .is_none_or(|filter| table.name.to_ascii_lowercase().contains(filter))
            })
            .take(MAX_SCHEMA_TABLES + 1)
            .collect::<Vec<_>>();
        let truncated = selected.len() > MAX_SCHEMA_TABLES;
        let mut output = Vec::new();
        for table in selected.into_iter().take(MAX_SCHEMA_TABLES) {
            let table_name = table.name;
            let qualified_name = format!("{}.{}", table.schema, table_name);
            let columns = connection
                .schema()
                .columns(&qualified_name)
                .await
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            if summary {
                output.push(json!({
                    "name": table_name,
                    "schema": table.schema,
                    "columns": columns.into_iter().map(|column| json!({
                        "name": column.name,
                        "type": column.type_name,
                    })).collect::<Vec<_>>(),
                }));
                continue;
            }
            let indexes = connection
                .schema()
                .indexes(&qualified_name)
                .await
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            let foreign_keys = connection
                .schema()
                .foreign_keys(&qualified_name)
                .await
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            output.push(json!({
                "name": table_name,
                "schema": table.schema,
                "columns": columns.into_iter().map(|column| json!({
                    "name": column.name,
                    "type": column.type_name,
                    "nullable": column.nullable,
                    "default": column.default,
                    "auto_increment": column.auto_increment,
                    "comment": column.comment,
                })).collect::<Vec<_>>(),
                "indexes": indexes.into_iter().map(|index| json!({
                    "name": index.name,
                    "columns": index.columns,
                    "unique": index.unique,
                    "primary": index.primary,
                })).collect::<Vec<_>>(),
                "foreign_keys": foreign_keys.into_iter().map(|key| json!({
                    "name": key.name,
                    "columns": key.columns,
                    "foreign_schema": key.foreign_schema,
                    "foreign_table": key.foreign_table,
                    "foreign_columns": key.foreign_columns,
                    "on_update": format!("{:?}", key.on_update).to_ascii_lowercase(),
                    "on_delete": format!("{:?}", key.on_delete).to_ascii_lowercase(),
                })).collect::<Vec<_>>(),
            }));
        }
        Ok(json!({
            "connection": connection_name,
            "tables": output,
            "truncated": truncated,
        }))
    }

    /// Read bounded recent entries from Laravel's daily log files.
    ///
    /// # Errors
    ///
    /// Returns an error when `count` is outside 1 through 100 or a log file cannot be read.
    pub fn read_log_entries(&self, count: usize) -> Result<Vec<Value>> {
        logs::recent(&self.log_directory(), count, false)
    }

    /// Return the most recent structured error in the bounded log window.
    ///
    /// # Errors
    ///
    /// Returns an error when a log file cannot be read.
    pub fn last_error(&self) -> Result<Option<Value>> {
        Ok(logs::recent(&self.log_directory(), 1, true)?.pop())
    }

    /// Build an absolute URL from the configured application URL and a relative path.
    ///
    /// # Errors
    ///
    /// Returns an error when `path` is absolute or contains line breaks.
    pub fn absolute_url(&self, path: Option<&str>) -> Result<String> {
        let path = path.unwrap_or("/");
        if path.contains("\r") || path.contains("\n") {
            bail!("path must not contain line breaks");
        }
        if path.starts_with("http://") || path.starts_with("https://") {
            bail!("path must be relative to the application URL");
        }
        Ok(format!(
            "{}/{}",
            laravel::config().app.url.trim_end_matches('/'),
            path.trim_start_matches('/')
        ))
    }

    fn log_directory(&self) -> PathBuf {
        let config = laravel::config();
        if config.logging.path.is_absolute() {
            config.logging.path.clone()
        } else {
            config.app.base_path.join(&config.logging.path)
        }
    }
}

fn authorize_environment(environment: &Environment) -> Result<()> {
    match environment {
        Environment::Local | Environment::Testing => Ok(()),
        environment => bail!(
            "Laravel Boost is development-only; APP_ENV is {} instead of local or testing",
            environment.as_str()
        ),
    }
}

fn locked_packages(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let contents = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut packages = Vec::new();
    let mut name = None;
    let mut version = None;
    for line in contents.lines().chain(["[[package]]"]) {
        if line == "[[package]]" {
            if let (Some(name), Some(version)) = (name.take(), version.take()) {
                packages.push(json!({"name": name, "version": version}));
            }
        } else if let Some(value) = quoted_assignment(line, "name") {
            name = Some(value.to_owned());
        } else if let Some(value) = quoted_assignment(line, "version") {
            version = Some(value.to_owned());
        }
    }
    packages.sort_unstable_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    Ok(packages)
}

fn quoted_assignment<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(&format!("{key} = \""))?.strip_suffix('"')
}

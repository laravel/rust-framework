//! `tinker`, an interactive session against the booted application.

use std::io::ErrorKind;

use comfy_table::Cell;

use super::Application;
use crate::console::markup::clean;
use crate::console::{Console, ConsoleInternals as _, PromptError};
use crate::time::ToSpan;
use crate::{Error, Result};

/// Open a session against the booted application.
#[derive(clap::Parser)]
#[command(name = "tinker", visible_alias = "console", alias = "c")]
pub(super) struct Tinker {
    /// Run this statement and exit. Repeat the option to run several, in order.
    #[arg(short = 'e', long = "execute", value_name = "STATEMENT")]
    execute: Vec<String>,
    /// Roll back every change on this connection when the session ends.
    #[cfg(feature = "database")]
    #[arg(short, long)]
    sandbox: bool,
    /// The database connection to use.
    #[cfg(feature = "database")]
    #[arg(long, value_name = "NAME")]
    connection: Option<String>,
    /// Run without asking, including in production.
    #[arg(long)]
    force: bool,
}

#[crate::console::command(long_running)]
impl Tinker {
    /// The session reads from the terminal, so it stays open until the operator leaves.
    async fn handle(self, app: &Application, console: &mut Console) -> Result<u8> {
        if !console.confirm_to_proceed(self.skip_confirmation()).await? {
            return Ok(1);
        }

        let execute = self.execute.clone();
        let mut session = Session::new(&self);
        #[cfg(feature = "database")]
        if session.opens_immediately() {
            session.ensure_open().await?;
        }

        if !execute.is_empty() {
            return run_arguments(&mut session, app, console, &execute).await;
        }
        if console.no_interaction {
            console.error("Pass a statement with `-e`, or run `tinker` in a terminal.");
            return Ok(1);
        }
        if console.is_captured() || console.is_interactive() {
            return prompt(&mut session, app, console).await;
        }

        // `spawn_blocking` keeps the piped script off the async worker. Tokio's stdin needs the
        // `io-std` feature, which this crate does not enable.
        let script = tokio::task::spawn_blocking(|| std::io::read_to_string(std::io::stdin()))
            .await
            .map_err(|error| std::io::Error::other(format!("failed to read stdin: {error}")))??;
        if let Some(code) = feed_script(&mut session, app, console, &script).await? {
            return Ok(code);
        }
        session.finish(console).await?;
        Ok(0)
    }

    /// `--force` skips the production confirmation.
    fn skip_confirmation(&self) -> bool {
        self.force
    }
}

impl Session {
    /// The open connection's dialect. Unknown until a connection is open, and on a build with no
    /// database driver.
    fn sql_dialect(&self) -> SqlDialect {
        #[cfg(feature = "database")]
        if let Some(database) = &self.database {
            let driver = match database {
                OpenDatabase::Connection(connection) => connection.driver(),
                OpenDatabase::Transaction(transaction) => transaction.driver(),
            };
            return SqlDialect::from_driver(driver);
        }
        #[cfg(not(feature = "database"))]
        let _ = self;
        SqlDialect::Unknown
    }
}

const COMMANDS: &[&str] = &[
    ".help",
    ".exit",
    ".quit",
    ".tables",
    ".schema ",
    ".connection ",
    ".config",
    ".cache get ",
    ".cache put ",
    ".cache forget ",
    ".routes",
    ".abort",
];

fn suggestions(input: &str) -> Vec<String> {
    if input.is_empty() || input.starts_with('.') {
        COMMANDS
            .iter()
            .copied()
            .filter(|command| command.starts_with(input))
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    }
}

fn environment() -> String {
    crate::config().app.env.as_str().to_owned()
}

fn greet(console: &mut Console, session: &Session) {
    let env = environment();
    #[cfg(feature = "database")]
    console.info(format!(
        "Laravel {} ({env}). Type SQL or a command. `.help` lists commands.",
        crate::VERSION
    ));
    #[cfg(not(feature = "database"))]
    console.info(format!(
        "Laravel {} ({env}). Type a command. `.help` lists commands.",
        crate::VERSION
    ));
    #[cfg(feature = "database")]
    if session.sandbox {
        let name = session
            .connection
            .clone()
            .unwrap_or_else(|| crate::config().database.default.clone());
        console.warn(format!("Changes on `{name}` roll back when you exit."));
    }
    #[cfg(not(feature = "database"))]
    let _ = session;
}

enum Read {
    Line(String),
    End,
    Cancelled,
}

async fn read_line(console: &mut Console, session: &Session) -> Result<Read> {
    match console.ask(session.prompt()).autocomplete(suggestions).await {
        Ok(line) => Ok(Read::Line(line)),
        Err(PromptError::Cancelled) => Ok(Read::Cancelled),
        Err(PromptError::Io(error)) if error.kind() == ErrorKind::UnexpectedEof => Ok(Read::End),
        Err(error) => Err(error.into()),
    }
}

async fn prompt(session: &mut Session, app: &Application, console: &mut Console) -> Result<u8> {
    greet(console, session);
    loop {
        match read_line(console, session).await? {
            Read::Line(line) => {
                if session.feed(app, console, &line, true).await? == Step::Exit {
                    return close(session, console).await;
                }
            }
            Read::End => return close(session, console).await,
            Read::Cancelled => {
                session.finish(console).await?;
                return Err(PromptError::Cancelled.into());
            }
        }
    }
}

/// Each `-e` argument is its own script: a statement left without `;` runs before the next argument.
async fn run_arguments(
    session: &mut Session,
    app: &Application,
    console: &mut Console,
    arguments: &[String],
) -> Result<u8> {
    for argument in arguments {
        if let Some(code) = feed_script(session, app, console, argument).await? {
            return Ok(code);
        }
    }
    session.finish(console).await?;
    Ok(0)
}

/// Feed `script` one line at a time. `Some` means the session already closed.
async fn feed_script(
    session: &mut Session,
    app: &Application,
    console: &mut Console,
    script: &str,
) -> Result<Option<u8>> {
    for line in script.lines() {
        match session.feed(app, console, line, false).await {
            Ok(Step::Continue) => {}
            Ok(Step::Exit) => {
                close(session, console).await?;
                return Ok(Some(0));
            }
            Err(error) => return Ok(Some(fail_fast(session, console, error).await?)),
        }
    }

    if !session.pending.is_empty() {
        let statement = std::mem::take(&mut session.pending);
        if let Err(error) = session.run_statement(console, &statement).await {
            return Ok(Some(fail_fast(session, console, error).await?));
        }
    }
    Ok(None)
}

async fn close(session: &mut Session, console: &mut Console) -> Result<u8> {
    if !session.pending.is_empty() {
        session.pending.clear();
        console.info("Discarded an unfinished statement.");
    }
    session.finish(console).await?;
    Ok(0)
}

async fn fail_fast(session: &mut Session, console: &mut Console, error: Error) -> Result<u8> {
    if let Err(rollback) = session.finish(console).await {
        return Err(rollback.context(error));
    }
    console.error(clean(&format!("{error:#}")));
    Ok(1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Continue,
    Exit,
}

struct Session {
    pending: String,
    #[cfg(feature = "database")]
    connection: Option<String>,
    #[cfg(feature = "database")]
    sandbox: bool,
    #[cfg(feature = "database")]
    database: Option<OpenDatabase>,
}

#[cfg(feature = "database")]
enum OpenDatabase {
    Connection(crate::db::Connection),
    Transaction(crate::db::Transaction<'static>),
}

impl Session {
    fn new(command: &Tinker) -> Self {
        #[cfg(not(feature = "database"))]
        let _ = command;

        Self {
            pending: String::new(),
            #[cfg(feature = "database")]
            connection: command.connection.clone(),
            #[cfg(feature = "database")]
            sandbox: command.sandbox,
            #[cfg(feature = "database")]
            database: None,
        }
    }

    #[cfg(feature = "database")]
    fn opens_immediately(&self) -> bool {
        self.sandbox || self.connection.is_some()
    }

    /// Cache writes hit the real store, so a sandbox cannot roll them back.
    fn refuses_cache_writes(&self) -> bool {
        #[cfg(not(feature = "database"))]
        let _ = self;
        #[cfg(feature = "database")]
        let refused = self.sandbox;
        #[cfg(not(feature = "database"))]
        let refused = false;
        refused
    }

    fn prompt(&self) -> String {
        if !self.pending.is_empty() {
            return "->".to_owned();
        }
        let env = environment();
        #[cfg(feature = "database")]
        if self.sandbox {
            return format!("{env}*>");
        }
        format!("{env}>")
    }

    async fn feed(&mut self, app: &Application, console: &mut Console, line: &str, interactive: bool) -> Result<Step> {
        match self.feed_line(app, console, line).await {
            Ok(step) => Ok(step),
            Err(error) if interactive => {
                console.error(clean(&format!("{error:#}")));
                Ok(Step::Continue)
            }
            Err(error) => Err(error),
        }
    }

    async fn feed_line(&mut self, app: &Application, console: &mut Console, line: &str) -> Result<Step> {
        let trimmed = line.trim();
        if self.pending.is_empty() {
            if let Some(step) = self.meta(app, console, trimmed).await? {
                return Ok(step);
            }
        } else if is_abort(trimmed) {
            self.pending.clear();
            console.info("Input cancelled.");
            return Ok(Step::Continue);
        } else if is_dot_exit(trimmed) {
            self.pending.clear();
            console.info("Discarded an unfinished statement.");
            return Ok(Step::Exit);
        }

        self.push_line(line);
        let (statements, rest) = split_sql_in(&self.pending, self.sql_dialect());
        self.pending = rest;
        for statement in statements {
            self.run_statement(console, &statement).await?;
        }
        Ok(Step::Continue)
    }

    fn push_line(&mut self, line: &str) {
        if !self.pending.is_empty() {
            self.pending.push('\n');
        }
        self.pending.push_str(line);
    }

    async fn meta(&mut self, app: &Application, console: &mut Console, line: &str) -> Result<Option<Step>> {
        if line.is_empty() {
            return Ok(Some(Step::Continue));
        }
        if is_abort(line) {
            console.info("Nothing to cancel.");
            return Ok(Some(Step::Continue));
        }
        if is_exit(line) {
            return Ok(Some(Step::Exit));
        }
        if is_help(line) {
            print_help(console);
            return Ok(Some(Step::Continue));
        }
        if is_dot_line(line) {
            self.dot(app, console, line).await?;
            return Ok(Some(Step::Continue));
        }
        Ok(None)
    }

    async fn dot(&mut self, app: &Application, console: &mut Console, line: &str) -> Result<()> {
        let body = line.trim().strip_prefix('.').unwrap_or(line);
        let (name, args) = split_first(body);
        match name.to_ascii_lowercase().as_str() {
            "config" => show_config(console, args),
            "cache" => cache_command(console, args, self.refuses_cache_writes()).await,
            "routes" => {
                show_routes(app, console);
                Ok(())
            }
            "tables" => self.show_tables(console).await,
            "schema" => self.show_schema(console, args).await,
            "connection" => self.connection_command(console, args).await,
            "help" | "exit" | "quit" | "abort" => Err(Error::msg(format!("`.{name}` takes no arguments."))),
            _ => Err(Error::msg(format!(
                "Unknown command `.{name}`. `.help` lists commands."
            ))),
        }
    }

    /// Roll back a sandbox transaction. A second call does nothing, so every exit path can call it.
    async fn finish(&mut self, console: &mut Console) -> Result<()> {
        #[cfg(feature = "database")]
        if let Some(OpenDatabase::Transaction(transaction)) = self.database.take() {
            transaction.rollback().await?;
            console.info("Rolled back the sandbox transaction.");
        }
        #[cfg(not(feature = "database"))]
        let _ = console;
        Ok(())
    }

    async fn run_statement(&mut self, console: &mut Console, sql: &str) -> Result<()> {
        #[cfg(feature = "database")]
        {
            return self.execute_sql(console, sql).await;
        }
        #[cfg(not(feature = "database"))]
        {
            let _ = (console, sql);
            Err(database_required())
        }
    }
}

#[cfg(not(feature = "database"))]
fn database_required() -> Error {
    Error::msg("SQL needs a database driver feature such as `database-sqlite`.")
}

fn is_exit(line: &str) -> bool {
    matches!(
        line.trim().to_ascii_lowercase().as_str(),
        ".exit" | ".quit" | "exit" | "quit" | "\\q"
    )
}

fn is_dot_exit(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), ".exit" | ".quit")
}

fn is_abort(line: &str) -> bool {
    let line = line.trim();
    line.eq_ignore_ascii_case(".abort") || line.eq_ignore_ascii_case("\\c")
}

fn is_help(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), ".help" | "help" | "?")
}

fn is_dot_line(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('.') && !line.ends_with(';')
}

fn split_first(line: &str) -> (&str, &str) {
    let line = line.trim();
    match line.find(char::is_whitespace) {
        Some(index) => (&line[..index], line[index..].trim()),
        None => (line, ""),
    }
}

fn print_help(console: &mut Console) {
    let lines = [
        "Commands:",
        "  .help                  Show this list. `help` and `?` do the same.",
        "  .exit, .quit           Leave the session. `exit`, `quit`, and `\\q` do the same.",
        "  .abort                 Discard the statement you're typing. `\\c` does the same.",
        "  .config                Show configuration. `app.key` is `(set)` or `(not set)`.",
        "  .config app.name       Show one value.",
        "  .cache get KEY         Read a value from the default cache store.",
        "  .cache put KEY VALUE   Store the rest of the line as a string for 60 minutes.",
        "  .cache forget KEY      Remove a value.",
        "  .routes                List routes.",
        "  .tables                List tables on the current connection.",
        "  .schema TABLE          List one table's columns.",
        "  .connection            Show the connection name and driver.",
        "  .connection NAME       Use another connection.",
        "End each SQL statement with `;`. `.exit` discards a statement you haven't finished.",
    ];
    for line in lines {
        console.line(line);
    }
}

fn show_config(console: &mut Console, path: &str) -> Result<()> {
    let values = config_values();
    if path.is_empty() {
        let rows = values
            .iter()
            .map(|(key, value)| vec![Cell::new(*key), Cell::new(value)])
            .collect::<Vec<_>>();
        console.listing(vec!["Path", "Value"], rows);
        return Ok(());
    }

    match values.into_iter().find(|(key, _)| *key == path) {
        Some((_, value)) => {
            console.line(value);
            Ok(())
        }
        None => Err(Error::msg(format!("Unknown configuration `{path}`."))),
    }
}

fn config_values() -> Vec<(&'static str, String)> {
    let config = crate::config();
    #[cfg_attr(not(feature = "database"), allow(unused_mut))]
    let mut values = vec![
        ("app.name", config.app.name.clone()),
        ("app.env", config.app.env.as_str().to_owned()),
        ("app.debug", config.app.debug.to_string()),
        ("app.url", config.app.url.clone()),
        ("app.key", key_status(&config.app.key).to_owned()),
        ("app.previous_keys", config.app.previous_keys.len().to_string()),
        ("cache.default", config.cache.default.clone()),
        ("session.driver", session_driver(&config.session.driver)),
        ("queue.default", config.queue.default.clone()),
        ("redis.default", config.redis.default.clone()),
        ("mail.default", config.mail.default.clone()),
        ("filesystems.default", config.filesystems.default.clone()),
        ("broadcasting.default", config.broadcasting.default.clone()),
    ];
    #[cfg(feature = "database")]
    values.push(("database.default", config.database.default.clone()));
    values
}

fn key_status(key: &Option<String>) -> &'static str {
    match key {
        Some(key) if !key.is_empty() => "(set)",
        _ => "(not set)",
    }
}

fn session_driver(driver: &crate::config::session::Driver) -> String {
    use crate::config::session::Driver;

    match driver {
        Driver::File => "file".to_owned(),
        Driver::Database => "database".to_owned(),
        Driver::Redis => "redis".to_owned(),
        Driver::Cookie => "cookie".to_owned(),
        Driver::Memory => "memory".to_owned(),
        Driver::Custom(name) => name.clone(),
    }
}

async fn cache_command(console: &mut Console, args: &str, sandbox: bool) -> Result<()> {
    let (verb, rest) = split_first(args);
    let verb = verb.to_ascii_lowercase();
    if sandbox && matches!(verb.as_str(), "put" | "forget") {
        return Err(Error::msg("cache writes are not rolled back; disabled in --sandbox"));
    }
    match verb.as_str() {
        "get" => cache_get(console, one_key(rest, "get")?).await,
        "forget" => cache_forget(console, one_key(rest, "forget")?).await,
        "put" => {
            let (key, value) = split_first(rest);
            if key.is_empty() || value.is_empty() {
                return Err(Error::msg("Pass a key and a value, such as `.cache put name Taylor`."));
            }
            cache_put(console, key, value).await
        }
        _ => Err(Error::msg("Use `.cache get`, `.cache put`, or `.cache forget`.")),
    }
}

fn one_key<'a>(rest: &'a str, verb: &str) -> Result<&'a str> {
    let (key, extra) = split_first(rest);
    if key.is_empty() || !extra.is_empty() {
        return Err(Error::msg(format!("Pass one key, such as `.cache {verb} name`.")));
    }
    Ok(key)
}

async fn cache_get(console: &mut Console, key: &str) -> Result<()> {
    let value = crate::cache::get::<serde_json::Value>(key).await?;
    console.line(match value {
        None => "(not set)".to_owned(),
        Some(serde_json::Value::String(text)) => text,
        Some(other) => other.to_string(),
    });
    Ok(())
}

async fn cache_put(console: &mut Console, key: &str, value: &str) -> Result<()> {
    crate::cache::put(key, value, 60_i64.minutes()).await?;
    console.info(format!("Stored `{key}` for 60 minutes."));
    Ok(())
}

async fn cache_forget(console: &mut Console, key: &str) -> Result<()> {
    if crate::cache::forget(key).await? {
        console.info(format!("Forgot `{key}`."));
    } else {
        console.info(format!("Nothing stored for `{key}`."));
    }
    Ok(())
}

fn show_routes(app: &Application, console: &mut Console) {
    let routes: Vec<_> = app.routes().iter().collect();
    if routes.is_empty() {
        console.info("No routes found.");
        return;
    }

    let rows = routes
        .iter()
        .map(|route| {
            let handler = if route.handler.contains("{{closure}}") {
                "Closure".to_owned()
            } else {
                route.handler.clone()
            };
            vec![
                Cell::new(route.methods.join("|")),
                Cell::new(&route.uri),
                Cell::new(handler),
            ]
        })
        .collect::<Vec<_>>();
    console.listing(vec!["Method", "URI", "Handler"], rows);
}

impl Session {
    async fn show_tables(&mut self, console: &mut Console) -> Result<()> {
        #[cfg(not(feature = "database"))]
        {
            let _ = console;
            Err(database_required())
        }
        #[cfg(feature = "database")]
        {
            let tables = self.load_tables().await?;
            if tables.is_empty() {
                console.info("No tables found.");
                return Ok(());
            }
            let rows = tables
                .iter()
                .map(|table| vec![Cell::new(&table.name), Cell::new(&table.schema)])
                .collect::<Vec<_>>();
            console.listing(vec!["Table", "Schema"], rows);
            Ok(())
        }
    }

    async fn show_schema(&mut self, console: &mut Console, table: &str) -> Result<()> {
        #[cfg(not(feature = "database"))]
        {
            let _ = console;
            let _ = table;
            Err(database_required())
        }
        #[cfg(feature = "database")]
        {
            if table.is_empty() || table.split_whitespace().nth(1).is_some() {
                return Err(Error::msg("Pass a table name, such as `.schema users`."));
            }
            let columns = self.load_columns(table).await?;
            if columns.is_empty() {
                console.info("No columns found.");
                return Ok(());
            }
            let rows = columns
                .iter()
                .map(|column| {
                    vec![
                        Cell::new(&column.name),
                        Cell::new(&column.type_name),
                        Cell::new(if column.nullable { "yes" } else { "no" }),
                        Cell::new(column.default.as_deref().unwrap_or("")),
                    ]
                })
                .collect::<Vec<_>>();
            console.listing(vec!["Column", "Type", "Nullable", "Default"], rows);
            Ok(())
        }
    }

    async fn connection_command(&mut self, console: &mut Console, args: &str) -> Result<()> {
        #[cfg(not(feature = "database"))]
        {
            let _ = (console, args);
            Err(database_required())
        }
        #[cfg(feature = "database")]
        {
            if args.is_empty() {
                self.ensure_open().await?;
                console.line(self.label());
                return Ok(());
            }
            let (name, extra) = split_first(args);
            if name.is_empty() || !extra.is_empty() {
                return Err(Error::msg("Pass one connection name, such as `.connection reporting`."));
            }
            self.switch_connection(name)?;
            self.ensure_open().await?;
            console.line(self.label());
            Ok(())
        }
    }
}

#[cfg(feature = "database")]
impl Session {
    async fn ensure_open(&mut self) -> Result<()> {
        if self.database.is_some() {
            return Ok(());
        }

        let connection = match &self.connection {
            Some(name) => crate::db::connection(name)?,
            None => crate::db::default_connection()?,
        };
        self.connection = Some(connection.name().to_owned());
        // Each statement checks a connection out of the pool. Holding a leased connection for the
        // session would pin a SQLite `:memory:` database that the next checkout cannot see.
        if self.sandbox {
            // Keep the transaction open so `.schema` sees uncommitted DDL. Dropping it would roll
            // back too, and the console would have nothing to report.
            let transaction = connection.begin().await?;
            self.database = Some(OpenDatabase::Transaction(transaction));
        } else {
            self.database = Some(OpenDatabase::Connection(connection));
        }
        Ok(())
    }

    fn switch_connection(&mut self, name: &str) -> Result<()> {
        if self.sandbox {
            return Err(Error::msg("The sandbox stays on the connection it started with."));
        }
        // Resolve the name before replacing the handle, so a missing connection leaves the current one in place.
        let connection = crate::db::connection(name)?;
        self.connection = Some(connection.name().to_owned());
        self.database = Some(OpenDatabase::Connection(connection));
        Ok(())
    }

    fn label(&self) -> String {
        let name = self.connection.as_deref().unwrap_or("default");
        match &self.database {
            Some(OpenDatabase::Connection(connection)) => {
                format!("{} ({})", connection.name(), connection.driver_name())
            }
            Some(OpenDatabase::Transaction(transaction)) => format!("{name} ({})", transaction.driver()),
            None => name.to_owned(),
        }
    }

    async fn execute_sql(&mut self, console: &mut Console, sql: &str) -> Result<()> {
        let kind = classify_in(sql, self.sql_dialect());
        if kind == StatementKind::Transaction {
            return Err(Error::msg(transaction_message(self.sandbox)));
        }
        if !self.nests_statements().await? {
            return self.run_classified(console, sql, kind).await;
        }

        // Take the outer transaction out so the nested handle can borrow it. Putting it back
        // afterwards keeps `.exit`, Ctrl-C, `-e`, and a closed stdin on the same rollback path.
        let Some(OpenDatabase::Transaction(mut outer)) = self.database.take() else {
            return self.run_classified(console, sql, kind).await;
        };
        let result = run_in_nested(&mut outer, console, sql, kind).await;
        self.database = Some(OpenDatabase::Transaction(outer));
        result
    }

    /// Postgres records a statement error on the handle that ran it and then rejects later
    /// statements. A nested transaction from `begin` carries that failure, and rolling the nested
    /// handle back leaves the sandbox transaction usable.
    ///
    /// SQLite uses the same nesting. MySQL and MariaDB do not: a statement error does not abort
    /// their transaction, and a schema change commits it, which would discard the nested level.
    async fn nests_statements(&mut self) -> Result<bool> {
        if !self.sandbox {
            return Ok(false);
        }
        self.ensure_open().await?;
        Ok(matches!(
            self.database.as_ref(),
            Some(OpenDatabase::Transaction(transaction))
                if matches!(
                    transaction.driver(),
                    crate::db::Driver::Postgres | crate::db::Driver::Sqlite
                )
        ))
    }

    async fn run_classified(&mut self, console: &mut Console, sql: &str, kind: StatementKind) -> Result<()> {
        self.ensure_open().await?;
        match self.database.as_mut() {
            Some(OpenDatabase::Connection(connection)) => {
                run_kind(ActiveDb::Connection(connection), console, sql, kind).await
            }
            Some(OpenDatabase::Transaction(transaction)) => {
                run_kind(ActiveDb::Transaction(transaction), console, sql, kind).await
            }
            None => Err(Error::msg("the database is not open")),
        }
    }

    async fn load_tables(&mut self) -> Result<Vec<crate::db::schema::Table>> {
        self.ensure_open().await?;
        match self.database.as_mut() {
            Some(OpenDatabase::Connection(connection)) => connection.schema().tables().await,
            Some(OpenDatabase::Transaction(transaction)) => transaction.schema().tables().await,
            None => Err(Error::msg("the database is not open")),
        }
    }

    async fn load_columns(&mut self, table: &str) -> Result<Vec<crate::db::schema::Column>> {
        self.ensure_open().await?;
        match self.database.as_mut() {
            Some(OpenDatabase::Connection(connection)) => connection.schema().columns(table).await,
            Some(OpenDatabase::Transaction(transaction)) => transaction.schema().columns(table).await,
            None => Err(Error::msg("the database is not open")),
        }
    }
}

#[cfg(feature = "database")]
enum ActiveDb<'a, 't> {
    Connection(&'a mut crate::db::Connection),
    Transaction(&'a mut crate::db::Transaction<'t>),
}

/// Run one statement on a nested transaction and commit it, or roll that level back after an error.
///
/// User-typed `savepoint` SQL never reaches here. `classify` refuses it first.
#[cfg(feature = "database")]
async fn run_in_nested(
    outer: &mut crate::db::Transaction<'static>,
    console: &mut Console,
    sql: &str,
    kind: StatementKind,
) -> Result<()> {
    let mut nested = outer.begin().await?;
    let result = run_kind(ActiveDb::Transaction(&mut nested), console, sql, kind).await;
    match &result {
        Ok(()) => nested.commit().await?,
        Err(error) => {
            if let Err(rollback) = nested.rollback().await {
                return Err(rollback.context(error));
            }
        }
    }
    result
}

#[cfg(feature = "database")]
async fn run_kind(db: ActiveDb<'_, '_>, console: &mut Console, sql: &str, kind: StatementKind) -> Result<()> {
    match kind {
        StatementKind::Transaction => Err(Error::msg(transaction_message(true))),
        StatementKind::Query => show_select(db, console, sql).await,
        StatementKind::Returning => {
            let rows = returning(db, sql).await?;
            let truncated = rows.len() > ROW_LIMIT;
            show_rows(console, &rows[..rows.len().min(ROW_LIMIT)], truncated);
            Ok(())
        }
        StatementKind::Done => {
            statement(db, sql).await?;
            console.info("Done.");
            Ok(())
        }
        StatementKind::Affected => {
            let result = statement(db, sql).await?;
            console.info(affected(result.rows_affected()));
            Ok(())
        }
    }
}

/// Read at most 101 rows and stop. The user's SQL is sent unchanged.
///
/// `Query::cursor` streams from SQLite and MySQL, and from PostgreSQL outside a transaction.
/// Dropping it asks the driver to stop. Inside a transaction, which is what `--sandbox` holds,
/// PostgreSQL's cursor fetches 1,000 rows per batch, so that first batch is larger than this cap.
/// `insert_returning_all` still collects every returned row.
#[cfg(feature = "database")]
async fn show_select(db: ActiveDb<'_, '_>, console: &mut Console, sql: &str) -> Result<()> {
    let sql = sql.to_owned();
    let (rows, truncated) = match db {
        ActiveDb::Connection(connection) => take_limited(connection.query(trusted_sql(&sql)).cursor()).await?,
        ActiveDb::Transaction(transaction) => take_limited(transaction.query(trusted_sql(&sql)).cursor()).await?,
    };
    show_rows(console, &rows, truncated);
    Ok(())
}

#[cfg(feature = "database")]
async fn returning(db: ActiveDb<'_, '_>, sql: &str) -> Result<Vec<crate::db::Row>> {
    let sql = trusted_sql(sql);
    match db {
        ActiveDb::Connection(connection) => connection.query(sql).insert_returning_all().await,
        ActiveDb::Transaction(transaction) => transaction.query(sql).insert_returning_all().await,
    }
}

#[cfg(feature = "database")]
async fn statement(db: ActiveDb<'_, '_>, sql: &str) -> Result<crate::db::QueryResult> {
    let sql = trusted_sql(sql);
    match db {
        ActiveDb::Connection(connection) => connection.query(sql).statement().await,
        ActiveDb::Transaction(transaction) => transaction.query(sql).statement().await,
    }
}

#[cfg(feature = "database")]
fn trusted_sql(sql: &str) -> crate::db::AssertSqlSafe<String> {
    // The operator typed this SQL. That is the same trust a database shell gives them.
    // `AssertSqlSafe` must not wrap SQL that arrived on an HTTP request.
    crate::db::AssertSqlSafe(sql.to_owned())
}

#[cfg(feature = "database")]
fn transaction_message(sandbox: bool) -> &'static str {
    if sandbox {
        "Transaction statements stay out of the sandbox. This session rolls back when you exit."
    } else {
        "Each statement runs on its own. Use `tinker --sandbox` to roll the session back when you exit."
    }
}

#[cfg(feature = "database")]
fn affected(count: u64) -> String {
    match count {
        1 => "1 row affected.".to_owned(),
        _ => format!("{count} rows affected."),
    }
}

#[cfg(feature = "database")]
const ROW_LIMIT: usize = 100;

/// Pull one row past the display cap so a longer result is visible without counting it.
#[cfg(feature = "database")]
async fn take_limited(
    mut cursor: impl crate::stream::Stream<Item = Result<crate::db::Row>> + Unpin,
) -> Result<(Vec<crate::db::Row>, bool)> {
    use crate::stream::TryStreamExt;

    let mut rows = Vec::new();
    while rows.len() <= ROW_LIMIT {
        match cursor.try_next().await? {
            Some(row) => rows.push(row),
            None => return Ok((rows, false)),
        }
    }
    rows.truncate(ROW_LIMIT);
    Ok((rows, true))
}

#[cfg(feature = "database")]
fn show_rows(console: &mut Console, rows: &[crate::db::Row], truncated: bool) {
    if rows.is_empty() {
        console.info("0 rows.");
        return;
    }

    let headers: Vec<String> = rows[0].column_names().iter().map(|name| (*name).to_owned()).collect();
    let width = rows[0].len();
    let body = rows
        .iter()
        .map(|row| {
            (0..width)
                .map(|index| Cell::new(format_cell(row, index)))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
    console.listing(header_refs, body);
    if truncated {
        console.info("(more than 100 rows)");
        console.warn(format!("Showing the first {ROW_LIMIT} rows. Add LIMIT to fetch fewer."));
    } else {
        console.info(row_count(rows.len()));
    }
}

#[cfg(feature = "database")]
fn row_count(count: usize) -> String {
    match count {
        1 => "(1 row)".to_owned(),
        _ => format!("({count} rows)"),
    }
}

#[cfg(feature = "database")]
fn format_cell(row: &crate::db::Row, index: usize) -> String {
    // NULL of any column type decodes as `Ok(None)` before the inner type is tried.
    match row.try_get::<Option<String>>(index) {
        Ok(None) => return "NULL".to_owned(),
        Ok(Some(text)) => return clip(&text),
        Err(_) => {}
    }

    // SQLite stores booleans as integers and accepts any nonzero integer as `true`, so an integer
    // column is read before `bool`. `select 1` then prints `1`.
    if let Some(text) = try_cell::<i64>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<f64>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<bool>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::numeric::Decimal>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::time::Timestamp>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::time::civil::DateTime>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::time::civil::Date>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::time::civil::Time>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<uuid::Uuid>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<crate::str::Ulid>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<std::net::IpAddr>(row, index) {
        return text;
    }
    if let Some(text) = try_cell::<serde_json::Value>(row, index) {
        return text;
    }
    match row.try_get::<Vec<u8>>(index) {
        Ok(bytes) if bytes.len() <= 32 => clip(&hex::encode(bytes)),
        Ok(bytes) => format!("<{} bytes>", bytes.len()),
        Err(_) => "<unknown>".to_owned(),
    }
}

#[cfg(feature = "database")]
fn try_cell<T>(row: &crate::db::Row, index: usize) -> Option<String>
where
    T: crate::db::Decode + std::fmt::Display,
{
    row.try_get::<T>(index).ok().map(|value| clip(&value.to_string()))
}

#[cfg(feature = "database")]
fn clip(text: &str) -> String {
    const WIDTH: usize = 120;

    if text.chars().count() <= WIDTH {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(WIDTH - 1).collect();
    clipped.push('…');
    clipped
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatementKind {
    Query,
    Returning,
    Done,
    Affected,
    Transaction,
}

#[cfg_attr(not(test), allow(dead_code))]
fn classify(sql: &str) -> StatementKind {
    classify_in(sql, SqlDialect::Unknown)
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn classify_in(sql: &str, dialect: SqlDialect) -> StatementKind {
    if is_transaction(sql, dialect) {
        return StatementKind::Transaction;
    }

    // A `with` query is whatever follows the CTE list. `replace` is a write only as
    // `replace into`; `replace(...)` is the string function.
    let statement = main_statement(sql, dialect);
    let leading = statement.keyword.as_str();
    let reads = matches!(leading, "select" | "explain" | "show" | "pragma" | "values" | "table");
    if reads {
        return StatementKind::Query;
    }
    let write = matches!(leading, "insert" | "update" | "delete") || statement.replace_into;
    if statement.returning && write {
        return StatementKind::Returning;
    }
    if matches!(
        leading,
        "create"
            | "alter"
            | "drop"
            | "truncate"
            | "comment"
            | "grant"
            | "revoke"
            | "analyze"
            | "vacuum"
            | "reindex"
            | "attach"
            | "detach"
    ) {
        return StatementKind::Done;
    }
    StatementKind::Affected
}

/// The statement that remains after a leading `with` clause.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
struct MainStatement {
    keyword: String,
    /// `replace into`, rather than the `replace` function.
    replace_into: bool,
    /// `returning` on this statement, outside the CTE list and nested queries.
    returning: bool,
}

/// The verb of the statement that runs, after any CTE list.
///
/// Parentheses, keywords, and words inside string literals, quoted identifiers, and comments stay
/// out of the walk, so a CTE body cannot decide the statement. Leading whitespace and comments are
/// already discarded. Any number of opening parentheses before the verb are skipped too, so
/// `(select 1)` is still a query.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn main_statement(sql: &str, dialect: SqlDialect) -> MainStatement {
    let tokens = statement_tokens(sql, dialect.hash_hides_transactions());
    let mut index = 0;
    while matches!(tokens.get(index), Some(Tok::Open)) {
        index += 1;
    }
    if word(&tokens, index) == Some("with") {
        index = after_cte_list(&tokens, index + 1);
    }
    while index < tokens.len() && word(&tokens, index).is_none() {
        index += 1;
    }
    MainStatement {
        keyword: word(&tokens, index).unwrap_or("").to_owned(),
        replace_into: word(&tokens, index) == Some("replace") && followed_by_into(&tokens, index),
        returning: has_returning(&tokens, index),
    }
}

/// The index of the first token after `with [recursive] name [(columns)] as [not] materialized (body)
/// [search ... set col] [cycle ... set col using col], ...`.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn after_cte_list(tokens: &[Tok], mut index: usize) -> usize {
    if word(tokens, index) == Some("recursive") {
        index += 1;
    }
    loop {
        if word(tokens, index).is_some() {
            index += 1;
        }
        if matches!(tokens.get(index), Some(Tok::Open)) {
            index = skip_parens(tokens, index);
        }
        if word(tokens, index) == Some("as") {
            index += 1;
        }
        if word(tokens, index) == Some("not") {
            index += 1;
        }
        if word(tokens, index) == Some("materialized") {
            index += 1;
        }
        if matches!(tokens.get(index), Some(Tok::Open)) {
            index = skip_parens(tokens, index);
        }
        // `search ... set ord` and `cycle ... set is_cycle using path` belong to the CTE.
        // Their `set` is not the main statement.
        index = skip_search_and_cycle(tokens, index);
        if matches!(tokens.get(index), Some(Tok::Comma)) {
            index += 1;
            continue;
        }
        break;
    }
    index
}

/// Skip Postgres `search` and `cycle` clauses that follow a CTE body.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn skip_search_and_cycle(tokens: &[Tok], mut index: usize) -> usize {
    loop {
        match word(tokens, index) {
            Some("search") => index = skip_marked_clause(tokens, index, false),
            Some("cycle") => index = skip_marked_clause(tokens, index, true),
            _ => return index,
        }
    }
}

/// Skip from `search` or `cycle` through the column named after `set`, and through `using` for `cycle`.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn skip_marked_clause(tokens: &[Tok], mut index: usize, cycle: bool) -> usize {
    index += 1;
    while index < tokens.len() {
        match &tokens[index] {
            Tok::Word(word) if word == "set" => {
                index += 1;
                break;
            }
            Tok::Word(_) | Tok::Comma | Tok::Open | Tok::Close => index += 1,
        }
    }
    index = skip_name(tokens, index);
    if !cycle {
        return index;
    }
    if word(tokens, index) == Some("to") {
        index += 1;
        if let Some(name) = word(tokens, index)
            && name != "default"
            && name != "using"
        {
            index += 1;
        }
    }
    if word(tokens, index) == Some("default") {
        index += 1;
        if word(tokens, index).is_some_and(|name| name != "using") {
            index += 1;
        }
    }
    if word(tokens, index) == Some("using") {
        index += 1;
        index = skip_name(tokens, index);
    }
    index
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn skip_name(tokens: &[Tok], index: usize) -> usize {
    if word(tokens, index).is_some() {
        index + 1
    } else {
        index
    }
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn skip_parens(tokens: &[Tok], start: usize) -> usize {
    let mut depth = 0_i32;
    let mut index = start;
    while index < tokens.len() {
        match &tokens[index] {
            Tok::Open => depth += 1,
            Tok::Close => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return index;
                }
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    index
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn followed_by_into(tokens: &[Tok], verb: usize) -> bool {
    let mut depth = 0_i32;
    for token in tokens.iter().skip(verb + 1) {
        match token {
            Tok::Open => depth += 1,
            Tok::Close if depth > 0 => depth -= 1,
            Tok::Word(word) => return depth == 0 && word == "into",
            Tok::Close | Tok::Comma => {}
        }
    }
    false
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn has_returning(tokens: &[Tok], verb: usize) -> bool {
    let mut depth = 0_i32;
    for token in tokens.iter().skip(verb) {
        match token {
            Tok::Open => depth += 1,
            Tok::Close if depth > 0 => depth -= 1,
            Tok::Word(word) if depth == 0 && word == "returning" => return true,
            Tok::Word(_) | Tok::Close | Tok::Comma => {}
        }
    }
    false
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn word(tokens: &[Tok], index: usize) -> Option<&str> {
    match tokens.get(index) {
        Some(Tok::Word(word)) => Some(word),
        _ => None,
    }
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
enum Tok {
    Word(String),
    Open,
    Close,
    Comma,
}

/// Words and parentheses outside string literals, quoted identifiers, and comments.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn statement_tokens(sql: &str, hash_line_comments: bool) -> Vec<Tok> {
    let mut walk = Walk::new(sql, hash_line_comments);
    let mut tokens = Vec::new();
    let mut word = String::new();
    while let Some(item) = walk.next_significant() {
        match item {
            Significant::Char(ch) if is_word_continue(ch, &word) => word.push(ch.to_ascii_lowercase()),
            Significant::Char(ch) => {
                push_word(&mut word, &mut tokens);
                match ch {
                    '(' => tokens.push(Tok::Open),
                    ')' => tokens.push(Tok::Close),
                    ',' => tokens.push(Tok::Comma),
                    _ => {}
                }
            }
            Significant::Semi(_) => push_word(&mut word, &mut tokens),
        }
    }
    push_word(&mut word, &mut tokens);
    tokens
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn push_word(word: &mut String, tokens: &mut Vec<Tok>) {
    if word.is_empty() {
        return;
    }
    tokens.push(Tok::Word(std::mem::take(word)));
}

/// True when any statement begins, ends, or leaves the session transaction.
///
/// Comments, case, and whitespace are ignored, and every statement in a multi-statement string is
/// checked. `abort` is PostgreSQL's `rollback`. `prepare transaction`, `commit prepared`, and
/// `rollback prepared` are two-phase commit. A leading `xa` is MySQL XA. `lock tables` and
/// `unlock tables` commit a MySQL session implicitly. Only a `set` that starts
/// `set transaction`, `set session transaction`, `set local transaction`,
/// `set session characteristics as transaction` changes transaction state. Any assignment whose
/// target is `autocommit`, `@@autocommit`, `@@session.autocommit`, `@@local.autocommit`,
/// `session autocommit`, or `local autocommit` does too, including one later in the list.
/// A later word `transaction`, such as `set search_path to transaction`, stays allowed.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn is_transaction(sql: &str, dialect: SqlDialect) -> bool {
    // Splitting never treats `#` as a comment unless the connection is MySQL or MariaDB, so a
    // Postgres `#>>` still ends at the semicolon. The word scan fails closed when the dialect is
    // unknown and still hides a `commit` written after a MySQL `#` comment.
    let (done, rest) = split_sql_in(sql, dialect);
    let mut pieces = done;
    if !rest.is_empty() {
        pieces.push(rest);
    }
    if pieces.is_empty() {
        pieces.push(sql.to_owned());
    }
    let hash_comments = dialect.hash_hides_transactions();
    pieces.iter().any(|statement| {
        let found = words(statement, hash_comments);
        let leading = found.depth0.first().map(String::as_str).unwrap_or("");
        transaction_words(leading, &found.depth0)
            || (leading == "set" && set_assigns_autocommit(statement, hash_comments))
    })
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn transaction_words(leading: &str, depth0: &[String]) -> bool {
    if matches!(
        leading,
        "begin" | "commit" | "rollback" | "savepoint" | "release" | "end" | "abort" | "xa"
    ) {
        return true;
    }
    let next = depth0.get(1).map(String::as_str);
    match leading {
        "start" | "prepare" => next == Some("transaction"),
        "lock" | "unlock" => next == Some("tables"),
        "set" => is_transaction_set(depth0),
        _ => false,
    }
}

/// True when `set` starts with a transaction-mode clause, such as `set transaction`.
///
/// `autocommit` assignments are checked separately, one variable at a time.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn is_transaction_set(depth0: &[String]) -> bool {
    const FORMS: &[&[&str]] = &[
        &["set", "transaction"],
        &["set", "session", "transaction"],
        &["set", "local", "transaction"],
        &["set", "session", "characteristics", "as", "transaction"],
    ];
    FORMS.iter().any(|form| {
        depth0.len() >= form.len()
            && depth0
                .iter()
                .zip(*form)
                .all(|(word, expected)| word.as_str() == *expected)
    })
}

/// True when any top-level assignment in a `set` statement changes `autocommit`.
///
/// Commas inside parentheses, strings, and quoted identifiers stay inside one assignment.
/// Targets match case-insensitively, and backticks around a name are ignored.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn set_assigns_autocommit(sql: &str, hash_line_comments: bool) -> bool {
    let mut walk = Walk::new(sql, hash_line_comments).keep_quoted_idents();
    let mut word = String::new();
    let mut seen_set = false;
    let mut depth = 0_i32;
    let mut in_ident = false;
    let mut reading_target = true;
    let mut target = String::new();
    let mut refused = false;

    while let Some(item) = walk.next_significant() {
        let Significant::Char(ch) = item else {
            continue;
        };
        if !seen_set {
            if is_word_continue(ch, &word) {
                word.push(ch.to_ascii_lowercase());
                continue;
            }
            if word != "set" {
                word.clear();
                continue;
            }
            seen_set = true;
            word.clear();
            if ch.is_whitespace() {
                continue;
            }
        }
        if ch == '`' {
            in_ident = !in_ident;
            if reading_target {
                target.push(ch);
            }
            continue;
        }
        if in_ident {
            if reading_target {
                target.push(ch);
            }
            continue;
        }
        match ch {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                if reading_target && is_autocommit_target(&target) {
                    refused = true;
                }
                target.clear();
                reading_target = true;
            }
            '=' if depth == 0 && reading_target => {
                if is_autocommit_target(&target) {
                    refused = true;
                }
                target.clear();
                reading_target = false;
            }
            _ if reading_target => target.push(ch),
            _ => {}
        }
    }
    if seen_set && reading_target && is_autocommit_target(&target) {
        refused = true;
    }
    refused
}

/// `autocommit`, `@@autocommit`, `@@session.autocommit`, `@@local.autocommit`,
/// `session autocommit`, or `local autocommit`.
#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn is_autocommit_target(raw: &str) -> bool {
    let mut target = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch == '`' {
            continue;
        }
        if ch.is_whitespace() {
            pending_space = !target.is_empty();
            continue;
        }
        if ch == '.' || ch == '@' {
            pending_space = false;
        } else if pending_space {
            target.push(' ');
            pending_space = false;
        }
        target.push(ch.to_ascii_lowercase());
    }
    matches!(
        target.as_str(),
        "autocommit"
            | "@@autocommit"
            | "@@session.autocommit"
            | "@@local.autocommit"
            | "session autocommit"
            | "local autocommit"
    )
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
struct Words {
    depth0: Vec<String>,
    all: Vec<String>,
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn words(sql: &str, hash_line_comments: bool) -> Words {
    let mut walk = Walk::new(sql, hash_line_comments);
    let mut depth = 0_i32;
    let mut word = String::new();
    let mut word_depth = 0_i32;
    let mut found = Words {
        depth0: Vec::new(),
        all: Vec::new(),
    };

    while let Some(item) = walk.next_significant() {
        match item {
            Significant::Char(ch) if is_word_continue(ch, &word) => {
                if word.is_empty() {
                    word_depth = depth;
                }
                word.push(ch.to_ascii_lowercase());
            }
            Significant::Char(ch) => {
                finish_word(&mut word, word_depth, &mut found);
                match ch {
                    '(' => depth += 1,
                    ')' if depth > 0 => depth -= 1,
                    _ => {}
                }
            }
            Significant::Semi(_) => finish_word(&mut word, word_depth, &mut found),
        }
    }
    finish_word(&mut word, word_depth, &mut found);
    found
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn is_word_continue(ch: char, word: &str) -> bool {
    if word.is_empty() {
        ch.is_ascii_alphabetic() || ch == '_'
    } else {
        ch.is_ascii_alphanumeric() || ch == '_'
    }
}

#[cfg_attr(not(feature = "database"), allow(dead_code))]
fn finish_word(word: &mut String, depth: i32, found: &mut Words) {
    if word.is_empty() {
        return;
    }
    let word = std::mem::take(word);
    if depth == 0 {
        found.depth0.push(word.clone());
    }
    found.all.push(word);
}

/// A finished statement, and the text that still has no terminating semicolon.
#[cfg_attr(not(test), allow(dead_code))]
fn split_sql(input: &str) -> (Vec<String>, String) {
    split_sql_in(input, SqlDialect::Unknown)
}

fn split_sql_in(input: &str, dialect: SqlDialect) -> (Vec<String>, String) {
    let hash_comments = dialect.hash_splits_statements();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut walk = Walk::new(input, hash_comments);
    while let Some(item) = walk.next_significant() {
        let Significant::Semi(at) = item else {
            continue;
        };
        let statement = input[start..=at].trim();
        if has_code(statement, hash_comments) {
            statements.push(statement.to_owned());
        }
        start = at + 1;
    }

    let rest = input[start..].trim();
    let remainder = if has_code(rest, hash_comments) {
        rest.to_owned()
    } else {
        String::new()
    };
    (statements, remainder)
}

fn has_code(sql: &str, hash_line_comments: bool) -> bool {
    let mut walk = Walk::new(sql, hash_line_comments);
    while let Some(item) = walk.next_significant() {
        match item {
            Significant::Char(ch) if !ch.is_whitespace() => return true,
            Significant::Char(_) | Significant::Semi(_) => {}
        }
    }
    false
}

enum Significant {
    Char(char),
    Semi(usize),
}

enum Mode {
    Normal,
    LineComment,
    BlockComment,
    Quote(char),
    Dollar(String),
}

/// Which database's SQL the walker is reading.
///
/// `#` is a line comment on MySQL and MariaDB, and an operator on PostgreSQL and SQLite.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqlDialect {
    #[cfg_attr(not(any(test, feature = "database")), allow(dead_code))]
    Postgres,
    #[cfg_attr(not(any(test, feature = "database")), allow(dead_code))]
    Sqlite,
    #[cfg_attr(not(any(test, feature = "database")), allow(dead_code))]
    Mysql,
    /// No connection yet, or a build with no database driver.
    Unknown,
}

impl SqlDialect {
    #[cfg(feature = "database")]
    fn from_driver(driver: crate::db::Driver) -> Self {
        match driver {
            crate::db::Driver::Postgres => Self::Postgres,
            crate::db::Driver::Sqlite => Self::Sqlite,
            crate::db::Driver::MySql | crate::db::Driver::MariaDb => Self::Mysql,
        }
    }

    /// Statement boundaries. Unknown leaves `#` alone so `a #>> b;` still ends at the semicolon.
    fn hash_splits_statements(self) -> bool {
        matches!(self, Self::Mysql)
    }

    /// Transaction scan. Unknown fails closed and treats `#` as a MySQL line comment.
    fn hash_hides_transactions(self) -> bool {
        !matches!(self, Self::Postgres | Self::Sqlite)
    }
}

struct Walk<'a> {
    input: &'a str,
    index: usize,
    mode: Mode,
    /// `#` through the end of the line is a comment. PostgreSQL and SQLite leave it as an operator.
    hash_line_comments: bool,
    /// Backtick-quoted names are code, so `` `autocommit` `` can be recognized. Other walks hide them.
    emit_quoted_idents: bool,
}

impl<'a> Walk<'a> {
    fn new(input: &'a str, hash_line_comments: bool) -> Self {
        Self {
            input,
            index: 0,
            mode: Mode::Normal,
            hash_line_comments,
            emit_quoted_idents: false,
        }
    }

    fn keep_quoted_idents(mut self) -> Self {
        self.emit_quoted_idents = true;
        self
    }

    fn next_significant(&mut self) -> Option<Significant> {
        loop {
            if self.index >= self.input.len() {
                return None;
            }
            if self.skip_closer() {
                continue;
            }
            let (at, ch) = self.bump()?;
            if let Some(item) = self.on_char(at, ch) {
                return Some(item);
            }
        }
    }

    fn skip_closer(&mut self) -> bool {
        match &self.mode {
            Mode::Dollar(closer) if self.input[self.index..].starts_with(closer) => {
                let len = closer.len();
                self.index += len;
                self.mode = Mode::Normal;
                true
            }
            Mode::BlockComment if self.input[self.index..].starts_with("*/") => {
                self.index += 2;
                self.mode = Mode::Normal;
                true
            }
            _ => false,
        }
    }

    fn bump(&mut self) -> Option<(usize, char)> {
        let ch = self.input[self.index..].chars().next()?;
        let at = self.index;
        self.index += ch.len_utf8();
        Some((at, ch))
    }

    fn on_char(&mut self, at: usize, ch: char) -> Option<Significant> {
        match self.mode {
            Mode::LineComment => {
                if ch == '\n' {
                    self.mode = Mode::Normal;
                }
                None
            }
            Mode::BlockComment | Mode::Dollar(_) => None,
            Mode::Quote(quote) => {
                let ident = quote == '`' && self.emit_quoted_idents;
                if ch == quote {
                    if self.input[self.index..].starts_with(quote) {
                        self.index += quote.len_utf8();
                        if ident {
                            return Some(Significant::Char('`'));
                        }
                    } else {
                        self.mode = Mode::Normal;
                        if ident {
                            return Some(Significant::Char('`'));
                        }
                    }
                } else if ident {
                    return Some(Significant::Char(ch));
                }
                None
            }
            Mode::Normal => self.normal(at, ch),
        }
    }

    fn normal(&mut self, at: usize, ch: char) -> Option<Significant> {
        match ch {
            ';' => Some(Significant::Semi(at)),
            '`' if self.emit_quoted_idents => {
                self.mode = Mode::Quote('`');
                Some(Significant::Char('`'))
            }
            '\'' | '"' | '`' => {
                self.mode = Mode::Quote(ch);
                None
            }
            '-' if self.input[self.index..].starts_with('-') => {
                self.index += 1;
                self.mode = Mode::LineComment;
                None
            }
            // `#` comments to the end of the line on MySQL and MariaDB. PostgreSQL uses it in
            // `#>>`, `#>`, `#-`, and bitwise XOR, so those backends keep the character.
            '#' if self.hash_line_comments => {
                self.mode = Mode::LineComment;
                None
            }
            '/' if self.input[self.index..].starts_with('*') => {
                self.index += 1;
                // `/*! ... */`, `/*!50000 ... */`, `/*M! ... */`, and `/*M!100100 ... */` are
                // executed, not discarded. Keep the inner text as code. A 5- or 6-digit version
                // after the marker is not part of that code. A space, as in `/* M! ... */`, stays
                // an ordinary comment.
                if self.executable_comment_marker() {
                    None
                } else {
                    self.mode = Mode::BlockComment;
                    None
                }
            }
            '$' => {
                if let Some(closer) = dollar_opener(self.input, at) {
                    self.index = at + closer.len();
                    self.mode = Mode::Dollar(closer);
                    None
                } else {
                    Some(Significant::Char('$'))
                }
            }
            other => Some(Significant::Char(other)),
        }
    }

    /// `/*!` and MariaDB's `/*M!`, each with an optional 5- or 6-digit version. The marker is consumed.
    fn executable_comment_marker(&mut self) -> bool {
        let rest = &self.input[self.index..];
        let bytes = rest.as_bytes();
        let marker = if bytes.first() == Some(&b'!') {
            1
        } else if bytes.len() >= 2 && bytes[1] == b'!' && matches!(bytes[0], b'M' | b'm') {
            2
        } else {
            return false;
        };
        self.index += marker;
        self.index += mysql_version_len(&self.input[self.index..]);
        true
    }
}

/// How many leading bytes are a MySQL conditional-comment version, 5 or 6 digits, or none.
fn mysql_version_len(rest: &str) -> usize {
    let digits = rest.bytes().take(6).take_while(u8::is_ascii_digit).count();
    if digits >= 5 { digits } else { 0 }
}

/// The opening `$tag$` or `$$` at `index`, when the text starts a PostgreSQL dollar quote.
fn dollar_opener(input: &str, index: usize) -> Option<String> {
    let rest = input.get(index..)?;
    let rest = rest.strip_prefix('$')?;
    if rest.starts_with('$') {
        return Some("$$".to_owned());
    }

    let tag_len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    if tag_len == 0 || !rest[tag_len..].starts_with('$') {
        return None;
    }
    Some(format!("${}$", &rest[..tag_len]))
}

#[cfg(test)]
mod tests {
    use super::{SqlDialect, StatementKind, classify, classify_in, split_sql, split_sql_in};

    #[test]
    fn split_sql_separates_finished_statements_and_keeps_the_remainder() {
        let (done, rest) = split_sql("select 1; select 2");
        assert_eq!(done, vec!["select 1;"]);
        assert_eq!(rest, "select 2");
    }

    #[test]
    fn split_sql_keeps_a_semicolon_inside_a_string() {
        let (done, rest) = split_sql("select ';'; select 2;");
        assert_eq!(done, vec!["select ';';", "select 2;"]);
        assert!(rest.is_empty());
    }

    #[test]
    fn split_sql_ignores_a_semicolon_in_comments_and_dollar_quotes() {
        let (done, rest) = split_sql("select 1; -- comment;\nselect 2 /* ; */;");
        assert_eq!(done.len(), 2, "{done:?}");
        assert_eq!(done[0], "select 1;");
        assert!(done[1].contains("select 2"), "{done:?}");
        assert!(rest.is_empty());

        let (done, rest) = split_sql("select $$;$$;");
        assert_eq!(done, vec!["select $$;$$;"]);
        assert!(rest.is_empty());

        let (done, rest) = split_sql("select $tag$;$tag$;");
        assert_eq!(done, vec!["select $tag$;$tag$;"]);
        assert!(rest.is_empty());
    }

    #[test]
    fn split_sql_drops_empty_and_comment_only_pieces() {
        let (done, rest) = split_sql("  ; -- only\n; /* ; */");
        assert!(done.is_empty());
        assert!(rest.is_empty());
        assert_eq!(split_sql(""), (Vec::new(), String::new()));
    }

    #[test]
    fn split_sql_does_not_treat_a_backslash_as_an_escape() {
        let (done, rest) = split_sql("select '\\'; select 2;");
        assert_eq!(done.len(), 2, "{done:?} rest={rest:?}");
        assert!(rest.is_empty());
    }

    #[test]
    fn classify_reads_writes_and_transaction_control() {
        assert_eq!(classify("select 1"), StatementKind::Query);
        assert_eq!(classify("with x as (select 1) select * from x"), StatementKind::Query);
        assert_eq!(classify("select 'insert' as verb"), StatementKind::Query);
        assert_eq!(classify("insert into posts values (1)"), StatementKind::Affected);
        assert_eq!(
            classify("update posts set title = 'returning' where id = 1"),
            StatementKind::Affected
        );
        assert_eq!(
            classify("insert into posts (title) values ('a') returning id"),
            StatementKind::Returning
        );
        assert_eq!(
            classify("with written as (insert into posts (title) values ('a') returning id) select * from written"),
            StatementKind::Query
        );
        assert_eq!(classify("create table posts (id integer)"), StatementKind::Done);
        assert_eq!(classify("commit"), StatementKind::Transaction);
        assert_eq!(classify("START TRANSACTION"), StatementKind::Transaction);
        assert_eq!(classify("start"), StatementKind::Affected);
        assert_eq!(classify("/* note */ select 1"), StatementKind::Query);
    }

    #[test]
    fn with_statements_follow_the_main_keyword_and_replace_into_is_a_write() {
        assert_eq!(
            classify("with x as (select 'abc' as a) select replace(a,'a','z') from x"),
            StatementKind::Query
        );
        assert_eq!(
            classify("with x as (select (1 + (2)) as n) select n from x"),
            StatementKind::Query
        );
        assert_eq!(
            classify("with x as (select 'delete' as verb) select verb from x"),
            StatementKind::Query
        );
        assert_eq!(
            classify("with src as (select 1 as id) insert into posts (id) select id from src returning id"),
            StatementKind::Returning
        );
        assert_eq!(
            classify("with src as (select 1 as id) update posts set title = 'a' where id = src.id returning id"),
            StatementKind::Returning
        );
        assert_eq!(
            classify("with src as (select 1 as id) delete from posts where id = src.id returning id"),
            StatementKind::Returning
        );
        assert_eq!(classify("replace into t values (1)"), StatementKind::Affected);
    }

    #[test]
    fn recursive_search_and_cycle_clauses_stay_inside_the_cte() {
        assert_eq!(
            classify("with recursive t as (select 1 as id) search breadth first by id set ord select * from t"),
            StatementKind::Query
        );
        assert_eq!(
            classify("with recursive t as (select 1 as id) cycle id set is_cycle using path select * from t"),
            StatementKind::Query
        );
        assert_eq!(
            classify("with x as (select 1 as id) update posts set title = 'a' where id = x.id"),
            StatementKind::Affected
        );
    }

    #[test]
    fn autocommit_assignments_are_refused_anywhere_in_the_list() {
        let refused = [
            "set names utf8mb4, autocommit = 1",
            "set sql_mode='', autocommit=1",
            "set @x=1, @@autocommit=1",
            "set @@local.autocommit=1",
            "set `autocommit` = 1",
        ];
        for sql in refused {
            assert_eq!(classify(sql), StatementKind::Transaction, "{sql}");
        }

        let allowed = [
            "set names utf8mb4, sql_mode=''",
            "set @a = 'x, autocommit=1'",
            "set search_path to transaction",
            "set application_name = 'autocommit'",
        ];
        for sql in allowed {
            assert_ne!(classify(sql), StatementKind::Transaction, "{sql}");
        }
    }

    #[test]
    fn only_transaction_setting_forms_are_refused() {
        let refused = [
            "set transaction",
            "set session transaction",
            "set local transaction",
            "set session characteristics as transaction",
            "set autocommit",
            "set @@autocommit",
            "set session autocommit",
            "set @@session.autocommit",
        ];
        for sql in refused {
            let mixed = mixed_case(sql);
            assert_eq!(classify(&mixed), StatementKind::Transaction, "{mixed}");
            let commented = format!("/* lead */ {mixed}");
            assert_eq!(classify(&commented), StatementKind::Transaction, "{commented}");
        }

        for sql in ["set search_path to transaction", "set application_name = 'transaction'"] {
            assert_ne!(classify(sql), StatementKind::Transaction, "{sql}");
        }
    }

    #[test]
    fn postgres_hash_operators_are_not_comments() {
        let (done, rest) = split_sql_in("select a #>> '{x}' from t; select 2;", SqlDialect::Postgres);
        assert_eq!(done.len(), 2, "{done:?} rest={rest:?}");
        assert!(done[0].contains("#>>"), "{done:?}");
        assert!(done[1].contains("select 2"), "{done:?}");
        assert!(rest.is_empty());

        for sql in [
            "select a #> '{x}' from t; select 2;",
            "select a #- '{x}' from t; select 2;",
            "select 1 # 2; select 2;",
        ] {
            let (done, rest) = split_sql_in(sql, SqlDialect::Postgres);
            assert_eq!(done.len(), 2, "{sql}: {done:?} rest={rest:?}");
            assert!(rest.is_empty(), "{sql}");
            assert_ne!(
                classify_in(sql, SqlDialect::Postgres),
                StatementKind::Transaction,
                "{sql}"
            );
            assert_ne!(
                classify_in(sql, SqlDialect::Sqlite),
                StatementKind::Transaction,
                "{sql}"
            );
        }
    }

    #[test]
    fn mysql_hash_comments_hide_a_commit_and_leave_a_string_alone() {
        assert_eq!(
            classify_in("# x\ncommit", SqlDialect::Mysql),
            StatementKind::Transaction
        );
        assert_ne!(classify_in("select '#'", SqlDialect::Mysql), StatementKind::Transaction);
    }

    #[test]
    fn mysql_executable_comments_and_hash_comments_do_not_hide_transaction_control() {
        let refused = [
            "/*! commit */",
            "/*!50000 set autocommit=1 */",
            "/*!40101 commit */",
            "# x\ncommit",
        ];
        for sql in refused {
            assert_eq!(classify(sql), StatementKind::Transaction, "{sql:?}");
        }

        let allowed = ["select '#'", "select '/*! commit */'"];
        for sql in allowed {
            assert_ne!(classify(sql), StatementKind::Transaction, "{sql:?}");
        }
    }

    #[test]
    fn mariadb_executable_comments_do_not_hide_transaction_control() {
        for sql in ["/*M! commit */", "/*M!100100 set autocommit=1 */"] {
            assert_eq!(classify(sql), StatementKind::Transaction, "{sql:?}");
        }
        assert_ne!(classify("select '/*M! commit */'"), StatementKind::Transaction);
        assert_ne!(classify("/* M! commit */"), StatementKind::Transaction);
        assert_eq!(classify("select 1 /* M! commit */"), StatementKind::Query);
    }

    #[test]
    fn a_parenthesized_select_returns_rows() {
        assert_eq!(classify("(select 1) union (select 2)"), StatementKind::Query);
        assert_eq!(classify("((select 1))"), StatementKind::Query);
        assert_eq!(classify("/* c */ (select 1)"), StatementKind::Query);
    }

    #[test]
    fn transaction_control_is_refused_in_any_case_position_and_comment() {
        let refused = [
            "begin",
            "begin work",
            "commit",
            "commit work",
            "rollback",
            "rollback work",
            "  rollback   to   savepoint   s  ",
            "start transaction",
            "end",
            "end transaction",
            "savepoint s",
            "release savepoint s",
            "abort",
            "abort work",
            "prepare transaction 'x'",
            "commit prepared 'x'",
            "rollback prepared 'x'",
            "xa start 'x'",
            "xa end 'x'",
            "xa prepare 'x'",
            "xa commit 'x'",
            "xa rollback 'x'",
            "xa recover",
            "lock tables posts read",
            "unlock tables",
            "set autocommit = 0",
            "set session autocommit = 0",
            "set @@autocommit = 1",
            "set @@session.autocommit = 1",
            "set session characteristics as transaction isolation level serializable",
            "set transaction isolation level read committed",
        ];

        for sql in refused {
            for form in [sql.to_ascii_lowercase(), sql.to_ascii_uppercase(), mixed_case(sql)] {
                assert_eq!(classify(&form), StatementKind::Transaction, "{form}");
                let commented = format!("/* lead */ {form}");
                assert_eq!(classify(&commented), StatementKind::Transaction, "{commented}");
                let second = format!("select 1; {form}");
                assert_eq!(classify(&second), StatementKind::Transaction, "{second}");
            }
        }

        let allowed = [
            "select 'abort'",
            "select 'commit prepared'",
            "select 'xa start'",
            "set search_path to public",
            "set timezone to 'UTC'",
            "prepare note as select 1",
            "lock table posts",
            "start",
            "select abort()",
            "select 1; select 'abort'",
            "select 1; set search_path to public",
        ];
        for sql in allowed {
            assert_ne!(classify(sql), StatementKind::Transaction, "{sql}");
        }
    }

    fn mixed_case(sql: &str) -> String {
        let mut upper = false;
        sql.chars()
            .map(|ch| {
                if !ch.is_ascii_alphabetic() {
                    return ch;
                }
                upper = !upper;
                if upper {
                    ch.to_ascii_uppercase()
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect()
    }
}

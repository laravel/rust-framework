//! Write commands for jobs you run from a terminal or a scheduler, such as a nightly import or a
//! one-off cleanup.
//!
//! [`macro@command`] turns an async function or a clap struct into a [`Command`], which you register
//! in [`Commands`]. [`Console`] writes output, prompts for input, shows progress, and traps
//! signals while the command runs. The
//! [console guide](https://github.com/laravel/rust-framework/blob/1.x/docs/console.md) covers
//! each of these.
//!
//! ```
//! use laravel::console::{Console, clap};
//! use laravel::container::Inject;
//!
//! struct Greetings;
//!
//! /// Greet someone by name.
//! #[derive(clap::Parser)]
//! #[command(name = "greet")]
//! struct Greet {
//!     /// The person to greet.
//!     name: String,
//! }
//!
//! #[laravel::console::command]
//! impl Greet {
//!     async fn handle(self, console: &mut Console, _greetings: Inject<Greetings>) -> laravel::Result<()> {
//!         console.info(format!("Hello, {}!", self.name));
//!         Ok(())
//!     }
//! }
//!
//! let app = laravel::Application::configure()
//!     .replace_env(laravel::config::Env::default())
//!     .with_services(|services| { services.instance(Greetings); })
//!     .with_commands(|commands, _| { commands.add::<Greet>(); })
//!     .create();
//!
//! laravel::testing::__run(async {
//!     use laravel::testing::MakesConsoleRequests;
//!     app.command("greet Taylor").await.assert_successful().assert_error_output_contains("Hello, Taylor!");
//! });
//! ```
//!
//! A command that returns `()` or `Ok(())` exits with status `0`, and one that returns a `u8`
//! exits with that status. An error or a panic prints its message and causes, joined with `: `, to
//! stderr, goes to the application's exception reporting, and exits with status `1`. The built-in
//! `stdout` and `stderr` log channels skip an error that the console already printed. Invalid
//! arguments exit with status `2`, and a returned [`PromptError::Cancelled`] exits with status `130`.
//! When nothing reads the output, as in `route:list | head`, the command ends quietly with status
//! `141`, as `SIGPIPE` would.
//!
//! With `--json`, an empty listing, such as `route:list --json`, writes `[]` to stdout. Without it,
//! an empty listing writes a message to stderr and nothing to stdout.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write;
use std::sync::OnceLock;

use futures_util::future::BoxFuture;
use indexmap::IndexMap;
use tracing::Instrument;

use crate::Application;
use crate::context::Context;
use crate::error::Result;
use crate::exceptions::panic::catch_quietly;

mod arguments;
pub(crate) mod color;
pub(crate) mod markup;
mod output;
mod progress;
mod prompt;
pub(crate) mod signals;
pub(crate) mod theme;
mod verbosity;

pub(crate) use arguments::is_global_option;
use color::Colors;
pub use markup::escape_markup;
pub use output::Console;
pub(crate) use output::OutputClosed;
pub use progress::{Progress, ProgressGroup, ProgressUpdate};
pub(crate) use prompt::{Answer, ChoiceAnswer, ExpectedPrompt};
pub use prompt::{Choice, ChoicePrompt, MultiselectPrompt, PasswordPrompt, Prompt, PromptError, Suggest};
pub(crate) use signals::trap_stop;
pub use signals::{Signal, Signals};
use theme::Tone;
pub use verbosity::Verbosity;

/// Argument definitions and derives, re-exported so commands need no direct clap dependency.
pub use clap;

/// Turn an async function into a command, or implement [`Command`] from a command struct's
/// async `handle` method.
///
/// On a function, the attribute takes the command's name, then any of clap's `#[command(..)]`
/// options, such as `visible_alias = "mail"` or `hide = true`. The function's doc comment is the
/// command's description. Its arguments are the command line, with their doc comments as help
/// and clap's `#[arg(..)]` options. The exceptions are one `&mut Console`, one `&Application`, and
/// any `Inject<T>` services and `Section<T>` config sections, which Laravel resolves when the
/// command runs. Command functions in the `app` crate are [discovered](Commands::discover).
///
/// ```
/// use laravel::console::{Console, command};
///
/// /// Greet someone by name.
/// #[command("greet", visible_alias = "hello")]
/// async fn greet(
///     /// The person to greet.
///     name: String,
///     /// Shout the greeting.
///     #[arg(long)]
///     loud: bool,
///     console: &mut Console,
/// ) -> laravel::Result<()> {
///     let greeting = format!("Hello, {name}!");
///     console.line(if loud { greeting.to_uppercase() } else { greeting });
///
///     Ok(())
/// }
///
/// # fn main() {
/// let app = laravel::Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .with_commands(|commands, _| { commands.add::<greet>(); })
///     .create();
///
/// laravel::testing::__run(async {
///     use laravel::testing::MakesConsoleRequests;
///     app.command("hello Taylor --loud").await.assert_successful().assert_output_contains("HELLO, TAYLOR!");
/// });
/// # }
/// ```
///
/// On an impl, the struct derives `clap::Parser` and names itself with `#[command(name = ..)]`.
/// Its `handle` method consumes `self` and takes the same dependencies in any order. Either form
/// returns `()`, `u8`, `laravel::Result<()>` or `laravel::Result<u8>`. See the
/// [module example](self). The attribute doesn't support generic functions, impls, or methods.
/// Declare a command function at the top level of a module, not inside another function.
///
/// `long_running` marks a command that runs until something stops it, as a server or a worker
/// does. The command then runs without a `command` span, so no span stays open for the life of
/// the process. On an impl, `long_running` is the only argument the attribute takes.
///
/// ```
/// use laravel::console::command;
///
/// /// Fetch new posts from every feed until stopped.
/// #[command("feeds:watch", long_running)]
/// async fn watch_feeds() {
///     std::future::pending::<()>().await;
/// }
/// # fn main() {}
/// ```
///
/// ```compile_fail
/// use laravel::console::clap;
/// #[derive(clap::Parser)]
/// struct Invalid;
/// #[laravel::console::command]
/// impl Invalid {
///     async fn handle(&self) {}
/// }
/// ```
///
/// ```compile_fail
/// use laravel::console::clap;
/// #[derive(clap::Parser)]
/// struct Invalid;
/// #[laravel::console::command]
/// impl Invalid {
///     async fn handle(self, request: laravel::http::Request) {}
/// }
/// ```
pub use laravel_rust_macros::command;

/// A discovered command, which [`Commands::discover`] registers for its crate.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub definition: fn() -> clap::Command,
    pub register: fn(&mut Commands),
}
inventory::collect!(__Registration);

/// A command that parses its arguments with clap, usually implemented by [`macro@command`].
///
/// Its clap definition supplies the name, description, arguments, and options. Every run boots
/// the application and gets a fresh application context.
pub trait Command: clap::Parser + Send + 'static {
    /// Whether the command runs until something stops it, as a server or a worker does.
    ///
    /// A long-running command has no `command` span, so no span stays open for the life of the
    /// process. [`macro@command`] sets this constant from its `long_running` option.
    const LONG_RUNNING: bool = false;

    /// Run the command and return its exit status.
    ///
    /// # Errors
    ///
    /// An error fails the command. The console prints it to stderr, reports it through the
    /// application's exception handler, and exits with status `1`.
    fn handle(self, app: &Application, console: &mut Console) -> impl Future<Output = Result<u8>> + Send;
}

/// The current application's console definition, with every registered command.
///
/// Returns a copy, so changing it doesn't change the registered commands. The copy includes the
/// global options and help. During a command, its binary name is the one the command was run
/// with. In HTTP handlers and application scopes, the binary name is `app`.
///
/// ```
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # laravel::testing::__run(app.scope(async || {
/// let definition = laravel::console::commands();
/// assert!(definition.find_subcommand("route:list").is_some());
/// # }));
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, or [`Application::scope`].
#[track_caller]
#[must_use]
pub fn commands() -> clap::Command {
    let context = Context::expect("laravel::console::commands()");
    let mut definition = context
        .local::<Running>()
        .definition
        .get()
        .cloned()
        .unwrap_or_else(|| context.part::<Commands>().definition());
    definition.build();

    definition
}

/// The command a context runs: its console definition, with the binary name it was run with, and
/// its span.
#[derive(Default)]
struct Running {
    definition: OnceLock<clap::Command>,
    span: OnceLock<tracing::Span>,
}

/// The span of the command `context` runs, or a disabled span when it runs none or the command is
/// long-running.
pub(crate) fn command_span(context: &Context) -> tracing::Span {
    context
        .local::<Running>()
        .span
        .get()
        .cloned()
        .unwrap_or_else(tracing::Span::none)
}

/// What a command function or a command struct's `handle` method may return.
///
/// `()` and `Ok(())` exit with status `0`, and a `u8` exits with that status. Only
/// [`laravel::Result`](crate::Result) is supported, so `?` converts other errors into
/// [`laravel::Error`](crate::Error).
///
/// ```compile_fail
/// use laravel::console::clap;
/// #[derive(clap::Parser)]
/// struct Invalid;
/// #[laravel::console::command]
/// impl Invalid {
///     async fn handle(self) -> std::io::Result<()> { Ok(()) }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a command result",
    label = "return `()`, `u8`, `laravel::Result<()>` or `laravel::Result<u8>`",
    note = "`?` converts other errors into `laravel::Error`"
)]
pub trait CommandResult: sealed::Result {
    /// Normalize a handler's return value into a numeric exit status.
    #[doc(hidden)]
    fn into_result(self) -> Result<u8>;
}

impl CommandResult for () {
    fn into_result(self) -> Result<u8> {
        Ok(0)
    }
}

impl CommandResult for u8 {
    fn into_result(self) -> Result<u8> {
        Ok(self)
    }
}

impl CommandResult for Result<()> {
    fn into_result(self) -> Result<u8> {
        self.map(|()| 0)
    }
}

impl CommandResult for Result<u8> {
    fn into_result(self) -> Result<u8> {
        self
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for u8 {}
    impl Result for crate::Result<()> {}
    impl Result for crate::Result<u8> {}
}

type Run = for<'a> fn(clap::ArgMatches, &'a Application, &'a mut Console) -> BoxFuture<'a, Result<u8>>;

struct Registered {
    definition: clap::Command,
    long_running: bool,
    run: Run,
}

/// The commands that service providers and the application register.
///
/// Registration runs after configuration is final, before services boot. Registering a name
/// again replaces the earlier command.
#[derive(Default)]
pub struct Commands {
    registered: IndexMap<String, Registered>,
    discovered_crates: HashSet<String>,
    conflicts: Vec<String>,
}

impl std::fmt::Debug for Commands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.registered.keys()).finish()
    }
}

impl Commands {
    /// Register a command by type, replacing any command with the same name.
    ///
    /// ```
    /// use laravel::console::{Commands, clap};
    /// #[derive(clap::Parser)]
    /// #[command(name = "inspire")]
    /// struct Inspire;
    /// #[laravel::console::command]
    /// impl Inspire { async fn handle(self) {} }
    /// let mut commands = Commands::default();
    /// commands.add::<Inspire>();
    /// ```
    pub fn add<C: Command>(&mut self) -> &mut Self {
        let definition = C::command();
        self.registered.insert(
            definition.get_name().to_owned(),
            Registered {
                definition,
                long_running: C::LONG_RUNNING,
                run: |matches, app, console| {
                    Box::pin(async move {
                        let command = C::from_arg_matches(&matches)?;
                        Command::handle(command, app, console).await
                    })
                },
            },
        );

        self
    }

    /// Register every command function that [`macro@command`] marks in a crate.
    ///
    /// Register command structs with [`add`](Self::add). Applications discover the `app` crate
    /// automatically, before their `with_commands` callbacks, so the callbacks can still replace
    /// or add commands. Packages opt in with
    /// [`Registrar::discover`](crate::container::Registrar::discover). Discovering a crate twice
    /// does nothing. Two command functions in one crate with the same name stop the application
    /// from starting.
    ///
    /// ```
    /// use laravel::console::Commands;
    ///
    /// let mut commands = Commands::default();
    /// commands.discover(env!("CARGO_CRATE_NAME"));
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if !self.discovered_crates.insert(crate_name.to_owned()) {
            return self;
        }

        let mut commands: Vec<_> = inventory::iter::<__Registration>
            .into_iter()
            .filter(|command| command.crate_name == crate_name)
            .collect();
        commands.sort_unstable_by_key(|command| (command.name)());

        let mut names = HashMap::new();
        for command in commands {
            let name = (command.definition)().get_name().to_owned();
            if let Some(previous) = names.insert(name.clone(), (command.name)()) {
                self.conflicts.push(format!(
                    "command `{name}` is registered by both `{previous}` and `{}`",
                    (command.name)()
                ));
            }
            (command.register)(self);
        }

        self
    }

    pub(crate) fn definition(&self) -> clap::Command {
        let colors = Colors::stdout();
        let heading = clap::builder::styling::Style::new().bold();
        let styles = clap::builder::Styles::styled()
            .header(heading)
            .usage(heading)
            .literal(Tone::Accent.clap(colors))
            .placeholder(Tone::Muted.clap(colors))
            .valid(Tone::Accent.clap(colors))
            .invalid(Tone::Warning.clap(colors))
            .error(Tone::Error.clap(colors));

        clap::Command::new("app")
            .display_name("Laravel for Rust")
            .version(crate::VERSION)
            .styles(styles)
            .help_template(format!(
                "{{name}} {{version}}\n\n{{usage-heading}} {{usage}}\n\n{heading}Options:{heading:#}\n{{options}}{{after-help}}"
            ))
            .after_help(self.listing())
            .disable_help_subcommand(true)
            .subcommand_required(true)
            .args(arguments::global_options())
            .subcommands(self.registered.values().map(|command| command.definition.clone()))
    }

    fn listing(&self) -> clap::builder::StyledStr {
        let mut commands: Vec<_> = self
            .registered
            .values()
            .map(|command| &command.definition)
            .filter(|command| !command.is_hide_set())
            .collect();
        commands.sort_by_key(|command| {
            let name = command.get_name();
            (name.split_once(':').map_or("", |(namespace, _)| namespace), name)
        });

        let width = commands
            .iter()
            .map(|command| command.get_name().len())
            .max()
            .unwrap_or(0)
            // Line descriptions up with the global options above, whose widest is `-n, --no-interaction`...
            .max("-n, --no-interaction".len());
        let heading = clap::builder::styling::Style::new().bold();
        let literal = Tone::Accent.clap(Colors::stdout());
        let mut listing = format!("{heading}Commands:{heading:#}\n");
        let mut previous_namespace = "";

        for command in commands {
            let name = command.get_name();
            let namespace = name.split_once(':').map_or("", |(namespace, _)| namespace);
            if namespace != previous_namespace {
                let _ = writeln!(listing, "\n{heading} {namespace}{heading:#}");
                previous_namespace = namespace;
            }

            let _ = write!(listing, "  {literal}{name:width$}{literal:#}  ");
            if let Some(about) = command.get_about().or_else(|| command.get_long_about()) {
                let _ = write!(listing, "{}", about.ansi());
            }
            let aliases: Vec<_> = command.get_visible_aliases().collect();
            if !aliases.is_empty() {
                let _ = write!(listing, " [aliases: {}]", aliases.join(", "));
            }
            listing.push('\n');
        }

        listing.into()
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if let Some(conflict) = self.conflicts.first() {
            return Err(conflict.clone());
        }

        let mut names = HashMap::new();

        for command in self.registered.values() {
            arguments::validate_global_options(&command.definition)?;
            let owner = command.definition.get_name();

            for name in std::iter::once(owner).chain(command.definition.get_all_aliases()) {
                if let Some(previous) = names.insert(name, owner) {
                    return Err(format!(
                        "command `{name}` is registered by both `{previous}` and `{owner}`"
                    ));
                }
            }
        }

        // Clap reports an invalid definition by panicking.
        for command in self.registered.values() {
            let name = command.definition.get_name();
            catch_quietly(|| command.definition.clone().debug_assert())
                .map_err(|reason| format!("command `{name}` is invalid: {reason}"))?;
        }

        catch_quietly(|| self.definition().debug_assert())
    }

    pub(crate) async fn run(
        &self,
        app: &Application,
        program: OsString,
        arguments: Vec<OsString>,
        console: &mut Console,
    ) -> Result<u8> {
        let definition = self.definition();
        let mut root = arguments::with_local_verbosity(definition.clone());
        let input: Vec<_> = std::iter::once(program).chain(arguments).collect();
        let parsed = root.try_get_matches_from_mut(&input).and_then(|matches| {
            if matches.get_flag("quiet") && verbosity::verbose_count(&matches) > 0 {
                Err(arguments::quiet_with_verbose(&root))
            } else {
                Ok(matches)
            }
        });
        let mut matches = match parsed {
            Ok(matches) => matches,
            Err(error) => {
                let bin_name = root.get_bin_name().unwrap_or("app");
                return Ok(arguments::render_parse_error(
                    error,
                    &definition,
                    bin_name,
                    &input,
                    console,
                ));
            }
        };

        console.set_verbosity(Verbosity::from_matches(&matches));

        if matches.get_flag("no-interaction") {
            console.disable_interaction();
        }

        let (name, matches) = matches.remove_subcommand().expect("a subcommand is required");
        let registered = &self.registered[&name];
        let mut definition = definition.bin_name(root.get_bin_name().unwrap_or("app"));
        definition.build();

        let context = Context::expect("console command execution");
        let running = context.local::<Running>();
        let _ = running.definition.set(definition);

        if !registered.long_running {
            let _ = running.span.set(tracing::info_span!(
                target: crate::foundation::telemetry::COMMAND_TARGET,
                "command",
                command = %name,
                otel.name = %name,
                otel.status_code = tracing::field::Empty,
                process.exit.code = tracing::field::Empty,
            ));
        }

        signals::SignalScope::new(console)
            .run((registered.run)(matches, app, console))
            .instrument(command_span(&context))
            .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundation::StartupError;
    use crate::testing::MakesConsoleRequests;

    /// Say which registration ran.
    #[command("discovered:probe")]
    async fn probe(console: &mut Console) -> Result<()> {
        console.line("discovered");
        Ok(())
    }

    #[derive(clap::Parser)]
    #[command(name = "discovered:probe")]
    struct Replacement;

    #[command]
    impl Replacement {
        async fn handle(self, console: &mut Console) -> Result<()> {
            console.line("application");
            Ok(())
        }
    }

    inventory::submit! {
        __Registration {
            crate_name: "app",
            name: || "app::probe",
            definition: || <probe as clap::CommandFactory>::command(),
            register: |commands| { commands.add::<probe>(); },
        }
    }

    #[tokio::test]
    async fn app_commands_are_discovered_before_application_callbacks() {
        let discovered = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .create();
        discovered
            .command("discovered:probe")
            .await
            .assert_successful()
            .assert_output_contains("discovered");

        let replaced = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_commands(|commands, _| {
                commands.add::<Replacement>();
            })
            .create();
        replaced
            .command("discovered:probe")
            .await
            .assert_successful()
            .assert_output_contains("application");
    }

    inventory::submit! {
        __Registration {
            crate_name: "conflicting_package",
            name: || "conflicting_package::first",
            definition: || <probe as clap::CommandFactory>::command(),
            register: |commands| { commands.add::<probe>(); },
        }
    }
    inventory::submit! {
        __Registration {
            crate_name: "conflicting_package",
            name: || "conflicting_package::second",
            definition: || <Replacement as clap::CommandFactory>::command(),
            register: |commands| { commands.add::<Replacement>(); },
        }
    }

    #[test]
    fn two_discovered_commands_with_one_name_stop_the_application() {
        let error = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_commands(|commands, _| {
                commands.discover("conflicting_package").discover("conflicting_package");
            })
            .try_create()
            .unwrap_err();

        assert_eq!(
            error,
            StartupError::Commands(
                "command `discovered:probe` is registered by both `conflicting_package::first` and `conflicting_package::second`"
                    .to_owned()
            )
        );
    }
}

//! Typed console commands, registered with the application or a service provider.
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

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write;
use std::panic::AssertUnwindSafe;

use futures_util::future::BoxFuture;
use indexmap::IndexMap;
use tracing::Instrument;

use crate::Application;
use crate::config::Section;
use crate::container::{self, Inject};
use crate::context::Context;
use crate::error::Result;

pub(crate) mod markup;
mod output;
mod progress;
mod prompt;
pub(crate) mod signals;
mod verbosity;

pub use markup::escape_markup;
pub use output::Console;
pub(crate) use output::OutputClosed;
pub use progress::{Progress, ProgressGroup, ProgressUpdate};
pub(crate) use prompt::{Answer, ChoiceAnswer, ExpectedKind, ExpectedPrompt};
pub use prompt::{Choice, ChoicePrompt, MultiselectPrompt, Prompt, PromptError, Suggest};
pub use signals::{Signal, Signals};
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
/// any `Inject<T>` services and `Section<T>` config sections, which Laravel Omega resolves when the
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
pub use laravel_omega_macros::command;

#[doc(hidden)]
pub use inventory as __inventory;

/// A discovered command, which [`Commands::discover`] registers for its crate.
#[doc(hidden)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub definition: fn() -> clap::Command,
    pub register: fn(&mut Commands),
}
inventory::collect!(__Registration);

/// A typed command, usually implemented by [`macro@command`].
///
/// Its clap definition supplies the name, description, arguments and options.
/// Every invocation boots the application and receives a fresh application context.
pub trait Command: clap::Parser + Send + 'static {
    /// Register a synchronous callback for one or more signals during this invocation.
    ///
    /// Import `Command` to use `self.trap`. Callbacks run on the command's task,
    /// in its application context, whenever it yields. Keep callbacks short.
    /// Request a stop in the callback, then await cleanup in the handler.
    /// Registrations end when the handler returns, fails, panics or is
    /// cancelled. No guard is needed.
    ///
    /// ```no_run
    /// use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    /// use laravel::console::{Command, Signal, clap};
    ///
    /// #[derive(clap::Parser)]
    /// #[command(name = "work")]
    /// struct Work;
    ///
    /// #[laravel::console::command]
    /// impl Work {
    ///     async fn handle(self) -> laravel::Result<()> {
    ///         let stopping = Arc::new(AtomicBool::new(false));
    ///         let stop = Arc::clone(&stopping);
    ///         self.trap(Signal::Interrupt, move |_| stop.store(true, Ordering::Relaxed))?;
    ///         while !stopping.load(Ordering::Relaxed) {
    ///             // Finish each item before checking whether to stop...
    ///             tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ///         }
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// Multiple traps are additive. Each matching callback receives the signal in
    /// registration order. A signal does not automatically stop the handler or
    /// change its exit status. OS notifications can coalesce. Captured tests deliver
    /// only the signals that [`TestCommand::sends_signal`](crate::testing::TestCommand::sends_signal) supplies.
    ///
    /// # Errors
    ///
    /// Fails for an empty signal selection, an unsupported or uncatchable signal,
    /// an OS registration failure, or an invocation that has already finished.
    ///
    /// # Panics
    ///
    /// Panics outside a command invocation. A callback panic is handled like a
    /// command panic, as a reported failure with exit status `1`.
    #[track_caller]
    fn trap(&self, signals: impl Into<Signals>, callback: impl FnMut(Signal) + Send + 'static) -> std::io::Result<()> {
        signals::trap("Command::trap()", signals.into(), callback)
    }

    /// Execute the command, returning a numeric exit status.
    ///
    /// # Errors
    ///
    /// Laravel Omega reports a failure through the application's exception
    /// handler and prints it to stderr. The command ends with exit status `1`.
    fn handle(self, app: &Application, console: &mut Console) -> impl Future<Output = Result<u8>> + Send;
}

/// The current application's complete console definition, including every command.
///
/// Returns an owned copy of the metadata, so changing it doesn't change registered commands.
/// The copy includes the global options and help, and CLI invocations keep their executable name.
/// In HTTP handlers and application scopes, the executable name defaults to `app`.
///
/// ```
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # laravel::testing::__run(app.scope(async {
/// let definition = laravel::console::commands();
/// assert!(definition.find_subcommand("route:list").is_some());
/// # }));
/// ```
///
/// # Panics
///
/// Panics outside the application, like other application context helpers.
#[track_caller]
#[must_use]
pub fn commands() -> clap::Command {
    Context::expect("laravel::console::commands()").console_definition()
}

/// What a command's inherent `handle` method may return.
///
/// Nothing, or `Ok(())`, means success. A `u8` supplies an explicit status.
/// Only Laravel Omega's `Result` is supported, so `?` converts foreign errors
/// into the application's error type.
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

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a parameter of a command's `handle` method",
    label = "not `&mut Console`, `&Application` or `Inject<T>`",
    note = "`handle` takes at most one `&mut Console`, at most one `&Application`, and any number of `Inject<T>` services"
)]
pub trait __Dependency: sealed::Dependency + Sized {
    fn resolve() -> impl Future<Output = Result<Self>> + Send;
}

impl<T: ?Sized + Send + Sync + 'static> __Dependency for Inject<T> {
    fn resolve() -> impl Future<Output = Result<Self>> + Send {
        let context = Context::expect("console command injection");

        async move { container::inject(context.services()).await }
    }
}

impl<T: Send + Sync + 'static> __Dependency for Section<T> {
    fn resolve() -> impl Future<Output = Result<Self>> + Send {
        let context = Context::expect("console command injection");

        async move { Section::of(context.config()) }
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for u8 {}
    impl Result for crate::Result<()> {}
    impl Result for crate::Result<u8> {}

    pub trait Dependency {}
    impl<T: ?Sized + Send + Sync + 'static> Dependency for crate::container::Inject<T> {}
    impl<T: Send + Sync + 'static> Dependency for crate::config::Section<T> {}
}

type Run = for<'a> fn(clap::ArgMatches, &'a Application, &'a mut Console) -> BoxFuture<'a, Result<u8>>;

struct Registered {
    definition: clap::Command,
    run: Run,
}

/// Commands registered by providers and the application.
///
/// Registration runs after configuration is final, before services boot.
/// Registering the same name again replaces its previous definition and handler.
#[derive(Default)]
pub struct Commands {
    registered: IndexMap<String, Registered>,
    /// The crates whose commands have been discovered.
    discovered_crates: HashSet<String>,
    /// Startup errors for command names that two discovered registrations in one crate share.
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

    /// Register this crate's command functions, marked with [`macro@command`]. Register command
    /// structs with [`add`](Self::add). Applications discover the `app` crate automatically, before
    /// their `with_commands` callbacks, so the callbacks can still replace or add commands.
    /// Packages opt in with [`Registrar::discover`](crate::container::Registrar::discover).
    /// Two of a crate's command functions with the same name stop the application from starting.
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
                    "Command [{name}] is registered by both [{previous}] and [{}].",
                    (command.name)()
                ));
            }
            (command.register)(self);
        }

        self
    }

    pub(crate) fn definition(&self) -> clap::Command {
        let heading = clap::builder::styling::Style::new().bold();
        let literal = clap::builder::styling::AnsiColor::Cyan.on_default();
        let styles = clap::builder::Styles::styled()
            .header(heading)
            .usage(heading)
            .literal(literal)
            .placeholder(clap::builder::styling::Style::new());

        clap::Command::new("app")
            .about("Laravel Omega")
            .styles(styles)
            .help_template(format!(
                "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{heading}Options:{heading:#}\n{{options}}{{after-help}}"
            ))
            .after_help(self.listing())
            .disable_help_subcommand(true)
            .subcommand_required(true)
            .arg(
                clap::Arg::new("no-interaction")
                    .long("no-interaction")
                    .short('n')
                    .global(true)
                    .display_order(usize::MAX - 3)
                    .help("Use prompt defaults without asking questions")
                    .action(clap::ArgAction::SetTrue),
            )
            .arg(
                clap::Arg::new("quiet")
                    .long("quiet")
                    .short('q')
                    .global(true)
                    .display_order(usize::MAX - 2)
                    .conflicts_with("verbose")
                    .help("Show errors only")
                    .action(clap::ArgAction::SetTrue),
            )
            .arg(verbose_option())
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
            .unwrap_or(0);
        let heading = clap::builder::styling::Style::new().bold();
        let literal = clap::builder::styling::AnsiColor::Cyan.on_default();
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
            validate_global_options(&command.definition)?;
            let owner = command.definition.get_name();

            for name in std::iter::once(owner).chain(command.definition.get_all_aliases()) {
                if let Some(previous) = names.insert(name, owner) {
                    return Err(format!(
                        "Command [{name}] is registered by both [{previous}] and [{owner}]."
                    ));
                }
            }
        }

        std::panic::catch_unwind(AssertUnwindSafe(|| self.definition().debug_assert()))
            .map_err(|panic| crate::exceptions::panic::into_error(&*panic).to_string())
    }

    pub(crate) async fn run(
        &self,
        app: &Application,
        program: OsString,
        arguments: Vec<OsString>,
        console: &mut Console,
    ) -> Result<u8> {
        let definition = self.definition();
        let mut root = with_local_verbosity(definition.clone());
        let input = || std::iter::once(program.clone()).chain(arguments.iter().cloned());
        let mut matches = match root.try_get_matches_from_mut(input()) {
            Ok(matches) => matches,
            Err(error) => return Ok(render_parse_error(&error, &definition, input(), console)),
        };

        if matches.get_flag("quiet") && verbosity::verbose_count(&matches) > 0 {
            let error = clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "Argument [--quiet] cannot be used with [--verbose].",
            )
            .format(&mut root);

            console.argument_error(&error);

            return Ok(2);
        }

        console.set_verbosity(Verbosity::from_matches(&matches));

        if matches.get_flag("no-interaction") {
            console.disable_interaction();
        }

        let (name, matches) = matches.remove_subcommand().expect("a subcommand is required");
        let registered = &self.registered[&name];
        let mut definition = definition.bin_name(root.get_bin_name().unwrap_or("app"));
        definition.build();

        let context = Context::expect("console command execution");
        context.set_console_definition(definition);

        // Long-running commands have no span of their own, but their requests and scheduled tasks do...
        if !LONG_RUNNING.contains(&name.as_str()) {
            context.set_command_span(tracing::info_span!(
                target: crate::foundation::logging::COMMAND_TARGET,
                "command",
                command = %name,
                otel.name = %name,
                otel.status_code = tracing::field::Empty,
                process.exit.code = tracing::field::Empty,
            ));
        }

        let (callbacks, signals) = signals::SignalScope::new(console.is_captured(), console.signals.clone());
        context.set_command_signals(callbacks);

        signals
            .run((registered.run)(matches, app, console))
            .instrument(context.command_span())
            .await?
    }
}

/// Commands that run until they're stopped, whose spans would last as long as the process.
const LONG_RUNNING: [&str; 2] = ["serve", "schedule:work"];

fn render_parse_error(
    error: &clap::Error,
    definition: &clap::Command,
    arguments: impl IntoIterator<Item = OsString>,
    console: &mut Console,
) -> u8 {
    let code = error.exit_code() as u8;

    if error.use_stderr() {
        console.argument_error(error);

        return code;
    }

    // Reparse without display actions so help and version output honor verbosity flags...
    let mut parser = without_display_actions(with_local_verbosity(definition.clone())).ignore_errors(true);
    if let Ok(matches) = parser.try_get_matches_from_mut(arguments) {
        console.set_verbosity(Verbosity::from_matches(&matches));

        if error.kind() == clap::error::ErrorKind::DisplayHelp {
            let mut definition = definition.clone().bin_name(parser.get_bin_name().unwrap_or("app"));
            definition.build();
            let mut command = &mut definition;
            let mut current = &matches;
            while let Some((name, child)) = current.subcommand() {
                command = command
                    .find_subcommand_mut(name)
                    .expect("a parsed subcommand is registered");
                current = child;
            }
            let help = if matches.subcommand().is_some() {
                command.render_long_help()
            } else {
                command.render_help()
            };
            console.help(&help);

            return code;
        }
    }

    console.help(&error.render());

    code
}

fn validate_global_options(command: &clap::Command) -> Result<(), String> {
    for argument in command.get_arguments() {
        if is_reserved_option(argument) {
            return Err(format!(
                "Command [{}] defines argument [{}], which conflicts with the console's reserved quiet, verbose or no-interaction options. Remove it and use [Console::verbosity()] or [Console::is_interactive()] instead.",
                command.get_name(),
                argument.get_id(),
            ));
        }
    }

    for child in command.get_subcommands() {
        validate_global_options(child)?;
    }

    Ok(())
}

fn is_reserved_option(argument: &clap::Arg) -> bool {
    let reserved_long = |long: &str| matches!(long, "quiet" | "verbose" | "no-interaction");
    let reserved_short = |short: char| matches!(short, 'q' | 'v' | 'n');

    reserved_long(argument.get_id().as_str())
        || argument.get_long().is_some_and(reserved_long)
        || argument.get_short().is_some_and(reserved_short)
        || argument.get_all_aliases().into_iter().flatten().any(reserved_long)
        || argument
            .get_all_short_aliases()
            .into_iter()
            .flatten()
            .any(reserved_short)
}

fn with_local_verbosity(mut command: clap::Command) -> clap::Command {
    // Local counters sum `-v` across subcommands, where a global counter would keep only the last count...
    command = if command.get_arguments().any(|arg| arg.get_id() == "verbose") {
        command.mut_arg("verbose", |arg| arg.global(false))
    } else {
        command.arg(verbose_option().global(false))
    };

    let children: Vec<_> = command
        .get_subcommands()
        .map(|child| child.get_name().to_owned())
        .collect();
    for name in children {
        command = command.mut_subcommand(name, with_local_verbosity);
    }

    command
}

fn without_display_actions(mut command: clap::Command) -> clap::Command {
    if !command.is_disable_help_flag_set() && !command.get_arguments().any(|arg| arg.get_id() == "help") {
        command = command.arg(
            clap::Arg::new("help")
                .long("help")
                .short('h')
                .action(clap::ArgAction::SetTrue),
        );
    }

    if !command.is_disable_version_flag_set()
        && (command.get_version().is_some() || command.get_long_version().is_some())
        && !command.get_arguments().any(|arg| arg.get_id() == "version")
    {
        command = command.arg(
            clap::Arg::new("version")
                .long("version")
                .short('V')
                .action(clap::ArgAction::SetTrue),
        );
    }

    command = command.disable_help_flag(true).disable_version_flag(true);

    let display: Vec<_> = command
        .get_arguments()
        .filter(|arg| {
            matches!(
                arg.get_action(),
                clap::ArgAction::Help
                    | clap::ArgAction::HelpShort
                    | clap::ArgAction::HelpLong
                    | clap::ArgAction::Version
            )
        })
        .map(|arg| arg.get_id().clone())
        .collect();
    for id in display {
        command = command.mut_arg(id, |arg| arg.action(clap::ArgAction::SetTrue));
    }

    let children: Vec<_> = command
        .get_subcommands()
        .map(|child| child.get_name().to_owned())
        .collect();
    for name in children {
        command = command.mut_subcommand(name, without_display_actions);
    }

    command
}

fn verbose_option() -> clap::Arg {
    clap::Arg::new("verbose")
        .long("verbose")
        .short('v')
        .global(true)
        .display_order(usize::MAX - 1)
        .help("Increase output detail (-v, -vv, -vvv)")
        .action(clap::ArgAction::Count)
}

pub(crate) fn is_global_option(argument: &std::ffi::OsStr) -> bool {
    let Some(argument) = argument.to_str() else {
        return false;
    };

    matches!(argument, "--no-interaction" | "--quiet" | "--verbose")
        || argument
            .strip_prefix('-')
            .is_some_and(|flags| !flags.is_empty() && flags.chars().all(|flag| matches!(flag, 'n' | 'q' | 'v')))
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
                "Command [discovered:probe] is registered by both [conflicting_package::first] and [conflicting_package::second]."
                    .to_owned()
            )
        );
    }
}

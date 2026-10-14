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
//!         console.info(format!("Hello, {}!", self.name))?;
//!         Ok(())
//!     }
//! }
//!
//! let app = laravel::Application::configure()
//!     .with_env(laravel::config::Env::default())
//!     .with_services(|services| { services.instance(Greetings); })
//!     .with_commands(|commands, _| { commands.add::<Greet>(); })
//!     .create();
//!
//! laravel::testing::__run(async {
//!     use laravel::testing::MakesConsoleRequests;
//!     app.command("greet Taylor").await.assert_successful().assert_error_output_contains("Hello, Taylor!");
//! });
//! ```

use std::collections::HashMap;
use std::ffi::OsString;
use std::panic::AssertUnwindSafe;

use futures_util::future::BoxFuture;
use indexmap::IndexMap;

use crate::Application;
use crate::container::{self, Inject};
use crate::context::Context;
use crate::error::Result;

mod output;
mod progress;
mod prompt;
pub(crate) mod signals;
mod verbosity;

pub use output::Console;
pub(crate) use output::OutputClosed;
pub use progress::{Progress, ProgressGroup, ProgressUpdate};
pub(crate) use prompt::{Answer, ChoiceAnswer, ExpectedKind, ExpectedPrompt};
pub use prompt::{Choice, ChoicePrompt, MultiselectPrompt, Prompt, PromptError, Suggest};
pub use signals::{Signal, Signals};
pub use verbosity::Verbosity;

/// Argument definitions and derives, re-exported so commands need no direct clap dependency.
pub use clap;

/// Implement [`Command`] from an inherent async `handle` method.
///
/// The method consumes `self` and may take one `&mut Console`, one
/// `&Application` and any number of `Inject<T>` service arguments, in any
/// order. Services resolve after the application boots. Return `()`, `u8`,
/// `laravel::Result<()>` or `laravel::Result<u8>`.
///
/// See the [module example](self). Generic impls and generic methods are not supported.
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
///     async fn handle(self, request: laravel::Request) {}
/// }
/// ```
pub use laravel_omega_macros::command;

/// A typed command. Usually implemented by [`macro@command`].
///
/// Its clap definition supplies the name, description, arguments and options.
/// Every invocation boots the application and receives a fresh application context.
pub trait Command: clap::Parser + Send + 'static {
    /// Register a synchronous callback for one or more signals during this invocation.
    ///
    /// Import `Command` to use `self.trap`. Callbacks run on the command's task,
    /// in its application context, whenever it yields. Keep callbacks short:
    /// request a stop here, then await cleanup in the handler. Registrations end
    /// when the handler returns, fails, panics or is cancelled. No guard is needed.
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
    /// change its exit status. OS notifications can coalesce. Captured tests only
    /// deliver signals supplied by [`TestCommand::sends_signal`](crate::testing::TestCommand::sends_signal).
    ///
    /// # Errors
    ///
    /// Fails for an empty signal selection, an unsupported or uncatchable signal,
    /// an OS registration failure, or an invocation that has already finished.
    ///
    /// # Panics
    ///
    /// Panics outside a command invocation. Callback panics are handled like
    /// command panics: reported failures with exit status `1`.
    #[track_caller]
    fn trap(&self, signals: impl Into<Signals>, callback: impl FnMut(Signal) + Send + 'static) -> std::io::Result<()> {
        let context = Context::expect("Command::trap()");

        let Some(callbacks) = context.command_signals() else {
            panic!("`Command::trap()` can only be used inside a command invocation");
        };

        callbacks.register(signals.into(), callback)
    }

    /// Execute the command, returning a numeric exit status.
    ///
    /// # Errors
    ///
    /// A failure is reported through the application's exception handler and
    /// printed to stderr, with exit status `1`.
    fn handle(self, app: &Application, console: &mut Console) -> impl Future<Output = Result<u8>> + Send;
}

/// The current application's complete console definition, including every command.
///
/// Returns an owned metadata copy: changing it does not change registered commands.
/// Global options and help are built, and CLI invocations retain their executable name.
/// In HTTP handlers and application scopes, the executable name defaults to `app`.
///
/// ```
/// # let app = laravel::Application::configure().with_env(laravel::config::Env::default()).create();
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

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for u8 {}
    impl Result for crate::Result<()> {}
    impl Result for crate::Result<u8> {}

    pub trait Dependency {}
    impl<T: ?Sized + Send + Sync + 'static> Dependency for crate::container::Inject<T> {}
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
pub struct Commands(IndexMap<String, Registered>);

impl std::fmt::Debug for Commands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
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
        self.0.insert(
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

    pub(crate) fn definition(&self) -> clap::Command {
        clap::Command::new("app")
            .about("The application's console")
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
                    .help("Suppress ordinary output and progress, while retaining errors")
                    .action(clap::ArgAction::SetTrue),
            )
            .arg(verbose_option())
            .subcommands(self.0.values().map(|command| command.definition.clone()))
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        let mut names = HashMap::new();

        for command in self.0.values() {
            validate_global_options(&command.definition)?;
            let owner = command.definition.get_name();

            for name in std::iter::once(owner).chain(command.definition.get_all_aliases()) {
                if let Some(previous) = names.insert(name, owner) {
                    return Err(format!("`{name}` is registered by both `{previous}` and `{owner}`"));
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
            Err(error) => return render_parse_error(&error, &definition, input(), console),
        };

        if matches.get_flag("quiet") && verbosity::verbose_count(&matches) > 0 {
            let error = clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "the argument '--quiet' cannot be used with '--verbose'",
            )
            .format(&mut root);

            console.error(error.to_string().trim_end())?;

            return Ok(2);
        }

        console.set_verbosity(Verbosity::from_matches(&matches));

        if matches.get_flag("no-interaction") {
            console.disable_interaction();
        }

        let (name, matches) = matches.remove_subcommand().expect("a subcommand is required");
        let registered = &self.0[&name];
        let mut definition = definition.bin_name(root.get_bin_name().unwrap_or("app"));
        definition.build();

        let context = Context::expect("console command execution");
        context.set_console_definition(definition);

        let (callbacks, signals) = signals::SignalScope::new(console.is_captured(), console.signals.clone());
        context.set_command_signals(callbacks);

        #[cfg(feature = "otel")]
        if app.config().telemetry.enabled {
            return crate::telemetry::command(&name, async {
                signals.run((registered.run)(matches, app, console)).await?
            })
            .await;
        }

        signals.run((registered.run)(matches, app, console)).await?
    }
}

fn render_parse_error(
    error: &clap::Error,
    definition: &clap::Command,
    arguments: impl IntoIterator<Item = OsString>,
    console: &mut Console,
) -> Result<u8> {
    let code = u8::try_from(error.exit_code()).unwrap_or(2);

    if error.use_stderr() {
        console.error(error.to_string().trim_end())?;

        return Ok(code);
    }

    // Reparse without display actions so help and version output honor verbosity flags...
    if let Ok(matches) = without_display_actions(with_local_verbosity(definition.clone()))
        .ignore_errors(true)
        .try_get_matches_from(arguments)
    {
        console.set_verbosity(Verbosity::from_matches(&matches));
    }

    console.line(error.to_string().trim_end())?;

    Ok(code)
}

fn validate_global_options(command: &clap::Command) -> Result<(), String> {
    for argument in command.get_arguments() {
        if is_reserved_option(argument) {
            return Err(format!(
                "Command `{}` defines argument `{}`, which conflicts with the console's reserved quiet, verbose or no-interaction options. Remove it and use `Console::verbosity()` or `Console::is_interactive()` instead.",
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
    // Local counters let us sum verbosity across subcommands instead of propagating only the last count...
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

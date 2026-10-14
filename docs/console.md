# Console

- [Introduction](#introduction)
- [Writing Commands](#writing-commands)
    - [Arguments and Options](#arguments-and-options)
    - [Command Dependencies](#command-dependencies)
    - [Command Structs](#command-structs)
    - [Output and Exit Status](#output-and-exit-status)
    - [Background Work](#background-work)
- [Quiet and Verbose Output](#quiet-and-verbose-output)
- [Interacting with Users](#interacting-with-users)
    - [Multiline Input](#multiline-input)
    - [Passwords and Validation](#passwords-and-validation)
    - [Option Labels and Hints](#option-labels-and-hints)
    - [Typed Choices](#typed-choices)
    - [Multiple and Searchable Choices](#multiple-and-searchable-choices)
    - [Autocomplete and Notes](#autocomplete-and-notes)
    - [Running Unattended](#running-unattended)
- [Showing Progress](#showing-progress)
    - [Processing Collections](#processing-collections)
    - [Running Work with a Spinner](#running-work-with-a-spinner)
    - [Grouped Progress](#grouped-progress)
    - [Stopping Long-Running Work](#stopping-long-running-work)
- [Trapping Signals](#trapping-signals)
- [Registering Commands](#registering-commands)
- [Inspecting Registered Commands](#inspecting-registered-commands)
- [Testing Commands](#testing-commands)
- [Serving Your Application](#serving-your-application)
    - [Stopping Gracefully](#stopping-gracefully)
    - [Logging](#logging)
- [Listing Routes](#listing-routes)
- [Generating an Encryption Key](#generating-an-encryption-key)
- [Serving the Application Yourself](#serving-the-application-yourself)

<a name="introduction"></a>
## Introduction

PHP Laravel ships with Artisan, its command line interface. In Laravel Omega, your application's own binary is its console. Run it without a command and it serves your application. Give it a command and it runs that instead:

```shell
cargo run                          # serve the application
cargo run -- route:list            # run a command
cargo run -- list                  # list every command
cargo run -- help route:list       # show a command's help
cargo run -- --help                # show console help
```

The `--` tells Cargo that the rest of the arguments are for your application rather than for Cargo.

Because commands run inside your application's binary, they see its routes, configuration and providers. Every invocation boots the application first, even for help and listings, and gives the command a fresh [application context](context.md), so `config`, `resolve`, URLs and `once` all work. Booting runs providers' boot hooks, but doesn't build services nothing resolves, so a command that never uses the database never connects to it. There's no HTTP request, so request-only helpers aren't available. If the application fails to boot, the command exits with status `1`.

<a name="writing-commands"></a>
## Writing Commands

A command is an async function marked with `#[command]`, named as you'd type it. Its arguments are the command's input, parsed from the command line into typed values by [clap](https://docs.rs/clap/latest/clap/_derive/), which Laravel Omega re-exports:

```rust
use laravel::console::{Console, command};
use laravel::container::Inject;

/// Send marketing emails to a user.
#[command("mail:send")]
pub async fn send_emails(
    /// The user to send to.
    user: u64,
    /// The queue to use.
    #[arg(long, default_value = "default")]
    queue: String,
    console: &mut Console,
    mailer: Inject<Mailer>,
) -> laravel::Result<()> {
    mailer.send_marketing(user, &queue).await?;
    console.info("Sent.")?;

    Ok(())
}
```

That's all: your application finds its commands by itself, as described in [Registering Commands](#registering-commands). Run it like any other:

```shell
cargo run -- mail:send 42 --queue=high
cargo run -- mail:send --help
```

The function's doc comment becomes the command's description in `list` and `--help`, and its first paragraph is the summary. Each argument's doc comment describes it.

<a name="arguments-and-options"></a>
### Arguments and Options

A plain argument, like `user`, is a positional argument. `#[arg(..)]` takes any of clap's [argument options](https://docs.rs/clap/latest/clap/_derive/#arg-attributes), so `#[arg(long)]` makes it an option, `#[arg(short, long)]` adds a short flag, and `default_value`, `value_enum`, `env` and the rest work as they do on a clap struct. The argument's type decides the rest:

| Type | On the command line |
| --- | --- |
| `u64`, `String`, `PathBuf` and other parsed types | A required value |
| `Option<T>` | An optional value |
| `bool` with `#[arg(long)]` | A switch, such as `--force` |
| `Vec<T>` | A repeated value, such as `--cc a@example.com --cc b@example.com` |
| An enum deriving `clap::ValueEnum`, with `#[arg(value_enum)]` | One of its variants, listed in `--help` |
| A struct deriving `clap::Args`, with `#[command(flatten)]` | A group of options several commands share |

Options for the command itself follow its name, such as an alias, a hidden command or help shown after the options:

```rust
#[command("mail:send", visible_alias = "mail", after_help = "Emails are queued.")]
```

Any of clap's [command options](https://docs.rs/clap/latest/clap/_derive/#command-attributes) work there, and `#[group(..)]` attributes after `#[command]` define [argument groups](https://docs.rs/clap/latest/clap/_derive/#arggroup-attributes). Import `clap` from `laravel::console` when you derive its traits; you don't need your own clap dependency.

<a name="command-dependencies"></a>
### Command Dependencies

Besides its input, a command may take one `&mut Console` for [output](#output-and-exit-status) and prompts, one `&Application`, [services](container.md) as `Inject<T>` and [config sections](configuration.md#your-own-config-sections) as `Section<T>`, in any order. These aren't command-line arguments. If a service isn't registered, the command fails with instructions to register it.

The function stays an ordinary function, so you may call it yourself. Define command functions at the top level of a module, rather than inside another function.

Keep commands focused on coordinating input, services and output, and put reusable behavior in [services](container.md), just as you would for HTTP handlers.

<a name="command-structs"></a>
### Command Structs

A command may also be a struct deriving `clap::Parser`, with `#[command]` on its `handle` method's impl. Its fields are the input, and `handle` takes the same dependencies as a command function. Unlike command functions, command structs are [registered](#registering-commands) with `add`:

```rust
use laravel::console::{Console, clap};
use laravel::container::Inject;

/// Send marketing emails to a user.
#[derive(clap::Parser)]
#[command(name = "mail:send")]
pub struct SendEmails {
    /// The user to send to.
    user: u64,

    /// The queue to use.
    #[arg(long, default_value = "default")]
    queue: String,
}

#[laravel::console::command]
impl SendEmails {
    async fn handle(self, console: &mut Console, mailer: Inject<Mailer>) -> laravel::Result<()> {
        mailer.send_marketing(self.user, &self.queue).await?;
        console.info("Sent.")?;

        Ok(())
    }
}
```

<a name="output-and-exit-status"></a>
### Output and Exit Status

The console separates messages from results. Messages go to stderr, styled with [Cliclack](https://github.com/fadeevab/cliclack)'s markers on a terminal:

```rust
console.info("Importing users...")?;
console.warn("Skipping a duplicate.")?;
console.error("Could not read users.csv.")?;
console.step("Installing dependencies...")?;
console.success("Installed.")?;
```

Results go to stdout through `line`, unstyled, so they stay clean when piped. Use `new_line` for a blank line:

```rust
console.line("Import complete.")?;
console.new_line()?;
console.line("Next steps...")?;
```

`console.table` also writes to stdout. The header and each row are arrays with the same length. The compiler checks the cell count. The number of rows can vary at runtime. Tables wrap to the terminal's width:

```rust
console.table(["Name", "Queue"], [["Taylor", "high"], ["Jess", "default"]])?;
```

Each output method returns an I/O result, so use `?`. Styling is dropped when output is redirected or captured in tests, or when `NO_COLOR=1` is set. `line` preserves any escape sequences you pass, so for custom colors you may add `console = "0.16"` to your dependencies and style the text yourself:

```rust
console.line(console::style("Hello!").cyan().bold().to_string())?;
console.line(format!("Status: {}", console::style("ready").green()))?;
```

A handler returning `()` or `Ok(())` exits with status `0`. To choose another status, return `u8` or `laravel::Result<u8>`. Errors and panics print their message to stderr, exit with status `1`, and follow your [exception reporting](errors.md#reporting-errors) policy. Invalid arguments exit with status `2`. If nobody reads the output, such as with `cargo run -- route:list | head`, the command ends quietly with status `141`, as `SIGPIPE` would, without reporting an error.

<a name="background-work"></a>
### Background Work

A command may start [background work](tasks.md#managed-background-work) with `task::background` or `event::dispatch_background`, including from [scheduled callbacks](scheduling.md). When the command finishes, the application stops accepting new background work and waits for what's already running before the process exits:

```rust
async fn handle(self, console: &mut Console) -> laravel::Result<()> {
    task::background(async { laravel::resolve::<Metrics>().await?.flush().await })?;
    console.success("Imported.")?;
    Ok(())
}
```

The wait lasts up to `SERVER_SHUTDOWN_TIMEOUT`, 20 seconds by default, the same grace period the server uses when [stopping gracefully](#stopping-gracefully). Work still running at the deadline, or when Ctrl+C or `SIGTERM` arrives during the wait, is cut off with a warning in the log. A command without background work exits immediately.

Background failures go to your [exception handler](errors.md#reporting-errors), as on the server, but never change the command's exit status. Nested invocations and [command tests](#testing-commands) don't wait.

<a name="quiet-and-verbose-output"></a>
## Quiet and Verbose Output

Every command accepts the global `--quiet` (`-q`) and `--verbose` (`-v`) options, before or after the command name, without declaring fields for them:

```shell
cargo run -q -- mail:send 42 -v
cargo run -q -- mail:send 42 -vv
cargo run -q -- mail:send 42 -vvv
cargo run -q -- mail:send 42 --quiet
```

The `-q` before `--` quiets Cargo's build messages; the options after `--` apply to your application.

| Option | `Verbosity` | Output |
| --- | --- | --- |
| `-q`, `--quiet` | `Quiet` | Errors only. |
| None | `Normal` | Ordinary messages and progress. |
| `-v`, `--verbose` | `Verbose` | Also includes verbose details. |
| `-vv` | `VeryVerbose` | Also includes very verbose details. |
| `-vvv` or higher | `Debug` | Also includes debugging details. |

The detail methods write plain lines to stderr, shown only at their level or higher:

```rust
console.info("Importing users...")?;
console.verbose("Reading users.csv")?;
console.very_verbose("Checking each user record")?;
console.debug("Using the configured importer")?;
console.success("Import complete.")?;
```

When a diagnostic is expensive to produce, check the level first:

```rust
if console.is_verbose() {
    console.table(["Stage", "Duration"], timings)?;
}
```

`is_verbose()`, `is_very_verbose()` and `is_debug()` are true at their level and above, and `is_quiet()` checks quiet mode. For an exact level, compare `console.verbosity()` with a `laravel::console::Verbosity` variant.

Quiet mode hides everything except `console.error` and command failures, including tables, help and progress, though the work behind progress displays still runs. It doesn't change exit statuses, error reporting or [logging](logging.md). Quiet and verbose can't be combined. The `quiet`, `verbose` and `no-interaction` options, including `-q`, `-v` and `-n`, are reserved, so your commands can't define their own.

<a name="interacting-with-users"></a>
## Interacting with Users

Your commands can ask questions with `ask`, `confirm` and `choice`. Prompts use [Cliclack](https://github.com/fadeevab/cliclack): text is editable, confirmations take yes or no, and choices show an arrow-key menu:

```rust
let name = console.ask("What is your name?").default("Taylor").await?;
let queue = console.choice("Which queue?", ["default", "high"]).default("default").await?;

if console.confirm("Send the emails?").default(false).await? {
    mailer.send_marketing(&name, &queue).await?;
}
```

`ask` and `choice` return strings, and `confirm` returns a boolean. A choice's default is a value rather than an index, and must be one of the options. Options must be unique, and an empty menu is an error.

Prompts write to stderr, so stdout stays free for results and can be piped. Pressing Ctrl+C cancels a prompt with `PromptError::Cancelled`, and propagating that error exits with status `130` without reporting a failure.

> [!WARNING]
> Always await a prompt to completion. Input runs on a worker that can't be interrupted, so a prompt future dropped early, such as by `tokio::time::timeout`, leaves the terminal waiting for input.

<a name="multiline-input"></a>
### Multiline Input

Add `.multiline()` to `ask` for a longer answer:

```rust
let description = console.ask("Describe your project")
    .multiline()
    .placeholder("What does it do?")
    .required(true)
    .await?;
```

Enter inserts a newline. Press **Escape** to preview the answer and **Enter** to submit it, or keep typing to resume editing. Escape from the preview cancels. Multiline answers support the same defaults and validation as other text, but can't be combined with autocomplete.

<a name="passwords-and-validation"></a>
### Passwords and Validation

Use `password` for masked input. Text and passwords accept empty answers unless you call `required(true)`, which also rejects whitespace. A required confirmation must be answered "Yes". For anything more, add a `validate` callback:

```rust
let email = console.ask("Email?")
    .placeholder("you@example.com")
    .required(true)
    .validate(|email: &String| {
        if email.contains('@') { Ok(()) } else { Err("Enter an email address.") }
    })
    .await?;

let password = console.password("Password?")
    .required(true)
    .validate(|password: &String| {
        if password.len() >= 8 { Ok(()) } else { Err("Use at least eight characters.") }
    })
    .await?;
```

On a terminal, the user can correct an invalid answer. Defaults and scripted test answers must pass the same validation. Validation callbacks are synchronous, must be `Send + Sync + 'static`, and run in the command's application context, so `config` works. Resolve any services they need before asking.

Password defaults stay hidden and answers are redacted from debug output. Keep passwords out of your own output and validation messages.

<a name="option-labels-and-hints"></a>
### Option Labels and Hints

When an option's label should differ from the value you store, pass `Choice` options, optionally with a `hint`:

```rust
use laravel::console::Choice;

let environment = console.choice("Environment?", [
    Choice::new("production", "Production").hint("Live customer traffic"),
    Choice::new("staging", "Staging").hint("Testing environment"),
]).default("staging").await?;
```

This returns `"production"` or `"staging"`. Defaults, validators and test answers all use values, never labels. Labels may repeat, but values must be unique.

<a name="typed-choices"></a>
### Typed Choices

`Choice<T>` keeps your value's type, so menus can return enum variants, IDs or other application values directly:

```rust
use laravel::console::Choice;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Environment {
    Production,
    Staging,
}

let environment: Environment = console.choice("Environment?", [
    Choice::new(Environment::Production, "Production").hint("Live customer traffic"),
    Choice::new(Environment::Staging, "Staging").hint("Testing environment"),
])
    .default(Environment::Staging)
    .searchable()
    .validate(|environment: &Environment| {
        if *environment == Environment::Production {
            Err("Use staging for this operation.")
        } else {
            Ok(())
        }
    })
    .await?;
```

Values need only `Clone + Eq + Send + 'static`. Typed values work with `multiselect` too, which returns a `Vec<T>` in menu order:

```rust
let ids: Vec<u64> = console.multiselect("Records?", [
    Choice::new(10u64, "Taylor"),
    Choice::new(20u64, "Jess"),
])
    .default([20u64])
    .required(true)
    .await?;
```

Plain string options such as `["default", "high"]` return owned `String`s, but `Choice::new("high", "High")` stores a `&str`. Use `Choice::new("high".to_owned(), "High")` when you want a `String`.

<a name="multiple-and-searchable-choices"></a>
### Multiple and Searchable Choices

Use `multiselect` to let the user pick several values. Space toggles an option and Enter submits:

```rust
let roles = console.multiselect("Which roles?", ["admin", "editor", "viewer"])
    .searchable()
    .default(["editor"])
    .await?;
```

With string options, this returns a `Vec<String>` in menu order. An empty selection is allowed unless you set `required(true)`. Defaults must belong to the menu and can't contain duplicates. To default to nothing, pass an explicit empty default such as `.default(Vec::<String>::new())`.

Add `.searchable()` to `choice` or `multiselect` to filter options by typing. Both accept `.validate(...)`; a rejected selection reopens the menu.

<a name="autocomplete-and-notes"></a>
### Autocomplete and Notes

Text prompts can suggest answers from an array, a vector or a synchronous closure:

```rust
let language = console.ask("Language?")
    .autocomplete(["Rust", "PHP", "TypeScript"])
    .default("Rust")
    .await?;

let project = console.ask("Project?")
    .autocomplete(move |query: &str| {
        projects.iter().filter(|name| name.starts_with(query)).cloned().collect()
    })
    .await?;
```

Down selects a suggestion, Tab accepts it and Enter submits. Suggestions don't restrict the answer, so add validation if you need to, and keep suggestion closures quick. `.placeholder(...)` shows a hint without making it the default.

Placeholders and autocomplete apply only to `ask`, and search only to menus. Unsupported combinations return `PromptError::InvalidConfiguration`.

To show a titled message on stderr, use a note:

```rust
console.note("Next steps", "Review your configuration, then run the import.")?;
```

<a name="running-unattended"></a>
### Running Unattended

Pass `--no-interaction` (or `-n`) to answer every prompt with its default. The same happens automatically when stdin or stderr isn't a terminal. In this mode, every prompt needs an explicit `.default(...)`, including confirmations. Without one, it returns `PromptError::NonInteractive`, which exits with status `1`.

Quiet mode doesn't skip prompts, so combine both for unattended runs:

```shell
cargo run -q -- mail:send 42 --quiet --no-interaction
```

For your own terminal UI, `console.is_interactive()` tells you whether a real terminal is available. It's false with `--no-interaction` and in tests.

<a name="showing-progress"></a>
## Showing Progress

For long-running work, show a spinner when you don't know how much is left, or a progress bar when you do:

```rust
let spinner = console.spinner("Connecting...")?;
service.connect().await?;
spinner.finish("Connected.")?;

let mut progress = console.progress(records.len() as u64, "Importing records...")?;
for record in records {
    importer.import(record).await?;
    progress.advance(1);
}
progress.finish("Imported.")?;
```

`with_message` updates the label and `with_hint` shows subdued text below the bar, and both chain:

```rust
progress.with_message("Importing users").with_hint("Saving profiles...");
```

`position` and `length` report progress so far and the total. End a display with `finish`, `cancel` or `fail`. These only change what's displayed; return a status or error from your handler to set the exit status.

A progress display borrows the console until it ends, so other output can't interrupt it. If it's dropped unfinished, such as when an error is returned, it cleans up and shows a cancellation message. When stderr is redirected or captured, or with `--no-interaction`, progress prints plain start and finish lines. Input doesn't matter, so `cat users.csv | cargo run -- users:import` still animates in a terminal.

<a name="processing-collections"></a>
### Processing Collections

`progress_each` processes a collection one item at a time, advancing after each successful callback:

```rust
let updated = console.progress_each("Updating users", users, |user, mut progress| async move {
    progress
        .with_message(format!("Updating {}", user.name))
        .with_hint(format!("Created on {}", user.created_at));

    update_user(user).await
}).await?;
```

The callback returns `laravel::Result<T>`, and `progress_each` returns a `Vec<T>` in input order. The total comes from the input's `ExactSizeIterator`, so vectors, arrays, slices and ranges work directly. For streams or iterators of unknown length, use a spinner or a manual progress bar.

The `progress` argument updates the display's message and hint; use `_progress` if you don't need it. The first error stops iteration and is returned unchanged.

<a name="running-work-with-a-spinner"></a>
### Running Work with a Spinner

`spin` runs an async closure behind a spinner and returns its result:

```rust
let connection = console.spin("Connecting...", || async {
    service.connect().await
}).await?;
```

The closure returns `laravel::Result<T>` and runs on the command's task, so injected services and helpers work as usual. If it fails, the spinner shows a failure message and the error is returned. The console stays borrowed while the closure runs, so finish any prompts first.

<a name="grouped-progress"></a>
### Grouped Progress

`progress_group` shows several progress bars and spinners under one heading, and they can run at the same time:

```rust
let group = console.progress_group("Deploying application")?;
let assets = group.spinner("Building assets...")?;
let mut records = group.progress(records_to_import.len() as u64, "Importing records...")?;

let (built, imported) = tokio::join!(
    async {
        builder.build().await?;
        assets.finish("Assets built.")?;
        Ok::<(), laravel::Error>(())
    },
    async {
        for record in records_to_import {
            importer.import(record).await?;
            records.advance(1);
        }
        records.finish("Records imported.")?;
        Ok::<(), laravel::Error>(())
    },
);
built?;
imported?;
group.finish("Deployment prepared.")?;
```

Children work like standalone progress displays. Finish or drop them all before finishing the group. The group's final status shows a failure if any child failed, otherwise a cancellation if any was cancelled. Using `tokio::join!` requires a Tokio dependency with the `macros` feature.

To see these features together, try the framework's example:

```shell
cargo run --example console -- console:showcase
```

<a name="stopping-long-running-work"></a>
### Stopping Long-Running Work

`console.shutdown()` waits for Ctrl+C, or SIGTERM on Unix. Create the future before a progress display borrows the console:

```rust
let shutdown = console.shutdown();
let spinner = console.spinner("Synchronizing...")?;

tokio::select! {
    result = service.synchronize() => {
        result?;
        spinner.finish("Synchronized.")?;
    }
    () = shutdown => {
        spinner.cancel("Synchronization cancelled.")?;
        return Err(laravel::console::PromptError::Cancelled.into());
    }
}
```

When the signal arrives, the work future is dropped. If the work should finish its current item and clean up first, use a [trap](#trapping-signals) instead. In tests, the `shutdown()` future never completes.

<a name="trapping-signals"></a>
## Trapping Signals

Operating systems send signals to ask a process to stop, reload or otherwise react. To run code when your command receives one, call `console.trap`. For example, a worker can stop gracefully on Ctrl+C or SIGTERM:

```rust
use laravel::console::{Console, Signal, command};
use laravel::container::Inject;

/// Process pending jobs.
#[command("work")]
pub async fn work(worker: Inject<Worker>, console: &mut Console) -> laravel::Result<()> {
    let stopping_worker = worker.clone();

    console.trap([Signal::Interrupt, Signal::Terminate], move |_| {
        stopping_worker.request_stop();
    })?;

    worker.run().await?;
    worker.flush().await?;

    console.info("Stopped cleanly.")?;
    Ok(())
}
```

A [command struct](#command-structs) may call `self.trap` instead, with the `Command` trait imported.

Here `Worker` is your own service: `request_stop` tells `run` to finish its current job and return, and the handler then cleans up with `flush`. The framework doesn't cancel the handler or pick an exit status for you. Returning `Ok(())` is a successful stop, while returning `PromptError::Cancelled` exits with status `130`.

`Signal::Interrupt` handles Ctrl+C on both Unix and Windows. On Unix, you may also trap `Terminate`, `Hangup`, `Quit`, `User1` and `User2`, or another catchable signal with `Signal::Unix(number)`. Traps work for any action, not just stopping:

```rust
console.trap(Signal::Hangup, move |_| settings.request_reload())?;
```

Callbacks are synchronous `FnMut` closures that own their captures, so clone any service they need. They run on the command's task in its application context, between awaits, so keep them short and do async cleanup in the handler. A loop that never yields will keep them from running.

A few more details:

- Multiple traps add up, running in registration order each time a signal arrives. The OS may merge repeated signals, so don't count them.
- Traps are removed when the command finishes, fails or is cancelled. A panicking callback fails the command with status `1`.
- Trapping fails for an empty selection or a signal that can't be caught, such as SIGKILL.
- Register traps after your prompts. Trapping Ctrl+C doesn't change how prompts are cancelled.

<a name="registering-commands"></a>
## Registering Commands

Your application's command functions are found automatically. Laravel Omega registers every `#[command]` function in your application's library, the crate named `app` by the skeleton's `Cargo.toml`, as it does [event listeners](events.md#discovering-tagged-listeners). Put them in any module, such as one file per command in `src/console/`, as long as the module is declared with `mod` so it's compiled. Two with the same name stop the application from starting.

Register [command structs](#command-structs), commands from elsewhere, and replacements in `src/app.rs` with `add`. A command function's name is its type, so `add::<send_emails>()` works too:

```rust
Application::configure()
    .with_commands(|commands, _config| {
        commands.add::<SendEmails>();
    })
```

Packages register their commands through their [service provider](providers.md#the-commands-method), one by one or all at once with `discover`:

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

Framework commands register first, then providers' commands, then your application's discovered commands, then its `with_commands` callbacks. Configuration is final at this point, but no service can be resolved yet. Registering a name again replaces the earlier command, including in listings and help.

To run commands on a recurring schedule, register them with `with_schedule` or `Registrar::schedule()`. [Task Scheduling](scheduling.md) covers this and the built-in `schedule:run`, `schedule:list` and `schedule:work` commands.

<a name="inspecting-registered-commands"></a>
## Inspecting Registered Commands

`laravel::console::commands()` returns the application's complete Clap definition, including framework, package and application commands with their arguments and help:

```rust
let definition = laravel::console::commands();

for command in definition.get_subcommands() {
    console.line(command.get_name())?;
}

let mail = definition.find_subcommand("mail:send");
```

It returns an owned copy, so changing it doesn't affect registration. It works anywhere with an application context, including HTTP handlers and `Application::scope`. The built-in `list` and `help` commands use it too.

<a name="testing-commands"></a>
## Testing Commands

Import `MakesConsoleRequests` to run a command in-process:

```rust
use laravel::testing::MakesConsoleRequests;

app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_error_output_contains("Sent.");
```

Each run boots normally with a fresh context and captures stdout and stderr separately. It doesn't start a subprocess, install logging, handle real signals, export `.env` into the environment or wait for [background work](#background-work).

The string is split with shell-style quoting, without running a shell or expanding variables. For exact arguments, including non-UTF-8 paths, use `command_args(["mail:send", "42", "--queue=high"])`.

Results provide `output`, `error_output`, `exit_code`, `assert_exit_code`, `assert_failed`, `assert_output_contains` and `assert_error_output_contains`. Remember that `line` and tables go to stdout, while `info`, `warn`, `error`, `step`, `success`, notes and progress go to stderr.

To answer prompts, script the answers before awaiting the command:

```rust
app.command("mail:send")
    .expects_question("What is your name?", "Taylor")
    .expects_choice("Which queue?", "high")
    .expects_confirmation("Send the emails?", true)
    .await
    .assert_successful()
    .assert_asked("Which queue?")
    .assert_error_output_contains("Sent.");
```

Expectations match the question, prompt type and order. Unused expectations, unexpected prompts, answers outside a menu's options, answers that fail validation and other prompt errors, such as an invalid default, all fail the test, even if the command handles the error. The failure message includes the exit status and both output streams, so you can see when a bad argument or boot failure kept the command from asking. Without scripted answers, prompts use their defaults. An empty scripted answer to a text or password prompt also uses its default, as pressing Enter does. `questions()` returns every question asked, in order.

Use `expects_password` and `expects_multiselect` for the other prompt types. Autocomplete uses `expects_question`, and searchable menus use `expects_choice`:

```rust
app.command("user:create")
    .expects_password("Password?", "test-password")
    .expects_multiselect("Which roles?", ["editor", "viewer"])
    .await
    .assert_successful();
```

For typed menus, answer with the stored values, using the menu's exact type (`20u64`, not `20u32`). A type mismatch fails with a message naming both types:

```rust
app.command("setup")
    .expects_choice("Environment?", Environment::Staging)
    .expects_multiselect("Records?", [10u64, 20u64])
    .await
    .assert_successful();
```

To test a trap, send a simulated signal with `sends_signal`:

```rust
use laravel::console::Signal;

app.command("work")
    .sends_signal(Signal::Interrupt)
    .await
    .assert_successful();
```

The signal is delivered once a matching trap is registered and the handler yields. Chain calls to send several signals in order. Signals that are never delivered fail the test.

Framework commands use the same runner:

```rust
app.command("route:list --json --path=users").await.assert_successful();
app.command("key:generate --show").await.assert_successful();
```

> [!WARNING]
> Commands do their real work in tests. `key:generate` without `--show` writes `.env` in the working directory, so test file-writing commands in a subprocess with an isolated directory. `serve` can't run in-process and exits with status `1`; use [HTTP tests](testing.md#making-requests) instead.

<a name="serving-your-application"></a>
## Serving Your Application

The `serve` command runs when you don't name one. It boots your application and serves it on `127.0.0.1:8000` until you press Ctrl+C:

```shell
cargo run
cargo run -- serve --host=0.0.0.0 --port=8080
```

The host and port come from the `server` section of your [configuration](configuration.md#the-built-in-sections), set by `SERVER_HOST` and `SERVER_PORT`, and the options override them. In a container, listen on every interface with `SERVER_HOST=0.0.0.0`. If your application can't boot, such as when a provider's `boot` fails, the command explains why and exits rather than serving a broken application.

<a name="stopping-gracefully"></a>
### Stopping Gracefully

When the server receives Ctrl+C, or the `SIGTERM` that process managers and container orchestrators send, it stops accepting connections and gives requests in progress time to finish:

```text
INFO laravel::server: Stopping: finishing requests in progress, for up to 20s
INFO laravel::server: Stopped
```

[Event streams](responses.md#event-streams) end right away, and browsers reconnect to the new server. After `SERVER_SHUTDOWN_TIMEOUT` seconds, 20 by default, unfinished handlers return `503` and remaining response bodies are cut off. Keep this below your process manager's termination grace period, so the application has time to stop itself.

Open [database pools](database.md#laziness-and-dynamic-connections) close once requests and background work finish, within the same grace period, plus up to one extra second for remaining work to release its connections. After a console command, `Application::run` closes them once the command's [background work](#background-work) finishes or is cut off. Blocking work, such as a `task::spawn_blocking` closure, can't be cut off, so the process waits up to one more second for it and then exits without it.

<a name="logging"></a>
### Logging

Every command installs your application's [logger](logging.md) first. If a channel can't be written, such as a `daily` channel whose `storage/logs` directory isn't writable, the command exits with status `1` and says why, rather than running without logs. While serving, it logs each request with its status and duration, along with any failures. `LOG_LEVEL`, or `RUST_LOG`, controls what's shown, and defaults to `info`:

```shell
LOG_LEVEL=debug cargo run
```

<a name="listing-routes"></a>
## Listing Routes

The `route:list` command lists every route your application defines, including those its packages add:

```shell
cargo run -- route:list
```

| Option | What it does |
| --- | --- |
| `-v`, `-vv`, `-vvv` | Shows each route's middleware. |
| `--path=admin` | Only lists routes whose URI contains `admin`. |
| `--handler=users` | Only lists routes whose handler's path contains `users`. |
| `--json` | Prints the routes as JSON, for other tools to read. |

<a name="generating-an-encryption-key"></a>
## Generating an Encryption Key

The `key:generate` command sets `APP_KEY` in your `.env` file to a new, random [encryption key](encryption.md). If you don't have a `.env` file yet, it starts from your `.env.example`:

```shell
cargo run -- key:generate
```

If a key is already set, the command refuses to replace it, since everything encrypted with the old key, such as your users' sessions, would become unreadable. If you really mean to, pass `--force`. To print a new key without writing it anywhere, pass `--show`.

<a name="serving-the-application-yourself"></a>
## Serving the Application Yourself

If you'd rather serve your application from your own code, such as alongside other services in one process, call `serve`. Unlike `Application::run`, it doesn't load `.env` into the process environment or install logging, though it still reads `.env` for your configuration:

```rust
#[tokio::main]
async fn main() -> std::io::Result<()> {
    app::create().serve("0.0.0.0:8080").await
}
```

Or take the underlying Axum router and serve it however you like. Boot the application first, so its services are ready before the first request:

```rust
let app = app::create();
app.boot().await?;

let router = app.into_router();
```

When you serve the router yourself, shutdown is up to you too. Drain your own work, then call `DatabaseManager::shutdown()` with a deadline of your choosing to close database pools.

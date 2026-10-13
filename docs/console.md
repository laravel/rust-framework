# Console

- [Introduction](#introduction)
- [Writing Commands](#writing-commands)
- [Quiet and Verbose Output](#quiet-and-verbose-output)
- [Interacting with Users](#interacting-with-users)
- [Showing Progress](#showing-progress)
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

In PHP Laravel, Artisan is the command line interface included with the framework. In Laravel Omega, your application's own binary is its console. Run without a command, it serves your application. Given one, it runs that command instead:

```shell
cargo run                          # serve the application
cargo run -- route:list            # run a command
cargo run -- list                   # list every command
cargo run -- help route:list        # show a command's help
cargo run -- --help                 # show console help
```

Because commands run inside your application's binary, they see exactly what your application sees: its routes, its configuration and its providers. The `--` tells Cargo that what follows is for your application rather than for Cargo itself.

Every console invocation boots the application before it runs, including help and command listings. Commands receive a fresh [application context](context.md), so `config`, `resolve`, URLs and `once` work as they do in application scopes. There is no HTTP request: request-only helpers are unavailable. A boot failure stops the invocation with exit status `1`.

<a name="writing-commands"></a>
## Writing Commands

A command is a struct whose fields define its input. Laravel Omega re-exports [clap](https://docs.rs/clap/latest/clap/_derive/) to turn command-line arguments into typed values:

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

The struct's documentation comment supplies the command description; field comments describe their arguments. Use `#[command(about = "...")]` to set the description explicitly. Names such as `mail:send` work naturally:

```shell
cargo run -- mail:send 42 --queue=high
cargo run -- mail:send --help
```

Import `clap` from `laravel::console` in each module using its derives. Your application does not need a separate clap dependency. Optional values use `Option<T>`, switches use `bool` with `#[arg(long)]`, and repeated values use `Vec<T>`. Clap also supports enum values and reusable argument groups.

The `command` attribute adapts your async `handle` method to the runner. It consumes `self`, and may take one `&mut Console`, one `&Application` and any number of `Inject<T>` service parameters, in any order. Services resolve from the booted application's container; a missing service fails the command with instructions to register it. Other parameter types, generic command impls and generic `handle` methods are compile errors.

Framework commands use this same attribute and `commands.add`, registered by an internal service provider.

Keep commands focused on coordinating input, services and output. Put reusable application behavior in [services](container.md), as you would for HTTP handlers.

### Output and Exit Status

Use `console.info`, `console.warn` and `console.error` for messages. They use Cliclack's informational, warning and error markers with its sidebar formatting on terminal stderr. Each accepts text and returns an I/O result, so use `?` when writing can fail. Redirected streams and captured test output have no added styling. Set `NO_COLOR=1` to disable styling.

Use `console.line` for stdout results such as JSON and other machine-readable output. Tables also use stdout. Informational messages use stderr, so they do not mix with results when stdout is piped or redirected.

Use `console.step("Installing dependencies...")?` to mark a step and `console.success("Installed.")?` to mark success. Both use Cliclack's message styles on stderr, keeping stdout available for command results. Redirected, captured and color-disabled output uses plain lines.

Use `console.new_line()?` to write a blank line to stdout. Call it again for each additional blank line:

```rust
console.line("Import complete.")?;
console.new_line()?;
console.line("Next steps...")?;
```

`line` adds no styling and preserves any escape sequences you supply. For custom colors, add `console = "0.16"` to your application's dependencies and format the text before passing it to `line`:

```rust
console.line(console::style("Hello!").cyan().bold().to_string())?;
console.line(format!("Status: {}", console::style("ready").green()))?;
```

The `console` crate detects stdout color support. Styling you supply is controlled by that crate rather than Omega's message formatting; literal ANSI sequences are also preserved in captured tests.

A handler returning `()` or `Ok(())` succeeds with status `0`. Return `u8` or `laravel::Result<u8>` to choose another status. Returned errors and caught panics produce status `1`, print their message to stderr, and follow the application's [exception reporting](errors.md#reporting-errors) policy. Invalid input to a registered command produces status `2`. Output nobody reads, such as `cargo run -- route:list | head`, ends the command quietly with status `141`, as `SIGPIPE` would, without reporting an error. Help produces status `0` without invoking `handle`, but still boots the application.

Use `console.table` to format headers and rows, including Unicode and multiline cells. Each row must have as many cells as the header. Tables wrap to terminal width; redirected and captured output uses the full content width:

```rust
console.table(["Name", "Queue"], [["Taylor", "high"], ["Jess", "default"]])?;
```

<a name="background-work"></a>
### Background Work

A command may start [background work](tasks.md#managed-background-work) with `task::background` or `event::dispatch_background`, including from [scheduled callbacks](scheduling.md). When the command run by your binary finishes, the application stops admitting new background work and waits for what it already admitted before the process exits:

```rust
async fn handle(self, console: &mut Console) -> laravel::Result<()> {
    task::background(async { laravel::resolve::<Metrics>().flush().await })?;
    console.success("Imported.")?;
    Ok(())
}
```

The wait is bounded by `SERVER_SHUTDOWN_TIMEOUT`, 20 seconds by default, the same grace period the server gives work when [stopping gracefully](#stopping-gracefully). Work still running at that deadline, or when you press Ctrl+C or the process receives `SIGTERM` during the wait, is cut off, with a warning in the log. [Database pools](database.md#laziness-and-dynamic-connections) close only after the wait. A command without background work exits immediately.

Background failures are reported through the application's [exception handler](errors.md#reporting-errors), as on the server. They never change the command's exit status. Nested invocations and [command tests](#testing-commands) leave the application running and do not wait.

<a name="quiet-and-verbose-output"></a>
## Quiet and Verbose Output

Every command inherits the global `--quiet` (`-q`) and `--verbose` (`-v`) options. Command structs do not need fields for them. Flags may appear before or after the command name:

```shell
cargo run -q -- mail:send 42 -v
cargo run -q -- mail:send 42 -vv
cargo run -q -- mail:send 42 -vvv
cargo run -q -- mail:send 42 --quiet
```

The `-q` before `--` controls Cargo's build messages; the options after `--` control your application's console.

| Option | `Verbosity` | Output |
| --- | --- | --- |
| `-q`, `--quiet` | `Quiet` | Errors only. |
| None | `Normal` | Ordinary messages and progress. |
| `-v`, `--verbose` | `Verbose` | Also includes verbose details. |
| `-vv` | `VeryVerbose` | Also includes very verbose details. |
| `-vvv` or higher | `Debug` | Also includes debugging details. |

Use the detail methods to write plain diagnostic lines to stderr. Each method writes at its minimum level and every higher level:

```rust
console.info("Importing users...")?;
console.verbose("Reading users.csv")?;
console.very_verbose("Checking each user record")?;
console.debug("Using the configured importer")?;
console.success("Import complete.")?;
```

For expensive diagnostics or output using another style, check the level before doing the work:

```rust
if console.is_verbose() {
    console.table(["Stage", "Duration"], timings)?;
}
```

`is_verbose()` is true at `-v`, `-vv` and `-vvv`; `is_very_verbose()` is true at `-vv` and `-vvv`; `is_debug()` is true at `-vvv` or higher. `is_quiet()` checks quiet mode. For an exact level, compare `console.verbosity()` with a variant of `laravel::console::Verbosity`.

Quiet suppresses ordinary output on both streams, including `line`, `new_line`, `info`, `warn`, `success`, `step`, notes, tables, help, command listings and JSON results. `console.error` and runner errors remain visible. Progress is hidden, but `spin` closures and `progress_each` callbacks still execute normally. Output settings do not change command exit statuses, error reporting or the application's [logging configuration](logging.md).

Quiet and verbose flags cannot be combined. The names `quiet`, `verbose` and `no-interaction`, their long options and their short options `q`, `v` and `n`, are reserved by the framework; commands must not define their own copies. The `route:list` command uses the shared verbose setting to show middleware.

Quiet does not disable prompts. Use `--no-interaction` as well when a command must run unattended:

```shell
cargo run -q -- mail:send 42 --quiet --no-interaction
```

<a name="interacting-with-users"></a>
## Interacting with Users

Await `ask`, `confirm` and `choice` to obtain input. Prompts use [Cliclack](https://github.com/fadeevab/cliclack) for their terminal presentation. Text can be edited, confirmations accept yes or no, and choices use an arrow-key menu:

```rust
let name = console.ask("What is your name?").default("Taylor").await?;
let queue = console.choice("Which queue?", ["default", "high"]).default("default").await?;

if console.confirm("Send the emails?").default(false).await? {
    mailer.send_marketing(&name, &queue).await?;
}
```

`ask` and `choice` return strings; `confirm` returns a boolean. Choice defaults are values, rather than indices, and must appear in the choices. Menus require at least one option and unique option values. An empty set of choices or invalid default returns an error.

### Multiline Input

Add `.multiline()` to `ask` for a longer answer. Enter inserts a newline. Press **Escape** to preview the answer, then **Enter** to submit it. Start typing to resume editing; Escape from the preview cancels. Without a placeholder, a prompt with a default initially shows its preview, so Enter accepts it:

```rust
let description = console.ask("Describe your project")
    .multiline()
    .placeholder("What does it do?")
    .required(true)
    .await?;
```

Multiline answers are strings and use the same defaults, validation and `expects_question` test helper as other text input. Multiline applies only to `ask` and cannot be combined with autocomplete.

### Passwords and Validation

Use `password` for masked input. Text and passwords accept empty answers unless you require input with `required(true)`. Required text also rejects whitespace-only answers, and a required confirmation must be answered "Yes". Add a synchronous `validate` callback to check submitted input:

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

Invalid terminal answers can be corrected before proceeding. Scripted answers and noninteractive defaults must pass the same validation. Callbacks run inside the command's application context, so helpers such as `config` and `resolve` work. Validation callbacks may capture owned values; they must be `Send + Sync + 'static`. Password defaults stay hidden, and password answers are redacted from prompt and test expectation debug output. Keep passwords out of your own output and validation messages.

### Option Labels and Hints

Pass `Choice` options when an option's visible label should differ from its stored value. Use `hint` for secondary information:

```rust
use laravel::console::Choice;

let environment = console.choice("Environment?", [
    Choice::new("production", "Production").hint("Live customer traffic"),
    Choice::new("staging", "Staging").hint("Testing environment"),
]).default("staging").await?;
```

The returned value is `"production"` or `"staging"`. Defaults, validators and scripted test answers use these values, rather than labels. `Choice` also works with `multiselect`; options may share a label but must have unique values. Plain string options remain shorthand for matching values and labels.

### Typed Choices

`Choice<T>` preserves the stored value's type. Use enum variants, numeric IDs, or application values directly:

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

The menu returns `Environment` directly. Defaults and validators use the same type; selecting an option never parses its label. Values must implement `Clone + Eq + Send + 'static`. They don't need `Display`, `Debug`, `Hash`, or serialization traits. Options must have unique values; labels may repeat.

Typed values also work with `multiselect`, which returns `Vec<T>` in menu order:

```rust
let ids: Vec<u64> = console.multiselect("Records?", [
    Choice::new(10u64, "Taylor"),
    Choice::new(20u64, "Jess"),
])
    .default([20u64])
    .required(true)
    .await?;
```

Plain string options such as `["default", "high"]` return owned `String` values. An explicit `Choice::new("high", "High")` stores `&str`; use `Choice::new("high".to_owned(), "High")` when you need a `String`. Use owned values for text or objects borrowed from temporary data. Menu builders expose selection options; multiline, placeholders, and autocomplete belong to `ask`.

### Multiple and Searchable Choices

Use `multiselect` to choose several values. Space toggles the highlighted option and Enter submits the selection. An empty selection is allowed unless you set `required(true)`:

```rust
let roles = console.multiselect("Which roles?", ["admin", "editor", "viewer"])
    .searchable()
    .default(["editor"])
    .await?;
```

With plain string options, `multiselect` returns a `Vec<String>` in menu order, including in tests and with defaults. Default and scripted selections must belong to the menu and cannot contain duplicates. To select nothing without interaction, provide an explicit empty default, such as `.default(Vec::<String>::new())`.

Add `.searchable()` to either `choice` or `multiselect` to filter the options by typing. You can also validate a selected value or set of values with `.validate(...)`; a rejected terminal selection reopens the menu with the previous selection.

### Autocomplete and Notes

Text input can offer suggestions from an array, vector, or synchronous closure:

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

Down selects a suggestion, Tab accepts it, and Enter submits the answer. Suggestions do not restrict the answer; use validation when needed. Suggestion callbacks run on the prompt's blocking worker and should return promptly. `.placeholder(...)` displays a hint without making it a default. Placeholder and autocomplete options apply only to `ask`; search applies only to choice menus. Unsupported combinations return `PromptError::InvalidConfiguration` when awaited.

Use `console.note("Next steps", "Review your configuration, then run the import.")?` for a titled message on stderr. Notes use Cliclack's terminal presentation and plain text when redirected, captured, or color is disabled.

Prompts write to stderr, leaving stdout available for command results. They require terminal stdin and stderr, so piping stdout still permits interaction. Input runs on a blocking worker, leaving the async runtime free for application services. Await each prompt to completion: the worker can't be interrupted, so a prompt future dropped early, such as by `tokio::time::timeout`, leaves the terminal prompt waiting for input.

Pass the global `--no-interaction` option (or `-n`) to use defaults without asking. When stdin or stderr is redirected, the same behavior applies automatically. Every prompt requires an explicit `.default(...)` in this mode; without one, it returns `PromptError::NonInteractive`, which produces status `1` when propagated. This includes confirmations: specify `.default(false)` when declining is appropriate for unattended execution.

Ctrl+C cancels a prompt. Escape dismisses visible autocomplete suggestions, previews multiline editing, or cancels the prompt otherwise. Cancellation returns `PromptError::Cancelled`; propagating this error exits with status `130` without reporting an application failure.

For custom terminal UI, `console.is_interactive()` checks whether real terminal stdin and stderr are available. It returns false in captured tests and with `--no-interaction`; scripted answers to the console's built-in prompt helpers still work in tests.

<a name="showing-progress"></a>
## Showing Progress

Use a spinner when the amount of work is unknown, or a progress bar with a total:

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

`advance` saturates at the total. `position` and `length` expose the completed count and optional total; spinners have no total. `with_message` updates the active label and `with_hint` displays subdued text below the bar. Both return `&mut Self` for chaining; an empty hint clears it. Finish a handle with `finish`, `cancel`, or `fail`. These consume the handle; cancellation and failure messages do not choose the command's exit status. Return a status or error from your handler separately.

Progress handles borrow the console until they finish, keeping other console output and prompts from interfering with the active display. An unfinished handle cleans up and prints a cancellation message when dropped, including when work returns an error, panics, or its future is cancelled. Output goes to stderr. Redirected streams, captured tests, `NO_COLOR`, and `--no-interaction` use plain start and finish messages without per-tick output.

### Processing Collections

Use `progress_each` to process a collection and advance automatically after each successful callback:

```rust
let updated = console.progress_each("Updating users", users, |user, mut progress| async move {
    progress
        .with_message(format!("Updating {}", user.name))
        .with_hint(format!("Created on {}", user.created_at));

    update_user(user).await
}).await?;
```

The callback returns `laravel::Result<T>`, and `progress_each` returns a `Vec<T>` in input order. Items run sequentially. The total comes from the input's `ExactSizeIterator`: vectors, arrays, slices and ranges with a known length work without collecting another copy. For streams or iterators with an unknown length, use a spinner or manual progress handle.

The callback always receives an owned `ProgressUpdate`, which can move into its async block. It offers `with_message`, `with_hint`, `position` and `length`; the helper controls advancing and finishing. Use `|item, _progress|` when you don't need presentation updates. At callback entry, `position` counts previously completed items. The same application context is active throughout the operation.

The first callback error stops iteration, leaves the failed item uncounted, and returns the original error after cleaning up the bar. Prompt cancellation uses the cancellation style; a panic or dropped future also cancels the display. An updater retained beyond completion cannot restart or change the finished display. The successful completion message is the original label; hints appear only while work is active. Redirected and captured output remains limited to start and finish lines.

You can also update a manual bar or spinner:

```rust
progress.with_message("Importing users").with_hint("Saving profiles...");
```

### Running Work with a Spinner

Use `spin` to run an async closure and return its result while displaying a spinner:

```rust
let connection = console.spin("Connecting...", || async {
    service.connect().await
}).await?;
```

The closure returns `laravel::Result<T>`. It runs once on the command's task, so application helpers and injected services work as usual. On success, the spinner finishes with its original label. On error, it displays a failure message and returns the original error; prompt cancellation displays a cancellation message. A panic or dropped future also clears the spinner. The console stays borrowed during the closure, so complete prompts before starting it. Async work should yield to keep the command responsive.

### Grouped Progress

Use `progress_group` to show several progress bars and spinners under a common heading. Each child uses the same methods as a standalone progress handle, and multiple children can remain active together:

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

Finish or drop all children before finishing the group. The group borrows the console until it finishes, and each child borrows the group. Use `finish`, `cancel`, or `fail` for the group's final message. Interactive groups end with a styled closing message and a blank line before the next activity. Cliclack renders a common final status for the entire group: child failures take precedence over cancellation, which takes precedence over success. These display states do not set the command's exit status.

Unfinished children and groups cancel on drop, including on errors, panics and cancellation. Captured and redirected output writes the heading and each child's start/finish messages without animation. Applications using `tokio::join!` need a Tokio dependency with the `macros` feature.

Try these features together in the framework's example:

```shell
cargo run --example console -- console:showcase
```

### Stopping Long-Running Work

After prompts are complete, use `console.shutdown()` to wait for Ctrl+C or SIGTERM on Unix. It uses the server's signal handling. Create the future before borrowing the console for progress:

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

The signal branch drops the work future. Use a [trap callback](#trapping-signals) when work should finish its current item and clean up before stopping. Captured tests never install signal handlers; their `console.shutdown()` future remains pending. Applications using `tokio::select!` directly need a Tokio dependency with the `macros` feature.

<a name="trapping-signals"></a>
## Trapping Signals

Use `self.trap(signals, callback)?` to register a callback for a signal. Import the `Command` trait to make this method available. Registrations belong to the current command invocation; no guard or explicit listener is needed.

For example, a Unix worker command can request a graceful stop on Ctrl+C or SIGTERM:

```rust
use laravel::console::{Command, Console, Signal, clap};
use laravel::container::Inject;

#[derive(clap::Parser)]
#[command(name = "work", about = "Process pending jobs")]
pub struct Work;

#[laravel::console::command]
impl Work {
    async fn handle(self, worker: Inject<Worker>, console: &mut Console) -> laravel::Result<()> {
        let stopping_worker = worker.clone();

        self.trap([Signal::Interrupt, Signal::Terminate], move |_| {
            stopping_worker.request_stop();
        })?;

        worker.run().await?;
        worker.flush().await?;

        console.info("Stopped cleanly.")?;
        Ok(())
    }
}
```

`Worker` is your application's service. Its `request_stop` method tells `run` to finish its current job and return. The callback requests that stop; the handler awaits it and performs asynchronous cleanup through `flush`. The framework does not automatically cancel the handler or choose an exit status. Returning `Ok(())` is a successful graceful stop; returning `PromptError::Cancelled` exits with status `130`.

`Signal::Interrupt` supports Ctrl+C on Unix and Windows. For portable Ctrl+C-only handling, pass that single signal:

```rust
self.trap(Signal::Interrupt, move |_| worker.request_stop())?;
```

On Unix, the named signals are `Interrupt`, `Terminate`, `Hangup`, `Quit`, `User1` and `User2`. Pass `Signal::Unix(number)` for another supported Unix signal; numbers matching a named signal are delivered as that named variant. Registration returns an error for an empty selection, an unsupported or uncatchable signal, or an OS failure. Signals such as SIGKILL and SIGSTOP cannot be trapped, and fatal fault signals such as SIGSEGV are rejected.

Traps also support actions other than shutdown:

```rust
self.trap(Signal::Hangup, move |_| settings.request_reload())?;
```

Here, `request_reload` is another application-defined method. Signal callbacks are synchronous `FnMut` closures: they may retain mutable state between calls, but must own their captures and cannot borrow the handler's `self` or console. Cloning an injected service shares that service with the callback.

Callbacks run on the command's task, in its [application context](context.md), while it waits for asynchronous work. Framework helpers such as `config` and `resolve` are available. Keep callbacks short and await cleanup in the handler. A synchronous loop that never yields prevents callbacks from running; CPU-intensive loops should yield between batches or move blocking work to a separate worker. Register traps after interactive prompts have finished; trapping Ctrl+C does not change prompt cancellation behavior.

Multiple `trap` calls are additive. Every matching callback runs in registration order, and repeated signals invoke the callbacks again. Selecting the same signal twice in one trap does not duplicate its callback. OS notifications may coalesce, so callbacks should not depend on receiving an exact count of signals. Trapping Ctrl+C does not add an automatic second-press force-exit policy.

Callbacks are removed when the command returns, fails, panics, or its future is cancelled. A callback panic is reported like a handler panic and produces exit status `1`. Async callbacks are not supported; propagate cleanup errors from the handler normally.

Real OS signals affect the process. If several command invocations are active, each receives its matching signals. Nested invocations own separate registrations. When no Omega listener remains, a signal's default OS action applies, including normal termination. Omega retains its underlying OS hooks to coordinate this behavior with the server and `console.shutdown()`; it does not restore previous third-party signal handlers. Use the framework's signal APIs consistently for signals it manages.

<a name="registering-commands"></a>
## Registering Commands

Register application commands in `src/app.rs`:

```rust
Application::configure()
    .with_commands(|commands, _config| {
        commands.add::<SendEmails>();
    })
```

The skeleton keeps one command per file in `src/console/`. Declare each module and register its command in `src/console/mod.rs`; `src/app.rs` already connects that registration function with `.with_commands(console::commands)`. For example, after adding `src/console/send_emails.rs`:

```rust
mod send_emails;

use laravel::config::Config;
use laravel::console::Commands;

pub(crate) fn commands(commands: &mut Commands, _: &Config) {
    commands.add::<send_emails::SendEmails>();
}
```

Keep existing registrations, such as `Inspire`, alongside your new command.

Packages register commands through their [service provider](providers.md#the-commands-method):

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
}
```

Configuration is final during registration, but services have not booted yet. Framework commands register first, then every provider's `register` runs before the application's `with_commands` callbacks, wherever those callbacks appear in the builder. Registering a command name again replaces its definition, handler and aliases, including its entry in listings and help.

`cargo run -- list` includes registered commands and their descriptions. `cargo run -- help mail:send` displays a registered command's help.

To run commands on a recurring schedule, register them with `with_schedule` or `Registrar::schedule()`. The built-in `schedule:run`, `schedule:list` and `schedule:work` commands are described in [Task Scheduling](scheduling.md).

<a name="inspecting-registered-commands"></a>
## Inspecting Registered Commands

Use `laravel::console::commands()` to inspect the current application's complete Clap definition:

```rust
let definition = laravel::console::commands();

for command in definition.get_subcommands() {
    console.line(command.get_name())?;
}

let mail = definition.find_subcommand("mail:send");
```

The definition includes framework, package and application commands, with their final descriptions, aliases, arguments, defaults, global options and help. Registering a replacement changes both execution and this metadata. The helper returns an owned copy; modifying it does not change registration.

The helper works in command handlers, HTTP handlers and `Application::scope`. CLI invocations retain their executable name for help and usage; other application contexts use `app`. Calling it outside an application context is a programmer error. The framework's `list` and `help` commands use this same helper.

<a name="testing-commands"></a>
## Testing Commands

Import `MakesConsoleRequests` to execute a registered command in-process:

```rust
use laravel::testing::MakesConsoleRequests;

app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_error_output_contains("Sent.");
```

Each invocation boots normally, uses a fresh context, and captures stdout and stderr independently. It does not install logging, handle process signals, export `.env` into the process environment, start a subprocess or wait for [background work](#background-work) the command started.

The string form supports quoting and escapes without executing a shell or expanding variables. Use `command_args(["mail:send", "42", "--queue=high"])` for exact arguments, including OS strings for non-UTF-8 paths. The result provides `output`, `error_output`, `exit_code`, `assert_exit_code`, `assert_failed` and `assert_error_output_contains`. Use `output` and `assert_output_contains` for `line` and tables; use `error_output` and `assert_error_output_contains` for `info`, `warn`, `error`, `step` and `success` messages.

Supply prompt answers before awaiting the command:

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

Expectations match the question text, prompt type and invocation order. Unused expectations, unexpected prompts, answers outside a choice's options and other prompt errors, such as an invalid default, fail the test automatically, even if the command catches the error. The failure includes the command's exit status and both output streams, so an invalid argument or boot failure that kept the command from asking is visible. Without scripted answers, tests use noninteractive defaults. `questions()` returns every requested question in order. Prompt rendering is separate from captured stdout and stderr.

Use `expects_password` and `expects_multiselect` for the additional input types:

```rust
app.command("user:create")
    .expects_password("Password?", "test-password")
    .expects_multiselect("Which roles?", ["editor", "viewer"])
    .await
    .assert_successful();
```

Autocomplete uses `expects_question`, and searchable single choices use `expects_choice`. Scripted answers must pass the command's validation; invalid answers fail the test even when the command handles the validation error. Notes and progress messages are captured on stderr without terminal styling.

For typed menus, supply the actual stored values. These examples use the `Environment` enum above and a command that asks both questions:

```rust
app.command("setup")
    .expects_choice("Environment?", Environment::Staging)
    .expects_multiselect("Records?", [10u64, 20u64])
    .await
    .assert_successful();
```

Typed expectations must use the menu's value type, including the numeric type (`20u64`, rather than `20u32`). Wrong types fail with a diagnostic naming the question and both types, including for empty multiselect answers. String expectations work with both owned and borrowed string menus. Test answers must be owned or static; convert dynamically borrowed text with `.to_owned()`. Invalid values, duplicates, and rejected validation still fail automatically.

Deliver simulated signals to command traps with `sends_signal`:

```rust
use laravel::console::Signal;

app.command("work")
    .sends_signal(Signal::Interrupt)
    .await
    .assert_successful();
```

The runner delivers each signal once a matching trap has registered and the handler yields. Chain `sends_signal` calls to deliver multiple notifications in order, including repeated signals. They reach this invocation's callbacks only; they do not install OS handlers or signal the test process. Unused signals fail the test after the command ends, including when the handler fails. This tests the command's stop request, completion of its current work and cleanup through the normal runner.

Framework, package and application commands share the same runner. For example, test route listing or inspect a generated key without starting a subprocess:

```rust
app.command("route:list --json --path=users").await.assert_successful();
app.command("key:generate --show").await.assert_successful();
```

Commands still perform their normal work: `key:generate` without `--show` writes `.env` in the working directory. Test file-writing commands in a subprocess with an isolated working directory. The built-in `serve` command requires the application's binary and returns status `1` in-process; `serve --help` remains testable. Use [HTTP tests](testing.md#making-requests) to exercise the application without opening a socket or installing process signal handlers.

<a name="serving-your-application"></a>
## Serving Your Application

The `serve` command, which runs when you don't name a command, boots your application and serves it on `127.0.0.1:8000`, until you press Ctrl+C:

```shell
cargo run
cargo run -- serve --host=0.0.0.0 --port=8080
```

All commands use typed argument parsing. Unknown options, missing option values and invalid ports produce an error with exit status `2`, rather than being ignored. `--help` and `help <command>` show the registered command's help.

The host and port come from the `server` section of your [configuration](configuration.md#the-built-in-sections), set by the `SERVER_HOST` and `SERVER_PORT` environment variables, and the options override them. In a container, listen on every interface with `SERVER_HOST=0.0.0.0`. If your application can't boot, such as when a service fails to build, the command explains why and exits, rather than serving a broken application.

<a name="stopping-gracefully"></a>
### Stopping Gracefully

When the server is told to stop, by Ctrl+C or by the `SIGTERM` that process managers, container orchestrators and deploy tools send, it stops accepting connections and gives requests in progress time to finish:

```text
INFO laravel::server: Stopping: finishing requests in progress, for up to 20s
INFO laravel::server: Stopped
```

[Event streams](responses.md#event-streams), which may stay open indefinitely, end as the server begins to stop, and browsers reconnect to the new one. After `SERVER_SHUTDOWN_TIMEOUT` seconds, 20 by default, unfinished handlers return `503` and remaining response bodies are cut off. Keep this deadline below your process manager's termination grace period, so the application has time to stop itself.

Initialized [database pools](database.md#laziness-and-dynamic-connections) close after requests and admitted background work finish, using the same grace period. At the deadline, pool admission closes and remaining work gets up to one additional second to release connections. A native lease held by application code cannot prevent the server from returning indefinitely. Unused database definitions are never opened for cleanup.

`Application::run` also closes pools before its runtime exits after a console command, once the command's [background work](#background-work) finishes or is cut off. Blocking work, such as a `task::spawn_blocking` closure, can't be cut off; the process waits up to one more second for it, then exits without it. Nested commands and captured command tests leave the application usable. When serving an extracted Axum router yourself, drain your work and call `DatabaseManager::shutdown()` with your own deadline.

<a name="logging"></a>
## Logging

Every command installs your application's [logger](logging.md) first, from its `logging` configuration. If a channel can't be written, such as a `daily` channel whose `storage/logs` directory isn't writable, the command stops with exit status `1` and says why, rather than running without logs. While serving, your application logs a line for every request, with its status and duration, along with any failures. `LOG_LEVEL`, or `RUST_LOG`, controls what's shown, `info` by default:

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
| `-v`, `-vv`, `-vvv` | Shows each route's middleware using global verbosity. |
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

If you'd rather serve your application from code of your own, such as alongside other services in one process, use `serve`. Unlike `Application::run`, this async entry point doesn't load `.env` into the process environment or install logging. It still reads `.env` for the application's typed configuration.

```rust
#[tokio::main]
async fn main() -> std::io::Result<()> {
    app::create().serve("0.0.0.0:8080").await
}
```

Or take the underlying Axum router, and serve it however you like. Boot the application first, so its services are ready before the first request:

```rust
let app = app::create();
app.boot().await?;

let router = app.into_router();
```

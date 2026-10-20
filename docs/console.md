# Console

- [Introduction](#introduction)
- [Writing commands](#writing-commands)
    - [Arguments and options](#arguments-and-options)
    - [Command dependencies](#command-dependencies)
    - [Command structs](#command-structs)
    - [Output and exit status](#output-and-exit-status)
    - [Background work](#background-work)
- [Quiet and verbose output](#quiet-and-verbose-output)
- [Interacting with users](#interacting-with-users)
    - [Multiline input](#multiline-input)
    - [Passwords and validation](#passwords-and-validation)
    - [Option labels and hints](#option-labels-and-hints)
    - [Typed choices](#typed-choices)
    - [Multiple and searchable choices](#multiple-and-searchable-choices)
    - [Autocomplete and notes](#autocomplete-and-notes)
    - [Running unattended](#running-unattended)
- [Showing progress](#showing-progress)
    - [Processing collections](#processing-collections)
    - [Running work with a spinner](#running-work-with-a-spinner)
    - [Grouped progress](#grouped-progress)
    - [Stopping long-running work](#stopping-long-running-work)
- [Trapping signals](#trapping-signals)
- [Registering commands](#registering-commands)
- [Inspecting registered commands](#inspecting-registered-commands)
- [Testing commands](#testing-commands)
- [Serving your application](#serving-your-application)
    - [Stopping gracefully](#stopping-gracefully)
    - [Logging](#logging)
- [Listing routes](#listing-routes)
- [Generating an encryption key](#generating-an-encryption-key)
- [Serving the application yourself](#serving-the-application-yourself)

<a name="introduction"></a>
## Introduction

In Laravel Omega, your application's own binary is its console. Run it without a command and it serves your application. Give it a command and it runs that command instead:

```shell
cargo run                          # serve the application
cargo run -- route:list            # run a command
cargo run -- list                  # list every command
cargo run -- help route:list       # show a command's help
cargo run -- --help                # show console help
```

The `--` tells Cargo that the rest of the arguments are for your application rather than for Cargo.

`list`, `help`, and `--help` show the same command listing. Commands without a namespace appear first, followed by groups named after the first segment before `:`. Groups and commands sort alphabetically. Listings and command help use color on a terminal and plain text when redirected or when `NO_COLOR=1` is set.

Because commands run inside your application's binary, they see its routes, configuration, and providers. Every invocation boots the application first, even for help and listings, and gives the command a fresh [application context](context.md), so `config`, `resolve`, URLs, and `once` all work. Booting runs the providers' boot hooks but doesn't build services that nothing resolves, so a command that never uses the database never connects to it. A command has no HTTP request, so request-only helpers aren't available. If the application fails to boot, the command exits with status `1`.

<a name="writing-commands"></a>
## Writing commands

A command is an async function marked with `#[command]` and named as you'd type it. Its arguments are the command's input. [clap](https://docs.rs/clap/latest/clap/_derive/), which Laravel Omega re-exports, parses them from the command line into typed values:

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
    console.info("Sent.");

    Ok(())
}
```

You don't need to register it. Your application finds its commands by itself, as described in [Registering commands](#registering-commands). Run it like any other command:

```shell
cargo run -- mail:send 42 --queue=high
cargo run -- mail:send --help
```

The function's doc comment becomes the command's description in `list` and `--help`, and its first paragraph is the summary. Each argument's doc comment describes that argument.

<a name="arguments-and-options"></a>
### Arguments and options

A plain argument, like `user`, is a positional argument. `#[arg(..)]` takes any of clap's [argument options](https://docs.rs/clap/latest/clap/_derive/#arg-attributes). For example, `#[arg(long)]` makes the argument an option, `#[arg(short, long)]` adds a short flag, and `default_value`, `value_enum`, `env`, and the rest work as they do on a clap struct. The argument's type decides how it appears on the command line:

| Type | On the command line |
| --- | --- |
| `u64`, `String`, `PathBuf`, and other parsed types | A required value |
| `Option<T>` | An optional value |
| `bool` with `#[arg(long)]` | A switch, such as `--force` |
| `Vec<T>` | A repeated value, such as `--cc a@example.com --cc b@example.com` |
| An enum deriving `clap::ValueEnum`, with `#[arg(value_enum)]` | One of its variants, listed in `--help` |
| A struct deriving `clap::Args`, with `#[command(flatten)]` | A group of options several commands share |

Options for the command itself follow its name, such as an alias, a hidden command, or help text shown after the options:

```rust
#[command("mail:send", visible_alias = "mail", after_help = "Emails are queued.")]
```

Any of clap's [command options](https://docs.rs/clap/latest/clap/_derive/#command-attributes) work there. For options that can't be used together, add `conflicts_with = "other"` to one of them. When you derive clap's traits, import `clap` from `laravel::console`. You don't need your own clap dependency.

<a name="command-dependencies"></a>
### Command dependencies

Besides its input, a command may take one `&mut Console` for [output](#output-and-exit-status) and prompts, one `&Application`, [services](container.md) as `Inject<T>`, and [config sections](configuration.md#your-own-config-sections) as `Section<T>`, in any order. These parameters aren't command-line arguments. If a service isn't registered, the command fails with instructions to register it.

The function stays an ordinary function, so you can call it yourself. Define command functions at the top level of a module, not inside another function.

Keep commands focused on coordinating input, services, and output, and put reusable behavior in [services](container.md), as you would for HTTP handlers.

<a name="command-structs"></a>
### Command structs

A command can also be a struct that derives `clap::Parser`, with `#[command]` on the impl that holds its `handle` method. The struct's fields are the input, and `handle` takes the same dependencies as a command function. Unlike command functions, command structs need [registering](#registering-commands) with `add`:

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
        console.info("Sent.");

        Ok(())
    }
}
```

<a name="output-and-exit-status"></a>
### Output and exit status

The console separates messages from results. Messages go to stderr. On a color-enabled terminal, each message uses Cliclack's default marker and color: a blue dot for info, a green solid diamond for success, a green hollow diamond for a step, a yellow triangle for a warning, or a red square for an error. The message text keeps the terminal's normal color. Continuation lines align under the text, without connecting rails or extra blank lines. Interactive prompts and progress groups keep their connected Cliclack presentation.

```rust
console.info("Importing users...");
console.warn("Skipping a duplicate.");
console.error("Could not read users.csv.");
console.step("Installing dependencies...");
console.success("Installed.");
```

Results go to stdout through `line`, without styling, so they stay clean when piped. Use `new_line` for a blank line:

```rust
console.line("Import complete.");
console.new_line();
console.line("Next steps...");
```

`console.table` also writes to stdout. The header and each row are arrays of the same length, so the compiler checks the cell count, while the number of rows can vary at runtime. Tables wrap to the terminal's width:

```rust
console.table(["Name", "Queue"], [["Taylor", "high"], ["Jess", "default"]]);
```

The console drops styling when output is redirected or captured in tests, when `NO_COLOR=1` is set, or when `TERM=dumb`.

Built-in messages use square brackets for identifiers, such as `Cache store [redis] is not defined.` Common argument errors follow the same convention, such as `Unknown command [route:lis].` and `Unexpected argument [--por].`, without suggestion tips. Invalid values have a separate headline, followed by the parser or validator's unchanged detail. Available choices and usage remain visible when supplied by the parser. Argument errors exit with status `2`, including in quiet mode.

Command help uses the same expanded layout through `help <command>`, `<command> --help`, and `<command> -h`. Route and schedule listings write compact JSON to stdout with `--json`. Empty text listings show an info message on stderr and leave stdout empty; empty JSON listings write `[]` to stdout.

### Inline markup

Use `markup` to write a styled line to stdout. `line` remains literal: it does not parse tags or change supplied escape sequences.

```rust
console.markup("<fg=sky-400>Hello, Taylor.</>");
console.markup("<fg=black;bg=cyan> Notice </>");
console.markup("<fg=emerald-400;options=bold>Ready</>");
console.markup("<fg=#ff8800;options=bold,underscore>Important</>");
```

Tags accept `fg`, `bg`, and `options`, separated by semicolons. Close each tag with `</>`. Nested tags inherit the outer foreground, background, and options; closing the inner tag restores the outer style. Formatting ends at each `markup` call, even if a closing tag is missing.

- **ANSI colors:** `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white`, `gray`, and `bright-red` through `bright-white`. These use the terminal's own palette, not fixed RGB values.
- **Tailwind shades:** all 26 default color families and their 11 shades (`50`, `100` through `900`, `950`), such as `sky-400`, `emerald-400`, and `mauve-500`.
- **Hex colors:** `#rgb` or `#rrggbb`, case-insensitive.
- **Options:** `bold`, `underscore`, `blink`, `reverse`, and `conceal`, separated by commas. Nested options are additive. Terminal support for individual options varies; `conceal` is not a security boundary.

The bundled palette is pinned to [Tailwind CSS v4.3.3](https://github.com/tailwindlabs/tailwindcss/blob/v4.3.3/packages/tailwindcss/theme.css). Its OKLCH values are converted to 8-bit sRGB with out-of-gamut channels clipped. No Node or Tailwind installation is needed at runtime. Application CSS themes, utility classes, opacity modifiers, and semantic tags such as `<info>` are not parsed.

True-color terminals receive RGB colors. Otherwise RGB colors use the nearest standard xterm 256-color entry when `TERM` contains `256color`, or a nearest ANSI color on other color terminals. The ANSI approximation depends on the terminal's configured palette. Terminal capability detection uses the `console` crate. Captured tests, redirected stdout, a nonempty `NO_COLOR`, and `TERM=dumb` receive plain text with recognized tags removed, regardless of color-forcing environment variables. `markup` follows `line`'s quiet-mode and write-error behavior and never writes to stderr.

#### Literal and untrusted text

Use a backslash before `<` to render a literal tag, and `\\` for a literal backslash. Escape interpolated text with `escape_markup`:

```rust
use laravel::console::escape_markup;

console.markup(r"Literal: \<fg=red>not styled\</>");
console.markup(format!("<fg=sky-400>Hello, {}.</>", escape_markup(&name)));
```

`markup` and `escape_markup` remove raw terminal escape sequences and control characters other than newlines and tabs. Use `line` when you deliberately need to write raw terminal sequences. Unknown or invalid tags (including unknown colors/options, repeated attributes, or extra whitespace) remain visible, together with their matching `</>`; they do not change formatting. An unmatched `</>` and an incomplete tag remain literal. Tag names and attributes are case-sensitive. Backslashes before other characters remain unchanged. Only recognized tags are stripped in plain output, so invalid markup is visible for diagnosis.

### Exit status and write failures

A handler that returns `()` or `Ok(())` exits with status `0`. To choose another status, return `u8` or `laravel::Result<u8>`. Errors and panics print their message to stderr, exit with status `1`, and follow your [exception reporting](errors.md#reporting-errors) policy. Invalid arguments exit with status `2`. If nothing reads the output, as in `cargo run -- route:list | head`, the command ends quietly with status `141`, as `SIGPIPE` would, and reports no error.

The built-in stdout and stderr log channels omit the duplicate exception log for an error the console already displays. File channels, custom logging layers, and exception reporters still receive the error. Other log events remain unchanged. Verbosity flags do not add diagnostic details to the error message.

The output methods don't return errors. If a write to stdout or stderr fails, the console skips later writes to that stream, and the command fails with the error when it returns. A command that writes in a long loop can call `ensure_written` to stop as soon as nothing reads its output:

```rust
for user in users {
    console.line(&user.email);
    console.ensure_written()?;
}
```

<a name="background-work"></a>
### Background work

A command can start [background work](tasks.md#managed-background-work) with `task::background` or `event::dispatch_background`, including from [scheduled callbacks](scheduling.md). When the command finishes, the application stops accepting new background work and waits for the work that's already running before the process exits:

```rust
async fn handle(self, console: &mut Console) -> laravel::Result<()> {
    task::background(async { laravel::resolve::<Metrics>().await?.flush().await })?;
    console.success("Imported.");
    Ok(())
}
```

The wait lasts up to `SERVER_SHUTDOWN_TIMEOUT`, 20 seconds by default. The server uses the same grace period when [stopping gracefully](#stopping-gracefully). The application cuts off work that is still running at the deadline, or when Ctrl+C or `SIGTERM` arrives during the wait, and logs a warning. A command without background work exits immediately.

Background failures go to your [exception handler](errors.md#reporting-errors), as on the server, but never change the command's exit status. Nested invocations and [command tests](#testing-commands) don't wait.

<a name="quiet-and-verbose-output"></a>
## Quiet and verbose output

Every command accepts the global `--quiet` (`-q`) and `--verbose` (`-v`) options, before or after the command name, without declaring fields for them:

```shell
cargo run -q -- mail:send 42 -v
cargo run -q -- mail:send 42 -vv
cargo run -q -- mail:send 42 -vvv
cargo run -q -- mail:send 42 --quiet
```

The `-q` before `--` quiets Cargo's build messages. The options after `--` apply to your application.

| Option | `Verbosity` | Output |
| --- | --- | --- |
| `-q`, `--quiet` | `Quiet` | Errors only. |
| None | `Normal` | Ordinary messages and progress. |
| `-v`, `--verbose` | `Verbose` | Also includes verbose details. |
| `-vv` | `VeryVerbose` | Also includes very verbose details. |
| `-vvv` or higher | `Debug` | Also includes debugging details. |

The detail methods write plain lines to stderr, and each one shows only at its level or higher:

```rust
console.info("Importing users...");
console.verbose("Reading users.csv");
console.very_verbose("Checking each user record");
console.debug("Using the configured importer");
console.success("Import complete.");
```

When a diagnostic is expensive to produce, check the level first:

```rust
if console.is_verbose() {
    console.table(["Stage", "Duration"], timings);
}
```

`is_verbose()`, `is_very_verbose()`, and `is_debug()` return true at their level and above, and `is_quiet()` checks for quiet mode. For an exact level, compare `console.verbosity()` with a `laravel::console::Verbosity` variant.

Quiet mode hides everything except `console.error` and command failures, including tables, help, and progress, though the work behind a progress display still runs. It doesn't change exit statuses, error reporting, or [logging](logging.md). You can't combine quiet and verbose. The framework reserves the `quiet`, `verbose`, and `no-interaction` options, including `-q`, `-v`, and `-n`, so your commands can't define their own.

<a name="interacting-with-users"></a>
## Interacting with users

Your commands can ask questions with `ask`, `confirm`, and `choice`. Prompts use [Cliclack](https://github.com/fadeevab/cliclack). Text answers are editable, confirmations take yes or no, and choices show an arrow-key menu:

```rust
let name = console.ask("What is your name?").default("Taylor").await?;
let queue = console.choice("Which queue?", ["default", "high"]).default("default").await?;

if console.confirm("Send the emails?").default(false).await? {
    mailer.send_marketing(&name, &queue).await?;
}
```

`ask` and `choice` return strings, and `confirm` returns a boolean. A choice's default is a value, not an index, and must be one of the options. Options must be unique, and an empty menu is an error.

Prompts write to stderr, so stdout stays free for results and can be piped. Pressing Ctrl+C cancels a prompt with `PromptError::Cancelled`. If you propagate that error, the command exits with status `130` without reporting a failure.

> [!WARNING]
> Always await a prompt to completion. Input runs on a worker that can't be interrupted, so if a prompt future is dropped early, for example by `tokio::time::timeout`, the terminal keeps waiting for input.

<a name="multiline-input"></a>
### Multiline input

Add `.multiline()` to `ask` for a longer answer:

```rust
let description = console.ask("Describe your project")
    .multiline()
    .placeholder("What does it do?")
    .required(true)
    .await?;
```

Enter inserts a newline. Press **Escape** to preview the answer and **Enter** to submit it, or keep typing to resume editing. Pressing Escape from the preview cancels the prompt. Multiline answers support the same defaults and validation as other text, but you can't combine them with autocomplete.

<a name="passwords-and-validation"></a>
### Passwords and validation

Use `password` for masked input. Text and password prompts accept empty answers unless you call `required(true)`, which also rejects whitespace. A required confirmation must be answered "Yes". For other checks, add a `validate` callback:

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

On a terminal, the user can correct an invalid answer. Defaults and scripted test answers must pass the same validation. Validation callbacks are synchronous, must be `Send + Sync + 'static`, and run in the command's application context, so `config` works. Resolve any services they need before you ask.

Password defaults stay hidden, and the console redacts answers from debug output. Keep passwords out of your own output and validation messages.

<a name="option-labels-and-hints"></a>
### Option labels and hints

When an option's label should differ from the value you store, pass `Choice` options. Each one can also carry a `hint`:

```rust
use laravel::console::Choice;

let environment = console.choice("Environment?", [
    Choice::new("production", "Production").hint("Live customer traffic"),
    Choice::new("staging", "Staging").hint("Testing environment"),
]).default("staging").await?;
```

This prompt returns `"production"` or `"staging"`. Defaults, validators, and test answers all use values, never labels. Labels may repeat, but values must be unique.

<a name="typed-choices"></a>
### Typed choices

`Choice<T>` keeps your value's type, so menus can return enum variants, IDs, or other application values directly:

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
### Multiple and searchable choices

Use `multiselect` to let the user pick several values. Space toggles an option and Enter submits:

```rust
let roles = console.multiselect("Which roles?", ["admin", "editor", "viewer"])
    .searchable()
    .default(["editor"])
    .await?;
```

With string options, `multiselect` returns a `Vec<String>` in menu order. An empty selection is allowed unless you set `required(true)`. Defaults must belong to the menu and can't contain duplicates. To default to nothing, pass an explicit empty default such as `.default(Vec::<String>::new())`.

Add `.searchable()` to `choice` or `multiselect` to filter options as the user types. Both accept `.validate(...)`, and a rejected selection reopens the menu.

<a name="autocomplete-and-notes"></a>
### Autocomplete and notes

Text prompts can suggest answers from an array, a vector, or a synchronous closure:

```rust
let language = console.ask("Language?")
    .autocomplete(["Rust", "Go", "TypeScript"])
    .default("Rust")
    .await?;

let project = console.ask("Project?")
    .autocomplete(move |query: &str| {
        projects.iter().filter(|name| name.starts_with(query)).cloned().collect()
    })
    .await?;
```

Down selects a suggestion, Tab accepts it, and Enter submits. Suggestions don't restrict the answer, so add validation if you need it, and keep suggestion closures fast. `.placeholder(...)` shows a hint without making it the default.

Placeholders and autocomplete apply only to `ask`, and search applies only to menus. Unsupported combinations return `PromptError::InvalidConfiguration`.

To show a titled message on stderr, use a note:

```rust
console.note("Next steps", "Review your configuration, then run the import.");
```

<a name="running-unattended"></a>
### Running unattended

Pass `--no-interaction`, or `-n`, to answer every prompt with its default. The console does the same when stdin or stderr isn't a terminal. In this mode, every prompt needs an explicit `.default(...)`, including confirmations. A prompt without one returns `PromptError::NonInteractive`, which exits with status `1`.

Quiet mode doesn't skip prompts, so combine both options for unattended runs:

```shell
cargo run -q -- mail:send 42 --quiet --no-interaction
```

For your own terminal UI, `console.is_interactive()` tells you whether a real terminal is available. It returns false with `--no-interaction` and in tests.

<a name="showing-progress"></a>
## Showing progress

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

`message` updates the label, `hint` shows subdued text below the bar, and the two calls chain:

```rust
progress.message("Importing users").hint("Saving profiles...");
```

`position` and `length` report the progress so far and the total. End a display with `finish`, `cancel`, or `fail`. These methods change only what's displayed. To set the exit status, return a status or error from your handler.

A progress display borrows the console until it ends, so other output can't interrupt it. If the display is dropped unfinished, for example when your handler returns an error, it cleans up and shows a cancellation message. When stderr is redirected or captured, or with `--no-interaction`, progress prints plain start and finish lines. Input doesn't affect this, so `cat users.csv | cargo run -- users:import` still animates in a terminal.

<a name="processing-collections"></a>
### Processing collections

`progress_each` processes a collection one item at a time and advances after each successful callback:

```rust
let updated = console.progress_each("Updating users", users, |user, mut progress| async move {
    progress
        .message(format!("Updating {}", user.name))
        .hint(format!("Created on {}", user.created_at));

    update_user(user).await
}).await?;
```

The callback returns `laravel::Result<T>`, and `progress_each` returns a `Vec<T>` in input order. The total comes from the input's `ExactSizeIterator`, so vectors, arrays, slices, and ranges work directly. For streams or iterators of unknown length, use a spinner or a manual progress bar.

The `progress` argument updates the display's message and hint. Name it `_progress` if you don't need it. The first error stops iteration, and `progress_each` returns that error unchanged.

<a name="running-work-with-a-spinner"></a>
### Running work with a spinner

`spin` runs an async closure behind a spinner and returns its result:

```rust
let connection = console.spin("Connecting...", || async {
    service.connect().await
}).await?;
```

The closure returns `laravel::Result<T>` and runs on the command's task, so injected services and helpers work as usual. If the closure fails, the spinner shows a failure message and `spin` returns the error. The console stays borrowed while the closure runs, so finish any prompts first.

<a name="grouped-progress"></a>
### Grouped progress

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

Each child works like a standalone progress display. Finish or drop every child before you finish the group. The group's final status shows a failure if any child failed, and otherwise a cancellation if any child was cancelled. To use `tokio::join!`, add a Tokio dependency with the `macros` feature.

The framework's `console` example shows these features together:

```shell
cargo run --example console -- console:showcase
```

<a name="stopping-long-running-work"></a>
### Stopping long-running work

`console.shutdown()` waits for Ctrl+C, or for `SIGTERM` on Unix. Create the future before a progress display borrows the console:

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

When the signal arrives, `tokio::select!` drops the work future. If the work should finish its current item and clean up first, use a [trap](#trapping-signals) instead. In tests, the `shutdown()` future never completes.

<a name="trapping-signals"></a>
## Trapping signals

Operating systems send signals to ask a process to stop, reload, or react in some other way. To run code when your command receives a signal, call `console.trap`. For example, a worker can stop gracefully on Ctrl+C or `SIGTERM`:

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

    console.info("Stopped cleanly.");
    Ok(())
}
```

A [command struct](#command-structs) can call `self.trap` instead, with the `Command` trait imported.

In this example, `Worker` is your own service. `request_stop` tells `run` to finish its current job and return, and the handler then cleans up with `flush`. The framework doesn't cancel the handler or pick an exit status for you. Returning `Ok(())` is a successful stop, and returning `PromptError::Cancelled` exits with status `130`.

`Signal::Interrupt` handles Ctrl+C on both Unix and Windows. On Unix, you can also trap `Terminate`, `Hangup`, `Quit`, `User1`, and `User2`, or any other catchable signal with `Signal::Unix(number)`. A trap can do more than stop the command. This one asks a service to reload its settings:

```rust
console.trap(Signal::Hangup, move |_| settings.request_reload())?;
```

Callbacks are synchronous `FnMut` closures that own their captures, so clone any service they need. They run on the command's task, in its application context, between awaits. Keep them short and do async cleanup in the handler. A loop that never yields keeps them from running.

A few more rules apply to traps:

- Traps add up. Each time a signal arrives, every matching trap runs in registration order. The operating system may merge repeated signals, so don't count them.
- The framework removes traps when the command finishes, fails, or is cancelled. A panicking callback fails the command with status `1`.
- Trapping fails for an empty selection or for a signal that can't be caught, such as `SIGKILL`.
- Register traps after your prompts. Trapping Ctrl+C doesn't change how prompts are cancelled.

<a name="registering-commands"></a>
## Registering commands

Laravel Omega finds your application's command functions automatically. It registers every `#[command]` function in your application's library, the crate that the skeleton's `Cargo.toml` names `app`, as it does for [event listeners](events.md#discovering-tagged-listeners). Put them in any module, such as one file per command in `src/console/`, as long as you declare the module with `mod` so it's compiled. If two commands have the same name, the application doesn't start.

Register [command structs](#command-structs), commands from elsewhere, and replacements in `src/app.rs` with `add`. A command function's name is also its type, so `add::<send_emails>()` works too:

```rust
Application::configure()
    .with_commands(|commands, _config| {
        commands.add::<SendEmails>();
    })
```

Packages register their commands through their [service provider](providers.md#the-commands-method), one by one, or all at once with `discover`:

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

Framework commands register first, then providers' commands, then your application's discovered commands, and then its `with_commands` callbacks. Configuration is final at this point, but no service can be resolved yet. Registering a name again replaces the earlier command, including in listings and help.

To run commands on a recurring schedule, register them with `with_schedule` or `Registrar::schedule()`. [Task scheduling](scheduling.md) covers scheduling and the built-in `schedule:run`, `schedule:list`, and `schedule:work` commands.

<a name="inspecting-registered-commands"></a>
## Inspecting registered commands

`laravel::console::commands()` returns the application's complete clap definition, including framework, package, and application commands with their arguments and help:

```rust
let definition = laravel::console::commands();

for command in definition.get_subcommands() {
    console.line(command.get_name());
}

let mail = definition.find_subcommand("mail:send");
```

The definition is an owned copy, so changing it doesn't affect registration. `commands()` works anywhere with an application context, including HTTP handlers and `Application::scope`. The built-in `list` and `help` commands use it too.

<a name="testing-commands"></a>
## Testing commands

To run a command in-process, import `MakesConsoleRequests`:

```rust
use laravel::testing::MakesConsoleRequests;

app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_error_output_contains("Sent.");
```

Each run boots normally with a fresh context and captures stdout and stderr separately. It doesn't start a subprocess, install logging, handle real signals, export `.env` into the environment, or wait for [background work](#background-work).

The runner splits the string with shell-style quoting, without running a shell or expanding variables. For exact arguments, including non-UTF-8 paths, use `command_args(["mail:send", "42", "--queue=high"])`.

Results provide `output`, `error_output`, `exit_code`, `assert_exit_code`, `assert_failed`, `assert_output_contains`, and `assert_error_output_contains`. `line` and tables go to stdout, while `info`, `warn`, `error`, `step`, `success`, notes, and progress go to stderr.

To answer prompts, script the answers before you await the command:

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

Expectations match the question, the prompt type, and the order. The test fails on unused expectations, unexpected prompts, answers outside a menu's options, answers that fail validation, and other prompt errors such as an invalid default, even if the command handles the error. The failure message includes the exit status and both output streams, so you can see when a bad argument or a boot failure kept the command from asking. Without scripted answers, prompts use their defaults. An empty scripted answer to a text or password prompt also uses the default, as pressing Enter does. `questions()` returns every question asked, in order.

Use `expects_password` and `expects_multiselect` for the other prompt types. Autocomplete prompts use `expects_question`, and searchable menus use `expects_choice`:

```rust
app.command("user:create")
    .expects_password("Password?", "test-password")
    .expects_multiselect("Which roles?", ["editor", "viewer"])
    .await
    .assert_successful();
```

For typed menus, answer with the stored values, using the menu's exact type, such as `20u64` rather than `20u32`. A type mismatch fails with a message that names both types:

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

The runner delivers the signal once a matching trap is registered and the handler yields. Chain calls to send several signals in order. Signals that are never delivered fail the test.

Framework commands use the same runner:

```rust
app.command("route:list --json --path=users").await.assert_successful();
app.command("key:generate --show").await.assert_successful();
```

> [!WARNING]
> Commands do their real work in tests. `key:generate` without `--show` writes `.env` in the working directory, so test commands that write files in a subprocess with an isolated directory. `serve` can't run in-process and exits with status `1`. Use [HTTP tests](testing.md#making-requests) instead.

<a name="serving-your-application"></a>
## Serving your application

The `serve` command runs when you don't name one. It boots your application and serves it on `127.0.0.1:8000` until you press Ctrl+C:

```shell
cargo run
cargo run -- serve --host=0.0.0.0 --port=8080
```

The host and port come from the `server` section of your [configuration](configuration.md#the-built-in-sections), which `SERVER_HOST` and `SERVER_PORT` set, and the options override them. In a container, listen on every interface with `SERVER_HOST=0.0.0.0`. If your application can't boot, for example because a provider's `boot` fails, the command explains why and exits instead of serving a broken application.

<a name="stopping-gracefully"></a>
### Stopping gracefully

When the server receives Ctrl+C, or the `SIGTERM` that process managers and container orchestrators send, it stops accepting connections and gives requests in progress time to finish:

```text
INFO laravel::server: Stopping: finishing requests in progress, for up to 20s
INFO laravel::server: Stopped
```

[Event streams](responses.md#event-streams) end right away, and browsers reconnect to the new server. After `SERVER_SHUTDOWN_TIMEOUT` seconds, 20 by default, unfinished handlers return `503` and the server cuts off the remaining response bodies. Keep this timeout below your process manager's termination grace period, so the application has time to stop itself.

[Ticks](tasks.md#ticks) stop repeating as soon as the server begins to stop. Once requests, background work, and ticks in progress finish, the server runs the ticks marked `run_on_shutdown`, within the same grace period.

Open [database pools](database.md#laziness-and-dynamic-connections) close once requests and background work finish, within the same grace period, plus up to one extra second for remaining work to release its connections. After a console command, `Application::run` closes the pools once the command's [background work](#background-work) finishes or is cut off. Blocking work, such as a `task::spawn_blocking` closure, can't be cut off, so the process waits up to one more second for it and then exits without it.

<a name="logging"></a>
### Logging

Every command installs your application's [logger](logging.md) first. If a channel can't be written, such as a `daily` channel whose `storage/logs` directory isn't writable, the command exits with status `1` and says why, instead of running without logs. While serving, the application logs each request with its status and duration, along with any failures. `LOG_LEVEL`, or `RUST_LOG`, controls what's shown, and defaults to `info`:

```shell
LOG_LEVEL=debug cargo run
```

<a name="listing-routes"></a>
## Listing routes

The `route:list` command lists every route your application defines, including the routes its packages add:

```shell
cargo run -- route:list
```

Routes use borderless columns with compact handler names. Application handlers omit their leading namespaces; package handlers keep their crate name. Handlers with matching suffixes include enough namespace to distinguish them, and closures display as `Closure`. The Domain column appears only when a listed route has a domain. HTTP methods use cyan and headers and handlers use dim text on color-enabled terminals.

| Option | What it does |
| --- | --- |
| `-v` | Shows each route's middleware using short type names. |
| `-vv`, `-vvv` | Shows full handler and middleware paths. |
| `--path=admin` | Only lists routes whose URI contains `admin`. |
| `--handler=users` | Only lists routes whose handler's path contains `users`. |
| `--json` | Prints the routes as JSON, for other tools to read. |

JSON retains the full handler and middleware paths regardless of verbosity. These display conventions apply to the built-in listings, not to tables rendered with `console.table`.

<a name="generating-an-encryption-key"></a>
## Generating an encryption key

The `key:generate` command sets `APP_KEY` in your `.env` file to a new, random [encryption key](encryption.md). If you don't have a `.env` file yet, it starts from your `.env.example`:

```shell
cargo run -- key:generate
```

If a key is already set, the command refuses to replace it, because everything encrypted with the old key, such as your users' sessions, would become unreadable. To replace it anyway, pass `--force`. To print a new key without writing it anywhere, pass `--show`.

<a name="serving-the-application-yourself"></a>
## Serving the application yourself

To serve your application from your own code, for example alongside other services in one process, call `serve`. Unlike `Application::run`, it doesn't load `.env` into the process environment or install logging, though it still reads `.env` for your configuration:

```rust
#[tokio::main]
async fn main() -> std::io::Result<()> {
    app::create().serve("0.0.0.0:8080").await
}
```

You can also take the underlying Axum router and serve it however you like. Boot the application first, so its services are ready before the first request:

```rust
let app = app::create();
app.boot().await?;

let router = app.into_router();
```

When you serve the router yourself, shutdown is up to you too. Drain your own work, then call `DatabaseManager::shutdown()` with a deadline of your choosing to close the database pools.

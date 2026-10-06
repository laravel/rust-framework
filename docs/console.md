# Console

- [Introduction](#introduction)
- [Writing Commands](#writing-commands)
- [Interacting with Users](#interacting-with-users)
- [Showing Progress](#showing-progress)
- [Registering Commands](#registering-commands)
- [Testing Commands](#testing-commands)
- [Serving Your Application](#serving-your-application)
    - [Stopping Gracefully](#stopping-gracefully)
    - [Logging](#logging)
- [Listing Routes](#listing-routes)
- [Generating an Encryption Key](#generating-an-encryption-key)
- [Linking Storage](#linking-storage)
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

The `command` attribute adapts your async `handle` method to the runner. It consumes `self`, and may take one `&mut Console` and any number of `Inject<T>` service parameters, in any order. Parameters resolve from the booted application's container; a missing service fails the command with instructions to register it. Generic command impls and generic `handle` methods are not supported.

Keep commands focused on coordinating input, services and output. Put reusable application behavior in [services](container.md), as you would for HTTP handlers.

### Output and Exit Status

Write ordinary output with `console.line` or `console.info`, and diagnostics with `console.warn` or `console.error`. Each accepts text and returns an I/O result, so use `?` when writing can fail. Informational lines are green, warnings yellow, and errors red on terminals. Redirected streams and captured test output have no added styling. Set `NO_COLOR=1` to disable styling; `console.line` always writes plain text. Use it for JSON and other machine-readable output.

A handler returning `()` or `Ok(())` succeeds with status `0`. Return `u8` or `laravel::Result<u8>` to choose another status. Returned errors and caught panics produce status `1`, print their message to stderr, and follow the application's [exception reporting](errors.md#reporting-errors) policy. Invalid input to a registered command produces status `2`. Help produces status `0` without invoking `handle`, but still boots the application.

Use `console.table` to format headers and rows, including Unicode and multiline cells. Each row must have as many cells as the header. Tables wrap to terminal width; redirected and captured output uses the full content width:

```rust
console.table(["Name", "Queue"], [["Taylor", "high"], ["Jess", "default"]])?;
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

### Passwords and Validation

Use `password` for masked input. Text and passwords accept empty answers unless you require input with `required(true)`. Required text also rejects whitespace-only answers. Add a synchronous `validate` callback to check submitted input:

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

### Multiple and Searchable Choices

Use `multiselect` to choose several values. Space toggles the highlighted option and Enter submits the selection. An empty selection is allowed unless you set `required(true)`:

```rust
let roles = console.multiselect("Which roles?", ["admin", "editor", "viewer"])
    .searchable()
    .default(["editor"])
    .await?;
```

`multiselect` returns a `Vec<String>` in menu order, including in tests and with defaults. Default and scripted selections must belong to the menu and cannot contain duplicates. To select nothing without interaction, provide an explicit empty default, such as `.default(Vec::<String>::new())`.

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

Prompts write to stderr, leaving stdout available for command results. They require terminal stdin and stderr, so piping stdout still permits interaction. Input runs on a blocking worker, leaving the async runtime free for application services.

Pass the global `--no-interaction` option (or `-n`) to use defaults without asking. When stdin or stderr is redirected, the same behavior applies automatically. Every prompt requires an explicit `.default(...)` in this mode; without one, it returns `PromptError::NonInteractive`, which produces status `1` when propagated. This includes confirmations: specify `.default(false)` when declining is appropriate for unattended execution.

Ctrl+C cancels a prompt. Escape dismisses visible autocomplete suggestions, or cancels the prompt otherwise. Cancellation returns `PromptError::Cancelled`; propagating this error exits with status `130` without reporting an application failure.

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

`advance` saturates at the total. `position` and `length` expose the completed count and optional total; spinners have no total. `set_message` updates the active message. Finish a handle with `finish`, `cancel`, or `fail`. These consume the handle; cancellation and failure messages do not choose the command's exit status. Return a status or error from your handler separately.

Progress handles borrow the console until they finish, keeping other console output and prompts from interfering with the active display. An unfinished handle cleans up and prints a cancellation message when dropped, including when work returns an error, panics, or its future is cancelled. Output goes to stderr. Redirected streams, captured tests, `NO_COLOR`, and `--no-interaction` use plain start and finish messages without per-tick output.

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

The signal branch drops the work future. For work that needs an asynchronous graceful stop, send it a cancellation signal and await its cleanup before returning. Captured tests never install signal handlers; their shutdown future remains pending, so test service cancellation through application-controlled signals.

To finish the current item before stopping, set a flag and continue awaiting the same work future. The loop checks the flag before starting another item:

```rust
use std::sync::atomic::{AtomicBool, Ordering};

let stopping = AtomicBool::new(false);
let shutdown = console.shutdown();
let work = async {
    for record in records {
        if stopping.load(Ordering::Relaxed) {
            break;
        }
        importer.import(record).await?;
    }
    Ok::<(), laravel::Error>(())
};
tokio::pin!(work);

tokio::select! {
    biased;
    () = shutdown => {
        stopping.store(true, Ordering::Relaxed);
        work.await?;
    }
    result = &mut work => result?,
}
```

This follows the same pattern as a Laravel Classic `trap` callback that sets a stop flag. Returning `Ok(())` after the loop exits is a successful graceful stop; returning `PromptError::Cancelled` instead exits with status `130`. Applications using `tokio::select!` directly need a Tokio dependency with the `macros` feature.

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
fn commands(&self, commands: &mut laravel::console::Commands, _config: &Config) {
    commands.add::<SendEmails>();
}
```

Configuration is final when these hooks run, but services have not booted yet. Framework commands register first, then every provider's hook runs before the application's `with_commands` callbacks, wherever those callbacks appear in the builder. Registering a command name again replaces its definition, handler and aliases, including its entry in listings and help.

`cargo run -- list` includes registered commands and their descriptions. `cargo run -- help mail:send` displays a registered command's help.

<a name="testing-commands"></a>
## Testing Commands

Import `MakesConsoleRequests` to execute a registered command in-process:

```rust
use laravel::testing::MakesConsoleRequests;

app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_output_contains("Sent.");
```

Each invocation boots normally, uses a fresh context, and captures stdout and stderr independently. It does not install logging, handle process signals, export `.env` into the process environment or start a subprocess.

The string form supports quoting and escapes without executing a shell or expanding variables. Use `command_args(["mail:send", "42", "--queue=high"])` for exact arguments, including OS strings for non-UTF-8 paths. The result provides `output`, `error_output`, `exit_code`, `assert_exit_code`, `assert_failed` and `assert_error_output_contains`.

Supply prompt answers before awaiting the command:

```rust
app.command("mail:send")
    .expects_question("What is your name?", "Taylor")
    .expects_choice("Which queue?", "high")
    .expects_confirmation("Send the emails?", true)
    .await
    .assert_successful()
    .assert_asked("Which queue?")
    .assert_output_contains("Sent.");
```

Expectations match the question text, prompt type and invocation order. Unused expectations, unexpected prompts and answers outside a choice's options fail the test automatically, even if the command catches a prompt error. Without scripted answers, tests use noninteractive defaults. `questions()` returns every requested question in order. Prompt rendering is separate from captured stdout and stderr.

Use `expects_password` and `expects_multiselect` for the additional input types:

```rust
app.command("user:create")
    .expects_password("Password?", "test-password")
    .expects_multiselect("Which roles?", ["editor", "viewer"])
    .await
    .assert_successful();
```

Autocomplete uses `expects_question`, and searchable single choices use `expects_choice`. Scripted answers must pass the command's validation; invalid answers fail the test even when the command handles the validation error. Notes and progress messages are captured on stderr without terminal styling.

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

<a name="logging"></a>
## Logging

Every command installs your application's [logger](logging.md) first, from its `logging` configuration. While serving, your application logs a line for every request, with its status and duration, along with any failures. `LOG_LEVEL`, or `RUST_LOG`, controls what's shown, `info` by default:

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
| `-v` | Shows each route's middleware. |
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

<a name="linking-storage"></a>
## Linking Storage

The `storage:link` command makes the symbolic links in `config.filesystems.links`, so the [public disk](filesystem.md#the-public-disk)'s files are served from `public/storage`:

```shell
cargo run -- storage:link
```

Pass `--relative` for relative links, and `--force` to replace links that exist. A file or directory that isn't a link is never replaced. `storage:unlink` removes the links.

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

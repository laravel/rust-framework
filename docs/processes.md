# Processes

- [Introduction](#introduction)
- [Running processes](#running-processes)
    - [Failed processes](#failed-processes)
- [Process options](#process-options)
    - [Working directory](#working-directory)
    - [Timeouts](#timeouts)
    - [Environment variables](#environment-variables)
    - [Input](#input)
    - [Shell commands](#shell-commands)
- [Process output](#process-output)
- [Starting processes](#starting-processes)
    - [Reading output as it arrives](#reading-output-as-it-arrives)
    - [Waiting for output](#waiting-for-output)
    - [Signals and stopping](#signals-and-stopping)
- [Concurrent processes](#concurrent-processes)
- [Testing](#testing)
    - [Faking results](#faking-results)
    - [Preventing stray processes](#preventing-stray-processes)
    - [Available assertions](#available-assertions)
    - [Fake lifetime](#fake-lifetime)

<a name="introduction"></a>
## Introduction

Sometimes your application needs to run another program, such as `git`, `ffmpeg`, or a build script. `laravel::process` runs it and gives you the output, exit code, and errors back as values. It also handles the details that are easy to get wrong: timeouts, feeding input while reading output, stopping a process when the request that started it goes away, and faking processes in your tests.

<a name="running-processes"></a>
## Running processes

`process::run` runs a command and waits for it to finish. A command is a list of arguments, which the program receives exactly as written, without a shell:

```rust
use laravel::process;

let result = process::run(["ls", "-la"]).await?;

println!("{}", result.output());
```

The result tells you what happened:

```rust
result.command();       // "ls -la"
result.successful();    // exited with code 0
result.failed();        // exited with another code, or was killed
result.exit_code();     // Some(0), or None when killed by a signal
result.output();        // standard output, as text
result.error_output();  // standard error, as text
result.see_in_output("Cargo.toml");
result.see_in_error_output("warning");
```

`output()` and `error_output()` replace invalid UTF-8. When a program writes binary data, use `output_bytes()` and `error_output_bytes()` instead.

<a name="failed-processes"></a>
### Failed processes

A non-zero exit code is a result, not an error, because for some programs the exit code is the answer. For example, `grep` exits with `1` when nothing matches. When failure should stop your code, chain `ensure_successful`. It returns the result when the process succeeded and a `ProcessFailed` error when it didn't:

```rust
let result = process::run(["git", "pull"]).await?.ensure_successful()?;
```

The error's message names the command and exit code, followed by the end of its output. When a handler returns the error, it becomes a `500` response like any other error, and the response shows the details only in debug mode. Use `error.is::<ProcessFailed>()` to recognize it, and its `result()` to read the output.

`run` itself returns an error when the program can't start, such as when it isn't installed, when the process [times out](#timeouts), or when Laravel Omega can't read the process's output.

`run` returns as soon as the process exits, with everything it wrote. It doesn't wait for programs the process started in the background, such as a server launched with `&` from a deploy script. The result doesn't include anything those programs write after the process exits.

At the `debug` log level, Laravel Omega logs each finished process with its program, its exit code, and how long it took. The log leaves out the arguments, because they may hold secrets such as tokens.

<a name="process-options"></a>
## Process options

To change how a command runs, build a `Process`, then call `run`:

```rust
use laravel::process::Process;
use laravel::time::ToSpan;

let result = Process::new(["bash", "import.sh"])
    .path("scripts")
    .timeout(2.minutes())
    .env("IMPORT_PATH", "storage/imports")
    .input(csv)
    .run()
    .await?;
```

<a name="working-directory"></a>
### Working directory

Processes start in your application's base path, wherever the application itself started. `path` picks another directory and resolves a relative path against the base path:

```rust
Process::new(["npm", "run", "build"]).path("frontend").run().await?;
```

<a name="timeouts"></a>
### Timeouts

Laravel Omega stops a process that runs for more than 60 seconds, and `run` returns a `ProcessTimedOut` error. The error's `result()` holds whatever the process wrote before it stopped. On Unix, a timeout also stops the programs the process started, as described in [Signals and stopping](#signals-and-stopping). Change the limit with `timeout`, or remove it with `forever`. Like the cache's lifetimes, a limit can be a span, such as `5.minutes()` with `laravel::time::ToSpan` in scope, or a `std::time::Duration`:

```rust
Process::new(["bash", "import.sh"]).timeout(5.minutes()).run().await?;

Process::new(["bash", "import.sh"]).forever().run().await?;
```

A zero timeout also means no limit, so `timeout(0.seconds())` behaves like `forever`. A negative span counts as zero.

`idle_timeout` stops a process that goes too long without writing anything. The `ProcessTimedOut` error's `is_idle()` tells you which limit the process hit:

```rust
Process::new(["bash", "import.sh"])
    .timeout(10.minutes())
    .idle_timeout(30.seconds())
    .run()
    .await?;
```

<a name="environment-variables"></a>
### Environment variables

Processes inherit your application's environment. `env` and `envs` add variables, and `env_remove` removes an inherited one:

```rust
Process::new(["bash", "import.sh"])
    .env("IMPORT_PATH", "storage/imports")
    .envs([("BATCH_SIZE", "500"), ("DRY_RUN", "1")])
    .env_remove("AWS_SECRET_ACCESS_KEY")
    .run()
    .await?;
```

Your application's environment includes the values from its `.env` file, such as `APP_KEY`. To give a process only the variables you choose, call `without_inheriting_env()`. The call can go anywhere in the chain:

```rust
Process::new(["node", "render.js"])
    .without_inheriting_env()
    .env("NODE_ENV", "production")
    .env("PATH", "/usr/local/bin:/usr/bin:/bin")
    .run()
    .await?;
```

Without an inherited `PATH`, Unix systems look for the program in a short default list of directories, so pass `PATH` yourself when the program relies on it.

<a name="input"></a>
### Input

`input` writes to the process's standard input, then closes it. Laravel Omega reads the output at the same time, so a large input can't leave your application and the process waiting on each other:

```rust
let result = Process::new(["sort"]).input("pear\napple\n").run().await?;
```

Without `input`, a process's standard input is empty.

<a name="shell-commands"></a>
### Shell commands

When you need pipes, redirects, or globs, `Process::shell` runs a command line with the system's shell, `sh -c` on Unix and `cmd /C` on Windows:

```rust
let result = Process::shell("cat storage/logs/*.log | grep -c ERROR").run().await?;
```

> [!WARNING]
> Never build a shell command from user input. `format!("convert {name} out.png")` lets a crafted file name run commands of its own. Pass user input to `Process::new` as an argument instead. There it's always exactly one argument, whatever it contains.

If you pass a whole command line as one argument by mistake, such as `Process::new(["node report.js"])`, the process fails to start, and the error tells you to split the arguments.

<a name="process-output"></a>
## Process output

To act on output while the process is still running, pass a callback to `on_output`. The callback receives each chunk of output as soon as Laravel Omega reads it, from standard output and standard error in the order the chunks arrive:

```rust
use laravel::process::{OutputKind, Process};

Process::new(["npm", "run", "build"])
    .on_output(|output| match output.kind() {
        OutputKind::Stdout => print!("{}", output.text()),
        OutputKind::Stderr => eprint!("{}", output.text()),
    })
    .run()
    .await?;
```

Chunks are exactly what the process wrote, split wherever a read happened to end. A chunk may hold part of a line or several lines. Output without a line ending, such as a prompt or a progress bar redrawn with `\r`, arrives right away. `text()` returns the chunk as text, and `bytes()` returns its exact bytes. A chunk never splits a UTF-8 character.

> [!WARNING]
> Don't treat a chunk as a line. Where chunks end depends on timing, so it can change from one run to the next. To work with lines, collect the text and split it yourself.

The callback is synchronous, which suits echoing output, counting, or reporting progress. For async work with each chunk, [start the process](#starting-processes) and read its `chunks`.

If a process writes more output than you want to keep in memory, `quietly` leaves it out of the result. `on_output` and `chunks` still receive all of it:

```rust
Process::new(["bash", "import.sh"]).quietly().run().await?.ensure_successful()?;
```

<a name="starting-processes"></a>
## Starting processes

`start` starts a process and returns a `RunningProcess` right away, so your code can continue while the process runs. Laravel Omega reads the output in the background, so the process never stalls waiting for you. When you need the result, call `wait`:

```rust
let mut import = Process::new(["bash", "import.sh"]).forever().start()?;

// ...

let result = import.wait().await?.ensure_successful()?;
```

`id()` returns the operating system's process ID, and `running()` tells you whether the process is still running.

<a name="reading-output-as-it-arrives"></a>
### Reading output as it arrives

`chunks` returns the process's output as a stream of chunks, from the moment the process started. The loop is ordinary async code, so you can await other work for each chunk:

```rust
use laravel::stream::StreamExt;

let mut import = Process::new(["bash", "import.sh"]).forever().start()?;
let mut chunks = import.chunks();

while let Some(output) = chunks.next().await {
    log.append(output.bytes()).await?;
}

let result = import.wait().await?;
```

The stream ends when the process closes its output. The stream also works with `tokio::select!` when you need to react to something else while the process runs:

```rust
loop {
    tokio::select! {
        output = chunks.next() => match output {
            Some(output) => log.append(output.bytes()).await?,
            None => break,
        },
        () = cancelled.notified() => {
            import.signal(Signal::Terminate)?;
            break;
        }
    }
}
```

You can take the `chunks` stream only once. Chunks wait in memory until you read them, so for a long-running process whose output you'll never read, start it `quietly` and drop its chunks: `drop(server.chunks())`.

<a name="waiting-for-output"></a>
### Waiting for output

`wait_until` reads chunks until one matches, such as the chunk where a server announces that it's ready. It returns `true` when a chunk matches, or `false` if the output ends first:

```rust
let mut server = Process::new(["node", "bootstrap/ssr/app.js"]).forever().start()?;

if !server.wait_until(|output| output.text().contains("Listening")).await {
    server.wait().await?.ensure_successful()?;
}
```

A chunk can end anywhere, even in the middle of a word, so occasionally the text you're looking for is split across two chunks, and `wait_until` misses it. Match on short text, because short text is the least likely to be split.

<a name="signals-and-stopping"></a>
### Signals and stopping

On Unix, `signal` sends a [console `Signal`](console.md#trapping-signals) to the process:

```rust
use laravel::console::Signal;

import.signal(Signal::Terminate)?;
```

`signal` returns an error when the signal number isn't a valid signal, or when the process has already exited.

To stop a process gracefully, call `stop` with a grace period. On Unix, `stop` sends the process `Signal::Terminate` so it can clean up, and kills it if it's still running when the grace period ends. On Windows, `stop` kills the process immediately. Like `wait`, `stop` returns the process's result:

```rust
use laravel::time::ToSpan;

let result = server.stop(10.seconds()).await?;
```

Dropping a `RunningProcess` kills the process immediately. So does dropping a `run`, `wait`, or `stop` that hasn't finished. That happens when a client disconnects mid-request or when the server's shutdown deadline cuts off a handler.

On Unix, each process runs in its own process group. Signals, `stop`, timeouts, and dropping the process all reach the whole group, so they also stop the programs that the process started, such as the programs a shell command runs. The process isn't in your terminal's process group, so pressing Ctrl+C signals your application but not the process. The process stops when your application drops it, such as when the shutdown deadline cuts off the handler that started it.

> [!WARNING]
> When a process exits on its own, the programs it started in the background keep running. That includes a program started with `&`. A program that moves to its own process group also keeps running.

<a name="concurrent-processes"></a>
## Concurrent processes

To run several processes at once, use [`task::try_join!`](tasks.md):

```rust
use laravel::task;

let (images, videos) = task::try_join!(
    process::run(["optimize", "images"]),
    process::run(["optimize", "videos"]),
)?;
```

<a name="testing"></a>
## Testing

`process::fake()` records processes instead of running them, so your tests can check which commands ran without running them. Every process gets an empty, successful result unless you give it another:

```rust
use laravel::Application;
use laravel::process;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn importing_runs_the_script(app: Application) {
    let processes = process::fake();

    app.post("/imports").await.assert_ok();

    processes.assert_ran("bash import.sh");
}
```

<a name="faking-results"></a>
### Faking results

`with` fakes the commands that match a pattern, where `*` matches anything. A pattern matches the command line, such as `git status` for `["git", "status"]`, and the first matching pattern wins. Pass `with` a string of output, a `process::result()`, a `process::sequence` of results for successive runs, or a closure:

```rust
use laravel::process::{self, Invocation};

let processes = process::fake()
    .with("git rev-parse *", "a1b2c3\n")
    .with("bash import.sh", process::result().output("Importing...\n").error_output("No such file\n").exit_code(1))
    .with("ls *", process::sequence(["first\n", "second\n"]))
    .with("wc -l", |process: &Invocation| {
        let lines = process.input().unwrap_or_default().split(|byte| *byte == b'\n').count();
        process::result().output(format!("{lines}\n"))
    });
```

`process::result()` starts as a successful run with no output. `output` and `error_output` set what the process writes, and `exit_code` sets how it exits. A faked failure behaves like a real one. The run still returns its result, `failed()` is `true`, and `ensure_successful` returns a `ProcessFailed` error:

```rust
let processes = process::fake()
    .with("bash import.sh", process::result().output("Importing users...\n").exit_code(1));

let result = process::run(["bash", "import.sh"]).await?;

assert_eq!(result.exit_code(), Some(1));
assert!(result.ensure_successful().is_err());
```

Once a sequence runs out, the next run fails.

To test how your code handles a process that fails to run, make a fake result time out or fail to start. `timed_out` makes the run fail with `ProcessTimedOut`, whose result holds the fake's output. `failed_to_start` makes it fail with the `io::Error` a missing or unusable program would cause:

```rust
use std::io;

let processes = process::fake()
    .with("ffmpeg *", process::result().output("frame=120\n").timed_out())
    .with("convert *", process::result().failed_to_start(io::ErrorKind::NotFound))
    .with("rsync *", process::sequence([process::result().timed_out(), process::result()]));
```

The fake still records these processes, so you can assert that your code tried to run them. Combine them with a sequence, as with `rsync` above, to test retries.

Faked output reaches `on_output`, `chunks`, and `wait_until` one line per chunk, standard output first, so your tests see the same chunks every time. A started fake has already finished when `start` returns, and its `id()` is `0`.

<a name="preventing-stray-processes"></a>
### Preventing stray processes

To make sure nothing runs that you didn't expect, call `prevent_stray_processes`. A process that no pattern matches then fails instead of succeeding with no output:

```rust
let processes = process::fake()
    .with("git *", "")
    .prevent_stray_processes();
```

<a name="available-assertions"></a>
### Available assertions

Assertions match exact command lines, and you can chain them:

```rust
processes
    .assert_ran("git pull")
    .assert_ran_times("git pull", 1)
    .assert_not_ran("git push")
    .assert_ran_in_order(["git pull", "bash import.sh"])
    .assert_ran_where(|process| {
        process.command() == "bash import.sh" && process.timeout() == Some(Duration::from_secs(300))
    });

processes.assert_nothing_ran();
```

The `Invocation` that `assert_ran_where` receives has the process's `command`, `program`, `arguments`, `path`, `timeout`, `idle_timeout`, `env` variables, `inherits_env`, and `input`. `ran()` returns every invocation, in order.

`assert_ran` compares the command line, which quotes an argument that contains spaces, as in `convert 'my photo.png' out.png`. To check the arguments exactly as your code passed them, compare `program` and `arguments` instead:

```rust
processes.assert_ran_where(|process| {
    process.program() == "convert" && process.arguments() == ["my photo.png", "out.png"]
});
```

<a name="fake-lifetime"></a>
### Fake lifetime

A process fake works like an [event fake](events.md#testing-events). It belongs to the application and covers its requests, commands, and application scopes. Keep its handle alive while you exercise the application. Once you drop the handle, processes run for real again. You can nest fakes. The newest fake is active, and dropping it brings back the one before.

The [scheduler](scheduling.md) runs scheduled `exec` and `shell` tasks without `laravel::process`, so a process fake doesn't cover them.

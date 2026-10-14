# Processes

- [Introduction](#introduction)
- [Running Processes](#running-processes)
    - [Failed Processes](#failed-processes)
- [Process Options](#process-options)
    - [Working Directory](#working-directory)
    - [Timeouts](#timeouts)
    - [Environment Variables](#environment-variables)
    - [Input](#input)
    - [Shell Commands](#shell-commands)
- [Process Output](#process-output)
- [Starting Processes](#starting-processes)
    - [Reading Output as It Arrives](#reading-output-as-it-arrives)
    - [Waiting for Output](#waiting-for-output)
    - [Signals and Stopping](#signals-and-stopping)
- [Concurrent Processes](#concurrent-processes)
- [Testing](#testing)
    - [Faking Results](#faking-results)
    - [Preventing Stray Processes](#preventing-stray-processes)
    - [Available Assertions](#available-assertions)
    - [Fake Lifetime](#fake-lifetime)

<a name="introduction"></a>
## Introduction

Sometimes your application needs to run another program, such as `git`, `ffmpeg` or a build script. `laravel::process` gives you a small, friendly API for it. You get the output, exit code and errors back as values, and the details that are easy to get wrong are taken care of: timeouts, feeding input while reading output, stopping a process when the request that started it goes away, and faking processes in your tests.

<a name="running-processes"></a>
## Running Processes

`process::run` runs a command and waits for it to finish. A command is a list of arguments, handed to the program exactly as written, without a shell:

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
### Failed Processes

A non-zero exit code is a result, not an error, because for some programs it's an answer. `grep` exits with `1` when nothing matches, for example. When failure should stop your code, chain `ensure_successful`. It returns the result when the process succeeded, and a `ProcessFailed` error when it didn't:

```rust
let result = process::run(["git", "pull"]).await?.ensure_successful()?;
```

The error's message names the command and exit code, followed by the end of its output. Returned from a handler, it becomes a `500` response like any other error, with the details shown only in debug mode. Use `error.is::<ProcessFailed>()` to recognize it, and its `result()` to read the output.

`run` itself fails when the program can't be started, such as when it isn't installed, when the process [times out](#timeouts), or when its output can't be read.

`run` returns as soon as the process exits, with everything it wrote. It doesn't wait for programs the process started in the background, such as a server launched with `&` from a deploy script, and anything they write after the process exits isn't collected.

At the `debug` log level, each finished process is logged with its program, exit code and how long it took. Its arguments aren't logged, since they may hold secrets such as tokens.

<a name="process-options"></a>
## Process Options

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
### Working Directory

Processes start in your application's base path, wherever the application itself was started from. `path` picks another directory, and a relative path is resolved against the base path:

```rust
Process::new(["npm", "run", "build"]).path("frontend").run().await?;
```

<a name="timeouts"></a>
### Timeouts

A process that runs for more than 60 seconds is stopped, and `run` returns a `ProcessTimedOut` error. Its `result()` holds whatever the process wrote before it was stopped. Change the limit with `timeout`, or remove it with `forever`. Like the cache's lifetimes, a limit can be a span such as `5.minutes()`, with `laravel::time::ToSpan` in scope, or a `std::time::Duration`:

```rust
Process::new(["bash", "import.sh"]).timeout(5.minutes()).run().await?;

Process::new(["bash", "import.sh"]).forever().run().await?;
```

A zero timeout means no limit too, as in PHP Laravel, so `timeout(0.seconds())` behaves like `forever`. A negative span is treated as zero.

`idle_timeout` stops a process that goes too long without writing anything. `is_idle()` tells you which limit was hit:

```rust
Process::new(["bash", "import.sh"])
    .timeout(10.minutes())
    .idle_timeout(30.seconds())
    .run()
    .await?;
```

<a name="environment-variables"></a>
### Environment Variables

Processes inherit your application's environment. `env` and `envs` add variables, and `env_remove` takes an inherited one away:

```rust
Process::new(["bash", "import.sh"])
    .env("IMPORT_PATH", "storage/imports")
    .envs([("BATCH_SIZE", "500"), ("DRY_RUN", "1")])
    .env_remove("AWS_SECRET_ACCESS_KEY")
    .run()
    .await?;
```

Your application's environment includes the values from its `.env` file, such as `APP_KEY`. To give a process only the variables you choose, call `inherit_env(false)`. It doesn't matter where it appears in the chain:

```rust
Process::new(["node", "render.js"])
    .inherit_env(false)
    .env("NODE_ENV", "production")
    .env("PATH", "/usr/local/bin:/usr/bin:/bin")
    .run()
    .await?;
```

Without an inherited `PATH`, Unix systems look for the program in a short default list of directories, so pass `PATH` yourself when the program relies on it.

<a name="input"></a>
### Input

`input` writes to the process's standard input, then closes it. Laravel Omega reads the output at the same time, so large input won't leave the two processes stuck waiting on each other:

```rust
let result = Process::new(["sort"]).input("pear\napple\n").run().await?;
```

Without `input`, a process's standard input is empty.

<a name="shell-commands"></a>
### Shell Commands

When you need pipes, redirects or globs, `Process::shell` runs a command line with the system's shell, `sh -c` on Unix and `cmd /C` on Windows:

```rust
let result = Process::shell("cat storage/logs/*.log | grep -c ERROR").run().await?;
```

> [!WARNING]
> Never build a shell command from user input. `format!("convert {name} out.png")` lets a crafted file name run commands of its own. Pass input to `Process::new` as an argument instead, where it's always exactly one argument, whatever it contains.

If you pass a whole command line as one argument by mistake, such as `Process::new(["node report.js"])`, the process fails to start with a hint to split its arguments.

<a name="process-output"></a>
## Process Output

To act on output while the process is still running, pass a callback to `on_output`. It receives each chunk of output as soon as it's read, from standard output and standard error in the order they arrive:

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

Chunks are exactly what the process wrote, split wherever a read happened to end. A chunk may hold part of a line or several lines, and output without a line ending, such as a prompt or a progress bar redrawn with `\r`, arrives right away. `text()` gives you the chunk as text, and `bytes()` gives you its exact bytes. A chunk never splits a UTF-8 character.

> [!WARNING]
> Don't treat a chunk as a line. Where chunks end depends on timing, so it can change from one run to the next. If you need lines, collect the text and split it yourself.

The callback is synchronous, which suits echoing output, counting or progress. For async work with each chunk, [start the process](#starting-processes) and read its `chunks`.

If a process writes more output than you'd like to keep in memory, `quietly` leaves it out of the result. `on_output` and `chunks` still receive all of it:

```rust
Process::new(["bash", "import.sh"]).quietly().run().await?.ensure_successful()?;
```

<a name="starting-processes"></a>
## Starting Processes

`start` starts a process and hands back a `RunningProcess` right away, so your code can carry on while it runs. The output is read in the background, so the process never stalls waiting for you. When you need the result, `wait` for it:

```rust
let mut import = Process::new(["bash", "import.sh"]).forever().start()?;

// ...

let result = import.wait().await?.ensure_successful()?;
```

`id()` returns the operating system's process ID, and `running()` tells you whether it's still going.

<a name="reading-output-as-it-arrives"></a>
### Reading Output as It Arrives

`chunks` gives you the process's output as a stream of chunks, starting from when the process started. The loop is ordinary async code, so you can await other work for each chunk:

```rust
use laravel::stream::StreamExt;

let mut import = Process::new(["bash", "import.sh"]).forever().start()?;
let mut chunks = import.chunks();

while let Some(output) = chunks.next().await {
    log.append(output.bytes()).await?;
}

let result = import.wait().await?;
```

The stream ends when the process closes its output. It works with `tokio::select!` too, when you need to react to something else while the process runs:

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

You can take `chunks` once. Chunks wait in memory until you read them, so for a long-running process whose output you'll never read, start it `quietly` and drop its chunks: `drop(server.chunks())`.

<a name="waiting-for-output"></a>
### Waiting for Output

`wait_until` reads chunks until one matches, such as a server announcing that it's ready. It returns `true` when a chunk matches, or `false` if the output ends first:

```rust
let mut server = Process::new(["node", "bootstrap/ssr/app.js"]).forever().start()?;

if !server.wait_until(|output| output.text().contains("Listening")).await {
    server.wait().await?.ensure_successful()?;
}
```

A chunk can end anywhere, even in the middle of a word, so now and then the text you're looking for is split across two chunks and missed. Match on short text, which is least likely to be split.

<a name="signals-and-stopping"></a>
### Signals and Stopping

On Unix, `signal` sends a [console `Signal`](console.md#trapping-signals) to the process:

```rust
use laravel::console::Signal;

import.signal(Signal::Terminate)?;
```

To stop a process gracefully, call `stop` with a grace period. On Unix, the process is sent `Signal::Terminate` so it can clean up, and it's killed if it's still running when the grace period ends. On Windows, it's killed straight away. `stop` returns the process's result, like `wait`:

```rust
use laravel::time::ToSpan;

let result = server.stop(10.seconds()).await?;
```

Dropping a `RunningProcess` kills the process immediately. So does dropping a `run`, `wait` or `stop` that hasn't finished, which happens when a client disconnects mid-request or the server's shutdown deadline cuts a handler off.

> [!WARNING]
> Only the process itself is stopped. Programs it started in the background, such as those a shell command started, may keep running, so prefer `Process::new` for long-running work.

<a name="concurrent-processes"></a>
## Concurrent Processes

To run several processes at once, run them concurrently with [`task::try_join!`](tasks.md):

```rust
use laravel::task;

let (images, videos) = task::try_join!(
    process::run(["optimize", "images"]),
    process::run(["optimize", "videos"]),
)?;
```

<a name="testing"></a>
## Testing

`process::fake()` records processes instead of running them, so your tests can check what ran without running it. Every process gets an empty, successful result unless you give it another:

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
### Faking Results

`with` fakes the commands matching a pattern, where `*` matches anything. Patterns match the command line, such as `git status` for `["git", "status"]`, and the first match wins. Give it a string of output, a `process::result()`, a `process::sequence` of results for successive runs, or a closure:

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

`process::result()` starts as a successful run with no output. `output` and `error_output` set what the process writes, and `exit_code` sets how it exits. A faked failure behaves just like a real one. The run still returns its result, `failed()` is `true`, and `ensure_successful` returns a `ProcessFailed` error:

```rust
let processes = process::fake()
    .with("bash import.sh", process::result().output("Importing users...\n").exit_code(1));

let result = process::run(["bash", "import.sh"]).await?;

assert_eq!(result.exit_code(), Some(1));
assert!(result.ensure_successful().is_err());
```

Once a sequence runs out, the next run fails.

To test how your code handles a process that fails to run, a fake result can time out or fail to start. `timed_out` makes the run fail with `ProcessTimedOut`, whose result holds the fake's output. `failed_to_start` makes it fail with the `io::Error` a missing or unusable program would cause:

```rust
use std::io;

let processes = process::fake()
    .with("ffmpeg *", process::result().output("frame=120\n").timed_out())
    .with("convert *", process::result().failed_to_start(io::ErrorKind::NotFound))
    .with("rsync *", process::sequence([process::result().timed_out(), process::result()]));
```

These processes are still recorded, so you can assert that your code tried to run them. Combined with a sequence, as with `rsync` above, you can test retries.

Faked output reaches `on_output`, `chunks` and `wait_until` one line per chunk, standard output first, so your tests see the same chunks every time. A started fake has already finished when `start` returns, and its `id()` is `0`.

<a name="preventing-stray-processes"></a>
### Preventing Stray Processes

To make sure nothing runs that you didn't expect, call `prevent_stray_processes`. A process that no pattern matches then fails instead of succeeding with no output:

```rust
let processes = process::fake()
    .with("git *", "")
    .prevent_stray_processes();
```

<a name="available-assertions"></a>
### Available Assertions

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

The `Invocation` that `assert_ran_where` receives has the process's `command`, `program`, `arguments`, `path`, `timeout`, `idle_timeout`, `env` variables, `inherits_env` and `input`. `ran()` returns every invocation, in order.

`assert_ran` compares the command line, where an argument containing spaces is quoted, as in `convert 'my photo.png' out.png`. To check the arguments exactly as your code passed them, compare `program` and `arguments` instead:

```rust
processes.assert_ran_where(|process| {
    process.program() == "convert" && process.arguments() == ["my photo.png", "out.png"]
});
```

<a name="fake-lifetime"></a>
### Fake Lifetime

A process fake works like an [event fake](events.md#testing-events). It belongs to the application and covers its requests, commands and application scopes. Keep its handle alive while you exercise the application, and processes run again once you drop it. Fakes can be nested: the newest one is active, and dropping it brings back the one before.

Scheduled `exec` and `shell` tasks are run by the [scheduler](scheduling.md), not `laravel::process`, so a process fake doesn't cover them.

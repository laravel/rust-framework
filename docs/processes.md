# Processes

- [Introduction](#introduction)
- [Running processes](#running-processes)
    - [Failed processes](#failed-processes)
    - [Shell commands](#shell-commands)
- [Process options](#process-options)
    - [Working directory](#working-directory)
    - [Timeouts](#timeouts)
    - [Environment variables](#environment-variables)
    - [Input](#input)
- [Reading output while a process runs](#process-output)
- [Starting processes](#starting-processes)
    - [Reading output as it arrives](#reading-output-as-it-arrives)
    - [Waiting for output](#waiting-for-output)
    - [Signals and stopping](#signals-and-stopping)
- [Concurrent processes](#concurrent-processes)
- [Testing](#testing)
    - [Faking results](#faking-results)
    - [Faking failures](#faking-failures)
    - [Preventing stray processes](#preventing-stray-processes)
    - [Available assertions](#available-assertions)

<a name="introduction"></a>
## Introduction

Applications often invoke external binaries such as `ffmpeg` to generate video thumbnails or `git` during deployments. The `laravel::process` module runs external commands cleanly, captures their output and exit status, enforces timeouts, and terminates child processes if the calling request is cancelled. In tests, you can fake external commands so your suite never depends on installed binaries.

<a name="running-processes"></a>
## Running processes

Use `process::run` to execute a command and wait for it to finish. Pass arguments as an array so each item is passed directly to the program without invoking a shell:

```rust
use laravel::process;

pub async fn show() -> laravel::Result<String> {
    let result = process::run(["git", "log", "-1", "--format=%h %s"]).await?;

    Ok(result.output().into_owned())
}
```

Inspect the returned `ProcessResult` with these methods:

```rust
result.command();       // "git log -1 '--format=%h %s'"
result.successful();    // exited with code 0
result.failed();        // exited with another code, or was killed
result.exit_code();     // Some(0), or None when killed
result.output();        // standard output, as text
result.error_output();  // standard error, as text
result.see_in_output("Merge");
result.see_in_error_output("warning");
```

For programs that output binary data such as images, read raw bytes with `output_bytes()` and `error_output_bytes()`.

<a name="failed-processes"></a>
### Failed processes

A non-zero exit code returns `Ok(result)` rather than an error, because some commands (such as `grep` returning `1` when nothing matches) use non-zero statuses normally. Chain `ensure_successful()` to convert non-zero exit codes into a `ProcessFailed` error:

```rust
use laravel::process;

let result = process::run(["git", "pull"]).await?.ensure_successful()?;
```

`ProcessFailed` includes the command, exit code, and trailing output in its message so failures are easy to diagnose in logs. Returning it from a handler produces a `500` response; inspect it directly with `error.is::<ProcessFailed>()`.

`run` itself returns an error when the binary cannot be started (for example, when it is not installed) or when the process [times out](#timeouts).

<a name="shell-commands"></a>
### Shell commands

When you need shell features such as pipes, redirects, or globs, use `Process::shell` (`sh -c` on Unix, `cmd /C` on Windows):

```rust
use laravel::process::Process;

let result = Process::shell("cat storage/logs/*.log | grep -c ERROR")
    .run()
    .await?;
```

> [!WARNING]
> Never interpolate untrusted input into a shell command. `Process::shell(format!("convert {name} thumbnail.png"))` allows command injection. Pass user input as separate arguments to `Process::new` instead, where it is never interpreted by a shell.

<a name="process-options"></a>
## Process options

Construct a `Process` builder to customize working directory, timeouts, environment variables, or standard input before calling `run`:

```rust
use laravel::prelude::*;
use laravel::process::Process;

let result = Process::new(["bash", "import.sh"])
    .path("scripts")
    .timeout(2.minutes())
    .env("IMPORT_PATH", "storage/imports")
    .run()
    .await?;
```

<a name="working-directory"></a>
### Working directory

By default, processes start in your application's [base path](configuration.md#the-base-path). Call `path` to set a different working directory (relative paths resolve against the base path).

<a name="timeouts"></a>
### Timeouts

By default, Laravel terminates processes after 60 seconds and returns `ProcessTimedOut`. Adjust this limit with `timeout`, disable it with `forever()`, or set `idle_timeout` to stop a process that produces no output for a given duration:

```rust
use laravel::prelude::*;
use laravel::process::Process;

Process::new(["bash", "import.sh"])
    .timeout(10.minutes())
    .idle_timeout(30.seconds())
    .run()
    .await?;
```

On `ProcessTimedOut`, `error.result()` exposes the output captured before termination and `error.is_idle()` tells you whether the idle timeout triggered.

<a name="environment-variables"></a>
### Environment variables

Processes inherit your application's environment, including variables loaded from `.env`. Use `env`, `envs`, and `env_remove` to customize them:

```rust
use laravel::process::Process;

Process::new(["bash", "import.sh"])
    .env("IMPORT_PATH", "storage/imports")
    .envs([("BATCH_SIZE", "500"), ("DRY_RUN", "1")])
    .env_remove("AWS_SECRET_ACCESS_KEY")
    .run()
    .await?;
```

When invoking untrusted programs, prevent secrets like `APP_KEY` from leaking by calling `without_inheriting_env()` and passing only the variables the program needs (typically including `PATH`):

```rust
Process::new(["node", "render.js"])
    .without_inheriting_env()
    .env("NODE_ENV", "production")
    .env("PATH", "/usr/local/bin:/usr/bin:/bin")
    .run()
    .await?;
```

<a name="input"></a>
### Input

Pass standard input to a process with `input`, which writes the bytes and closes stdin. Without `input`, stdin is immediately closed so programs never hang waiting for input:

```rust
use laravel::process::Process;

let result = Process::new(["wc", "-l"])
    .input("Taylor\nAbigail\n")
    .run()
    .await?;
```

<a name="process-output"></a>
## Reading output while a process runs

For long-running builds or imports (such as inside a [console command](console.md)), pass a callback to `on_output` to receive stdout and stderr chunks as they arrive:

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

Each chunk contains whatever bytes the OS delivered at once and may span partial or multiple lines; buffer and split on newlines yourself if you need line-by-line processing.

If a process writes large volumes of output that you do not want buffered in memory, chain `.quietly()`. `on_output` still receives every chunk while the final `ProcessResult` omits buffered output.

<a name="starting-processes"></a>
## Starting processes

To launch a process asynchronously while performing other work, call `start()` to obtain a `RunningProcess` handle, then await `wait()` when you need its `ProcessResult`:

```rust
use laravel::process::Process;

let import = Process::new(["bash", "import.sh"]).forever().start()?;

// Perform other work while the import runs...

let result = import.wait().await?.ensure_successful()?;
```

Call `id()` to inspect the OS process ID and `running()` to check whether the process is still active.

<a name="reading-output-as-it-arrives"></a>
### Reading output as it arrives

Call `chunks()` on a `RunningProcess` to consume its output as an async stream (allowing you to `await` operations on each chunk):

```rust
use laravel::process::Process;
use laravel::stream::StreamExt;
use tokio::io::AsyncWriteExt;

let mut import = Process::new(["bash", "import.sh"]).forever().start()?;
let log_path = laravel::config().app.storage_path("logs/import.log");
let mut log = tokio::fs::File::create(log_path).await?;
let mut chunks = import.chunks();

while let Some(output) = chunks.next().await {
    log.write_all(output.bytes()).await?;
}

let result = import.wait().await?;
```

`chunks()` may only be called once per process. To react to cancellation or other events while streaming, poll the stream inside [`task::select!`](tasks.md#concurrent-operations).

<a name="waiting-for-output"></a>
### Waiting for output

For background daemons or servers that keep running after startup, use `wait_until` to read output chunks until a predicate matches. It returns `true` when matched, or `false` if the process exited first:

```rust
use laravel::process::Process;

let mut server = Process::new(["node", "bootstrap/ssr/app.js"])
    .forever()
    .start()?;

if !server
    .wait_until(|output| output.text().contains("Listening"))
    .await
{
    server.wait().await?.ensure_successful()?;
}
```

Keep the match pattern short, since longer strings may be split across two output chunks.

<a name="signals-and-stopping"></a>
### Signals and stopping

Stop a running process gracefully with `stop(grace_period)`. On Unix, Laravel sends `Signal::Terminate` and force-kills the process if it has not exited when the grace period elapses; on Windows, it terminates the process immediately. Like `wait`, `stop` returns a `ProcessResult`:

```rust
use laravel::prelude::*;
use laravel::process::Process;

let server = Process::new(["node", "bootstrap/ssr/app.js"])
    .forever()
    .start()?;

// ...

let result = server.stop(10.seconds()).await?;
```

On Unix, send any [`Signal`](console.md#handling-signals) with `signal`:

```rust
use laravel::console::Signal;

server.signal(Signal::User2)?;
```

Dropping a `RunningProcess` or cancelling an in-flight `run`, `wait`, or `stop` future (for example, when an HTTP client disconnects) automatically terminates the child process and, on Unix, its spawned process group.

<a name="concurrent-processes"></a>
## Concurrent processes

Run multiple processes concurrently with [`task::try_join!`](tasks.md#concurrent-operations). If any process fails to start or times out, `try_join!` returns that error and terminates the others:

```rust
use laravel::process;
use laravel::task;

let (users, posts) = task::try_join!(
    process::run(["bash", "import-users.sh"]),
    process::run(["bash", "import-posts.sh"]),
)?;

println!("{}", users.output());
```

<a name="testing"></a>
## Testing

Call `process::fake()` in your tests to record external commands without executing them. By default, every faked process succeeds with empty output:

```rust
use laravel::process;
use laravel::testing::prelude::*;

#[laravel::test]
async fn importing_runs_the_script(app: Application) {
    let processes = process::fake();

    app.post("/imports").await.assert_ok();

    processes.assert_ran("bash import.sh");
}
```

Keep the returned fake handle alive while exercising your application; dropping it restores real process execution.

> [!NOTE]
> The [scheduler](scheduling.md) runs `exec` and `shell` tasks outside `laravel::process`, so `process::fake()` does not intercept them.

<a name="faking-results"></a>
### Faking results

Use `.with(pattern, result)` to fake commands matching a wildcard pattern (`*` matches any text) in registration order. Pass a string, a `process::result()`, a `process::sequence`, or a closure receiving `&Invocation`:

```rust
use laravel::process::{self, Invocation};

let processes = process::fake()
    .with("git rev-parse *", "a1b2c3\n")
    .with(
        "bash import.sh",
        process::result()
            .output("Importing...\n")
            .error_output("No such file\n")
            .exit_code(1),
    )
    .with("ls *", process::sequence(["first\n", "second\n"]))
    .with("wc -l", |process: &Invocation| {
        let lines = process
            .input()
            .unwrap_or_default()
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();

        process::result().output(format!("{lines}\n"))
    });
```

Faked failures behave like real ones (`failed()` returns `true` and `ensure_successful()` returns `ProcessFailed`). Exhausting a sequence fails subsequent invocations. Faked output is delivered to `on_output` and `chunks` one line per chunk for deterministic tests.

<a name="faking-failures"></a>
### Faking failures

Simulate timeouts and startup failures with `timed_out()` (`ProcessTimedOut`) and `failed_to_start(kind)` (`io::Error`):

```rust
use std::io;

use laravel::process;

let processes = process::fake()
    .with("ffmpeg *", process::result().output("frame=120\n").timed_out())
    .with(
        "convert *",
        process::result().failed_to_start(io::ErrorKind::NotFound),
    )
    .with(
        "rsync *",
        process::sequence([process::result().timed_out(), process::result()]),
    );
```

Pairing a failure with a success in `process::sequence` lets you test retry logic cleanly.

<a name="preventing-stray-processes"></a>
### Preventing stray processes

Call `prevent_stray_processes` to fail any command that does not match an explicit `.with(..)` pattern:

```rust
use laravel::process;

let processes = process::fake()
    .with("git *", "")
    .prevent_stray_processes();
```

<a name="available-assertions"></a>
### Available assertions

Chain assertions against recorded command lines:

```rust
use laravel::prelude::*;
use laravel::process;

let processes = process::fake();

// Exercise your application...

processes
    .assert_ran("git pull")
    .assert_ran_times("git pull", 1)
    .assert_not_ran("git push")
    .assert_ran_in_order(["git pull", "bash import.sh"])
    .assert_ran_where(|process| {
        process.command() == "bash import.sh"
            && process.timeout() == Some(5.minutes().into())
    });

processes.assert_nothing_ran();
```

`Invocation` exposes `command`, `program`, `arguments`, `path`, `timeout`, `env`, and `input`. Because command strings quote arguments containing spaces (such as `convert 'my photo.png' thumbnail.png`), compare `program()` and `arguments()` directly when checking exact argument lists:

```rust
processes.assert_ran_where(|process| {
    process.program() == "convert"
        && process.arguments() == ["my photo.png", "thumbnail.png"]
});
```

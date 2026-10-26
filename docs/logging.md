# Logging

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Log levels](#log-levels)
    - [Formats](#formats)
    - [Channels](#channels)
    - [Channel levels and formats](#channel-levels-and-formats)
- [Writing log messages](#writing-log-messages)
    - [Structured fields](#structured-fields)
- [Request context](#request-context)
    - [Request IDs](#request-ids)
    - [Command context](#command-context)
    - [Adding context](#adding-context)
- [Errors and panics](#errors-and-panics)
- [Framework log lines](#framework-log-lines)
- [Sending logs elsewhere](#sending-logs-elsewhere)
    - [Sentry](#sentry)
    - [From packages](#from-packages)
- [Installing the logger yourself](#installing-the-logger-yourself)

<a name="introduction"></a>
## Introduction

Logs show you what's happening inside your application. Laravel Omega writes them to standard error, daily files, or both, as readable text or JSON.

Logging is built on [`tracing`](https://docs.rs/tracing), the widely used logging library for async Rust. If you've used it before, there's nothing new to learn. Every crate that logs with `tracing`, including your packages and your database driver, writes to the same place in the same format.

<a name="configuration"></a>
## Configuration

The `logging` section of your [configuration](configuration.md) controls logging. It reads these environment variables:

| Field | Variable | Default |
| --- | --- | --- |
| `level` | `RUST_LOG`, or else `LOG_LEVEL` | `info` |
| `format` | `LOG_FORMAT` | `text` |
| `channels` | `LOG_CHANNEL`, such as `stderr,daily` | `stderr` |
| a channel's level | `LOG_DAILY_LEVEL`, `LOG_STDERR_LEVEL`, `LOG_STDOUT_LEVEL` | `level` |
| `path` | | `storage/logs` |
| `days` | `LOG_DAILY_DAYS` | `14` |

<a name="log-levels"></a>
### Log levels

The level decides which messages Laravel Omega writes: `trace`, `debug`, `info`, `warn`, `error`, or `off`. It writes messages at the given level and above, so `info` writes `info`, `warn`, and `error` messages. Five more names work too, each mapped to the closest level. `notice` is `info`, `warning` is `warn`, and `critical`, `alert`, and `emergency` are `error`.

You may also give each module its own level with `tracing`'s filter syntax. Use it to get more detail from your own code while keeping a noisy dependency quiet:

```ini
LOG_LEVEL=info,app=debug,sqlx=warn
```

`RUST_LOG` works too, and wins over `LOG_LEVEL` when both are set. An invalid level, such as `LOG_LEVEL=verbose`, stops your application from starting instead of silently logging nothing.

<a name="formats"></a>
### Formats

The `text` format writes one readable line per message. In production, you'll likely want `json`, which writes one JSON object per line for your log aggregator to index:

```ini
LOG_FORMAT=json
```

<a name="channels"></a>
### Channels

Channels decide where Laravel Omega writes your logs:

| Channel | Where |
| --- | --- |
| `stderr` | Standard error, where process managers and containers collect logs. The default. |
| `stdout` | Standard output. |
| `daily` | A file per day in `storage/logs`, such as `laravel.2026-10-04.log`, keeping the last `LOG_DAILY_DAYS` days, or every day with `LOG_DAILY_DAYS=0`. |

To write to more than one, list them. A new application writes to both your terminal and a daily file:

```ini
LOG_CHANNEL=stderr,daily
```

Text logs on `stdout` and `stderr` are colored when they go to a terminal. To keep colors when output is piped, such as through `concurrently`, set `FORCE_COLOR=1`. A nonempty `NO_COLOR` turns colors off, even when `FORCE_COLOR` is set. Daily files and JSON logs are never colored.

<a name="channel-levels-and-formats"></a>
### Channel levels and formats

The level and format apply to every channel unless a channel has its own. A new application keeps only warnings and errors in its files, while your terminal shows `info` and above:

```ini
LOG_LEVEL=info
LOG_DAILY_LEVEL=warn
```

A channel's level takes the same filters as `LOG_LEVEL`, such as `warn,app=info`.

To give a channel its own format, list your channels in a `src/config/logging.rs` [config file](configuration.md#config-files). This one writes the daily files as JSON:

```rust
// src/config/logging.rs
use laravel::config::Env;
use laravel::config::logging::{LogChannel, LogFormat, Logging};

pub fn config(env: &Env) -> Logging {
    Logging {
        channels: vec![
            LogChannel::stderr(),
            LogChannel::daily().level("warn").format(LogFormat::Json),
        ],
        ..Logging::from_env(env)
    }
}
```

Then register it in `src/config/mod.rs` alongside your other config files, with `mod logging;` and `config.logging = logging::config(env);`.

<a name="writing-log-messages"></a>
## Writing log messages

You may write log messages with `tracing`'s macros, one for each level:

```rust
tracing::trace!("Exploring the details");
tracing::debug!("Looking up the user");
tracing::info!("The order was placed");
tracing::warn!("The payment provider is slow");
tracing::error!("The payment failed");
```

<a name="structured-fields"></a>
### Structured fields

Instead of formatting values into the message, pass them as fields. Laravel Omega writes them alongside the message, and in the `json` format your log aggregator can search them:

```rust
tracing::info!(order.id = order.id, total = order.total, "The order was placed");
```

To pass a value through its `Display` or `Debug` implementation, prefix it with `%` or `?`:

```rust
tracing::warn!(%user.email, ?retries, "The welcome email bounced");
```

<a name="request-context"></a>
## Request context

Every request runs inside a `request` span with its ID, method, path, and matched route. Each message written while handling the request carries these fields, whether it comes from your code or a package:

```text
INFO request{id=4bf92f3577b34da6a3ce929d0e0e4736 method=GET path=/users/1 route=/users/{user}}: app::users: Looking up the user
```

In the `json` format, the request span is the first object in the line's `spans` list. When the message isn't in a span of your own, the request span is also the line's `span` object. As each request finishes, Laravel Omega writes a line with its status and duration.

<a name="request-ids"></a>
### Request IDs

Each response includes its request's ID in the `X-Request-Id` header. When a user reports that something went wrong, search your logs for that ID to find the request's log lines.

A request that arrives with an `X-Request-Id` header, such as from a load balancer, keeps that ID, so one ID can follow a request through all of your services. To use the ID yourself, take a `RequestId` argument in your handler, or call `request.id()`:

```rust
use laravel::http::RequestId;

pub async fn show(id: RequestId) -> String {
    format!("Your request was {id}")
}
```

<a name="command-context"></a>
### Command context

Every console command runs inside a `command` span with the command's name, so tracing tools can time a command and group what it did. Each message it writes carries the span, including the error reported if the command fails. The stdout and stderr channels leave that error out, because the command already displays it:

```text
INFO command{command=reports:generate}: app::reports: Generating the monthly report
```

`serve`, `schedule:work`, and `queue:work` run until they're stopped, so they have no command span. Their requests, scheduled tasks, and jobs have spans of their own. Each [scheduled task](scheduling.md) runs inside a `scheduled_task` span with the task's description. Each attempt of a [queued job](queues.md) runs inside a `job` span with the job's ID, name, connection, queue, and attempt number.

<a name="adding-context"></a>
### Adding context

Your application knows things about a request that Laravel Omega doesn't, such as which tenant the user belongs to. `laravel::context::add` attaches a value to every message written afterwards while handling the request. That includes any reported failure. A middleware is a good place to add it:

```rust
use laravel::http::{Next, Request, Response, middleware};

#[middleware]
pub async fn identify_tenant(request: Request, next: Next) -> Response {
    // `acme.example.com` is the `acme` tenant.
    let tenant = request.host().split('.').next().unwrap_or_default();
    laravel::context::add("tenant", tenant);

    next.run(request).await
}
```

In the `text` format, the values follow the message's own fields. In `json`, they're the line's `context` object:

```text
INFO request{id=4bf92f… method=POST path=/orders route=/orders}: app::orders: Order placed order_id=1042 tenant="acme"
```

You may read the values back, too. For values only your own code needs, use `add_hidden`, which keeps them out of the logs:

```rust
use laravel::context;

context::add("tenant", "acme");
context::add_hidden("feature_flags", flags);

let tenant: Option<String> = context::get("tenant");
let flags: Option<Flags> = context::get_hidden("feature_flags");

context::has("tenant");          // true
context::all();                  // every value added with `add`, as JSON
context::forget("tenant");
```

Only your channels write these values for you. A layer you [add yourself](#sending-logs-elsewhere), such as Sentry's, can read them with `context::all()`. That layer also receives messages logged outside a request, such as at startup, so check for a context first:

```rust
let values = Context::current().map(|_| laravel::context::all()).unwrap_or_default();
```

[Reporters](errors.md#reporting-errors) always run in a context, so they can call `context::all()` directly.

The values belong to the request and are gone when it ends. Work in [`Application::scope`](context.md) has values of its own, and a task you spawn keeps the request's values when you run it with `Context::scope`.

<a name="errors-and-panics"></a>
## Errors and panics

The [error handler](errors.md) logs each failure with its type, where it was created, the errors that caused it, and the request's context. When a handler panics, the log line includes the file and line where it panicked:

```text
ERROR request{id=… method=GET path=/reports}: error reported error=No such file or directory (os error 2) type="core::io::error::Error" location=src/http/handlers/reports.rs:42:31 causes=[]
ERROR request{id=… method=GET path=/reports}: error reported error=panic at src/http/handlers/reports.rs:42:9: the disk is full type="laravel::exceptions::panic::Panic" causes=[]
```

> [!NOTE]
> The `type` field is a diagnostic name from Rust's `std::any::type_name`, and may change between compiler versions. Match error types in code with `error.is::<E>()`, not these strings.

<a name="framework-log-lines"></a>
## Framework log lines

Laravel Omega logs what it does under `laravel::` targets, with structured fields, so you can watch requests, queries, and cache lookups without instrumenting them yourself. Lines below `info` are quiet by default. Raise a target's level to see them:

```ini
LOG_LEVEL=info,laravel::cache=debug,sqlx::query=debug
```

| Target | Level | What it logs |
| --- | --- | --- |
| `laravel::request` | `info` | Each request as it finishes, with its `status` and `duration_ms`, inside the [request span](#request-context). Health checks log at `debug` |
| `laravel::console` | `debug` | Each [console command](console.md) as it finishes, with its `exit_code` and `duration_ms`, inside the [command span](#command-context) |
| `laravel::http::client` | `debug` | Each [outgoing request](http-client.md) as it finishes, with its `status` or `error` and `duration_ms`, inside an `http_client` span |
| `laravel::cache` | `debug` | Each key the [cache](cache.md#logging) reads, writes, or removes, with the `store`, `key`, and `duration_ms` |
| `laravel::redis` | `debug` | Each [Redis](redis.md) command and pipeline, with the `connection`, `command` name, `commands` count, `duration_ms`, and any `error`. Arguments aren't logged |
| `laravel::view` | `debug` | Each [view](views.md) rendered, with its `view` name and `duration_ms` |
| `sqlx::query` | `debug` | Each [database](database.md) statement, from SQLx. Statements slower than a second log at `warn` |

Every line written while handling a request carries the request span, and every line written by a command carries the command span, so their queries, cache lookups, and outgoing requests are grouped with them. Queries, cache operations, and Redis commands also run in `debug` spans of their own, for [tracing](tracing.md). Your channels leave those spans out, so a query's line shows only the request or command span. Use these targets for debugging tools and metrics: a [layer](#sending-logs-elsewhere) filtered to the targets you care about receives each line with its fields. Field names are stable. Message wording may change.

With `APP_ENV=local`, text console channels show request completions as `GET /users 200 12ms`. Daily files, JSON, and added layers retain the full request fields. Other log messages and level filters are unchanged.

<a name="sending-logs-elsewhere"></a>
## Sending logs elsewhere

Since Laravel Omega logs with `tracing`, anything that receives `tracing` events can receive your logs, such as error trackers or a layer of your own. To export traces to OpenTelemetry, see [Tracing](tracing.md). Add these `tracing` *layers* alongside your channels with `with_logging` in your application's `src/app.rs`:

```rust
Application::configure()
    .with_logging(|logging, _| {
        logging.layer(my_layer);
    })
```

A layer receives every event at every level, so use `tracing_subscriber`'s `with_filter` to choose what it gets.

<a name="sentry"></a>
### Sentry

For example, to send errors to [Sentry](https://sentry.io), add its `sentry` and `sentry-tracing` crates, initialize Sentry in your `main`, and add its layer, filtered to errors:

```rust
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;

Application::configure()
    .with_logging(|logging, _| {
        logging.layer(sentry_tracing::layer().with_filter(LevelFilter::ERROR));
    })
```

The [error handler](errors.md) logs every failure at the `error` level inside the request span, so failures arrive in Sentry along with errors you log yourself. The Sentry layer doesn't attach values added with `context::add`. [Adding context](#adding-context) shows how a layer can read them. To send failures somewhere a layer can't reach, register a [reporter](errors.md#reporting-errors).

<a name="from-packages"></a>
### From packages

[Service providers](providers.md) may add layers through `app.logging()` in their `register` method, so a package can bring its own integration. Since `app.config()` holds your final configuration, the package can decide whether to add its layer at all:

```rust
impl ServiceProvider for TelemetryServiceProvider {
    fn register(&self, app: &mut Registrar) {
        if app.config().section::<TelemetryConfig>().enabled {
            app.logging().layer(telemetry_layer());
        }
    }
}
```

<a name="installing-the-logger-yourself"></a>
## Installing the logger yourself

Your application's binary installs the logger for every [console command](console.md), including `serve`. If the logger can't write to a channel, such as a `daily` channel whose directory isn't writable, the command doesn't run. If you serve your application from your own code, install the logger yourself and keep the guard it returns. Dropping the guard writes any lines that are still waiting, and exports any waiting [spans](tracing.md).

```rust
let app = app::create();
let _logs = app.init_logging()?;
```

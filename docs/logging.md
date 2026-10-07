# Logging

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Log Levels](#log-levels)
    - [Formats](#formats)
    - [Channels](#channels)
    - [Channel Levels and Formats](#channel-levels-and-formats)
- [Writing Log Messages](#writing-log-messages)
    - [Structured Fields](#structured-fields)
- [Request Context](#request-context)
    - [Request IDs](#request-ids)
    - [Adding Context](#adding-context)
- [Errors and Panics](#errors-and-panics)
- [Laravel Cloud](#laravel-cloud)
    - [The Log Socket](#the-log-socket)
    - [Log Lines](#cloud-log-lines)
    - [Request IDs](#cloud-request-ids)
    - [Exceptions](#cloud-exceptions)
    - [Levels](#cloud-levels)
    - [Large Records](#cloud-large-records)
    - [Output Outside the Logger](#output-outside-the-logger)
- [Sending Logs Elsewhere](#sending-logs-elsewhere)
    - [Sentry](#sentry)
    - [From Packages](#from-packages)
- [Installing the Logger Yourself](#installing-the-logger-yourself)

<a name="introduction"></a>
## Introduction

Logs help you follow requests and diagnose failures. Laravel Omega writes them to standard error, daily files, [Laravel Cloud](#laravel-cloud) or any mix, in a format for reading while you develop, or for log aggregators to index.

Laravel Omega logs with [`tracing`](https://docs.rs/tracing), a logging and diagnostics library for async Rust. That means there's nothing new to learn if you've used it, and every crate in your application that logs with `tracing` (Laravel Omega, your packages, your database driver) writes to the same place, in the same format.

<a name="configuration"></a>
## Configuration

Logging is configured by the `logging` section of your [configuration](configuration.md), from these environment variables:

| Field | Variable | Default |
| --- | --- | --- |
| `level` | `RUST_LOG`, or else `LOG_LEVEL` | `info` |
| `format` | `LOG_FORMAT` | `pretty`, or `cloud` on [Laravel Cloud](#laravel-cloud) |
| `channels` | `LOG_CHANNEL`, such as `stderr,daily` | `stderr`, or `cloud` on Laravel Cloud |
| a channel's level | `LOG_DAILY_LEVEL`, `LOG_STDERR_LEVEL`, `LOG_STDOUT_LEVEL`, `LOG_CLOUD_LEVEL` | `level` |
| `path` | | `storage/logs` |
| `days` | `LOG_DAILY_DAYS` | `14` |
| `cloud_socket` | `LARAVEL_CLOUD_LOG_SOCKET` | `unix:///tmp/cloud-init.sock` |
| `cloud_channel` | `APP_ENV`, or else `LARAVEL_CLOUD_ENV_NAME` | `local` |

<a name="log-levels"></a>
### Log Levels

The level decides which messages are written: `trace`, `debug`, `info`, `warn` or `error`, or `off`. Messages at the given level and above are written, so `info` writes `info`, `warn` and `error` messages. PHP Laravel's levels work too, as the closest of these: `notice` is `info`, `warning` is `warn`, and `critical`, `alert` and `emergency` are `error`.

You may also give each module a level of its own, with `tracing`'s filter syntax. This is handy for turning up the detail on your own code, while keeping a chatty dependency quiet:

```ini
LOG_LEVEL=info,app=debug,sqlx=warn
```

Rust developers often reach for `RUST_LOG` out of habit, so it works too, and wins over `LOG_LEVEL` when both are set. A level that isn't one, such as `LOG_LEVEL=verbose`, stops your application from starting, rather than quietly logging nothing.

<a name="formats"></a>
### Formats

| Format | Writes |
| --- | --- |
| `pretty` | One short line per message, for developing. The default. |
| `text` | One line per message, as `tracing` writes it. |
| `json` | One JSON object per line, for log aggregators to index. |
| `cloud` | One line of [Laravel Cloud](#laravel-cloud)'s JSON per message. The default on Cloud. |

The `pretty` line starts with the time, in your local time zone (or UTC where the system has none), then the level, the message, its fields, and a tag for the request it was logged in. A failure gets lines of its own, with the errors that caused it:

```text
14:03:07 INFO    Looking up the user  user_id=42  [7f3a9c21 GET /users/1 route=/users/{user}]
14:03:08 ERROR   error reported
    std::io::error::Error: No such file or directory (os error 2)
      at src/http/handlers/reports.rs:42:31
    Caused by: the disk is full
```

Colors are only used when the channel writes to a terminal and the `NO_COLOR` environment variable is unset or empty. That goes for the `text` format too. Control characters in a message or a field, such as an escape sequence, are written escaped, so a logged value can't drive your terminal.

In production, you'll likely want `json`, or `cloud` when you deploy to Laravel Cloud:

```ini
LOG_FORMAT=json
```

<a name="channels"></a>
### Channels

Channels decide where log lines are written:

| Channel | Where |
| --- | --- |
| `stderr` | Standard error, where process managers and containers collect logs. The default. |
| `stdout` | Standard output. |
| `daily` | A file per day in `storage/logs`, such as `laravel.2026-10-04.log`, keeping the last `LOG_DAILY_DAYS` days. |
| `cloud` | [Laravel Cloud](#laravel-cloud)'s log socket. |

To write to more than one, list them. Every line goes to every channel, like PHP Laravel's `stack` channel. A new application writes to both your terminal and a daily file:

```ini
LOG_CHANNEL=stderr,daily
```

Output is written on a background thread; formatting and queueing still happen where the event is logged. The `cloud` channel is the exception: it [writes where the event is logged](#the-log-socket).

<a name="channel-levels-and-formats"></a>
### Channel Levels and Formats

The level and format apply to every channel, unless a channel has its own. A new application keeps only warnings and errors in its files, while your terminal shows `info` and above:

```ini
LOG_LEVEL=info
LOG_DAILY_LEVEL=warn
```

A channel's level takes the same filters as `LOG_LEVEL`, such as `warn,app=info`. In production, you might keep only `stderr` for your platform to collect, or only `daily` on a server of your own, without changing any code.

To give a channel a format of its own too, list the channels in a `src/config/logging.rs` [config file](configuration.md#config-files) of your own. Here, the files are written as JSON:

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

Then gather it with your other config files, in `src/config/mod.rs`, as `config.logging = logging::config(env);`. If it's your first config file, see [Config Files](configuration.md#config-files) for setting that module up.

<a name="writing-log-messages"></a>
## Writing Log Messages

Write log messages with `tracing`'s macros, one per level:

```rust
tracing::trace!("Exploring the details");
tracing::debug!("Looking up the user");
tracing::info!("The order was placed");
tracing::warn!("The payment provider is slow");
tracing::error!("The payment failed");
```

<a name="structured-fields"></a>
### Structured Fields

Rather than formatting values into the message, pass them as fields. They're written alongside the message, and in the `json` format, each is a field your log aggregator can search:

```rust
tracing::info!(order.id = order.id, total = order.total, "The order was placed");
```

Values that implement `Display` or `Debug` can be passed with `%` and `?`:

```rust
tracing::warn!(%user.email, ?retries, "The welcome email bounced");
```

<a name="request-context"></a>
## Request Context

Every request runs inside a `request` span with its ID, method and path, and its route once one matches. Every message written while handling the request carries them automatically, including messages from your own code and from packages, with nothing for you to pass along:

```text
14:03:07 INFO    Looking up the user  [4bf92f35 GET /users/1 route=/users/{user}]
```

The `pretty` tag shortens the ID to its first eight characters. The `text` format writes the span as `tracing` does, in full:

```text
INFO request{id=4bf92f3577b34da6a3ce929d0e0e4736 method=GET path=/users/1 route=/users/{user}}: app::users: Looking up the user
```

In the `json` format, they're the first object in the line's `spans` list, which holds every span the message was written in, and the line's `span` object when the message isn't in a span of your own. Laravel Omega also writes a line for each request as it finishes, with its status and duration.

<a name="request-ids"></a>
### Request IDs

Each response returns its request's ID in the `X-Request-Id` header. When a user reports that something went wrong, the ID leads straight to the request's log lines.

A request that arrives with an `X-Request-Id` header, such as from a load balancer, keeps its ID, so one ID follows a request through each of your services. To use the ID yourself, take a `RequestId` argument in your handler, or call `request.id()`:

```rust
use laravel::http::RequestId;

pub async fn show(id: RequestId) -> String {
    format!("Your request was {id}")
}
```

<a name="adding-context"></a>
### Adding Context

Your application knows things about a request that Laravel Omega doesn't, such as who the user is, or which tenant they belong to. Like PHP Laravel's `Context` facade, `laravel::context::add` adds a value that every message written afterwards while handling the request carries, including the failure reported if the request fails. A middleware is a good place for it:

```rust
use laravel::http::{Middleware, Next, Response};
use laravel::Request;

pub struct IdentifyTenant;

impl Middleware for IdentifyTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // `acme.example.com` is the `acme` tenant.
        let tenant = request.host().split('.').next().unwrap_or_default();
        laravel::context::add("tenant", tenant);

        Ok(next.run(request).await)
    }
}
```

In the `pretty` and `text` formats, the values follow the message's own fields, and in `json` and `cloud`, they're the line's `context` object:

```text
14:03:07 INFO    Order placed  order_id=1042 tenant=acme  [4bf92f35 POST /orders route=/orders]
```

```text
INFO request{id=4bf92f… method=POST path=/orders route=/orders}: app::orders: Order placed order_id=1042 tenant="acme"
```

The values can be read back, too. Values added with `add_hidden` are kept out of the logs, for values only your own code reads:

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

Your channels write the values. A layer you [add yourself](#sending-logs-elsewhere), such as Sentry's, receives `tracing`'s events as they are. It's called as each message is logged, in the context that logged it, so it can read the values, but it also receives messages logged outside the application, such as at startup, so check for a context first:

```rust
let values = Context::current().map(|_| laravel::context::all()).unwrap_or_default();
```

[Reporters](errors.md#reporting-errors) always run in a context, so they can call `context::all()` directly.

The values belong to the request, and are gone when it ends; work in [`Application::scope`](context.md) has values of its own. A task you spawn takes them along when you run it in the request's context with `Context::scope`, as it does for every helper.

<a name="errors-and-panics"></a>
## Errors and Panics

Failures your handlers return are logged by the [error handler](errors.md), with their type, where they were made and the errors that caused them, and with the request's context like every other message. A handler that panics is logged with the file and line it panicked at. In the default `pretty` format, with backtraces enabled, a failure looks like this:

```text
14:03:08 ERROR   error reported  code=2  [4bf92f35 GET /reports route=/reports]
    std::io::error::Error: No such file or directory (os error 2)
      at src/http/handlers/reports.rs:42:31
    Caused by: the disk is full
      #0 src/http/handlers/reports.rs:42 in app::reports::export
```

And in the `text` format:

```text
ERROR request{id=… method=GET path=/reports}: error reported error=No such file or directory (os error 2) type="std::io::error::Error" location=src/http/handlers/reports.rs:42:31 causes=[]
ERROR request{id=… method=GET path=/reports}: error reported error=Panic at src/http/handlers/reports.rs:42:9: the disk is full type="laravel::error::Message" causes=[]
```

<a name="laravel-cloud"></a>
## Laravel Cloud

[Laravel Cloud](https://cloud.laravel.com) shows an application's logs in its dashboard, and for lines in the Monolog JSON format PHP Laravel writes, it lists them as your application's own logs, with their level, context and exceptions. Laravel Omega writes that format when it runs on Cloud, with nothing for you to configure.

Cloud sets `LARAVEL_CLOUD=1` in your environment. When it's `1`, the `cloud` channel and the `cloud` format are the defaults, unless `LOG_CHANNEL` or `LOG_FORMAT` says otherwise. Any other value, such as `true`, is not Laravel Cloud. To try the format on your own machine, set them yourself:

```ini
LOG_CHANNEL=stdout
LOG_FORMAT=cloud
```

Cloud's proxy already logs every request, so there's no access log for you to add.

<a name="the-log-socket"></a>
### The Log Socket

Every process in your container shares one standard output pipe, and when several write large lines at once, the lines can interleave and corrupt each other. So on Cloud, the `cloud` channel writes to a socket instead, where each line stays whole. It's `unix:///tmp/cloud-init.sock` unless `LARAVEL_CLOUD_LOG_SOCKET` says otherwise. It takes a `unix://` path, or a `tcp://host:port` or `host:port` address:

```ini
LARAVEL_CLOUD_LOG_SOCKET=tcp://127.0.0.1:9000
```

An address that isn't one writes to standard output. Logging never stops your application. If the socket can't be reached, or a write to it takes longer than two seconds, the line is written to standard output instead, and so is every line for the next five seconds, after which the socket is tried again.

The socket is written where the event is logged, rather than on a background thread, so each line is written whole. The cost is that when the socket's proxy is slow to read, a request that logs can wait for it, for at most the two seconds, before it carries on.

<a name="cloud-log-lines"></a>
### Log Lines

Each line is a JSON object with the seven keys of a Monolog record:

```json
{"message":"Order placed","context":{"id":"4bf92f3577b34da6a3ce929d0e0e4736","method":"POST","path":"/orders","cloud_request_id":"a3f1c2d4-5b6e-4f70-8a91-0b2c3d4e5f60","route":"/orders","tenant":"acme","order_id":1042},"level":200,"level_name":"INFO","channel":"production","datetime":"2026-10-07T14:03:07.123456+00:00","extra":{"logger":"app::orders"}}
```

| Key | Holds |
| --- | --- |
| `message` | The message. |
| `context` | The message's fields, the fields of the spans it was written in, such as the request's ID, method, path and route, and the values added with [`context::add`](#adding-context). |
| `level`, `level_name` | The [level](#cloud-levels). |
| `channel` | `logging.cloud_channel`: `APP_ENV`, or else `LARAVEL_CLOUD_ENV_NAME`, or else `local`. |
| `datetime` | When it was logged, in UTC. |
| `extra.logger` | The module that logged it, such as `app::orders`. |

The channel name is read from your application's environment when its configuration is created. Set `logging.cloud_channel` in your configuration to override it.

When a name is in more than one place, a message's own fields win over the context's values, and those win over the spans'. A task you spawn from a handler keeps the context's values when you run it with `Context::scope`, but the request's own fields belong to its span, which a spawned task doesn't enter. Instrument the task with the request's span too, to keep them, and the Cloud request ID:

```rust
use laravel::context::Context;
use tracing::Instrument;

let context = Context::current().expect("handling a request");

tokio::spawn(
    context
        .scope(async {
            tracing::info!("Sending the receipt");
        })
        .instrument(tracing::Span::current()),
);
```

<a name="cloud-request-ids"></a>
### Request IDs

Cloud gives every request an ID in its `Cloud-Request-ID` header, which the dashboard uses to gather a request's logs together. Laravel Omega puts it in `context.cloud_request_id` of every line written while handling the request, including those from your packages. It isn't a top-level key.

The header is only trusted on Cloud, and only when it's 1 to 128 letters, digits, `.`, `_`, `:` or `-`. Anywhere else, or when it's anything else, it's ignored. The `X-Request-Id` header is never used for it; that's [your request's own ID](#request-ids). The ID is the platform's, so a field of yours named `cloud_request_id` can't replace it.

<a name="cloud-exceptions"></a>
### Exceptions

The failures [the error handler](errors.md) logs, and the panics it catches, are one record each, with an `exception` in their context, as Laravel Cloud shows exceptions of a Laravel application:

```json
{"class":"std::io::error::Error","message":"No such file or directory (os error 2)","code":2,"file":"src/http/handlers/reports.rs:42:31","trace":["src/http/handlers/reports.rs:42 in app::reports::export"],"previous":{"class":"Error","message":"the disk is full","code":0,"file":"","trace":[]}}
```

The errors that caused the failure are its `previous` chain, nested to a depth of nine. The `code` is the raw OS code of the first IO error in the source chain, or `0` when none is available. With `RUST_BACKTRACE=1` (or `RUST_LIB_BACKTRACE=1`), captured errors and panics include up to 100 `trace` frames, innermost first, as `path:line in symbol`. Panics capture their trace before unwinding. Named frames without source information keep their symbol; unnamed or `<unknown>` frames without a source are skipped. Release builds carry no line numbers unless you ask for them, so add `debug = "line-tables-only"` to `[profile.release]` in your `Cargo.toml` for frames with `path:line`. Without a captured backtrace, `trace` is still present as `[]`. The `file` keeps the error or panic's location; a panic without one uses its innermost source frame. Pretty logging prints the first ten frames below the causes, followed by the remaining count. An error you log yourself as a field of `&dyn std::error::Error` becomes an `exception` too, with the errors it was caused by:

```rust
tracing::error!(error = &error as &dyn std::error::Error, "The receipt wasn't sent");
```

A panic with no reporting boundary to catch it, such as one in a task you spawned or while a response body streams, is logged once, as an `Uncaught exception` at `CRITICAL`, with the name of the thread in its context. It keeps any active context and span, and replaces the lines Rust's own panic message prints to standard error, which would show up as an entry per line.

<a name="cloud-levels"></a>
### Levels

`tracing` has fewer levels than Monolog, so they collapse:

| `tracing` | `level` | `level_name` |
| --- | --- | --- |
| `TRACE`, `DEBUG` | `100` | `DEBUG` |
| `INFO` | `200` | `INFO` |
| `WARN` | `300` | `WARNING` |
| `ERROR` | `400` | `ERROR` |
| A panic outside a reporting boundary | `500` | `CRITICAL` |

There's no source for `NOTICE`, `ALERT` or `EMERGENCY`: `tracing` has no such levels, so the dashboard never shows them.

<a name="cloud-large-records"></a>
### Large Records

Cloud takes a line of under 256 KiB, so a bigger record is cut down until it fits, rather than being lost. In order, until it fits:

1. Strings in the message and context are cut to 16 KiB, ending in ` [truncated]`, and an exception keeps 20 trace frames and loses its `previous` chain.
2. The context is replaced by the `exception` and `cloud_request_id`, and a `truncated` note: `context dropped: record exceeded 256 KiB`.
3. The `truncated` note stands alone, with a shorter message.

Before a line is built, values are also limited to 1,000 items per object or list, nine levels deep, and about a million characters in all. What's beyond is replaced by a note, such as `Over 1000 items (1500 total), aborting normalization`. A value that can't be formatted, or whose `Debug` panics, is written as `[unprintable type]`; it never stops the line from being written.

<a name="output-outside-the-logger"></a>
### Output Outside the Logger

Only what's logged with `tracing` is written in this format. Anything your code or its dependencies print with `println!` or `eprintln!`, and anything written before the logger starts, stays plain text, and is listed as a plain-text entry in the dashboard, which isn't an application log. Use `tracing` to see it as one.

<a name="sending-logs-elsewhere"></a>
## Sending Logs Elsewhere

Since Laravel Omega logs with `tracing`, anything that receives `tracing` events can receive your logs: error trackers, OpenTelemetry exporters, or a layer of your own. These are `tracing` *layers*, and you add them alongside your channels with `with_logging`, in your application's `src/app.rs`:

```rust
Application::configure()
    .with_logging(|logging, _| {
        logging.layer(my_layer);
    })
```

A layer receives every event, at every level, so filter it to choose what it gets, with `tracing_subscriber`'s `with_filter`.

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

That's all it takes to send your application's failures to Sentry: the [error handler](errors.md) logs every failure at the `error` level, with its causes inside the request span, so they arrive along with errors you log yourself. Values added with `context::add` aren't automatically attached to custom layers; see [Adding Context](#adding-context). Your log files keep what their channel's level allows, while only errors reach your error tracker. To send failures somewhere a layer can't reach, register a [reporter](errors.md#reporting-errors).

<a name="from-packages"></a>
### From Packages

[Service providers](providers.md) may add layers too, from their `logging` method, so a package can bring its own integration. It receives your configuration, so the package can decide whether to add its layer at all:

```rust
impl ServiceProvider for TelemetryServiceProvider {
    fn logging(&self, logging: &mut LogLayers, config: &Config) {
        logging.layer(telemetry_layer());
    }
}
```

<a name="installing-the-logger-yourself"></a>
## Installing the Logger Yourself

Your application's binary installs the logger for every [console command](console.md), including `serve`. If you serve your application from code of your own, install it yourself, and hold on to the guard it returns: dropping it flushes the lines still waiting to be written.

```rust
let app = app::create();
let _logs = app.init_logging()?;
```

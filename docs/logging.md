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
- [Sending Logs Elsewhere](#sending-logs-elsewhere)
    - [Sentry](#sentry)
    - [From Packages](#from-packages)
- [Installing the Logger Yourself](#installing-the-logger-yourself)

<a name="introduction"></a>
## Introduction

Logs help you follow requests and diagnose failures. Laravel Omega writes them to standard error, daily files, or both, with text and JSON formats.

Laravel Omega logs with [`tracing`](https://docs.rs/tracing), a logging and diagnostics library for async Rust. That means there's nothing new to learn if you've used it, and every crate in your application that logs with `tracing` (Laravel Omega, your packages, your database driver) writes to the same place, in the same format.

For opt-in HTTP request and console command traces, see [OpenTelemetry](telemetry.md). Trace export runs alongside your logging channels; it does not export log records.

<a name="configuration"></a>
## Configuration

Logging is configured by the `logging` section of your [configuration](configuration.md), from these environment variables:

| Field | Variable | Default |
| --- | --- | --- |
| `level` | `RUST_LOG`, or else `LOG_LEVEL` | `info` |
| `format` | `LOG_FORMAT` | `text` |
| `channels` | `LOG_CHANNEL`, such as `stderr,daily` | `stderr` |
| a channel's level | `LOG_DAILY_LEVEL`, `LOG_STDERR_LEVEL`, `LOG_STDOUT_LEVEL` | `level` |
| `path` | | `storage/logs` |
| `days` | `LOG_DAILY_DAYS` | `14` |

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

The `text` format writes one readable line per message, for people. In production, you'll likely want `json`, which writes one JSON object per line, for log aggregators to index:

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

To write to more than one, list them. Every line goes to every channel, like PHP Laravel's `stack` channel. A new application writes to both your terminal and a daily file:

```ini
LOG_CHANNEL=stderr,daily
```

Output is written on a background thread; formatting and queueing still happen where the event is logged.

Text logs on `stdout` and `stderr` use colors when the stream is a terminal. Set `FORCE_COLOR=1` to retain colors when output is piped, such as through `concurrently` (values `2`, `3`, or an empty value also enable colors). `FORCE_COLOR=0` disables colors. A nonempty `NO_COLOR` disables colors even when `FORCE_COLOR` is set; an empty `NO_COLOR` has no effect. Daily files and JSON logs never use colors.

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

In the `text` format, the values follow the message's own fields, and in `json`, they're the line's `context` object:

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

Failures your handlers return are logged by the [error handler](errors.md), with their type, where they were made and the errors that caused them, and with the request's context like every other message. A handler that panics is logged with the file and line it panicked at:

```text
ERROR request{id=… method=GET path=/reports}: error reported error=No such file or directory (os error 2) type="core::io::error::Error" location=src/http/handlers/reports.rs:42:31 causes=[]
ERROR request{id=… method=GET path=/reports}: error reported error=Panic at src/http/handlers/reports.rs:42:9: the disk is full type="laravel::error::Message" causes=[]
```

Type names are diagnostic strings from Rust's `std::any::type_name` and can change between compiler versions. For example, Rust 1.99 names `std::io::Error` as `core::io::error::Error`; older versions may use `std::io::error::Error`. Match error types with `error.is::<E>()`, not these strings.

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

[Service providers](providers.md) may add layers through `app.logging()` in `register`, so a package can bring its own integration. `app.config()` contains final configuration, so the package can decide whether to add its layer at all:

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
## Installing the Logger Yourself

Your application's binary installs the logger for every [console command](console.md), including `serve`. If you serve your application from code of your own, install it yourself, and hold on to the guard it returns: dropping it flushes the lines still waiting to be written.

```rust
let app = app::create();
let _logs = app.init_logging()?;
```

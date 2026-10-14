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

To help you learn more about what's happening within your application, Laravel Omega provides logging that can write to standard error, daily files, or both, as readable text or JSON.

Logging is built on [`tracing`](https://docs.rs/tracing), the widely used logging library for async Rust. If you've used it before, there's nothing new to learn, and every crate that logs with `tracing`, from your packages to your database driver, writes to the same place in the same format.

For opt-in HTTP request and console command traces, see [OpenTelemetry](telemetry.md). Trace export runs alongside your logging channels; it does not export log records.

<a name="configuration"></a>
## Configuration

Logging is configured by the `logging` section of your [configuration](configuration.md), which reads these environment variables:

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

The level decides which messages are written: `trace`, `debug`, `info`, `warn`, `error` or `off`. Messages at the given level and above are written, so `info` writes `info`, `warn` and `error` messages. PHP Laravel's levels work too, mapped to the closest one: `notice` is `info`, `warning` is `warn`, and `critical`, `alert` and `emergency` are `error`.

You may also give each module its own level with `tracing`'s filter syntax. This is handy for turning up the detail on your own code while keeping a chatty dependency quiet:

```ini
LOG_LEVEL=info,app=debug,sqlx=warn
```

`RUST_LOG` works too, and wins over `LOG_LEVEL` when both are set. An invalid level, such as `LOG_LEVEL=verbose`, stops your application from starting rather than quietly logging nothing.

<a name="formats"></a>
### Formats

The `text` format writes one readable line per message. In production, you'll likely want `json`, which writes one JSON object per line for your log aggregator to index:

```ini
LOG_FORMAT=json
```

<a name="channels"></a>
### Channels

Channels decide where your logs are written:

| Channel | Where |
| --- | --- |
| `stderr` | Standard error, where process managers and containers collect logs. The default. |
| `stdout` | Standard output. |
| `daily` | A file per day in `storage/logs`, such as `laravel.2026-10-04.log`, keeping the last `LOG_DAILY_DAYS` days, or every day with `LOG_DAILY_DAYS=0`. |

To write to more than one, list them, much like PHP Laravel's `stack` channel. A new application writes to both your terminal and a daily file:

```ini
LOG_CHANNEL=stderr,daily
```

Text logs on `stdout` and `stderr` are colored when written to a terminal. To keep colors when output is piped, such as through `concurrently`, set `FORCE_COLOR=1`. A nonempty `NO_COLOR` turns colors off, even when `FORCE_COLOR` is set. Daily files and JSON logs are never colored.

<a name="channel-levels-and-formats"></a>
### Channel Levels and Formats

The level and format apply to every channel unless a channel has its own. A new application keeps only warnings and errors in its files, while your terminal shows `info` and above:

```ini
LOG_LEVEL=info
LOG_DAILY_LEVEL=warn
```

A channel's level takes the same filters as `LOG_LEVEL`, such as `warn,app=info`.

To give a channel its own format, list your channels in a `src/config/logging.rs` [config file](configuration.md#config-files). Here, the daily files are written as JSON:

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
## Writing Log Messages

You may write log messages with `tracing`'s macros, one for each level:

```rust
tracing::trace!("Exploring the details");
tracing::debug!("Looking up the user");
tracing::info!("The order was placed");
tracing::warn!("The payment provider is slow");
tracing::error!("The payment failed");
```

<a name="structured-fields"></a>
### Structured Fields

Rather than formatting values into the message, pass them as fields. They're written alongside the message, and in the `json` format, your log aggregator can search them:

```rust
tracing::info!(order.id = order.id, total = order.total, "The order was placed");
```

Values that implement `Display` or `Debug` may be passed with `%` and `?`:

```rust
tracing::warn!(%user.email, ?retries, "The welcome email bounced");
```

<a name="request-context"></a>
## Request Context

Every request runs inside a `request` span with its ID, method, path and matched route. Every message written while handling the request carries them automatically, whether it comes from your code or a package:

```text
INFO request{id=4bf92f3577b34da6a3ce929d0e0e4736 method=GET path=/users/1 route=/users/{user}}: app::users: Looking up the user
```

In the `json` format, the request span is the first object in the line's `spans` list, and also the line's `span` object when the message isn't in a span of your own. Laravel Omega also writes a line for each request as it finishes, with its status and duration.

<a name="request-ids"></a>
### Request IDs

Each response includes its request's ID in the `X-Request-Id` header. When a user reports that something went wrong, the ID leads you straight to the request's log lines.

A request that arrives with an `X-Request-Id` header, such as from a load balancer, keeps that ID, so one ID can follow a request through all of your services. To use the ID yourself, take a `RequestId` argument in your handler, or call `request.id()`:

```rust
use laravel::http::RequestId;

pub async fn show(id: RequestId) -> String {
    format!("Your request was {id}")
}
```

<a name="adding-context"></a>
### Adding Context

Your application knows things about a request that Laravel Omega doesn't, such as which tenant the user belongs to. Like PHP Laravel's `Context` facade, `laravel::context::add` attaches a value to every message written afterwards while handling the request, including any reported failure. A middleware is a good place for it:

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

In the `text` format, the values follow the message's own fields. In `json`, they're the line's `context` object:

```text
INFO request{id=4bf92f… method=POST path=/orders route=/orders}: app::orders: Order placed order_id=1042 tenant="acme"
```

You may read the values back, too. Values added with `add_hidden` are kept out of the logs, for values only your own code needs:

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

Only your channels write these values automatically. A layer you [add yourself](#sending-logs-elsewhere), such as Sentry's, can read them with `context::all()`, but it also receives messages logged outside a request, such as at startup, so check for a context first:

```rust
let values = Context::current().map(|_| laravel::context::all()).unwrap_or_default();
```

[Reporters](errors.md#reporting-errors) always run in a context, so they can call `context::all()` directly.

The values belong to the request and are gone when it ends. Work in [`Application::scope`](context.md) has values of its own, and a task you spawn keeps the request's values when you run it with `Context::scope`.

<a name="errors-and-panics"></a>
## Errors and Panics

The [error handler](errors.md) logs failures with their type, where they were made, the errors that caused them, and the request's context. A handler that panics is logged with the file and line it panicked at:

```text
ERROR request{id=… method=GET path=/reports}: error reported error=No such file or directory (os error 2) type="core::io::error::Error" location=src/http/handlers/reports.rs:42:31 causes=[]
ERROR request{id=… method=GET path=/reports}: error reported error=Panic at src/http/handlers/reports.rs:42:9: the disk is full type="laravel::exceptions::panic::Panic" causes=[]
```

> [!NOTE]
> The `type` field is a diagnostic name from Rust's `std::any::type_name`, and may change between compiler versions. Match error types in code with `error.is::<E>()`, not these strings.

<a name="sending-logs-elsewhere"></a>
## Sending Logs Elsewhere

Since Laravel Omega logs with `tracing`, anything that receives `tracing` events can receive your logs, such as error trackers, OpenTelemetry exporters, or a layer of your own. Add these `tracing` *layers* alongside your channels with `with_logging`, in your application's `src/app.rs`:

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

That's all it takes. The [error handler](errors.md) logs every failure at the `error` level inside the request span, so failures arrive in Sentry along with errors you log yourself. Values added with `context::add` aren't attached automatically; see [Adding Context](#adding-context). To send failures somewhere a layer can't reach, register a [reporter](errors.md#reporting-errors).

<a name="from-packages"></a>
### From Packages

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
## Installing the Logger Yourself

Your application's binary installs the logger for every [console command](console.md), including `serve`. If a channel can't be written, such as a `daily` channel whose directory isn't writable, the command won't run. If you serve your application from your own code, install it yourself and hold on to the guard it returns. Dropping the guard flushes any lines still waiting to be written.

```rust
let app = app::create();
let _logs = app.init_logging()?;
```

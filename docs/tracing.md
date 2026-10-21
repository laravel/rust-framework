# Tracing

- [Introduction](#introduction)
- [Exporting traces](#exporting-traces)
    - [Sentry](#sentry)
    - [Sampling](#sampling)
- [What's traced](#whats-traced)
- [Traces across services](#traces-across-services)
- [Short commands and shutdown](#short-commands-and-shutdown)
- [Your own spans](#your-own-spans)
- [Spans and log lines](#spans-and-log-lines)
- [Exporting another way](#exporting-another-way)

<a name="introduction"></a>
## Introduction

A trace shows where a request spent its time. The queries it ran, the cache keys it read, and the services it called each appear as a timed span inside the request's span. When those services trace their requests too, one trace follows the work through all of them.

Laravel Omega exports traces with [OpenTelemetry](https://opentelemetry.io), so you can send them to any tracing tool that accepts OTLP, such as Sentry, Honeycomb, Grafana Tempo, or Jaeger. You don't need to instrument your application. Every request, console command, outgoing request, query, cache operation, and Redis command is already a span.

<a name="exporting-traces"></a>
## Exporting traces

To export traces, enable Laravel Omega's `opentelemetry` feature in your `Cargo.toml`:

```toml
laravel-omega = { version = "0.1", features = ["opentelemetry"] }
```

Then point the exporter at your tracing tool. Set OpenTelemetry's standard environment variables in your `.env` or your process's environment:

```ini
OTEL_SERVICE_NAME=storefront
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
```

Laravel Omega exports traces once an endpoint is set. It sends them in batches over OTLP, as HTTP with protobuf, from a background thread, so requests never wait for an export. If your tracing tool is unreachable, requests and commands still run, and the exporter logs a warning.

| Variable | What it does |
| --- | --- |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | The base URL to send traces to. The exporter adds `/v1/traces` |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | The full URL to send traces to, used instead of the base URL |
| `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | Headers to send, such as an API key: `x-api-key=secret,x-team=storefront` |
| `OTEL_SERVICE_NAME` | The name your tracing tool groups your traces under. Your `APP_NAME` by default |
| `OTEL_RESOURCE_ATTRIBUTES` | More attributes for your service, such as `deployment.environment.name=production` |
| `OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG` | Which traces to keep. See [sampling](#sampling) |
| `OTEL_SDK_DISABLED=true`, `OTEL_TRACES_EXPORTER=none` | Stop exporting, and keep the endpoint set |

The endpoint, the service name, and the variables that stop exporting are read like the rest of your configuration, so they may also come from the application builder's `with_env`. The exporter reads the headers, the sampler, and OpenTelemetry's other standard variables, such as `OTEL_EXPORTER_OTLP_TIMEOUT` and `OTEL_BSP_SCHEDULE_DELAY`, from the process's environment. `Application::run` loads your `.env` into the process's environment before it starts, so the exporter sees the variables in your `.env`.

<a name="sentry"></a>
### Sentry

[Sentry](https://sentry.io) accepts traces over OTLP. To find your Sentry project's OTLP traces endpoint and public key, open the project's settings and go to **Client Keys (DSN)**. Then set them in your `.env`:

```ini
OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=https://o123456.ingest.us.sentry.io/api/7891011/integration/otlp/v1/traces
OTEL_EXPORTER_OTLP_TRACES_HEADERS="x-sentry-auth=sentry sentry_key=your-public-key"
```

Each request's span arrives in Sentry named by its route, such as `GET /users/{user}`, with its queries, cache operations, and outgoing requests as child spans. Sentry's [OTLP traces documentation](https://docs.sentry.io/concepts/otlp/direct/traces/) lists what Sentry supports.

To send errors to Sentry too, add Sentry's `tracing` layer, as [Logging](logging.md#sentry) shows.

<a name="sampling"></a>
### Sampling

By default, Laravel Omega exports every trace, except a trace that the calling service chose not to keep. To keep only some of your traces, set a sampler:

```ini
OTEL_TRACES_SAMPLER=parentbased_traceidratio
OTEL_TRACES_SAMPLER_ARG=0.1
```

With these settings, Laravel Omega keeps one in ten of the traces that start in your service. For a request that continues a caller's trace, it follows the caller's decision. Spans in traces that aren't kept cost little, because the exporter never sends them.

<a name="whats-traced"></a>
## What's traced

Each span follows OpenTelemetry's semantic conventions, so your tracing tool can group, chart, and alert on it.

| Span | Name | Attributes |
| --- | --- | --- |
| Each request | The method and route, such as `GET /users/{user}`. The method alone when no route matches | `http.request.method`, `http.route`, `url.path`, `url.scheme`, and `http.response.status_code`. A `5xx` response marks the span as failed |
| Each [outgoing request](http-client.md), including its retries | The method | `http.request.method`, `url.full` without its query or credentials, `server.address`, `server.port`, and `http.response.status_code`. A `4xx` or `5xx` response, or no response, marks the span as failed |
| Each [console command](console.md), except `serve` and `schedule:work` | The command's name, such as `reports:generate` | `process.exit.code`. A nonzero exit code marks the span as failed |
| Each [scheduled task](scheduling.md) | The task's description | |
| Each [database](database.md) query | The statement, such as `SELECT` | `db.system.name`, `db.operation.name`, and `db.query.text`. The query text has its placeholders, not the bound values |
| Each [cache](cache.md) operation | `cache.get`, `cache.put`, `cache.remove`, `cache.increment`, or `cache.flush` | `cache.store`, `cache.key`, and `cache.hit` for a read |
| Each [Redis](redis.md) command or pipeline | The command, such as `GET`, or `PIPELINE` | `db.system.name` and `db.operation.name`. The exporter doesn't send the arguments |

Spans also keep the fields your log lines show, such as the request's `id` and `route`. A request's span ends when the server has sent the whole response, including a streamed body.

Messages you log inside a span become that span's events, filtered by your [log level](logging.md#log-levels). A warning you log while handling a request appears in the request's trace.

<a name="traces-across-services"></a>
## Traces across services

A request can arrive with the W3C Trace Context headers, `traceparent` and `tracestate`. That request continues the trace the headers name, so its span appears inside the calling service's trace. A request without the headers, or with headers that aren't valid, starts a new trace.

Each [outgoing request](http-client.md) sends the same headers, naming its own span. The services you call can then continue your trace.

Any client can send these headers, so a request to a public endpoint can join a trace that someone else started. The headers change only how your tracing tool groups the request's spans.

<a name="short-commands-and-shutdown"></a>
## Short commands and shutdown

The exporter sends spans in batches, every five seconds by default. A short console command can finish sooner. So when `Application::run` returns, it exports the spans that are still waiting, after the command and its [background work](tasks.md) finish. The server does the same when it stops. This final export waits at most five seconds, so an unreachable tracing tool can't keep the process from exiting.

If you [install the logger yourself](logging.md#installing-the-logger-yourself), keep its guard until your application stops. Dropping the guard exports the waiting spans. Without `Application::run`, nothing loads your `.env` into the process's environment, so set the exporter's headers and sampler variables there yourself.

<a name="your-own-spans"></a>
## Your own spans

To time your own work, run it in a `tracing` span. Your span becomes a child of the current request's or command's span. The queries and outgoing requests inside your span become its children:

```rust
use tracing::Instrument;

let invoice = generate_invoice(&order)
    .instrument(tracing::info_span!("generate_invoice", order.id = order.id))
    .await?;
```

Laravel Omega exports spans at the `debug` level and above. Work you start with [`task::spawn`](tasks.md) stays in the span that started it.

<a name="spans-and-log-lines"></a>
## Spans and log lines

Your log lines show the request's fields under short names:

```text
INFO request{id=4bf92f3577b34da6a3ce929d0e0e4736 method=GET path=/users/1 route=/users/{user}}: app::users: Looking up the user
```

The OpenTelemetry attributes, such as `http.request.method`, repeat these fields under their standard names. Your [channels](logging.md#channels) leave the attributes out of text and JSON lines. Your channels also leave out the query, cache, and Redis spans. Those spans are timings for your tracing tool, and each operation already writes its own `debug` [log line](logging.md#framework-log-lines). A layer you [add yourself](logging.md#sending-logs-elsewhere) receives every field.

<a name="exporting-another-way"></a>
## Exporting another way

To export spans another way, such as over gRPC or to standard output, build an OpenTelemetry tracer provider. Pass it to `tracer_provider` in `with_logging`, in your application's `src/app.rs`:

```rust
use opentelemetry_sdk::trace::SdkTracerProvider;

let provider = SdkTracerProvider::builder()
    .with_batch_exporter(my_exporter)
    .build();

Application::configure()
    .with_logging(move |logging, _| {
        logging.tracer_provider(provider);
    })
```

Laravel Omega then uses your provider instead of the exporter that the `OTEL_*` variables configure. It shuts your provider down when your application exits, which exports the waiting spans. Use the same version of the `opentelemetry_sdk` crate as Laravel Omega.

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

A trace shows where a request spent its time: its route, the queries it ran, the cache keys it read, and the other services it called, each as a timed span inside the request's span. When those services trace their requests too, one trace follows the work through all of them.

Laravel Omega exports traces with [OpenTelemetry](https://opentelemetry.io), so you can send them to any tracing tool that accepts OTLP, such as Sentry, Honeycomb, Grafana Tempo, or Jaeger. Your application needs no instrumentation of its own. Every request, console command, outgoing request, query, cache operation, and Redis command is already a span.

<a name="exporting-traces"></a>
## Exporting traces

Exporting traces needs the `opentelemetry` feature, which you enable on Laravel Omega in your `Cargo.toml`:

```toml
laravel-omega = { version = "0.1", features = ["opentelemetry"] }
```

Then point the exporter at your tracing tool with OpenTelemetry's standard environment variables, in your `.env` or your process's environment:

```ini
OTEL_SERVICE_NAME=storefront
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
```

Traces are exported once an endpoint is set. Laravel Omega sends them over OTLP as HTTP with protobuf, in batches, from a thread of their own, so exporting never slows a request. If your tracing tool is unreachable, requests and commands carry on, and a warning is logged.

| Variable | What it does |
| --- | --- |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Where to send traces. Laravel Omega adds `/v1/traces` |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Where to send traces, as the full URL, instead |
| `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | Headers to send, such as an API key: `x-api-key=secret,x-team=storefront` |
| `OTEL_SERVICE_NAME` | The name your traces are grouped under. Your `APP_NAME` by default |
| `OTEL_RESOURCE_ATTRIBUTES` | More about your service, such as `deployment.environment.name=production` |
| `OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG` | Which traces to keep. See [sampling](#sampling) |
| `OTEL_SDK_DISABLED=true`, `OTEL_TRACES_EXPORTER=none` | Stop exporting, without removing the endpoint |

The exporter reads OpenTelemetry's other standard variables too, such as `OTEL_EXPORTER_OTLP_TIMEOUT` and `OTEL_BSP_SCHEDULE_DELAY`. Your application's binary loads `.env` into its environment before it starts, so the exporter sees the variables in your `.env`.

<a name="sentry"></a>
### Sentry

[Sentry](https://sentry.io) receives traces over OTLP. In your project's settings, open **Client Keys (DSN)** to find its OTLP traces endpoint and your public key. Then set them in your `.env`:

```ini
OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=https://o123456.ingest.us.sentry.io/api/7891011/integration/otlp/v1/traces
OTEL_EXPORTER_OTLP_TRACES_HEADERS="x-sentry-auth=sentry sentry_key=your-public-key"
```

Sentry shows each request as a transaction named by its route, such as `GET /users/{user}`, with its queries, cache operations, and outgoing requests inside. Sentry's [OTLP traces documentation](https://docs.sentry.io/concepts/otlp/direct/traces/) describes what it supports.

To send errors to Sentry as well, add its `tracing` layer, as [Logging](logging.md#sentry) shows.

<a name="sampling"></a>
### Sampling

By default, every trace is exported, unless the service that called yours decided not to keep its trace. To keep a share of your traces, sample them:

```ini
OTEL_TRACES_SAMPLER=parentbased_traceidratio
OTEL_TRACES_SAMPLER_ARG=0.1
```

This keeps one trace in ten, and the traces your callers keep. Spans in traces that aren't kept cost little, since they're never exported.

<a name="whats-traced"></a>
## What's traced

Each span follows OpenTelemetry's semantic conventions, so your tracing tool can group, chart, and alert on it:

| Span | Named | Attributes |
| --- | --- | --- |
| Each request | By its method and route, such as `GET /users/{user}`, or its method alone when no route matches | `http.request.method`, `http.route`, `url.path`, `url.scheme`, and `http.response.status_code`. A `5xx` response marks the span as failed |
| Each [outgoing request](http-client.md), retries included | By its method | `http.request.method`, `url.full` without its query or credentials, `server.address`, `server.port`, and `http.response.status_code`. A `4xx` or `5xx` response, or none, marks the span as failed |
| Each [console command](console.md), except `serve` and `schedule:work` | By the command's name, such as `reports:generate` | `process.exit.code`. A command that doesn't succeed is marked as failed |
| Each [scheduled task](scheduling.md) | By the task's description | |
| Each [database](database.md) query | By its statement, such as `SELECT` | `db.system.name`, `db.operation.name`, and `db.query.text`, the SQL with its placeholders but not the bound values |
| Each [cache](cache.md) operation | `cache.get`, `cache.put`, `cache.remove`, `cache.increment`, or `cache.flush` | `cache.store`, `cache.key`, and, for a read, `cache.hit` |
| Each [Redis](redis.md) command or pipeline | By the command, such as `GET`, or `PIPELINE` | `db.system.name` and `db.operation.name`. Arguments aren't exported |

Spans keep the fields your log lines show too, such as the request's `id` and `route`. A request's span lasts until its response is sent, including a streamed body.

Messages you log inside a span are exported as the span's events, at the [log level](logging.md#log-levels) you've configured. So the warning you logged while handling a request appears in its trace.

<a name="traces-across-services"></a>
## Traces across services

A request that arrives with W3C Trace Context headers, `traceparent` and `tracestate`, continues the trace they name, so it appears inside the trace of the service that called yours. Each [outgoing request](http-client.md) sends these headers in turn, naming its own span, so the services you call can continue your trace. A request without the headers, or with headers that aren't valid, starts a trace of its own.

Since any client can send these headers, a public endpoint's request may join a trace someone else started. That only changes how its spans are grouped.

<a name="short-commands-and-shutdown"></a>
## Short commands and shutdown

Spans are exported in batches, every few seconds. So that a short console command doesn't exit before its spans are sent, your application's binary exports the spans it still holds as it exits, after the command and its [background work](tasks.md) finish. The server does the same as it stops. Exporting waits up to five seconds, so an unreachable tracing tool can't keep the process from exiting.

<a name="your-own-spans"></a>
## Your own spans

To time work of your own, put it in a `tracing` span. Your span becomes a child of the current request's or command's span, and the queries and outgoing requests inside it become its children:

```rust
use tracing::Instrument;

let invoice = generate_invoice(&order)
    .instrument(tracing::info_span!("generate_invoice", order.id = order.id))
    .await?;
```

Spans at `debug` and above are exported. Work you spawn with [`task::spawn`](tasks.md) stays in the span it was spawned in.

<a name="spans-and-log-lines"></a>
## Spans and log lines

Your log lines show the request's fields with short names, as before:

```text
INFO request{id=4bf92f3577b34da6a3ce929d0e0e4736 method=GET path=/users/1 route=/users/{user}}: app::users: Looking up the user
```

The OpenTelemetry attributes, such as `http.request.method`, repeat these fields under their standard names, so your [channels](logging.md#channels) leave them out of text and JSON lines alike. They leave out the query, cache, and Redis spans too. Those spans are timings for your tracing tool, and each already has its own `debug` [log line](logging.md#framework-log-lines). A layer you [add yourself](logging.md#sending-logs-elsewhere) receives every field.

<a name="exporting-another-way"></a>
## Exporting another way

To export spans another way, such as over gRPC or to standard output, build an OpenTelemetry tracer provider and give it to `with_logging` in your application's `src/app.rs`. Laravel Omega uses it instead of the exporter the `OTEL_*` variables configure, and shuts it down as your application exits, so its spans are exported:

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

Use the same version of the `opentelemetry_sdk` crate as Laravel Omega. If you [install the logger yourself](logging.md#installing-the-logger-yourself), the guard it returns exports the remaining spans when it's dropped. Set the `OTEL_*` variables in your process's environment then, since only your application's binary loads `.env` into it.

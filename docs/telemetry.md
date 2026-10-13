# OpenTelemetry

Laravel Omega can export HTTP request and console command traces to an OpenTelemetry-compatible service, with child spans for managed database queries. A trace follows one operation; nested spans show where its time went. This integration exports traces only, not metrics or log records, and does not yet add outbound HTTP instrumentation.

## Enabling Tracing

Enable the optional Cargo feature on your existing framework dependency:

```toml
laravel-omega = { path = "../omega-framework", features = ["otel"] }
```

Then configure your application:

```ini
OTEL_ENABLED=true
OTEL_SERVICE_NAME=storefront
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
```

`Application::run` initializes the exporter alongside normal logging and shuts it down after the command or server finishes. No changes to your routes or command handlers are required. Compiling with the feature does not enable export by itself. Invalid exporter configuration or initialization fails startup; an unavailable backend after initialization does not stop the application.

You need a compatible collector or hosted backend to receive the data. OpenTelemetry is a protocol and instrumentation ecosystem, not a storage service or dashboard.

## Configuration

The feature adds `config.telemetry`, a `laravel::config::telemetry::Telemetry` section. Like other configuration sections, `Default` does not read the environment, and `from_env(&Env)` overlays its defaults.

| Field | Variable | Default |
| --- | --- | --- |
| `enabled` | `OTEL_ENABLED` | `false` |
| `service_name` | `OTEL_SERVICE_NAME` | `config.app.name` |
| `endpoint` | `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, else `OTEL_EXPORTER_OTLP_ENDPOINT` | `http://localhost:4318/v1/traces` |
| `headers` | `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, else `OTEL_EXPORTER_OTLP_HEADERS` | none |
| `sample_ratio` | `OTEL_TRACES_SAMPLER_ARG` | `1.0` |
| `known_methods` | `OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS` | `GET,HEAD,POST,PUT,DELETE,CONNECT,OPTIONS,TRACE,PATCH,QUERY` |

The generic endpoint is a base URL: Omega appends `/v1/traces`, preserving any base path. The traces-specific endpoint is a complete URL and is used unchanged. HTTP and HTTPS are supported. This integration supports only OTLP HTTP/protobuf, not gRPC or JSON. If set, `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` (or the generic `OTEL_EXPORTER_OTLP_PROTOCOL`) must be `http/protobuf`.

Exporter authentication uses comma-separated `key=value` headers. Percent-encode values containing delimiters or whitespace:

```ini
OTEL_EXPORTER_OTLP_HEADERS=authorization=Bearer%20your-token
```

Do not commit these credentials. Exporter headers and the endpoint are omitted from the section's debug output. Final typed header configuration wins over process environment settings, so application overrides can also remove credentials.

Sampling is parent-based: Omega honors a caller's sampled or unsampled trace, and uses `sample_ratio` for traces it starts. Use `0.1` to sample approximately 10% of new traces. If set, `OTEL_TRACES_SAMPLER` must be `parentbased_traceidratio`. Trace collection is independent of `LOG_LEVEL` and `RUST_LOG`; turning normal logs off does not turn traces off.

Completed spans enter a bounded 2,048-span queue. Export runs on a background thread, in batches of up to 512, normally every five seconds. Each export HTTP request has a two-second timeout. A full queue or unavailable backend may lose telemetry, but does not fail application requests. Shutdown waits up to three seconds for queued spans; it does not wait indefinitely for a backend. Ordinary logging keeps its own filters and destinations.

## HTTP Requests

Each non-health request creates a server span. A valid W3C `traceparent` header supplies its remote parent; `tracestate` is preserved. Missing or malformed context starts a new trace, independent of ambient work. Baggage is not extracted.

Matched requests use names such as `GET /users/{user}`, with `http.request.method`, `http.route`, and `http.response.status_code` attributes. The concrete request path is exported separately as `url.path`, such as `/users/123`, without its query string. Unmatched requests use the method alone as their span name but retain `url.path` for diagnosis. Server failures mark the span as an error; ordinary `4xx` responses do not. Request IDs stay in ordinary logging context, not exported spans.

`url.scheme` uses the same scheme as application URLs: a valid `X-Forwarded-Proto` from a [trusted proxy](middleware.md#trusting-proxies), otherwise the request URI's scheme or `http`. Untrusted forwarding headers cannot change it. `network.protocol.version` describes the incoming connection's HTTP version (`0.9`, `1.0`, `1.1`, `2` or `3`), not a proxy's connection to the original client.

Unknown methods become `http.request.method=_OTHER`, with their original value in `http.request.method_original` and `HTTP` in the span name (for example, `HTTP /users/{user}`). Methods are case-sensitive. Set `config.telemetry.known_methods` or the comma-separated `OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS` to replace the known-method list completely, not extend it. This affects telemetry only; it does not add methods to the router.

Applications can redact sensitive paths before export using `config.telemetry.path_filter`. It receives only the path, not the query string, and does not change routing, span names or ordinary logs:

```rust
app.with_config(|config, _| {
    config.telemetry.path_filter = |path| {
        if path.starts_with("/reset-password/") {
            Some("/reset-password/REDACTED".into())
        } else {
            Some(path.to_owned())
        }
    };
});
```

Return `None` to omit `url.path` for a request. To disable path capture entirely, set `config.telemetry.path_filter = |_| None`. This is an explicit privacy opt-out from the conventional HTTP path attribute; do not substitute the route template into `url.path`, since it already belongs in `http.route`.

The span remains active while the response body is polled, and ends at body completion, failure, or drop after disconnect. Streaming failures mark the span as an error without exporting their messages. Shutdown cutoff marks an error without changing the status code already sent. Work retaining a request span cannot keep its exported server span open indefinitely. Configured health probes are excluded.

> [!WARNING]
> Concrete request paths are exported by default and can contain sensitive identifiers or tokens. Configure `path_filter` where needed. Query strings, headers, cookies, request or response bodies, and exception messages are not exported through this integration. Ordinary request logs retain the original path even when telemetry redacts it. Attributes you put on your own spans are exported: do not put passwords, tokens or other secrets on them.

## Console Commands

Each dispatched command creates a root span named `command: <name>`, with `command.name` and `command.exit_code` attributes. Aliases use the canonical registered name. Nonzero exits, returned errors and unwind panics mark the span as an error. Raw command arguments and error messages are not exported.

`serve` and `schedule:work` are long-running hosts, not single traced operations, so they do not create command spans. HTTP requests within `serve` still create their own traces. Command spans begin after argument parsing and application boot; startup and parse failures are not command executions. Automatic spans for individual scheduled tasks and future queue jobs are outside this initial slice.

## Database Queries

With a database driver feature enabled, managed queries automatically create client spans within the active request, command or custom span. PostgreSQL, MySQL and SQLite share the same instrumentation; no query listeners or application changes are required.

Spans include `db.system.name` and `db.connection.name` (the logical connection name, not a database URL or filename). Recognized leading SQL verbs such as `SELECT`, `INSERT` and `UPDATE` supply the span name and `db.operation.name`. Queries beginning with comments, CTEs or an unrecognized token use `database.query` without guessing an operation or exposing that token.

SQL text, table names, bindings (even `bind_visible` values), connection credentials and error messages are never attached by the framework. Failed acquisition, binding or execution marks the query span as an error with `error.type=database_error`. Queries within transactions are traced normally; transaction-control operations and native SQLx access are not instrumented.

Non-streaming spans cover acquisition and execution, including any managed lost-connection replay. Cursor spans begin on first poll and cover consumption until exhaustion, error or drop, retaining the creating span as their parent. An unpolled cursor exports nothing. Consumer delays count toward cursor span duration, unlike query-listener timings, which stop at the first row. `each` uses the same cursor boundary.

## Custom Spans

Use ordinary `tracing` spans to describe business work:

```rust
use tracing::Instrument;

pub async fn place_order() -> laravel::Result<()> {
    async {
        // Perform application work here.
        Ok(())
    }
    .instrument(tracing::info_span!("orders.place"))
    .await
}
```

A span created inside a request or command automatically inherits that operation's trace. Omega's [task helpers](tasks.md) carry the current span into spawned work. Raw `tokio::spawn` does not; use `.in_current_span()` explicitly when appropriate. Do not hold a `span.enter()` guard across `.await`.

This integration exports spans, not `tracing` log events. Existing log messages continue through ordinary logging channels. Exporter-internal spans and spans with `opentelemetry`, `reqwest`, or `hyper` targets are excluded to avoid tracing export traffic itself.

## Local Trace Viewer

For a disposable local backend, run [Jaeger](https://www.jaegertracing.io/docs/getting-started/) on your development machine:

```bash
docker run --rm --name omega-jaeger \
  -p 127.0.0.1:16686:16686 \
  -p 127.0.0.1:4318:4318 \
  cr.jaegertracing.io/jaegertracing/jaeger:2.19.0
```

Use the configuration above and make an application request, or run `cargo run -- route:list`. Open Jaeger's local UI on port 16686 and select your `OTEL_SERVICE_NAME`. Requests normally appear after the batch interval; short commands flush before exiting. This Jaeger setup uses transient in-memory storage, not production storage. If your application also runs in a container, use a reachable collector hostname rather than that container's localhost.

For a hosted backend, use its OTLP HTTP endpoint and authentication headers. Use HTTPS outside a trusted local network. Provider-specific exporters are not necessary when the provider accepts OTLP.

## Owning the Runtime Yourself

If you do not use `Application::run`, install logging once and retain its guard. Finish requests and other work, then call `shutdown()` before dropping your runtime:

```rust
let app = app::create();
let mut logs = app.init_logging()?;
let runtime = tokio::runtime::Runtime::new()?;

runtime.block_on(app.serve(("127.0.0.1", 8000)))?;
logs.shutdown()?;
```

Dropping the guard also performs bounded shutdown, but explicit shutdown lets you observe a timeout. The exporter uses its own blocking HTTP client and does not require an application runtime to flush. The tracing subscriber is process-global: only one installation is supported, and an existing subscriber must be configured by its owner instead.

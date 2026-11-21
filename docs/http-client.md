# HTTP Client

- [Introduction](#introduction)
- [Making requests](#making-requests)
    - [Responses](#responses)
    - [Request data](#request-data)
    - [Attaching files](#attaching-files)
    - [Headers](#headers)
    - [Authentication](#authentication)
    - [Base URLs and reusable requests](#base-urls-and-reusable-requests)
    - [URL parameters](#url-parameters)
    - [Timeouts](#timeouts)
    - [Retries](#retries)
    - [Error handling](#error-handling)
- [Concurrent requests](#concurrent-requests)
- [Streaming responses](#streaming-responses)
    - [Server-sent events](#server-sent-events)
- [Configuring the client](#configuring-the-client)
    - [Transport options](#transport-options)
    - [Dedicated clients](#dedicated-clients)
- [Logging](#logging)
- [Testing](#testing)
    - [Faking responses](#faking-responses)
    - [Response sequences](#response-sequences)
    - [Fake callbacks](#fake-callbacks)
    - [Faking streamed responses](#faking-streamed-responses)
    - [Inspecting requests](#inspecting-requests)
    - [Stray requests](#stray-requests)

<a name="introduction"></a>
## Introduction

Most applications communicate with external APIs to fetch GitHub profiles, charge cards through a payment provider, or deliver webhooks. Laravel's HTTP client provides a clean, expressive API built on [reqwest](https://docs.rs/reqwest) with sensible timeouts, configurable retries, and first-class error handling. In tests, you can fake outgoing responses so your suite never touches the network.

All client functions and types live in the `laravel::http::client` module.

<a name="making-requests"></a>
## Making requests

Start a request with `get`, `post`, `put`, `patch`, `delete`, or `head`, chain any options, and await it:

```rust
use laravel::http::client;

let response = client::get("https://example.com/users").await?;
```

Awaiting sends the request and reads the entire response body. HTTP error statuses such as `404` or `500` still return `Ok(response)`; `?` fails only when the request could not be sent or timed out. To turn non-2xx statuses into errors automatically, see [error handling](#error-handling).

You may send requests from handlers, console commands, queued jobs, and listeners. Inside tasks you spawn yourself, use [`laravel::task::spawn`](tasks.md#spawned-tasks) rather than `tokio::spawn` so the task inherits your application's HTTP client context.

<a name="responses"></a>
### Responses

`Response` provides the following methods for inspecting the server's reply:

| Method | Returns |
| --- | --- |
| `status()` | The `StatusCode`, which compares directly with integers (`response.status() == 404`). |
| `successful()` | `true` for 2xx status codes. |
| `redirect()` | `true` for 3xx status codes. |
| `failed()` | `true` for 4xx or 5xx status codes. |
| `client_error()`, `server_error()` | `true` for 4xx or 5xx status codes respectively. |
| `header("x-name")` | The header value as `Option<&str>`. |
| `headers()` | All response headers as `&HeaderMap`. |
| `url()` | The final URL after following redirects. |
| `bytes()`, `text()` | The response body as `&Bytes` or `&str`. |
| `json::<T>()` | The body deserialized from JSON as `Result<T, Error>`. |

Because the body is already buffered when the request resolves, `json()` and `text()` are synchronous. Decode JSON into your own struct or into `serde_json::Value` when you only need a few fields:

```rust
use laravel::http::client;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct GitHubUser {
    pub login: String,
    pub name: String,
}

let user: GitHubUser = client::get("https://api.github.com/users/taylorotwell")
    .await?
    .json()?;

let raw: serde_json::Value = client::get("https://api.github.com/users/taylorotwell")
    .await?
    .json()?;

let name = &raw["name"];
```

<a name="request-data"></a>
### Request data

Use `json` to send any `Serialize` value as a JSON request body:

```rust
use laravel::http::client;
use serde_json::json;

client::post("https://example.com/users")
    .json(json!({ "name": "Steve", "role": "Network Administrator" }))
    .await?;
```

Use `query` to append query string parameters from either key-value pairs or a `Serialize` struct (omitting `None` fields automatically):

```rust
use serde::Serialize;

client::get("https://example.com/users")
    .query([("name", "Taylor"), ("role", "admin")])
    .await?;

#[derive(Serialize)]
struct Search {
    q: String,
    page: u32,
    sort: Option<String>,
}

client::get("https://example.com/search")
    .query(Search {
        q: "laravel".into(),
        page: 2,
        sort: None,
    })
    .await?;
```

Because Rust arrays require uniform element types, chain multiple `.query(..)` calls when mixing value types: `.query([("name", "Taylor")]).query([("page", 2)])`.

Use `form` to send URL-encoded form bodies, `body` to send a raw body with an explicit content type, or `body_file` to stream a file directly from disk without buffering it in memory:

```rust
client::post("https://example.com/users")
    .form([("name", "Sara"), ("role", "Privacy Consultant")])
    .await?;

client::put("https://example.com/notes/1")
    .body("Remember the milk.", "text/plain")
    .await?;

client::put("https://example.com/backups/latest")
    .body_file("storage/app/backup.zip", "application/zip")
    .await?;
```

<a name="attaching-files"></a>
### Attaching files

Send multipart file uploads with `attach`, passing the form field name and an `Attachment`. Any `form` fields are included alongside the attached files:

```rust
use laravel::http::client::{self, Attachment};

client::post("https://example.com/reports")
    .attach("report", Attachment::from_path("storage/app/reports/q3.pdf"))
    .form([("quarter", "Q3")])
    .await?;
```

`Attachment::from_path` streams a file from disk, resolving relative paths against your application's base path. `Attachment::from_data(bytes, "avatar.png")` sends in-memory bytes under the given filename. Content types are inferred from the filename unless you override the filename or MIME type using `named` and `mime`:

```rust
Attachment::from_path("storage/app/exports/1234.tmp")
    .named("export.csv")
    .mime("text/csv")
```

You can also forward an incoming `UploadedFile` directly from a handler:

```rust
use laravel::http::client;
use laravel::prelude::*;

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let photo = request.file("photo").or_abort(422)?;

    client::post("https://storage.example.com/photos")
        .attach("photo", photo)
        .await?;

    Ok(Redirect::back())
}
```

Forward uploaded files inside the request handler itself rather than in a queued job or background task, because Laravel [cleans up temporary uploads](requests.md#keeping-uploaded-files) once the request completes.

<a name="headers"></a>
### Headers

Add individual headers with `header` or multiple headers at once with `headers`. Setting a header replaces any earlier header of the same name:

```rust
use laravel::http::client;
use serde_json::json;

client::post("https://example.com/users")
    .headers([("x-tenant", "acme"), ("x-locale", "en")])
    .header("idempotency-key", "user-1234")
    .json(json!({ "name": "Taylor" }))
    .await?;
```

Set the `Accept` header using `accept` or the `accept_json` shorthand:

```rust
client::get("https://example.com/users").accept_json().await?;
```

<a name="authentication"></a>
### Authentication

Keep API keys and tokens out of your source code by storing them in a [custom config section](configuration.md#your-own-config-sections):

```rust
// src/config/services.rs
use laravel::config::Section;

#[derive(Clone, Section)]
pub struct GitHub {
    #[env("GITHUB_TOKEN", required)]
    pub token: String,
}
```

Attach a bearer token with `token`:

```rust
use laravel::config::Section;
use laravel::http::client;

use crate::config::services::GitHub;

pub async fn show(github: Section<GitHub>) -> laravel::Result<String> {
    let response = client::get("https://api.github.com/user")
        .token(&github.token)
        .await?;

    Ok(response.text().into_owned())
}
```

For HTTP basic authentication, use `basic_auth`:

```rust
client::get("https://example.com/user")
    .basic_auth("taylor@laravel.com", "secret")
    .await?;
```

<a name="base-urls-and-reusable-requests"></a>
### Base URLs and reusable requests

When calling the same API from multiple places, build a reusable `PendingRequest` template with `client::base_url`. Configure shared headers, tokens, and error handling once, then call `get`, `post`, and other verb methods with relative paths:

```rust
use laravel::config::Section;
use laravel::http::client::{self, PendingRequest};
use laravel::prelude::*;
use serde_json::json;

use crate::config::services::GitHub;

fn github(config: &GitHub) -> PendingRequest {
    client::base_url("https://api.github.com")
        .token(&config.token)
        .accept_json()
        .ensure_successful()
}

pub async fn show(config: Section<GitHub>) -> laravel::Result<Json<serde_json::Value>> {
    let github = github(&config);

    let user: serde_json::Value = github.get("/user").await?.json()?;

    let repositories: serde_json::Value = github
        .get("/user/repos")
        .query([("per_page", 100)])
        .await?
        .json()?;

    Ok(Json(json!({ "user": user, "repositories": repositories })))
}
```

You can also store a reusable template inside a [service](container.md) to expose domain-specific methods. `client::fake()` intercepts requests made through templates automatically in your [tests](#testing).

<a name="url-parameters"></a>
### URL parameters

Avoid interpolating user input into URLs with `format!`, since values like `../admin` can alter the target path. Instead, use `{name}` placeholders and pass values via `url_parameters`, which percent-encodes each parameter as a single path segment:

```rust
use laravel::http::client;

client::get("https://api.github.com/repos/{owner}/{repo}")
    .url_parameters([("owner", "laravel"), ("repo", "framework")])
    .await?;
```

`url_parameters` accepts pairs or a `Serialize` struct like `query`. Use `{+name}` to expand a parameter without path-segment encoding, such as a full base URL.

<a name="timeouts"></a>
### Timeouts

By default, requests wait up to 30 seconds for the full response and 10 seconds to establish a connection. Override the limit on a single request with `timeout`:

```rust
use laravel::http::client;
use laravel::prelude::*;

client::get("https://example.com").timeout(3.seconds()).await?;
```

A timed-out request returns `Error::Connection` where `error.is_timeout()` is `true`. To change defaults application-wide, [configure the client](#configuring-the-client).

<a name="retries"></a>
### Retries

Transient failures happen during deployments or traffic spikes. Use `retry` to retry failed connections and non-2xx responses, passing the total number of attempts and a fixed or exponential backoff:

```rust
use laravel::http::client::{self, Backoff};
use laravel::prelude::*;
use serde_json::json;

client::post("https://example.com/webhooks")
    .json(json!({ "event": "order.shipped" }))
    .retry(3, 100.milliseconds())
    .await?;

client::get("https://example.com")
    .retry(5, Backoff::exponential(100.milliseconds())) // 100ms, 200ms, 400ms, 800ms
    .await?;
```

If every attempt fails, the client returns the final attempt's error.

When a `429` or `503` response includes a `Retry-After` header (either seconds or an HTTP date), Laravel waits at least that long before retrying, provided the wait fits within the request's [timeout](#timeouts) or `total_timeout`. If the requested delay exceeds the remaining budget, the client stops retrying immediately and returns the error so you can handle it or re-queue the work.

Because each attempt uses its own [timeout](#timeouts), multiple retries can exceed your handler's latency budget. Use `total_timeout` to cap the combined duration of all attempts and backoff delays:

```rust
use laravel::http::client::{self, Backoff};
use laravel::prelude::*;

client::get("https://api.github.com/users/taylorotwell")
    .timeout(2.seconds())
    .retry(5, Backoff::exponential(200.milliseconds()))
    .total_timeout(5.seconds())
    .await?;
```

With `total_timeout(5.seconds())`, a 3-second `Retry-After` is honored when 3 seconds remain even though each individual attempt is capped at 2 seconds, while a 24-hour `Retry-After` fails immediately.

To retry only specific errors, pass a predicate to `retry_when` (attempts are 1-indexed):

```rust
use laravel::http::client::{self, Error};
use laravel::prelude::*;

client::get("https://example.com")
    .retry(3, 100.milliseconds())
    .retry_when(|error, _attempt| matches!(error, Error::Connection(_)))
    .await?;
```

> [!WARNING]
> Retrying resends the same HTTP request. Only retry idempotent operations or requests protected by an idempotency key.

<a name="error-handling"></a>
### Error handling

By default, 4xx and 5xx responses return `Ok(response)`. Call `ensure_successful` to convert any non-2xx status into `Error::Status`:

```rust
use laravel::http::client;

let user: serde_json::Value = client::get("https://api.github.com/users/taylorotwell")
    .ensure_successful()
    .await?
    .json()?;
```

You may also call `response.ensure_successful()?` after inspecting a response.

`client::Error` classifies failures into four variants:

| Variant | Cause |
| --- | --- |
| `Error::Connection` | No response arrived (unreachable host, TLS failure, or timeout). |
| `Error::Status` | Non-2xx status returned with `ensure_successful` or `retry`. Call `error.response()` to inspect it. |
| `Error::Decode` | `json()` could not deserialize the body into the target type. |
| `Error::Invalid` | Request could not be constructed (invalid URL or header). |

Match on `client::Error` to handle specific failure cases:

```rust
use laravel::http::client::{self, Error};

let request = client::get("https://api.github.com/users/taylorotwell")
    .ensure_successful();

match request.await {
    Ok(response) => {
        // ...
    }
    Err(Error::Connection(error)) if error.is_timeout() => {
        // ...
    }
    Err(Error::Status(response)) if response.status() == 404 => {
        // ...
    }
    Err(error) => return Err(error.into()),
}
```

When converted via `?` into `laravel::Error` and returned from a handler, Laravel [reports](errors.md) the failure and responds with `500`, logging the URL and beginning of the response body:

```text
the HTTP request to https://api.example.com/users returned 404 Not Found: {"message":"Not found"}
```

<a name="concurrent-requests"></a>
## Concurrent requests

When you need responses from multiple independent endpoints, send them concurrently with [`task::try_join!`](tasks.md#concurrent-operations) by calling `.send()` to obtain each request's future:

```rust
use laravel::http::client;
use laravel::task;

let (repository, release) = task::try_join!(
    client::get("https://api.github.com/repos/laravel/framework").send(),
    client::get("https://api.github.com/repos/laravel/framework/releases/latest").send(),
)?;
```

To bound concurrency across many requests, wrap them in a stream with `.buffered(limit)`, which preserves input order:

```rust
use laravel::http::client;
use laravel::stream::{self, StreamExt};

let responses: Vec<_> = stream::iter(["laravel", "symfony", "rust-lang"])
    .map(|org| {
        client::get("https://api.github.com/orgs/{org}")
            .url_parameters([("org", org)])
            .send()
    })
    .buffered(5)
    .collect()
    .await;
```

<a name="streaming-responses"></a>
## Streaming responses

For large downloads or streaming APIs (such as AI chat completions), call `stream()` instead of awaiting the full body into memory. `stream()` resolves to a `StreamedResponse` as soon as response headers arrive:

```rust
use laravel::http::client;
use laravel::storage;
use laravel::stream::TryStreamExt;

let response = client::get("https://example.com/exports/orders.csv")
    .ensure_successful()
    .stream()
    .await?;

let chunks = response.chunks().map_err(laravel::Error::from);

storage::disk("local")?
    .write_stream("exports/orders.csv", Box::pin(chunks))
    .await?;
```

`StreamedResponse` exposes the same `status()`, `header()`, and status helpers as `Response`. Consume its body once using `chunks()` for raw bytes, `events()` for [server-sent events](#server-sent-events), or `into_response()` to buffer the remainder into a regular `Response`.

While streaming, the request [timeout](#timeouts) applies per chunk read rather than to the entire stream, so active long-lived streams do not time out.

<a name="server-sent-events"></a>
### Server-sent events

Many AI and realtime APIs stream responses as [server-sent events](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events/Using_server-sent_events). Calling `events()` yields each completed event, exposing `data()` and `json()`.

For example, this handler proxies a streaming OpenAI completion to the browser as an [`EventStream`](responses.md#event-streams) response:

```rust
use laravel::config::Section;
use laravel::http::client;
use laravel::http::sse::EventStream;
use laravel::stream::StreamExt;
use serde_json::json;

use crate::config::services::OpenAi;

pub async fn chat(openai: Section<OpenAi>) -> laravel::Result<EventStream> {
    let events = client::post("https://api.openai.com/v1/chat/completions")
        .token(&openai.key)
        .json(json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "messages": [{ "role": "user", "content": "Write a haiku about Rust." }],
        }))
        .ensure_successful()
        .stream()
        .await?
        .events();

    let pieces = events
        .take_while(|event| {
            std::future::ready(!matches!(event, Ok(event) if event.data() == "[DONE]"))
        })
        .filter_map(async |event| {
            let delta: serde_json::Value = event.ok()?.json().ok()?;

            delta["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        });

    Ok(EventStream::new(pieces))
}
```

<a name="configuring-the-client"></a>
## Configuring the client

Top-level functions in `laravel::http::client` use your application's shared `Client`, which holds default timeouts, request hooks, and pooled connections:

| Setting | Default |
| --- | --- |
| `timeout` | 30 seconds |
| `connect_timeout` | 10 seconds |
| `user_agent` | `Laravel-Rust/<version>` |

To customize these defaults, register your own `Client` with `app.instance` in `src/app.rs`:

```rust
use laravel::http::client::Client;
use laravel::prelude::*;

Application::configure()
    .with_services(|app| {
        app.instance(
            Client::new()
                .timeout(10.seconds())
                .user_agent("Acme/1.0")
                .before_sending(|request| request.header("x-tenant", "acme"))
                .after_response(|response| {
                    tracing::debug!(status = %response.status(), "API response");
                }),
        );
    })
```

Register the client with `instance` rather than `singleton` so other service factories can send requests during boot.

`before_sending` hooks can modify outgoing requests before dispatch, and `after_response` hooks observe every response including retries. Inspect `request.url()` to scope a hook to a specific host:

```rust
Client::new().before_sending(|request| {
    if request
        .url()
        .is_ok_and(|url| url.host_str() == Some("api.example.com"))
    {
        request.token("secret")
    } else {
        request
    }
})
```

<a name="transport-options"></a>
### Transport options

For low-level transport configuration such as custom CA certificates, mutual TLS, proxies, or redirect policies, call `configure_transport`. The closure receives reqwest's `ClientBuilder`; import reqwest types from `laravel::http::client::reqwest` so versions always match:

```rust
use laravel::http::client::{Client, reqwest};

Client::new().configure_transport(|transport| {
    transport.redirect(reqwest::redirect::Policy::none())
})
```

You may also call `configure_transport` on an individual request, which creates an isolated connection pool for that request without affecting the shared client.

<a name="dedicated-clients"></a>
### Dedicated clients

To give one integration isolated settings and connection pooling without modifying the default client, construct a dedicated `Client`:

```rust
use laravel::http::client::Client;

let reports = Client::new().user_agent("Acme Reports/1.0");

let response = reports.get("https://reports.example.com/monthly").await?;
```

Register dedicated clients as [services](container.md) so requests reuse pooled connections. `client::fake()` still intercepts requests sent through dedicated clients in tests.

<a name="logging"></a>
## Logging

The HTTP client emits a `debug` log entry on the `laravel::http::client` target for every outgoing request, recording the method, URL, status, and `duration_ms` (or failure reason). Enable it with `LOG_LEVEL=info,laravel::http::client=debug`. Credentials and query strings are automatically stripped from logged URLs and error messages so API keys are never leaked.

When [distributed tracing](tracing.md#traces-across-services) is enabled, every request creates an `http_client` span and propagates the W3C `traceparent` header automatically.

<a name="testing"></a>
## Testing

<a name="faking-responses"></a>
### Faking responses

Call `client::fake()` in your tests to intercept outgoing requests and return fake responses without touching the network. By default, every request receives an empty `200` response:

```rust
use laravel::http::client;
use laravel::testing::prelude::*;

#[laravel::test]
async fn shows_a_github_profile(app: Application) {
    let http = client::fake();

    app.get("/profile").await.assert_ok();

    http.assert_sent_count(1);
}
```

Keep the returned fake handle alive while exercising your application; dropping it restores live network requests. Each test's fake is isolated to its application, so concurrent tests never interfere.

Pass URL patterns to `.with(..)` to return custom responses. Patterns match anywhere in the URL and support `*` wildcards, matching in registration order. Responses can be status codes, strings, JSON values, or `client::response()` builders:

```rust
use serde_json::json;

let http = client::fake()
    .with(
        "api.github.com/users/*",
        json!({ "login": "taylorotwell", "name": "Taylor Otwell" }),
    )
    .with(
        "api.stripe.com/*",
        client::response()
            .status(402)
            .json(json!({ "error": "card_declined" })),
    )
    .with("example.com/health", 503)
    .with("*", "Hello World");
```

Simulate network failures with `client::failed_connection()`, which returns `Error::Connection`:

```rust
let http = client::fake().with("api.github.com/*", client::failed_connection());
```

Faked requests still execute client hooks and retry logic, without sleeping between retries.

> [!NOTE]
> `client::fake()` intercepts requests sent through `laravel::http::client`. Third-party SDKs that create their own internal HTTP client bypass this fake.

<a name="response-sequences"></a>
### Response sequences

Return a sequence of different responses for the same URL pattern using `client::sequence()`, which is useful for testing retries:

```rust
use laravel::http::client;
use serde_json::json;

let http = client::fake().with(
    "api.github.com/*",
    client::sequence()
        .push(client::failed_connection())
        .push(503)
        .push(json!({ "login": "taylorotwell" })),
);
```

Once a sequence is exhausted, further requests fail with `Error::Invalid` unless you provide a fallback using `when_empty`, such as `client::sequence().push("Hello World").when_empty(404)`.

<a name="fake-callbacks"></a>
### Fake callbacks

When the fake response depends on the incoming request, pass a closure to `with`:

```rust
use laravel::http::client::{self, Request};

let http = client::fake().with("api.example.com/*", |request: &Request| {
    if request.has_header("authorization", "Bearer secret") {
        200
    } else {
        401
    }
});
```

<a name="faking-streamed-responses"></a>
### Faking streamed responses

When code calls `stream()`, fake response bodies arrive line by line. For example, this test fakes an OpenAI server-sent events stream for the [chat handler](#server-sent-events):

```rust
use laravel::http::client;
use laravel::testing::prelude::*;

#[laravel::test]
async fn chat_replies_stream(app: Application) {
    let http = client::fake().with(
        "api.openai.com/*",
        client::response()
            .header("content-type", "text/event-stream")
            .body(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"lo!\"}}]}\n\n",
                "data: [DONE]\n\n",
            )),
    );

    app.get("/chat")
        .await
        .assert_ok()
        .assert_see("data: Hel")
        .assert_see("data: lo!");
}
```

<a name="inspecting-requests"></a>
### Inspecting requests

The fake records every outgoing request while active, including retries. Use `assert_sent` to verify that at least one recorded request matches a predicate:

```rust
use laravel::http::Method;

http.assert_sent(|request| {
    request.method() == Method::POST
        && request.url() == "https://example.com/users"
        && request.has_header("x-tenant", "acme")
        && request.data()["name"] == "Taylor"
});

http.assert_not_sent(|request| request.url().contains("/posts"));
http.assert_sent_count(5);
http.assert_nothing_sent();
```

`request.url()` returns the full resolved URL including its base URL and query string. `request.data()` parses JSON or form bodies into `serde_json::Value`, while `request.json::<T>()` decodes into a typed struct. Check multipart uploads with `has_file`:

```rust
http.assert_sent(|request| request.has_file("report", "q3.pdf"));
```

For custom assertions, `sent()` returns all recorded requests and `recorded()` returns `(Request, Response)` pairs:

```rust
let [(request, response)] = http.recorded().try_into().unwrap();

assert_eq!(response.status(), 500);
```

<a name="stray-requests"></a>
### Stray requests

Unmatched requests receive an empty `200` by default. Call `prevent_stray_requests` to fail any unexpected request with `Error::Invalid`:

```rust
use serde_json::json;

let http = client::fake()
    .with("api.github.com/*", json!({ "login": "taylorotwell" }))
    .prevent_stray_requests();
```

To allow specific live hosts (such as a local test server) while still blocking all other stray requests, use `allow_stray_requests`:

```rust
use serde_json::json;

let http = client::fake()
    .with("api.github.com/*", json!({ "login": "taylorotwell" }))
    .allow_stray_requests(["http://127.0.0.1:5000/*"]);
```

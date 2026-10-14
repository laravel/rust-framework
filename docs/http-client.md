# HTTP Client

- [Introduction](#introduction)
- [Making Requests](#making-requests)
    - [Responses](#responses)
    - [Request Data](#request-data)
    - [Attaching Files](#attaching-files)
    - [Headers](#headers)
    - [Authentication](#authentication)
    - [Base URLs and Reusable Requests](#base-urls-and-reusable-requests)
    - [URL Parameters](#url-parameters)
    - [Timeouts](#timeouts)
    - [Retries](#retries)
    - [Error Handling](#error-handling)
- [Streaming Responses](#streaming-responses)
    - [Server-Sent Events](#server-sent-events)
- [Configuring the Client](#configuring-the-client)
    - [Transport Options](#transport-options)
    - [Dedicated Clients](#dedicated-clients)
- [Concurrent Requests](#concurrent-requests)
- [Logging](#logging)
- [Testing](#testing)
    - [Faking Responses](#faking-responses)
    - [Response Sequences](#response-sequences)
    - [Fake Callbacks](#fake-callbacks)
    - [Faking Streamed Responses](#faking-streamed-responses)
    - [Inspecting Requests](#inspecting-requests)
    - [Stray Requests](#stray-requests)
    - [Fake Lifetime and Isolation](#fake-lifetime-and-isolation)

<a name="introduction"></a>
## Introduction

Sooner or later, most applications need to talk to another service: fetching a GitHub profile, charging a card, or posting to a webhook. Laravel Omega's HTTP client gives you a small, expressive API for these outgoing requests, with sensible timeouts, retries and error handling built in.

It also makes these requests easy to test. You can fake the responses, so your tests never touch the network.

The client lives in `laravel::http::client` and is built on [reqwest](https://docs.rs/reqwest).

<a name="making-requests"></a>
## Making Requests

To make a request, start it with `get`, `post`, `put`, `patch`, `delete` or `head`, chain any options, and await it:

```rust
use laravel::http::client;

let response = client::get("https://example.com/users").await?;
```

Awaiting sends the request and reads the whole response. You get the response back whatever its status, so a `404` isn't an error. The `?` only fails when the request couldn't be sent or never got a response. See [Error Handling](#error-handling) for more.

For other methods, use `request` with any `Method`. When you need the future itself, such as to run several requests at once, call `send()` instead of awaiting.

You can send requests anywhere your application's other helpers work: in handlers, middleware, commands, listeners, service factories, boot hooks and `Application::scope`. Work started with [`laravel::task::spawn`](tasks.md) takes the application along. A raw `tokio::spawn` doesn't, so a request sent there panics with a message naming the helper.

<a name="responses"></a>
### Responses

A `Response` has a variety of methods for inspecting it:

```rust
response.status() : StatusCode;     // compares with numbers: response.status() == 404
response.successful() : bool;       // 2xx
response.redirect() : bool;         // 3xx
response.failed() : bool;           // 4xx or 5xx
response.client_error() : bool;     // 4xx
response.server_error() : bool;     // 5xx
response.header("x-name") : Option<&str>;
response.headers() : &HeaderMap;
response.url() : &str;              // after any redirects
response.bytes() : &Bytes;
response.text() : Cow<str>;
response.json::<T>() : Result<T, Error>;
```

The body has already been read, so `json` and `text` don't need awaiting. Decode JSON into your own types, or into a `serde_json::Value` when you only need a field or two:

```rust
let user: User = client::get("https://example.com/users/1").await?.json()?;

let user: serde_json::Value = client::get("https://example.com/users/1").await?.json()?;
let name = &user["name"];
```

The client follows up to ten redirects.

<a name="request-data"></a>
### Request Data

Of course, many requests send data along. To send a JSON body, use `json`, which takes anything Serde can serialize:

```rust
client::post("https://example.com/users")
    .json(json!({ "name": "Steve", "role": "Network Administrator" }))
    .await?;
```

To add query parameters, pass `query` a list of pairs. They're appended to any query string already in the URL:

```rust
client::get("https://example.com/users")
    .query([("name", "Taylor"), ("role", "admin")])
    .await?;
```

Values may be text, numbers or booleans, but a Rust list's items all share one type, so `("page", 2)` can't sit next to `("name", "Taylor")`. Since each call adds to the parameters, the quickest fix is to call `query` again:

```rust
client::get("https://example.com/users")
    .query([("name", "Taylor"), ("role", "admin")])
    .query([("page", 2)])
    .await?;
```

For parameters you build in several places, or ones that are sometimes left out, derive `Serialize` on a struct. Its fields become the parameters, and `None` fields are skipped:

```rust
#[derive(Serialize)]
struct Search {
    q: String,
    page: u32,
    sort: Option<String>,
}

client::get("https://example.com/search")
    .query(Search { q: "laravel".into(), page: 2, sort: None })
    .await?;
```

A map works too, for parameters only known at runtime. A list or object nested inside a value can't be encoded, so the request returns an `Error::Invalid` naming the key.

To send a form instead, use `form`, which takes the same pairs, structs and maps. For a raw body of any content type, use `body`:

```rust
client::post("https://example.com/users")
    .form([("name", "Sara"), ("role", "Privacy Consultant")])
    .await?;

client::put("https://example.com/photo").body(photo, "image/jpeg").await?;
```

A large file doesn't need to fit in memory. `body_file` streams it from disk as the request is sent, with its length, as storage services such as S3 expect. A relative path is in your application's base path:

```rust
client::put(upload_url).body_file("storage/app/backup.zip", "application/zip").await?;
```

<a name="attaching-files"></a>
### Attaching Files

To upload files as a multipart form, give `attach` the form field's name and an `Attachment`. Any `form` fields are sent alongside the files:

```rust
use laravel::http::client::{self, Attachment};

client::post("https://example.com/photos")
    .attach("photo", Attachment::from_data(png, "taylor.png"))
    .form([("caption", "At Laracon")])
    .await?;
```

An attachment is made from contents you have in memory, or from a file on disk:

```rust
// Contents you have in memory, with the file name to send...
Attachment::from_data(png, "taylor.png")

// A file on disk, streamed as the request is sent, rather than read into memory first...
Attachment::from_path("storage/app/reports/q3.pdf")
```

To forward a file your application just received, attach it as it is. It's streamed from where it was uploaded to, with its original name. Send it while handling the request it came with, rather than in background work, since uploads are [deleted](requests.md#keeping-uploaded-files) once that request is done:

```rust
let photo = request.file("photo").or_abort(422)?;

client::post(storage_url).attach("photo", photo).await?;
```

A file on disk is sent with its own name, and a relative path is in your application's base path. Each file's content type is guessed from its name, such as `image/png` for `taylor.png`. A received file's content type comes from its bytes, when they're a format that's recognized. To send something else, use `named` and `with_mime`, converting a received file with `Attachment::from(photo)` first:

```rust
Attachment::from_path("storage/app/exports/1234.tmp").named("export.csv")

Attachment::from_data(bytes, "blob").with_mime("image/webp")
```

Call `attach` again for more files, using the same field name to send several under it. Files are read again for each [retry](#retries), and a file that can't be read fails the request with an `Error::Invalid` naming it. Files can't be attached alongside a `json` or raw `body`, so give other fields to `form`.

<a name="headers"></a>
### Headers

Add a header with `header`, or several at once with `headers`. Each one replaces any header with the same name:

```rust
client::post("https://example.com/users")
    .headers([("x-first", "foo"), ("x-second", "bar")])
    .header("x-third", "baz")
    .json(&user)
    .await?;
```

To say what content type you expect back, use `accept`, or `accept_json` for JSON:

```rust
client::get("https://example.com/users").accept_json().await?;
```

Every request sends a `User-Agent` of `Laravel-Omega/` followed by the framework's version, since some APIs, such as GitHub's, reject requests without one. To send your own, use `with_user_agent`, or change the default on the [client](#configuring-the-client).

If a header is invalid, the request doesn't panic. Instead, sending it returns an `Error::Invalid` naming the header.

<a name="authentication"></a>
### Authentication

To send a bearer token, use `with_token`. For HTTP basic authentication, use `with_basic_auth`:

```rust
client::get("https://example.com/user").with_token(&token).await?;

client::get("https://example.com/user")
    .with_basic_auth("taylor@laravel.com", "secret")
    .await?;
```

Credentials are marked as sensitive, so they never show up in a request's debug output.

<a name="base-urls-and-reusable-requests"></a>
### Base URLs and Reusable Requests

When you call the same API from several places, you'll want to configure it once. A request without a URL works as a template: set its base URL, token and other options, then start each request from it with a verb. Relative URLs are resolved against the base URL, while absolute ones are used as they are:

```rust
use laravel::http::client::{self, PendingRequest};

fn github(token: &str) -> PendingRequest {
    client::base_url("https://api.github.com")
        .with_token(token)
        .accept_json()
        .ensure_successful()
}

let github = github(&token);
let user: User = github.get("/user").await?.json()?;
let repos: Vec<Repo> = github.get("/user/repos").query([("per_page", 100)]).await?.json()?;
```

To give an API its own methods, store a template in one of your [services](container.md). `client::fake()` still catches its requests, so your [tests](#testing) don't need to change it.

<a name="url-parameters"></a>
### URL Parameters

It's tempting to build a URL with `format!("/users/{login}")`, but if `login` comes from a user, a value such as `../admin` changes which path you request. Instead, write `{name}` placeholders in the URL and give their values to `url_parameters`. Each value is encoded as a single path segment:

```rust
client::get("https://api.github.com/repos/{owner}/{repo}")
    .url_parameters([("owner", owner), ("repo", repo)])
    .await?;
```

`url_parameters` takes pairs, a struct or a map, just like [`query`](#request-data), so numbers work too. Values given to a template apply to every request started from it. To insert a value without encoding it, such as a whole base URL, write `{+name}`:

```rust
client::get("{+endpoint}/docs/{version}")
    .url_parameters([("endpoint", "https://laravel.com"), ("version", "13.x")])
    .await?;
```

A placeholder with no value, or a segment value that's empty, `.` or `..`, fails the request with an `Error::Invalid` naming it.

<a name="timeouts"></a>
### Timeouts

By default, a request waits up to 30 seconds for its whole response, body included, and up to 10 seconds to connect. To change a request's limit, give `timeout` a span such as `3.seconds()`, or a `std::time::Duration`. A zero timeout means no limit:

```rust
use laravel::time::ToSpan;

client::get("https://example.com").timeout(3.seconds()).await?;
```

A request that times out returns an `Error::Connection`, and its `is_timeout()` method returns `true`. You may change the defaults on the [client](#configuring-the-client).

<a name="retries"></a>
### Retries

Sometimes a service fails for a moment and works again a second later. To try a request again when it can't connect, or when it gets a status outside `2xx`, use `retry`. Give it the number of attempts to make and how long to wait between them:

```rust
use laravel::http::client::{self, Backoff};
use laravel::time::ToSpan;

client::post("https://example.com/webhooks")
    .json(&payload)
    .retry(3, 100.milliseconds())
    .await?;

client::get("https://example.com")
    .retry(5, Backoff::exponential(100.milliseconds())) // 100ms, 200ms, 400ms, 800ms
    .await?;
```

If every attempt fails, the request returns the last attempt's error. That's a status error holding the last response, or the connection error. This also applies with one attempt; zero is treated as one attempt.

> [!WARNING]
> Retries resend the same request, so only retry requests that are safe to repeat, such as a payment with an idempotency key.

To choose which failures are retried, use `retry_when`. It receives the failed attempt's error and its number, counting from 1:

```rust
use laravel::http::client::{self, Error};

client::get("https://example.com")
    .retry(3, 100.milliseconds())
    .retry_when(|error, _attempt| matches!(error, Error::Connection(_)))
    .await?;
```

An invalid request is never retried, and neither is a [prevented stray request](#stray-requests) in a test.

<a name="error-handling"></a>
### Error Handling

A `4xx` or `5xx` response isn't an error by itself. You can check for one with `successful`, `failed`, `client_error` or `server_error`.

When you'd rather treat it as an error, call `ensure_successful`. On a response, it returns the response when its status is `2xx`, and an `Error::Status` holding it otherwise. On a request, it makes awaiting the request return that error:

```rust
let user: User = client::get(url).await?.ensure_successful()?.json()?;

let user: User = client::get(url).ensure_successful().await?.json()?;
```

The client's `Error` tells you why a request failed:

| Variant | When |
| --- | --- |
| `Error::Connection` | No response arrived. The host couldn't be found or reached, TLS failed, the request timed out, or a fake failed the connection |
| `Error::Status` | The response's status was outside `2xx`, with `ensure_successful` or after `retry`. `error.response()` returns it |
| `Error::Decode` | `json` couldn't decode the body as the type you asked for |
| `Error::Invalid` | The request couldn't be sent. Its URL, a header or its body is invalid, or no fake in a test answers it |

To handle particular failures, match on it:

```rust
use laravel::http::client::{self, Error};

match client::get(url).ensure_successful().await {
    Ok(response) => { /* ... */ }
    Err(Error::Connection(error)) if error.is_timeout() => { /* ... */ }
    Err(Error::Status(response)) if response.status() == 404 => { /* ... */ }
    Err(error) => return Err(error.into()),
}
```

With `?`, the error converts into a `laravel::Error`. A failure that reaches a handler is [reported](errors.md) and rendered as a `500`, with a message naming the URL and the start of the body:

```
The HTTP request to https://api.example.com/users returned 404 Not Found: {"message":"Not found"}
```

> [!NOTE]
> URLs in error messages and logs leave out credentials and the query string, since API keys often travel there.

<a name="streaming-responses"></a>
## Streaming Responses

Awaiting a request reads its whole body before handing you the response. That's what you want most of the time, but not for a large download, or for an API that answers bit by bit, such as an AI model streaming its reply. For these, end the request with `stream()` instead. You get a `StreamedResponse` as soon as the headers arrive, and read its body as it comes in:

```rust
use laravel::stream::StreamExt;
use tokio::io::AsyncWriteExt;

let response = client::get(export_url).ensure_successful().stream().await?;

let mut file = tokio::fs::File::create("storage/app/export.csv").await?;
let mut chunks = response.chunks();
while let Some(chunk) = chunks.next().await {
    file.write_all(&chunk?).await?;
}
```

`StreamedResponse` has the same `status`, `header` and status checks as `Response`. Read its body once, with `chunks()` for raw bytes, `events()` for [server-sent events](#server-sent-events), or `into_response()` to read the rest into an ordinary `Response`.

Without `ensure_successful` or `retry`, every status returns as soon as the headers arrive, including `4xx` and `5xx`. This lets you inspect a status or `Retry-After` header without waiting for the body. When streaming, the [timeout](#timeouts) limits each wait for more of the body, not the whole body, so a long stream that keeps sending is never cut off. If nothing arrives in time, the stream ends with an `Error::Connection` whose `is_timeout()` is `true`.

With `ensure_successful` or `retry`, a status outside `2xx` collects up to 8 KiB of its body for diagnostics, waiting at most the request's timeout for this read. If the body breaks or times out, `Error::Status` still holds the known status, headers and bytes read so far, rather than becoming a connection error. The body may therefore be incomplete. Faked status errors have the same size limit; ordinary buffered responses aren't truncated.

<a name="server-sent-events"></a>
### Server-Sent Events

Many streaming APIs, including OpenAI's, send [server-sent events](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events/Using_server-sent_events). `events()` parses them for you, giving you each event once it's complete, with its `data()`, and its `name()` and `id()` when the server sent them. `json()` decodes an event's data:

```rust
use laravel::stream::StreamExt;
use serde_json::{Value, json};

let mut events = client::post("https://api.openai.com/v1/chat/completions")
    .with_token(&api_key)
    .json(json!({ "model": model, "stream": true, "messages": messages }))
    .ensure_successful()
    .stream()
    .await?
    .events();

let mut reply = String::new();
while let Some(event) = events.next().await {
    let event = event?;
    if event.data() == "[DONE]" {
        break;
    }
    let delta: Value = event.json()?;
    reply.push_str(delta["choices"][0]["delta"]["content"].as_str().unwrap_or_default());
}
```

To pass the reply on to the browser as it arrives, map the events into an [`EventStream`](responses.md) response:

```rust
use laravel::http::sse::EventStream;
use laravel::stream::StreamExt;

async fn chat() -> laravel::Result<EventStream> {
    let events = client::post("https://api.openai.com/v1/chat/completions")
        // ...
        .stream()
        .await?
        .events();

    let pieces = events
        .take_while(|event| std::future::ready(!matches!(event, Ok(event) if event.data() == "[DONE]")))
        .filter_map(|event| async move {
            let delta: Value = event.ok()?.json().ok()?;
            delta["choices"][0]["delta"]["content"].as_str().map(str::to_owned)
        });

    Ok(EventStream::new(pieces))
}
```

<a name="configuring-the-client"></a>
## Configuring the Client

Requests started with `client::get`, `client::post` and the other module helpers use your application's `Client` service. It holds the defaults requests start from, the hooks that see each one, and the connections they share. You can also construct a [dedicated client](#dedicated-clients) for an integration. The framework registers a client with these defaults:

| Setting | Default |
| --- | --- |
| `timeout` | 30 seconds |
| `connect_timeout` | 10 seconds |
| `user_agent` | `Laravel-Omega/` and the framework's version |

To change them, register your own client with `app.instance`, which replaces the framework's:

```rust
use laravel::http::client::Client;
use laravel::time::ToSpan;

Application::configure()
    .with_services(|app| {
        app.instance(
            Client::new()
                .timeout(10.seconds())
                .user_agent("Acme/1.0")
                .before_sending(|request| request.header("x-tenant", "acme"))
                .after_response(|response| tracing::debug!(status = %response.status(), "API response")),
        );
    })
```

`before_sending` hooks may change every request before it's sent, and run in the order you added them, once per request. To limit credentials or other headers to one API, inspect the resolved `url()`:

```rust
Client::new().before_sending(|request| {
    if request.url().is_ok_and(|url| url.host_str() == Some("api.example.com")) {
        request.with_token("secret")
    } else {
        request
    }
})
```

Hooks can also inspect `method()`, `header_value(name)`, `header_map()` and `body_bytes()`, such as to sign a request. The URL includes its base URL, expanded placeholders and query parameters, and `url()` returns an error if it can't resolve them. Header inspection shows the explicitly configured headers, before client defaults and generated body headers are applied. `body_bytes()` returns JSON, raw bytes or encoded form data; it returns `None` for file and multipart bodies so inspecting them never reads files into memory. Later hooks can still change the request, so put signing hooks last.

`after_response` hooks see every response, including each retried attempt's and faked ones. They see a streamed response from the network as it begins, without its body, unless its status fails the request, in which case they see the diagnostic body described in [Streaming Responses](#streaming-responses).

> [!NOTE]
> Register the client with `instance`, not `singleton`. Requests reach it right away, without waiting for a factory, so they work in other services' factories too.

In a test, you may [swap](testing.md#swapping-services) the client to change its settings, such as with `app.swap(Client::new().timeout(5.seconds()))`. Fakes belong to the application, not the client, so they keep working after a swap.

<a name="transport-options"></a>
### Transport Options

For options such as a private CA, mutual TLS, an explicit proxy or a redirect policy, use `configure_transport`. It receives reqwest's `ClientBuilder`, so you don't need to bypass Omega to configure the connection:

```rust
Client::new().configure_transport(|transport| {
    transport.redirect(reqwest::redirect::Policy::none())
})
```

Add `reqwest = { version = "0.13", default-features = false, features = ["rustls"] }` to your application's dependencies when naming reqwest types in your configuration. Enable any additional reqwest features your options need.

The transport is still built lazily on the first network request. Configuration callbacks run in order after Omega sets the connect timeout; concurrent first requests may run them concurrently, so keep them free of side effects. Hooks, fakes, retries and request timeouts still apply. Prefer Omega's `timeout` methods for response deadlines: a timeout set directly on the transport also limits streamed responses, even when Omega's timeout is zero.

To change transport options for just one outgoing request, call the same method on its request builder, including inside a handler:

```rust
let response = client::get("https://api.example.com/report")
    .with_token(&token)
    .configure_transport(|transport| {
        transport.redirect(reqwest::redirect::Policy::none())
    })
    .ensure_successful()
    .await?;
```

This keeps all the request's existing options and the selected client's hooks. The client's transport configuration runs first, then the request's configuration, in order. The override builds a separate transport only when the request reaches the network, reuses it for retries and leaves the client's shared transport unchanged. It works with `stream()` and reusable request templates too. Separate requests with overrides build separate transports; use a dedicated client when several calls should share customized connections.

<a name="dedicated-clients"></a>
### Dedicated Clients

To give an integration its own settings and connection pool without changing the application-wide client, construct a `Client` and start requests directly from it:

```rust
use laravel::http::client::Client;

let api = Client::new()
    .user_agent("Acme/1.0")
    .configure_transport(|transport| {
        transport.redirect(reqwest::redirect::Policy::none())
    });

let response = api.get("https://api.example.com/report").with_token(&token).await?;
```

The client has `get`, `head`, `post`, `put`, `patch`, `delete` and `request` methods, and `base_url` starts a reusable template:

```rust
let api = api.base_url("https://api.example.com").with_token(&token);
let user = api.get("/user").await?;
let repos = api.get("/user/repos").await?;
```

A dedicated client uses its own defaults and hooks, not those registered on the application-wide client. Both kinds of client still use the current application's fakes and base path for files, so sending a request requires an application context just as the module helpers do. Construct the client wherever it makes sense, and keep it in an integration service to reuse connections across handler invocations. Requests own their client handle, so `Client::new().get(url).await?` also works.

Cloning a client shares its connection pool, even before the first request. Changing a clone's `connect_timeout` or transport configuration gives it a separate pool without changing the original client or previously created requests. A request-level override works on dedicated clients too.

<a name="concurrent-requests"></a>
## Concurrent Requests

Requests are futures, so you can send several at once with [`task::try_join!`](tasks.md):

```rust
use laravel::task;

let (user, repos) = task::try_join!(github.get("/user").send(), github.get("/user/repos").send())?;
```

To limit how many run at the same time, use `buffered` from the [`futures`](https://docs.rs/futures) crate:

```rust
use futures::{StreamExt, stream};

let responses: Vec<_> = stream::iter(ids)
    .map(|id| client::get(format!("https://example.com/users/{id}")).send())
    .buffered(5)
    .collect()
    .await;
```

When the user doesn't need to wait for a request, such as a webhook notification, send it in [background work](tasks.md#managed-background-work) after responding:

```rust
laravel::task::background(async move {
    client::post(webhook).json(&event).ensure_successful().await?;
    Ok(())
})?;
```

<a name="logging"></a>
## Logging

Each request runs in an `http_client` tracing span with its method, URL and status. Every attempt also logs a `debug` line on the `laravel::http::client` target, with its status and `duration_ms`, or the reason it failed.

To see these lines, enable the target, such as with `RUST_LOG=laravel::http::client=debug`.

<a name="testing"></a>
## Testing

<a name="faking-responses"></a>
### Faking Responses

Your tests shouldn't depend on another service being up, or charge a real card. `client::fake()` answers your application's outgoing requests with fake responses instead of the network, and records each request for your assertions. Unless you say otherwise, every request gets an empty `200`:

```rust
use laravel::http::client;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn shows_a_github_profile(app: laravel::Application) {
    let http = client::fake();

    app.get("/profile").await.assert_ok();

    http.assert_sent_count(1);
}
```

To fake specific URLs, pass URL patterns to `with`. A pattern may match anywhere in the URL, and `*` matches anything. Each request gets the first pattern that matches it. A fake may be a status number, a string body, a JSON value, or a response built with `client::response()`:

```rust
use serde_json::json;

let http = client::fake()
    .with("api.github.com/users/*", json!({ "login": "taylor", "name": "Taylor Otwell" }))
    .with("api.stripe.com/*", client::response().status(402).json(json!({ "error": "card_declined" })))
    .with("example.com/health", 503)
    .with("*", "Hello World");
```

To test what happens when a host can't be reached, use `client::failed_connection()`. Requests to it return an `Error::Connection`:

```rust
let http = client::fake().with("api.github.com/*", client::failed_connection());
```

Faked requests run through the client's hooks and retries, just as real ones do. They don't wait between retries, though, so retries never slow your tests down. A [streamed](#streaming-responses) fake arrives one line at a time. See [Faking Streamed Responses](#faking-streamed-responses).

<a name="response-sequences"></a>
### Response Sequences

Sometimes a URL should give different responses in turn, such as failing twice and then succeeding. Give it a `client::sequence()`, and each request gets the next response:

```rust
let http = client::fake().with(
    "api.github.com/*",
    client::sequence()
        .push(client::failed_connection())
        .push(503)
        .push(json!({ "login": "taylor" })),
);
```

Once a sequence runs out, its requests fail with `Error::Invalid`. To keep giving a response instead, use `when_empty`:

```rust
client::sequence().push("Hello World").when_empty(404)
```

<a name="fake-callbacks"></a>
### Fake Callbacks

When the response depends on the request, pass a closure. It receives the request and returns any fake `with` accepts:

```rust
use laravel::http::client::Request;

let http = client::fake().with("api.example.com/*", |request: &Request| {
    if request.has_header("authorization", "Bearer secret") { 200 } else { 401 }
});
```

<a name="faking-streamed-responses"></a>
### Faking Streamed Responses

When your code calls `stream()`, a faked response's body arrives one line at a time, so code that reads chunks or events sees the same pieces on every run. To fake a stream of server-sent events, give the response a body in the event stream format:

```rust
let http = client::fake().with(
    "api.openai.com/*",
    client::response().header("content-type", "text/event-stream").body(concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo!\"}}]}\n\n",
        "data: [DONE]\n\n",
    )),
);

app.get("/chat").await.assert_ok().assert_see("data: Hel").assert_see("data: lo!");
```

When many tests fake the same API, a small helper keeps the events readable:

```rust
use serde_json::json;

fn openai_stream(pieces: &[&str]) -> client::FakeResponse {
    let mut body = String::new();
    for piece in pieces {
        body.push_str(&format!("data: {}\n\n", json!({ "choices": [{ "delta": { "content": piece } }] })));
    }
    body.push_str("data: [DONE]\n\n");

    client::response().header("content-type", "text/event-stream").body(body)
}

let http = client::fake().with("api.openai.com/*", openai_stream(&["The ", "answer ", "is 42."]));
```

A faked error status, sequence or failed connection works just as it does for other requests, before the stream begins. A faked body is always delivered whole, so to test a stream that stalls or breaks part way, point the request at a local server instead.

<a name="inspecting-requests"></a>
### Inspecting Requests

The fake records every request sent while it's active, including each retry, so you can check that your application sent what you expect:

```rust
http.assert_sent(|request| {
    request.method() == Method::POST
        && request.url() == "https://example.com/users"
        && request.has_header("x-first", "foo")
        && request.data()["name"] == "Taylor"
});

http.assert_not_sent(|request| request.url().contains("/posts"));
http.assert_sent_count(5);
http.assert_nothing_sent();
```

A request's `url` is the full URL, with its base URL and query string. `data` returns a JSON or form body, including a multipart form's text fields, as a `serde_json::Value`, or `Null` when there's no body. To decode the body as your own type, use `json::<T>()`, and for its raw bytes, use `body`.

To check attached files, use `has_file` with the field and file name, or `files()`, which gives each file's `name`, `file_name`, `content_type` and `contents`. Files attached from disk are read, so their contents are there too:

```rust
http.assert_sent(|request| {
    request.has_file("photo", "taylor.png") && request.files()[0].contents() == png.as_slice()
});
```

For anything else, `sent()` returns every request that was sent. `recorded()` returns the requests that got a response, paired with their responses:

```rust
let [(request, response)] = http.recorded().try_into().unwrap();
assert_eq!(response.status(), 500);
```

<a name="stray-requests"></a>
### Stray Requests

A faked request never reaches the network: one that no pattern matches gets an empty `200`. To make sure your test fakes every request it expects, call `prevent_stray_requests`. A request no pattern matches then fails with an `Error::Invalid` naming its method and URL. Since the request is never sent, it isn't recorded:

```rust
let http = client::fake()
    .with("api.github.com/*", json!({ "login": "taylor" }))
    .prevent_stray_requests();
```

To let some requests through to the network, such as to a service your test starts, allow their URL patterns. Allowed requests are recorded with their real responses:

```rust
let http = client::fake()
    .with("api.github.com/*", json!({ "login": "taylor" }))
    .allow_stray_requests(["http://127.0.0.1:5000/*"]);
```

<a name="fake-lifetime-and-isolation"></a>
### Fake Lifetime and Isolation

Keep the handle `client::fake()` returns alive while you exercise your application. When you drop it, the fake is removed and requests reach the network again. If you create a fake while another is active, the newer one takes over until it's dropped.

A fake belongs to one application. It covers that application's requests, commands and application scopes, so tests running at the same time with their own applications never share one.

> [!NOTE]
> The fake intercepts requests sent with `laravel::http::client`. Libraries that make their own requests, such as an SDK with its own HTTP client, aren't faked. Give them a fake of their own, or point them at a local server.

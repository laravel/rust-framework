# HTTP Client

- [Introduction](#introduction)
- [Making Requests](#making-requests)
    - [Responses](#responses)
    - [Request Data](#request-data)
    - [Headers](#headers)
    - [Authentication](#authentication)
    - [Base URLs and Reusable Requests](#base-urls-and-reusable-requests)
    - [Timeouts](#timeouts)
    - [Retries](#retries)
    - [Error Handling](#error-handling)
- [Configuring the Client](#configuring-the-client)
- [Concurrent Requests](#concurrent-requests)
- [Logging](#logging)
- [Testing](#testing)
    - [Faking Responses](#faking-responses)
    - [Response Sequences](#response-sequences)
    - [Fake Callbacks](#fake-callbacks)
    - [Inspecting Requests](#inspecting-requests)
    - [Stray Requests](#stray-requests)
    - [Fake Lifetime and Isolation](#fake-lifetime-and-isolation)

<a name="introduction"></a>
## Introduction

Laravel Omega's HTTP client makes outgoing HTTP requests to other applications' APIs, with sensible timeouts, retries and error handling, and fakes so your tests never touch the network. It's powered by [reqwest](https://docs.rs/reqwest), and lives in `laravel::http::client`. It needs the `http-client` feature, which is enabled by default.

<a name="making-requests"></a>
## Making Requests

Start a request with `get`, `post`, `put`, `patch`, `delete` or `head`, or `request` with any `Method`. Chain its options, then await it:

```rust
use laravel::http::client;

let response = client::get("https://example.com/users").await?;
```

Awaiting a request sends it and reads the whole response, which comes back whatever its status. The `?` returns an error only when the request couldn't be sent or got no response; see [Error Handling](#error-handling). Calling `send()` does the same as awaiting, for when you need the future itself.

Requests use the application's [client](#configuring-the-client), so send them where the application's other helpers work: in handlers, middleware, commands, listeners, service factories, boot hooks and `Application::scope`. Work started with [`laravel::task::spawn`](tasks.md) takes the application along; a raw `tokio::spawn` doesn't, so sending a request there panics, naming the helper.

<a name="responses"></a>
### Responses

A `Response` has these methods for inspecting it:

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

The body has already been read, so `json` and `text` don't need awaiting. Decode JSON into your own types, or into `serde_json::Value` for quick access:

```rust
let user: User = client::get("https://example.com/users/1").await?.json()?;

let user: serde_json::Value = client::get("https://example.com/users/1").await?.json()?;
let name = &user["name"];
```

Redirects are followed, up to ten of them.

<a name="request-data"></a>
### Request Data

Send a JSON body with `json`, which takes anything Serde can serialize:

```rust
client::post("https://example.com/users")
    .json(json!({ "name": "Steve", "role": "Network Administrator" }))
    .await?;
```

Add query parameters with `query`, from pairs, a map or a struct. They're appended to any already in the URL:

```rust
client::get("https://example.com/users")
    .query([("name", "Taylor"), ("page", "1")])
    .await?;
```

Send a form, `application/x-www-form-urlencoded`, with `form`, or a raw body of any content type with `body`:

```rust
client::post("https://example.com/users")
    .form([("name", "Sara"), ("role", "Privacy Consultant")])
    .await?;

client::put("https://example.com/photo").body(photo, "image/jpeg").await?;
```

<a name="headers"></a>
### Headers

Add a header with `header`, or several with `headers`. Each replaces any header with the same name:

```rust
client::post("https://example.com/users")
    .headers([("x-first", "foo"), ("x-second", "bar")])
    .header("x-third", "baz")
    .json(&user)
    .await?;
```

Ask for a content type with `accept`, or for JSON with `accept_json`:

```rust
client::get("https://example.com/users").accept_json().await?;
```

Every request sends a `User-Agent` of `Laravel-Omega/` and the framework's version, since some APIs, such as GitHub's, reject requests without one. Send your own with `with_user_agent`, or change the default on the [client](#configuring-the-client).

An invalid header doesn't panic: sending the request returns `Error::Invalid`, naming it.

<a name="authentication"></a>
### Authentication

Send a bearer token with `with_token`, or HTTP basic credentials with `with_basic_auth`:

```rust
client::get("https://example.com/user").with_token(&token).await?;

client::get("https://example.com/user")
    .with_basic_auth("taylor@laravel.com", "secret")
    .await?;
```

Credentials are marked sensitive, so a request's debug output never shows them.

<a name="base-urls-and-reusable-requests"></a>
### Base URLs and Reusable Requests

A request without a URL is a template. Configure it once, then start each request from it with a verb. With a base URL, relative URLs resolve against it, and absolute ones are used as they are:

```rust
use laravel::http::client::{self, PendingRequest};

fn github(token: &str) -> PendingRequest {
    client::base_url("https://api.github.com")
        .with_token(token)
        .accept_json()
        .throw()
}

let github = github(&token);
let user: User = github.get("/user").await?.json()?;
let repos: Vec<Repo> = github.get("/user/repos").query([("per_page", 100)]).await?.json()?;
```

For an API your application calls from many places, wrap it in a service with the methods your application needs, and [register](container.md) it:

```rust
use laravel::http::client::{self, PendingRequest};

pub struct GitHub {
    http: PendingRequest,
}

impl GitHub {
    pub fn new(token: &str) -> Self {
        Self {
            http: client::base_url("https://api.github.com").with_token(token).throw(),
        }
    }

    pub async fn user(&self, login: &str) -> laravel::Result<User> {
        Ok(self.http.get(format!("/users/{login}")).await?.json()?)
    }
}
```

Handlers then take `Inject<GitHub>`, and your tests can [fake](#testing) its requests without changing it.

<a name="timeouts"></a>
### Timeouts

A request waits up to 30 seconds for its whole response, body included, and up to 10 seconds to connect. Change a request's limit with `timeout`:

```rust
use std::time::Duration;

client::get("https://example.com").timeout(Duration::from_secs(3)).await?;
```

A request that times out returns `Error::Connection`, and `error.is_timeout()` is `true`. Change the defaults on the [client](#configuring-the-client).

<a name="retries"></a>
### Retries

To try a request again when it fails to connect or responds with a status outside `2xx`, give `retry` the number of attempts to make and the time to wait between them:

```rust
use std::time::Duration;

use laravel::http::client::{self, Backoff};

client::post("https://example.com/webhooks")
    .json(&payload)
    .retry(3, Duration::from_millis(100))
    .await?;

client::get("https://example.com")
    .retry(5, Backoff::exponential(Duration::from_millis(100))) // 100ms, 200ms, 400ms, 800ms
    .await?;
```

When every attempt fails, the request returns the last attempt's error: a status error for the last response, or the connection error.

> [!WARNING]
> Retries resend the same request, so only retry requests that are safe to repeat, such as a payment with an idempotency key.

To decide which failures to retry, use `retry_when`. It receives the failed attempt's error and its number, counting from 1:

```rust
use laravel::http::client::{self, Error};

client::get("https://example.com")
    .retry(3, Duration::from_millis(100))
    .retry_when(|error, _attempt| matches!(error, Error::Connection(_)))
    .await?;
```

An invalid request, or a [stray one in a test](#stray-requests), is never retried.

<a name="error-handling"></a>
### Error Handling

A `4xx` or `5xx` response isn't an error by itself: check it with `successful`, `failed`, `client_error` or `server_error`. To treat it as one, call `throw` on the response, which returns `Error::Status` holding it, or on the request, so awaiting it does:

```rust
let user: User = client::get(url).await?.throw()?.json()?;

let user: User = client::get(url).throw().await?.json()?;
```

The client's `Error` says why a request failed:

| Variant | When |
| --- | --- |
| `Error::Connection` | No response arrived: the host couldn't be found or reached, TLS failed, the request timed out, or a fake failed the connection |
| `Error::Status` | The response was `4xx` or `5xx`, with `throw` or after `retry`; `error.response()` returns it |
| `Error::Decode` | `json` couldn't decode the body as the type you asked for |
| `Error::Invalid` | The request couldn't be sent: its URL, a header or its body is invalid, or a test's fake doesn't answer it |

Match on it to handle a failure:

```rust
use laravel::http::client::{self, Error};

match client::get(url).throw().await {
    Ok(response) => { /* ... */ }
    Err(Error::Connection(error)) if error.is_timeout() => { /* ... */ }
    Err(Error::Status(response)) if response.status() == 404 => { /* ... */ }
    Err(error) => return Err(error.into()),
}
```

With `?`, it converts into `laravel::Error`, so a failure that reaches a handler is [reported](errors.md) and rendered as a `500`. Its message names the URL, without its query string, which may hold secrets, and the start of the body:

```
The HTTP request to https://api.example.com/users returned 404 Not Found: {"message":"Not found"}
```

<a name="configuring-the-client"></a>
## Configuring the Client

Requests are sent by the application's `Client` service, which holds their defaults, the hooks that see each one and the connections they share. The framework registers one with these defaults:

| Setting | Default |
| --- | --- |
| `timeout` | 30 seconds |
| `connect_timeout` | 10 seconds |
| `user_agent` | `Laravel-Omega/` and the framework's version |

Register your own with `app.instance` to change them. It replaces the framework's. Register it as an instance, not with `singleton`, so `client::fake()` can reach it without waiting for a build:

```rust
use std::time::Duration;

use laravel::http::client::Client;

Application::configure()
    .with_services(|app| {
        app.instance(
            Client::new()
                .timeout(Duration::from_secs(10))
                .user_agent("Acme/1.0")
                .before_sending(|request| request.header("x-tenant", "acme"))
                .after_response(|response| tracing::debug!(status = %response.status(), "API response")),
        );
    })
```

`before_sending` hooks change every request before it's sent, in the order they were added. `after_response` hooks see every response, including each retried attempt's and faked ones.

In a test, [swap](testing.md#swapping-services) the client to change its settings: `app.swap(Client::new().timeout(..))`. Fake requests after swapping, since a fake belongs to the client that was registered when it was created.

<a name="concurrent-requests"></a>
## Concurrent Requests

Requests are futures, so send several at once with [`task::try_join!`](tasks.md):

```rust
use laravel::task;

let (user, repos) = task::try_join!(github.get("/user").send(), github.get("/user/repos").send())?;
```

To limit how many run at once, use `buffered` from the [`futures`](https://docs.rs/futures) crate:

```rust
use futures::{StreamExt, stream};

let responses: Vec<_> = stream::iter(ids)
    .map(|id| client::get(format!("https://example.com/users/{id}")).send())
    .buffered(5)
    .collect()
    .await;
```

To send a request after responding, without making the user wait for it, send it in [background work](tasks.md#managed-background-work):

```rust
laravel::task::background(async move {
    client::post(webhook).json(&event).throw().await?;
    Ok(())
})?;
```

<a name="logging"></a>
## Logging

Each request runs in an `http_client` tracing span with its method and URL, and records its status. Each attempt logs a `debug` line on the `laravel::http::client` target, with its status and `duration_ms`, or why it failed. URLs in spans, logs and error messages leave out credentials and query strings. To see the lines, enable the target, such as with `RUST_LOG=laravel::http::client=debug`.

<a name="testing"></a>
## Testing

<a name="faking-responses"></a>
### Faking Responses

`client::fake()` answers your application's outgoing requests with fakes instead of the network, and records them. With no stubs, every request gets an empty `200`:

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

To fake specific URLs, `stub` URL patterns. A pattern may start anywhere in the URL, and `*` matches anything. Each request gets the first stub that matches. A response may be a status number, a string body, a JSON value, or one built with `client::response()`:

```rust
use serde_json::json;

let http = client::fake()
    .stub("api.github.com/users/*", json!({ "login": "taylor", "name": "Taylor Otwell" }))
    .stub("api.stripe.com/*", client::response().status(402).json(json!({ "error": "card_declined" })))
    .stub("example.com/health", 503)
    .stub("*", "Hello World");
```

To test what happens when a host can't be reached, stub `client::failed_connection()`, which returns `Error::Connection`:

```rust
let http = client::fake().stub("api.github.com/*", client::failed_connection());
```

Faked requests run through the client's hooks and retries, as real ones do, but without waiting between attempts, so retries don't slow your tests down.

<a name="response-sequences"></a>
### Response Sequences

To give a URL different responses in turn, stub a `client::sequence()`. Each request gets the next response:

```rust
let http = client::fake().stub(
    "api.github.com/*",
    client::sequence()
        .push(client::failed_connection())
        .push(503)
        .push(json!({ "login": "taylor" })),
);
```

When a sequence runs out, a request fails with `Error::Invalid`. To give a response from then on instead, use `when_empty`:

```rust
client::sequence().push("Hello World").when_empty(404)
```

<a name="fake-callbacks"></a>
### Fake Callbacks

When a response depends on the request, use `stub_with`. The callback receives the request and returns any response `stub` accepts:

```rust
let http = client::fake().stub_with("api.example.com/*", |request| {
    if request.has_header("authorization", "Bearer secret") { 200 } else { 401 }
});
```

<a name="inspecting-requests"></a>
### Inspecting Requests

The fake records every request sent while it's active, including each retry. Assert on them:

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

A request's `url` includes its base URL and query string. `data` returns a JSON or form body as a `serde_json::Value`, or `Null` when there's none; `json::<T>()` decodes the body as your own type, and `body` returns its bytes.

For other checks, `sent()` returns every request sent, and `recorded()` returns the requests that got a response, with their responses:

```rust
let [(request, response)] = http.recorded().try_into().unwrap();
assert_eq!(response.status(), 500);
```

<a name="stray-requests"></a>
### Stray Requests

Once a fake has stubs, a request that none of them match fails with `Error::Invalid`, which names its method and URL, rather than reaching the network. A test should never call a real API by accident. A stray request isn't sent, so it isn't recorded.

To let some requests through, such as to a service your test starts, allow their URL patterns:

```rust
let http = client::fake()
    .stub("api.github.com/*", json!({ "login": "taylor" }))
    .allow_stray_requests(["http://127.0.0.1:5000/*"]);
```

Allowed requests are recorded with their real responses.

<a name="fake-lifetime-and-isolation"></a>
### Fake Lifetime and Isolation

Keep the handle `client::fake()` returns alive while exercising your application. Dropping it removes the fake, and requests reach the network again. A fake created while another is active replaces it until the newer one is dropped.

A fake belongs to one application. It covers that application's requests, commands and application scopes, and tests running at the same time with their own applications never share it.

> [!NOTE]
> The fake intercepts requests sent with `laravel::http::client`. Libraries that make their own requests, such as an SDK with its own HTTP client, aren't faked. Give them a fake of their own, or point them at a local server.

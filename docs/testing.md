# Testing

- [Introduction](#introduction)
- [Testing Console Commands](#testing-console-commands)
- [Unit and Application Tests](#unit-and-application-tests)
- [Making Requests](#making-requests)
    - [Customizing Request Headers](#customizing-request-headers)
    - [Sending Input](#sending-input)
    - [Cookies and Sessions](#cookies-and-sessions)
    - [Following Redirects](#following-redirects)
- [Testing JSON APIs](#testing-json-apis)
- [Testing Inertia Pages](#testing-inertia-pages)
- [Testing Views](#testing-views)
- [Available Assertions](#available-assertions)
- [Testing Errors](#testing-errors)
- [Testing Events](#testing-events)
- [Time Travel](#time-travel)
- [Testing Without Requests](#testing-without-requests)
- [Configuring Your Tests](#configuring-your-tests)

<a name="introduction"></a>
## Introduction

The test client sends requests through your application and gives you assertions for the responses:

```rust
use laravel::testing::MakesHttpRequests;
use laravel::Application;

#[laravel::test]
async fn the_application_returns_a_successful_response(app: Application) {
    app.get("/").await.assert_ok();
}
```

The `get` method makes a `GET` request into the application, while `assert_ok` asserts that the returned response has a `200` status code. Requests go through your whole application (its middleware, routing and error handling) without opening a socket, so you can test server behavior without running a server. Use browser tests as well for frontend behavior.

The request methods come from the `MakesHttpRequests` trait, so they aren't part of your application's own API. Import it in your tests, as above.

<a name="testing-console-commands"></a>
## Testing Console Commands

Use `laravel::testing::MakesConsoleRequests` to boot and execute registered console commands in-process, with captured output and exit-status assertions:

```rust
use laravel::testing::MakesConsoleRequests;

app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_error_output_contains("Sent.");
```

See [Testing Commands](console.md#testing-commands) for exact argument vectors, stderr assertions and execution behavior.

Script interactive input with `expects_question`, `expects_confirmation`, `expects_choice`, `expects_password` and `expects_multiselect` before awaiting the command. For typed choices, supply the actual enum variants or IDs; string menus also accept string literals. Answers must pass the command's validation. Expectations are checked automatically, and notes and progress messages are captured on stderr.

<a name="unit-and-application-tests"></a>
## Unit and Application Tests

Use `#[laravel::test]` for both unit and application tests. The function's signature says what it needs. A test without arguments runs without an application:

```rust
#[laravel::test]
fn names_are_trimmed() {
    assert_eq!(" Taylor ".trim(), "Taylor");
}

#[laravel::test]
async fn asynchronous_work_completes() -> laravel::Result<()> {
    let value = calculate().await?;
    assert_eq!(value, 42);
    Ok(())
}
```

Synchronous unit tests are ordinary Rust tests. Async tests get a current-thread Tokio runtime, with timers and I/O enabled. You can return `Result` and use `#[ignore]` or `#[should_panic]` as usual. `#[test]` and `#[tokio::test]` remain available when you prefer them or need Tokio's runtime options.

An `Application` argument asks for a fresh application, booted before the test body runs. The whole test runs in its [context](context.md), so helpers work directly:

```rust
use laravel::Application;

#[laravel::test]
async fn the_current_team_is_found(_app: Application) {
    let team = current_team().await;
    assert_eq!(team.map(|team| team.name), Some("Laravel".to_owned()));
}
```

Use `_app` when you only need the context. Application tests may also be synchronous. Each test has its own services, clock and memoized values; each HTTP request still gets a separate request context.

By default, application tests call `app::testing::create`. The skeleton supplies this factory in `src/testing.rs`: it uses your app's routes and services, sets `APP_ENV=testing` and debug mode, generates a fresh encryption key and keeps sessions in memory. Its environment is independent of `.env` and your shell. It uses the application's directory as its base path. Tests can still write files or call external services, so configure those as your application needs.

Place application tests in `tests/`, as the skeleton does. Tests inside your library can use `#[laravel::test(app = crate::testing::create)]`. Packages and other layouts can supply their own factory; see [Configuring Your Tests](#configuring-your-tests).

<a name="making-requests"></a>
## Making Requests

To make a request to your application, you may use the `get`, `post`, `put`, `patch` or `delete` methods, or `request` with any `Method`. Await the request to send it, and you'll get a `TestResponse` with a variety of helpful assertions.

Application tests boot your services and providers before the test body runs. When you create an application manually, the first request boots it. If booting fails, the test fails with the reason.

As in PHP Laravel, test requests don't go over the network: each one is handed straight to your application, and goes through everything a real request does, from global middleware and routing to your route's middleware and handler, and back out.

<a name="customizing-request-headers"></a>
### Customizing Request Headers

You may use the `header` method to customize the request's headers before it is sent to the application:

```rust
app.get("/users")
    .header("accept", "application/json")
    .header("x-header", "Value")
    .await
    .assert_ok();
```

The test client sends requests to the host in your `APP_URL`, or a full URL's own host, such as `app.get("http://admin.example.com/")` for a [domain route](routing.md#domain-routing), and with `Sec-Fetch-Site: same-origin`, like a browser on your application's own pages, so [CSRF protection](csrf.md) lets your test requests through. To test the protection itself, send `.header("sec-fetch-site", "cross-site")`.

Requests come from `127.0.0.1`, as in PHP Laravel. To send one from another address, such as a load balancer's, so you can test which proxies you [trust](middleware.md#trusting-proxies), use `with_ip`:

```rust
app.get("/ip")
    .with_ip([10, 0, 0, 1])
    .header("x-forwarded-for", "203.0.113.7")
    .await
    .assert_see("203.0.113.7");
```

<a name="sending-input"></a>
### Sending Input

Send a JSON body with `json`, which also asks for a JSON response, or a form body with `form`:

```rust
app.post("/users")
    .json(json!({ "name": "Taylor" }))
    .await
    .assert_redirect_to_route(users::show, 1);

app.post("/login")
    .form([("email", "taylor@laravel.com"), ("password", "secret")])
    .await
    .assert_redirect_to("/dashboard");
```

To upload a file, as a form with a file input does, `attach` it: the request becomes `multipart/form-data`, with any `form` fields alongside. Its content type is guessed from its name, as a browser's would be:

```rust
app.post("/avatar")
    .attach("avatar", "taylor.png", std::fs::read("tests/fixtures/taylor.png")?)
    .form([("name", "Taylor")])
    .await
    .assert_ok();
```

<a name="cookies-and-sessions"></a>
### Cookies and Sessions

A real browser sends back the cookies a response set, and with them, the user's session. Your tests can do the same with `with_cookies_from`:

```rust
let first = app.post("/cart").json(json!({ "item": 1 })).await;

app.get("/cart")
    .with_cookies_from(&first)
    .await
    .assert_see("1 item");
```

Cookies the response removed, such as with `without_cookie`, aren't sent back, as a browser wouldn't. To send a cookie of your own, use `cookie`. To assert a cookie a response set, use `assert_cookie`, which compares the value your application gave it, decrypted if it's encrypted, and `assert_cookie_expired` to assert that the response removes one:

```rust
app.post("/theme").await.assert_cookie("theme", "dark");

app.post("/tour/dismiss").await.assert_cookie_expired("tour");
```

The response's `cookie` method returns a cookie's value as the browser receives it: encrypted, unless the cookie is [excluded from encryption](cookies.md#excluding-cookies-from-encryption).

To start a request's session with some values, as if the user had been browsing, use `with_session`, PHP Laravel's `withSession`. And to check what a request left in the session, including what it flashed for the next request, such as a redirect's status message, use `assert_session_has` and `assert_session_missing`:

```rust
app.post("/cart/checkout")
    .with_session(json!({ "cart": [1, 2] }))
    .await
    .assert_redirect_to("/orders")
    .assert_session_has("status", "Order placed!")
    .assert_session_missing("cart");
```

Keys may use "dot" notation, such as `cart.0`. `session(key)` returns a value for assertions of your own. A route must start a session, as the `web` group does, for these to work.

<a name="following-redirects"></a>
### Following Redirects

A form usually redirects once it's saved, and the page it redirects to shows what happened. To test the page, `follow_redirects`, as a browser would:

```rust
app.post("/posts")
    .form([("title", "Hello")])
    .follow_redirects()
    .await
    .assert_ok()
    .assert_see("Post created!");
```

Each redirect is followed with a `GET`, sending the cookies the responses set, so the session and its flashed data carry on; a `307` or `308` repeats the request's method and body instead. A redirect to another scheme or host, such as a payment provider's, isn't followed: the response is that redirect, for `assert_redirect_to`. More than ten redirects fail the test, as a redirect loop.

<a name="testing-json-apis"></a>
## Testing JSON APIs

`assert_json` asserts that the response's JSON contains the given JSON. Objects may have keys you don't mention, so your tests only need to mention what they care about:

```rust
app.get("/api/users/1")
    .await
    .assert_ok()
    .assert_json(json!({ "name": "Taylor" }));
```

Lists are matched item by item, from the first, as in PHP Laravel: the response's list must start with the items you give, in that order, although it may have more after them, and each item, if it's an object, may have more keys. So this asserts the first users are Taylor and Abigail:

```rust
app.get("/api/users")
    .await
    .assert_json(json!({ "data": [{ "name": "Taylor" }, { "name": "Abigail" }] }));
```

When it fails, it says where the JSON first differs, such as at `data.1.name`. To assert on a single value, use `assert_json_path` with a "dot" notation path:

```rust
app.get("/api/users")
    .await
    .assert_json_path("0.name", "Taylor");
```

To assert the whole response, use `assert_exact_json`, which allows no other keys or items, with lists in the same order, or `assert_similar_json`, which allows lists in any order:

```rust
app.get("/api/users")
    .await
    .assert_exact_json(json!({ "data": [{ "id": 1, "name": "Taylor" }, { "id": 2, "name": "Abigail" }] }));

app.get("/api/tags")
    .await
    .assert_similar_json(json!(["rust", "laravel"]));
```

For anything else, the response's `json` method returns its body as a `serde_json::Value`.

<a name="testing-inertia-pages"></a>
## Testing Inertia Pages

To test an [Inertia](inertia.md) page, use `assert_inertia`, then assert on the page's component and props:

```rust
app.get("/users/1")
    .await
    .assert_inertia()
    .component("Users/Show")
    .has("user")
    .equals("user.name", "Taylor")
    .missing("user.password");
```

<a name="testing-views"></a>
## Testing Views

A response that rendered a [view](views.md) knows which one, and the data it was given:

```rust
app.get("/users")
    .await
    .assert_view_is("users.index")
    .assert_view_has("users", ["Taylor", "Abigail"])
    .assert_view_missing("errors");
```

<a name="available-assertions"></a>
## Available Assertions

`TestResponse` has a variety of assertions you may use when testing your application. Each returns the response, so assertions chain, and each failure explains itself, showing the response's status and the start of its body (an HTML page's from its `<body>`), and the error it was rendered for, if any.

Assertions borrow the response rather than taking it, so to keep using a response after asserting on it, such as to read its body or send its cookies with the next request, bind it first:

```rust
let response = app.get("/").await;

response.assert_ok().assert_see("Posts");
let html = response.text();
```

Binding the result of an assertion instead, as in `let response = app.get("/").await.assert_ok();`, doesn't compile: it binds a reference to a response that's dropped at the end of the line.

| Assertion | Asserts |
| --- | --- |
| `assert_status(code)` | The status code, as a number or a `StatusCode`. |
| `assert_ok()` | A `200 OK`. |
| `assert_created()` | A `201 Created`. |
| `assert_no_content()` | A `204 No Content`. |
| `assert_unauthorized()` | A `401 Unauthorized`. |
| `assert_forbidden()` | A `403 Forbidden`. |
| `assert_not_found()` | A `404 Not Found`. |
| `assert_method_not_allowed()` | A `405 Method Not Allowed`. |
| `assert_unprocessable()` | A `422 Unprocessable Content`. |
| `assert_server_error()` | A `500 Internal Server Error`. |
| `assert_redirect()` | A redirect. |
| `assert_redirect_to(path)` | A redirect to the given path or URL. A path is at the request's own scheme and host, as the application saw it. |
| `assert_redirect_to_route(handler, params)` | A redirect to the route a handler handles. |
| `assert_header(name, value)` | A header's value. |
| `assert_header_missing(name)` | That a header is missing. |
| `assert_cookie(name, value)` | The value the application gave a cookie, decrypted. |
| `assert_cookie_expired(name)` | That the response removes a cookie. |
| `assert_see(text)` | That the body contains the text. |
| `assert_dont_see(text)` | That the body doesn't contain the text. |
| `assert_see_in_order(&[..])` | That the body contains the texts in order. |
| `assert_json(json)` | That the JSON body contains the given JSON, with lists matched item by item from the first. |
| `assert_exact_json(json)` | That the JSON body is exactly the given JSON, with lists in order. |
| `assert_similar_json(json)` | That the JSON body is the given JSON, with lists in any order. |
| `assert_json_path(path, value)` | The value at a path of the JSON body. |
| `assert_inertia()` | That the response is an Inertia page, for assertions on it. |
| `assert_view_is(name)` | That the response rendered the view. |
| `assert_view_has(name, value)` | That the view was given the value, compared as it serializes. |
| `assert_view_missing(name)` | That the view wasn't given a value with the name. |
| `assert_fragment_is(block)` | That the view rendered only the block. |
| `assert_invalid(&[..])` | Validation errors for the fields, in the JSON or the session; `&[]` for any. |
| `assert_invalid_messages(&[(field, text)])` | A validation error for each field containing its text, such as `("email", "required")`. |
| `assert_valid(&[..])` | No validation errors for the fields; `&[]` for none at all. |
| `assert_session_has(key, value)` | That the session has the value, as the request left it. |
| `assert_session_missing(key)` | That the session has no value for the key. |
| `assert_session_has_errors(&[..])` | Validation errors for the fields, in the session. |
| `assert_reported::<E>()` | That an error of the type was [reported](#testing-errors). |
| `assert_nothing_reported()` | That no error was reported. |
| `assert_body_failed()` | That the body failed part way, as a broken stream's does. |

The response also has `status`, `header`, `headers`, `cookie`, `cookies`, `text`, `json` and `view_data`, for anything the assertions don't cover.

<a name="testing-errors"></a>
## Testing Errors

A response that was rendered for an error keeps the error, so your tests can check the error itself, rather than reading its page:

```rust
let response = app.post("/checkout").await;

assert!(response.error().is_some_and(|error| error.is::<PaymentFailed>()));
```

`assert_reported::<E>()` asserts that a failure of a type was [reported](errors.md#failures-and-expected-outcomes), whether it failed the request or was passed to [`laravel::report`](errors.md#reporting-and-carrying-on), and `assert_nothing_reported()` that nothing was. And when any assertion fails on an error's response, the failure message includes the error and its causes.

A [streamed](responses.md#streamed-responses) body can fail part way, after the status and headers are sent, as when a stream yields an error: the browser gets a broken response. That fails your test, unless the test expects it with `assert_body_failed()`, and `text()` then returns what was sent before the failure:

```rust
let response = app.get("/export").await;

response.assert_ok().assert_body_failed();
assert_eq!(response.text(), "id,name\n");
```

<a name="testing-events"></a>
## Testing Events

Use `laravel::event::fake()` to record events without running their listeners:

```rust
#[laravel::test]
async fn placing_an_order_dispatches_an_event(app: laravel::Application) {
    let events = laravel::event::fake();

    app.post("/orders").await.assert_created();

    events.assert_dispatched::<OrderPlaced>();
    events.assert_dispatched_where::<OrderPlaced>(|event| event.order_id == 42);
    events.assert_dispatched_times::<OrderPlaced>(1);
}
```

The fake belongs to this application and covers its requests, commands and application scopes. Keep its handle alive while exercising the application; dropping it restores dispatch. Use `.only::<T>()` to select event types, and `dispatched::<T>()` to inspect their original payloads. See [Testing Events](events.md#testing-events) for assertions, nested fakes and background dispatch behavior.

<a name="time-travel"></a>
## Time Travel

To test what happens later, such as a temporary signed URL or a session expiring, move your application's time forward rather than waiting:

```rust
use laravel::time::ToSpan;

#[laravel::test]
async fn invitations_expire_after_a_day(app: laravel::Application) {
    let url = invitation_url().expect("invitation URL");

    app.travel(25.hours());

    app.get(&url).await.assert_forbidden();
}
```

`travel` takes a span in any unit, including calendar units such as `1.month()`, counted in UTC, or a `std::time::Duration`. As in PHP Laravel, time then stays where it traveled to: `travel_to(time)` travels to an instant, such as a `Zoned` or `Timestamp`, `freeze_time()` stops time where it is, and `travel_back()` returns to the present. Passing a zoned date preserves its instant, not its timezone; `laravel::now()` remains UTC. Each application has its own time, so tests running at the same time don't move each other's.

Laravel Omega reads the time this way for signed URLs and sessions. Read it in your own code with [`laravel::now()`](time.md#the-current-time), rather than Jiff's `Zoned::now()` or `SystemTime::now()`, so your tests can move it too.

<a name="testing-without-requests"></a>
## Testing Without Requests

Not everything worth testing is a request. Give your test an `Application` argument to use helpers such as `laravel::resolve` or `laravel::once` directly:

```rust
#[laravel::test]
async fn the_posts_are_available(_app: laravel::Application) {
    let posts = laravel::resolve::<Posts>();
    assert!(posts.find(1).await.is_some());
}
```

See [The Context](context.md#working-outside-a-request) for what's available there.

With a manually created application, wrap work that uses helpers in `app.scope(..)`. Direct calls to `app.resolve::<T>().await` and the test client's request methods boot the application themselves and do not need a scope.

To reach one of your services from a test, such as to seed data before making a request, ask the application for it with `resolve`. It's the same instance your handlers get:

```rust
let posts = app.resolve::<Posts>().await;
posts.create("Hello").await;

app.get("/").await.assert_see("Hello");
```

<a name="configuring-your-tests"></a>
## Configuring Your Tests

The skeleton's `app::testing::configure()` returns its test application builder. Add overrides in a factory and name it in the attribute:

```rust
use laravel::Application;

fn configured_app() -> Application {
    app::testing::configure()
        .with_config(|config, _| {
            config.app.name = "My Test App".to_owned();
        })
        .create()
}

#[laravel::test(app = configured_app)]
async fn the_app_uses_its_configuration(_app: Application) {
    assert_eq!(laravel::config().app.name, "My Test App");
}
```

The factory is a synchronous function returning an `Application`; Laravel Omega boots and scopes it. If you're testing a package without the skeleton, build the application with `Application::configure()` and provide a fixed `Env` using `with_env`. Supply an encryption key for web routes and use the `memory` session driver to keep sessions in memory.

To test that the application *refuses* to start, such as with an invalid route or environment variable, use `try_create`, which returns the reason as a `StartupError`:

```rust
let error = app::configure()
    .with_env(Env::from_iter([("APP_DEBUG", "maybe")]))
    .try_create()
    .expect_err("the application should refuse to start");
```

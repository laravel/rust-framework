# Testing

- [Introduction](#introduction)
- [Testing console commands](#testing-console-commands)
- [Unit and application tests](#unit-and-application-tests)
- [Making requests](#making-requests)
    - [Customizing request headers](#customizing-request-headers)
    - [Sending input](#sending-input)
    - [Cookies and sessions](#cookies-and-sessions)
    - [Acting as a user](#acting-as-a-user)
    - [Following redirects](#following-redirects)
- [Testing JSON APIs](#testing-json-apis)
- [Testing Inertia pages](#testing-inertia-pages)
- [Testing views](#testing-views)
- [Available assertions](#available-assertions)
- [Testing errors](#testing-errors)
- [Testing the database](#testing-the-database)
- [Testing events](#testing-events)
- [Testing processes](#testing-processes)
- [Faking HTTP requests](#faking-http-requests)
- [Swapping services](#swapping-services)
- [Time travel](#time-travel)
- [Testing without requests](#testing-without-requests)
- [Configuring your tests](#configuring-your-tests)

<a name="introduction"></a>
## Introduction

Laravel Omega is built with testing in mind. The test client sends requests through your application and gives you assertions to check the responses:

```rust
use laravel::prelude::*;

#[laravel::test]
async fn the_application_returns_a_successful_response(app: Application) {
    app.get("/").await.assert_ok();
}
```

The `get` method makes a `GET` request into the application, and `assert_ok` asserts that the returned response has a `200` status code. Requests go through your whole application, including its middleware, routing, and error handling, without opening a socket or running a server. For frontend behavior, use browser tests as well.

The request methods come from the `MakesHttpRequests` trait, which the [prelude](README.md#the-prelude) brings in, along with `MakesConsoleRequests` for testing commands and `RunsJobs` for [testing jobs](queues.md#testing-a-job). Without the prelude, import them from `laravel::testing`.

<a name="testing-console-commands"></a>
## Testing console commands

To test your console commands, run a command with `command`, from the `MakesConsoleRequests` trait. The test captures the command's output, so you can assert on the output and on the exit status:

```rust
app.command("mail:send 42 --queue=high")
    .await
    .assert_successful()
    .assert_error_output_contains("Sent.");
```

To answer a command's prompts, use `expects_question`, `expects_confirmation`, `expects_choice`, `expects_password`, and `expects_multiselect` before awaiting the command. Answers must pass the command's validation, and an unmet expectation fails the test. See [Testing commands](console.md#testing-commands) for the details.

<a name="unit-and-application-tests"></a>
## Unit and application tests

Use `#[laravel::test]` for both unit and application tests. Your test's signature says what it needs, and a test without arguments runs without an application:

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

Async tests get a current-thread Tokio runtime with timers and I/O enabled. You can return `Result` and use `#[ignore]` or `#[should_panic]` as usual. `#[test]` and `#[tokio::test]` still work if you prefer them or need Tokio's runtime options.

An `Application` argument asks for a fresh application, booted before your test runs. The whole test runs in its [context](context.md), so you can call helpers directly:

```rust
use laravel::Application;

#[laravel::test]
async fn the_current_team_is_found(_app: Application) -> laravel::Result<()> {
    let team = current_team().await?;
    assert_eq!(team.map(|team| team.name), Some("Laravel".to_owned()));
    Ok(())
}
```

Name the argument `_app` when you need only the context. Application tests can be synchronous too. Each test gets its own services, clock, and memoized values.

By default, application tests call `app::testing::create`, which the skeleton defines in `src/testing.rs`. It uses your application's routes and services with `for_testing`, which sets `APP_ENV=testing` with debug mode on, generates a fresh encryption key, keeps sessions and the cache in memory, and hashes passwords with 4 bcrypt rounds. It ignores `.env` and your shell's environment, so tests behave the same everywhere, and it uses your application's directory as its base path. Your tests can still write files or call external services, so configure those as your application needs.

Place application tests in `tests/`, as the skeleton does. Tests inside your library can use `#[laravel::test(app = crate::testing::create)]`, and packages can supply their own factory, as described in [Configuring your tests](#configuring-your-tests).

<a name="making-requests"></a>
## Making requests

To make a request to your application, use the `get`, `post`, `put`, `patch`, or `delete` methods, or `request` with any `Method`. Await the request to send it, and you get back a `TestResponse` to make assertions on.

When you create an application yourself rather than taking it as an argument, the first request boots it. If booting fails, the test fails with the reason.

<a name="customizing-request-headers"></a>
### Customizing request headers

To customize the request's headers before you send it, use the `header` method:

```rust
app.get("/users")
    .header("accept", "application/json")
    .header("x-header", "Value")
    .await
    .assert_ok();
```

Requests go to the scheme, host, and port in your `APP_URL`. With `APP_URL=https://example.com`, the application sees `https://example.com/dashboard` for `app.get("/dashboard")`. A path may omit its leading `/`, so `app.get("dashboard")` requests `/dashboard` too. A full URL, which has a scheme, goes where it says, such as `app.get("http://admin.example.com/")` for a [domain route](routing.md#domain-routing). A path sent with a `Host` header goes to that host over `APP_URL`'s scheme. The test client sends requests with `Sec-Fetch-Site: same-origin`, like a browser on your own pages, so [CSRF protection](csrf.md) lets them through. To test the protection itself, send `.header("sec-fetch-site", "cross-site")`.

Requests come from `127.0.0.1`. To send one from another address, such as a load balancer's address when you test which proxies you [trust](middleware.md#trusting-proxies), use `with_ip`:

```rust
app.get("/ip")
    .with_ip([10, 0, 0, 1])
    .header("x-forwarded-for", "203.0.113.7")
    .await
    .assert_see("203.0.113.7");
```

<a name="sending-input"></a>
### Sending input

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

To upload a file, `attach` it, using the same [`Attachment`](http-client.md#attaching-files) the HTTP client sends. The request becomes `multipart/form-data`, with any `form` fields alongside, and the test client guesses the file's content type from its name, as a browser does:

```rust
use laravel::http::client::Attachment;

app.post("/avatar")
    .attach("avatar", Attachment::from_path("tests/fixtures/taylor.png"))
    .form([("name", "Taylor")])
    .await
    .assert_ok();
```

`Attachment::from_path` reads a file relative to your application's base path. For contents built in the test, use `Attachment::from_data(bytes, "taylor.png")`. Send the other fields with `form`, because files can't go with a `json` body.

To send a body exactly as given, such as a webhook's payload or input that isn't valid JSON, use `body`. Set its content type with `header`. If you call more than one of `body`, `json`, and `form`, the last call sets the request's body:

```rust
app.post("/webhooks/stripe")
    .header("content-type", "application/json")
    .body(r#"{"type": "invoice.paid"}"#)
    .await
    .assert_ok();
```

<a name="cookies-and-sessions"></a>
### Cookies and sessions

A browser sends back the cookies a response set, and with them the user's session. Your tests can do the same with `with_cookies_from`:

```rust
let first = app.post("/cart").json(json!({ "item": 1 })).await;

app.get("/cart")
    .with_cookies_from(&first)
    .await
    .assert_see("1 item");
```

As in a browser, cookies that the response removed, such as with `without_cookie`, aren't sent back. Neither are cookies that expire after the response arrives, such as the session cookie once you [travel](#time-travel) past its lifetime. The other cookies go back as the browser received them, already encrypted.

To send a cookie of your own, use `cookie` with its plain value. The route reads the value you gave, whether or not its middleware decrypts cookies. The `web` group's `EncryptCookies` decrypts them, and API routes don't:

```rust
app.get("/").cookie("theme", "dark").await.assert_see("dark");

app.get("/api/theme").cookie("theme", "dark").await.assert_see("dark");
```

A cookie you send with `cookie` takes the place of one with the same name from `with_cookies_from`.

To check a cookie that a response set, use `assert_cookie`. It compares the value your application gave the cookie, already decrypted. `assert_cookie_expired` asserts that the response removes a cookie:

```rust
app.post("/theme").await.assert_cookie("theme", "dark");

app.post("/tour/dismiss").await.assert_cookie_expired("tour");
```

The response's `cookie` and `cookies` methods also return decrypted values, so you can send one back with the request's `cookie`:

```rust
let theme = app.post("/theme").await.cookie("theme").unwrap();

app.get("/").cookie("theme", &theme).await.assert_see("dark");
```

To see a cookie as the browser receives it, encrypted unless it's [excluded from encryption](cookies.md#excluding-cookies-from-encryption), read the response's `Set-Cookie` headers with `headers().get_all("set-cookie")`.

To start a request with some session data, use `with_session`. To check what the request left in the session, including flashed data such as a status message, use `assert_session_has` and `assert_session_missing`:

```rust
app.post("/cart/checkout")
    .with_session(json!({ "cart": [1, 2] }))
    .await
    .assert_redirect_to("/orders")
    .assert_session_has("status", "Order placed!")
    .assert_session_missing("cart");
```

Keys can use "dot" notation, such as `cart.0`, and the response's `session(key)` method returns a value for your own assertions. These methods work only for routes that start a session, as the `web` group's routes do.

<a name="acting-as-a-user"></a>
### Acting as a user

To send a request as a logged-in user, use `acting_as`. See [Authentication](authentication.md#testing):

```rust
app.get("/dashboard").acting_as(&user).await.assert_ok();
```

<a name="following-redirects"></a>
### Following redirects

A form usually redirects once it's saved, and the next page shows what happened. To test that page, call `follow_redirects`, as a browser would:

```rust
app.post("/posts")
    .form([("title", "Hello")])
    .follow_redirects()
    .await
    .assert_ok()
    .assert_see("Post created!");
```

The test client follows each redirect with a `GET` and sends the cookies the responses set, so the session and its flashed data carry over. A `307` or `308` repeats the request's method and body instead. The client doesn't follow a redirect to another scheme or host, such as a payment provider, so you can check it with `assert_redirect_to`. More than ten redirects fail the test as a likely redirect loop.

Passing the final response to `with_cookies_from` sends every cookie set along the way, as a browser would. That includes a cookie that the form's response set, unless a later response replaced or removed it. The final response's own `cookie`, `cookies`, and `assert_cookie` see only the cookies it set itself.

<a name="testing-json-apis"></a>
## Testing JSON APIs

`assert_json` asserts that the response's JSON contains the given JSON. The response can have keys you don't mention, so your tests need to mention only what they care about:

```rust
app.get("/api/users/1")
    .await
    .assert_ok()
    .assert_json(json!({ "name": "Taylor" }));
```

`assert_json` matches lists item by item from the start. The response's list must begin with the items you give, in order, but can have more after them. So this test asserts that the first users are Taylor and Abigail:

```rust
app.get("/api/users")
    .await
    .assert_json(json!({ "data": [{ "name": "Taylor" }, { "name": "Abigail" }] }));
```

A failure tells you where the JSON first differs, such as at `data.1.name`. To assert on a single value, use `assert_json_path` with a "dot" notation path:

```rust
app.get("/api/users")
    .await
    .assert_json_path("0.name", "Taylor");
```

To assert the whole body, use `assert_exact_json`, which allows no extra keys or items and expects lists in the same order. `assert_similar_json` is the same, but allows lists in any order:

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
## Testing Inertia pages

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
## Testing views

A response that rendered a [view](views.md) remembers which view it rendered and the data the view received:

```rust
app.get("/users")
    .await
    .assert_view_is("users.index")
    .assert_view_has("users", ["Taylor", "Abigail"])
    .assert_view_missing("errors");
```

<a name="available-assertions"></a>
## Available assertions

`TestResponse` has the assertions in the table below. Each returns the response, so you can chain them. A failure shows the response's status, the start of its body (from the `<body>` of an HTML page), and the error it was rendered for, if any, so you can see what went wrong.

Assertions borrow the response. To keep using it afterward, such as to read its body or send its cookies with the next request, bind it first:

```rust
let response = app.get("/").await;

response.assert_ok().assert_see("Posts");
let html = response.text();
```

> [!NOTE]
> Binding the result of an assertion, as in `let response = app.get("/").await.assert_ok();`, doesn't compile, because the response it borrows is dropped at the end of the line.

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
| `assert_redirect_to(path)` | A redirect to the given path or URL. A path resolves against the request's own scheme and host, as the application saw them. |
| `assert_redirect_to_route(handler, params)` | A redirect to the route a handler handles. |
| `assert_header(name, value)` | A header's value. |
| `assert_header_missing(name)` | That a header is missing. |
| `assert_cookie(name, value)` | The value the application gave a cookie, decrypted. |
| `assert_cookie_expired(name)` | That the response removes a cookie. |
| `assert_see(text)` | That the body contains the text, escaped as a view prints a value or as written in a template, so `"O'Reilly"` matches `O&#039;Reilly` and `O'Reilly`. |
| `assert_dont_see(text)` | That the body contains the text in neither form. |
| `assert_see_in_order(&[..])` | That the body contains the texts in order, each in either form. |
| `assert_see_html(markup)`, `assert_dont_see_html(markup)`, `assert_see_html_in_order(&[..])` | The same, for markup matched exactly as written, such as `<h1>Posts</h1>` or `&lt;script&gt;`. |
| `assert_json(json)` | That the JSON body contains the given JSON, with lists matched item by item from the first. |
| `assert_exact_json(json)` | That the JSON body is exactly the given JSON, with lists in order. |
| `assert_similar_json(json)` | That the JSON body is the given JSON, with lists in any order. |
| `assert_json_path(path, value)` | The value at a path of the JSON body. |
| `assert_inertia()` | That the response is an Inertia page, for assertions on it. |
| `assert_view_is(name)` | That the response rendered the view. |
| `assert_view_has(name, value)` | That the view was given the value, compared as it serializes. |
| `assert_view_missing(name)` | That the view wasn't given a value with the name. |
| `assert_fragment_is(block)` | That the view rendered only the block. |
| `assert_invalid(&[..])` | Validation errors for the fields, in the JSON or the session. Pass `&[]` to accept errors for any field. |
| `assert_invalid_messages(&[(field, text)])` | A validation error for each field containing its text, such as `("email", "required")`. |
| `assert_valid(&[..])` | No validation errors for the fields. Pass `&[]` to assert no errors at all. |
| `assert_session_has(key, value)` | That the session has the value, as the request left it. |
| `assert_session_missing(key)` | That the session has no value for the key. |
| `assert_session_has_errors(&[..])` | Validation errors for the fields, in the session, for the default form. |
| `assert_session_has_errors_in(form, &[..])` | Validation errors for the fields, in the session, for the named [form](validation.md#pages-with-several-forms). |
| `assert_error::<E>()` | That the response was rendered for an error of the type, including one wrapped in context. |
| `assert_error_where(\|error: &E\| ..)` | That the response's error is of the type and passes the check. |
| `assert_reported::<E>()` | That an error of the type was [reported](#testing-errors). |
| `assert_nothing_reported()` | That no error was reported. |
| `assert_body_failed()` | That the body failed part way, as a broken stream's body does. |

For anything the assertions don't cover, the response also has `status`, `header`, `headers`, `cookie` and `cookies` (decrypted, as `assert_cookie` compares them), `text`, `json`, and `view_data`.

<a name="testing-errors"></a>
## Testing errors

A response rendered for an error keeps the error, so your tests can check the error itself instead of reading its page. `assert_error` checks its type, and `assert_error_where` checks its fields too:

```rust
app.post("/checkout").await.assert_status(402).assert_error::<PaymentFailed>();

app.post("/checkout")
    .await
    .assert_error_where(|error: &PaymentFailed| error.reason == "insufficient funds");
```

Both match an error wrapped in context, as `error.is::<E>()` does. When the response has no error, or an error of another type, the failure message says which and shows the actual error. `response.error()` returns the error itself.

`assert_reported::<E>()` asserts that an error of that type was [reported](errors.md#failures-and-expected-outcomes), whether it failed the request or was passed to [`laravel::report`](errors.md#reporting-and-carrying-on). `assert_nothing_reported()` asserts that nothing was. When any assertion fails on an error's response, the failure message includes the error and its causes.

A [streamed](responses.md#streamed-responses) body can fail part way, after the server sends the status and headers. The browser then has a broken response. A failed body fails your test unless you expect it with `assert_body_failed()`. `text()` then returns what was sent before the failure:

```rust
let response = app.get("/export").await;

response.assert_ok().assert_body_failed();
assert_eq!(response.text(), "id,name\n");
```

<a name="testing-the-database"></a>
## Testing the database

To check what your application wrote to the [database](database.md), use the assertions from the `InteractsWithDatabase` trait. The prelude brings it in when you enable a database driver feature:

```rust
use serde_json::json;

#[laravel::test]
async fn cancelling_an_import_fails_it(app: Application) {
    app.post("/imports/7/cancel").await.assert_redirect();

    app.assert_database_has("imports", json!({ "id": 7, "status": "failed" })).await;
    app.assert_database_missing("imports", json!({ "id": 7, "failed_at": null })).await;
    app.assert_database_empty("import_chunks").await;
}
```

Each assertion reads the table when you await it:

| Assertion | Asserts |
| --- | --- |
| `assert_database_has(table, columns)` | That a row has all the given column values. |
| `assert_database_missing(table, columns)` | That no row has all the given column values. |
| `assert_database_count(table, count)` | That the table has exactly `count` rows. |
| `assert_database_empty(table)` | That the table has no rows. |

The columns are a JSON object, or any value that serializes as one, such as a struct. The assertion reads each column as the database writes it as text and compares it with the value you give:

- `null` matches SQL NULL.
- A string matches the text exactly, including its case.
- A number matches the same number, so `19.99` matches a `DECIMAL(10, 3)` column's `19.990`.
- A boolean matches `true`, `t`, or `1`, or `false`, `f`, or `0`, which covers each driver's booleans.
- An array or an object matches the same JSON, with its keys in any order.

Write dates and times in the database's own text format. PostgreSQL writes a `timestamptz` as `2026-10-23 12:00:00+00`, and MySQL writes a `DATETIME` as `2026-10-23 12:00:00`. When `assert_database_has` fails, it shows the rows that match the most columns, in that format:

```text
expected the `imports` table to have a row matching {"id":7,"status":"failed"}, but it has 2 rows, closest first:
{"id":7,"status":"pending"}
{"id":8,"status":"failed"}

at tests/imports.rs:12:5
```

The last line names the line of your test that made the assertion.

The assertions read the default connection's writer, so they see what your application just wrote. To read another connection, name it with `connection`. A table name can include its schema:

```rust
app.assert_database_count("reporting.audits", 1).connection("reporting").await;
```

The assertions read the given columns of every row in the table, which suits the small tables that tests create.

<a name="testing-events"></a>
## Testing events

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

The fake covers the application's requests, commands, and scopes for as long as you keep it. Dropping it restores normal dispatch. Use `.only::<T>()` to fake only some event types, and `dispatched::<T>()` to inspect the events themselves. See [Testing events](events.md#testing-events) for more.

<a name="testing-processes"></a>
## Testing processes

Call `laravel::process::fake()` to record the external processes your application runs, without running them:

```rust
#[laravel::test]
async fn importing_runs_the_script(app: laravel::Application) {
    let processes = laravel::process::fake()
        .with("git rev-parse *", "a1b2c3\n")
        .prevent_stray_processes();

    app.post("/imports").await.assert_ok();

    processes.assert_ran("git rev-parse HEAD");
}
```

A process that no pattern matches succeeds with no output, unless you prevent stray processes. Like an event fake, the fake belongs to this application and lasts while its handle is alive. See [Testing](processes.md#testing) in the processes docs for results, sequences, and assertions.

<a name="faking-http-requests"></a>
## Faking HTTP requests

Use `laravel::http::client::fake()` to answer your application's outgoing HTTP requests without the network:

```rust
use laravel::http::client;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

#[laravel::test]
async fn shows_a_github_profile(app: laravel::Application) {
    let http = client::fake().with("api.github.com/users/*", json!({ "name": "Taylor Otwell" }));

    app.get("/profile").await.assert_ok().assert_see("Taylor Otwell");

    http.assert_sent(|request| request.url() == "https://api.github.com/users/taylor");
}
```

Like process fakes, the fake belongs to this application and lasts while its handle is alive. Requests that no pattern matches get an empty `200`, or fail after `prevent_stray_requests()`. See [Testing](http-client.md#testing) in the HTTP client docs for sequences, failed connections, callbacks, and assertions.

<a name="swapping-services"></a>
## Swapping services

To test code that calls an external system, such as a payment provider, swap the real [service](container.md) for a fake. `swap` registers a value in place of the application's service and returns its shared handle for your assertions:

```rust
use laravel::Application;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn checkout_charges_the_customer(app: Application) {
    let stripe = app.swap(Stripe::fake());

    app.post("/checkout").await.assert_redirect();

    stripe.assert_charged(2_000);
}
```

When handlers take a [trait contract](container.md#trait-contracts), such as `Inject<dyn Billing>`, keep your own handle to the fake and swap it in with `swap_as`:

```rust
let billing = Arc::new(FakeBilling::default());
app.swap_as(Arc::clone(&billing) as Arc<dyn Billing>);
```

The container builds a service the first time something resolves it, so the real service's factory never runs. Everything that resolves the service after the swap receives the fake, including other services' factories. A service that was already built with the original keeps it, so swap before you make the requests that use it.

<a name="time-travel"></a>
## Time travel

To test what happens later, such as a signed URL or a session expiring, move your application's time forward instead of waiting:

```rust
use laravel::time::ToSpan;

#[laravel::test]
async fn invitations_expire_after_a_day(app: laravel::Application) {
    let url = invitation_url().expect("invitation URL");

    app.travel(25.hours());

    app.get(&url).await.assert_forbidden();
}
```

`travel` takes a span in any unit, including calendar units such as `1.month()` counted in UTC, or a `std::time::Duration`. Time then stays where it traveled to. You can also use these methods:

- `travel_to(time)` travels to an instant, such as a `Zoned` or a `Timestamp`. A `Zoned` keeps its instant but not its timezone, and `laravel::now()` stays in UTC.
- `freeze_time()` stops time where it is.
- `travel_back()` returns to the present.

Each application has its own clock, so tests running in parallel don't affect each other. Signed URLs, sessions, and the expiry of cookies your tests receive use this clock. Read the time in your own code with [`laravel::now()`](time.md#the-current-time), not `Zoned::now()` or `SystemTime::now()`, so your tests can move the time your code sees.

<a name="testing-without-requests"></a>
## Testing without requests

Not everything worth testing is a request. Give your test an `Application` argument, and you can use helpers such as `laravel::resolve` or `laravel::once` directly:

```rust
#[laravel::test]
async fn the_posts_are_available(_app: laravel::Application) -> laravel::Result<()> {
    let posts = laravel::resolve::<Posts>().await?;
    assert!(posts.find(1).await.is_some());
    Ok(())
}
```

See [The context](context.md#working-outside-a-request) for what's available there.

If you create an application yourself, wrap code that uses helpers in `app.scope(..)`. The application's own `resolve` method and the request methods don't need a scope.

To seed data before making a request, resolve the service from the application. You get the same instance your handlers get:

```rust
let posts = app.resolve::<Posts>().await;
posts.create("Hello").await;

app.get("/").await.assert_see("Hello");
```

<a name="configuring-your-tests"></a>
## Configuring your tests

To customize the test application, write a factory that starts from the skeleton's `app::testing::configure()`, then name it in the attribute:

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

The factory is a synchronous function that returns an `Application`, and Laravel Omega boots it for you. To test a package without the skeleton, start from `Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"))`. See [Testing packages](packages.md#testing-packages) for an example.

To set environment variables for your tests, or replace the ones `for_testing` sets, pass one to `with_env`, or several to `with_envs`, in `src/testing.rs`:

```rust
pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("BILLING_CURRENCY", "eur"), ("SESSION_LIFETIME", "5")])
}
```

The variables replace any with the same name, whichever method runs first. To replace the whole environment instead, pass an `Env` to `replace_env`. `for_testing` sets these variables:

| Variable | Value |
| --- | --- |
| `APP_ENV` | `testing` |
| `APP_DEBUG` | `true` |
| `APP_KEY` | A new key for each application |
| `APP_BASE_PATH` | The path you pass, usually `env!("CARGO_MANIFEST_DIR")` |
| `SESSION_DRIVER` | `memory` |
| `CACHE_STORE` | `memory` |
| `BCRYPT_ROUNDS` | `4` |
| `QUEUE_CONNECTION` | `sync` |

To test that your application *refuses* to start, such as with an invalid route or environment variable, use `try_create`. It returns the reason as a `StartupError`:

```rust
let error = app::testing::configure()
    .with_env("APP_DEBUG", "maybe")
    .try_create()
    .expect_err("the application should refuse to start");
```

# Testing

- [Introduction](#introduction)
- [Writing tests](#unit-and-application-tests)
    - [Running tests](#running-tests)
- [Configuring your tests](#configuring-your-tests)
- [Making requests](#making-requests)
    - [Customizing request headers](#customizing-request-headers)
    - [Sending input](#sending-input)
    - [Uploading files](#uploading-files)
    - [Cookies and sessions](#cookies-and-sessions)
    - [Acting as a user](#acting-as-a-user)
    - [Following redirects](#following-redirects)
    - [Redirecting back](#redirecting-back)
- [Available assertions](#available-assertions)
    - [Status assertions](#status-assertions)
    - [Redirect assertions](#redirect-assertions)
    - [Header and download assertions](#header-and-download-assertions)
    - [Content assertions](#content-assertions)
    - [Validation assertions](#validation-assertions)
    - [Inspecting responses directly](#inspecting-responses-directly)
- [Testing JSON APIs](#testing-json-apis)
    - [Fluent JSON assertions](#fluent-json-assertions)
- [Testing Inertia pages](#testing-inertia-pages)
- [Testing views](#testing-views)
- [Testing head metadata](#testing-head-metadata)
- [Testing errors](#testing-errors)
- [Testing the database](#testing-the-database)
    - [Refreshing the database](#refreshing-the-database)
    - [Seeding the database](#seeding-the-database)
    - [Database assertions](#database-assertions)
- [Fakes](#fakes)
- [Swapping services](#swapping-services)
- [Time travel](#time-travel)
- [Testing without requests](#testing-without-requests)
- [Testing console commands](#testing-console-commands)
- [Browser testing](#browser-testing)
    - [Installation](#browser-installation)
    - [Visiting pages](#visiting-pages)
    - [Finding elements](#finding-elements)
    - [Waiting](#waiting)
    - [Interacting with the page](#interacting-with-the-page)
    - [Reading the page](#reading-the-page)
    - [Browser assertions](#browser-assertions)
    - [Failures and debugging](#failures-and-debugging)
    - [Running browser tests](#running-browser-tests)

<a name="introduction"></a>
## Introduction

Laravel is built with testing in mind. You can send HTTP requests directly through your application's full middleware, routing, and handler stack without binding a network port, then assert on the resulting responses in a few lines of code:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_application_returns_a_successful_response(app: Application) {
    app.get("/").await.assert_ok();
}
```

In this test, `app.get("/")` dispatches a `GET` request through your full middleware, routing, and error-handling pipeline, and `assert_ok()` verifies a `200` status code. Writing feature tests like this exercises your routes, middleware, and handlers together as real browser requests hit them.

`laravel::testing::prelude` imports everything from the [prelude](prelude.md) along with the test client traits on `Application` and the `json!` macro for building JSON payloads and assertions.

To test pages in a real browser, with their JavaScript, forms, and redirects, check out [browser testing](#browser-testing).

<a name="unit-and-application-tests"></a>
## Writing tests

Place integration tests in the `tests/` directory and annotate each test function with `#[laravel::test]`. A test's parameters declare what it needs, so a test with no parameters runs as a lightweight unit test without booting an application:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
fn titles_become_slugs() {
    assert_eq!("Laravel Is Here!".slug(), "laravel-is-here");
}
```

For general value assertions, use Rust's built-in `assert!`, `assert_eq!`, and `assert_ne!` macros:

```rust
assert!(user.is_admin);
assert!(!user.is_suspended);
assert_eq!(invoice.total, 12_000);
assert_ne!(user.email, "other@example.com");
```

An `Application` argument gives the test a fresh application of its own, which [Configuring your tests](#configuring-your-tests) describes. The whole test runs inside the application, so you may call functions like `crypt::encrypt_string` or `laravel::config()` directly. Name the argument `_app` when you only need those functions:

```rust
use laravel::crypt;
use laravel::testing::prelude::*;

#[laravel::test]
fn secrets_can_be_decrypted(_app: Application) -> laravel::Result<()> {
    let payload = crypt::encrypt_string("secret")?;

    assert_eq!(crypt::decrypt_string(&payload)?, "secret");

    Ok(())
}
```

A test may be `async` and return a `Result` so you can use `?`. Each test runs with isolated services, clock, and memoized values so concurrent tests never interfere.

<a name="running-tests"></a>
### Running tests

Run your tests with Cargo. To run only some of them, pass part of their names:

```shell
cargo test

cargo test invitations
```

Cargo runs your tests in parallel, and `cargo nextest run` works too. Each test runs with an isolated application and, when you enable [`refresh_database`](#refreshing-the-database), an isolated database, so tests never wait on each other.

<a name="configuring-your-tests"></a>
## Configuring your tests

Application tests call `app::testing::create`, defined in `src/testing.rs`. It builds your application with `for_testing`, which loads your `.env` file (with variables set in your shell taking precedence), sets `APP_ENV` to `testing`, and applies the test overrides listed in `src/testing.rs`:

```rust
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("BCRYPT_ROUNDS", "4"),
            ("BROADCAST_CONNECTION", "discard"),
            ("CACHE_STORE", "memory"),
            ("FEATURE_STORE", "memory"),
            ("INERTIA_SSR", "false"),
            ("MAIL_MAILER", "log"),
            ("OTEL_SDK_DISABLED", "true"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("SMS_SENDER", "log"),
            ("WORKFLOW_STORE", "memory"),
        ])
        .refresh_database()
}
```

Any variable in `.env` that isn't overridden in `src/testing.rs`, such as `DATABASE_URL` or your application's own API keys, takes effect as usual. If a variable in `.env` is missing or empty (for example, `APP_KEY` in CI without a `.env` file), `for_testing` fills in a fresh `APP_KEY` and the same fast, in-memory fallbacks above so tests still run.

To change a variable for every test, add or edit an entry in `with_envs` inside `src/testing.rs`. To let a `.env` value take effect instead of an override above (like testing against a Redis cache configured in `.env`), remove that line from `with_envs`.

In the `testing` environment, every job goes to the default queue connection, even one that names its own connection, so queued work runs during the test.

You may also create a `.env.testing` file in your project root. When `.env.testing` exists, `for_testing` reads it instead of `.env`, and the overrides in `src/testing.rs` still apply on top of it.

To override a variable for only some tests, write a function that starts from `app::testing::configure()`, chains `with_env` or `with_envs`, and returns an `Application`, then name it in the test's attribute:

```rust
use laravel::testing::prelude::*;

fn app_in_euros() -> Application {
    app::testing::configure().with_env("BILLING_CURRENCY", "eur").create()
}

#[laravel::test(app = app_in_euros)]
async fn prices_are_shown_in_euros(app: Application) {
    app.get("/pricing").await.assert_see("€");
}
```

A test that names a factory still runs inside its application when it takes no argument, so it may leave the argument out when it only calls functions like `laravel::config()`.

<a name="making-requests"></a>
## Making requests

Send HTTP requests in a test by calling `get`, `post`, `put`, `patch`, or `delete` on `app` and awaiting the request, which returns a `TestResponse` for chaining [assertions](#available-assertions):

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn posts_are_listed(app: Application) {
    app.get("/posts").await.assert_ok().assert_see("Posts");
}
```

Requests target the host configured in `APP_URL` from `127.0.0.1`, and the test client automatically marks them as same-origin requests so [CSRF protection](csrf.md) allows them through.

<a name="customizing-request-headers"></a>
### Customizing request headers

Use `header` to attach custom headers to a test request:

```rust
app.get("/users")
    .header("accept", "application/json")
    .header("accept-language", "fr")
    .await
    .assert_ok();
```

To authenticate an API request with a bearer token, call `token`, which sets the `Authorization` header:

```rust
app.get("/api/me").token("my-api-token").await.assert_ok();
```

To simulate a request arriving from a specific IP address (for example, when testing [trusted proxies](middleware.md#trusting-proxies) or [rate limits](rate-limiting.md#testing)), call `with_ip`:

```rust
app.post("/login").with_ip([203, 0, 113, 7]).await.assert_redirect();
```

<a name="sending-input"></a>
### Sending input

Use `form` to submit form fields to web and [Inertia](inertia.md) routes as a browser does (so validation failures redirect back with errors), or `json` to send a JSON payload to API endpoints with the `Accept: application/json` header:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_can_sign_up(app: Application) {
    app.post("/sign-up")
        .form([
            ("name", "Taylor"),
            ("email", "taylor@laravel.com"),
            ("password", "secret123"),
            ("password_confirmation", "secret123"),
        ])
        .await
        .assert_redirect_to("/dashboard");

    app.post("/api/users")
        .json(json!({ "name": "Abigail", "email": "abigail@laravel.com" }))
        .await
        .assert_created();
}
```

To send a raw request body verbatim, like a signed webhook payload, use `body` together with `header` for the content type:

```rust
app.post("/webhooks/stripe")
    .header("content-type", "application/json")
    .body(r#"{"type": "invoice.paid"}"#)
    .await
    .assert_ok();
```

<a name="uploading-files"></a>
### Uploading files

To test file uploads, pass an [`Attachment`](http-client.md#attaching-files) to `attach`, which encodes the request as a multipart form alongside any `form` fields. `Attachment::from_path` reads a fixture file relative to your application's base path:

```rust
use laravel::http::client::Attachment;

app.post("/avatar")
    .attach("avatar", Attachment::from_path("tests/fixtures/taylor.png"))
    .form([("name", "Taylor")])
    .await
    .assert_ok();
```

For files created inline during a test, use `Attachment::from_data(bytes, "taylor.png")`.

To test file size limits or image uploads without checking fixture files into your repository, use `Attachment::fake(name, kilobytes)` or `Attachment::fake_image(name, width, height)` (which generates a valid PNG):

```rust
app.post("/avatar")
    .attach("avatar", Attachment::fake_image("taylor.png", 640, 480))
    .await
    .assert_ok();

app.post("/documents")
    .attach("document", Attachment::fake("report.pdf", 6_000))
    .await
    .assert_invalid(&["document"]);
```

Because `Attachment::fake` fills the file with zero bytes, validation rules that inspect file contents (`image` or `mimes`, for example) will reject it.

<a name="cookies-and-sessions"></a>
### Cookies and sessions

Each test request starts with an empty cookie jar. To carry cookies (including the session cookie) from one response into a subsequent request, pass the first response to `with_cookies_from`:

```rust
let first = app.post("/settings/theme").form([("theme", "dark")]).await;

app.get("/settings")
    .with_cookies_from(&first)
    .await
    .assert_see("Dark theme");
```

Use `with_session` to seed session data before a request runs, and `assert_session_has` or `assert_session_missing` to verify what the handler stored or flashed:

```rust
app.post("/checkout")
    .with_session(json!({ "coupon": "WELCOME10" }))
    .await
    .assert_redirect_to("/orders")
    .assert_session_has("status", "Order placed!")
    .assert_session_missing("coupon");
```

Session keys support dot notation (`settings.theme`). Use `assert_session_present` to check only that a key exists, or `assert_session_where` to inspect a deserialized session value with a closure:

```rust
app.post("/cart")
    .form([("product", "7")])
    .await
    .assert_session_present("cart")
    .assert_session_where("cart", |cart: Vec<u64>| cart.contains(&7));
```

Session helpers apply only to routes running the session middleware (like routes in the `web` group).

To send a cookie with a request, pass its plain-text value to `cookie(name, value)`. Laravel handles cookie encryption automatically so your handler receives the value whether or not [`EncryptCookies`](cookies.md) runs on that route. On the response, assert decrypted cookie values with `assert_cookie`, removed cookies with `assert_cookie_expired`, or presence with `assert_cookie_present` and `assert_cookie_missing`:

```rust
app.get("/").cookie("theme", "dark").await.assert_see("dark");

app.post("/theme")
    .form([("theme", "dark")])
    .await
    .assert_cookie("theme", "dark");

app.post("/tour/dismiss").await.assert_cookie_expired("tour");
```

<a name="acting-as-a-user"></a>
### Acting as a user

To send a request as a logged-in user, use `acting_as`:

```rust
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_see_their_dashboard(app: Application) -> laravel::Result<()> {
    let user = create!(User {
        name: "Taylor",
        email: "taylor@laravel.com",
        password: "password",
    })
    .await?;

    app.get("/dashboard").acting_as(&user).await.assert_ok();

    Ok(())
}
```

To verify authentication state after a login, registration, or logout request, use `assert_authenticated`, `assert_authenticated_as(&user)`, or `assert_guest`:

```rust
app.post("/login")
    .form([("email", "taylor@laravel.com"), ("password", "password")])
    .await
    .assert_redirect_to("/dashboard")
    .assert_authenticated_as(&user);

app.post("/login")
    .form([("email", "taylor@laravel.com"), ("password", "wrong")])
    .await
    .assert_guest();
```

<a name="following-redirects"></a>
### Following redirects

To test the page that a form redirects to, call `follow_redirects`:

```rust
app.post("/posts")
    .form([("title", "Hello")])
    .follow_redirects()
    .await
    .assert_ok()
    .assert_see("Post created!");
```

The test client follows each redirect with a `GET` and carries the cookies along, so the session and its flashed data reach the final page. It stops at a redirect to another site, such as a payment provider, and returns that redirect for you to check with `assert_redirect_to`.

<a name="redirecting-back"></a>
### Redirecting back

A form that fails validation redirects back to the previous page carrying the validation errors and flashed input. Tell the test client which page the request originated from using `from`, then verify the redirect with `assert_redirect_back_with_errors`:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn sign_ups_need_a_valid_email(app: Application) {
    app.post("/sign-up")
        .from("/sign-up")
        .form([("name", "Taylor"), ("email", "taylor"), ("password", "secret123")])
        .await
        .assert_redirect_back_with_errors(&["email"])
        .assert_session_has_input("email", "taylor")
        .assert_session_missing_input("password");
}
```

`from` sets the request's `Referer` header. `assert_redirect_back` checks only the redirect, and `assert_redirect_back_without_errors` checks that the session has no validation errors too. `assert_session_has_input` checks the old input that the next page reads with `request.old`, and password fields are never flashed.

<a name="available-assertions"></a>
## Available assertions

Every assertion on `TestResponse` borrows and returns the response so you can chain multiple checks together. In addition to the assertions below, dedicated sections cover [cookies and sessions](#cookies-and-sessions), [authentication](#acting-as-a-user), [JSON](#testing-json-apis), [Inertia](#testing-inertia-pages), [views](#testing-views), [head metadata](#testing-head-metadata), and [errors](#testing-errors).

<a name="status-assertions"></a>
### Status assertions

Use `assert_status` with a status code number or `StatusCode`, or call one of the named helpers for common HTTP statuses:

```rust
app.get("/posts").await.assert_ok();
app.post("/api/posts").json(json!({ "title": "Hello" })).await.assert_created();
app.delete("/api/posts/1").await.assert_no_content();
app.get("/missing").await.assert_not_found();
app.get("/custom").await.assert_status(418);
```

| Method | Asserts |
| --- | --- |
| `assert_status(code)` | The exact status code, as a number or `StatusCode` |
| `assert_ok()`, `assert_created()`, `assert_accepted()`, `assert_no_content()` | A `200`, `201`, `202`, or `204` with an empty body |
| `assert_successful()`, `assert_client_error()`, `assert_server_error()` | Any `2xx`, `4xx`, or `5xx` status |
| `assert_bad_request()`, `assert_unauthorized()`, `assert_forbidden()`, `assert_not_found()` | A `400`, `401`, `403`, or `404` |
| `assert_unprocessable()`, `assert_too_many_requests()`, `assert_internal_server_error()` | A `422`, `429`, or `500` |

<a name="redirect-assertions"></a>
### Redirect assertions

Verify redirect responses and their target URLs or routes:

```rust
app.post("/posts")
    .form([("title", "Hello")])
    .await
    .assert_redirect_to_route(posts::index, ());

app.post("/orders")
    .form([("plan", "pro")])
    .await
    .assert_redirect_to_route(orders::show, &order);

app.post("/invitations")
    .form([("email", "abigail@laravel.com")])
    .await
    .assert_redirect_to_signed_route(invitations::accept, &invitation);
```

| Method | Asserts |
| --- | --- |
| `assert_redirect()`, `assert_found()`, `assert_moved_permanently()` | Any redirect, a `302`, or a `301` |
| `assert_redirect_to(path)`, `assert_redirect_contains(text)` | A redirect to the path or URL, or to a URL containing the text |
| `assert_redirect_to_route(handler, params)` | A redirect to the route of a handler |
| `assert_redirect_to_signed_route(handler, params)` | A redirect to a valid [signed URL](urls.md#signed-urls) for the route |
| `assert_redirect_back()`, `assert_redirect_back_with_errors(&[..])`, `assert_redirect_back_without_errors()` | A redirect back to the page the request came [from](#redirecting-back) |

<a name="header-and-download-assertions"></a>
### Header and download assertions

Check response headers or verify that a response initiates a file download:

```rust
app.get("/api/posts")
    .await
    .assert_header("x-request-id", "req_123")
    .assert_header_contains("cache-control", "no-store")
    .assert_header_present("etag")
    .assert_header_missing("x-powered-by");

let response = app.get("/invoices/1/download").await;

response.assert_ok().assert_download("invoice-1.pdf");

assert!(response.bytes().starts_with(b"%PDF-"));
```

| Method | Asserts |
| --- | --- |
| `assert_header(name, value)`, `assert_header_contains(name, text)` | A header's exact value, or a substring of any of its values |
| `assert_header_present(name)`, `assert_header_missing(name)` | That a header is present, or absent |
| `assert_download(name)` | That the response downloads a file with the given filename |

<a name="content-assertions"></a>
### Content assertions

Assert on the text or raw HTML rendered in a response body:

```rust
app.get("/posts")
    .await
    .assert_ok()
    .assert_see("Taylor's Post")
    .assert_dont_see("Draft Post")
    .assert_see_in_order(&["First Post", "Second Post"])
    .assert_see_html("<h1>Posts</h1>");
```

| Method | Asserts |
| --- | --- |
| `assert_see(text)`, `assert_dont_see(text)` | That the body contains the text (or doesn't), matching both plain and HTML-escaped text |
| `assert_see_in_order(&[..])` | That the body contains each string in sequence |
| `assert_see_text(text)`, `assert_dont_see_text(text)` | That the body's text contains the text (or doesn't), ignoring tags, decoding character references, and collapsing whitespace. Since tags are removed first, use `assert_dont_see_html` to assert that markup is absent |
| `assert_see_text_in_order(&[..])` | That the body's text contains each string in sequence |
| `assert_see_html(markup)`, `assert_dont_see_html(markup)` | That the body contains the raw HTML markup verbatim (or doesn't) |

<a name="validation-assertions"></a>
### Validation assertions

Check which fields failed or passed validation. These assertions work for both JSON `422` responses and session-flashed web errors:

```rust
app.post("/sign-up")
    .form([("name", "Taylor"), ("email", "not-an-email")])
    .await
    .assert_invalid(&["email", "password"])
    .assert_valid(&["name"])
    .assert_invalid_messages(&[("email", "valid email")]);

app.post("/settings/password")
    .form([("password", "short")])
    .await
    .assert_invalid_in("password", &["password"]);
```

| Method | Asserts |
| --- | --- |
| `assert_invalid(&[..])`, `assert_valid(&[..])` | That the listed fields have validation errors, or have none |
| `assert_invalid_messages(&[(field, text)])` | That each field has an error message containing the given text |
| `assert_invalid_in(form, &[..])` | That the listed fields have errors in a [named form](validation.md#pages-with-several-forms) |

<a name="inspecting-responses-directly"></a>
### Inspecting responses directly

For custom assertions, inspect the response directly with `status()`, `header(name)`, `cookie(name)`, `bytes()`, `text()`, and `json()`. Use `bytes()` for binary downloads because `text()` replaces invalid UTF-8.

Because each assertion borrows the response, bind it to a variable if you also want to reuse its cookies or print its body while debugging:

```rust
let response = app.get("/posts").await;

response.assert_ok().assert_see("Posts");

println!("{}", response.text());
```

Cargo suppresses output from passing tests unless you pass `-- --nocapture` to `cargo test`.

<a name="testing-json-apis"></a>
## Testing JSON APIs

`assert_json` performs a partial match starting from the root of the response JSON. Mirror the structure down to the fields you care about, and Laravel ignores any extra keys on objects (`id`, `email`, `meta`) as well as extra trailing items in arrays. Array elements are compared in order starting from index `0`.

For example, if `/api/users` returns:

```json
{
    "data": [
        { "id": 1, "name": "Taylor", "email": "taylor@laravel.com" },
        { "id": 2, "name": "Abigail", "email": "abigail@laravel.com" }
    ],
    "meta": { "total": 2 }
}
```

You only need to specify the keys you want to verify:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_are_listed(app: Application) {
    app.get("/api/users")
        .await
        .assert_ok()
        .assert_json(json!({
            "data": [
                { "name": "Taylor" },
                { "name": "Abigail" },
            ],
        }));
}
```

When the assertion fails, the failure message points directly to the first mismatched path (for example, `data.1.name`).

To assert a single value using dot notation, call `assert_json_path`; to check an array's length, use `assert_json_count` or `assert_json_count_at`:

```rust
app.get("/api/users")
    .await
    .assert_json_path("data.0.name", "Taylor")
    .assert_json_count_at("data", 2);
```

To inspect a deserialized value with custom logic, pass a typed closure to `assert_json_path_where`, or verify that a key is absent with `assert_json_missing_path`:

```rust
app.get("/api/users")
    .await
    .assert_json_path_where("meta.total", |total: u64| total >= 2)
    .assert_json_missing_path("data.0.password");
```

When you want to match the entire JSON payload with no extra keys or elements, use `assert_exact_json`, or `assert_similar_json` to ignore array ordering.

Whereas `assert_json` matches from the root of the response, `assert_json_fragment` verifies that a JSON object appears anywhere in the payload (like one item inside an array), and `assert_json_missing` verifies that it does not appear anywhere:

```rust
app.get("/api/users")
    .await
    .assert_json_fragment(json!({ "name": "Taylor", "role": "admin" }))
    .assert_json_missing(json!({ "name": "Jess" }));
```

To verify the keys and nesting of a JSON payload without pinning down exact values, use `assert_json_structure`. Arrays list required keys, objects map keys to nested structures, and `"*"` validates every item in an array:

```rust
app.get("/api/users")
    .await
    .assert_json_structure(json!({
        "data": { "*": ["id", "name", { "team": ["id", "name"] }] },
        "meta": ["total"],
    }));
```

Use `assert_exact_json_structure` if unexpected extra keys should also fail the test.

<a name="fluent-json-assertions"></a>
### Fluent JSON assertions

API responses can accidentally start exposing unintended fields, such as a sensitive attribute added to a model. `assert_json_matches` passes a fluent assertion builder to your closure and fails if any key in the response is left unchecked unless you explicitly opt out with `etc()`:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_are_shown_without_their_password(app: Application) {
    app.get("/api/users/1").await.assert_json_matches(|json| {
        json.equals("id", 1)
            .equals("name", "Taylor")
            .missing("password")
            .scope("team", |team| team.has("id").etc())
    });
}
```

Use `scope` to zoom into a nested object or array (paths inside the closure are relative to that path), `first` to inspect an array's first element, `each` to assert on every element, and `etc()` to allow remaining unchecked keys:

```rust
app.get("/api/users").await.assert_json_matches(|json| {
    json.has_count("data", 2)
        .first("data", |user| user.equals("name", "Taylor").etc())
        .each("data", |user| user.satisfies("id", |id: u64| id > 0).missing("password").etc())
        .etc()
});
```

| Method | Asserts |
| --- | --- |
| `has(path)`, `has_any(&[..])`, `missing(path)` | That a path has a value, that one of the paths does, or that it has none |
| `equals(path, value)` | The value at a path |
| `satisfies(path, check)` | That the value at a path passes your check, read as the closure's argument type |
| `contains(path, item)` | That a list item or object value equals `item` in full |
| `has_count(path, n)`, `has_count_in(path, range)` | How many items a list or object has |
| `scope(path, ..)`, `first(path, ..)`, `each(path, ..)` | The value at a path, a list's first item, or each item, in a closure |
| `etc()` | Nothing: it allows the keys the closure doesn't assert on |

<a name="testing-inertia-pages"></a>
## Testing Inertia pages

To test an [Inertia](inertia.md) page, call `assert_inertia`, then assert on the page's component and props:

```rust
app.get("/users/1")
    .await
    .assert_inertia()
    .component("Users/Show")
    .has("user")
    .equals("user.name", "Taylor")
    .missing("user.password");
```

For the full list of Inertia page assertions and partial reload testing, check out [testing pages](inertia.md#testing-pages) in the Inertia guide.

<a name="testing-views"></a>
## Testing views

A response that rendered a [view](views.md) records the view's name and the template data passed to it:

```rust
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_user_list_shows_each_user(app: Application) -> laravel::Result<()> {
    create!(User { name: "Taylor", email: "taylor@laravel.com", password: "password" }).await?;

    app.get("/users")
        .await
        .assert_view_is("users.index")
        .assert_view_has("users.0.name", "Taylor");

    Ok(())
}
```

<a name="testing-head-metadata"></a>
## Testing head metadata

`assert_head` reads a response's [head metadata](head.md), whether it's an HTML page or an Inertia page:

```rust
app.get("/posts/1")
    .await
    .assert_head()
    .title("Hello World · Laravel")
    .meta("og:title", "Hello World · Laravel")
    .missing("robots");
```

For the full list of `<head>` assertions, check out [testing the head](head.md#testing-the-head) in the head metadata guide.

<a name="testing-errors"></a>
## Testing errors

A response rendered for an [error](errors.md) retains the original error, so you can assert against the error type directly instead of matching HTML output. For example, suppose your checkout handler fails with a custom `PaymentFailed` error. `assert_error` checks the error type, and `assert_error_where` inspects its fields as well:

```rust
app.post("/checkout").await.assert_payment_required().assert_error::<PaymentFailed>();

app.post("/checkout")
    .await
    .assert_error_where(|error: &PaymentFailed| error.reason == "insufficient funds");
```

`assert_reported::<E>()` verifies that an error of type `E` was [reported](errors.md#failures-and-expected-outcomes) (either because it failed the request or because it was passed to [`laravel::report`](errors.md#reporting-and-carrying-on)). Use `assert_not_reported::<E>()` to verify that no error of type `E` was reported, and `assert_nothing_reported()` to assert that no errors were reported at all.

<a name="testing-the-database"></a>
## Testing the database

Tests that create users or place orders need a migrated database isolated from other tests. Laravel gives each test its own database copy and rolls back all writes automatically when the test finishes.

<a name="refreshing-the-database"></a>
### Refreshing the database

To give each test a clean database built from your [migrations](migrations.md), call `refresh_database` in `src/testing.rs` (new applications include it by default). It reads `DATABASE_URL` from your `.env` or `.env.testing` file, or you may point it at a separate test database in `src/testing.rs`:

```rust
use laravel::foundation::ApplicationBuilder;

pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", "postgres://postgres@127.0.0.1/laravel_test")
        .refresh_database()
}
```

Each test borrows a numbered copy of that database (`laravel_test_1`, for example) that no other running test uses, so tests run in parallel. Laravel creates the copies on PostgreSQL and MySQL, so the database user needs permission to create databases.

The copies stay between test runs, so your tests don't wait for the migrations every time. When you change your application's code, including a migration or a schema file, Laravel rebuilds the copies. Changing only your tests doesn't. To rebuild the copies anyway (for example, after editing a file that a migration reads), touch a source file before you run your tests:

```shell
touch src/app.rs && cargo test
```

Each test runs in a transaction that's never committed, so its changes disappear when the test ends. Keep these differences in mind:

- Auto-increment IDs keep counting from one test to the next, because a rollback doesn't reset them. Assert the IDs that your application returns, not fixed ones like `1`.
- Create tables in migrations, not in tests. On MySQL, a statement like `CREATE TABLE` commits the transaction.
- Rows that a test writes aren't visible to other processes, such as a queue worker you started yourself.

If your application has hundreds of migrations, rebuilding the copies can take a while. To build them faster, [squash your migrations](migrations.md#squashing-migrations) into a schema file. Laravel loads the file into each copy, then runs only the migrations you've added since.

To give a test the rows it needs, create them with [`create!`](models.md#creating-models) (shown in [Acting as a user](#acting-as-a-user)) or with [model factories](factories.md).

<a name="seeding-the-database"></a>
### Seeding the database

If a test only needs one or two records, prefer [model factories](factories.md) over a seeder so each test clearly shows the data it relies on:

```rust
let user = User::factory().create().await?;

let posts = Post::factory()
    .for_(Post::user, &user)
    .count(3)
    .create()
    .await?;
```

When a test needs a larger set of fixture data, call `seed` with one of your [seeders](seeding.md). It runs in the test's transaction, so its rows disappear when the test ends:

```rust
use app::seeders;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_archive_lists_every_post(app: Application) -> laravel::Result<()> {
    app.seed(seeders::posts).await;

    app.get("/archive").await.assert_ok().assert_see("Archive");

    Ok(())
}
```

When most of your tests need the same rows (like your roles), seed each test database once instead. Call `seed_once` in `src/testing.rs`:

```rust
pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_database()
        .seed_once(crate::seeders::roles)
}
```

The seeder runs once for each copy of the test database, right after the migrations. Each test rolls back only its own changes, so every test starts with the seeded rows, including tests that count or list rows. Like the migrations, the seeder runs again when you change your application's code.

A test may still call `seed` for the rows it adds on top. Seeders that already ran for the copy don't run again, so a test that seeds `users`, which calls `roles`, doesn't create the roles twice.

To run a seeder before every test of a test application, without keeping its rows between tests, call `seed` on the builder:

```rust
fn app_with_posts() -> Application {
    app::testing::configure().seed(app::seeders::posts).create()
}

#[laravel::test(app = app_with_posts)]
async fn the_archive_paginates(app: Application) {
    app.get("/archive?page=2").await.assert_ok();
}
```

Both `seed` and `seed_once` require [`refresh_database`](#refreshing-the-database) to be enabled on your test application. Because `refresh_database` runs each test against an isolated database copy and rolls back changes automatically, requiring it prevents a test seeder from accidentally writing fixture data into a shared or local development database.

<a name="database-assertions"></a>
### Database assertions

To check what your application wrote, use `assert_database_has` and the other database assertions. Each one reads the table when you await it:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn cancelling_an_import_fails_it(app: Application) {
    app.post("/imports/7/cancel").await.assert_redirect();

    app.assert_database_has("imports", json!({ "id": 7, "status": "failed" })).await;
    app.assert_database_missing("imports", json!({ "id": 7, "failed_at": null })).await;
    app.assert_database_empty("import_chunks").await;
}
```

| Assertion | Asserts |
| --- | --- |
| `assert_database_has(table, columns)` | That a row has all the given column values |
| `assert_database_missing(table, columns)` | That no row has all the given column values |
| `assert_database_count(table, count)` | That the table has exactly `count` rows |
| `assert_database_empty(table)` | That the table has no rows |
| `assert_model_exists(&model)` | That the model's table has a row with the model's key |
| `assert_model_missing(&model)` | That the model's table has no row with the model's key |

`null` matches SQL NULL, and numbers and booleans match however the database stores them. Write dates and times in the database's own text format: PostgreSQL writes a `timestamptz` as `2026-10-23 12:00:00+00`, and MySQL writes a `DATETIME` as `2026-10-23 12:00:00`. When `assert_database_has` fails, it shows the rows that came closest, in that format.

To read a connection other than the default, name it with `connection`: `app.assert_database_count("audits", 1).connection("reporting").await`.

You can also query models directly inside a test and check their fields with standard assertions like `assert_eq!` and `assert!`, which is often cleaner when verifying enums, dates, or computed values:

```rust
let import = Import::find_or_fail(import.id).await?;

assert_eq!(import.status, "failed");
assert!(import.failed_at.is_some());
```

<a name="fakes"></a>
## Fakes

Instead of hitting external APIs, sending real emails, or running external processes in your tests, Laravel provides built-in fakes that intercept calls and record them for assertions. Each fake function returns a guard handle that stays active until dropped, so bind it to a variable (`let mail = mail::fake();`) rather than discarding it with `let _ = ...`.

Check out each subsystem's testing guide for its fake and assertion API:

- [Broadcasting](broadcasting.md#testing) (`broadcast::fake`)
- [Events](events.md#testing-events) (`event::fake`)
- [Feature flags](feature-flags.md#testing) (`feature::fake`)
- [File storage](filesystem.md#testing) (`storage::fake`)
- [HTTP client](http-client.md#testing) (`client::fake`)
- [Mail](mail.md#testing) (`mail::fake`)
- [Notifications](notifications.md#testing) (`notification::fake`)
- [Pauses](tasks.md#testing-pauses) (`task::fake_sleep`)
- [Processes](processes.md#testing) (`process::fake`)
- [Queues](queues.md#testing) (`queue::fake`)
- [SMS](notifications.md#sending-a-text-without-a-notification) (`sms::fake`)

<a name="swapping-services"></a>
## Swapping services

To test code that interacts with an external system, such as a payment gateway, swap the real [service](container.md) in the container for a fake. For example, suppose your checkout handler injects a `Stripe` service:

```rust
use app::services::Stripe;
use laravel::prelude::*;

pub async fn store(stripe: Inject<Stripe>) -> laravel::Result<Redirect> {
    stripe.charge(2_000).await?;

    Ok(Redirect::to("/orders"))
}
```

You can give `Stripe` a `fake` constructor that records charges in memory instead of calling the Stripe API:

```rust
// src/services/stripe.rs
use std::sync::Mutex;

pub struct Stripe {
    mode: Mode,
}

enum Mode {
    Live { api_key: String },
    Fake(Mutex<Vec<u64>>),
}

impl Stripe {
    pub fn fake() -> Self {
        Self { mode: Mode::Fake(Mutex::default()) }
    }

    pub async fn charge(&self, cents: u64) -> laravel::Result<()> {
        match &self.mode {
            Mode::Live { api_key } => {
                // Send the charge request to Stripe...
                Ok(())
            }
            Mode::Fake(charges) => {
                charges.lock().unwrap().push(cents);
                Ok(())
            }
        }
    }

    pub fn assert_charged(&self, cents: u64) {
        let Mode::Fake(charges) = &self.mode else {
            panic!("Stripe is not faked");
        };

        assert!(charges.lock().unwrap().contains(&cents));
    }
}
```

In your test, `app.swap` replaces the service in the container and returns an `Arc<Stripe>` handle for assertions:

```rust
use app::services::Stripe;
use laravel::testing::prelude::*;

#[laravel::test]
async fn checkout_charges_the_customer(app: Application) {
    let stripe = app.swap(Stripe::fake());

    app.post("/checkout").await.assert_redirect();

    stripe.assert_charged(2_000);
}
```

Be sure to swap the service before sending any requests that resolve it.

When your handlers take a [trait contract](container.md#trait-contracts) like `Inject<dyn Geocoder>`, your fake can be a small struct of its own that implements the trait. Keep your own `Arc` of it for your assertions, and swap it in with `swap_as`. This fake geocoder returns fixed coordinates and records each address it's asked about, so the test never calls the real geocoding service:

```rust
use std::sync::{Arc, Mutex};

use app::services::geocoder::{Coordinates, Geocoder};
use async_trait::async_trait;
use laravel::testing::prelude::*;

#[derive(Default)]
struct FakeGeocoder {
    addresses: Mutex<Vec<String>>,
}

#[async_trait]
impl Geocoder for FakeGeocoder {
    async fn locate(&self, address: &str) -> laravel::Result<Coordinates> {
        self.addresses.lock().unwrap().push(address.to_owned());

        Ok(Coordinates { latitude: 41.8781, longitude: -87.6298 })
    }
}

#[laravel::test]
async fn stores_are_found_near_the_address(app: Application) {
    let geocoder = Arc::new(FakeGeocoder::default());

    app.swap_as(Arc::clone(&geocoder) as Arc<dyn Geocoder>);

    app.get("/stores?address=Chicago").await.assert_ok();

    assert_eq!(*geocoder.addresses.lock().unwrap(), ["Chicago"]);
}
```

<a name="time-travel"></a>
## Time travel

To test time-dependent behavior, such as an invitation expiring, advance your application's clock instead of sleeping. For example, suppose invitation links expire after 24 hours:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn invitations_expire_after_a_day(app: Application) {
    let invitation = app.post("/invitations").await;

    let link = invitation.json()["link"].as_str().unwrap().to_owned();

    app.travel(25.hours());

    app.get(&link).await.assert_forbidden();
}
```

`travel` takes a span in any unit (`25.hours()` or `1.month()`, for example). After it travels, the application's time stands still until you call `travel_back`. You may also call these methods:

- `travel_to(time)` travels to a specific time, like a `ZonedDateTime` or a `Timestamp`.
- `freeze_time()` stops time where it is.
- `freeze_second()` stops time at the start of the current second, so a time your test compares with one the database stored to the second matches exactly.
- `travel_back()` returns to the present.

Each test application maintains an isolated clock, so concurrent tests never shift each other's time. Read the current time with [`laravel::now()`](time.md#the-current-time) rather than `ZonedDateTime::now()` or `SystemTime::now()` so tests can control it.

<a name="testing-without-requests"></a>
## Testing without requests

Some code is easier to test by invoking it directly rather than through an HTTP request. Because a test accepting `Application` runs inside the application context, you can call your own functions and resolve [services](container.md) with `app.resolve::<T>()`, returning the same instance your handlers receive. For example, suppose your application registers a `Cart` service with a `count` method:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_cart_starts_empty(app: Application) {
    let cart = app.resolve::<Cart>().await;

    assert_eq!(cart.count(), 0);
}
```

<a name="testing-console-commands"></a>
## Testing console commands

Call `app.command(...)` to execute a [console command](console.md), capture its output, and assert on both the exit status and output streams:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn newsletters_can_be_sent(app: Application) {
    app.command("newsletter:send --queue=high")
        .await
        .assert_successful()
        .assert_error_output_contains("Sent.");
}
```

Status messages like `console.success` write to stderr, so verify them with `assert_error_output_contains`. Verify stdout output (from `line` and tables) with `assert_output_contains`. You may also assert absence with `assert_output_missing`, `assert_error_output_missing`, and `assert_no_output`.

To simulate interactive user input, chain `expects_question`, `expects_confirmation`, or other `expects_` helpers before awaiting the command. To learn more, check out [Testing commands](console.md#testing-commands) in the console guide.

<a name="browser-testing"></a>
## Browser testing

[HTTP tests](#making-requests) check the responses your application sends, but they don't run any of the JavaScript on your pages. To test what your users see and do, like filling in a login form or opening a menu, write a browser test. It opens your application in a real Chrome browser, uses the page as a person would, and checks what the page shows.

For example, this test creates a user, logs in through the form at `/login`, and checks that the user reaches their dashboard:

```rust
use app::models::User;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_can_log_in(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.visit("/login")
        .fill("email", &user.email)
        .fill("password", "password")
        .press("Log in")
        .assert_path_is("/dashboard")
        .assert_see("Welcome back")
        .await;

    Ok(())
}
```

Browser tests take longer to run than HTTP tests, so keep HTTP tests for most of your routes and write browser tests for the pages that depend on JavaScript and for your most important flows (signing up or checking out, for example).

<a name="browser-installation"></a>
### Installation

Browser tests need [Chrome headless shell](https://developer.chrome.com/blog/chrome-headless-shell), a build of Chrome that runs without a window. Install the version that Laravel is tested with:

```shell
npx @puppeteer/browsers@3.3.3 install chrome-headless-shell@159.0.8154.112 --path ~/.laravel/browsers
```

In PowerShell, write `$HOME` instead of `~`. Only this command needs Node. Your tests run without it.

Newer versions of Chrome headless shell work too. If it's missing or too old, your browser tests fail with a message that includes this command.

On Linux, a new machine or container may not have the system libraries that Chrome needs. To install them on Debian or Ubuntu, run the command again as root with `--install-deps`:

```shell
sudo npx @puppeteer/browsers@3.3.3 install chrome-headless-shell@159.0.8154.112 --path ~/.laravel/browsers --install-deps
```

Laravel uses the newest headless shell in `~/.laravel/browsers/chrome-headless-shell`. If yours is installed somewhere else, set the `BROWSER_EXECUTABLE_PATH` environment variable to its path when you run your tests:

```shell
BROWSER_EXECUTABLE_PATH=/opt/chrome-headless-shell/chrome-headless-shell cargo test
```

To start Chrome with more arguments, list them in the `BROWSER_ARGS` environment variable, separated by spaces:

```shell
BROWSER_ARGS="--force-prefers-reduced-motion --force-device-scale-factor=2" cargo test
```

<a name="visiting-pages"></a>
### Visiting pages

To open a page, call `visit` with its path, chain the steps you'd like to run, and await the whole chain. Laravel opens the page in the browser at your `APP_URL` and runs the steps in order:

```rust
app.visit("/").assert_see("Welcome").await;
```

Awaiting the chain returns the page, so you may store it in a variable and continue from where the last step ended:

```rust
let page = app.visit("/").assert_see("Welcome").await;

page.click("About").assert_path_is("/about").await;
```

To go to another URL in the same browser, as if the user had typed it in the address bar, use `navigate`:

```rust
page.navigate("/contact").assert_see("Contact us").await;
```

To run the same steps on several pages, visit each one in a loop. For example, this checks that no page has a broken image, a JavaScript error, or a console message:

```rust
for path in ["/", "/about", "/contact"] {
    app.visit(path).assert_no_smoke().await;
}
```

Each page opens as a new visitor. If one fails, the test stops there, and the failure shows the page's URL.

The browser's requests reach the same application your test runs in. You may create models with factories, use [fakes](#fakes), [swap services](#swapping-services), and [travel through time](#time-travel) as you do in your other tests, and the pages you visit will reflect it. This includes the rows your test creates when you use [`refresh_database`](#refreshing-the-database), even though they're never committed.

Pages see the same settings on every machine: the `UTC` time zone, the `en-US` language, and the light color scheme. A visit may choose its own, along with a [device](#browser-devices), a [location](#browser-location), and more. Make these choices right after `visit`, before the first step.

> [!NOTE]
> Your test answers every request to `APP_URL`, over `http` and `https`, so you don't need to start a server or install a certificate. If your JavaScript contains your application's full URL, use the same host and port in `APP_URL`. Requests to other servers, like Vite or a CDN, reach the real ones.

<a name="browser-domains"></a>
#### Domains and subdomains

Your test also answers on every subdomain of your `APP_URL`, and on the domains of your [domain routes](routing.md#domain-routing). To open one, pass its URL to `visit` or `navigate`. You may leave out the scheme. For example, when your `APP_URL` is `http://app.localhost`, this test opens two tenants' dashboards:

```rust
app.visit("acme.app.localhost/dashboard")
    .assert_host_is("acme.app.localhost")
    .assert_see("Acme")
    .navigate("globex.app.localhost/dashboard")
    .assert_see("Globex")
    .await;
```

To open every path of a visit on another host, choose it with `host`. The visit keeps the scheme and port of your `APP_URL`, and the host may be any that your application should answer on:

```rust
app.visit("/dashboard")
    .host("acme.app.localhost")
    .assert_see("Acme")
    .navigate("/settings")
    .assert_see("Acme's settings")
    .await;
```

Each host has its own cookies, as in production, so a user logged in on one subdomain is a guest on the next. To share the login between your subdomains, set [`SESSION_DOMAIN`](session.md#configuration).

> [!NOTE]
> Browsers limit service workers, the clipboard, the user's location, and some other features to secure pages. They work when your `APP_URL` starts with `https`, or when its host is `localhost` or ends in `.localhost`.

<a name="browser-acting-as-a-user"></a>
#### Acting as a user

Most pages behind a login don't need a test that fills in the login form again. To start a visit as a logged-in user, call `acting_as` right after `visit`:

```rust
let user = User::factory().create().await?;

app.visit("/dashboard")
    .acting_as(&user)
    .assert_see("Welcome back")
    .await;
```

The user stays logged in as the browser moves between the pages of a host. If the test logs out (by pressing your "Log out" button, for example), the next page sees a guest.

<a name="several-people-at-once"></a>
#### Several people at once

Some features involve more than one person, like a chat where a message from one user appears on another user's screen. Each call to `visit` opens a separate browser session, with its own cookies, storage, and tabs, so you may keep a page open for each person:

```rust
let taylor = User::factory().create().await?;
let abigail = User::factory().create().await?;

let taylors_page = app.visit("/chat").acting_as(&taylor).await;
let abigails_page = app.visit("/chat").acting_as(&abigail).await;

taylors_page.fill("body", "Hi Abigail").press("Send").await;
abigails_page.assert_see("Hi Abigail").await;
```

Because a second `visit` is a new person, it doesn't keep the first person's login or cart. To continue as the same person, call `navigate` on the page you already have.

The clipboard is the one thing that visits share, as windows on one computer do. It may still hold what an earlier test copied, so copy something before you paste. When you [watch a test in a window](#failures-and-debugging), it uses your own computer's clipboard.

<a name="browser-cookies"></a>
#### Cookies

To set a cookie before the page opens, like a theme the user chose earlier, pass its plain-text value to `cookie`. Laravel handles cookie encryption for you, so your handler reads the same value:

```rust
app.visit("/").cookie("theme", "dark").assert_see("Dark mode").await;
```

The browser sends the cookie to the host you visit. If your application sets `SESSION_DOMAIN`, the browser sends it to that domain and its subdomains, like the cookies your application sets itself.

<a name="browser-devices"></a>
#### Devices

To visit a page on a phone, a tablet, or a larger screen, pass a `Device` to `on`. The page gets the device's screen size and pixel ratio. On phones and tablets, it also gets touch and the layout of a mobile browser:

```rust
use laravel::testing::Device;

app.visit("/").on(Device::IPhone15).assert_see("Menu").await;
```

You may choose from these devices:

| Device | Screen |
| --- | --- |
| `Device::Desktop` | 1728 × 1117 |
| `Device::Mobile` | 375 × 812 |
| `Device::IPhone15` | 393 × 852 |
| `Device::IPhoneSe` | 375 × 667 |
| `Device::IPadPro` | 1024 × 1366 |
| `Device::IPadMini` | 744 × 1133 |
| `Device::Pixel8` | 412 × 915 |
| `Device::GalaxyS24Ultra` | 412 × 891 |

The browser keeps its own user agent. If your application detects phones by it, choose one with [`user_agent`](#browser-locale) too.

<a name="browser-dark-mode"></a>
#### Dark mode

Pages open in light mode. To visit a page in dark mode, call `in_dark_mode`, and your `prefers-color-scheme: dark` styles apply from the first load:

```rust
app.visit("/").in_dark_mode().assert_see("Switch to light mode").await;
```

The tabs that the visit opens are dark too.

<a name="browser-locale"></a>
#### Language, time zone, and user agent

To see a page as someone in another country does, choose the browser's language with `locale` and its time zone with `timezone`:

```rust
app.visit("/events/1")
    .locale("pt-BR")
    .timezone("America/Sao_Paulo")
    .assert_see("Bem-vindo")
    .await;
```

The browser sends the language in the `Accept-Language` header, and JavaScript formats dates and numbers for it. These methods change only the browser, so your application's own locale and time zone stay the same.

To visit a page as another browser or a bot, pass its user agent to `user_agent`:

```rust
app.visit("/").user_agent("Googlebot/2.1").assert_dont_see("Install our app").await;
```

<a name="browser-location"></a>
#### Location

To test a page that asks for the user's location, like a list of the nearest stores, pass a latitude and a longitude to `geolocation`. The browser shares the position without asking the user:

```rust
app.visit("/stores").geolocation(38.7223, -9.1393).assert_see("Lisbon").await;
```

Without `geolocation`, the browser denies the location, so you may test that case too.

To visit a page as someone in a city does, pass a `City` to `from`. It sets the city's position, time zone, and language:

```rust
use laravel::testing::City;

app.visit("/stores").from(City::Tokyo).assert_see("渋谷").await;
```

You may choose `Amsterdam`, `Berlin`, `Chicago`, `Houston`, `London`, `LosAngeles`, `Miami`, `NewYork`, `Paris`, `SanFrancisco`, `Sydney`, `Tokyo`, or `Toronto`. To change one of the city's settings, set it after `from` (call `locale` for another language, for example).

<a name="finding-elements"></a>
### Finding elements

Steps like `click` and `fill` need to know which element to use. You may name an element by its `id`, its `name`, its text, a test attribute, or a CSS selector:

```rust
page.fill("email", "taylor@laravel.com") // The field with name="email"
    .click("@save")                      // The element with data-test="save"
    .press("Publish")                    // The button labeled "Publish"
    .assert_see_in(".alert", "Saved")    // The element with the "alert" class
    .await;
```

Laravel decides what a string means by checking these rules in order:

1. A string that contains CSS punctuation, like `#total`, `.alert`, or `input[type=email]`, is a CSS selector.
2. A string that starts with `@`, like `@save`, finds elements whose `data-test` or `data-testid` attribute has that name.
3. Any other string finds elements with that `id`. If there are none, Laravel looks for elements with that `name`, and then for elements whose text is exactly that string, with or without its hidden parts. For steps and assertions that use a field, the text of a `<label>` stands for its field, so `fill("Email", "taylor@laravel.com")` fills the field labeled "Email", even if a heading above it says "Email" too. When you also pass a value, as with `radio`, use the group's `name` instead of its text. Attribute assertions check the `<label>` itself.

Text changes more often than the rest of a page, so for an element without an `id` or a `name`, consider adding a `data-test` attribute and finding it with `@`.

When several elements match, a step uses the first one it can: `click`, for example, uses the first one that's visible and enabled. An assertion about a field, like `assert_value`, checks the first visible one, or the first one if they're all hidden. If a button's label also appears elsewhere on the page (in a heading, for example), use `press` instead of `click`, because `press` prefers buttons and links over other elements.

> [!NOTE]
> A tag name on its own, like `h1`, has no CSS punctuation, so Laravel looks for an `id`, a `name`, or text that says "h1". To find the tag, write `:is(h1)` or a longer selector like `main > h1`. Laravel also reads text with CSS punctuation, like `Total: 42`, as a selector, so find that element by its `id` or a `data-test` attribute instead.

<a name="waiting"></a>
### Waiting

Pages often change a moment after the user does something. A cart, for example, updates once its request finishes. You don't need to add a sleep to your test, because each step waits up to 5 seconds for its element to appear, and each assertion waits up to 5 seconds to pass:

```rust
let page = app.visit("/cart").await;

page.click("Add to cart").assert_see_in("#cart", "1 item").await;
page.click("Checkout").assert_path_is("/checkout").await;
```

When a click or a key press takes the browser to another page, Laravel also waits for that page and its scripts before it runs the next step. Steps like `click` and `press` run only once, so a slow page never receives the same click twice.

An assertion that something is missing passes right away, even when a request is about to add it. To check the page after its requests finish, use `wait_for_network_idle` first:

```rust
page.click("Refresh").wait_for_network_idle().assert_dont_see("Failed").await;
```

Assertions outside the page, like `app.assert_database_has` or a fake's `assert_sent`, check once and don't wait. When a click saves with JavaScript, the request may still be running when the click returns, so `assert_not_sent` or `assert_database_missing` could pass too early. First wait for the page to show that the request finished:

```rust
let mail = mail::fake();

page.click("Invite").assert_see("Invitation sent").await;

mail.assert_sent::<Invitation>();
```

<a name="interacting-with-the-page"></a>
### Interacting with the page

You may chain as many steps as a flow needs. This test fills in a form that has a text field, a select box, a checkbox, and a file input, then submits it:

```rust
app.visit("/posts/create")
    .fill("title", "Hello World")
    .select("category", "News")
    .check("featured")
    .attach("cover", "tests/fixtures/cover.png")
    .press("Publish")
    .assert_see("Post created!")
    .await;
```

These steps fill in forms:

| Method | What it does |
| --- | --- |
| `fill(field, value)`, `type_in(field, value)` | Replaces the field's value, including the value of a date, time, color, or range input |
| `type_in_slowly(field, value)` | Types the value one key at a time after the field's current value, for fields that react to each key, like a search box |
| `type_in_every(field, value, delay)` | Types like `type_in_slowly`, with your own delay between the keys, like `250.milliseconds()`, instead of 100 milliseconds |
| `append(field, value)` | Adds to the end of the field's value, and keeps the formatting of a rich text editor |
| `clear(field)` | Empties the field |
| `select(field, option)` | Selects an option by its value or label, or several with a list like `["admin", "editor"]` |
| `check(field)`, `uncheck(field)` | Checks or unchecks a checkbox, or one of a group with a pair like `("roles[]", "admin")` |
| `radio(field, value)` | Selects the radio button with the given value |
| `attach(field, path)` | Chooses a file, relative to your application's base path, or several with a list like `["one.jpg", "two.jpg"]` |
| `submit()` | Clicks the page's first submit button |

Steps that type, along with `value` and `assert_value`, also work on elements with the `contenteditable` attribute, like a rich text editor. The value of one is the text the user sees, with a blank line between paragraphs.

These steps use the mouse and the keyboard:

| Method | What it does |
| --- | --- |
| `click(selector)`, `right_click(selector)` | Clicks the element with the left or right mouse button |
| `middle_click(selector)` | Clicks the element with the middle mouse button, which opens a link in a new tab |
| `double_click(selector)` | Clicks the element twice in a row |
| `click_at(selector, x, y)` | Clicks a position in the element, in pixels from its top left corner, like a point on a map |
| `press(button)` | Clicks a button or link, usually by its label |
| `hover(selector)` | Moves the mouse over the element |
| `drag(from, to)` | Drags one element onto another |
| `keys(selector, keys)` | Focuses the element and presses a key like `"Enter"`, a chord like `"Control+a"`, or several with a list like `["ArrowDown", "Enter"]` |
| `with_key_down(key, steps)` | Holds a key like `"Shift"` while other steps run |

To hold a key during a click, like Shift to select every file between two others, use `with_key_down`:

```rust
app.visit("/files")
    .click("first.txt")
    .with_key_down("Shift", |page| page.click("last.txt"))
    .assert_see("5 files selected")
    .await;
```

On macOS, a click while `"Control"` is held opens the context menu, so the page gets a `contextmenu` event and no `click`.

These steps control the browser:

| Method | What it does |
| --- | --- |
| `navigate(url)` | Opens another URL |
| `back()`, `forward()`, `refresh()` | Moves through the browser's history, or reloads the page. `back` on the first page and `forward` on the last one do nothing |
| `resize(width, height)` | Resizes the page and the tabs that open later |
| `execute(script)` | Runs JavaScript on the page and ignores its value |
| `offline()`, `online()` | Disconnects the visit's tabs and their workers from the network, or connects them again |
| `wait(duration)` | Waits for a length of time, like `2.seconds()` |
| `wait_for_network_idle()` | Waits until the page has sent and received nothing for 500 milliseconds, and fails after 5 seconds |

<a name="dialogs"></a>
#### Dialogs

If your page asks for confirmation with JavaScript's `confirm`, the dialog blocks the page until your test answers it. Use `assert_dialog_opened` to check the dialog's message, then `accept_dialog` to press OK or `dismiss_dialog` to press Cancel:

```rust
app.visit("/posts")
    .press("Delete")
    .assert_dialog_opened("Delete this post?")
    .accept_dialog()
    .assert_see("Post deleted.")
    .await;
```

To answer a `prompt`, which asks the user to type some text, pass the text to `accept_prompt`:

```rust
app.visit("/posts")
    .press("Rename")
    .accept_prompt("New title")
    .assert_see("New title")
    .await;
```

While a dialog is open, any step that needs the page fails right away with a message that names the dialog.

Moving to a field can open a dialog too, because the field that your test leaves may ask to confirm a change. The step ends when the dialog opens, and goes on once your test answers it:

```rust
app.visit("/settings")
    .type_in_slowly("email", "taylor@laravel.com")
    .fill("name", "Taylor")
    .assert_dialog_opened("Change your email address?")
    .accept_dialog()
    .assert_value("name", "Taylor")
    .await;
```

An `alert` closes by itself, so you don't need to answer it, and `assert_dialog_opened` doesn't detect it.

<a name="tabs"></a>
#### Tabs

When a click opens a new tab or window, as a link with `target="_blank"` does, the steps that follow run in the new tab. To return to an earlier tab, call `switch_to_tab` with its position. Tabs count from 0 in the order they opened:

```rust
app.visit("/invoices")
    .click("Print preview")
    .assert_path_is("/invoices/print")
    .assert_tab_count(2)
    .switch_to_tab(0)
    .assert_path_is("/invoices")
    .await;
```

If the new tab closes itself, the next step runs in the tab that the browser returns to, which is usually the one that opened it.

<a name="reading-the-page"></a>
### Reading the page

If no assertion fits what you'd like to check, read a value from the page and use Rust's own assertions. Run and await the steps that lead to the value first, then read it:

```rust
let page = app.visit("/cart").await;

page.click("Add to cart").assert_see_in("#cart", "1 item").await;

let total = page.text("#total").await;

assert_eq!(total, "$20.00");
```

The page has a method for each kind of value:

```rust
let total = page.text("#total").await;
let quantity = page.value("quantity").await;
let link = page.attribute("a.checkout", "href").await; // An `Option<String>`
let url = page.url().await;
let html = page.content().await;
```

`text`, `value`, and `attribute` wait up to 5 seconds for their element to appear. They don't wait for its value to change, which is why the first example asserts that the cart has an item before it reads the total.

To read something only JavaScript can see, like a value in the browser's local storage, use `script`. It converts the script's value into the type you ask for, which may be a `String`, a `bool`, a `Vec<String>`, or your own struct that derives `Deserialize`:

```rust
let theme: String = page.script("localStorage.getItem('theme')").await;
```

When you want a script's effect and not its value, use the `execute` step instead:

```rust
page.execute("window.scrollTo(0, 0)").click("Load more").await;
```

<a name="browser-assertions"></a>
### Browser assertions

You may chain assertions between any other steps. The first one that fails stops the test.

<a name="browser-content-assertions"></a>
#### Content assertions

Check the text, title, and HTML of the page. The `assert_see` and `assert_dont_see` assertions ignore letter case and extra whitespace, while the link, title, and HTML assertions are case-sensitive. `assert_see` finds only visible text, and doesn't look inside fields:

```rust
app.visit("/posts")
    .assert_title("Posts")
    .assert_see("Hello World")
    .assert_dont_see("Draft Post")
    .assert_see_in("#sidebar", "Categories")
    .await;
```

| Method | Asserts |
| --- | --- |
| `assert_see(text)`, `assert_dont_see(text)` | That the page shows the text, or doesn't |
| `assert_see_in(selector, text)`, `assert_dont_see_in(selector, text)` | That an element shows the text, or that no matching element contains it |
| `assert_see_anything_in(selector)`, `assert_see_nothing_in(selector)` | That an element shows some text, or none |
| `assert_see_link(link)`, `assert_dont_see_link(link)` | That the page has a link with the text, or doesn't |
| `assert_title(title)`, `assert_title_contains(text)` | The page's exact title, or a part of it |
| `assert_source_has(code)`, `assert_source_missing(code)` | That the page's HTML contains the code, or doesn't |
| `assert_source_in_has(selector, code)`, `assert_source_in_missing(selector, code)` | That the HTML inside an element contains the code, or doesn't |

<a name="element-assertions"></a>
#### Element assertions

Check which elements are on the page and what attributes they have:

```rust
app.visit("/posts")
    .assert_count(".post", 3)
    .assert_missing("#menu")
    .click("@open-menu")
    .assert_visible("#menu")
    .assert_aria_attribute("@open-menu", "expanded", "true")
    .await;
```

| Method | Asserts |
| --- | --- |
| `assert_visible(selector)`, `assert_missing(selector)` | That an element is visible, or that none is, whether it's hidden or not on the page at all |
| `assert_present(selector)`, `assert_not_present(selector)` | That an element is on the page, even if it's hidden, or that none is |
| `assert_count(selector, count)` | That exactly `count` elements match |
| `assert_focused(selector)`, `assert_not_focused(selector)` | That an element has the focus, or doesn't |
| `assert_no_broken_images()` | That every image on the page loads, including lazy ones out of view |
| `assert_attribute(selector, attribute, value)`, `assert_attribute_missing(selector, attribute)` | An attribute's exact value, or that the element doesn't have the attribute |
| `assert_attribute_contains(selector, attribute, value)`, `assert_attribute_doesnt_contain(selector, attribute, value)` | That an attribute contains the value, or doesn't |
| `assert_aria_attribute(selector, attribute, value)`, `assert_data_attribute(selector, attribute, value)` | The exact value of an `aria-` or `data-` attribute, named without its prefix |

To check something the page keeps only in JavaScript, use `assert_script`, which compares the value of an expression with the one you expect. Numbers compare by value, so `2` equals `2.0`:

```rust
page.assert_script("window.cart.items.length", 2).await;
```

<a name="form-assertions"></a>
#### Form assertions

Check the state of a form's fields and buttons. For example, an edit form should start with the saved values:

```rust
app.visit("/posts/hello-world/edit")
    .assert_value("title", "Hello World")
    .assert_selected("category", "news")
    .assert_checked("featured")
    .assert_button_enabled("Save")
    .await;
```

| Method | Asserts |
| --- | --- |
| `assert_value(field, value)`, `assert_value_is_not(field, value)` | That the field has the value, or doesn't |
| `assert_selected(field, value)`, `assert_not_selected(field, value)` | That a select box has the option with the value selected, or doesn't |
| `assert_checked(field)`, `assert_not_checked(field)`, `assert_indeterminate(field)` | That a checkbox is checked, unchecked, or indeterminate, or one of a group with a pair like `("roles[]", "admin")` |
| `assert_radio_selected(field, value)`, `assert_radio_not_selected(field)` | That the radio button with the value is selected, or that none in the group is. To check that only one isn't, pass a pair like `("size", "large")` |
| `assert_enabled(field)`, `assert_disabled(field)` | That a field is enabled, or disabled |
| `assert_button_enabled(button)`, `assert_button_disabled(button)` | That a button is enabled, or disabled |

<a name="url-assertions"></a>
#### URL assertions

Check where the browser ended up after a link, a form, or a redirect. When part of a path changes from one test to the next, as an ID does, write `*` in its place, or use `assert_route` with the route's handler and parameters:

```rust
page.assert_path_is("/users/*/edit").await;

page.assert_route(users::edit, user.id).await;
```

| Method | Asserts |
| --- | --- |
| `assert_path_is(path)`, `assert_path_is_not(path)` | That the page has the path, or doesn't |
| `assert_path_begins_with(path)`, `assert_path_ends_with(path)`, `assert_path_contains(path)` | A part of the page's path |
| `assert_route(handler, params)` | That the page's path is the path of a handler's route |
| `assert_url_is(url)` | The page's URL, without its query string and fragment |
| `assert_query_string_has(name, value)` | That the query string has the parameter set to the value. When the parameter repeats, any of its values may match |
| `assert_query_string_present(name)`, `assert_query_string_missing(name)` | That the query string has the parameter with any value, or doesn't have it |
| `assert_fragment_is(fragment)`, `assert_fragment_is_not(fragment)`, `assert_fragment_begins_with(fragment)` | The part of the URL after `#` |
| `assert_scheme_is(scheme)`, `assert_host_is(host)`, `assert_port_is(port)` | The URL's scheme, host, or port. Each has an `_is_not` form, like `assert_host_is_not` |

You may use `*` in any `_is` assertion that takes text. The `_is_not` assertions compare the exact value.

Write paths and fragments as readable text, like `/café`. The URL, path, and fragment assertions percent-encode it as browsers do, so it matches `/caf%C3%A9`.

<a name="console-assertions"></a>
#### Console assertions

A page can look right while its JavaScript fails. To catch those errors, end the test with `assert_no_javascript_errors`, which fails if any page of the visit threw an error that nothing caught. Use `assert_no_console_logs` to check that nothing was written to the browser's console either. That includes the browser's own errors, like a script that failed to load:

```rust
app.visit("/")
    .assert_see("Welcome")
    .assert_no_javascript_errors()
    .assert_no_console_logs()
    .await;
```

These two assertions check only what has happened so far and don't wait, so place them after an assertion that waits for the page to finish its work.

To make both checks at once, and to check that every image on the page loads, use `assert_no_smoke`:

```rust
app.visit("/").assert_see("Welcome").assert_no_smoke().await;
```

<a name="failures-and-debugging"></a>
### Failures and debugging

When a step fails, the test's output shows which step it was, why it failed, and what the page looked like at that moment, including the path of a screenshot. For example, if the login test above used the wrong password, it would fail with this output:

```text
the browser step `assert_path_is("/dashboard")` failed: expected the path to be `/dashboard`, but it's `/login`

Page: http://localhost:8000/login (Log in)
Screenshot: /home/taylor/.laravel/browser-tests/screenshots/b3923eb4faf2fecebcc060e63c7e307b/auth--users_can_log_in.png

at tests/auth.rs:12:10
```

The output also includes any messages in the browser's console, any JavaScript errors, and any errors your application reported while it served the page. If a page uses `vite` before you've built your assets, and Vite isn't running, the output names the missing manifest and tells you to run `npm run build`.

Each project keeps its screenshots in its own directory. When you run a test again, Laravel removes the screenshot of its last run as the test opens its first page. When a test fails, Laravel also removes the project's screenshots that are more than a week old, such as those of tests you've since renamed.

When your application fails with a server error, the browser shows the error page your users would see, even if `APP_DEBUG` is on.

If the output isn't enough, you may watch the test run in a browser window. Set `BROWSER_HEADED` to show the window, and `BROWSER_PAUSE_ON_FAILURE` to keep it open after a failure until you press Enter:

```shell
BROWSER_HEADED=true BROWSER_PAUSE_ON_FAILURE=true cargo test users_can_log_in
```

Chrome headless shell can't show a window, so `BROWSER_HEADED` needs the full version of Chrome. To install it, run:

```shell
npx @puppeteer/browsers@3.3.3 install chrome@159.0.8154.112 --path ~/.laravel/browsers
```

> [!WARNING]
> Remember to await every chain. If a test forgets an `.await`, its steps never run, so Laravel fails the test and names the first step that didn't run.

<a name="running-browser-tests"></a>
### Running browser tests

Browser tests run with `cargo test`, alongside your other tests. Laravel runs one browser test at a time for each CPU core, up to 8. To run fewer (on a CI server with little memory, for example), set `BROWSER_MAX_SESSIONS`:

```shell
BROWSER_MAX_SESSIONS=2 cargo test
```

If your pages use `vite`, run `npm run build` before your tests. While `npm run dev` is running, they use Vite's development server instead.

If you'd like `cargo test` to stay fast, or to work on machines without Chrome, you may keep your browser tests out of it. Place them in `tests/browser.rs`, and add a test target with `test = false` to your `Cargo.toml`:

```toml
[[test]]
name = "browser"
path = "tests/browser.rs"
test = false
```

Then run your browser tests by name:

```shell
cargo test --test browser
```

# Error Handling

- [Introduction](#introduction)
- [Returning Errors](#returning-errors)
    - [Adding Context](#adding-context)
    - [Errors With Their Own Status](#errors-with-their-own-status)
- [HTTP Errors](#http-errors)
    - [Aborting When a Condition Holds](#aborting-when-a-condition-holds)
    - [Missing Values](#missing-values)
    - [Status Codes](#status-codes)
    - [Headers](#headers)
- [Invalid Input](#invalid-input)
- [Failures and Expected Outcomes](#failures-and-expected-outcomes)
    - [Reporting and Carrying On](#reporting-and-carrying-on)
- [How Errors Are Rendered](#how-errors-are-rendered)
    - [Debug Mode](#debug-mode)
    - [Error Pages](#error-pages)
    - [Panics](#panics)
- [Customizing the Error Handler](#customizing-the-error-handler)
    - [Reporting Errors](#reporting-errors)
    - [Ignoring Errors by Type](#ignoring-errors-by-type)
    - [Rendering Errors](#rendering-errors)
    - [Adjusting Every Error Response](#adjusting-every-error-response)
    - [Errors From Packages](#errors-from-packages)
- [Inspecting Errors](#inspecting-errors)
- [Testing Errors](#testing-errors)

<a name="introduction"></a>
## Introduction

When you start a new Laravel Omega project, error handling is already configured for you. Failures your handlers return are logged, and every error is rendered as a friendly response: JSON for clients that expect it, and a page for everyone else. You may customize how errors are reported and rendered in `src/app.rs`, with `with_exceptions`.

The `laravel::exceptions::Exceptions` configuration controls how returned errors are reported and rendered. Its name follows Laravel Classic's exception handler; Rust errors remain values returned through `Result`.

<a name="returning-errors"></a>
## Returning Errors

Handlers and middleware that can fail return `laravel::Result`. Errors compatible with `anyhow::Error` convert into Laravel Omega's `Error` with `?`. Unless you give the error a status, it responds with `500 Internal Server Error`:

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    let user = users.find(id).await?;   // a database error becomes a 500

    // ...
}
```

Laravel Omega's `Error` wraps the original error and carries its HTTP status, headers and location. The original error's type and causes are kept, so your logs, your error tracker and the debug page can show exactly what went wrong.

Under the hood, Laravel Omega's `Error` is built on [anyhow](https://docs.rs/anyhow), an error library for Rust applications. So code that returns `anyhow::Result`, whether your own or a library's, converts with `?` too.

<a name="adding-context"></a>
### Adding Context

An error from deep inside your code, such as "No such file or directory", doesn't always say what your application was doing when it happened. Add anyhow to your application with `cargo add anyhow`, and use its `Context` trait to say:

```rust
use anyhow::Context;

let license = tokio::fs::read_to_string(path)
    .await
    .with_context(|| format!("The license at {path} can't be read"))?;
```

The context becomes the error's message, and the original error is listed as its cause, in your logs and on the [debug page](#debug-mode). Context never hides an error's type: an `io::Error` with context is still an `io::Error` to [`status`](#errors-with-their-own-status), [`report`](#reporting-errors) and `is`.

Debug pages automatically attempt to find an application source frame; no `RUST_BACKTRACE` setting is needed. `RUST_BACKTRACE=1` separately enables the original error's backtrace through `Error::backtrace()`.

<a name="errors-with-their-own-status"></a>
### Errors With Their Own Status

Some of your own errors aren't failures, but outcomes with a meaning for the client: a declined payment is a `402`, a conflicting booking a `409`. Give an error type its status once, in `src/app.rs`, and every `?` that returns one responds with it:

```rust
Application::configure()
    .with_exceptions(|exceptions, _| {
        exceptions.status::<PaymentFailed>(402);
    })
```

```rust
pub async fn checkout(stripe: Inject<Stripe>, request: Request) -> laravel::Result<Redirect> {
    stripe.charge(request.parse()?).await?;   // a `PaymentFailed` responds with a `402`

    Ok(Redirect::route(orders::index, ())?)
}
```

To give a single error a status where it happens, wrap it with `Error::new`, which takes a number or a `StatusCode`:

```rust
return Err(laravel::Error::new(409, BookingConflict));
```

<a name="http-errors"></a>
## HTTP Errors

Some errors are simply a way to tell the client something, such as "that page doesn't exist" or "you're not allowed to do that". Like PHP Laravel, Laravel Omega has `abort` for those. It returns from the handler right away, with the status and an optional message:

```rust
laravel::abort!(404);

laravel::abort!(409, "That name is taken.");

laravel::abort!(409, "The name `{name}` is taken.");
```

The message takes the same arguments as `format!`.

The abort helpers return a `laravel::Error` containing a `laravel::HttpError`, which holds the status and optional message. Reporting depends on the status: `abort(500)` is a reported failure, while `abort(404)` is an expected outcome.

`abort!` is shorthand for returning an error built by the `abort` and `abort_with` functions. Use the functions when you need the error as a value, such as to [add headers](#headers) to it, or to turn a missing value into one:

```rust
let user = users.find(id).await?.ok_or_else(|| laravel::abort(404))?;
```

An error built this way does nothing until it's returned: on its own, `laravel::abort(403);` lets the handler carry on, so the compiler warns about it.

<a name="aborting-when-a-condition-holds"></a>
### Aborting When a Condition Holds

`abort_if` and `abort_unless` return an error when the condition holds, or doesn't, so they read naturally with `?`:

```rust
laravel::abort_if(!user.can_edit(&post), 403)?;
laravel::abort_unless(user.is_admin(), 403)?;
```

<a name="missing-values"></a>
### Missing Values

To turn a missing value into an HTTP error, like PHP Laravel's `firstOrFail`, use `or_abort`, from the `OrAbort` trait, which the [prelude](README.md#the-prelude) includes:

```rust
let user = users.find(id).await?.or_abort(404)?;
```

<a name="status-codes"></a>
### Status Codes

Each of these helpers takes the status as a number or a `StatusCode`, so `abort!(404)` and `abort!(StatusCode::NOT_FOUND)` are the same thing.

> [!NOTE]
> A number that isn't an HTTP status code, such as `abort!(42)`, is a mistake in your code, so it panics. `abort_if` and `or_abort` check the status even when they don't abort, so the mistake shows up the first time the code runs, rather than on the rare occasion it aborts.

<a name="headers"></a>
### Headers

Some statuses come with a header that tells the client what to do next: when to retry a `429` or a `503`, or how to authenticate after a `401`. Any error can carry headers, which are sent however it's rendered:

```rust
use laravel::http::header;

return Err(laravel::abort(429).with_header(header::RETRY_AFTER, "60"));
```

<a name="invalid-input"></a>
## Invalid Input

When a request's input isn't valid, the error to return is `InvalidInput`, with a message for each field that's wrong. It responds with a `422 Unprocessable Content`, and to clients that expect JSON, in the same shape as PHP Laravel's validation errors:

```rust
use laravel::validation::InvalidInput;

return Err(InvalidInput::new()
    .with("email", "That email is already invited.")
    .into());
```

```json
{
    "message": "That email is already invited.",
    "errors": {
        "email": ["That email is already invited."]
    }
}
```

[Deserializing input](requests.md#deserializing-input) with `request.parse()` fails with one too, naming the field that didn't fit: a missing `email` is "The email field is required."

<a name="failures-and-expected-outcomes"></a>
## Failures and Expected Outcomes

Laravel Omega treats errors differently depending on what their status says about them:

- **Failures**, errors with a server status such as a `500` or a `503`, mean something went wrong in your application. They're reported, which means logged and passed to your [reporters](#reporting-errors), and their details are hidden from users.
- **Expected outcomes**, errors with a client status such as a `404`, a `403` or invalid input's `422`, mean the request couldn't be fulfilled, through no fault of your application. They aren't reported, and their message is shown, since you wrote it for the user. Errors with any other status that isn't a server's, such as an `abort(304)`, are expected outcomes too.

PHP Laravel draws a similar line by type rather than status: it never reports its HTTP exceptions, not even an `abort(500)`, which Laravel Omega does report, since it's a failure.

Every report says where the error was made: the `?` that converted it, or the call to `abort` that created it. It's in the log line as `location`, and on the [debug page](#debug-mode).

<a name="reporting-and-carrying-on"></a>
### Reporting and Carrying On

Sometimes a failure shouldn't fail the request: a page can still be shown without its recommendations, but someone should know the recommendation service is down. Like PHP Laravel's `report` helper, `laravel::report` reports an error without rendering it, so your code can carry on:

```rust
pub async fn show(product: Product) -> laravel::Result<View> {
    let recommendations = fetch_recommendations(&product).await.unwrap_or_else(|error| {
        laravel::report(error);
        Vec::new()
    });

    Ok(view("products.show", json!({ "product": product, "recommendations": recommendations })))
}
```

It takes any error, and it's reported just as a failed request's error would be: logged with the request's [context](logging.md#adding-context), and passed to your [reporters](#reporting-errors). An expected outcome, such as `laravel::report(abort(404))`, isn't reported, and neither is an error of a type you [ignore](#ignoring-errors-by-type).

<a name="how-errors-are-rendered"></a>
## How Errors Are Rendered

Errors are rendered according to what the client asked for:

- **JSON** goes to requests that [expect it](requests.md#content-negotiation): every request to a route in the `api` group, and other requests that ask for JSON: `{ "message": "Not Found" }`.
- **Pages** go to everyone else: your application's [error page](#error-pages), if it has one, or a simple page with the status and its message.

Unless [debug mode](#debug-mode) is on, a failure's message is shown as "Server Error", so a message meant for your logs never reaches your users.

As in PHP Laravel, an error is rendered where it happens: an error returned by a handler is rendered with the request as the handler got it, with everything its middleware set up, such as the session, so a custom error response can use them. Then every middleware sees the rendered response, like any other, on its way out. Headers a handler returns along with an error, such as `([(header::RETRY_AFTER, "60")], abort(429))`, are kept on the rendered error.

<a name="debug-mode"></a>
### Debug Mode

With `APP_DEBUG=true`, failures render a detailed page instead: the error, its type and where it was made, the errors that caused it, the route and the request. JSON responses gain the error's type, `file` and `line`, as in PHP Laravel, and its causes. Expected outcomes, such as a `404`, render normally even in debug mode, since there's nothing to debug.

The built-in debug page ports Laravel Classic's exception-page layout, adapting to narrow screens and the system's light or dark appearance. Its compiled styles and Rust syntax-highlighting script are bundled in the framework and inlined in the response, so it needs neither your application's asset build nor external requests. Highlighting uses Shiki with light and dark themes; if scripts are blocked, the numbered source and failing-line highlight remain readable without syntax coloring.

The **Application frame** inspector selects the first readable application source frame from a native backtrace captured when an error is converted into an Omega error within a debug-enabled application context. It skips files outside `config.app.base_path`, the framework's source, and the base path's `vendor` and `target` directories. Capture happens only in debug mode, and symbol resolution is deferred until HTML rendering. The heading above the inspector and JSON responses retain the original error-conversion location.

Native traces describe the current thread's stack, not a reconstructed async task history: spawned tasks cannot recover their spawning caller, and optimized builds or missing debug symbols can limit available frames. When no suitable frame is found, the **Caller location** inspector shows the recorded conversion location instead, and for a [panic](#panics), the **Panic location** inspector shows the line that panicked. Relative caller paths resolve against `config.app.base_path`; missing source files show “Source unavailable”. Template failures also show the template's source. Full stack-frame and database-query inspectors are not included yet.

> [!WARNING]
> Never enable debug mode in production. The details it shows are for you, not your users.

<a name="error-pages"></a>
### Error Pages

Without pages of your own, errors render as a simple page with the status and message. As with PHP Laravel's `resources/views/errors`, add a [view](views.md) named for a status, such as `resources/views/errors/404.html`, or for every status of a kind, `errors/4xx.html` and `errors/5xx.html`, and it's used instead, with your layout:

```html
{% extends "layouts.app" %}

{% block content %}
    <h1>{{ status }}</h1>
    <p>{{ message }}</p>
{% endblock %}
```

The view is given the `status`, such as `404`, and the `message`, which is "Server Error" for a failure, so nothing meant for your logs reaches the page. The most specific view is used, and the simple page when there's none, or when the view itself fails to render, so one error never hides another. JSON requests still get JSON, and failures still get the debug page in debug mode.

An [Inertia](inertia.md) application renders errors as a page component of its own instead, so error pages share your application's layout. Return the component's name from your `HandleInertiaRequests` middleware's `error_page` method:

```rust
impl inertia::Middleware for HandleInertiaRequests {
    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
```

The component receives the error's `status` and `message` as props, along with your shared props. The application skeleton includes an `Error` page, ready to make your own.

<a name="panics"></a>
### Panics

If a handler panics, the panic is caught and rendered as a `500` like any other failure, where the handler's errors are, so your middleware, and the error pages they set up (such as [Inertia's](inertia.md#error-pages)), see it as a response. It's [logged](logging.md#errors-and-panics) with the file and line it happened at, and your application carries on serving other requests.

A response that [streams](responses.md#streamed-responses) is read after its status has been sent, so a panic while it's read can't become an error page: it's reported the same way, and the response ends abruptly, so the client can tell it was cut short.

<a name="customizing-the-error-handler"></a>
## Customizing the Error Handler

Error handling is configured in `src/app.rs`, like PHP Laravel's `withExceptions`. The closure receives your application's final configuration too, so it may, for example, report to an error tracker only when one is configured:

```rust
Application::configure()
    .with_exceptions(|exceptions, config| {
        // ...
    })
```

<a name="reporting-errors"></a>
### Reporting Errors

Failures are logged, with their type and causes. To report failures of a type somewhere else too, such as to an error tracker, register a reporter for that type:

```rust
exceptions.report(|error: &PaymentGatewayDown| {
    // Send the error to your error tracker...
});
```

To report every failure, whatever its type, use `report_all`. It receives Laravel Omega's `Error`, which you may [inspect](#inspecting-errors) for its type and causes:

```rust
exceptions.report_all(|error| {
    // Send every failure to your error tracker...
});
```

If your error tracker integrates with `tracing`, as Sentry does, you don't need a reporter at all: every failure is logged at the `error` level, so [adding its layer](logging.md#sentry) is enough.

<a name="ignoring-errors-by-type"></a>
### Ignoring Errors by Type

Some failures are expected, and reporting them would only be noise. Ignore them by type, and they're neither logged nor sent to your reporters:

```rust
exceptions.dont_report::<ClientDisconnected>();
```

<a name="rendering-errors"></a>
### Rendering Errors

To render errors of a type your own way, register a renderer for it. It receives the error, the request and the error's status, and returns any response, or `None` to fall back to the default rendering:

```rust
exceptions.status::<PaymentFailed>(402).render(|error: &PaymentFailed, _request, status| {
    Some((status, format!("Please update your card: {error}")))
});
```

The renderer's response is sent as it is, so give it the status: a response without one is a `200`. It also replaces the default rendering's choice between JSON and a page, so check [`expects_json`](requests.md#content-negotiation) when your renderer serves both, as this one does, rendering an [Inertia page](inertia.md#rendering-an-error-as-a-page) for everyone else:

```rust
exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
    if request.expects_json() {
        return Some((status, Json(json!({ "message": error.to_string(), "code": error.code }))).into_response());
    }

    let page = request.inertia()?.render("Billing/CardDeclined", props! { "code" => error.code });

    Some((status, page).into_response())
});
```

When there are several renderers for a type, the one registered last is tried first, and returning `None` passes the error to the next. So your application's renderers, which are registered after every package's, replace a package's renderer, and can still leave some errors to it.

<a name="adjusting-every-error-response"></a>
### Adjusting Every Error Response

To adjust every rendered error response, use `respond`. It receives the rendered response, the error and the request:

```rust
exceptions.respond(|response, error, request| {
    // Return the response, or a new one...
    response
});
```

<a name="errors-from-packages"></a>
### Errors From Packages

Packages configure their own errors through `app.exceptions()` in their service provider's `register`, using the same `Exceptions` builder as `with_exceptions`. Your application's `with_exceptions` runs after every provider's `register`, so your status mappings and renderers take precedence for the same error type. A renderer returning `None` falls through to earlier renderers. See [Package Development](packages.md#errors).

<a name="inspecting-errors"></a>
## Inspecting Errors

Laravel Omega's `Error` lets you look inside, which is useful in renderers, reporters and tests:

```rust
error.status();                         // its explicit status, or 500; type mappings are resolved when rendered
error.is_http();                        // whether it came from `abort`
error.is::<PaymentFailed>();            // whether it's of a type
error.downcast_ref::<PaymentFailed>();  // the error, as its type
error.chain();                          // the error and the errors that caused it
error.location();                       // where it was made, such as `src/http/handlers/orders.rs:42:31`
```

<a name="testing-errors"></a>
## Testing Errors

In [HTTP tests](testing.md), a response keeps the error it was rendered for, so you can check the error itself rather than the page:

```rust
let response = app.post("/checkout").await;

response.assert_status(402).assert_nothing_reported();
assert!(response.error().is_some_and(|error| error.is::<PaymentFailed>()));

app.get("/reports").await.assert_server_error().assert_reported::<DiskFull>();
```

`assert_reported` sees errors passed to `laravel::report` too, so a test can check that a request [carried on](#reporting-and-carrying-on) after a failure:

```rust
app.get("/products/1")
    .await
    .assert_ok()
    .assert_reported::<RecommendationsUnavailable>();
```

When an assertion fails on a response that was an error, the failure message shows the error and its causes, so you don't have to read through the error page to find them.

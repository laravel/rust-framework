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

When you start a new Laravel Omega project, error handling is already configured for you. Failures are logged, and every error is rendered as a friendly response: JSON for clients that expect it, and a page for everyone else.

You may customize how errors are reported and rendered in `src/app.rs`, with `with_exceptions`. The name follows Laravel Classic's exception handler, but in Rust, errors are plain values returned through `Result`.

<a name="returning-errors"></a>
## Returning Errors

Handlers and middleware that can fail return `laravel::Result`. Laravel Omega's `Error` is built on [anyhow](https://docs.rs/anyhow), so almost any error, including an `anyhow::Result` from a library, converts with `?`. Unless you give the error a status, it responds with `500 Internal Server Error`:

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    let user = users.find(id).await?;   // a database error becomes a 500

    // ...
}
```

The `Error` keeps the original error's type and causes, along with its HTTP status, headers and where it was created, so your logs, error tracker and debug page can all show what went wrong.

<a name="adding-context"></a>
### Adding Context

An error such as "No such file or directory" doesn't say what your application was doing when it happened. To explain, add anyhow to your application with `cargo add anyhow` and use its `Context` trait:

```rust
use anyhow::Context;

let license = tokio::fs::read_to_string(path)
    .await
    .with_context(|| format!("The license at {path} can't be read"))?;
```

The context becomes the error's message, and the original error is listed as its cause. Context never hides an error's type: an `io::Error` with context is still an `io::Error` to [`status`](#errors-with-their-own-status), [`report`](#reporting-errors) and `is`.

The [debug page](#debug-mode) finds the line of your own code where an error came from without any setup. `RUST_BACKTRACE=1` additionally captures the original error's backtrace, which you can read with `Error::backtrace()`.

<a name="errors-with-their-own-status"></a>
### Errors With Their Own Status

Some of your errors aren't really failures, but outcomes the client should know about: a declined payment is a `402`, a conflicting booking a `409`. Give the error type its status once, in `src/app.rs`, and every `?` that returns one responds with it:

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

To give a single error a status on the spot, wrap it with `Error::new`, which takes a number or a `StatusCode`:

```rust
return Err(laravel::Error::new(409, BookingConflict));
```

<a name="http-errors"></a>
## HTTP Errors

Some errors are simply a way to tell the client "that page doesn't exist" or "you're not allowed to do that". For those, Laravel Omega has `abort`, which returns from the handler right away with a status and an optional message:

```rust
laravel::abort!(404);

laravel::abort!(409, "That name is taken.");

laravel::abort!(409, "The name `{name}` is taken.");
```

The message takes the same arguments as `format!`. Whether the error is reported depends on its status: `abort!(500)` is a [failure](#failures-and-expected-outcomes), while `abort!(404)` isn't.

`abort!` is shorthand for returning an error built by the `abort` and `abort_with` functions, which give you a `laravel::Error` holding a `laravel::HttpError`. Use the functions when you need the error as a value, such as to [add headers](#headers) to it, or to turn a missing value into one:

```rust
let user = users.find(id).await?.ok_or_else(|| laravel::abort(404))?;
```

An error built this way does nothing until it's returned. On its own, `laravel::abort(403);` lets the handler carry on, and the compiler warns about it.

<a name="aborting-when-a-condition-holds"></a>
### Aborting When a Condition Holds

`abort_if` and `abort_unless` return an error when a condition is, or isn't, true, and read naturally with `?`:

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

Each of these helpers takes the status as a number or a `StatusCode`, so `abort!(404)` and `abort!(StatusCode::NOT_FOUND)` are the same.

> [!NOTE]
> A number that isn't an HTTP status code, such as `abort!(42)`, is a bug, so it panics. `abort_if` and `or_abort` check the status even when they don't abort, so you'll find the mistake the first time the code runs.

<a name="headers"></a>
### Headers

Some statuses come with a header telling the client what to do next, such as when to retry after a `429`. Any error can carry headers, which are sent however it's rendered:

```rust
use laravel::http::header;

return Err(laravel::abort(429).with_header(header::RETRY_AFTER, "60"));
```

<a name="invalid-input"></a>
## Invalid Input

When a request's input isn't valid, return `InvalidInput` with a message for each field that's wrong. It responds with a `422 Unprocessable Content`, and JSON clients get the same shape as PHP Laravel's validation errors:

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

[Deserializing input](requests.md#deserializing-input) with `request.parse()` fails the same way, naming the field that didn't fit, such as "The email field is required."

<a name="failures-and-expected-outcomes"></a>
## Failures and Expected Outcomes

Laravel Omega treats an error according to its status:

- **Failures** have a server status, such as `500` or `503`, and mean something went wrong in your application. They're reported, meaning logged and passed to your [reporters](#reporting-errors), and their details are hidden from users.
- **Expected outcomes** have any other status, usually a client status such as `404`, `403` or invalid input's `422`, and mean the request couldn't be fulfilled through no fault of your application. They aren't reported, and their message is shown, since you wrote it for the user. An `abort(304)` is an expected outcome too.

Unlike PHP Laravel, which never reports its HTTP exceptions, Laravel Omega does report `abort(500)`, since it's a failure.

Every report includes the error's `location`: the `?` that converted it, or the `abort` that created it.

<a name="reporting-and-carrying-on"></a>
### Reporting and Carrying On

Sometimes a failure shouldn't fail the whole request. A product page can still be shown without its recommendations, but someone should know the recommendation service is down. The `laravel::report` helper reports an error without rendering it, so your code can carry on:

```rust
pub async fn show(product: Product) -> laravel::Result<View> {
    let recommendations = fetch_recommendations(&product).await.unwrap_or_else(|error| {
        laravel::report(error);
        Vec::new()
    });

    Ok(view("products.show", json!({ "product": product, "recommendations": recommendations })))
}
```

The error is reported just like a failed request's: logged with the request's [context](logging.md#adding-context) and passed to your [reporters](#reporting-errors). Expected outcomes, such as `laravel::report(abort(404))`, and [ignored](#ignoring-errors-by-type) types aren't reported.

<a name="how-errors-are-rendered"></a>
## How Errors Are Rendered

Errors are rendered according to what the client asked for:

- **JSON**, such as `{ "message": "Not Found" }`, goes to requests that [expect it](requests.md#content-negotiation), including every request to a route in the `api` group.
- **Pages** go to everyone else: your application's [error page](#error-pages), if it has one, or a simple page with the status and its message.

Unless [debug mode](#debug-mode) is on, a failure's message is shown as "Server Error", so a message meant for your logs never reaches your users.

An error is rendered where it happens, with the request as the handler got it, so a custom error response can use what its middleware set up, such as the session. Then the rendered response travels back out through your middleware like any other. Headers a handler returns alongside an error, such as `([(header::RETRY_AFTER, "60")], abort(429))`, are kept.

<a name="debug-mode"></a>
### Debug Mode

With `APP_DEBUG=true`, failures render a detailed page instead, modeled on Laravel Classic's: the error, its type and where it was made, the errors that caused it, the route and the request. JSON responses gain the error's type, `file`, `line` and causes. Expected outcomes, such as a `404`, render normally even in debug mode, since there's nothing to debug.

The page is self-contained, so it works without your application's asset build or any external requests, and it follows your system's light or dark appearance.

Its **Application frame** inspector shows the first line of your own code in the error's stack trace, highlighted in a source excerpt. Framework code and your `vendor` and `target` directories are skipped. The page's heading and JSON responses still point to where the error was converted with `?`. Template failures also show the template's source.

> [!NOTE]
> The stack trace is the current thread's, so an error in a spawned task can't point back to the code that spawned it, and release builds without debug symbols may have no frames to show. When no frame of your own is found, the page shows the **Caller location**, where the error was converted, or for a [panic](#panics), the **Panic location**. Files that aren't on disk show "Source unavailable".

> [!WARNING]
> Never enable debug mode in production. The details it shows are for you, not your users.

<a name="error-pages"></a>
### Error Pages

To give errors your application's look, add a [view](views.md) named for a status, such as `resources/views/errors/404.html`, or for a whole class of statuses, `errors/4xx.html` and `errors/5xx.html`:

```html
{% extends "layouts.app" %}

{% block content %}
    <h1>{{ status }}</h1>
    <p>{{ message }}</p>
{% endblock %}
```

The view receives the `status` and the `message`, which is "Server Error" for a failure. The most specific view wins. If none matches, or the view itself fails to render, the simple built-in page is used instead. JSON requests still get JSON, and failures still get the debug page in debug mode.

An [Inertia](inertia.md) application can render errors as a page component instead. Return the component's name from your `HandleInertiaRequests` middleware's `error_page` method:

```rust
impl inertia::Middleware for HandleInertiaRequests {
    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
```

The component receives the error's `status` and `message` as props, along with your shared props. The application skeleton includes an `Error` page, ready for you to customize.

<a name="panics"></a>
### Panics

If a handler panics, the panic is caught and rendered as a `500`, just like a returned failure, so your middleware and error pages (such as [Inertia's](inertia.md#error-pages)) still apply. It's [logged](logging.md#errors-and-panics) with the file and line where it happened, and your application carries on serving other requests.

A response that [streams](responses.md#streamed-responses) is read after its status has been sent, so a panic while it's read can't become an error page: it's reported the same way, and the response ends abruptly, so the client can tell it was cut short.

<a name="customizing-the-error-handler"></a>
## Customizing the Error Handler

Error handling is configured in `src/app.rs`, much like PHP Laravel's `withExceptions`. The closure also receives your application's configuration, so you may, for example, report to an error tracker only when one is configured:

```rust
Application::configure()
    .with_exceptions(|exceptions, config| {
        // ...
    })
```

<a name="reporting-errors"></a>
### Reporting Errors

Failures are logged with their type and causes. To also send failures of a given type somewhere else, such as an error tracker, register a reporter for that type:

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

If your error tracker integrates with `tracing`, as Sentry does, you don't need a reporter at all. Every failure is logged at the `error` level, so [adding its layer](logging.md#sentry) is enough.

<a name="ignoring-errors-by-type"></a>
### Ignoring Errors by Type

Some failures are routine, and reporting them would only be noise. Ignore them by type, and they're neither logged nor sent to your reporters:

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

The renderer's response is sent as it is, so remember to include the status, or it will be a `200`. Your renderer also decides between JSON and a page, so check [`expects_json`](requests.md#content-negotiation) if it serves both. This one renders an [Inertia page](inertia.md#rendering-an-error-as-a-page) for browsers:

```rust
exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
    if request.expects_json() {
        return Some((status, Json(json!({ "message": error.to_string(), "code": error.code }))).into_response());
    }

    let page = request.inertia()?.render("Billing/CardDeclined", props! { "code" => error.code });

    Some((status, page).into_response())
});
```

When a type has several renderers, the one registered last is tried first, and returning `None` passes the error to the next. Since your application's renderers are registered after every package's, they take precedence, and can still leave some errors to the package.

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

Packages configure their own errors through `app.exceptions()` in their service provider's `register` method, using the same `Exceptions` builder as `with_exceptions`. Your application's `with_exceptions` runs after every provider's `register`, so your status mappings and renderers win for the same error type. A renderer returning `None` falls through to earlier ones. See [Package Development](packages.md#errors).

<a name="inspecting-errors"></a>
## Inspecting Errors

In renderers, reporters and tests, you can look inside an `Error`:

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

In [HTTP tests](testing.md), a response keeps the error it was rendered from, so you can check the error itself rather than the page:

```rust
let response = app.post("/checkout").await;

response.assert_status(402).assert_nothing_reported();
assert!(response.error().is_some_and(|error| error.is::<PaymentFailed>()));

app.get("/reports").await.assert_server_error().assert_reported::<DiskFull>();
```

`assert_reported` also sees errors passed to `laravel::report`, so you can check that a request [carried on](#reporting-and-carrying-on) after a failure:

```rust
app.get("/products/1")
    .await
    .assert_ok()
    .assert_reported::<RecommendationsUnavailable>();
```

When an assertion fails on an error response, the failure message shows the error and its causes, so you don't have to dig through the error page.

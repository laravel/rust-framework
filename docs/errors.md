# Error handling

- [Introduction](#introduction)
- [Returning errors](#returning-errors)
    - [Defining your own errors](#defining-your-own-errors)
    - [Adding context](#adding-context)
    - [Errors with their own status](#errors-with-their-own-status)
- [HTTP errors](#http-errors)
    - [Aborting when a condition holds](#aborting-when-a-condition-holds)
    - [Missing values](#missing-values)
    - [Status codes](#status-codes)
    - [Headers](#headers)
- [Invalid input](#invalid-input)
- [Failures and expected outcomes](#failures-and-expected-outcomes)
    - [Reporting and carrying on](#reporting-and-carrying-on)
- [How errors are rendered](#how-errors-are-rendered)
    - [Debug mode](#debug-mode)
    - [Error pages](#error-pages)
    - [Panics](#panics)
- [Customizing the error handler](#customizing-the-error-handler)
    - [Reporting errors](#reporting-errors)
    - [Ignoring errors by type](#ignoring-errors-by-type)
    - [Keeping input out of old input](#keeping-input-out-of-old-input)
    - [Rendering errors](#rendering-errors)
    - [Adjusting every error response](#adjusting-every-error-response)
    - [Errors from packages](#errors-from-packages)
- [Inspecting errors](#inspecting-errors)
- [Testing errors](#testing-errors)

<a name="introduction"></a>
## Introduction

When you start a new Laravel Omega project, error handling is already set up for you. Laravel Omega logs failures and renders every error as a response: JSON for clients that expect it, and a page for everyone else.

You can customize how errors are reported and rendered in `src/app.rs`, with `with_exceptions`. Errors are plain values returned through `Result`.

<a name="returning-errors"></a>
## Returning errors

Handlers and middleware that can fail return `laravel::Result`. Laravel Omega's `Error` builds on [anyhow](https://docs.rs/anyhow), so almost any error, including an `anyhow::Result` from a library, converts with `?`. Unless you give the error a status, it responds with `500 Internal Server Error`:

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    let user = users.find(id).await?;   // a database error becomes a 500

    // ...
}
```

The `Error` keeps the original error's type and causes, along with its HTTP status, its headers, and the location where it was created. Your logs, your error tracker, and the debug page can all show what went wrong.

<a name="defining-your-own-errors"></a>
### Defining your own errors

An error type is a struct or an enum that implements the standard library's `std::error::Error` trait, which requires `Debug` and `Display`. `Display` writes the error's message. Most Rust projects implement both with the [thiserror](https://docs.rs/thiserror) crate, and these docs do too. New applications already depend on thiserror. In a package or another crate, add it with `cargo add thiserror`:

```rust
#[derive(Debug, thiserror::Error)]
#[error("This time slot is already booked")]
pub struct BookingConflict;
```

`#[derive(thiserror::Error)]` implements `std::error::Error`, and `#[error("...")]` is the message. The message can show the error's fields, by name or by position:

```rust
#[derive(Debug, thiserror::Error)]
pub enum PaymentError {
    #[error("The card was declined: {reason}")]
    Declined { reason: String },

    #[error("The amount {0} is below the minimum")]
    BelowMinimum(u64),

    #[error("The payment provider couldn't be reached")]
    Network(#[from] reqwest::Error),
}
```

Use an enum when an operation can fail in more than one way, with one variant for each. `#[from]` on a field implements `From`, so `?` turns a `reqwest::Error` into `PaymentError::Network`. The `reqwest::Error` becomes the cause. A function that returns `Result<T, PaymentError>` can use `?` on both kinds of error.

You don't need thiserror. Implementing `Display` and `std::error::Error` yourself gives the same type:

```rust
#[derive(Debug)]
pub struct BookingConflict;

impl std::fmt::Display for BookingConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This time slot is already booked")
    }
}

impl std::error::Error for BookingConflict {}
```

<a name="adding-context"></a>
### Adding context

An error such as "No such file or directory" doesn't say what your application was doing when it happened. To explain, add anyhow to your application with `cargo add anyhow` and use its `Context` trait:

```rust
use anyhow::Context;

let license = tokio::fs::read_to_string(path)
    .await
    .with_context(|| format!("The license at {path} can't be read"))?;
```

The context becomes the error's message, and the original error becomes its cause. Context never hides an error's type. An `io::Error` with context is still an `io::Error` to [`status`](#errors-with-their-own-status), [`report`](#reporting-errors), and `is`.

The [debug page](#debug-mode) finds the line of your own code where an error came from, without any setup. `RUST_BACKTRACE=1` also captures the original error's backtrace, which you can read with `Error::backtrace()`.

<a name="errors-with-their-own-status"></a>
### Errors with their own status

Some errors are outcomes the client should know about. A declined payment is a `402`, and a conflicting booking is a `409`. Derive `Status` on the error type and give it a `#[status(..)]`. Every `?` that returns the error then responds with that status:

```rust
use laravel::exceptions::Status;

#[derive(Debug, thiserror::Error, Status)]
#[error("This time slot is already booked")]
#[status(409)]
pub struct BookingConflict;
```

```rust
pub async fn store(bookings: Inject<Bookings>, request: Request) -> laravel::Result<Redirect> {
    bookings.create(request.parse()?).await?;   // a `BookingConflict` responds with a `409`

    Ok(Redirect::route(bookings::index, ()))
}
```

On an enum, give each variant its own status. A `#[status(..)]` on the enum itself applies to the variants that don't have one. A variant with no status at all is a `500`:

```rust
#[derive(Debug, thiserror::Error, Status)]
pub enum PaymentError {
    #[error("The card was declined: {reason}")]
    #[status(402)]
    Declined { reason: String },

    #[error("The amount {0} is below the minimum")]
    #[status(422)]
    BelowMinimum(u64),

    #[error("The payment provider couldn't be reached")]
    Network(#[from] reqwest::Error),   // a 500
}
```

The status is a number, such as `402`, or a `StatusCode`, such as `StatusCode::PAYMENT_REQUIRED`. A number that isn't a status code fails to compile. `Status` works on error types written with or without thiserror, but not on generic types.

To give a status to an error type from another crate, such as `sqlx::Error`, map the type in `src/app.rs`. A mapping in `with_exceptions` also overrides a derived status, so you can change the status of a package's error:

```rust
Application::configure()
    .with_exceptions(|exceptions, _| {
        exceptions.status::<sqlx::Error>(503);
    })
```

To give a single error a status where you return it, wrap it with `Error::new`, which takes a number or a `StatusCode`:

```rust
return Err(laravel::Error::new(409, BookingConflict));
```

<a name="http-errors"></a>
## HTTP errors

Some errors exist to tell the client "that page doesn't exist" or "you're not allowed to do that". For those, Laravel Omega has `abort`, which returns from the handler right away with a status and an optional message:

```rust
laravel::abort!(404);

laravel::abort!(409, "That name is taken.");

laravel::abort!(409, "The name `{name}` is taken.");
```

The message takes the same arguments as `format!`. Whether Laravel Omega reports the error depends on its status. `abort!(500)` is a [failure](#failures-and-expected-outcomes), and `abort!(404)` isn't.

`abort!` is shorthand for returning an error built by the `abort` and `abort_with` functions, which give you a `laravel::Error` holding a `laravel::HttpError`. Use the functions when you need the error as a value, such as to [add headers](#headers) to it or to turn a missing value into an error:

```rust
let user = users.find(id).await?.ok_or_else(|| laravel::abort(404))?;
```

An error built this way does nothing until you return it. On its own, `laravel::abort(403);` lets the handler carry on, and the compiler warns about it.

<a name="aborting-when-a-condition-holds"></a>
### Aborting when a condition holds

`abort_if` returns an error when a condition is true, and `abort_unless` returns one when it isn't. Both read naturally with `?`:

```rust
laravel::abort_if(!user.can_edit(&post), 403)?;
laravel::abort_unless(user.is_admin(), 403)?;
```

<a name="missing-values"></a>
### Missing values

To turn a missing value into an HTTP error, use `or_abort` from the `OrAbort` trait, which the [prelude](README.md#the-prelude) includes:

```rust
let user = users.find(id).await?.or_abort(404)?;
```

<a name="status-codes"></a>
### Status codes

Each of these helpers takes the status as a number or a `StatusCode`, so `abort!(404)` and `abort!(StatusCode::NOT_FOUND)` are the same.

> [!NOTE]
> A number that isn't an HTTP status code, such as `abort!(42)`, is a bug, so it panics. `abort_if` and `or_abort` check the status even when they don't abort, so you'll find the mistake the first time the code runs.

<a name="headers"></a>
### Headers

Some statuses come with a header that tells the client what to do next, such as when to retry after a `429`. Any error can carry headers, and Laravel Omega sends them however the error is rendered:

```rust
use laravel::http::header;

return Err(laravel::abort(429).with_header(header::RETRY_AFTER, "60"));
```

<a name="invalid-input"></a>
## Invalid input

When a request's input isn't valid, return `InvalidInput` with a message for each field that's wrong. The `invalid!` macro builds one and returns it. It's handled as a failed [validation](validation.md#errors-and-old-input) is: a browser form with a session redirects back with the errors and its old input, and other requests get a `422 Unprocessable Content`. JSON clients get a `message` and an `errors` object that lists each field's messages:

```rust
use laravel::validation::invalid;

invalid!(email => "That email is already invited.");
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
## Failures and expected outcomes

Laravel Omega treats an error according to its status:

- **Failures.** A failure has a server status, such as `500` or `503`, and means something went wrong in your application. Laravel Omega reports it, which means it logs the failure and passes it to your [reporters](#reporting-errors), and hides its details from users.
- **Expected outcomes.** An expected outcome has any other status, usually a client status such as `404`, `403`, or invalid input's `422`. It means the request couldn't be fulfilled through no fault of your application. Laravel Omega doesn't report it and shows its message, because you wrote that message for the user. An `abort(304)` is an expected outcome too.

Laravel Omega reports `abort(500)` too, because it's a failure.

Every report includes the error's `location`, which is the `?` that converted it or the `abort` that created it.

<a name="reporting-and-carrying-on"></a>
### Reporting and carrying on

Sometimes a failure shouldn't fail the whole request. A product page can still render without its recommendations, but someone should know the recommendation service is down. The `laravel::report` helper reports an error without rendering it, so your code can carry on:

```rust
pub async fn show(product: Product) -> laravel::Result<View> {
    let recommendations = fetch_recommendations(&product).await.unwrap_or_else(|error| {
        laravel::report(error);
        Vec::new()
    });

    Ok(view("products.show", json!({ "product": product, "recommendations": recommendations })))
}
```

Laravel Omega reports the error the same way as a failed request's error. It logs the error with the request's [context](logging.md#adding-context) and passes it to your [reporters](#reporting-errors). Expected outcomes, such as `laravel::report(abort(404))`, and [ignored](#ignoring-errors-by-type) types aren't reported.

<a name="how-errors-are-rendered"></a>
## How errors are rendered

Laravel Omega renders an error according to what the client asked for:

- **JSON.** Requests that [expect JSON](requests.md#content-negotiation) get a body such as `{ "message": "Not Found" }`. Every request to a route in the `api` group gets JSON.
- **Pages.** Every other request gets your application's [error page](#error-pages), if it has one, or a plain page with the status and its message.

Unless [debug mode](#debug-mode) is on, a failure's message shows as "Server Error", so a message meant for your logs never reaches your users.

Laravel Omega renders an error where it happens, with the request as the handler received it, so a custom error response can use what the middleware set up, such as the session. The rendered response then passes back out through your middleware like any other response. Headers that a handler returns alongside an error, such as `([(header::RETRY_AFTER, "60")], abort(429))`, stay on the response.

<a name="debug-mode"></a>
### Debug mode

With `APP_DEBUG=true`, failures render a detailed page instead. The page shows the error, its type and where it was made, the errors that caused it, the route, and the request. JSON responses gain the error's type, `file`, `line`, and causes. Expected outcomes, such as a `404`, render normally even in debug mode, because there's nothing to debug.

The page is self-contained, so it works without your application's asset build or any external requests. It follows your system's light or dark appearance.

Its **Application frame** inspector shows the first line of your own code in the error's stack trace, highlighted in a source excerpt. The inspector skips framework code and your `vendor` and `target` directories. The page's heading and JSON responses still point to where the error was converted with `?`. Template failures also show the template's source.

Missing views point to the `view(..)` call, or to `route.view(..)` for a view route. When a handler requests an unregistered service through `Inject<T>`, the error points to the route registration because the handler never ran. These locations appear in the page's source excerpt, JSON responses, and logs. A failure inside a registered service's factory keeps its original location.

An unregistered service requested with `laravel::resolve::<T>()` points to that call. An undefined database connection points to the connection lookup call. These locations also appear in JSON responses and logs.

> [!NOTE]
> The stack trace is the current thread's, so an error in a spawned task can't point back to the code that spawned it. Release builds without debug symbols may have no frames to show. When the inspector finds no frame of your own, the page shows the **Caller location**, where the error was converted, or for a [panic](#panics), the **Panic location**. Files that aren't on disk show "Source unavailable".

> [!WARNING]
> Never enable debug mode in production. The details it shows are for you, not your users.

<a name="error-pages"></a>
### Error pages

To give errors your application's look, add a [view](views.md) named for a status, such as `resources/views/errors/404.html`, or for a whole class of statuses, such as `errors/4xx.html` and `errors/5xx.html`:

```html
{% extends "layouts.app" %}

{% block content %}
    <h1>{{ status }}</h1>
    <p>{{ message }}</p>
{% endblock %}
```

The view receives the `status` and the `message`, which is "Server Error" for a failure. The most specific view wins. If no view matches, or the view itself fails to render, Laravel Omega uses the plain built-in page instead. JSON requests still get JSON, and failures still get the debug page in debug mode.

An [Inertia](inertia.md) application can render errors as a page component instead. Return the component's name from your `HandleInertiaRequests` middleware's `error_page` method:

```rust
impl inertia::Middleware for HandleInertiaRequests {
    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
```

The component receives the error's `status` and `message` as props, along with your shared props. The application skeleton includes an `Error` page that you can customize.

<a name="panics"></a>
### Panics

If a handler panics, Laravel Omega catches the panic and renders it as a `500`, the same as a returned failure, so your middleware and error pages, such as [Inertia's](inertia.md#error-pages), still apply. The panic is [logged](logging.md#errors-and-panics) with the file and line where it happened, and your application carries on serving other requests.

A panic in one of your error renderers or pages is caught too, but it can't be rendered through them again. Laravel Omega reports it and answers with a built-in `500`: in debug mode, always JSON with the panic message, so you can see what went wrong whatever the request accepts; otherwise a plain "Server Error" page or JSON body.

Laravel Omega reads a [streamed response](responses.md#streamed-responses) after sending its status, so a panic during that read can't become an error page. Laravel Omega reports the panic the same way and ends the response abruptly, so the client can tell it was cut short.

<a name="customizing-the-error-handler"></a>
## Customizing the error handler

You configure error handling in `src/app.rs` with `with_exceptions`. The closure also receives your application's configuration, so you can, for example, report to an error tracker only when one is configured:

```rust
Application::configure()
    .with_exceptions(|exceptions, config| {
        // ...
    })
```

<a name="reporting-errors"></a>
### Reporting errors

Laravel Omega logs failures with their type and causes. To also send failures of a given type somewhere else, such as an error tracker, register a reporter for that type:

```rust
exceptions.report(|error: &PaymentGatewayDown| {
    // Send the error to your error tracker...
});
```

To report every failure, whatever its type, use `report_all`. It receives Laravel Omega's `Error`, which you can [inspect](#inspecting-errors) for its type and causes:

```rust
exceptions.report_all(|error| {
    // Send every failure to your error tracker...
});
```

If your error tracker integrates with `tracing`, as Sentry does, you don't need a reporter at all. Every failure is logged at the `error` level, so [adding its layer](logging.md#sentry) is enough.

<a name="ignoring-errors-by-type"></a>
### Ignoring errors by type

Some failures are routine, and reports of them add only noise. Ignore them by type, and Laravel Omega neither logs them nor sends them to your reporters:

```rust
exceptions.dont_report::<ClientDisconnected>();
```

<a name="keeping-input-out-of-old-input"></a>
### Keeping input out of old input

When an invalid form redirects back, its input is flashed to the session as [old input](validation.md#errors-and-old-input). Laravel Omega never flashes `password`, `password_confirmation`, or `current_password`. To keep other sensitive fields out of the session, list them with `dont_flash`. Use dots for nested fields:

```rust
exceptions.dont_flash(["ssn", "card.number", "card.cvc"]);
```

The list applies to `Redirect::with_input` too. Packages can add their own fields with `app.exceptions().dont_flash(..)`.

<a name="rendering-errors"></a>
### Rendering errors

To render errors of a type your own way, register a renderer for it. It receives the error, the request, and the error's status. It returns any response, or `None` to fall back to the default rendering:

```rust
exceptions.status::<PaymentFailed>(402).render(|error: &PaymentFailed, _request, status| {
    Some((status, format!("Please update your card: {error}")))
});
```

Laravel Omega sends the renderer's response as it is, so include the status, or the response will be a `200`. Your renderer also decides between JSON and a page, so check [`expects_json`](requests.md#content-negotiation) if it serves both. This one renders an [Inertia page](inertia.md#rendering-an-error-as-a-page) for browsers:

```rust
exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
    if request.expects_json() {
        return Some((status, Json(json!({ "message": error.to_string(), "code": error.code }))).into_response());
    }

    let page = request.inertia()?.render("Billing/CardDeclined", props! { code => error.code });

    Some((status, page).into_response())
});
```

When a type has several renderers, Laravel Omega tries the one registered last first, and a renderer that returns `None` passes the error to the next. Your application's renderers are registered after every package's, so they take precedence and can still leave some errors to the package.

<a name="adjusting-every-error-response"></a>
### Adjusting every error response

To adjust every rendered error response, use `respond`. It receives the rendered response, the error, and the request:

```rust
exceptions.respond(|response, error, request| {
    // Return the response, or a new one...
    response
});
```

<a name="errors-from-packages"></a>
### Errors from packages

Packages configure their own errors through `app.exceptions()` in their service provider's `register` method, using the same `Exceptions` builder as `with_exceptions`. Your application's `with_exceptions` runs after every provider's `register`, so your status mappings and renderers win for the same error type. A renderer that returns `None` falls through to earlier ones. See [Package development](packages.md#errors).

<a name="inspecting-errors"></a>
## Inspecting errors

In renderers, reporters, and tests, you can look inside an `Error`:

```rust
error.status();                         // its explicit status, or 500; type statuses are resolved when rendered
error.is::<PaymentFailed>();            // whether it's of a type
error.downcast_ref::<PaymentFailed>();  // the error, as its type
error.chain();                          // the error and the errors that caused it
error.location();                       // where it was made, such as `src/http/handlers/orders.rs:42:31`
```

<a name="testing-errors"></a>
## Testing errors

In [HTTP tests](testing.md), a response keeps the error it was rendered from, so you can check the error itself rather than the page:

```rust
let response = app.post("/checkout").await;

response
    .assert_status(402)
    .assert_error::<PaymentFailed>()
    .assert_nothing_reported();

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

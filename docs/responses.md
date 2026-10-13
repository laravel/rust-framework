# Responses

- [Creating Responses](#creating-responses)
    - [Strings and JSON](#strings-and-json)
    - [Status Codes and Headers](#status-codes-and-headers)
    - [Cookies](#cookies)
    - [HTML](#html)
- [Redirects](#redirects)
    - [Redirecting to Routes](#redirecting-to-routes)
    - [Redirecting Back](#redirecting-back)
    - [Redirecting With Flashed Session Data](#redirecting-with-flashed-session-data)
    - [Redirect Status Codes](#redirect-status-codes)
- [Files](#files)
    - [File Downloads](#file-downloads)
    - [File Responses](#file-responses)
    - [Downloads of Generated Content](#downloads-of-generated-content)
- [Streamed Responses](#streamed-responses)
    - [Streamed JSON Responses](#streamed-json-responses)
    - [Event Streams](#event-streams)
- [Errors as Responses](#errors-as-responses)
- [Responses of Your Own](#responses-of-your-own)

<a name="creating-responses"></a>
## Creating Responses

<a name="strings-and-json"></a>
### Strings and JSON

All handlers return a response to be sent back to the user's browser. The most basic response is a string, which is sent as plain text:

```rust
route.get("/", || async { "Hello World" });
```

To return JSON, wrap any `Serialize` value in `Json`:

```rust
use laravel::http::Json;

pub async fn index(users: Inject<Users>) -> Json<Vec<User>> {
    Json(users.all().await)
}
```

<a name="status-codes-and-headers"></a>
### Status Codes and Headers

Anything that implements `IntoResponse` can be a response, including tuples that add a status code or headers to another response:

```rust
use laravel::http::{Json, StatusCode, header};

pub async fn store(request: Request) -> laravel::Result<(StatusCode, Json<User>)> {
    let user = create_user(request.parse()?).await?;

    Ok((StatusCode::CREATED, Json(user)))
}

pub async fn feed() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/rss+xml")], render_feed())
}
```

Or send headers with `with_header`, like PHP Laravel's `header` method, and `with_headers` for several at once. Every response Laravel Omega makes has them, alongside its own methods, in any order:

```rust
view("reports.show", data! { report }).with_header("cache-control", "no-store")

Redirect::route(reports::index, ())?
    .with_header("x-report-id", report.id.to_string())
    .with("status", "Report saved!")

inertia.render("Reports/Show", props! { report }).with_headers([("x-report-id", "1"), ("x-report-version", "2")])
```

A header replaces any of the same name, including one the response would have had, such as a file's `Content-Type`. Other responses, such as `Json`, strings and tuples, get the same methods from `ResponseExt`, which is in `laravel::prelude`. They become a `laravel::Response`, described next.

When a handler's branches respond in different ways, make each a `laravel::Response`, Laravel Omega's own, from anything that can be a response. It has `with_header`, `with_headers`, `with_cookie`, `without_cookie`, `with_status`, and `with` to flash data to the session, as a redirect does:

```rust
use laravel::Response;

pub async fn show(request: Request) -> laravel::Result<Response> {
    if request.expects_json() {
        return Ok(Response::new(Json(report)));
    }

    Ok(Response::new(view("reports.show", data! { report })).with_status(StatusCode::ACCEPTED))
}
```

It dereferences to the `http` crate's response, for `headers_mut()`, `status()` and the rest. `into_http()` gives that response itself, which [`IntoResponse`](#responses-of-your-own) returns as `HttpResponse`.

<a name="cookies"></a>
### Cookies

Attach browser cookies to the response with `with_cookie`, and delete them with `without_cookie`. These methods are available on Laravel Omega's response types and through `ResponseExt`:

```rust
use laravel::{Redirect, Response};

let response = Response::new("Saved").with_cookie(("theme", "dark"));

let redirect = Redirect::to("/").without_cookie("remember");
```

Read incoming cookies with `request.cookie("theme")`. See [Cookies](cookies.md) for lifetimes, attributes, deletion scopes and encryption.

<a name="html"></a>
### HTML

To send HTML, render a [view](views.md), which escapes every value for you:

```rust
use laravel::view::{data, view};

route.get("/about", || async { view("about", data! { company => "Laravel" }) });
```

To send markup you already have, such as HTML rendered from Markdown you trust, wrap it with `Html::raw`, which doesn't escape it:

```rust
use laravel::http::Html;

route.get("/terms", || async { Html::raw(terms_html()) });
```

Applications built with the default skeleton render most pages with [Inertia](inertia.md) instead.

<a name="redirects"></a>
## Redirects

Return a `Redirect` to send the user to another path or URL:

```rust
use laravel::Redirect;

route.get("/dashboard", || async { Redirect::to("/home/dashboard") });
```

<a name="redirecting-to-routes"></a>
### Redirecting to Routes

More often, you'll redirect to one of your application's routes, identified by [its handler](routing.md#routes-are-identified-by-their-handlers):

```rust
pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let user = create_user(request.parse()?).await?;

    Redirect::route(users::show, user.id)
}
```

Generating a route's URL can fail, if a parameter is missing for example, so `Redirect::route` returns a `laravel::Result`, just like [`laravel::url::route`](urls.md). Return it from a handler that returns `laravel::Result<Redirect>`, as above, or use `?`.

<a name="redirecting-back"></a>
### Redirecting Back

Sometimes you may wish to redirect the user to their previous location, such as when a submitted form is invalid. You may do so with `Redirect::back`:

```rust
session.flash("status", "Profile updated!");

Ok(Redirect::back())
```

`back` uses the request's `Referer` header. Without one, it uses the last page the user's [session](session.md) saw, as PHP Laravel does, and otherwise your application's home page.

<a name="redirecting-with-flashed-session-data"></a>
### Redirecting With Flashed Session Data

Use `with` to [flash data](session.md#flash-data) alongside a redirect, such as a message confirming that a form was saved:

```rust
pub async fn update(request: Request) -> laravel::Result<Redirect> {
    // Update the user's profile...

    Ok(Redirect::back().with("status", "Profile updated!"))
}
```

After the user is redirected, the next page can read the message from the [session](session.md). Since flash data lives in the session, `with` works for routes in the `web` middleware group; anywhere else, the data is dropped, and a warning is logged.

<a name="redirect-status-codes"></a>
### Redirect Status Codes

Redirects respond with `302 Found` by default. To use another status, pass a number or a `StatusCode`:

```rust
Redirect::to("/login").status(303);
Redirect::to("/new-home").permanent();       // 301
```

> [!NOTE]
> With [Inertia](inertia.md), you don't need to choose `303` yourself: a `302` redirect after a `PUT`, `PATCH` or `DELETE` request is turned into a `303` automatically, so the browser follows it with a `GET`.

<a name="files"></a>
## Files

<a name="file-downloads"></a>
### File Downloads

To make the user's browser download a file, return `File::download` with the file's path. By default, the browser names the file after the file on disk; to give it another name, use `name`:

```rust
use laravel::http::File;

pub async fn report() -> File {
    File::download("storage/reports/q3.pdf").name("Q3 Report.pdf")
}
```

Names that aren't plain ASCII, such as `Résumé.pdf`, are sent exactly, with a fallback for older browsers that's transliterated as PHP Laravel's is: `Resume.pdf`.

<a name="file-responses"></a>
### File Responses

To display a file, such as an image or a PDF, directly in the user's browser instead of downloading it, return `File::new`:

```rust
pub async fn invoice(Params(id): Params<u64>) -> File {
    File::new(format!("storage/invoices/{id}.pdf"))
}
```

Either way, the file's content type is determined from its extension, and Laravel Omega handles conditional and range requests for you, so browsers can cache files and resume interrupted downloads. A file that doesn't exist responds with a `404`.

A file stored without an extension, or under a random name, can say its content type itself. And a file made just for this response, such as an export written to a temporary file, can be deleted once it's been sent, or the client has gone, like PHP Laravel's `deleteFileAfterSend`:

```rust
File::new(path).content_type("image/png");

File::download(export_path).name("users.csv").delete_after_send();
```

Header-only (`HEAD`), not-modified (`304`) and error responses leave the file available for a later download.

Relative paths, like `storage/invoices/1234.pdf`, are in your application's [base path](configuration.md#the-base-path), its root directory, so they work however your application is started. Absolute paths are used as they are.

> [!NOTE]
> Files in your `public` directory are served automatically, with no route needed. `File` is for files your routes decide to serve, such as those behind authentication.

<a name="downloads-of-generated-content"></a>
### Downloads of Generated Content

For content your application makes rather than a file on disk, such as a PDF it generates or an export, return a `Download`, PHP Laravel's `streamDownload`. Give it the content, as bytes, a string or any body, or a stream of chunks, which are sent as they're made, so a large export needn't fit in memory:

```rust
use laravel::http::Download;
use laravel::stream::StreamExt;

pub async fn invoice(invoices: Inject<Invoices>, Params(id): Params<u64>) -> laravel::Result<Download> {
    let pdf = invoices.pdf(id).await?;

    Ok(Download::new(format!("Invoice {id}.pdf"), pdf))
}

pub async fn export(users: Inject<Users>) -> Download {
    Download::stream("users.csv", users.stream().map(|user| user.to_csv_line()))
}
```

The download's content type comes from its name, unless you give it one with `content_type`, and names that aren't plain ASCII are sent exactly, as with `File::download`.

<a name="streamed-responses"></a>
## Streamed Responses

Streaming sends chunks as they're generated, so the client can begin reading before the whole response is ready. It's useful for large exports and incremental answers without keeping the complete response in memory.

Return a `Streamed`, PHP Laravel's `response()->stream()`, with a stream of chunks:

```rust
use laravel::http::Streamed;

pub async fn tokens(model: Inject<Model>) -> Streamed {
    Streamed::new(model.complete("Write a haiku"))
}
```

When it's easier to produce chunks in a loop, as with an AI model's answer arriving token by token, use `channel`. Its producer sends each chunk as it's ready, and `send` fails once the client has gone, so `?` stops the producer then:

```rust
pub async fn answer(model: Inject<Model>) -> Streamed {
    Streamed::channel(|sender| async move {
        let mut tokens = model.complete("Write a haiku");
        while let Some(token) = tokens.next().await {
            sender.send(token?).await?;
        }
        Ok(())
    })
}
```

A producer's other errors, and its panics, are [reported](errors.md#reporting-errors), and end the response abruptly, so the client can tell it was cut short. A streamed response is `text/plain` unless you give it a `content_type`, and it sends `X-Accel-Buffering: no` to request unbuffered delivery from proxies that support it. The `useStream` hook of `@laravel/stream-react` and `@laravel/stream-vue` reads it.

A stream is the async version of an iterator: its values arrive over time, and each may make you wait for it. Laravel Omega re-exports what you need to work with them as `laravel::stream`: `StreamExt` gives every stream its methods, such as `map`, `filter`, `then` and `chain`, once it's imported, and `stream::iter(..)` makes a stream of values you already have.

Laravel Omega's built-in middleware pass streams through without buffering, including the `web` group's sessions, cookies and Inertia. Custom middleware and proxies may have their own buffering behavior.

A stream is read after its handler has returned, still in the request's context, so helpers such as `view()` and `url()` work inside it, and what it logs is tagged with the request. A stream that panics is [reported](errors.md#panics), and ends the response abruptly, like a failing producer.

<a name="streamed-json-responses"></a>
### Streamed JSON Responses

To send a large list as JSON without holding it all in memory, return a `JsonStream`, PHP Laravel's `response()->streamJson()`, with a stream of items. Each is serialized as it's sent. `key` wraps the list in an object, as APIs often do:

```rust
use laravel::http::JsonStream;

pub async fn users(users: Inject<Users>) -> JsonStream {
    JsonStream::new(users.stream()).key("users")     // {"users":[{"name":"Taylor"},...]}
}
```

An item that can't be serialized is reported, and the response ends abruptly, so the client sees broken JSON rather than a list that looks complete.

<a name="event-streams"></a>
### Event Streams

Server-sent events push updates to the browser over one long-lived connection, which the browser's `EventSource` API consumes. Return an `EventStream`, PHP Laravel's `response()->eventStream()`, with a stream of events:

```rust
use laravel::http::sse::{Event, EventStream};
use laravel::stream::StreamExt;

pub async fn notifications(notifications: Inject<Notifications>) -> EventStream {
    EventStream::new(
        notifications
            .subscribe()
            .map(|notification| Event::new("notification", notification.message)),
    )
}
```

An event has a name, which the page listens for, and data: text, `Html`, a view, rendered as the event is sent, or JSON, with `Json`:

```rust
Event::new("task-added", view("tasks.index", data! { task }).fragment("row"))
```

As in PHP Laravel, data sent on its own, rather than as an `Event`, is an `update` event, which is what the `useEventStream` hook of `@laravel/stream-react` and `@laravel/stream-vue` listens for:

```rust
EventStream::new(stream::iter(1..=3).map(|done| Json(json!({ "done": done }))))
```

`Event::message(..)` makes an event without a name, which browsers call `message`. `id(..)` gives an event an ID, which a browser that reconnects sends back in the `Last-Event-ID` header, so the stream can resume after it.

By the time an event is sent, the response has begun, so a view that fails to render can't become an error page: it's [reported](errors.md) like any failure, and the stream carries on without it.

An event stream sends a comment every 15 seconds while it's quiet, so proxies don't close the connection (`keep_alive(..)` changes how often), and sends `X-Accel-Buffering: no` to request unbuffered delivery. It ends when the server [begins to stop](console.md#stopping-gracefully), rather than holding up the deploy, and browsers reconnect by themselves, to the new server.

When its events run out, a stream ends with an `update` event of `</stream>`, as PHP Laravel's do, which tells the `@laravel/stream` hooks it's finished. `end_with(..)` sends another event instead, and `without_end_event()` none. With a plain `EventSource`, close it when the end event arrives: browsers reconnect to a stream that ends by itself, as they would after a dropped connection. A stream the server stops sends no end event, so browsers do reconnect, to the new server.

Axum's own `Sse` works as well, but doesn't end when the server stops.

<a name="errors-as-responses"></a>
## Errors as Responses

A handler that can fail returns `laravel::Result`. An error becomes a response too, rendered by your application's [error handler](errors.md):

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    let user = users.find(id).await.or_abort(404)?;

    Ok(Json(user))
}
```

<a name="responses-of-your-own"></a>
## Responses of Your Own

Any type can become a response by implementing `IntoResponse`. This is a nice way to keep handlers short when several of them build similar responses:

```rust
use laravel::http::{HttpResponse, IntoResponse, Json, StatusCode};

pub struct Created<T>(pub T);

impl<T: Serialize> IntoResponse for Created<T> {
    fn into_response(self) -> HttpResponse {
        (StatusCode::CREATED, Json(self.0)).into_response()
    }
}
```

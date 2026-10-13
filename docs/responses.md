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

Every handler returns a response to send back to the user's browser. The most basic response is a string, which is sent as plain text:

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

You may also add headers with `with_header`, or several at once with `with_headers`. Every Laravel Omega response has them, and you may chain them with its other methods in any order:

```rust
view("reports.show", data! { report }).with_header("cache-control", "no-store")

Redirect::route(reports::index, ())?
    .with_header("x-report-id", report.id.to_string())
    .with("status", "Report saved!")

inertia::render("Reports/Show", props! { report })?.with_headers([("x-report-id", "1"), ("x-report-version", "2")])
```

A header replaces any existing header of the same name, including defaults such as a file's `Content-Type`. Other responses, such as `Json`, strings and tuples, get the same methods from `ResponseExt` in `laravel::prelude`, which turns them into a `laravel::Response`.

When a handler's branches return different kinds of responses, wrap each in a `laravel::Response`. It has `with_header`, `with_headers`, `with_cookie`, `without_cookie`, `with_status`, and `with` to flash data to the session:

```rust
use laravel::Response;

pub async fn show(request: Request) -> laravel::Result<Response> {
    if request.expects_json() {
        return Ok(Response::new(Json(report)));
    }

    Ok(Response::new(view("reports.show", data! { report })).with_status(StatusCode::ACCEPTED))
}
```

`Response` dereferences to the `http` crate's response, so `headers_mut()`, `status()` and friends work too. `into_http()` returns that underlying response, the `HttpResponse` that [`IntoResponse`](#responses-of-your-own) produces.

<a name="cookies"></a>
### Cookies

Attach cookies to a response with `with_cookie`, and delete them with `without_cookie`:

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

To send markup you already have and trust, such as HTML rendered from Markdown, wrap it with `Html::raw`. It isn't escaped:

```rust
use laravel::http::Html;

route.get("/terms", || async { Html::raw(terms_html()) });
```

Applications built on the default skeleton render most pages with [Inertia](inertia.md) instead.

<a name="redirects"></a>
## Redirects

Return a `Redirect` to send the user to another path or URL:

```rust
use laravel::Redirect;

route.get("/dashboard", || async { Redirect::to("/home/dashboard") });
```

<a name="redirecting-to-routes"></a>
### Redirecting to Routes

More often, you'll redirect to one of your application's routes, which are identified by [their handlers](routing.md#routes-are-identified-by-their-handlers):

```rust
pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let user = create_user(request.parse()?).await?;

    Redirect::route(users::show, user.id)
}
```

Generating a route's URL can fail, such as when a parameter is missing, so `Redirect::route` returns a `laravel::Result`, just like [`laravel::url::route`](urls.md). Return it directly, as above, or use `?`.

<a name="redirecting-back"></a>
### Redirecting Back

Sometimes you may wish to redirect the user to their previous location, such as when a submitted form is invalid. You may do so with `Redirect::back`:

```rust
session.flash("status", "Profile updated!");

Ok(Redirect::back())
```

`back` uses the request's `Referer` header. Without one, it falls back to the last page in the user's [session](session.md), then to your application's home page.

<a name="redirecting-with-flashed-session-data"></a>
### Redirecting With Flashed Session Data

Use `with` to [flash data](session.md#flash-data) alongside a redirect, such as a message confirming that a form was saved:

```rust
pub async fn update(request: Request) -> laravel::Result<Redirect> {
    // Update the user's profile...

    Ok(Redirect::back().with("status", "Profile updated!"))
}
```

The next page can then read the message from the [session](session.md). Flash data needs a session, so `with` only works for routes in the `web` middleware group. Elsewhere, the data is dropped and a warning is logged.

<a name="redirect-status-codes"></a>
### Redirect Status Codes

Redirects use `302 Found` by default. To use another status, pass a number or a `StatusCode`:

```rust
Redirect::to("/login").status(303);
Redirect::to("/new-home").permanent();       // 301
```

> [!NOTE]
> With [Inertia](inertia.md), you don't need to choose `303` yourself. A `302` redirect after a `PUT`, `PATCH` or `DELETE` request becomes a `303` automatically, so the browser follows it with a `GET`.

<a name="files"></a>
## Files

<a name="file-downloads"></a>
### File Downloads

To make the user's browser download a file, return `File::download` with the file's path. The download is named after the file on disk unless you give it another name with `name`:

```rust
use laravel::http::File;

pub async fn report() -> File {
    File::download("storage/reports/q3.pdf").name("Q3 Report.pdf")
}
```

Non-ASCII names such as `Résumé.pdf` are sent as they are, with a transliterated fallback (`Resume.pdf`) for older browsers.

<a name="file-responses"></a>
### File Responses

To display a file, such as an image or a PDF, directly in the user's browser instead of downloading it, return `File::new`:

```rust
pub async fn invoice(Params(id): Params<u64>) -> File {
    File::new(format!("storage/invoices/{id}.pdf"))
}
```

Either way, the content type comes from the file's extension, and Laravel Omega handles conditional and range requests for you, so browsers can cache files and resume interrupted downloads. A missing file responds with a `404`.

If a file has no extension, give it a content type yourself. And a file made just for this response, such as a temporary export, can be deleted once it's sent or the client disconnects:

```rust
File::new(path).content_type("image/png");

File::download(export_path).name("users.csv").delete_after_send();
```

`HEAD`, `304` and error responses don't delete the file, so it's still there for a later download.

Relative paths, like `storage/invoices/1234.pdf`, are resolved against your application's [base path](configuration.md#the-base-path), so they work however your application is started.

> [!NOTE]
> Files in your `public` directory are served automatically, with no route needed. `File` is for files your routes decide to serve, such as those behind authentication.

<a name="downloads-of-generated-content"></a>
### Downloads of Generated Content

For content your application generates, such as a PDF or an export, return a `Download`, like PHP Laravel's `streamDownload`. Give it bytes, a string or any body, or a stream of chunks, which are sent as they're made so a large export needn't fit in memory:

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

The content type comes from the download's name unless you set one with `content_type`. Non-ASCII names are handled as with `File::download`.

<a name="streamed-responses"></a>
## Streamed Responses

Streaming sends a response in chunks as they're generated, so the client can start reading before the whole response is ready, and you never hold all of it in memory. It's great for large exports and AI answers that arrive token by token.

Return a `Streamed`, like PHP Laravel's `response()->stream()`, with a stream of chunks:

```rust
use laravel::http::Streamed;

pub async fn tokens(model: Inject<Model>) -> Streamed {
    Streamed::new(model.complete("Write a haiku"))
}
```

When it's easier to produce chunks in a loop, use `channel`. Its producer sends each chunk as it's ready. `send` fails once the client disconnects, so `?` stops the producer:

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

Other producer errors, and panics, are [reported](errors.md#reporting-errors) and end the response abruptly, so the client can tell it was cut short. Streamed responses are `text/plain` unless you set a `content_type`, and send `X-Accel-Buffering: no` to ask proxies not to buffer them. On the frontend, the `useStream` hook of `@laravel/stream-react` and `@laravel/stream-vue` reads them.

A stream is the async version of an iterator. Laravel Omega re-exports the tools for working with them as `laravel::stream`: import `StreamExt` for methods such as `map`, `filter`, `then` and `chain`, and use `stream::iter(..)` to make a stream from values you already have.

The built-in middleware, including the `web` group's sessions, cookies and Inertia, pass streams through without buffering. Streams run in the request's context, so helpers such as `view()` and `url()` work inside them, and their logs are tagged with the request. A stream that [panics](errors.md#panics) is reported and ends the response abruptly, like a failing producer.

<a name="streamed-json-responses"></a>
### Streamed JSON Responses

To send a large list as JSON without holding it all in memory, return a `JsonStream`, like PHP Laravel's `response()->streamJson()`, with a stream of items. Each item is serialized as it's sent, and `key` wraps the list in an object:

```rust
use laravel::http::JsonStream;

pub async fn users(users: Inject<Users>) -> JsonStream {
    JsonStream::new(users.stream()).key("users")     // {"users":[{"name":"Taylor"},...]}
}
```

If an item can't be serialized, the error is reported and the response ends abruptly, so the client sees broken JSON rather than a list that looks complete.

<a name="event-streams"></a>
### Event Streams

Server-sent events push updates to the browser over a single long-lived connection, read by the browser's `EventSource` API. Return an `EventStream`, like PHP Laravel's `response()->eventStream()`, with a stream of events:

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

Each event has a name, which the page listens for, and data. The data may be text, `Html`, `Json`, or a view, which is rendered as the event is sent:

```rust
Event::new("task-added", view("tasks.index", data! { task }).fragment("row"))
```

Data sent on its own, rather than as an `Event`, becomes an `update` event, which is what the `useEventStream` hook of `@laravel/stream-react` and `@laravel/stream-vue` listens for:

```rust
EventStream::new(stream::iter(1..=3).map(|done| Json(json!({ "done": done }))))
```

`Event::message(..)` makes an unnamed event, which browsers call `message`. `id(..)` gives an event an ID, which a reconnecting browser sends back in the `Last-Event-ID` header so you can resume from there.

If a view fails to render, the response has already begun, so the error is [reported](errors.md) and the stream carries on without that event.

While quiet, an event stream sends a comment every 15 seconds so proxies don't close the connection, and `keep_alive(..)` changes the interval. When the server [begins to stop](console.md#stopping-gracefully), the stream ends rather than holding up the deploy, and browsers reconnect to the new server by themselves.

When its events run out, a stream sends an `update` event of `</stream>`, which tells the `@laravel/stream` hooks it's finished. Use `end_with(..)` to send a different event, or `without_end_event()` to send none.

> [!NOTE]
> If you use a plain `EventSource`, close it when the end event arrives. Otherwise the browser reconnects, as it would after a dropped connection.

Axum's own `Sse` works as well, but doesn't end when the server stops.

<a name="errors-as-responses"></a>
## Errors as Responses

A handler that can fail returns `laravel::Result`. Errors become responses too, rendered by your application's [error handler](errors.md):

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    let user = users.find(id).await.or_abort(404)?;

    Ok(Json(user))
}
```

<a name="responses-of-your-own"></a>
## Responses of Your Own

Any type can become a response by implementing `IntoResponse`. It's a nice way to keep handlers short when several build similar responses:

```rust
use laravel::http::{HttpResponse, IntoResponse, Json, StatusCode};

pub struct Created<T>(pub T);

impl<T: Serialize> IntoResponse for Created<T> {
    fn into_response(self) -> HttpResponse {
        (StatusCode::CREATED, Json(self.0)).into_response()
    }
}
```

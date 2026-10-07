# htmx

- [Introduction](#introduction)
- [Installation](#installation)
    - [Keeping the Head Up to Date](#keeping-the-head-up-to-date)
- [Reading htmx Requests](#reading-htmx-requests)
- [Fragments](#fragments)
- [Redirects](#redirects)
- [Response Headers](#response-headers)
    - [Triggering Events](#triggering-events)
- [Out-of-Band Swaps](#out-of-band-swaps)
- [Validation](#validation)
- [Errors](#errors)
- [Server-Sent Events](#server-sent-events)
- [CSRF Protection](#csrf-protection)
- [Caching](#caching)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

[htmx](https://htmx.org) gives HTML the power to make requests and swap the responses into the page, so a server-rendered application feels dynamic without a JavaScript framework. A button with `hx-post="/tasks"` sends a request, and htmx swaps the HTML that comes back into the page.

Laravel Omega's [views](views.md) are built for it. A view renders a whole page, or just one of its blocks for htmx to swap in, and `laravel::htmx` covers the rest: what htmx says about a request, the headers that steer it, out-of-band swaps, form errors, and the details htmx needs from a server, such as how redirects and caching behave.

<a name="installation"></a>
## Installation

Add htmx to your pages, with its [head-support](https://htmx.org/extensions/head-support/) extension, from your bundle (`npm install htmx.org htmx-ext-head-support`) or a CDN. Configure it for Laravel Omega with `htmx_config()` in your layout's `<head>`:

```html
<!-- resources/views/layouts/app.html -->

<!DOCTYPE html>
<html lang="en">
    <head hx-head="merge">
        <title>{% block title %}{% endblock %}</title>
        {{ htmx_config() }}
        <script src="https://unpkg.com/htmx.org@2"></script>
        <script src="https://unpkg.com/htmx-ext-head-support@2"></script>
        {% block head %}{% endblock %}
    </head>
    <body hx-ext="head-support">
        {% block content %}{% endblock %}
    </body>
</html>
```

When htmx loads a whole page, such as for an [`htmx::location`](#redirects), the extension keeps the `<head>` in step, as [described below](#keeping-the-head-up-to-date).

`htmx_config()` renders htmx's `<meta name="htmx-config">` tag, and a small script, setting htmx up to:

- swap in `422 Unprocessable Content` responses, so a form re-rendered with its [errors](#validation) replaces the form;
- show [error pages](#errors) in a dialog over the page, or, after a boosted link, as the page;
- request whole pages to restore its history, rather than fragments;
- send the [CSRF token](#csrf-protection) with its requests.

Navigation is explicit: ordinary HTTP redirects are never rewritten by the framework.

If you bundle htmx rather than load it from a CDN, import both in your entry point:

```js
// resources/js/app.js
import 'htmx.org';
import 'htmx-ext-head-support';
```

Bundled, htmx isn't a global, so if your own scripts call `htmx`, import it as `import htmx from 'htmx.org'` and set `window.htmx = htmx`.

<a name="keeping-the-head-up-to-date"></a>
### Keeping the Head Up to Date

When htmx loads a page without a full page load, it swaps in the new page's `<body>`, and from its `<head>`, only the `<title>`. A page with scripts, styles or `<meta>` tags of its own, such as a post's description, would otherwise keep the previous page's. The head-support extension merges the new page's `<head>` into the current one: what both have stays as it is, what's new is added, and what the new page doesn't have is removed. `hx-head="merge"` asks for that merge whatever loaded the page, including an [`htmx::location`](#redirects), whose `<head>` the extension would otherwise add to the current one.

Pages can then add to the `<head>` from a block, as with a full page load:

```html
{% block head %}
    <meta name="description" content="{{ post.summary }}">
{% endblock %}
```

Elements are compared by their markup, so keep anything that changes with every response out of the `<head>`: an element that differs is removed and added again on every visit, and a script runs again. The tags `htmx_config()` renders are the same on every page.

<a name="reading-htmx-requests"></a>
## Reading htmx Requests

To check whether htmx made the request, use `request.htmx()`, a boolean that checks `HX-Request: true`:

```rust
pub async fn show(request: Request) -> &'static str {
    if request.htmx() { "htmx" } else { "browser" }
}
```

For the other `HX-*` headers, take `Htmx` as a handler argument:

```rust
use laravel::htmx::Htmx;

pub async fn search(htmx: Htmx) -> View {
    if htmx.is_targeting("results") {
        // ...
    }
}
```

| Method | |
| --- | --- |
| `is_boosted()` | Whether a boosted link or form made it (`HX-Boosted`). |
| `is_history_restore()` | Whether htmx is restoring a page missing from its history cache. |
| `is_targeting(id)` | Whether the response will be swapped into the element with this `id` (`HX-Target`). Usually the question you're asking. A leading `#` is ignored. |
| `target()` | The `id` of the element the response will be swapped into, or `None` when that element has no `id`, as for a whole page. |
| `trigger()`, `trigger_name()` | The `id` and `name` of the element that made the request. |
| `current_url()` | The browser's URL (`HX-Current-URL`). |
| `prompt()` | The answer to an `hx-prompt`. |

To handle htmx's requests only, take `Option<Htmx>`, which is `None` for any other request.

An htmx request doesn't necessarily want a fragment: boosted navigation and `HX-Location` can load whole pages. Choose fragments by the target your page defines, rather than by whether the request came from htmx.

<a name="fragments"></a>
## Fragments

The same URL usually serves both the whole page, for a visit, and part of it, for htmx. Name the part with a `{% block %}`, and render just that block when htmx is swapping the response into it, with `fragment_if`:

```html
<!-- resources/views/users/index.html -->

{% extends "layouts.app" %}

{% block content %}
    <input type="search" name="q" hx-get="/users" hx-target="#results" hx-trigger="input changed delay:300ms">

    <ul id="results">
        {% block results %}
            {% for user in users %}
                <li>{{ user.name }}</li>
            {% endfor %}
        {% endblock %}
    </ul>
{% endblock %}
```

```rust
pub async fn index(htmx: Htmx, users: Inject<Users>, request: Request) -> View {
    let users = users.search(request.query("q").unwrap_or_default()).await;

    view("users.index", data! { users }).fragment_if(htmx.is_targeting("results"), "results")
}
```

The search box's requests are swapped into `#results`, so they get the `results` block. Everything else gets the whole page: a visit, a boosted link, a history restore, or an [`htmx::location`](#redirects) to the page, none of which are swapped into `#results`. The element you swap into needs an `id` for htmx to report it, so give it one, as the `<ul id="results">` above has. A page with several parts checks each, rendering the block for whichever is targeted.

A view may also render one block unconditionally, with `fragment("results")`, such as for a route that only ever answers htmx.

<a name="redirects"></a>
## Redirects

Ordinary `Redirect` responses keep native HTTP and htmx behavior. The browser follows the redirect within the AJAX request, and htmx handles the final response, usually swapping it into the original target. Laravel Omega doesn't rewrite status codes or navigation headers.

Choose the navigation you want explicitly:

| Response | Behavior |
| --- | --- |
| `Redirect::to(path)` | An ordinary HTTP redirect, followed within an htmx request. |
| `htmx::redirect(path)` | `200` + `HX-Redirect`: a full browser navigation. |
| `htmx::location(path)` | `200` + `HX-Location`: navigation through htmx, without a full reload. |

For a full browser navigation after saving a form:

```rust
pub async fn store(request: Request) -> laravel::Result<Response> {
    // ...
    Ok(htmx::redirect(laravel::url::route(tasks::index, ())?).with("status", "Task created!"))
}
```

Send htmx response headers on non-3xx responses: the browser follows HTTP redirects before htmx can process their headers. Returning a fragment after an ordinary redirect is fine when it belongs in the original target; returning a whole page there may not be what you intended.

To navigate like a boosted link instead, without a full page load, respond with `htmx::location`. It takes htmx's options for the swap, flash data with `with`, as a redirect does, and headers like any response:

```rust
use laravel::htmx;

pub async fn store(request: Request) -> laravel::Result<htmx::Location> {
    // ...
    Ok(htmx::location("/tasks").target("#main").with("status", "Task created!"))
}
```

To load a route, use `htmx::Location::route`, as with `Redirect::route`:

```rust
Ok(htmx::Location::route(tasks::show, task.id)?.target("#main"))
```

A page loaded this way is the whole page, so [keep the head up to date](#keeping-the-head-up-to-date), and choose [fragments](#fragments) by target, which it doesn't have.

<a name="response-headers"></a>
## Response Headers

htmx's response headers steer what it does with a response. Every response has a method for each, alongside its own methods, in any order:

```rust
view("tasks.errors", data! { errors })
    .with_hx_retarget("#errors")
    .with_hx_reswap("outerHTML")
```

| Method | Header | |
| --- | --- | --- |
| `with_hx_trigger(event)` | `HX-Trigger` | Triggers an event in the browser, as [below](#triggering-events). |
| `with_hx_retarget(selector)` | `HX-Retarget` | Swaps into another element. |
| `with_hx_reswap(swap)` | `HX-Reswap` | Swaps another way, such as `outerHTML` or `none`. |
| `with_hx_reselect(selector)` | `HX-Reselect` | Swaps in another part of the response. |
| `with_hx_push_url(url)` | `HX-Push-Url` | Pushes a URL onto the history, or, with `"false"`, doesn't. |
| `with_hx_replace_url(url)` | `HX-Replace-Url` | Replaces the browser's URL, or, with `"false"`, doesn't. |
| `with_hx_location(path)` | `HX-Location` | Navigates like a boosted link, without one. |
| `with_hx_redirect(url)` | `HX-Redirect` | Navigates to the URL, with a full page load. |
| `with_hx_refresh()` | `HX-Refresh` | Reloads the page. |

Responses that only steer htmx have constructors of their own, with empty bodies: [`htmx::location(path)`](#redirects), `htmx::redirect(url)` and `htmx::refresh()`. Responses that aren't Laravel Omega's, such as `Json` or a string, get the same methods from `ResponseExt`, in `laravel::prelude`.

htmx reads headers as Latin-1, so Laravel Omega escapes what it sends beyond ASCII, and values such as `"Tâche ajoutée"` arrive intact. A value that still can't be sent, such as a selector with a line break, fails the response, as view data that can't be serialized does.

<a name="triggering-events"></a>
### Triggering Events

`with_hx_trigger` triggers an event in the browser, which an `hx-trigger` or a script can listen for, and `with_hx_trigger_detail` one with a detail, any `Serialize` value, that a script reads from `event.detail`. Events add up:

```rust
view("tasks.row", data! { task })
    .with_hx_trigger("task-created")
    .with_hx_trigger_detail("toast", "Task created!")
```

```html
<div hx-get="/tasks/count" hx-trigger="task-created from:body"></div>
```

They're triggered as the response arrives. `with_hx_trigger_after_swap` and `with_hx_trigger_after_settle` trigger one after the swap, or after it settles. A detail that can't be serialized fails the response.

<a name="out-of-band-swaps"></a>
## Out-of-Band Swaps

A response may update more than the element that asked, such as a counter beside a list, with htmx's out-of-band swaps. Add the other content to a view with `with_oob`, by the CSS selector of the element whose contents it replaces:

```rust
pub async fn store(tasks: Inject<Tasks>, request: Request) -> laravel::Result<View> {
    let task = tasks.create(request.string("title").unwrap_or_default()).await?;
    let count = tasks.count().await;

    Ok(view("tasks.index", data! { tasks => [task] })
        .fragment("list")
        .with_oob("#task-count", view("tasks.index", data! { count }).fragment("count")))
}
```

The content may be a view, such as another block, or `Html`. The target may also start with one of htmx's swap styles, such as `beforeend:#log` to add to the end of an element rather than replace what's in it.

Each piece is wrapped in a `<div>`, removed as it swaps. For `outerHTML`, [`htmx_config()`](#installation) removes this transport wrapper so the content itself replaces the target. Include the target's `id` in the replacement if later requests will update it again:

```rust
view("tasks.index", data! { tasks })
    .with_oob("outerHTML:#task-count", Html::raw("<span id=\"task-count\">3</span>"))
```

Table rows can't be wrapped in a `<div>`: give them an `hx-swap-oob` of their own, in a `<template>`, as [htmx explains](https://htmx.org/attributes/hx-swap-oob/).

<a name="validation"></a>
## Validation

With htmx, a form that fails validation is rendered again, with its errors, and swapped in where it was: the [recommended](https://htmx.org/docs/#response-handling) way. Answer with a `422 Unprocessable Content` and the form's block, given its errors with `with_errors`:

```rust
use laravel::http::StatusCode;
use laravel::validation::InvalidInput;

pub async fn store(request: Request) -> (StatusCode, View) {
    let email = request.string("email").unwrap_or_default().to_owned();

    if !email.contains('@') {
        let errors = InvalidInput::new().with("email", "The email must be an email address.");

        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            view("signup", data! { email }).with_errors(&errors).fragment("form"),
        );
    }

    // ...
}
```

```html
{% block form %}
    <form hx-post="/signup" hx-swap="outerHTML">
        <input name="email" value="{{ email }}">
        {% if errors.email %}<p class="error">{{ errors.email[0] }}</p>{% endif %}
        <button>Sign up</button>
    </form>
{% endblock %}
```

htmx doesn't swap error responses by default. [`htmx_config()`](#installation) tells it to swap `422`s, which is what lets the form show its errors. Every view has an `errors`, empty unless it's given one, so the template needs no guard for a form shown without any.

The handler owns form rendering. Catch failures from `request.validate::<T>().await` and return the form fragment with `422`; an uncaught validation error, including one from `Valid<T>`, uses the normal exception response rather than reconstructing your form.

<a name="errors"></a>
## Errors

htmx ignores error responses by default, so a request that fails seems to do nothing. [`htmx_config()`](#installation) shows them instead, as [Inertia](inertia.md) shows its own, depending on what made the request:

- **A boosted link or form** is a visit, so its error page replaces the page, at its URL: a link to a missing page shows the `404` page, and the back button returns from it.
- **Anything else**, such as a button with `hx-post`, leaves the page where it is, so the error page opens over it, in a dialog that Escape or a click outside closes. Swapping it into the page would look like a new page without being one, and the back button would skip past it.

In [debug mode](errors.md#debug-mode), the error page is the debug page, so you see what went wrong, wherever on the page the request came from. Otherwise, it's the plain one, such as `403 | Forbidden`.

To handle errors yourself, such as with a toast, listen for the `laravel:error` event, and cancel it, so the dialog doesn't open:

```js
document.addEventListener("laravel:error", (event) => {
    if (event.detail.status === 403 && !event.detail.boosted) {
        event.preventDefault();
        toast("You're not allowed to do that.");
    }
});
```

Its `detail` has the response's `status` and HTML (`response`), whether the request was `boosted`, the `path` it was made to, the element that made it (`elt`) and the `xhr`. htmx's own `htmx:responseError` event still follows, for logging. `422`s aren't errors to either: they're [swapped in](#validation).

An application that also renders [Inertia](inertia.md) pages, with an Inertia error page, still answers htmx's requests with Laravel Omega's own error pages: htmx shows HTML, and an Inertia page is rendered by JavaScript, so it would show nothing.

<a name="server-sent-events"></a>
## Server-Sent Events

htmx's [SSE extension](https://htmx.org/extensions/sse/) keeps a page connected to an [event stream](responses.md#event-streams), and swaps each event's HTML into the page as it arrives, such as a task someone else just added. Add the extension beside htmx, connect an element to a stream, and name the events it swaps in:

```html
<script src="https://unpkg.com/htmx-ext-sse@2"></script>

<div hx-ext="sse" sse-connect="/tasks/stream">
    <ul sse-swap="task-added" hx-swap="beforeend"></ul>
</div>
```

The stream sends each event's HTML from a view's block, like any fragment:

```rust
use laravel::http::sse::{Event, EventStream};
use laravel::stream::StreamExt;

pub async fn stream(tasks: Inject<Tasks>) -> EventStream {
    EventStream::new(tasks.added().map(|task| {
        Event::new("task-added", view("tasks.index", data! { task }).fragment("row"))
    }))
}
```

When the swap needs more than an event carries, an event may make an element send a request of its own instead, with `hx-trigger="sse:task-added"`.

Browsers reconnect to a stream that ends, so one that finishes, such as an import's progress, should end with an event the page closes the stream on, with `sse-close`:

```html
<div hx-ext="sse" sse-connect="/imports/1/progress" sse-swap="progress" sse-close="done"></div>
```

```rust
EventStream::new(progress).end_with(Event::new("done", ""))
```

When the server stops, for a deploy, its streams end, and the extension reconnects to the new one.

Each page holds its stream's connection open. Over HTTP/1.1, browsers allow only about six connections to a site, so a user with several tabs open can run out, and the tabs stop loading. Over HTTP/2, which a TLS proxy in front of your application usually speaks to browsers, they share one connection.

<a name="csrf-protection"></a>
## CSRF Protection

htmx's requests come from your own pages, so browsers mark them as `Sec-Fetch-Site: same-origin`, and Laravel Omega's [CSRF protection](csrf.md) lets them through. When the header is absent, `{{ htmx_config() }}` sends the session's token with each request to your own origin, as Axios does: from the `XSRF-TOKEN` cookie, in an `X-XSRF-TOKEN` header. It's read for each request, so it's still right after a login regenerates it, which a token written into the page, such as with `hx-headers`, wouldn't be.

<a name="caching"></a>
## Caching

A URL that answers htmx with a fragment and a visit with the page is two responses, so caches must keep them apart, or a fragment shows up as a whole page. Laravel Omega's `HandleHtmx` middleware adds `Vary` for the headers you read: `request.htmx()` records `HX-Request`, and `htmx.is_targeting(..)` records `HX-Target`. Reading raw request headers bypasses this tracking, so set `Vary` yourself in that case. The middleware doesn't change status codes, bodies or redirects.

<a name="testing"></a>
## Testing

In [HTTP tests](testing.md), send requests as htmx does, and assert on what htmx is told:

```rust
app.get("/users?q=tay")
    .htmx_target("results")
    .await
    .assert_fragment_is("results")
    .assert_see("Taylor");

app.post("/tasks")
    .htmx()
    .form(&[("title", "Write docs")])
    .await
    .assert_hx_redirect_to_route(tasks::index, ());
```

The example assumes the handler explicitly returns [`htmx::redirect`](#redirects). Assert that with `assert_hx_redirect_to_route` or `assert_hx_redirect`. Ordinary `Redirect` responses use `assert_redirect_to_route` or `assert_redirect_to`, even for htmx requests. Assert an [`htmx::location`](#redirects) with `assert_hx_location_to_route` or `assert_hx_location`.

| Request | |
| --- | --- |
| `htmx()` | Sends `HX-Request`, as htmx does. |
| `htmx_target(id)` | Also sends `HX-Target`. |
| `htmx_trigger(id)` | Also sends `HX-Trigger`. |
| `htmx_boosted()` | Sends the request as a boosted link or form does. |

| Assertion | |
| --- | --- |
| `assert_fragment_is(block)` | That the view rendered only the block. |
| `assert_hx_redirect(path)` | That htmx is told to navigate to the path or URL, with `HX-Redirect`. A path is at the request's own scheme and host. |
| `assert_hx_redirect_to_route(handler, params)` | That htmx is told to navigate to the route a handler handles. |
| `assert_hx_location(path)` | That htmx is told to load the path or URL, with `HX-Location`. A path is at the request's own scheme and host. |
| `assert_hx_location_to_route(handler, params)` | That htmx is told to load the route a handler handles, with `HX-Location`. |
| `assert_hx_trigger(event)` | That htmx is told to trigger the event. |

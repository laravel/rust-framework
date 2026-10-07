# htmx

- [Installation](#installation)
- [Building a Task List](#building-a-task-list)
    - [Routes and Handlers](#routes-and-handlers)
    - [Listing Tasks](#listing-tasks)
    - [Showing the Create Form](#showing-the-create-form)
    - [Saving a Task](#saving-a-task)
    - [Editing a Task](#editing-a-task)
    - [Deleting a Task](#deleting-a-task)
- [Other Helpers](#other-helpers)
- [Testing](#testing)

htmx lets you submit forms and update parts of a page with HTML from your server. You write ordinary handlers and templates; htmx makes the requests and swaps the HTML into the page.

This guide builds a task list with create, edit and delete actions. Invalid submissions show errors in the form without reloading the page. Successful submissions return to the list using htmx navigation.

<a name="installation"></a>
## Installation

For a server-rendered application, add htmx and its [head-support extension](https://htmx.org/extensions/head-support/) to your layout:

```html
<!-- resources/views/layouts/app.html -->
<!doctype html>
<html lang="en">
    <head hx-head="merge">
        <meta charset="utf-8">
        <title>{% block title %}Tasks{% endblock %}</title>
        {{ htmx_config() }}
        <script src="https://unpkg.com/htmx.org@2"></script>
        <script src="https://unpkg.com/htmx-ext-head-support@2"></script>
    </head>
    <body hx-ext="head-support" hx-boost="true">
        <main>{% block content %}{% endblock %}</main>
    </body>
</html>
```

`hx-boost="true"` makes links navigate through htmx without a full page reload. The head-support extension keeps the title and other head elements up to date when you navigate. The forms below use their own `hx-post` or `hx-delete` attributes.

`htmx_config()` enables form-error responses with status `422`, sends the CSRF token with requests, and opens unexpected errors in a dialog. It also configures history restoration and the framework's out-of-band helpers. You still need to load htmx itself.

If you use Vite instead of a CDN, install `htmx.org` and `htmx-ext-head-support`, import both from your JavaScript entry point, and load that entry point with your usual [Vite tags](templates.md#assets-with-vite). Keep `htmx_config()` in the layout.

This example uses [MiniJinja templates](templates.md). Other view engines can render the same setup tags with `laravel::htmx::config()`.

<a name="building-a-task-list"></a>
## Building a Task List

The example assumes an application-owned `Tasks` service registered in the [service container](container.md). Its `all`, `find`, `create`, `update` and `delete` methods access your database and return `laravel::Result`. `find` returns a task or a not-found error. A task has a serializable `id` and `title`.

These aren't framework models or database methods; use your application's persistence code in their place.

<a name="routes-and-handlers"></a>
### Routes and Handlers

Register the routes in `src/routes/web.rs` so they receive sessions, CSRF protection and htmx caching headers:

```rust
use crate::http::handlers::tasks;
use laravel::routing::Router;

pub fn routes(route: &mut Router) {
    route.get("/tasks", tasks::index);
    route.get("/tasks/create", tasks::create);
    route.post("/tasks", tasks::store);
    route.get("/tasks/{task}/edit", tasks::edit);
    route.put("/tasks/{task}", tasks::update);
    route.delete("/tasks/{task}", tasks::destroy);
}
```

Declare `pub mod tasks;` in `src/http/handlers/mod.rs`. The following handlers all go in `src/http/handlers/tasks.rs`, starting with these imports and the form's input type:

```rust
use crate::services::Tasks;
use laravel::htmx;
use laravel::prelude::*;
use laravel::validation::{InvalidInput, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
pub struct TaskInput {
    #[validate(required, max_length = 100)]
    title: String,
}
```

<a name="listing-tasks"></a>
### Listing Tasks

The index handler loads tasks and renders the list:

```rust
pub async fn index(tasks: Inject<Tasks>) -> laravel::Result<View> {
    let tasks = tasks.all().await?;

    Ok(view("tasks.index", data! { tasks }))
}
```

```html
<!-- resources/views/tasks/index.html -->
{% extends "layouts.app" %}

{% block content %}
    <h1>Tasks</h1>
    {% if session("status") %}<p>{{ session("status") }}</p>{% endif %}
    <a href="/tasks/create">Create a task</a>

    <ul>
        {% for task in tasks %}
            <li>
                {{ task.title }}
                <a href="/tasks/{{ task.id }}/edit">Edit</a>
            </li>
        {% endfor %}
    </ul>
{% endblock %}
```

Clicking “Create a task” loads the create page through htmx. You can also open that URL directly; the handler returns a complete page in either case.

<a name="showing-the-create-form"></a>
### Showing the Create Form

Create and edit will share one form template. This small function supplies its title, action and whether it is editing an existing task:

```rust
fn form(title: &str, id: Option<u64>) -> View {
    let action = match id {
        Some(id) => format!("/tasks/{id}"),
        None => "/tasks".to_owned(),
    };

    view("tasks.form", data! { title, action, editing => id.is_some() })
}

pub async fn create() -> View {
    form("", None)
}
```

```html
<!-- resources/views/tasks/form.html -->
{% extends "layouts.app" %}

{% block title %}{% if editing %}Edit task{% else %}Create task{% endif %}{% endblock %}

{% block content %}
    <h1>{% if editing %}Edit task{% else %}Create task{% endif %}</h1>

    {% block form %}
        <form id="task-form" method="POST" action="{{ action }}"
              hx-post="{{ action }}" hx-target="#task-form" hx-swap="outerHTML">
            {{ csrf_field() }}
            {% if editing %}<input type="hidden" name="_method" value="PUT">{% endif %}

            <label for="title">Title</label>
            <input id="title" name="title" value="{{ title }}">
            {% if errors.title %}<p>{{ errors.title[0] }}</p>{% endif %}

            <button type="submit">{% if editing %}Save changes{% else %}Create task{% endif %}</button>
        </form>
    {% endblock %}

    <a href="/tasks">Cancel</a>
{% endblock %}
```

The form posts to its action URL and replaces itself with the response. The `{% block form %}` lets the handler render just the form when validation fails, leaving the heading and the rest of the page alone.

Don't add HTML's `required` attribute if you want to try the server-side error flow by submitting an empty title. You can add browser validation later.

<a name="saving-a-task"></a>
<a name="validation"></a>
### Saving a Task

Validate inside the handler so you can catch field errors and render the form again:

```rust
pub async fn store(tasks: Inject<Tasks>, request: Request) -> laravel::Result<Response> {
    let input = match request.validate::<TaskInput>().await {
        Ok(input) => input,
        Err(error) => {
            let Some(errors) = error.downcast_ref::<InvalidInput>() else {
                return Err(error);
            };

            let form = form(request.string("title").unwrap_or_default(), None)
                .with_errors(errors)
                .fragment_if(request.htmx(), "form");

            return Ok(Response::new((StatusCode::UNPROCESSABLE_ENTITY, form)));
        }
    };

    tasks.create(input.title).await?;

    if request.htmx() {
        Ok(Response::new(htmx::Location::route(index, ())?.with("status", "Task created.")))
    } else {
        Ok(Response::new(Redirect::route(index, ())?.with("status", "Task created.")))
    }
}
```

On failure, `with_errors` supplies the field messages and `fragment_if` renders only the form for an htmx request. The submitted title is passed back to the template, so the user doesn't lose it. `htmx_config()` tells htmx to swap the `422` response just like a successful response. The replacement still has its action, CSRF field and htmx attributes, so the user can correct it and submit again.

On success, `htmx::Location::route` sends `HX-Location`. htmx visits the list, updates the browser URL and shows the flashed message without a full reload. A submission without htmx gets a normal HTTP redirect; validation failures render the complete form page with `422`.

Use `request.validate()` rather than the `Valid<TaskInput>` extractor here: the handler needs to choose the form and its data when validation fails. Non-validation failures still go through the normal exception handler.

<a name="editing-a-task"></a>
### Editing a Task

The edit handler finds the task and fills the same form with its current title:

```rust
pub async fn edit(tasks: Inject<Tasks>, Params(id): Params<u64>) -> laravel::Result<View> {
    let task = tasks.find(id).await?;

    Ok(form(&task.title, Some(task.id)))
}
```

The form's action is now `/tasks/{id}`. Its hidden `_method=PUT` field tells Laravel Omega to handle the POST as a PUT, including when htmx submits it. See [Form Method Spoofing](routing.md#form-method-spoofing).

The update handler follows the same flow as create, but keeps the task's ID when it re-renders the form:

```rust
pub async fn update(tasks: Inject<Tasks>, Params(id): Params<u64>, request: Request) -> laravel::Result<Response> {
    let task = tasks.find(id).await?;
    let input = match request.validate::<TaskInput>().await {
        Ok(input) => input,
        Err(error) => {
            let Some(errors) = error.downcast_ref::<InvalidInput>() else {
                return Err(error);
            };

            let form = form(request.string("title").unwrap_or_default(), Some(task.id))
                .with_errors(errors)
                .fragment_if(request.htmx(), "form");

            return Ok(Response::new((StatusCode::UNPROCESSABLE_ENTITY, form)));
        }
    };

    tasks.update(task.id, input.title).await?;

    if request.htmx() {
        Ok(Response::new(htmx::Location::route(index, ())?.with("status", "Task updated.")))
    } else {
        Ok(Response::new(Redirect::route(index, ())?.with("status", "Task updated.")))
    }
}
```

Try clearing the title and submitting. The edit form stays on screen with the error and still submits to the same task. After you correct it, the task is saved and htmx navigates back to the list.

<a name="deleting-a-task"></a>
### Deleting a Task

Add a delete form beside each task's edit link in the list:

```html
<form method="POST" action="/tasks/{{ task.id }}"
      hx-delete="/tasks/{{ task.id }}" hx-target="closest li" hx-swap="outerHTML"
      hx-confirm="Delete this task?">
    {{ csrf_field() }}
    <input type="hidden" name="_method" value="DELETE">
    <button type="submit">Delete</button>
</form>
```

```rust
pub async fn destroy(tasks: Inject<Tasks>, Params(id): Params<u64>, request: Request) -> laravel::Result<Response> {
    tasks.delete(id).await?;

    if request.htmx() {
        Ok(Response::new(()))
    } else {
        Ok(Response::new(Redirect::route(index, ())?))
    }
}
```

The empty `200` response replaces the task's `<li>` with nothing, removing it without navigating. Don't return `204` for this swap: htmx leaves the target alone for that status. Without htmx, the form uses method spoofing and redirects back to the list.

<a name="other-helpers"></a>
## Other Helpers

<a name="redirects"></a>
### Navigation

Use `htmx::location(path)` or `htmx::Location::route(handler, parameters)` for htmx navigation. Add `.with("status", message)` to flash data, or `.target("#main").select("#main")` to load a particular part of the next page.

Use `htmx::redirect(url)` when you want a full browser navigation, or `htmx::refresh()` to reload the current page. Ordinary `Redirect` responses are left unchanged: an htmx request follows the redirect and swaps the final response into its original target. Don't put `HX-*` response headers on a `302`; htmx won't process them there.

See [HX-Location](https://htmx.org/headers/hx-location/) and [HX-Redirect](https://htmx.org/headers/hx-redirect/).

<a name="reading-htmx-requests"></a>
<a name="fragments"></a>
<a name="caching"></a>
### Requests and Fragments

`request.htmx()` checks whether htmx made the request. For more detail, take `Htmx` as a handler argument. It provides `is_targeting(id)`, `target()`, `is_boosted()`, `is_history_restore()`, `trigger()`, `trigger_name()`, `current_url()` and `prompt()`. `Option<Htmx>` is `None` for a request without `HX-Request: true`.

For a URL that serves both a page and a fragment, choose the block by its target:

```rust
view("tasks.index", data! { tasks })
    .fragment_if(htmx.is_targeting("task-list"), "list")
```

Give the target element `id="task-list"` and wrap its contents in `{% block list %}`. An htmx request can also load a whole page, so checking `request.htmx()` alone isn't always enough. See [Views](views.md#rendering-fragments) and [hx-target](https://htmx.org/attributes/hx-target/).

The web group's `HandleHtmx` middleware adds `Vary` for headers read through these helpers. If you read raw headers instead, set `Vary` yourself.

<a name="response-headers"></a>
<a name="triggering-events"></a>
### Response Headers and Events

Responses support `with_hx_retarget`, `with_hx_reswap` and `with_hx_reselect` to choose where and how to swap; `with_hx_push_url` and `with_hx_replace_url` control browser history. `with_hx_trigger("task-saved")` sends an event, and `with_hx_trigger_detail("toast", "Saved")` includes event data. There are also `with_hx_trigger_after_swap` and `with_hx_trigger_after_settle` variants.

An element can listen for that event and refresh itself with `hx-trigger="task-saved from:body"`. See [Response Headers](https://htmx.org/reference/#response_headers) and [HX-Trigger](https://htmx.org/headers/hx-trigger/). Strings and other response types get these methods through `ResponseExt` in `laravel::prelude`.

<a name="out-of-band-swaps"></a>
### Updating Another Element

Use `with_oob` when one response should also update another part of the page, such as a task count:

```rust
view("tasks.row", data! { task })
    .with_oob("#task-count", view("tasks.count", data! { count }))
```

The default replaces the target's contents. A target such as `beforeend:#log` appends instead. `outerHTML:#task-count` replaces the element itself and needs `htmx_config()` to remove the helper's wrapper. For table rows or SVG, write the OOB attributes and appropriate wrappers in your template. See [Out-of-Band Swaps](https://htmx.org/attributes/hx-swap-oob/).

<a name="errors"></a>
<a name="csrf-protection"></a>
### Errors and CSRF

`htmx_config()` sends the current CSRF cookie token to your own origin. Keep `csrf_field()` in forms that also support ordinary submissions.

Validation errors use the form's `422` response. Other errors open in a dialog for non-boosted requests, keeping the current page and its navigation intact. Boosted requests show the error as the destination page. Debug mode includes exception details. You can cancel the `laravel:error` event to handle a particular error yourself; its detail includes `status`, `response`, `boosted`, `path`, `elt` and `xhr`.

See [CSRF Protection](csrf.md) and [htmx Events](https://htmx.org/reference/#events).

<a name="server-sent-events"></a>
### Live Updates

For server-pushed HTML, use the [htmx SSE extension](https://htmx.org/extensions/sse/) with Laravel Omega's [event streams](responses.md#event-streams). An event's content can be a rendered view or fragment.

<a name="keeping-the-head-up-to-date"></a>
### Page Titles and Head Elements

The layout's `hx-head="merge"` and head-support extension update scripts, styles and metadata as you navigate. Keep shared head tags consistent across pages to avoid unnecessarily reloading them. See [head-support](https://htmx.org/extensions/head-support/).

<a name="testing"></a>
## Testing

Use the [HTTP test helpers](testing.md) to send htmx requests and check the form and navigation responses:

```rust
app.post("/tasks")
    .htmx()
    .form(&[("title", "")])
    .await
    .assert_status(422)
    .assert_fragment_is("form")
    .assert_see("The title field is required.");

app.post("/tasks")
    .htmx()
    .form(&[("title", "Write docs")])
    .await
    .assert_hx_location("/tasks");

app.put("/tasks/1")
    .htmx()
    .form(&[("title", "")])
    .await
    .assert_status(422)
    .assert_fragment_is("form")
    .assert_see("The title field is required.");
```

`htmx_target(id)`, `htmx_trigger(id)` and `htmx_boosted()` set the corresponding request headers. Use `assert_hx_location_to_route`, `assert_hx_redirect` or `assert_hx_trigger` when testing the other helpers. Ordinary HTTP redirects still use `assert_redirect_to` or `assert_redirect_to_route`.

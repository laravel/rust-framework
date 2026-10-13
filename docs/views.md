# Views

- [Introduction](#introduction)
- [Creating and Rendering Views](#creating-and-rendering-views)
    - [Nested View Directories](#nested-view-directories)
    - [Returning Views From Handlers](#returning-views-from-handlers)
- [Passing Data to Views](#passing-data-to-views)
    - [Sharing Data With All Views](#sharing-data-with-all-views)
    - [Passing Markup](#passing-markup)
- [Rendering Fragments](#rendering-fragments)
- [Reloading Views](#reloading-views)
- [Views From Packages](#views-from-packages)
- [Testing Views](#testing-views)
- [Other Template Engines](#other-template-engines)
- [Coming From PHP Laravel](#coming-from-laravel)

<a name="introduction"></a>
## Introduction

Views hold the HTML your application sends to the browser, apart from your handlers. They live in `resources/views`. Out of the box, they're [templates](templates.md) written in [Jinja](https://jinja.palletsprojects.com)'s syntax and rendered by [MiniJinja](https://docs.rs/minijinja), though packages may add [other template engines](#other-template-engines). If you know Blade, you'll recognize most of it: `{{ }}` displays data, layouts are extended and their blocks filled, and every value is escaped.

```html
<!-- resources/views/greeting.html -->

<html>
    <body>
        <h1>Hello, {{ name }}</h1>
    </body>
</html>
```

This page is about views from your Rust code: rendering them, and giving them data. [Templates](templates.md) is about writing them.

New Laravel Omega applications render their pages with [Inertia](inertia.md) and React. Views are for applications that send HTML from the server instead, and for the HTML parts of any application.

Inertia's [root view](inertia.md#the-root-view), `resources/views/app.html`, is a view too.

<a name="creating-and-rendering-views"></a>
## Creating and Rendering Views

Create a view by placing a file with the `.html` extension in `resources/views`. Render it with the `view` function, giving it the view's name and the data it displays:

```rust
use laravel::view::{View, data, view};

route.get("/", || async {
    view("greeting", data! { name => "James" })
});
```

The first argument is the view's name, without its extension. The second is the data the view displays. Use `()` for a view that needs none:

```rust
view("about", ())
```

<a name="nested-view-directories"></a>
### Nested View Directories

Views may be nested in subdirectories of `resources/views`. As in PHP Laravel, "dot" notation names them: a view in `resources/views/admin/profile.html` is `admin.profile`.

```rust
view("admin.profile", data! { user })
```

Views refer to each other with the same names, as in `{% extends "layouts.app" %}`.

<a name="returning-views-from-handlers"></a>
### Returning Views From Handlers

A `View` is a response: return it from a handler, and it's rendered and sent with a `text/html` content type. A view that fails to render, because it doesn't exist, isn't valid, or displays data it wasn't given, is a `500 Internal Server Error`, with the template's file and line on the [debug page](errors.md#debug-mode).

To render a view yourself, call `render`, which gives its `Html`:

```rust
let html = view("emails.welcome", data! { user }).render()?;
let text: String = html.into_string();
```

To check that a view exists, like PHP Laravel's `View::exists`, use `laravel::view::exists("emails.welcome")`.

<a name="passing-data-to-views"></a>
## Passing Data to Views

Build the data with the `data!` macro, which takes the variables it names, `name => value` pairs, or, for names that aren't Rust identifiers, `"name" => value` pairs, as Inertia's `props!` does:

```rust
let users = users.all().await;

view("users.index", data! { users, title => "Users", "page-class" => "wide" })
```

The data may also be any type that derives `Serialize`, which keeps a view's data typed and in one place, as with [Inertia's props](inertia.md):

```rust
#[derive(Serialize)]
struct Dashboard {
    user: User,
    orders: Vec<Order>,
}

view("dashboard", Dashboard { user, orders })
```

The data must serialize to a map, as a struct or `data!` does, so each field becomes a variable. A value that can't be serialized, such as a map with compound keys, fails the render with a server error that names it.

<a name="sharing-data-with-all-views"></a>
### Sharing Data With All Views

To share data with every view your application renders, like PHP Laravel's `View::share`, share it in `with_views`, in `src/app.rs`, or through `app.views()` in a service provider's `register`:

```rust
Application::configure()
    .with_views(|views, config| {
        views.share("app_name", &config.app.name);
    })
```

Data that depends on the request, such as the signed-in user, is shared from a [middleware](middleware.md) with `laravel::view::share`, for the views of that request only:

```rust
impl Middleware for ShareUser {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::view::share("user", current_user(&request).await?);

        Ok(next.run(request).await)
    }
}
```

When names collide, a view's own data wins over the request's shared data, which wins over the application's.

<a name="passing-markup"></a>
### Passing Markup

Data is escaped when a template displays it. Markup your handler has built, such as HTML rendered from Markdown you trust, is given to the view with `with_html` instead. It's displayed as it is, like a PHP Laravel `HtmlString`, and takes the place of any data with the same name:

```rust
view("posts.show", data! { post }).with_html("body", markdown_to_html(&post.body))
```

```html
<article>{{ body }}</article>
```

> [!WARNING]
> Only pass markup you trust this way. Anything a user typed could inject scripts into your page.

<a name="rendering-fragments"></a>
## Rendering Fragments

An application can request one part of a page rather than all of it, such as the results of a search. Render just that part by naming its block with `fragment`, so one view serves both the whole page and the part:

```html
<!-- resources/views/users/index.html -->

{% extends "layouts.app" %}

{% block content %}
    <form method="GET" action="/users">
        <input type="search" name="q">
        <button type="submit">Search</button>
    </form>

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
pub async fn index(users: Inject<Users>, request: Request) -> View {
    let users = users.search(request.query("q").unwrap_or_default()).await;

    view("users.index", data! { users })
        .fragment_if(request.query("fragment").as_deref() == Some("results"), "results")
}
```

The form requests `/users?q=Alice` and receives the whole page. A client requesting `/users?q=Alice&fragment=results` receives only the `results` block; inserting that HTML into the page is the client's responsibility. Use `.fragment("results")` when a handler always returns that block, or `fragment_if` to choose between the block and the whole page. The query parameter makes the response choice explicit in the URL.

<a name="reloading-views"></a>
## Reloading Views

In [debug mode](configuration.md), views are read every time they render, so a change shows up when you refresh, without restarting your application. Otherwise, each view is read and compiled once, the first time it renders, and kept: in production, views only change with a deploy, which restarts the application.

<a name="views-from-packages"></a>
## Views From Packages

A package embeds its views in the binary with `laravel::embed!`, and registers them under a namespace through `app.views()` in its service provider's `register`, like PHP Laravel's `loadViewsFrom`:

```rust
fn register(&self, app: &mut Registrar) {
    app.views().namespace("billing", laravel::embed!("resources/views"));
}
```

Its views are named with the namespace: `billing::invoice` is the package's `resources/views/invoice.html`. An application changes a package's view by putting its own in `resources/views/vendor/billing`, which Laravel Omega looks in first, as PHP Laravel does.

A PHP Laravel package's views are deployed with your application, in `vendor/`. A Rust binary is deployed without its dependencies' sources, so a package's views are compiled into it instead, and a deployed binary always has them. In [debug mode](#reloading-views), while the package's directory exists, as it does on the machine that built your application, they're read from there instead, so a package's author sees their edits without a rebuild.

`namespace` takes a directory too, such as `views.namespace("mail", "resources/mail")`, for views of your application's own that live outside `resources/views`.

<a name="testing-views"></a>
## Testing Views

In [HTTP tests](testing.md), a response that rendered a view knows which, and with what data:

```rust
app.get("/users")
    .await
    .assert_view_is("users.index")
    .assert_view_has("users", ["Taylor", "Abigail"])
    .assert_view_missing("errors");
```

`assert_view_has` compares the view's own data, as it would be serialized, not what's [shared](#sharing-data-with-all-views) with every view.

<a name="other-template-engines"></a>
## Other Template Engines

Each view is rendered by the engine for its file's extension. MiniJinja renders `.html` views, and a package may add an engine for another kind of template, such as `.tera` files, by implementing `laravel::view::Engine`:

```rust
use laravel::view::{Engine, Html, Template};

pub struct Tera { /* ... */ }

impl Engine for Tera {
    fn render(&self, template: &Template<'_>) -> laravel::Result<Html> {
        // Render `template.source()?` with `template.data()`, and only
        // `template.block()` when one is asked for.
    }
}
```

```rust
fn register(&self, app: &mut Registrar) {
    app.views().engine("tera", Tera::new());
}
```

A view named without its extension, such as `users.index`, is looked for with the most recently added engine's extension first, then the others. MiniJinja may be registered for other extensions too, such as `views.engine("jinja", MiniJinja::new())`.

What an engine is given:

- `template.source()` is the template itself. Read templates with it, and the templates they refer to with `ViewFile::contents`, never from their paths: a package's views are embedded in the binary, and `template.path()` is only where they came from, for messages.
- `template.data()` is the view's data, with everything shared merged in. `template.data_layers()` gives the three layers instead, for engines that can layer them without copying: the application's never changes, so it can be converted once.
- `template.finder()` finds the templates a template refers to, by their view names, and lists the views directories and namespaces, for engines that load every template up front.
- `template.markup()` is the markup given with `with_html`, which the engine must display as it is.
- `template.session()` is the request's session, for a `session(..)` helper of the engine's own, on routes that start one.
- `template.debug()` says whether to read templates again on every render.

Errors in a template should be `laravel::view::TemplateError`s, with the template's file, line and contents, so the [debug page](errors.md#debug-mode) shows the template's source around the line: `TemplateError::new(message, template.path()).line(line).contents(template.source()?)`. The contents matter for views embedded in a binary, whose file may not be on disk. Engines should also offer templates Laravel Omega's helpers, in their own syntax: `laravel::view::vite`, `laravel::view::vite_react_refresh`, `laravel::view::js`, `laravel::url::to`, `laravel::url::vendor_asset`, `laravel::session::csrf_token`, `laravel::session::csrf_field`, the session's values and old input, from `template.session()`, and `laravel::view::Attributes` for components' attributes.

To drop MiniJinja entirely, turn off Laravel Omega's default features and keep the ones you use: `laravel-omega = { path = "../omega-framework", default-features = false, features = ["inertia"] }`.

<a name="coming-from-laravel"></a>
## Coming From PHP Laravel

| PHP Laravel | Laravel Omega |
| --- | --- |
| `view('users.index', [...])` | `view("users.index", data! { .. })` |
| `view(...)->with('key', $value)` | `data! { key => value }`, or `with_html` for markup |
| `new HtmlString($html)` | `with_html("name", Html::raw(html))` |
| `View::share('key', $value)` | `views.share("key", value)`, or `laravel::view::share(..)` for one request |
| `View::exists('users.index')` | `laravel::view::exists("users.index")` |
| `$this->loadViewsFrom(...)` | `app.views().namespace("billing", laravel::embed!("resources/views"))`, in a provider's `register` |
| `View::addExtension(...)` | `views.engine("ext", engine)` |
| `assertViewIs`, `assertViewHas`, `assertViewMissing` | `assert_view_is`, `assert_view_has`, `assert_view_missing` |

For Blade's syntax, see [Coming From Blade](templates.md#coming-from-blade).

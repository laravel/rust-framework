# Inertia

- [Introduction](#introduction)
- [The Inertia middleware](#the-inertia-middleware)
    - [Shared data](#shared-data)
- [Rendering pages](#rendering-pages)
    - [Props](#props)
    - [Lazy, deferred, and other props](#lazy-deferred-and-other-props)
- [Forms](#forms)
    - [Validation errors](#validation-errors)
    - [Flash data](#flash-data)
    - [Redirects](#redirects)
- [Error pages](#error-pages)
    - [Rendering an error as a page](#rendering-an-error-as-a-page)
- [The root view](#the-root-view)
    - [Rendering the root view yourself](#rendering-the-root-view-yourself)
- [Asset versioning](#asset-versioning)
- [Server-side rendering](#server-side-rendering)
- [Testing pages](#testing-pages)

<a name="introduction"></a>
## Introduction

[Inertia](https://inertiajs.com) lets you build a modern single-page application with React, Vue, or Svelte, while keeping the routing, controllers, and data loading of a classic server-side application. There's no API to build. Your handlers render page components and pass the data they need as props.

Inertia support is built into Laravel Omega and on by default. The [application skeleton](installation.md) comes set up with React, TypeScript, Tailwind, and Vite Plus, so you can start building pages right away.

<a name="the-inertia-middleware"></a>
## The Inertia middleware

Your application has a `HandleInertiaRequests` middleware in `src/http/middleware`. You customize Inertia by implementing methods of the `inertia::Middleware` trait, and each method has a default:

```rust
use laravel::http::Request;
use laravel::inertia::{self, Props, props};

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, _request: &Request) -> laravel::Result<Props> {
        Ok(props! {
            name => laravel::config().app.name.clone(),
        })
    }

    // fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> { page.view("app").render() }
    // fn version(&self) -> Option<String> { /* the Vite manifest's hash */ }
    // fn configure(&self, config: inertia::Config) -> inertia::Config { config }
}
```

The skeleton adds the middleware to the `web` [middleware group](middleware.md#middleware-groups) in `src/app.rs`:

```rust
.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(inertia::middleware(HandleInertiaRequests));
    });
})
```

`inertia::middleware` keeps your middleware's own type, so `web.remove::<HandleInertiaRequests>()` still finds it and `route:list` shows it by name.

<a name="shared-data"></a>
### Shared data

Every page receives the props that `share` returns, so `share` is the place for data your layouts need, such as the application's name or the signed-in user. It's asynchronous, so it may load data, and it returns a `laravel::Result`, so `?` works inside it.

`share` runs on every request, before your handler and before any middleware added to the `web` group after Inertia's. It sees the request as it arrived, which is what you want for a status message that the previous request flashed. A value your handler changes, or one that's expensive to compute, belongs in a [lazy](#lazy-deferred-and-other-props) prop, which Inertia computes when a page renders. Clones of the session share its data, so a lazy prop can keep one:

```rust
async fn share(&self, request: &Request) -> laravel::Result<Props> {
    let session = request.session()?.clone();

    Ok(props! {
        status => session.get::<String>("status"),
        cartCount => inertia::lazy(move || async move {
            session.get::<Vec<String>>("cart").unwrap_or_default().len()
        }),
    })
}
```

To share the logged-in user, call [`request.user()`](authentication.md#retrieving-the-logged-in-user). Pages receive `null` for a guest:

```rust
async fn share(&self, request: &Request) -> laravel::Result<Props> {
    let user: Option<User> = request.user().await?;

    Ok(props! {
        auth => json!({ "user": user }),
    })
}
```

Your user type must implement `Serialize`. Mark its password and remember token `#[serde(skip_serializing)]`, so pages never receive them:

```rust
use laravel::hash::PasswordHash;
use serde::Serialize;

#[derive(Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip_serializing)]
    pub password: Option<PasswordHash>,
    #[serde(skip_serializing)]
    pub remember_token: Option<String>,
}
```

`share` reads the user before your handler runs. After a login or logout, the handler redirects, so the next page shares the new user.

When `share` fails, the request fails with it. The error renders the same way as errors outside Inertia, with your [error views](errors.md#error-pages) or the built-in page, instead of as your Inertia [error page](#error-pages), because that page would share the same props. JSON requests still get JSON, and failures still get the debug page in debug mode.

<a name="rendering-pages"></a>
## Rendering pages

To render a page, call `inertia::render` with a page component's name and its props:

```rust
use laravel::inertia::{self, Response, props};

pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;

    inertia::render("Users/Show", props! { user })
}
```

`inertia::render`, `inertia::flash`, and `inertia::location` work with the current request's Inertia, so your handler doesn't need to take it as an argument. On a route without Inertia's middleware, such as an `api` route, they return a server error. For Inertia's other options, such as `clear_history` and `encrypt_history`, take the request's `Inertia` as a handler argument.

Page components live in `resources/js/pages`, so `Users/Show` renders `resources/js/pages/Users/Show.tsx`.

A page with no props of its own, besides the shared ones, doesn't need a handler: [`route.inertia("/about", "About")`](routing.md#view-and-inertia-routes) renders the `About` component.

<a name="props"></a>
### Props

Build props with the `props!` macro, which works like `data!` for views. It takes variables by name and `name => value` pairs. Quote a key that isn't a Rust identifier, such as a "dot" notation path for nested props:

```rust
inertia::render("Users/Show", props! { user, can_edit => true, "auth.permissions" => ["edit"] })
```

A key is the name as you write it, so `can_edit` stays `can_edit`. When a page expects camelCase, write `canEdit => can_edit`.

An `if` block adds its props only when its condition holds. `else if`, `else`, and `if let` work as they do in Rust:

```rust
inertia::render("Users/Show", props! {
    user,
    if user.is_admin {
        stats => inertia::defer(|| async { load_stats().await }),
    }
    if let Some(team) = user.team {
        team,
    }
})
```

A prop in a block whose condition doesn't hold isn't sent at all, unlike an `Option` prop, which is sent as `null`.

You may also use any `Serialize` struct:

```rust
#[derive(Serialize)]
struct ShowProps {
    user: User,
    can_edit: bool,
}

inertia::render("Users/Show", ShowProps { user, can_edit: true })
```

A struct documents what each page receives, and you can mirror it in the page component's TypeScript types.

<a name="lazy-deferred-and-other-props"></a>
### Lazy, deferred, and other props

Inertia's prop types control when a prop's data loads and how the client combines it:

| Prop | Behavior |
| --- | --- |
| `inertia::lazy(\|\| async { .. })` | Computed only when the prop is part of the response. |
| `inertia::optional(..)` | Sent only when a partial reload asks for it. |
| `inertia::defer(..)` | Left out of the first render. The page fetches it right after. |
| `inertia::always(value)` | Sent with every response, even partial reloads that didn't ask for it. |
| `inertia::merge(value)` | Appended to its existing value on the page, as in "load more" lists. |
| `inertia::once(..)` | Resolved once and remembered by the page. |
| `inertia::scroll(paginator)` | A page of results for Inertia's `<InfiniteScroll>`. |

```rust
inertia::render("Dashboard", props! {
    user,
    stats => inertia::defer(|| async { load_stats().await }),
    plans => inertia::once(|| async { load_plans().await }),
})
```

Sibling props resolve concurrently. See the [Inertia library's documentation](https://github.com/inertiajs/inertia-omega#props) for every option.

For a prop that may fail, use `inertia::try_lazy`, whose callback returns a `laravel::Result`. Laravel Omega handles its error the same way as an error your handler returns, so `abort` works inside it too. To keep a failing prop from failing the whole page, mark it `.rescue()`. The response then tells Inertia's client that the prop failed.

```rust
"invoice" => inertia::try_lazy(move || async move {
    Invoice::find(id).await?.or_abort(404)
}),
```

<a name="forms"></a>
## Forms

<a name="validation-errors"></a>
### Validation errors

Validate with [typed validation](validation.md), using `Valid<T>` or `request.validate::<T>().await?`. When validation fails, Laravel Omega redirects the user back, and the errors arrive in the page's `errors` prop. Inertia's form helpers read them from there and keep their own input state.

For errors you discover in the handler itself, return them with `invalid!`, which redirects back the same way:

```rust
use laravel::validation::invalid;

invalid!(name => "This name is already in use.");
```

> [!NOTE]
> Inertia's own `back_with_errors` and `ValidationErrors` are for plain Axum applications and the `validator` and `garde` integrations. In Laravel Omega, use `Redirect::back().with_errors(..)`.

<a name="flash-data"></a>
### Flash data

Flash data reaches the next page in its `flash` field instead of its props, so the browser's history doesn't keep it. Use it for notifications such as toasts:

```rust
inertia::flash("toast", "User created!")?;

Ok(Redirect::back())
```

The value can be anything that serializes to JSON. If serialization fails, as it does for a map with keys that aren't strings, `flash` returns an error, so the request fails instead of losing the message.

<a name="redirects"></a>
### Redirects

Redirect with [`Redirect`](responses.md#redirects), as you would anywhere else. Inertia needs a `303` redirect after a `PUT`, `PATCH`, or `DELETE` request so the browser follows it with a `GET`. Laravel Omega turns a `302` after those requests into a `303` for you.

To send the user to an external URL or force a full page load, use `location`:

```rust
inertia::location("https://billing.stripe.com/...")
```

<a name="error-pages"></a>
## Error pages

Your application's errors may render as an Inertia page, so they share your layout. Return the page component's name from your middleware's `error_page` method, as the skeleton does:

```rust
impl inertia::Middleware for HandleInertiaRequests {
    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
```

The `Error` component receives `status` and `message` props, along with your shared props. Requests that expect JSON still get JSON, and failures in [debug mode](errors.md#debug-mode) still show the debug page. To render "not found" pages with it too, add a fallback route to your web routes: `route.fallback(|| async { laravel::abort(404) })`.

<a name="rendering-an-error-as-a-page"></a>
### Rendering an error as a page

To give one type of error a page of its own, such as a declined card with a link to update it, register a [renderer](errors.md#rendering-errors) that renders it with the request's Inertia:

```rust
Application::configure()
    .with_exceptions(|exceptions, _| {
        exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
            if request.expects_json() {
                return Some((status, Json(json!({ "message": error.to_string(), "code": error.code }))).into_response());
            }

            let page = request.inertia()?.render("Billing/CardDeclined", props! { code => error.code });

            Some((status, page).into_response())
        });
    })
```

`request.inertia()` is `None` on routes without Inertia's middleware, so `?` leaves those errors to the default rendering. `request.expects_json()` is true for every request to an `api` route, so those get JSON too.

<a name="the-root-view"></a>
## The root view

The first visit to your application renders the root view, the HTML document your pages live in. By default, it's the `app` [view](views.md) in `resources/views/app.html`:

```html
<!DOCTYPE html>
<html lang="en">
    <head>
        <meta charset="utf-8">
        {{ vite_react_refresh() }}
        {{ vite("resources/js/app.tsx", "resources/js/pages/" ~ page.component ~ ".tsx") }}
        {{ inertia_head }}
    </head>
    <body>
        {{ inertia }}
    </body>
</html>
```

| In the root view | What it renders |
| --- | --- |
| `{{ inertia }}` | The page itself. |
| `{{ inertia_head }}` | The `<head>` tags of a server-side rendered page, or a `<title>` with your application's name. |
| `{{ page }}` | The page object, with its `component`, `props`, `url`, and `version`. |
| `{{ vite(...) }}` | The asset tags for your Vite entry points. |
| `{{ vite_react_refresh() }}` | React Fast Refresh, while Vite's development server runs. |

The root view is a view like any other. It sees the data [shared with every view](views.md#sharing-data-with-all-views), it may extend a layout, and mistakes in it show on the debug page with their file and line. You may also pass it data for a single response with `with_view_data`:

```rust
inertia::render("Dashboard", props! {})?.with_view_data("theme", "dark")
```

<a name="rendering-the-root-view-yourself"></a>
### Rendering the root view yourself

Your middleware's `root_view` method renders the root view, so you decide how it renders. To use another view, give its name to `page.view(..)`:

```rust
use laravel::inertia::RootPage;

impl inertia::Middleware for HandleInertiaRequests {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        page.view("layouts.inertia").render()
    }
}
```

`RootPage` also exposes the parts themselves, `page.head()`, `page.body()`, and `page.page()`, so you can build the document without the view system at all:

```rust
fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
    Ok(Html::raw(format!(
        "<!DOCTYPE html><html><head>{}</head><body>{}</body></html>",
        page.head(),
        page.body(),
    )))
}
```

Assets come from Vite's development server while it runs, and from your build's manifest otherwise. In [debug mode](configuration.md#debug-mode), Laravel Omega checks the root view, the manifest, and Vite's `public/hot` file on every request, so you never need to restart after editing the root view, rebuilding, or starting Vite. Outside debug mode, it reads them once, so restart your application after rebuilding your assets.

<a name="asset-versioning"></a>
## Asset versioning

When you deploy new assets, Inertia reloads the page on the next visit so users pick them up. By default, the asset version is a hash of your Vite manifest, so every new build gets a new version without any work from you. To use a version of your own, return it from your middleware's `version` method.

<a name="server-side-rendering"></a>
## Server-side rendering

Server-side rendering pre-renders your pages on the server, so the first visit arrives as complete HTML. Pages appear sooner, and search engines can read them without running JavaScript. SSR is off by default in the skeleton. Turn it on with `INERTIA_SSR=true`.

In development, Vite renders your pages. In production, build the SSR bundle with `npm run build:ssr` and run it alongside your application with `node bootstrap/ssr/app.js`. Build it before starting your application, because outside debug mode Laravel Omega checks for the bundle only once.

If the SSR server is down or a page fails to render, the page renders in the browser instead. A slow SSR server can still delay the response until its timeout.

<a name="testing-pages"></a>
## Testing pages

In your [HTTP tests](testing.md), use `assert_inertia` to assert on the page that a response rendered:

```rust
app.get("/users/1")
    .await
    .assert_inertia()
    .component("Users/Show")
    .has("user")
    .equals("user.name", "Taylor")
    .missing("user.password");
```

You may also assert on counts with `has_count`, on deferred props with `deferred`, and on flash data with `flash`.

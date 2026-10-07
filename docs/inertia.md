# Inertia

- [Introduction](#introduction)
- [The Inertia Middleware](#the-inertia-middleware)
    - [Shared Data](#shared-data)
- [Rendering Pages](#rendering-pages)
    - [Props](#props)
    - [Lazy, Deferred and Other Props](#lazy-deferred-and-other-props)
- [Forms](#forms)
    - [Validation Errors](#validation-errors)
    - [Flash Data](#flash-data)
    - [Redirects](#redirects)
- [Error Pages](#error-pages)
    - [Rendering an Error as a Page](#rendering-an-error-as-a-page)
- [The Root View](#the-root-view)
    - [Rendering the Root View Yourself](#rendering-the-root-view-yourself)
- [Asset Versioning](#asset-versioning)
- [Server-Side Rendering](#server-side-rendering)
- [Testing Pages](#testing-pages)

<a name="introduction"></a>
## Introduction

[Inertia](https://inertiajs.com) lets you build a modern single-page application with React, Vue or Svelte, while keeping the routing, controllers and data loading of a classic server-side application. There's no API to build: your handlers render page components, with the data they need as props.

Laravel Omega's Inertia support is first-party and on by default, and the [application skeleton](installation.md) is set up with React, TypeScript, Tailwind and Vite Plus, so you can start building pages right away.

<a name="the-inertia-middleware"></a>
## The Inertia Middleware

Just like a PHP Laravel application, a Laravel Omega application has a `HandleInertiaRequests` middleware, in `src/http/middleware`. You customize Inertia by implementing the methods of the `inertia::Middleware` trait, each of which has a sensible default:

```rust
use laravel::Request;
use laravel::inertia::{self, Props, props};

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    fn share(&self, _request: &Request) -> Props {
        props! {
            "name" => laravel::config().app.name.clone(),
        }
    }

    // fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> { page.view("app").render() }
    // fn version(&self) -> Option<String> { /* the Vite manifest's hash */ }
    // fn configure(&self, config: inertia::Config) -> inertia::Config { config }
}
```

The middleware is added to the `web` [middleware group](middleware.md#middleware-groups) in `src/app.rs`, with `inertia::middleware`:

```rust
.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(inertia::middleware(HandleInertiaRequests));
    });
})
```

It's still known by its own type, so `web.remove::<HandleInertiaRequests>()` finds it, and `route:list` lists it by name.

<a name="shared-data"></a>
### Shared Data

The props returned by `share` are shared with every page, which makes it useful for data your layouts need, such as the application's name or the signed-in user. It runs on every request, so make anything expensive [lazy](#lazy-deferred-and-other-props).

<a name="rendering-pages"></a>
## Rendering Pages

Handlers take an `Inertia` argument, and render a page component by name, with its props:

```rust
use laravel::inertia::{Inertia, Response, props};

pub async fn show(inertia: Inertia, users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;

    Ok(inertia.render("Users/Show", props! { "user" => user }))
}
```

The page component is found in `resources/js/pages`, so `Users/Show` renders `resources/js/pages/Users/Show.tsx`.

<a name="props"></a>
### Props

Props can be built with the `props!` macro, where keys may use "dot" notation to build nested props, or with any `Serialize` struct:

```rust
#[derive(Serialize)]
struct ShowProps {
    user: User,
    can_edit: bool,
}

inertia.render("Users/Show", ShowProps { user, can_edit: true })
```

A struct documents exactly what each page receives. With `props!`, [Wayfinder](wayfinder.md#page-types) writes the page component's TypeScript types for you.

<a name="lazy-deferred-and-other-props"></a>
### Lazy, Deferred and Other Props

Use these prop types to control when data is loaded and how the client combines it:

| Prop | Behavior |
| --- | --- |
| `inertia::lazy(\|\| async { .. })` | Computed only when the prop is part of the response. |
| `inertia::optional(..)` | Only sent when a partial reload asks for it. |
| `inertia::defer(..)` | Left out of the first render; the page fetches it right after. |
| `inertia::always(value)` | Sent with every response, even partial reloads that didn't ask for it. |
| `inertia::merge(value)` | Appended to its value on the page, such as for "load more" lists. |
| `inertia::once(..)` | Resolved once, and remembered by the page. |
| `inertia::scroll(paginator)` | A page of results for Inertia's `<InfiniteScroll>`. |

```rust
inertia.render("Dashboard", props! {
    "user" => user,
    "stats" => inertia::defer(|| async { load_stats().await }),
    "plans" => inertia::once(|| async { load_plans().await }),
})
```

Sibling props resolve concurrently, so independent lookups can overlap rather than run one after another. See the [Inertia library's documentation](../../inertia-omega/README.md#props) for every option.

A prop that may fail is made with `inertia::try_lazy`, whose callback returns a `laravel::Result`. Its error is handled like one returned from the handler: it's reported if it's a failure and rendered as an [error page](#error-pages), so `abort` works inside it too. A prop marked `.rescue()` doesn't fail the page; Inertia's client learns it failed instead.

```rust
"invoice" => inertia::try_lazy(move || async move {
    Invoice::find(id).await?.or_abort(404)
}),
```

<a name="forms"></a>
## Forms

<a name="validation-errors"></a>
### Validation Errors

Use [typed validation](validation.md) with `Valid<T>`, or call `request.validate::<T>().await?`. Failed validation redirects back with errors, shared through the page's `errors` prop for Inertia's form helpers. Old input is flashed without passwords; Inertia's form helpers retain their client-side input state.

For errors discovered in the handler, use Laravel Omega's redirect:

```rust
use laravel::validation::InvalidInput;

let errors = InvalidInput::new().with("name", "This name is already in use.");
return Ok(Redirect::back().with_errors(errors));
```

Inertia's `back_with_errors` and `ValidationErrors` remain available for plain Axum applications and the existing `validator` and `garde` integrations.

<a name="flash-data"></a>
### Flash Data

Inertia's flash data is delivered to the next page in its `flash` field rather than its props, so it isn't kept in the browser's history. Use it for notifications such as toasts:

```rust
inertia.flash("toast", "User created!");
```

<a name="redirects"></a>
### Redirects

Redirect with Laravel Omega's [`Redirect`](responses.md#redirects), as you would anywhere else. Inertia needs a `303` redirect after a `PUT`, `PATCH` or `DELETE` request, so the browser follows it with a `GET`, and Laravel Omega takes care of that for you: a `302` redirect after one of those requests is turned into a `303`, whichever code made it.

To send the user to an external URL, or to force a full page load, use `location`:

```rust
inertia.location("https://billing.stripe.com/...")
```

<a name="error-pages"></a>
## Error Pages

Your application's errors can render as an Inertia page, so they share your layout. Return the page component's name from your middleware's `error_page` method, as the application skeleton does:

```rust
impl inertia::Middleware for HandleInertiaRequests {
    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
```

The `Error` component receives `status` and `message` props, along with your shared props. Requests that expect JSON still get JSON, and failures in [debug mode](errors.md#debug-mode) still get the debug page. To render unknown pages with it too, add a fallback route to your web routes: `route.fallback(|| async { laravel::abort(404) })`.

<a name="rendering-an-error-as-a-page"></a>
### Rendering an Error as a Page

To render one type of error as a page of its own, such as a declined card with a link to update it, register a [renderer](errors.md#rendering-errors) that renders it with the request's Inertia:

```rust
Application::configure()
    .with_exceptions(|exceptions, _| {
        exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
            if request.expects_json() {
                return Some((status, Json(json!({ "message": error.to_string(), "code": error.code }))).into_response());
            }

            let page = request.inertia()?.render("Billing/CardDeclined", props! { "code" => error.code });

            Some((status, page).into_response())
        });
    })
```

`request.inertia()` is `None` on routes without Inertia's middleware, so `?` leaves those errors to the default rendering. Requests that expect JSON, including every request to an `api` route, get JSON instead of the page.

<a name="the-root-view"></a>
## The Root View

The first visit to your application renders the root view: the HTML document your pages render in. By default, it's the [view](views.md) `app`, `resources/views/app.html`, and it's given the page:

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

| PHP Laravel | Laravel Omega | What it renders |
| --- | --- | --- |
| `@inertia` | `{{ inertia }}` | The page itself. |
| `@inertiaHead` | `{{ inertia_head }}` | The `<head>` tags of a server-side rendered page, or a `<title>` with your application's name. |
| `$page` | `{{ page }}` | The page object, with its `component`, `props`, `url` and `version`. |
| `@vite([...])` | `{{ vite(...) }}` | The asset tags for your Vite entry points. |
| `@viteReactRefresh` | `{{ vite_react_refresh() }}` | React Fast Refresh, while Vite's development server runs. |

It's a view like any other: it sees the data [shared with every view](views.md#sharing-data-with-all-views), it may extend a layout, and a mistake in it shows on the debug page, with its file and line. Data given with a response's `with_view_data` is there too, as in PHP Laravel:

```rust
inertia.render("Dashboard", props! {}).with_view_data("theme", "dark")
```

<a name="rendering-the-root-view-yourself"></a>
### Rendering the Root View Yourself

The root view is rendered by your middleware's `root_view` method, so you may render it however you like. To use another view, give `page.view(..)` its name, and it's given the page the same way:

```rust
use laravel::inertia::RootPage;

impl inertia::Middleware for HandleInertiaRequests {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        page.view("layouts.inertia").render()
    }
}
```

`RootPage` also has the parts themselves, `page.head()`, `page.body()` and `page.page()`, for a root view built without the view system at all, such as by an application that doesn't use Laravel Omega's view engine:

```rust
fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
    Ok(Html::raw(format!(
        "<!DOCTYPE html><html><head>{}</head><body>{}</body></html>",
        page.head(),
        page.body(),
    )))
}
```

Assets come from Vite's development server while it runs, and from your build's manifest otherwise. In [debug mode](configuration.md#debug-mode), the root view, the manifest and Vite's `public/hot` file are checked for changes on every request, so there's no need to restart your application when you edit the root view, rebuild, or start Vite. Otherwise, each is read once: in production they only change with a deploy, so Laravel Omega doesn't check them on every request. Restart your application after rebuilding your assets.

<a name="asset-versioning"></a>
## Asset Versioning

When the asset version changes, the next Inertia visit reloads the document to pick up the new assets.

By default, the asset version is a hash of your Vite build's manifest, so a new build is a new version, with nothing for you to do. To use a version of your own, return it from your middleware's `version` method.

<a name="server-side-rendering"></a>
## Server-Side Rendering

Server-side rendering pre-renders your pages on the server, so the first visit arrives as complete HTML: faster to appear, and friendlier to search engines. SSR is off by default in the skeleton. Turn it on with `INERTIA_SSR=true`.

In development, pages are rendered through Vite. In production, build the SSR bundle with `npm run build:ssr`, and run it alongside your application with `node bootstrap/ssr/app.js`. Build it before starting your application: outside debug mode, Laravel Omega checks for the bundle once. If the SSR server is down, or a page fails to render, the page is rendered in the browser instead. This fallback handles SSR failures, though a slow SSR server can delay the response until its timeout.

<a name="testing-pages"></a>
## Testing Pages

[HTTP tests](testing.md) can assert on the page a response rendered, with `assert_inertia`:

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

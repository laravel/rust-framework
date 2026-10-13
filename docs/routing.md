# Routing

- [Basic Routing](#basic-routing)
    - [The Default Route Files](#the-default-route-files)
    - [Available Router Methods](#available-router-methods)
    - [Redirect Routes](#redirect-routes)
- [Route Parameters](#route-parameters)
    - [Optional Parameters](#optional-parameters)
- [Routes Are Identified by Their Handlers](#routes-are-identified-by-their-handlers)
- [Route Groups](#route-groups)
    - [Prefixes](#prefixes)
    - [Middleware](#middleware)
    - [Domain Routing](#domain-routing)
- [Fallback Routes](#fallback-routes)
- [The Health Route](#the-health-route)
- [Static Files](#static-files)
- [Form Method Spoofing](#form-method-spoofing)
- [Accessing the Current Route](#accessing-the-current-route)
- [CORS](#cors)
- [Checking Your Routes](#checking-your-routes)
- [Listing Your Routes](#listing-your-routes)

<a name="basic-routing"></a>
## Basic Routing

A route pairs a URI with a handler:

```rust
use laravel::routing::Router;

pub fn routes(route: &mut Router) {
    route.get("/greeting", || async { "Hello World" });
}
```

A handler is an async function, whose arguments are extractors (such as the [request](requests.md), a [service](container.md) or [path parameters](#route-parameters)) and whose return value is a [response](responses.md). Most handlers live in [`src/http/handlers`](handlers.md):

```rust
use crate::http::handlers::users;

pub fn routes(route: &mut Router) {
    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.post("/users", users::store);
}
```

A trailing slash doesn't matter: `/users/` reaches the `/users` route, as in PHP Laravel.

<a name="the-default-route-files"></a>
### The Default Route Files

Route files are plain functions that receive a `Router`. They're registered in `src/app.rs`:

```rust
Application::configure()
    .with_routing(|routing, _| {
        routing
            .web(routes::web::routes)
            .api(routes::api::routes);
    })
```

Routes registered with `web` run the `web` [middleware group](middleware.md#middleware-groups), which provides features like sessions, encrypted cookies and [CSRF protection](csrf.md). Most of your application's pages are defined here.

Routes registered with `api` are stateless and run the `api` middleware group. Their URIs are prefixed with `/api` automatically, so a route for `/users` responds to `/api/users`. You may change the prefix with `api_prefix`:

```rust
routing.api(routes::api::routes).api_prefix("/api/v1");
```

Routes registered with `routes` run neither group.

The closure's second argument is your application's final configuration, so you may register routes only when they're enabled:

```rust
.with_routing(|routing, config| {
    routing.web(routes::web::routes);

    if config.app.debug {
        routing.web(routes::debug::routes);
    }
})
```

<a name="available-router-methods"></a>
### Available Router Methods

The router supports the standard HTTP methods:

```rust
route.get(uri, handler);
route.post(uri, handler);
route.put(uri, handler);
route.patch(uri, handler);
route.delete(uri, handler);
route.options(uri, handler);
```

A `GET` route also responds to `HEAD`. Use `on` for several methods, or `any` for all of the methods above, along with `HEAD`:

```rust
use laravel::http::Method;

route.on(&[Method::GET, Method::POST], "/", handler);
route.any("/", handler);
```

<a name="redirect-routes"></a>
### Redirect Routes

For a route that simply redirects, use `redirect`:

```rust
route.redirect("/here", "/there");
```

By default, it returns a `302` status code. To redirect permanently, with a `301`, use `permanent_redirect`:

```rust
route.permanent_redirect("/here", "/there");
```

The destination may use the route's parameters, which are filled in from the request:

```rust
route.permanent_redirect("/posts/{post}", "/articles/{post}");
route.permanent_redirect("/blog/{*slug}", "https://blog.example.com/{*slug}");
```

<a name="route-parameters"></a>
## Route Parameters

Sometimes you will need to capture segments of the URI within your route. For example, you may need to capture a user's ID from the URL. You may do so by defining route parameters, in braces:

```rust
route.get("/users/{user}", users::show);
route.get("/posts/{post}/comments/{comment}", comments::show);
```

Handlers receive them with the `Params` extractor, typed however you like:

```rust
use laravel::routing::Params;

pub async fn show(Params(id): Params<u64>) -> laravel::Result<Json<User>> {
    // ...
}

pub async fn show_comment(Params((post, comment)): Params<(u64, u64)>) -> String {
    format!("Comment {comment} on post {post}")
}
```

If a parameter doesn't parse into its type, such as `/users/taylor` for a `u64`, there's no such page, so the request is a `404` before your handler runs, as when a route's `where` constraint doesn't match in PHP Laravel. A type that doesn't fit the route at all, such as two values for one parameter, or a struct field the route has no parameter for, is a mistake in your code, so it's a `500` that names the problem. Laravel Omega's `Params` includes domain parameters and understands optional parameters. Axum's own `Path` reads only path parameters and rejects invalid values with a plain-text `400`.

A wildcard parameter, written `{*path}`, captures the rest of the URI, slashes and all:

```rust
route.get("/files/{*path}", files::show);
```

When several routes could match a URI, the most specific one wins, whatever order they're registered in: a static segment beats a parameter, which beats a wildcard. So `/users/create` reaches a `/users/create` route even if `/users/{user}` was registered first.

Middleware, which don't have extractors, can read a parameter from the request with `request.route("user")`.

<a name="optional-parameters"></a>
### Optional Parameters

Add `?` to a parameter's name to make its segment optional:

```rust
route.get("/archive/{year?}/{month?}", archive::show);
```

This route matches `/archive`, `/archive/2026` and `/archive/2026/10`. Optional parameters must occupy whole segments at the end of the URI; a required parameter or static segment cannot follow them.

Use a parameter struct with `Option` fields, and choose defaults in your handler:

```rust
use laravel::routing::Params;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct ArchiveParams {
    year: Option<u16>,
    month: Option<u8>,
}

pub async fn show(Params(params): Params<ArchiveParams>) -> String {
    match params.year {
        Some(year) => format!("Archive for {year}, month {:?}", params.month),
        None => "All archives".to_owned(),
    }
}
```

For a single optional parameter, `Params<Option<T>>` works too. Invalid values still return `404`. The route keeps one identity for URL generation and `route:list`, regardless of which optional segments were present. An explicit route that duplicates one of its paths for the same method is rejected at startup.

<a name="routes-are-identified-by-their-handlers"></a>
## Routes Are Identified by Their Handlers

In PHP Laravel, you give a route a name, and generate URLs to it by that name. Laravel Omega routes don't have names. Instead, **a route is identified by its handler**:

```rust
let url = laravel::url::route(users::show, 1)?;          // http://localhost/users/1

Redirect::route(users::show, user.id)
```

This means there's nothing to keep in sync: when a route's URI changes, every link to it follows, and if you rename or remove its handler, every link to it fails to compile. Templates name the handler's path, such as `{{ route("users::show", user) }}`, as `route:list` prints it. See [URL Generation](urls.md) for the details.

<a name="route-groups"></a>
## Route Groups

Route groups allow you to share route attributes, such as middleware, across a large number of routes without needing to define those attributes on each individual route.

<a name="prefixes"></a>
### Prefixes

The `prefix` method prefixes each route in the group with a given URI:

```rust
route.prefix("/admin").group(|route| {
    route.get("/users", admin::users::index);       // matches "/admin/users"
});
```

Groups nest, and their prefixes combine.

<a name="middleware"></a>
### Middleware

To assign [middleware](middleware.md) to all routes within a group, use the `middleware` method before defining the group. Attributes can be combined:

```rust
route.prefix("/admin").middleware(EnsureAdmin).group(|route| {
    route.get("/", admin::dashboard);
    route.get("/reports", admin::reports);
});
```

Middleware can be assigned to a single route, too:

```rust
route.get("/profile", profile::show).middleware(Authenticate);
```

<a name="domain-routing"></a>
### Domain Routing

Use `domain` to restrict a group to a host, or capture whole host labels as parameters:

```rust
route.domain("admin.example.com").group(|route| {
    route.get("/dashboard", admin::dashboard);
});

route.domain("{account}.example.com").prefix("/admin").group(|route| {
    route.get("/users/{user}", users::show);
});
```

The second group matches `acme.example.com/admin/users/42`. Domain routes take precedence over routes without a domain. If several domain routes match, their registration order decides; register specific hosts before broader patterns. A route without a domain is available on every trusted host.

Domain parameters come before path parameters in `Params` tuples, or you may read them by name with a struct:

```rust
use laravel::routing::Params;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct UserParams {
    account: String,
    user: u64,
}

pub async fn show(Params(params): Params<UserParams>) -> String {
    format!("User {} in account {}", params.user, params.account)
}
```

Middleware can use `request.route("account")`. The matched route's domain pattern is available through `request.current_route().and_then(|route| route.domain())`. Parameter names must be distinct across the domain and path.

Patterns contain a host without a scheme or port. Host matching is case-insensitive, ignores the request's port, and uses trusted proxy information when configured. Captured labels are lowercase. Each domain parameter matches one nonempty label, so `{account}.example.com` does not match `example.com` or `a.b.example.com`.

Nested groups inherit their domain; calling `domain` in a nested group replaces it. Prefixes and middleware continue to compose normally. Domain routing does not change [trusted hosts](middleware.md#trusting-hosts): configure those too when serving domains outside your `APP_URL` and its subdomains. See [URL Generation](urls.md#domain-parameters) for links to domain routes.

<a name="fallback-routes"></a>
## Fallback Routes

Using the `fallback` method, you may define a route that will be executed when no other route matches the incoming request. Typically, unhandled requests automatically render a "404" page:

```rust
route.fallback(pages::not_found);
```

A fallback route in your web route file runs the `web` middleware group, like the file's other routes. The application skeleton uses that to render unknown pages as its Inertia [error page](errors.md#error-pages):

```rust
route.fallback(|| async { laravel::abort(404) });
```

In a group with a prefix, a fallback handles only the URIs under it, so your API's fallback handles `/api/..`, and your web routes' fallback everything else. `route:list` lists fallbacks at `{prefix}/{fallback}`. Unlike PHP Laravel's, which answer `GET` requests only, a fallback answers every method. A fallback in a domain group applies only to that domain and its prefix, after ordinary routes and static files have been checked.

<a name="the-health-route"></a>
## The Health Route

Load balancers, container orchestrators and uptime monitors check that your application is up by requesting a health route. The application skeleton answers one at `/up`, set in `src/app.rs`:

```rust
.with_routing(|routing, _| {
    routing
        .web(routes::web::routes)
        .api(routes::api::routes)
        .health("/up");
})
```

It responds `200` once your application has booted, and `503` if it couldn't, such as when a provider's `boot` failed.

The health route checks that the application booted; it doesn't continuously check the database or other dependencies. Use separate monitoring for those, and decide which checks your deployment needs before using them to steer traffic or restart instances.

If a database connection must succeed before the application serves requests, check it during boot, such as in its [singleton factory](container.md#singletons). A failed factory prevents this process from starting to serve:

```rust
app.singleton(|app| async move {
    let url = &app.config().section::<DatabaseConfig>().url;

    Ok(Database::connect(url).await?)
});
```

The kernel answers health checks itself, before any middleware. Load balancers often probe by IP address, which [trusted hosts](middleware.md#trusting-hosts) would reject, and their probes don't need sessions or cookies. They're also logged at the `debug` level rather than `info`, so a probe every few seconds doesn't drown out your requests.

<a name="static-files"></a>
## Static Files

Before a request reaches your fallback route, Laravel Omega looks for a matching file in your `public` directory, and serves it if there is one. That's where your images, favicon and built assets live. A request that matches neither a route nor a file is a `404`, and a request with the wrong method for a route is a `405`, with an `Allow` header listing the methods it takes. An `OPTIONS` request for a route that doesn't handle `OPTIONS` itself gets that `Allow` header with a `200`, as in PHP Laravel.

<a name="form-method-spoofing"></a>
## Form Method Spoofing

HTML forms do not support `PUT`, `PATCH`, or `DELETE` actions. So, when defining `PUT`, `PATCH`, or `DELETE` routes that are called from an HTML form, you will need to add a hidden `_method` field to the form. The value sent with the `_method` field will be used as the HTTP request method:

```html
<form action="/posts/1" method="POST">
    <input type="hidden" name="_method" value="DELETE">
    <input type="hidden" name="_token" value="...">
</form>
```

JavaScript clients may send an `X-HTTP-Method-Override` header instead. Only `POST` requests are spoofed, and only into `PUT`, `PATCH` or `DELETE`, so a spoofed request is still checked for [CSRF](csrf.md). The `_method` field works in forms that upload files too, and in the query string. JavaScript clients, including [Inertia](inertia.md), can send real `PUT`, `PATCH` and `DELETE` requests, including multipart uploads. They may also use `POST` with `_method` when they need form method spoofing. Method spoofing runs before routing, so in a form that uploads files, it only reads the fields before the first file, and leaves the upload for your route. Put `_method` before your file inputs, as `@method` usually is in PHP Laravel.

<a name="accessing-the-current-route"></a>
## Accessing the Current Route

Use `request.route("user")` to retrieve a domain or path parameter. It returns `None` when the parameter is absent or no route has matched.

The route that matched the request is available through `current_route`, which is handy in middleware:

```rust
if let Some(route) = request.current_route() {
    route.uri();        // "/users/{user}"
    route.handler();    // "app::http::handlers::users::show"
    route.param("user");
}

if request.route_is(users::show) {
    // ...
}
```

`current_route()` returns `None` before routing or when no route matched. Global middleware runs before routing; route middleware and handlers can inspect the matched route.

<a name="cors"></a>
## CORS

Laravel Omega answers cross-origin resource sharing (CORS) `OPTIONS` requests for you, with the values in the `cors` section of your [configuration](configuration.md). By default, any origin may call your API routes, the ones under `api/*`, and nothing else.

To change who may call your application, set the section in a config file:

```rust
use laravel::config::cors::Allowed;

pub fn configure(config: &mut Config, env: &Env) {
    config.cors.paths = vec!["api/*".to_owned(), "webhooks/*".to_owned()];
    config.cors.origins = Allowed::only(["https://app.example.com"]);
    config.cors.credentials = true;
}
```

| Field | What it allows | Default |
| --- | --- | --- |
| `paths` | The paths that answer cross-origin requests, where `*` is a wildcard | `api/*` |
| `origins` | The origins that may call your application, where `*` is a wildcard: `https://*.example.com` | any |
| `origin_patterns` | Regular expressions for other origins that may call it: `OriginPattern::new(r"https://pr-\d+\.preview\.dev")` | none |
| `methods` | The methods they may use | any |
| `headers` | The request headers they may send | any |
| `exposed_headers` | The response headers their JavaScript may read | none |
| `max_age` | How long browsers may cache a preflight's answer | none |
| `credentials` | Whether requests may carry cookies | `false` |

With `credentials` on, browsers refuse a wildcard, so "any" allows the requesting origin, method and headers instead. A list with `*` in it, as in PHP Laravel's `config/cors.php`, allows anything, too.

An origin pattern must match the whole origin, as if it began with `^` and ended with `$`. PHP Laravel's match anywhere unless they say otherwise, so there, one written as `example\.com` also allows `https://example.com.attacker.dev`.

<a name="checking-your-routes"></a>
## Checking Your Routes

Laravel Omega checks every route when the application starts. Two routes for the same method, domain and URI, or URIs the router can't tell apart, stop the application with a message listing every problem at once, like a compile error:

```text
The application's routes are invalid:
  - `GET /` is registered twice: by app::http::handlers::welcome::show and by app::http::handlers::home::index
```

Since your tests create the application too, a mistake in your routes fails your tests right away.

<a name="listing-your-routes"></a>
## Listing Your Routes

The `route:list` [console command](console.md) provides an overview of all of the routes defined by your application:

```shell
cargo run -- route:list
```

Each route's domain and logical URI pattern are included, with a `domain` field in JSON (`null` for routes on any host). Add `-v` to see each route's middleware, `--json` for machine-readable output, and `--path=admin` or `--handler=users` to filter the list.

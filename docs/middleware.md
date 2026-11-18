# Middleware

- [Introduction](#introduction)
- [Defining middleware](#defining-middleware)
    - [Middleware arguments](#middleware-arguments)
    - [Middleware and responses](#middleware-and-responses)
- [Registering middleware](#registering-middleware)
    - [Global middleware](#global-middleware)
    - [Assigning middleware to routes](#assigning-middleware-to-routes)
    - [Middleware groups](#middleware-groups)
    - [Excluding middleware](#excluding-middleware)
    - [Ordering](#ordering)
- [Middleware parameters](#middleware-parameters)
- [Laravel's default middleware](#laravels-default-middleware)
    - [Customizing the defaults](#customizing-the-defaults)
    - [Trusting proxies](#trusting-proxies)
    - [Trusting hosts](#trusting-hosts)
- [Limits](#limits)
    - [Body size](#body-size)
    - [Timeouts](#timeouts)
- [Cache headers](#cache-headers)
- [Tower layers](#tower-layers)

<a name="introduction"></a>
## Introduction

Middleware inspect and filter the HTTP requests that enter your application. For example, Laravel's `Authenticate` middleware sends guests to your login page and lets logged-in users through to your handler.

Each middleware wraps the rest of your application. It sees the request on the way in, may turn the request away with a redirect or an error response, and sees the response on the way out. Laravel's sessions, encrypted cookies, and CSRF protection are middleware too, and most applications [use them unchanged](#laravels-default-middleware). When you need a check of your own, you write an async function.

<a name="defining-middleware"></a>
## Defining middleware

A middleware is an async function marked with `#[middleware]`. It receives the `Request` and `Next`, which represents the rest of the middleware stack and your handler, and returns the `Response`.

Your application keeps its middleware in `src/http/middleware`, which starts with `HandleInertiaRequests` and an `example_middleware` function you may replace. This middleware checks for an API token header before passing the request on:

```rust
// src/http/middleware/mod.rs
use laravel::http::{Next, middleware};
use laravel::prelude::*;

#[middleware]
pub async fn ensure_token_is_valid(request: Request, next: Next) -> laravel::Result<Response> {
    if request.header("x-api-token") != Some("my-secret-token") {
        laravel::abort!(403);
    }

    Ok(next.run(request).await)
}
```

If the header doesn't match, `abort!` stops the request and returns a `403` [error response](errors.md). Otherwise, `next.run(request).await` passes the request deeper into your application. A middleware that never returns an error may return `Response` instead of `laravel::Result<Response>`.

> [!NOTE]
> A `Request` in middleware already has the query string, but it doesn't read the request body until something asks for it. If your middleware needs form or JSON fields from the body, the requests guide shows how to [load the body in middleware](requests.md#input-in-middleware) first.

<a name="middleware-arguments"></a>
### Middleware arguments

A middleware may ask for the same arguments a handler does: [services](container.md), [configuration sections](configuration.md#your-own-config-sections), [route parameters](routing.md#route-parameters), or the logged-in user. Put these arguments before `request`. This middleware logs which user made each request:

```rust
use laravel::auth::Auth;
use laravel::http::{Next, middleware};
use laravel::prelude::*;

use crate::models::User;

#[middleware]
pub async fn log_user(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    if let Some(user) = auth.user().await? {
        tracing::info!(user.id = user.id, path = request.path(), "Handling request");
    }

    Ok(next.run(request).await)
}
```

Global middleware run before routing and before the session starts, so they can't ask for route parameters or the logged-in user. Attach a middleware like `log_user` to routes, or append it to the `web` middleware group, where it runs after `StartSession`.

<a name="middleware-and-responses"></a>
### Middleware and responses

Code before `next.run` runs before your handler, and code after it runs once the response is ready. This middleware measures how long handling the request took and adds a `Server-Timing` header to the response:

```rust
use std::time::Instant;

use laravel::http::{Next, middleware};
use laravel::prelude::*;

#[middleware]
pub async fn add_server_timing(request: Request, next: Next) -> Response {
    let started = Instant::now();

    let response = next.run(request).await;

    let timing = format!("app;dur={}", started.elapsed().as_millis());

    response.with_header("server-timing", timing)
}
```

<a name="registering-middleware"></a>
## Registering middleware

<a name="global-middleware"></a>
### Global middleware

To run a middleware on every HTTP request to your application, append it to the global middleware in `src/app.rs`:

```rust
// src/app.rs
use crate::http::middleware::ensure_token_is_valid;

Application::configure()
    .with_middleware(|middleware, _| {
        middleware.append(ensure_token_is_valid);
    })
```

`append` adds the middleware to the end of the global middleware, and `prepend` adds it to the beginning. The closure's second argument is your application's configuration, so you may add a middleware only in some environments:

```rust
// src/app.rs
.with_middleware(|middleware, config| {
    if config.app.debug {
        middleware.append(add_server_timing);
    }
})
```

<a name="assigning-middleware-to-routes"></a>
### Assigning middleware to routes

Most middleware only apply to certain routes, such as the pages that require a logged-in user. To assign a middleware to a route or a [route group](routing.md#route-groups), call `middleware` in your route file:

```rust
use laravel::auth::Authenticate;
use laravel::prelude::*;

pub fn routes(route: &mut Router) {
    route.get("/profile", profile::show).middleware(Authenticate);

    route.middleware(Authenticate).group(|route| {
        route.get("/settings", settings::show);
    });
}
```

To assign several middleware at once, pass them in a tuple. They run in the order you list them:

```rust
use laravel::auth::{Authenticate, EnsureEmailIsVerified};

route.get("/billing", billing::show).middleware((Authenticate, EnsureEmailIsVerified));
```

<a name="middleware-groups"></a>
### Middleware groups

Laravel includes two middleware groups of its own, `web` and `api`, which run on the routes in `src/routes/web.rs` and `src/routes/api.rs`. The `web` group encrypts cookies, starts the session, and checks the CSRF token, and your application appends `HandleInertiaRequests` to it in `src/app.rs`. The `api` group starts empty.

You may add your own middleware to either group in `src/app.rs`:

```rust
// src/app.rs
.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(add_server_timing);
    });

    middleware.api(|api| {
        api.prepend(ensure_token_is_valid);
    });
})
```

When you want to reuse the same combination of middleware across several route groups or route files, bundle them into a `MiddlewareGroup` function. You can pass the returned group anywhere a single middleware goes:

```rust
use laravel::auth::{Authenticate, EnsureEmailIsVerified};
use laravel::http::MiddlewareGroup;
use laravel::prelude::*;

pub fn verified() -> MiddlewareGroup {
    MiddlewareGroup::new().with(Authenticate).with(EnsureEmailIsVerified)
}

pub fn routes(route: &mut Router) {
    route.prefix("/billing").middleware(verified()).group(|route| {
        route.get("/invoices", invoices::index);
    });
}
```

<a name="excluding-middleware"></a>
### Excluding middleware

To keep a group's middleware from running on one route, call `without_middleware` with the middleware's name. This works for middleware you wrote with `#[middleware]`, such as `without_middleware::<ensure_token_is_valid>()`, and for middleware from the `web` and `api` groups, such as skipping CSRF protection on a webhook:

```rust
use laravel::http::middleware::PreventRequestForgery;

route
    .post("/webhooks/stripe", webhooks::stripe)
    .without_middleware::<PreventRequestForgery>();
```

To exclude a middleware from every route in a route group, including nested groups, call `without_middleware` before `group`:

```rust
route.prefix("/webhooks").without_middleware::<PreventRequestForgery>().group(|route| {
    route.post("/stripe", webhooks::stripe);
    route.post("/github", webhooks::github);
});
```

`without_middleware` can't exclude global middleware, because they run before routing. To change or remove a global middleware, [customize the defaults](#customizing-the-defaults) in `src/app.rs`.

<a name="ordering"></a>
### Ordering

When a request arrives, middleware run in this order:

1. Global middleware
2. The route file's middleware group (`web` or `api`)
3. Middleware on [route groups](routing.md#route-groups), from the outermost group to the innermost
4. Middleware assigned to the route itself

Within each step, middleware run in the order you added them, and they see the response in reverse order on the way out. Because global middleware run before routing, they also run when a request matches no route.

<a name="middleware-parameters"></a>
## Middleware parameters

Some middleware need a value from the route that uses them, such as the role a user must have. Put these parameters after `next`. Say each `User` has a `role` field:

```rust
use laravel::auth::Auth;
use laravel::http::{Next, middleware};
use laravel::prelude::*;

use crate::models::User;

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Editor,
    Admin,
}

#[middleware]
pub async fn ensure_role(auth: Auth<User>, request: Request, next: Next, role: Role) -> laravel::Result<Response> {
    let user = auth.user().await?;

    laravel::abort_unless(user.is_some_and(|user| user.role == role), 403)?;

    Ok(next.run(request).await)
}
```

Pass the parameters when you attach the middleware. Laravel extracts `auth` from the request, and `role` comes from the route:

```rust
route.put("/posts/{post}", posts::update).middleware(ensure_role(Role::Editor));
route.delete("/posts/{post}", posts::destroy).middleware(ensure_role(Role::Admin));
```

Laravel clones the parameters for each request, so their types must implement `Clone`. To [exclude](#excluding-middleware) the middleware from a route, name the function without its parameters: `without_middleware::<ensure_role>()`.

<a name="laravels-default-middleware"></a>
## Laravel's default middleware

Laravel sets up the middleware most applications need, so sessions, cookies, and CSRF protection work from the first request:

| Middleware | Where | What it does |
| --- | --- | --- |
| Trusted proxies | Before all others | Removes `X-Forwarded-*` headers unless the request came through a [trusted proxy](#trusting-proxies). |
| `TrustHosts` | Global | Rejects requests for [hosts your application doesn't trust](#trusting-hosts). |
| `HandleCors` | Global | Answers [cross-origin requests](routing.md#cors) to your API. |
| `SpoofMethods` | Global | Lets HTML forms spoof [`PUT`, `PATCH`, and `DELETE` methods](routing.md#form-method-spoofing). |
| `TrimStrings` | Global | Trims whitespace from string input, except passwords. |
| `ConvertEmptyStringsToNull` | Global | Turns empty string input into `null`. |
| `EncryptCookies` | `web` | Encrypts the [cookies](cookies.md) you set and decrypts them when they come back. |
| `StartSession` | `web` | Loads the [session](session.md) before the request and saves it after. |
| `PreventRequestForgery` | `web` | Protects your routes from [cross-site request forgery](csrf.md). |

<a name="customizing-the-defaults"></a>
### Customizing the defaults

You may replace a default middleware with one configured differently, or remove it altogether. `replace` and `remove` find the middleware wherever it is, in the global middleware or in the `web` and `api` groups, and a replacement keeps the original middleware's position:

```rust
// src/app.rs
use laravel::http::middleware::{ConvertEmptyStringsToNull, PreventRequestForgery, TrimStrings};

.with_middleware(|middleware, _| {
    middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
    middleware.replace(TrimStrings::except(["secret"]));
    middleware.remove::<ConvertEmptyStringsToNull>();
})
```

Your `with_middleware` closure runs after every [service provider](packages.md#service-providers) adds its middleware, so it may also remove a package's middleware.

<a name="trusting-proxies"></a>
### Trusting proxies

When your application runs behind a load balancer that terminates TLS, the load balancer describes the original request in `X-Forwarded-*` headers: the client's IP address, and whether it used HTTPS. Any client can send those headers, so Laravel ignores them unless the request came through a proxy you trust. Without a trusted proxy, `request.ip()` is your load balancer's address, and generated URLs start with `http://`.

List your load balancer's IP addresses or networks in `src/app.rs`:

```rust
// src/app.rs
.with_middleware(|middleware, _| {
    middleware.trust_proxies(["10.0.0.0/8"]);
})
```

If you don't know your load balancer's address, you may trust every proxy with `"*"`. The client's IP address is then the first address in `X-Forwarded-For`.

> [!WARNING]
> Trust `"*"` only when your load balancer replaces any `X-Forwarded-For` header the client sent. Otherwise, the first address is whatever the client claims.

On [Laravel Cloud](https://laravel.com/cloud), you don't need to configure anything. Unless you list proxies yourself, Laravel trusts every proxy there.

<a name="trusting-hosts"></a>
### Trusting hosts

Laravel builds absolute URLs, such as password reset links, from the request's host, so a forged `Host` header could point those links at another site. In production, Laravel answers only requests for the host in your `APP_URL` and its subdomains, and other hosts get a `400 Bad Request`. In the `local` and `testing` environments, it doesn't check hosts.

If your application also serves other hosts, list them in `src/app.rs`. The list replaces the default, so include your `APP_URL`'s host too. `*.example.com` matches every subdomain of `example.com`, but not `example.com` itself:

```rust
// src/app.rs
.with_middleware(|middleware, _| {
    middleware.trust_hosts(["example.com", "*.example.com", "example.org"]);
})
```

<a name="limits"></a>
## Limits

Every route limits how large a request's body may be, and how long handling the request may take. The defaults suit most routes. Raise them on the routes that need more, such as a file upload or a report export. You may set each limit globally, on a group, or on a single route, and the limit closest to the route wins.

<a name="body-size"></a>
### Body size

A body read into memory, such as JSON or a form, may be up to 2 MB. A multipart form, whose files stream to disk, may be up to 16 MB. A larger body gets a `413 Content Too Large` response before the route's middleware and handler run. A form may also have at most 1,000 fields and upload at most 20 files. Set `SERVER_MAX_INPUT_VARS` or `SERVER_MAX_FILE_UPLOADS` in your `.env` file to raise those limits.

`LimitBody` sets the limit for bodies read into memory, and `LimitUploads` sets the limit for multipart forms:

```rust
use laravel::http::middleware::{LimitBody, LimitUploads};

route.post("/videos", videos::store).middleware(LimitUploads::megabytes(500));
route.post("/imports", imports::store).middleware(LimitBody::megabytes(10));
```

Both have `bytes(..)` for an exact size, and `none()` to remove the limit, such as for a route that streams its body itself. To change the limits for every route, append them to the global middleware in `src/app.rs`:

```rust
// src/app.rs
.with_middleware(|middleware, _| {
    middleware
        .append(LimitBody::megabytes(8))
        .append(LimitUploads::megabytes(64));
})
```

<a name="timeouts"></a>
### Timeouts

Handling a request may take up to 30 seconds. A slower request gets a `503 Service Unavailable` response. To give a route more time, set a `Timeout`:

```rust
use laravel::http::middleware::Timeout;
use laravel::prelude::*;

route.get("/reports/export", reports::export).middleware(Timeout::after(2.minutes()));
```

`Timeout::none()` removes the limit, such as for a long poll. The timeout stops once your handler returns, so a [streamed response](responses.md#streamed-responses) may keep streaming past it.

To limit how many requests a client can make in a span of time, such as 60 requests a minute, see the [rate limiting guide](rate-limiting.md).

<a name="cache-headers"></a>
## Cache headers

Some pages look the same to every visitor, such as a pricing page. To let browsers and CDNs cache a route's responses, add `CacheHeaders` to the route or a group. Its methods set the `Cache-Control` directives: `public`, `private`, `no_cache`, `no_store`, `must_revalidate`, `immutable`, `max_age`, and `s_maxage`. With `etag`, a browser that already has a response's contents gets a `304 Not Modified` without the body:

```rust
use laravel::http::middleware::CacheHeaders;
use laravel::prelude::*;

route
    .get("/pricing", pages::pricing)
    .middleware(CacheHeaders::new().public().max_age(5.minutes()).etag());
```

`CacheHeaders` changes only successful responses to `GET` and `HEAD` requests, so error pages are never cached.

> [!WARNING]
> The `web` middleware group sets cookies, such as the session cookie, on its responses, and shared caches shouldn't keep a response that sets cookies. Use `public` only on routes outside the `web` group, such as your API's.

<a name="tower-layers"></a>
## Tower layers

Laravel is built on Axum, so you may use any Tower layer as middleware. Add the layer's crate to your dependencies, such as `tower-http` with its `compression-gzip` feature, and wrap the layer with `layer`:

```rust
// src/app.rs
use laravel::http::layer;
use tower_http::compression::CompressionLayer;

.with_middleware(|middleware, _| {
    middleware.append(layer(CompressionLayer::new()));
})
```

To remove or replace a wrapped layer later, pass the layer's type to `remove` or `replace`, such as `middleware.remove::<CompressionLayer>()`.

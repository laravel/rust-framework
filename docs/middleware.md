# Middleware

- [Introduction](#introduction)
- [Defining Middleware](#defining-middleware)
    - [Middleware Arguments](#middleware-arguments)
    - [Middleware and Responses](#middleware-and-responses)
    - [Middleware Are Types](#middleware-are-types)
- [Registering Middleware](#registering-middleware)
    - [Global Middleware](#global-middleware)
    - [Assigning Middleware to Routes](#assigning-middleware-to-routes)
    - [Middleware Groups](#middleware-groups)
    - [Excluding Middleware](#excluding-middleware)
    - [Ordering](#ordering)
- [Middleware Parameters](#middleware-parameters)
- [Tower Layers](#tower-layers)
- [Laravel Omega's Default Middleware](#laravels-default-middleware)
    - [Customizing the Defaults](#customizing-the-defaults)
    - [Trusting Proxies](#trusting-proxies)
    - [Trusting Hosts](#trusting-hosts)
- [Limits](#limits)
    - [Body Size](#body-size)
    - [Timeouts](#timeouts)
- [Cache Headers](#cache-headers)

<a name="introduction"></a>
## Introduction

Middleware provide a convenient way to inspect and filter the HTTP requests entering your application. For example, an authentication middleware might turn away guests, while letting signed-in users continue to your handler. Laravel Omega uses middleware for sessions, encrypted cookies and CSRF protection, and you may write your own for logging, authorization or anything else.

<a name="defining-middleware"></a>
## Defining Middleware

A middleware is an async function marked with `#[middleware]`. It receives the request and `next`, the rest of the application, and returns the response. It will look familiar if you've written one in PHP Laravel:

```rust
use laravel::http::{Next, Request, Response, middleware};

#[middleware]
pub async fn ensure_token_is_valid(request: Request, next: Next) -> laravel::Result<Response> {
    if request.header("x-api-token") != Some("my-secret-token") {
        laravel::abort!(403);
    }

    Ok(next.run(request).await)
}
```

If the token doesn't match, the middleware aborts with a [rendered](errors.md) `403`. Otherwise, `next.run(request)` passes the request deeper into the application. It's best to picture middleware as layers a request passes through on its way to your handler, each able to examine it or reject it entirely.

A middleware that never fails may return the `Response` itself, rather than a `laravel::Result`.

> [!NOTE]
> This example only reads a header. To inspect body input in middleware, [load it first](requests.md#input-in-middleware).

<a name="middleware-arguments"></a>
### Middleware Arguments

Like a handler, a middleware asks for what it needs through its arguments. Any before `request` and `next` are extracted from the request, so a middleware may take [services](container.md), [config sections](configuration.md#your-own-config-sections), [route parameters](routing.md#route-parameters) or extractors of your own:

```rust
use laravel::container::Inject;

#[middleware]
pub async fn check_maintenance(maintenance: Inject<Maintenance>, request: Request, next: Next) -> laravel::Result<Response> {
    laravel::abort_if(maintenance.is_down(), 503)?;

    Ok(next.run(request).await)
}
```

If an argument can't be extracted, such as a service that isn't registered, the request is answered with that error, and the middleware doesn't run. Global middleware run before routing, so route parameters are only there for route middleware.

<a name="middleware-and-responses"></a>
### Middleware and Responses

Of course, a middleware can do its work after the request is handled, too. This one measures how long handling took, and adds a `Server-Timing` header to the response:

```rust
use std::time::Instant;
use laravel::http::HeaderValue;

#[middleware]
pub async fn add_server_timing(request: Request, next: Next) -> laravel::Result<Response> {
    let started = Instant::now();

    let mut response = next.run(request).await;

    let timing = format!("app;dur={}", started.elapsed().as_millis());
    response.headers_mut().insert("server-timing", HeaderValue::try_from(timing)?);

    Ok(response)
}
```

<a name="middleware-are-types"></a>
### Middleware Are Types

`#[middleware]` turns the function into a type of the same name, so `ensure_token_is_valid` is both what you attach and how you refer to it elsewhere, such as when [excluding it](#excluding-middleware) from a route with `without_middleware::<ensure_token_is_valid>()`. `route:list -v` lists it by its path.

A middleware may also be a struct that implements the `Middleware` trait, whose `handle` method works the same way. That's how middleware take [parameters](#middleware-parameters):

```rust
use laravel::http::Middleware;

pub struct EnsureTokenIsValid;

impl Middleware for EnsureTokenIsValid {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // ...
        Ok(next.run(request).await)
    }
}
```

<a name="registering-middleware"></a>
## Registering Middleware

<a name="global-middleware"></a>
### Global Middleware

If you want a middleware to run during every HTTP request to your application, append it to the global middleware in `src/app.rs`. Global middleware run before routing, and [health checks](routing.md#the-health-route) skip them:

```rust
Application::configure()
    .with_middleware(|middleware, _| {
        middleware.append(ensure_token_is_valid);
    })
```

The `append` method adds the middleware to the end of the global middleware. To add it to the beginning instead, use `prepend`.

The closure's second argument is your application's final configuration, so you may add a middleware only when it's enabled:

```rust
.with_middleware(|middleware, config| {
    if config.app.debug {
        middleware.append(Debugbar);
    }
})
```

<a name="assigning-middleware-to-routes"></a>
### Assigning Middleware to Routes

To assign middleware to specific routes, call `middleware` on the route, or on a [route group](routing.md#route-groups):

```rust
route.get("/profile", profile::show).middleware(Authenticate);

route.middleware(Authenticate).group(|route| {
    route.get("/settings", settings::show);
});
```

To assign several middleware at once, pass a tuple:

```rust
route.get("/admin", admin::dashboard).middleware((Authenticate, EnsureAdmin));
```

<a name="middleware-groups"></a>
### Middleware Groups

Sometimes you may want to group several middleware under a single value to make them easier to assign. In Laravel Omega, a group is just a value, so build one wherever you like and attach it anywhere middleware go:

```rust
use laravel::http::MiddlewareGroup;

pub fn admin() -> MiddlewareGroup {
    MiddlewareGroup::new().with(Authenticate).with(EnsureAdmin)
}

route.prefix("/admin").middleware(admin()).group(|route| {
    // ...
});
```

Laravel Omega also has two groups of its own, `web` and `api`, which run for the routes in your web and API route files. You may add to them in `src/app.rs`:

```rust
.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(inertia::middleware(HandleInertiaRequests));
    });

    middleware.api(|api| {
        api.prepend(ensure_token_is_valid);
    });
})
```

<a name="excluding-middleware"></a>
### Excluding Middleware

When assigning middleware to a group of routes, you may occasionally need to keep one from running on an individual route. Use `without_middleware`, which works for middleware from the `web` and `api` groups, too:

```rust
use laravel::http::middleware::PreventRequestForgery;

route
    .post("/webhooks/stripe", webhooks::stripe)
    .without_middleware::<PreventRequestForgery>();
```

<a name="ordering"></a>
### Ordering

Global middleware run first, then the route file's group (`web` or `api`), then the route's own middleware, each in the order they were added. On the way back out, they see the response in reverse order.

Since global middleware run before routing, they can change what gets routed, such as [spoofing](routing.md#form-method-spoofing) a form's method. They also run for requests that match no route.

<a name="middleware-parameters"></a>
## Middleware Parameters

In PHP Laravel, middleware receive parameters as strings, such as `throttle:60,1`. In Laravel Omega, a middleware that takes parameters is a struct implementing `Middleware`, so its parameters are simply fields, checked by the compiler:

```rust
pub struct EnsureUserHasRole {
    role: Role,
}

impl EnsureUserHasRole {
    pub fn new(role: Role) -> Self {
        Self { role }
    }
}

impl Middleware for EnsureUserHasRole {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::abort_unless(current_user(&request).has_role(self.role), 403)?;

        Ok(next.run(request).await)
    }
}

route.put("/posts/{post}", posts::update).middleware(EnsureUserHasRole::new(Role::Editor));
```

<a name="tower-layers"></a>
## Tower Layers

Laravel Omega is built on Axum, so the whole Tower ecosystem is at your disposal. Wrap any Tower layer with `layer` to use it as middleware:

```rust
use laravel::http::layer;
use tower_http::compression::CompressionLayer;

middleware.append(layer(CompressionLayer::new()));
```

A wrapped layer keeps its own type, so `middleware.remove::<CompressionLayer>()` removes it.

<a name="laravels-default-middleware"></a>
## Laravel Omega's Default Middleware

Like PHP Laravel, Laravel Omega ships with the middleware most applications want:

| Middleware | Where | What it does |
| --- | --- | --- |
| `TrustProxies` | First of all | Removes `X-Forwarded-*` headers unless the request came through a [trusted proxy](#trusting-proxies). |
| `TrustHosts` | Global | Rejects requests for hosts your application isn't served at. See [Trusting Hosts](#trusting-hosts). |
| `HandleCors` | Global | Answers cross-origin requests to your API. See [CORS](routing.md#cors). |
| `SpoofMethods` | Global | Lets HTML forms send `PUT`, `PATCH` and `DELETE`. See [Form Method Spoofing](routing.md#form-method-spoofing). |
| `TrimStrings` | Global | Trims whitespace from string input, except passwords. |
| `ConvertEmptyStringsToNull` | Global | Turns empty string input into `null`. |
| `EncryptCookies` | `web` | Encrypts the cookies you set, and decrypts them when they come back. See [Cookies](cookies.md). |
| `StartSession` | `web` | Loads the [session](session.md) before the request, and saves it after. |
| `PreventRequestForgery` | `web` | Rejects cross-site requests that change state. See [CSRF Protection](csrf.md). |

`TrimStrings` and `ConvertEmptyStringsToNull` are built on [`transform_input`](requests.md#transforming-input), so you can write your own input middleware the same way.

<a name="customizing-the-defaults"></a>
### Customizing the Defaults

You may replace a default middleware with one configured differently, or remove it entirely. Both look through the global middleware and the `web` and `api` groups, and a replacement keeps its original position:

```rust
use laravel::http::middleware::{ConvertEmptyStringsToNull, PreventRequestForgery, TrimStrings};

.with_middleware(|middleware, _| {
    middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
    middleware.replace(TrimStrings::except(["secret"]));
    middleware.remove::<ConvertEmptyStringsToNull>();
})
```

Your `with_middleware` runs after every [service provider](providers.md) has added its middleware, so it can remove a package's middleware, too.

<a name="trusting-proxies"></a>
### Trusting Proxies

When your application runs behind a load balancer that terminates TLS, the load balancer describes the original request in `X-Forwarded-*` headers. Since any client can send those headers, Laravel Omega ignores them unless the request came through a proxy you trust:

```rust
.with_middleware(|middleware, _| {
    middleware.trust_proxies(["10.0.0.0/8"]);
})
```

Proxies may be IP addresses or networks. If you don't know your load balancer's address, as with some cloud providers, you may trust every proxy with `"*"`. The client's IP address is then the first one in `X-Forwarded-For`, so it's found even behind a chain of proxies, such as a CDN in front of a load balancer.

> [!WARNING]
> Only trust `"*"` when your load balancer replaces any `X-Forwarded-For` header the client sent. Otherwise, the first address is just the client's own claim.

On [Laravel Cloud](https://cloud.laravel.com), there's nothing to configure. Cloud sets `LARAVEL_CLOUD=1`, and unless you list proxies yourself, every proxy is trusted there.

<a name="trusting-hosts"></a>
### Trusting Hosts

Laravel Omega builds absolute URLs, such as the links in a password reset email, from the host a request was made to. If your application answered requests for any host, an attacker could forge the `Host` header and make those links point at their own site.

So in production, Laravel Omega only answers requests for the host in your `APP_URL` and its subdomains. Other hosts get a `400 Bad Request`. In the `local` and `testing` environments, hosts aren't checked, so you can reach your application however is convenient.

If your application is served at other hosts too, list them, where `*.example.com` means every subdomain of `example.com`:

```rust
.with_middleware(|middleware, _| {
    middleware.trust_hosts(["example.com", "*.example.com", "example.org"]);
})
```

<a name="limits"></a>
## Limits

Every route has limits on how large a request's body may be, and how long handling it may take. Each is a middleware you may set globally, on a group, or on a single route, and the one closest to the route wins.

<a name="body-size"></a>
### Body Size

A body read into memory, such as JSON, a URL-encoded form or a raw body, may be up to 2 MB, since parsed JSON takes many times its size in memory. A multipart form, whose files stream to disk, may be up to 16 MB. A larger body is rejected with a `413 Payload Too Large`, whether it's read as [input](requests.md#input) or by an extractor such as `Json`.

`LimitBody` sets the limit for bodies read into memory, and `LimitUploads` the limit for multipart forms. Keeping them separate means a route that accepts large uploads doesn't accept equally large JSON:

```rust
use laravel::http::middleware::{LimitBody, LimitUploads};

route.post("/videos", videos::store).middleware(LimitUploads::megabytes(500));
route.post("/imports", imports::store).middleware(LimitBody::megabytes(10));
```

Both take `bytes(..)` for an exact size, and `none()` to remove the limit, such as for a route that streams its body itself. The [application skeleton](installation.md) sets both for every route in its `src/app.rs`, where you may change them:

```rust
.with_middleware(|middleware, _| {
    middleware
        .append(LimitBody::megabytes(2))
        .append(LimitUploads::megabytes(16));
})
```

A limit's position among the middleware doesn't matter. A route's limit applies to everything that reads its body, including group middleware such as `PreventRequestForgery`. Global middleware run before routing, so they only know the global limit.

<a name="timeouts"></a>
### Timeouts

Handling a request may take up to 30 seconds. A slower request gets a `503 Service Unavailable` and is reported as a `TimedOut` failure, so slow routes show up in your logs. To give a route more time, set a `Timeout`:

```rust
use std::time::Duration;

use laravel::http::middleware::Timeout;

route.get("/reports/export", reports::export).middleware(Timeout::after(Duration::from_secs(120)));
```

`Timeout::none()` removes the limit, such as for a long poll. The timeout only covers your handler until it returns, so a [streamed response](responses.md#streamed-responses) may keep streaming past it.

<a name="cache-headers"></a>
## Cache Headers

To let browsers and CDNs cache a route's responses, add `CacheHeaders` (PHP Laravel's `cache.headers`) to the route or a group. It offers the `Cache-Control` directives `public`, `private`, `no_cache`, `no_store`, `must_revalidate`, `immutable`, `max_age` and `s_maxage`. With `etag`, responses get an `ETag` of their contents, and a client that already has them gets a `304 Not Modified` without the body:

```rust
use std::time::Duration;

use laravel::http::middleware::CacheHeaders;

route
    .get("/pricing", pages::pricing)
    .middleware(CacheHeaders::new().public().max_age(Duration::from_secs(300)).etag());
```

Only successful responses to `GET` and `HEAD` requests are changed, so error pages are never cached, and a `Cache-Control` header set by your handler wins. `ETag`s are only added to complete `200` responses of up to 1 MB, such as views, JSON and [Inertia](inertia.md) pages. Streams and files are left alone.

> [!WARNING]
> The `web` group sets cookies, such as the session's, on its responses, and shared caches shouldn't keep a response that sets cookies. Use `public` on routes outside it, such as your API's.

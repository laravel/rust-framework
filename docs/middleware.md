# Middleware

- [Introduction](#introduction)
- [Defining Middleware](#defining-middleware)
    - [Middleware and Responses](#middleware-and-responses)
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

Middleware wrap request handling. Each can inspect or reject the request, pass it to the next layer, and adjust the response on the way back. Laravel Omega uses middleware for sessions, encrypted cookies and CSRF protection; your application can add its own.

<a name="defining-middleware"></a>
## Defining Middleware

A middleware is a type that implements the `Middleware` trait, whose `handle` method has the same shape as a PHP Laravel middleware's:

```rust
use laravel::http::{Middleware, Next, Request, Response};

pub struct EnsureTokenIsValid;

impl Middleware for EnsureTokenIsValid {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if request.header("x-api-token") != Some("my-secret-token") {
            laravel::abort!(403);
        }

        Ok(next.run(request).await)
    }
}
```

This example checks a header without reading the body. If it doesn't match, the error is [rendered](errors.md) as `403`; otherwise, `next.run(request)` continues handling the request. To inspect body input in middleware, [load it first](requests.md#input-in-middleware).

<a name="middleware-and-responses"></a>
### Middleware and Responses

Middleware can also inspect the returned response. This one measures handling time and adds a `Server-Timing` header:

```rust
use std::time::Instant;
use laravel::http::HeaderValue;

pub struct AddServerTiming;

impl Middleware for AddServerTiming {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let started = Instant::now();

        let mut response = next.run(request).await;

        let timing = format!("app;dur={}", started.elapsed().as_millis());
        response.headers_mut().insert("server-timing", HeaderValue::try_from(timing)?);

        Ok(response)
    }
}
```

<a name="registering-middleware"></a>
## Registering Middleware

<a name="global-middleware"></a>
### Global Middleware

Append middleware in `src/app.rs` to run it before routing on ordinary requests. [Health checks](routing.md#the-health-route) bypass global middleware:

```rust
Application::configure()
    .with_middleware(|middleware, _| {
        middleware.append(EnsureTokenIsValid);
    })
```

The `append` method adds the middleware to the end of the global middleware. To add it to the beginning instead, use `prepend`.

The closure's second argument is your application's final configuration, so you may add middleware only when it's enabled:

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

Sometimes you may want to group several middleware under a single value to make them easier to assign. In Laravel Omega, groups are just values, so build one wherever you like and attach it anywhere middleware go:

```rust
use laravel::http::MiddlewareGroup;

pub fn admin() -> MiddlewareGroup {
    MiddlewareGroup::new().with(Authenticate).with(EnsureAdmin)
}

route.prefix("/admin").middleware(admin()).group(|route| {
    // ...
});
```

Laravel Omega also has two groups of its own, `web` and `api`, which the routes of your web and API route files run. You may add to them in `src/app.rs`:

```rust
.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(inertia::middleware(HandleInertiaRequests));
    });

    middleware.api(|api| {
        api.prepend(EnsureTokenIsValid);
    });
})
```

<a name="excluding-middleware"></a>
### Excluding Middleware

When assigning middleware to a group of routes, you may occasionally need to prevent a middleware from being applied to an individual route within the group. Use `without_middleware`, which works for middleware from the `web` and `api` groups, too:

```rust
use laravel::http::middleware::PreventRequestForgery;

route
    .post("/webhooks/stripe", webhooks::stripe)
    .without_middleware::<PreventRequestForgery>();
```

<a name="ordering"></a>
### Ordering

Global middleware run first, then the route file's group (`web` or `api`), then the route's own middleware, in the order they were added. On the way back out, they see the response in reverse order.

Global middleware run before the request is routed, so they may change what's routed, such as [spoofing](routing.md#form-method-spoofing) a form's method, and they run for requests that match no route, too.

<a name="middleware-parameters"></a>
## Middleware Parameters

In PHP Laravel, middleware receive parameters as strings, such as `throttle:60,1`. In Laravel Omega, a middleware is a value, so its parameters are simply fields, and the compiler checks them:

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

Laravel Omega is built on Axum, so the whole Tower ecosystem is available to you. Any Tower layer is middleware when wrapped with `layer`:

```rust
use laravel::http::layer;
use tower_http::compression::CompressionLayer;

middleware.append(layer(CompressionLayer::new()));
```

A wrapped layer is still known by its own type, so `middleware.remove::<CompressionLayer>()` removes it.

<a name="laravels-default-middleware"></a>
## Laravel Omega's Default Middleware

Like PHP Laravel, Laravel Omega comes with middleware that most applications want:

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

`TrimStrings` and `ConvertEmptyStringsToNull` are ordinary input middleware, built on [`transform_input`](requests.md#transforming-input), so you can write your own just the same way.

<a name="customizing-the-defaults"></a>
### Customizing the Defaults

You may replace a default middleware with one configured differently, or remove it entirely. Both look through the global middleware and the `web` and `api` groups, and a replacement keeps its position:

```rust
use laravel::http::middleware::{ConvertEmptyStringsToNull, PreventRequestForgery, TrimStrings};

.with_middleware(|middleware, _| {
    middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
    middleware.replace(TrimStrings::except(["secret"]));
    middleware.remove::<ConvertEmptyStringsToNull>();
})
```

Your `with_middleware` runs after every [service provider](providers.md) has added its middleware, so it can remove what a package added, too.

<a name="trusting-proxies"></a>
### Trusting Proxies

When your application runs behind a load balancer that terminates TLS, the load balancer tells your application about the original request through `X-Forwarded-*` headers. Since any client can send those headers, Laravel Omega ignores them unless the request came through a proxy you trust:

```rust
.with_middleware(|middleware, _| {
    middleware.trust_proxies(["10.0.0.0/8"]);
})
```

Proxies may be IP addresses or networks. If you don't know your load balancer's address, as with some cloud providers, you may trust every proxy with `"*"`. Then every proxy is trusted, and the client's IP address is the first in `X-Forwarded-For`, as in PHP Laravel, so it's still found behind a chain of proxies, such as a CDN in front of a load balancer. Trust `*` only when your load balancer replaces any `X-Forwarded-For` the client sent, since the first address is otherwise the client's own claim.

On [Laravel Cloud](https://cloud.laravel.com), there's nothing to configure: Cloud sets `LARAVEL_CLOUD=1`, and an application that hasn't said which proxies to trust trusts every one there. Proxies you list yourself always win.

<a name="trusting-hosts"></a>
### Trusting Hosts

Laravel Omega builds absolute URLs, such as the links in a password reset email, from the host a request was made to. If your application answered requests for any host, someone could send it a request with a forged `Host` header, and have those links point at their own site.

So in production, Laravel Omega only answers requests for the host in your `APP_URL`, and its subdomains. Other hosts get a `400 Bad Request`. In the `local` and `testing` environments, hosts aren't checked, so you can reach your application however is convenient.

If your application is served at other hosts too, list them, where `*.example.com` means every subdomain of `example.com`:

```rust
.with_middleware(|middleware, _| {
    middleware.trust_hosts(["example.com", "*.example.com", "example.org"]);
})
```

<a name="limits"></a>
## Limits

Every route has limits on how large a request's body may be, and how long handling it may take. Each is a middleware value you may set anywhere middleware go (on every request, a group, or a single route), and the one closest to the route wins.

<a name="body-size"></a>
### Body Size

A body read into memory, such as JSON, a URL-encoded form or a raw body, may be up to 2 MB, since parsed JSON takes many times its size in memory. A multipart form, whose files stream to disk, may be up to 16 MB. A larger body is rejected with a `413 Payload Too Large`, whether it's read as [input](requests.md#input) or by an extractor such as `Json`.

A `LimitBody` sets the limit for bodies read into memory, and a `LimitUploads` the limit for multipart forms, so a route that takes large uploads doesn't take JSON that large too:

```rust
use laravel::http::middleware::{LimitBody, LimitUploads};

route.post("/videos", videos::store).middleware(LimitUploads::megabytes(500));
route.post("/imports", imports::store).middleware(LimitBody::megabytes(10));
```

Both take `bytes(..)` for an exact size, and `none()` to remove the limit, such as for a route that streams a body itself. The [application skeleton](installation.md) sets both for every route in its `src/app.rs`, where you may change them:

```rust
.with_middleware(|middleware, _| {
    middleware
        .append(LimitBody::megabytes(2))
        .append(LimitUploads::megabytes(16));
})
```

Where a limit sits among the middleware doesn't matter: it applies before any middleware in its group can read the body, so appending and prepending it are the same.

A route's limit applies to everything that reads its body, including its group's middleware, such as `PreventRequestForgery` reading a form's `_token`. The global middleware run before the request is routed, so they can't know it: `SpoofMethods` leaves a form body over the global limit unread, for the route to read under its own.

<a name="timeouts"></a>
### Timeouts

Handling a request may take up to 30 seconds. A slower request is a `503 Service Unavailable`, and is reported as a `TimedOut` failure, so slow routes show up in your logs. To give a route more time, set a `Timeout`:

```rust
use std::time::Duration;

use laravel::http::middleware::Timeout;

route.get("/reports/export", reports::export).middleware(Timeout::after(Duration::from_secs(120)));
```

`Timeout::none()` removes the limit, for a long poll. The timeout covers your handler until it returns its response, so a [streamed response](responses.md#streamed-responses) keeps streaming after that.

<a name="cache-headers"></a>
## Cache Headers

To let browsers and CDNs keep a route's responses, add `CacheHeaders`, PHP Laravel's `cache.headers` middleware, to the route or a group, with the `Cache-Control` directives you want: `public`, `private`, `no_cache`, `no_store`, `must_revalidate`, `immutable`, `max_age` and `s_maxage`. With `etag`, a response gets an `ETag` of its contents, and a request that already has them gets a `304 Not Modified` without the body:

```rust
use std::time::Duration;

use laravel::http::middleware::CacheHeaders;

route
    .get("/pricing", pages::pricing)
    .middleware(CacheHeaders::new().public().max_age(Duration::from_secs(300)).etag());
```

Only successful responses to `GET` and `HEAD` requests are changed, so an error page is never cached, and a `Cache-Control` header your handler sets itself wins. `ETag`s are made for complete `200` responses with a known body length of at most 1 MB, such as small views, JSON responses and [Inertia](inertia.md) pages. Streams and files are left alone.

> [!WARNING]
> The `web` group sets cookies, such as the session's, on its responses, and shared caches shouldn't keep a response that sets cookies. Use `public` on routes outside it, such as your API's.

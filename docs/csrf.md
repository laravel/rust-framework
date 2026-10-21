# CSRF protection

- [Introduction](#introduction)
- [How Laravel Omega protects your application](#how-laravel-protects-your-application)
    - [The browser's word](#the-browsers-word)
    - [CSRF tokens](#csrf-tokens)
- [Sending the token](#sending-the-token)
    - [Forms](#forms)
    - [JavaScript and Inertia](#javascript-and-inertia)
- [Excluding URIs from protection](#excluding-uris-from-protection)
- [Stricter protection](#stricter-protection)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

In a cross-site request forgery, another site makes a user's browser submit requests to your application, carrying the user's cookies. Laravel Omega protects your application from these attacks by default.

Imagine your application has a `/user/email` route that accepts a `POST` request to change the authenticated user's email address. Without CSRF protection, a malicious website could create an HTML form that points to your `/user/email` route and submits the attacker's own email address. If one of your users visited that website while logged into your application, the form would change their email address.

The `web` middleware group checks every `POST`, `PUT`, `PATCH`, and `DELETE` request for you, along with any other method except `GET`, `HEAD`, and `OPTIONS`. It doesn't check stateless `api` routes.

<a name="how-laravel-protects-your-application"></a>
## How Laravel Omega protects your application

The `PreventRequestForgery` middleware, included in the `web` [middleware group](middleware.md#middleware-groups), combines two defenses. The first is the browser's own report of where a request came from, and the second is a token stored in the user's session.

<a name="the-browsers-word"></a>
### The browser's word

Modern browsers tell your application where a request came from in the `Sec-Fetch-Site` header. When the header says `same-origin`, meaning one of your own pages sent the request, the middleware allows the request right away. That covers nearly every request, and you don't need to do anything for it.

<a name="csrf-tokens"></a>
### CSRF tokens

When `Sec-Fetch-Site` is missing or says anything else, the request must carry the CSRF token from the user's [session](session.md). A malicious website can't read your user's session, so it can't forge this token. The middleware rejects a request without a valid token with a `419` response.

<a name="sending-the-token"></a>
## Sending the token

<a name="forms"></a>
### Forms

An HTML form sends the token in a hidden `_token` field. In a [view](templates.md#forms-and-csrf), `csrf_field()` renders it for you:

```html
<form method="POST" action="/profile">
    {{ csrf_field() }}
    <!-- ... -->
</form>
```

`csrf_token()` returns the token alone. In Rust, use `laravel::session::csrf_token()` and `laravel::session::csrf_field()`. They read the session, so they work only in `web` routes.

<a name="javascript-and-inertia"></a>
### JavaScript and Inertia

You usually don't need to do anything for JavaScript requests. Laravel Omega includes the token in an `XSRF-TOKEN` cookie on each response, and HTTP clients such as Axios and the [Inertia](inertia.md) client send it back in an `X-XSRF-TOKEN` header automatically.

You may also send the token yourself in an `X-CSRF-TOKEN` header. If a request carries more than one token, the `_token` field wins, then `X-CSRF-TOKEN`, then `X-XSRF-TOKEN`. The middleware looks for the `_token` field only in form and JSON bodies. It leaves any other body, such as a file your route streams, for the route to read, so send the token in a header for those requests. The same goes for a route without a body limit, such as one with `LimitBody::none()`: the middleware never reads its body, so its token must come in a header. In a multipart form, a `_token` field before the form's first file is read without consuming the upload, so a route can still stream the form itself. A `_token` after a file only counts when the request has no token header. Read the token each time you send a request, rather than once when the page loads, because logging in regenerates it.

<a name="excluding-uris-from-protection"></a>
## Excluding URIs from protection

Sometimes you need to exclude a set of URIs from CSRF protection. Webhooks are the common case. Services like Stripe can't know your user's CSRF token, so verify their requests with the provider's signature instead.

To exclude URIs, replace the middleware with one that lists them in `except`, where `*` is a wildcard:

```rust
use laravel::http::middleware::PreventRequestForgery;

.with_middleware(|middleware, _| {
    middleware.replace(PreventRequestForgery::new().except(["stripe/*", "webhooks/*"]));
})
```

Or exclude a single route with `without_middleware`:

```rust
route
    .post("/stripe/webhook", webhooks::stripe)
    .without_middleware::<PreventRequestForgery>();
```

<a name="stricter-protection"></a>
## Stricter protection

If you serve your application only over HTTPS and support only modern browsers, you may rely on `Sec-Fetch-Site` alone and reject every request it doesn't mark as `same-origin` with a `403`:

```rust
middleware.replace(PreventRequestForgery::new().origin_only());
```

If your application spans several subdomains that post to each other, allow requests from the same site too:

```rust
middleware.replace(PreventRequestForgery::new().allow_same_site());
```

<a name="testing"></a>
## Testing

Laravel Omega's [test client](testing.md) sends `Sec-Fetch-Site: same-origin`, like a browser on your own pages, so your tests don't need tokens. To test the protection itself, send the request as if it came from another site:

```rust
app.post("/profile")
    .header("sec-fetch-site", "cross-site")
    .await
    .assert_status(419);
```

# CSRF Protection

- [Introduction](#introduction)
- [How Laravel Omega Protects Your Application](#how-laravel-protects-your-application)
    - [The Browser's Word](#the-browsers-word)
    - [CSRF Tokens](#csrf-tokens)
- [Sending the Token](#sending-the-token)
    - [Forms](#forms)
    - [JavaScript and Inertia](#javascript-and-inertia)
- [Excluding URIs From Protection](#excluding-uris-from-protection)
- [Stricter Protection](#stricter-protection)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Cross-site request forgeries are a type of malicious exploit where another site makes a user's browser submit requests to your application, carrying the user's cookies. Thankfully, Laravel Omega makes it easy to protect your application from these attacks.

Imagine your application has a `/user/email` route that accepts a `POST` request to change the authenticated user's email address. Without CSRF protection, a malicious website could create an HTML form that points to your `/user/email` route and submits the attacker's own email address. If one of your users visits that website while logged into your application, their email address would be changed.

The `web` middleware group checks every `POST`, `PUT`, `PATCH` and `DELETE` request for you, along with any other method except `GET`, `HEAD` and `OPTIONS`. Stateless `api` routes aren't checked.

<a name="how-laravel-protects-your-application"></a>
## How Laravel Omega Protects Your Application

The `PreventRequestForgery` middleware, included in the `web` [middleware group](middleware.md#middleware-groups), combines two defenses: the browser's own report of where a request came from, and a token stored in the user's session.

<a name="the-browsers-word"></a>
### The Browser's Word

Modern browsers tell your application where a request came from in the `Sec-Fetch-Site` header. When it says `same-origin`, meaning one of your own pages sent it, the request is allowed right away. That covers nearly every request, with nothing for you to do.

<a name="csrf-tokens"></a>
### CSRF Tokens

When `Sec-Fetch-Site` is missing or doesn't vouch for the request, the request must carry the CSRF token from the user's [session](session.md). A malicious website can't read your user's session, so it can't forge this token. A request without a valid token is rejected with a `419` response.

<a name="sending-the-token"></a>
## Sending the Token

<a name="forms"></a>
### Forms

An HTML form sends the token in a hidden `_token` field. In a [view](templates.md#forms-and-csrf), `csrf_field()` renders it for you, like Blade's `@csrf`:

```html
<form method="POST" action="/profile">
    {{ csrf_field() }}
    <!-- ... -->
</form>
```

`csrf_token()` returns just the token. In Rust, use `laravel::session::csrf_token()` and `laravel::session::csrf_field()`. Since they read the session, they only work in `web` routes.

<a name="javascript-and-inertia"></a>
### JavaScript and Inertia

You usually don't need to do anything for JavaScript requests. Laravel Omega includes the token in an `XSRF-TOKEN` cookie on each response, and popular HTTP clients, including Axios and the [Inertia](inertia.md) client, automatically send it back in an `X-XSRF-TOKEN` header.

You may also send the token yourself in an `X-CSRF-TOKEN` header. If a request carries more than one, the `_token` field wins, then `X-CSRF-TOKEN`, then `X-XSRF-TOKEN`. The `_token` field is only looked for in form and JSON bodies; any other body, such as a file your route streams, is left for the route to read, so send the token in a header. Read the token each time you send a request, rather than once when the page loads, since logging in regenerates it.

<a name="excluding-uris-from-protection"></a>
## Excluding URIs From Protection

Sometimes you may wish to exclude a set of URIs from CSRF protection. Webhooks are the classic example: services like Stripe can't know your user's CSRF token, so verify them with the provider's signature instead.

To exclude URIs, replace the middleware with one that excepts them, where `*` is a wildcard:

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
## Stricter Protection

If your application is only served over HTTPS and only supports modern browsers, you may rely on the browser's word alone, and turn away anything it doesn't vouch for with a `403`:

```rust
middleware.replace(PreventRequestForgery::new().origin_only());
```

On the other hand, if your application spans several subdomains that post to each other, allow requests from the same site, too:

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

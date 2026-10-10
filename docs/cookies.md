# Cookies

- [Introduction](#introduction)
- [Reading Cookies](#reading-cookies)
- [Sending Cookies](#sending-cookies)
    - [Cookie Attributes](#cookie-attributes)
    - [Deleting Cookies](#deleting-cookies)
- [Cookies and Encryption](#cookies-and-encryption)
    - [Excluding Cookies From Encryption](#excluding-cookies-from-encryption)

<a name="introduction"></a>
## Introduction

Read cookies from the incoming `Request` and attach cookies to the `Response` you return. `laravel::cookie` contains the `Cookie` builder and encryption middleware. The `web` group encrypts cookies unless you exclude them, so clients can't read or forge their values. Routes outside it, such as your API's, send theirs as they are.

<a name="reading-cookies"></a>
## Reading Cookies

```rust
let theme = request.cookie("theme"); // Option<String>

if request.cookie("theme").is_some() {
    // ...
}
```

With the `web` group, values are already decrypted. Setting or deleting a response cookie does not change what `request.cookie` returns: it reads what the browser sent on this request.

<a name="sending-cookies"></a>
## Sending Cookies

Attach a cookie with `with_cookie`. A `(name, value)` pair is a cookie that lasts until the browser closes:

```rust
use laravel::Response;

Response::new("Saved").with_cookie(("theme", "dark"))
```

Redirects, views, files and streams have the same methods. Other response types, such as `Json`, get them from `ResponseExt`, which is in `laravel::prelude`:

```rust
use laravel::Redirect;
use laravel::http::{Json, ResponseExt};

let redirect = Redirect::to("/").with_cookie(("theme", "dark"));

let response = Json(["saved"]).with_cookie(("theme", "dark"));
```

Cookies with different names, paths or domains are sent together. Attaching another cookie with the same name, path and domain replaces the earlier one.

A cookie belongs to the response carrying it. If you discard that response, return an error or panic before returning it, its cookies are not sent. An error response you explicitly return can carry cookies like any other response. Middleware can attach cookies to the response it gets from `next.run(request)`.

<a name="cookie-attributes"></a>
### Cookie Attributes

For anything more, build a cookie with `Cookie`. Its lifetime is a [span](time.md), such as `30.days()`:

```rust
use laravel::cookie::{Cookie, SameSite};
use laravel::Response;
use laravel::time::ToSpan;

Response::new("Saved")
    .with_cookie(Cookie::new("remember", "1").max_age(30.days()))
    .with_cookie(Cookie::new("theme", "dark").forever()) // 400 days, as long as browsers allow
    .with_cookie(Cookie::new("promo", "1").expires(laravel::now().end_of_day()?))
    .with_cookie(Cookie::new("embed", "1").same_site(SameSite::None).secure(true))
```

| Method | Attribute | |
| --- | --- | --- |
| `max_age(span)` | `Max-Age` | Keeps it this long: a span, or a `std::time::Duration`. Calendar units count from `laravel::now()`. |
| `expires(time)` | `Expires` | Keeps it until a time, a `Zoned` or a `Timestamp`. |
| `forever()` | `Max-Age` | Keeps it for 400 days, like PHP Laravel's `Cookie::forever`. |
| `path(path)`, `domain(domain)` | `Path`, `Domain` | Where it's sent. |
| `secure(bool)` | `Secure` | Sent only over HTTPS. |
| `http_only(bool)` | `HttpOnly` | Kept from JavaScript. `false` lets scripts read it. |
| `same_site(SameSite)` | `SameSite` | `Lax`, `Strict` or `None`: when it's sent with requests from other sites. |

Without `max_age`, `expires` or `forever`, a cookie lasts until the browser closes. Unless a cookie sets its own, it gets your session cookie's `Path`, `Domain`, `Secure` and `SameSite` attributes, and is `HttpOnly`, so JavaScript can't read it. These defaults are applied when you attach the cookie, using the current application's configuration. Outside an application context, the defaults are `Path=/`, no domain, `SameSite=Lax`, `HttpOnly` and no `Secure`.

<a name="deleting-cookies"></a>
### Deleting Cookies

Use `without_cookie` to send an expired cookie, asking the browser to remove it:

```rust
let response = Response::new("Deleted").without_cookie("tour");

let redirect = Redirect::to("/").without_cookie("remember");
```

A name uses the default path and domain. To delete a cookie set with a custom path or domain, pass a `Cookie` with that same scope:

```rust
Response::new("Deleted")
    .without_cookie(Cookie::new("tour", "").path("/admin").domain("example.com"))
```

Deleting a cookie replaces any cookie already attached with the same name, path and domain. It leaves incoming request values unchanged.

<a name="cookies-and-encryption"></a>
## Cookies and Encryption

The `EncryptCookies` middleware, in the `web` [middleware group](middleware.md#middleware-groups), decrypts incoming cookies and encrypts cookies present on the response as it returns through the middleware, except excluded cookies.

Cookies attached by outer middleware after `EncryptCookies` returns are sent unencrypted, whether attached with `with_cookie`, `without_cookie`, or a raw `Set-Cookie` header. Place middleware inside `EncryptCookies` if its outgoing cookies should be encrypted.

Each value is bound to its cookie's name, so an encrypted value can't be moved to another cookie, and a value that doesn't decrypt is dropped, as if the browser hadn't sent it.

<a name="excluding-cookies-from-encryption"></a>
### Excluding Cookies From Encryption

If a cookie must be readable by JavaScript or another application, exclude it from encryption:

```rust
use laravel::cookie::EncryptCookies;

.with_middleware(|middleware, _| {
    middleware.replace(EncryptCookies::except(["theme"]));
})
```

For JavaScript to read it, also turn off `HttpOnly` when attaching the cookie:

```rust
Response::new("Saved").with_cookie(Cookie::new("theme", "dark").http_only(false))
```

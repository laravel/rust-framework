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

Cookies let your application keep small pieces of data in the user's browser, such as a preferred theme. You read them from the incoming `Request` and attach them to the response you return.

Routes in the `web` group encrypt their cookies, so clients can't read or tamper with the values. Routes outside it, such as your API's, send cookies as they are. The `Cookie` builder and encryption middleware live in `laravel::cookie`.

<a name="reading-cookies"></a>
## Reading Cookies

To read a cookie from the request, use `cookie`:

```rust
let theme = request.cookie("theme"); // Option<String>

if request.cookie("theme").is_some() {
    // ...
}
```

In the `web` group, values are already decrypted for you. `request.cookie` always returns what the browser sent, so cookies you set or delete on the response don't change it.

<a name="sending-cookies"></a>
## Sending Cookies

To send a cookie, attach it with `with_cookie`. A `(name, value)` pair makes a cookie that lasts until the browser closes:

```rust
use laravel::Response;

Response::new("Saved").with_cookie(("theme", "dark"))
```

Redirects, views, files and streams have the same method. Other response types, such as `Json`, get it from the `ResponseExt` trait, which is in `laravel::prelude`:

```rust
use laravel::Redirect;
use laravel::http::{Json, ResponseExt};

let redirect = Redirect::to("/").with_cookie(("theme", "dark"));

let response = Json(["saved"]).with_cookie(("theme", "dark"));
```

Attaching a cookie with the same name, path and domain as an earlier one replaces it. Middleware can attach cookies to the response it gets from `next.run(request)`, too.

> [!NOTE]
> Cookies belong to the response carrying them. If your handler returns an error or panics instead of returning that response, its cookies aren't sent.

<a name="cookie-attributes"></a>
### Cookie Attributes

For more control, build the cookie with `Cookie`. Its lifetime is a [span](time.md), such as `30.days()`:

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

Without `max_age`, `expires` or `forever`, a cookie lasts until the browser closes. Unless you set them yourself, a cookie gets your session cookie's `Path`, `Domain`, `Secure` and `SameSite` attributes, and is `HttpOnly`. Outside an application context, the defaults are `Path=/`, `SameSite=Lax` and `HttpOnly`.

<a name="deleting-cookies"></a>
### Deleting Cookies

To remove a cookie from the browser, use `without_cookie`, which sends an expired one in its place:

```rust
let response = Response::new("Deleted").without_cookie("tour");

let redirect = Redirect::to("/").without_cookie("remember");
```

Given just a name, it uses the default path and domain. To delete a cookie you set with a custom path or domain, pass a `Cookie` with the same ones:

```rust
Response::new("Deleted")
    .without_cookie(Cookie::new("tour", "").path("/admin").domain("example.com"))
```

Deleting a cookie also replaces any cookie already attached with the same name, path and domain.

<a name="cookies-and-encryption"></a>
## Cookies and Encryption

The `EncryptCookies` middleware, part of the `web` [middleware group](middleware.md#middleware-groups), decrypts incoming cookies and encrypts the cookies on the outgoing response. Each value is bound to its cookie's name, so it can't be copied into another cookie. A value that doesn't decrypt is dropped, as if the browser hadn't sent it.

> [!WARNING]
> Only cookies on the response as it passes back through `EncryptCookies` are encrypted. Cookies attached by middleware outside it are sent as they are, so place middleware inside `EncryptCookies` if its cookies should be encrypted.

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

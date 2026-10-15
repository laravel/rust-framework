# URL generation

- [Introduction](#introduction)
- [URLs for routes](#urls-for-routes)
    - [Route parameters](#route-parameters)
    - [Domain parameters](#domain-parameters)
    - [Your own types as parameters](#your-own-types-as-parameters)
    - [When linking fails](#when-linking-fails)
- [URLs for paths](#urls-for-paths)
    - [Packages' assets](#packages-assets)
- [Signed URLs](#signed-urls)
    - [Validating signed route requests](#validating-signed-route-requests)
    - [Responding to invalid signed routes](#responding-to-invalid-signed-routes)
- [Outside of a request](#outside-of-a-request)

<a name="introduction"></a>
## Introduction

Laravel Omega provides several helpers that generate URLs to your routes and paths. Use them to build links in your templates and API responses, and to redirect users elsewhere in your application.

<a name="urls-for-routes"></a>
## URLs for routes

Laravel Omega routes don't have names. Instead, a route is identified by its handler, so you generate a route's URL from the handler itself:

```rust
// route.get("/users/{user}", users::show);

let url = laravel::url::route(users::show, 1)?;    // "http://example.com/users/1"
```

When a route's URI changes, its links follow. The handler is a real function, so if you rename or remove it, every link to it fails to compile.

Templates can't name a function, so they use the handler's path instead: `{{ route("posts::show", post) }}`. See [Templates](templates.md#urls).

<a name="route-parameters"></a>
### Route parameters

Parameters fill the route's `{placeholders}` in order. Pass a single value, a tuple of values, or `()` for none:

```rust
laravel::url::route(home, ())?;                         // "http://example.com/"
laravel::url::route(users::show, 1)?;                   // "http://example.com/users/1"
laravel::url::route(comments::show, (1, 2))?;           // "http://example.com/posts/1/comments/2"
```

You can also pass parameters by name. Parameters that don't match a placeholder go into the query string:

```rust
laravel::url::route(users::index, [("page", 2)])?;      // "http://example.com/users?page=2"
laravel::url::route(users::show, [("user", "1"), ("tab", "posts")])?;  // "http://example.com/users/1?tab=posts"
```

Laravel Omega percent-encodes the values for you. To leave out trailing optional parameters, don't pass them:

```rust
// route.get("/archive/{year?}/{month?}", archive::show);

laravel::url::route(archive::show, ())?;          // "http://example.com/archive"
laravel::url::route(archive::show, 2026)?;        // "http://example.com/archive/2026"
laravel::url::route(archive::show, (2026, 10))?;   // "http://example.com/archive/2026/10"
```

You can't skip an optional segment in the middle. Passing only `month` fails, because the URL would read it as the `year`.

<a name="domain-parameters"></a>
### Domain parameters

For a route with a domain, the domain supplies the URL's host:

```rust
// route.domain("{account}.example.com").group(|route| {
//     route.get("/users/{user}", users::show);
// });

laravel::url::route(users::show, [("account", "acme"), ("user", "42")])?;
// "http://acme.example.com/users/42"

laravel::url::route(users::show, ("acme", 42))?;
// "http://acme.example.com/users/42"
```

Positional parameters fill the domain first, then the path. Laravel Omega never fills in domain parameters from the current request, so always pass them. Each one must be a single host label. The scheme and port come from the current request, or from `APP_URL` [outside of one](#outside-of-a-request). Redirects, templates, and signed URLs all handle domains the same way.

<a name="your-own-types-as-parameters"></a>
### Your own types as parameters

Strings and integers work as parameters without any setup. To pass your own types, such as models, implement `RouteParam`:

```rust
use laravel::url::RouteParam;

impl RouteParam for User {
    fn to_route_param(&self) -> String {
        self.id.to_string()
    }
}

let url = laravel::url::route(users::show, &user)?;
```

<a name="when-linking-fails"></a>
### When linking fails

Generating a route's URL returns a `laravel::Result`, because it fails in these cases:

- The handler doesn't handle any route.
- The handler handles several routes with different URIs or domains, so it's unclear which route you mean. Give each route its own handler, or make the others [redirect routes](routing.md#redirect-routes).
- A parameter is missing or empty.
- You pass more positional parameters than the route has placeholders, because the link would point somewhere else. Pass query parameters by name instead.

In a handler, `?` turns a failure into an error response, which the [error handler](errors.md) reports and renders like any other error.

<a name="urls-for-paths"></a>
## URLs for paths

The `to` helper generates an absolute URL for any path in your application:

```rust
let url = laravel::url::to("/about");     // "http://example.com/about"
```

`to` trims trailing slashes, so `to("/")` is `http://example.com`. It returns full URLs, such as `https://laravel.com` or `mailto:taylor@laravel.com`, unchanged, so you can pass it any URL or path you receive.

<a name="packages-assets"></a>
### Packages' assets

The `vendor_asset` helper generates the URL of an asset served by a [package](packages.md#assets). The URL includes a hash of the file, so it changes whenever the file does:

```rust
let url = laravel::url::vendor_asset("inspire", "inspire.css");   // "http://example.com/vendor/inspire/inspire.css?id=34b6aba934cd2bfe"
```

<a name="signed-urls"></a>
## Signed URLs

Laravel Omega can create "signed" URLs to routes. A signed URL has a signature in its query string that lets Laravel Omega verify that nobody has changed the URL since it was created. Signed URLs suit public routes that need protection against URL tampering, such as an emailed unsubscribe link.

To create a signed URL, use `signed_route`:

```rust
let url = laravel::url::signed_route(newsletter::unsubscribe, user.id)?;
```

The signature covers the whole URL, including its scheme, host, path, and query string, so a change to any part of it invalidates the signature.

For a link that expires, use `temporary_signed_route`. Give it a span from now, or the [date](time.md) when it should expire:

```rust
use laravel::time::ToSpan;

let url = laravel::url::temporary_signed_route(invoices::download, 30.minutes(), invoice.id)?;
let url = laravel::url::temporary_signed_route(invoices::download, laravel::now().end_of_day()?, invoice.id)?;
```

A `std::time::Duration` or `SystemTime` works too.

Laravel Omega signs URLs with your application's `APP_KEY`, so signing fails without one. The `signature` and `expires` query parameters are reserved, so don't use those names for your own parameters.

> [!NOTE]
> Laravel Omega and Laravel Classic applications that share an `APP_KEY` accept each other's absolute signed URLs, which helps while you migrate. The URLs may differ in query order and encoding. Laravel Omega doesn't support Laravel Classic's relative signed URLs.

<a name="validating-signed-route-requests"></a>
### Validating signed route requests

To verify that an incoming request has a valid signature, assign the `ValidateSignature` [middleware](middleware.md#assigning-middleware-to-routes) to the route:

```rust
use laravel::http::middleware::ValidateSignature;

route.get("/unsubscribe/{user}", newsletter::unsubscribe).middleware(ValidateSignature::new());
```

You can also check the signature yourself with the request's `has_valid_signature` method:

```rust
pub async fn unsubscribe(request: Request) -> laravel::Result<Redirect> {
    laravel::abort_unless(request.has_valid_signature(), 403)?;

    // ...
}
```

Sometimes your frontend, or a service such as your email provider's link tracking, needs to add parameters to a signed URL. Tell the middleware to ignore them:

```rust
ValidateSignature::new().ignore(["utm_source", "utm_campaign"])
```

To ignore parameters on every signed URL, list them in `APP_SIGNED_URL_IGNORE` instead. `has_valid_signature` ignores them too:

```ini
APP_SIGNED_URL_IGNORE=utm_source,utm_campaign,fbclid
```

> [!WARNING]
> Anyone can change ignored parameters, so don't trust their values. Laravel Omega never ignores the `expires` parameter, because ignoring it would let anyone extend a temporary link.

Laravel Omega checks a signed URL against the scheme and host of the incoming request. If your application runs behind a load balancer that terminates TLS, [trust the load balancer](middleware.md#trusting-proxies), so a URL signed for `https` isn't checked as `http`.

<a name="responding-to-invalid-signed-routes"></a>
### Responding to invalid signed routes

When someone visits a signed URL with an invalid or expired signature, they receive a `403` response. The error is an `InvalidSignature`. It's `InvalidSignature::Incorrect` when the URL was changed or never signed, and `InvalidSignature::Expired` when a temporary link has run out. To customize the response, such as offering a fresh link, register a [renderer](errors.md#rendering-errors):

```rust
use laravel::url::InvalidSignature;

exceptions.render(|invalid: &InvalidSignature, _request, status| {
    (*invalid == InvalidSignature::Expired).then_some((status, "This link has expired. Please request a new one."))
});
```

<a name="outside-of-a-request"></a>
## Outside of a request

During a request, URLs start with the request's scheme and host. In [`Application::scope`](context.md#working-outside-a-request), where there's no request, they start with your `APP_URL` instead. Either way, the helpers need the application's [context](context.md), so a task you spawn must take the context along.

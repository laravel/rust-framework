# URL Generation

- [Introduction](#introduction)
- [URLs for Routes](#urls-for-routes)
    - [Route Parameters](#route-parameters)
    - [Domain Parameters](#domain-parameters)
    - [Your Own Types as Parameters](#your-own-types-as-parameters)
    - [When Linking Fails](#when-linking-fails)
- [URLs for Paths](#urls-for-paths)
    - [Packages' Assets](#packages-assets)
- [Signed URLs](#signed-urls)
    - [Validating Signed Route Requests](#validating-signed-route-requests)
    - [Responding to Invalid Signed Routes](#responding-to-invalid-signed-routes)
- [Outside of a Request](#outside-of-a-request)

<a name="introduction"></a>
## Introduction

Use URL helpers to link to routes and paths from your handlers, templates and API responses. The same helpers generate redirect destinations.

<a name="urls-for-routes"></a>
## URLs for Routes

Laravel Omega routes don't have names. Instead, a route is identified by its handler, so the URL of a route is generated from the handler itself:

```rust
// route.get("/users/{user}", users::show);

let url = laravel::url::route(users::show, 1)?;    // "http://example.com/users/1"
```

Links follow a route when its URI changes. Because the handler is a real function, renaming or removing it makes its callers fail to compile.

A handler can even link to its own route, such as to its next page.

Templates, which can't name a function, name the handler's path instead: `{{ route("posts::show", post) }}`. See [Templates](templates.md#urls).

<a name="route-parameters"></a>
### Route Parameters

Parameters fill the route's `{placeholders}` in order. Pass a single value, a tuple of values, or `()` for none:

```rust
laravel::url::route(home, ())?;                         // "http://example.com/"
laravel::url::route(users::show, 1)?;                   // "http://example.com/users/1"
laravel::url::route(comments::show, (1, 2))?;           // "http://example.com/posts/1/comments/2"
```

You may also pass parameters by name. Any that aren't placeholders are added to the query string:

```rust
laravel::url::route(users::index, [("page", 2)])?;      // "http://example.com/users?page=2"
laravel::url::route(users::show, [("user", "1"), ("tab", "posts")])?;  // "http://example.com/users/1?tab=posts"
```

Values are percent-encoded for you.

Omit trailing optional parameters to generate a shorter URL:

```rust
// route.get("/archive/{year?}/{month?}", archive::show);

laravel::url::route(archive::show, ())?;          // "http://example.com/archive"
laravel::url::route(archive::show, 2026)?;        // "http://example.com/archive/2026"
laravel::url::route(archive::show, (2026, 10))?;   // "http://example.com/archive/2026/10"
```

Optional segments cannot be skipped: supplying only `month` fails because the URL would be read as `year`.

<a name="domain-parameters"></a>
### Domain Parameters

For a domain route, the route's domain supplies the URL's host:

```rust
// route.domain("{account}.example.com").group(|route| {
//     route.get("/users/{user}", users::show);
// });

laravel::url::route(users::show, [("account", "acme"), ("user", "42")])?;
// "http://acme.example.com/users/42"

laravel::url::route(users::show, ("acme", 42))?;
// "http://acme.example.com/users/42"
```

Positional parameters fill the domain first, then the path. Domain parameters must be supplied explicitly, even while handling a request on that domain, and each value must be a single host label. The scheme and port come from the request, or `APP_URL` in an application scope. Extra named parameters still become query parameters. Redirects, template helpers and signed URLs use the same domain-aware generation.

<a name="your-own-types-as-parameters"></a>
### Your Own Types as Parameters

Strings and integers are parameters out of the box. To pass your own types, such as models, implement `RouteParam`:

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
### When Linking Fails

Generating a route's URL returns a `laravel::Result`, since it can fail:

- when the handler handles no route;
- when the handler handles routes with different URIs or domains, so there's no telling which one you mean. Give each route its own handler, or make the others [redirect routes](routing.md#redirect-routes);
- when a parameter is missing;
- when there are more positional parameters than the route has placeholders, since the link would point somewhere else. Pass query parameters by name instead.

In a handler that returns `laravel::Result`, the `?` operator turns a failure into an error response, reported and rendered by the [error handler](errors.md). Debug mode shows the cause; production hides the details.

<a name="urls-for-paths"></a>
## URLs for Paths

The `url` helper generates an absolute URL for any path in your application:

```rust
let url = laravel::url::to("/about");     // "http://example.com/about"
```

As with PHP Laravel's `url()`, trailing slashes are trimmed, so `url("/")` is `http://example.com`, and a URL is returned as it is, such as `https://laravel.com` or `mailto:taylor@laravel.com`, so you may pass along whatever you were given.

<a name="packages-assets"></a>
### Packages' Assets

The `vendor_asset` helper generates the URL of an asset a [package](packages.md#assets) serves, with a hash of the file, so the URL changes when the file does:

```rust
let url = laravel::url::vendor_asset("inspire", "inspire.css");   // "http://example.com/vendor/inspire/inspire.css?id=34b6aba934cd2bfe"
```

<a name="signed-urls"></a>
## Signed URLs

Signed URLs include a signature in their query string, allowing Laravel Omega to detect changes to the URL. They're useful for public links whose parameters must stay intact, such as an emailed unsubscribe link.

Create one with `signed_route`:

```rust
let url = laravel::url::signed_route(newsletter::unsubscribe, user.id)?;
```

The signature covers the whole URL: its scheme, host, path and query string. Changing any of it, such as the user's ID, makes the signature invalid.

Use `temporary_signed_route` for a link that expires. Give it how long from now, as a span, or the [date](time.md) at which it should expire:

```rust
use laravel::time::ToSpan;

let url = laravel::url::temporary_signed_route(invoices::download, 30.minutes(), invoice.id)?;
let url = laravel::url::temporary_signed_route(invoices::download, laravel::now().end_of_day()?, invoice.id)?;
```

A `std::time::Duration` or `SystemTime` works too.

Signatures are made with your application's `APP_KEY`, so generating one fails if you don't have a key. Since the signature and expiration are carried in the `signature` and `expires` query parameters, those names can't be used for your own parameters.

> [!NOTE]
> Laravel Omega computes signatures as PHP Laravel does, so a Laravel Omega application and a PHP Laravel application sharing an `APP_KEY` accept each other's absolute signed URLs, which is handy while moving an application from one to the other. The URLs themselves may differ in their query's order and encoding, and PHP Laravel's relative signed URLs aren't supported.

<a name="validating-signed-route-requests"></a>
### Validating Signed Route Requests

To verify that an incoming request has a valid signature, assign the `ValidateSignature` [middleware](middleware.md#assigning-middleware-to-routes) to the route:

```rust
use laravel::http::middleware::ValidateSignature;

route.get("/unsubscribe/{user}", newsletter::unsubscribe).middleware(ValidateSignature::new());
```

Or, check the signature yourself, with the request's `has_valid_signature` method:

```rust
pub async fn unsubscribe(request: Request) -> laravel::Result<Redirect> {
    laravel::abort_unless(request.has_valid_signature(), 403)?;

    // ...
}
```

Sometimes, you may need to allow your application's frontend, or a service such as your email provider's link tracking, to add parameters to a signed URL. Let the middleware ignore them:

```rust
ValidateSignature::new().ignore(["utm_source", "utm_campaign"])
```

To ignore parameters on every signed URL, such as the ones your email provider adds to every link, list them in `APP_SIGNED_URL_IGNORE` instead. They're ignored by `has_valid_signature` too:

```ini
APP_SIGNED_URL_IGNORE=utm_source,utm_campaign,fbclid
```

Ignored parameters can be changed by anyone, so don't trust their values. The `expires` parameter is never ignored, even if you ask, since ignoring it would let anyone extend a temporary link.

Signed URLs are validated against the scheme and host the request was made to. If your application runs behind a load balancer that terminates TLS, make sure it's [trusted](middleware.md#trusting-proxies), so a URL signed for `https` isn't checked as `http`.

<a name="responding-to-invalid-signed-routes"></a>
### Responding to Invalid Signed Routes

When someone visits a signed URL that has an invalid or expired signature, they receive a `403` response. The error is an `InvalidSignature`, which tells you why: `InvalidSignature::Incorrect` when the URL was changed or never signed, or `InvalidSignature::Expired` when a temporary link's time has passed. To customize the response, such as offering a fresh link when one expired, register a [renderer](errors.md#rendering-errors):

```rust
use laravel::url::InvalidSignature;

exceptions.render(|invalid: &InvalidSignature, _request, status| {
    (*invalid == InvalidSignature::Expired).then_some((status, "This link has expired. Please request a new one."))
});
```

<a name="outside-of-a-request"></a>
## Outside of a Request

While handling a request, URLs start with the scheme and host the request was made to. In [`Application::scope`](context.md#working-outside-a-request), where there's no request, they start with your application's `APP_URL` instead. Either way, the helpers need the application's [context](context.md), so they can't be used in a task you spawned without taking the context along.

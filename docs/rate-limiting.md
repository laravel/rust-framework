# Rate limiting

- [Introduction](#introduction)
    - [Choosing a store](#choosing-a-store)
- [Limiting actions](#limiting-actions)
    - [Counting attempts yourself](#counting-attempts-yourself)
    - [Clearing attempts](#clearing-attempts)
- [Limiting requests](#limiting-requests)
    - [Inline limits](#inline-limits)
    - [Named limiters](#named-limiters)
    - [Segmenting limits](#segmenting-limits)
    - [Multiple limits](#multiple-limits)
    - [Custom responses](#custom-responses)
    - [Response headers](#response-headers)
- [How requests are counted](#how-requests-are-counted)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

The `laravel::rate_limiter` module limits how often something can happen within a window of time, such as how many messages a user can send a minute. It counts in your application's [cache](cache.md), so every server sharing the cache store shares the count.

To limit requests to your routes, use the [`Throttle`](#limiting-requests) middleware, which is built on the same counts.

<a name="choosing-a-store"></a>
### Choosing a store

The rate limiter counts in your default cache store. To count in another store, such as Redis while the rest of your cache lives in the database, name it in `CACHE_LIMITER`:

```ini
CACHE_STORE=database
CACHE_LIMITER=redis
```

A config file can set it in code, through `config.cache.limiter`. The `memory` store counts only within one process, so use a shared store, such as `redis` or `database`, when your application runs on several servers.

<a name="limiting-actions"></a>
## Limiting actions

`attempt` counts an attempt at a key and runs its callback, unless that makes more attempts than the maximum within the window. It returns the callback's value, or `None` when the callback didn't run. The key is any string that names what you're limiting:

```rust
use laravel::rate_limiter;
use laravel::time::ToSpan;

let sent = rate_limiter::attempt(&format!("send-message:{}", user.id), 5, 1.minute(), || async {
    // Send the message...
})
.await?;

if sent.is_none() {
    return Err(laravel::abort_with(429, "Too many messages sent!"));
}
```

The first attempt at a key starts its window, and the count starts over once the window has passed. The window can be a span, such as `2.minutes()`, or a `std::time::Duration`.

<a name="counting-attempts-yourself"></a>
### Counting attempts yourself

To check and count separately, use `too_many_attempts` and `hit`. `hit` counts an attempt and returns the attempts in the window so far:

```rust
let key = format!("send-message:{}", user.id);

if rate_limiter::too_many_attempts(&key, 5).await? {
    let seconds = rate_limiter::available_in(&key).await?.as_secs();

    return Err(laravel::abort_with(429, format!("You may try again in {seconds} seconds.")));
}

rate_limiter::hit(&key, 1.minute()).await?;

// Send the message...
```

`attempts` returns the attempts in the current window, `remaining(key, max)` the attempts left before `max`, and `available_in` how long until the count starts over, as a `Duration`.

> [!NOTE]
> Checking and then hitting are two operations, so two concurrent requests can both pass the check. When a limit must hold exactly, use `attempt`, or compare the count `hit` returns, since each hit is counted atomically.

To count in a store other than the limiter's, use `rate_limiter::store`:

```rust
let limiter = rate_limiter::store("redis")?;

limiter.hit("exports", 1.hour()).await?;
```

<a name="clearing-attempts"></a>
### Clearing attempts

`clear` forgets a key's attempts, such as after a user signs in successfully:

```rust
rate_limiter::clear(&format!("sign-in:{email}")).await?;
```

<a name="limiting-requests"></a>
## Limiting requests

The `Throttle` middleware limits how often each client can request a route or a [group of routes](routing.md#route-groups). Once a client has used up its requests, it gets a `429 Too Many Requests` response until the window passes. Like any error, the `429` is JSON for [API routes](routing.md).

<a name="inline-limits"></a>
### Inline limits

For a simple limit, give it inline. Each client's requests are counted by its IP address:

```rust
use laravel::http::middleware::Throttle;

route.post("/podcasts", podcasts::store).middleware(Throttle::per_minute(10));

route.middleware(Throttle::per_hour(1_000)).group(|route| {
    route.get("/reports", reports::index);
});
```

`Throttle` also has `per_second` and `per_day`, and `Throttle::new(max, decay)` takes any window, such as `Throttle::new(100, 5.minutes())`. Behind a load balancer, [trust its proxies](middleware.md#trusting-proxies) so the client's address comes from `X-Forwarded-For`, or every client will share the load balancer's address and its limit.

<a name="named-limiters"></a>
### Named limiters

A named limiter decides the limits for each request in code, in `src/app.rs`:

```rust
use laravel::rate_limiter::Limit;

Application::configure()
    .with_rate_limiters(|limiters, _| {
        limiters.define("api", |_request| Limit::per_minute(60));
    })
```

Attach it by name with `Throttle::using`:

```rust
route.middleware(Throttle::using("api")).group(|route| {
    route.get("/podcasts", podcasts::index);
});
```

To limit every API route, add it to the `api` group:

```rust
.with_middleware(|middleware, _| {
    middleware.api(|api| {
        api.append(Throttle::using("api"));
    });
})
```

A request to a route whose limiter isn't defined fails with a `500`. A [service provider](providers.md) defines limiters with `app.rate_limiters()` in its `register` hook. The application's limiters are defined after every provider's, so a limiter with the same name replaces the provider's.

The limiter is a function from the [request](requests.md) to its limits. `Limit` has `per_second`, `per_minute`, `per_hour`, and `per_day`, and `Limit::new(max, decay)` takes any window. `Limit::none()` lifts the limit, such as for your own services:

```rust
limiters.define("api", |request| match request.header("x-internal-token") {
    Some(token) if token == INTERNAL_TOKEN => Limit::none(),
    _ => Limit::per_minute(60),
});
```

<a name="segmenting-limits"></a>
### Segmenting limits

A limit counts each client's requests by IP address. To count by something else, give the limit a key with `by`. Requests with the same key share the limit:

```rust
limiters.define("uploads", |request| {
    let team = request.header("x-team-id").unwrap_or("none").to_owned();

    Limit::per_minute(100).by(team)
});
```

A fixed key gives every client one shared limit:

```rust
limiters.define("global", |_request| Limit::per_minute(1_000).by("global"));
```

<a name="multiple-limits"></a>
### Multiple limits

A limiter can return several limits, in an array or a `Vec`, and a request must satisfy all of them:

```rust
limiters.define("login", |request| {
    let email = request.header("x-email").unwrap_or_default().to_owned();

    [Limit::per_minute(500), Limit::per_minute(3).by(email)]
});
```

Limits count separately, even with the same key, so you don't need to make each key unique.

<a name="custom-responses"></a>
### Custom responses

Instead of the `429` error, a limit can answer with your own response. The callback receives the request and the [rate limit headers](#response-headers), which Laravel Omega adds to your response unless you set them yourself:

```rust
limiters.define("global", |_request| {
    Limit::per_minute(1_000).by("global").response(|_request, _headers| {
        (StatusCode::TOO_MANY_REQUESTS, "Custom response...")
    })
});
```

<a name="response-headers"></a>
### Response headers

Every throttled response tells the client where it stands:

| Header | When | Value |
| --- | --- | --- |
| `X-RateLimit-Limit` | Always | The requests the limit allows in its window |
| `X-RateLimit-Remaining` | Always | The requests left in the window |
| `Retry-After` | Over the limit | The seconds until the client may try again |
| `X-RateLimit-Reset` | Over the limit | When the client may try again, as a Unix timestamp |

When a route has several limits, such as a group's and its own, the headers describe the limit with the fewest requests remaining.

<a name="how-requests-are-counted"></a>
## How requests are counted

Each limit's window starts at the first request it counts, and ends after the limit's window has passed. A request is counted before the route handles it, whatever the response, in one atomic operation in the store:

- The `memory` store counts under its lock.
- The `database` store counts with a compare-and-swap update, or by inserting the row for the first request.
- The `redis` store counts with one Lua script, in one round trip.

So concurrent requests are counted exactly: a limit of 10 lets exactly 10 requests through, however many arrive at once. A request over the limit is counted too, but it doesn't move the end of the window, so a client that keeps trying is still let back in when the window ends.

A [custom cache store](cache.md#custom-drivers) counts with its `increment_or_add`, and keeps when the count starts over in a second key, unless it implements `hit` and `hits` itself.

<a name="testing"></a>
## Testing

Windows follow the application's clock in the `memory` and `database` stores, so tests can [travel in time](testing.md#time-travel) past a window rather than wait for it:

```rust
#[laravel::test]
async fn sending_is_limited(app: Application) {
    app.freeze_time();

    for _ in 0..10 {
        app.post("/messages").await.assert_ok();
    }
    app.post("/messages").await.assert_status(429).assert_header("retry-after", "60");

    app.travel(1.minute());
    app.post("/messages").await.assert_ok();
}
```

Tests send requests from `127.0.0.1` unless they set another address with `with_ip`, so requests in one test share their limits.

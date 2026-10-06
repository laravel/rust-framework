# Rate Limiting

- [Introduction](#introduction)
- [Limiting an Action](#limiting-an-action)
- [Inspecting a Limit](#inspecting-a-limit)
- [The Throttle Middleware](#the-throttle-middleware)
    - [A Key of Your Own](#a-key-of-your-own)
    - [Headers](#headers)

<a name="introduction"></a>
## Introduction

The rate limiter counts how often something happens within a stretch of time, such as sign-in attempts for an account, or requests to a route. The count lives in the default [cache](cache.md) store, so every request that uses that store shares it. Flushing the cache starts every count over.

Each hit is one atomic store operation that counts it and starts the window when it's the first, so requests at the same moment are counted exactly and none slip over a limit. The count is the value at the key, and the window is its expiry.

For incoming HTTP requests, use the [`Throttle`](#the-throttle-middleware) middleware.

<a name="limiting-an-action"></a>
## Limiting an Action

`attempt` counts one more attempt, then runs a closure unless that's more than `max`. The attempts last for `decay` from the first one. The closure's result is `Some` when it ran, and `None` when it did not. Because the attempt is counted first, concurrent callers can't run it more than `max` times, and every call counts, whether the closure ran, failed or panicked:

```rust
use std::time::Duration;

let sent = laravel::rate_limiter::attempt(
    &format!("reminder:{user}"),
    1,
    Duration::from_secs(3600),
    || async { send_reminder().await },
)
.await?;

if sent.is_none() {
    // Already sent within the hour.
}
```

The decay is a `Duration`, and it comes before the closure. PHP Laravel's `RateLimiter::attempt` takes the closure third and an optional decay in seconds fourth.

You can count attempts yourself. `hit` records one more and returns how many there have been, this one included. The first hit starts the clock. Later hits in that window do not extend it:

```rust
use std::time::Duration;

let key = format!("sign-in:{email}");

if laravel::rate_limiter::too_many_attempts(&key, 5).await? {
    let seconds = laravel::rate_limiter::available_in(&key).await?.as_secs();
    return Err(laravel::abort_with(429, format!("Try again in {seconds} seconds.")));
}

laravel::rate_limiter::hit(&key, Duration::from_secs(60)).await?;
```

`clear` forgets the attempts, which is what you want after a successful sign-in:

```rust
laravel::rate_limiter::clear(&format!("sign-in:{email}")).await?;
```

<a name="inspecting-a-limit"></a>
## Inspecting a Limit

`attempts` is how many hits are counted, or `0`. `remaining` is how many are left before `max`, and never goes below `0`. `too_many_attempts` is whether the key has had `max` attempts or more and the window is still open. `available_in` is how long until the attempts start over, as a `Duration`, or zero when there is no window:

```rust
let left = laravel::rate_limiter::remaining(&key, 5).await?;
let retry_after = laravel::rate_limiter::available_in(&key).await?;
```

There is no registry of named limiters yet, such as PHP Laravel's `RateLimiter::for`. Choose a key in the call, or with [`Throttle::by`](#a-key-of-your-own).

<a name="the-throttle-middleware"></a>
## The Throttle Middleware

`Throttle` limits how often a route may be requested. Past the limit, the response is `429` with the message `Too Many Attempts.` A request is counted before the route handles it, whatever the response, in the same single store operation. Requests over the limit count too, without moving when it resets:

```rust
use laravel::http::middleware::Throttle;

route.post("/sign-in", sign_in).middleware(Throttle::per_minute(5));
route.get("/search", search).middleware(Throttle::per_hour(300));
```

`per_minute` and `per_hour` are the common windows. `Throttle::new` takes a maximum and a `Duration` of your own:

```rust
use std::time::Duration;

use laravel::http::middleware::Throttle;

route.post("/export", export).middleware(Throttle::new(10, Duration::from_secs(120)));
```

By default, requests are counted by client. The cache key is a hash of the host, the client IP address, the maximum, and the window length. One `Throttle` on a group of routes is a single budget for all of them: two routes that allow 60 requests a minute share those 60, per client. Two throttles with different limits count apart, so a stricter route does not spend the looser route's budget.

A route may carry more than one `Throttle`. The response reports the one with the fewest attempts left.

The `429` is rendered like any other error. A route in the `api` group, or a client that [expects JSON](requests.md#content-negotiation), receives JSON. Everyone else receives the error page.

<a name="a-key-of-your-own"></a>
### A Key of Your Own

`by` counts requests by a key you choose, instead of by client IP address. Requests with the same key share a limit, even when their maximums differ: a custom key does not include the limit. The key is stored as you return it, so [`clear`](#limiting-an-action) can reset it. The default key can't: it is a hash.

```rust
use laravel::http::middleware::Throttle;

route.post("/export", export).middleware(
    Throttle::per_minute(10).by(|request| request.bearer_token().unwrap_or("guest").to_owned()),
);
```

There is no built-in per-user limiter yet. `by` is how you count by a user, a token, or anything else on the request.

<a name="headers"></a>
### Headers

Every response that passes the middleware says where the client stands:

| Header | Meaning |
| --- | --- |
| `X-RateLimit-Limit` | How many requests the window allows. |
| `X-RateLimit-Remaining` | How many are left after this one. |

A `429` also sends `Retry-After`, the seconds to wait, and `X-RateLimit-Reset`, when the client may try again, as a Unix timestamp. `X-RateLimit-Remaining` is `0`.

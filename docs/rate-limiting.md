# Rate Limiting

- [Introduction](#introduction)
    - [Cache configuration](#cache-configuration)
- [Throttling routes](#throttling-routes)
    - [How requests are counted](#how-requests-are-counted)
    - [Several limits](#several-limits)
    - [One limit for every client](#one-limit-for-every-client)
    - [Choosing a limit for each request](#choosing-a-limit-for-each-request)
    - [Responses](#responses)
- [Limiting your own code](#limiting-your-own-code)
    - [Counting only some attempts](#counting-only-some-attempts)
    - [Outside a request](#outside-a-request)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Rate limiting lets you cap how many times something may happen within a span of time. For example, you might allow each user to post 60 messages a minute. Once a user reaches that limit, Laravel turns away their next messages with a `429 Too Many Requests` response.

Rate limits protect your application in other ways too, such as stopping a bot from guessing passwords, keeping one busy API client from slowing down everyone else, or keeping your application within an email provider's sending limits.

<a name="cache-configuration"></a>
### Cache configuration

Laravel keeps count of each client's attempts in your application's default [cache store](cache.md). The memory, database, and Redis stores all support rate limiting. The memory store keeps its counts inside a single process and loses them when the process restarts, so only use it on your own machine and in your tests. In production, use the database or Redis store, so your counts survive a deploy and every server shares them.

<a name="throttling-routes"></a>
## Throttling routes

To limit how often clients may call a route, attach a `Throttle` to the route in your route file. For example, this route accepts up to 60 messages a minute from each client:

```rust
use laravel::http::middleware::Throttle;
use laravel::rate_limit::Limit;

pub fn routes(route: &mut Router) {
    route
        .post("/messages", messages::store)
        .middleware(Throttle::new(Limit::per_minute(60)));
}
```

The `Limit` says how many attempts are allowed in a span of time. Besides `per_minute`, you may use `per_second`, `per_hour`, `per_day`, or `per` with a span of your own choosing, such as `Limit::per(100, 5.minutes())`.

A limit doesn't reset all at once at the end of each minute. Instead, it works like a [token bucket](https://en.wikipedia.org/wiki/Token_bucket): a client may use all of its attempts right away, and then gets them back gradually. For example, a client that makes 60 requests to this route within a few seconds may make its next request about a second later, and one more each second after that.

Since a `Throttle` is a [middleware](middleware.md), you may attach it anywhere a middleware goes, such as a route group. For example, to limit every route in your API at once, add a throttle to the `api` middleware group in `src/app.rs`:

```rust
.with_middleware(|middleware, _| {
    middleware.api(|api| {
        api.append(Throttle::new(Limit::per_minute(60)));
    });
})
```

Keep in mind that routes with the same limit share each client's count. For example, a client that makes 60 requests to `/messages` above has also used up its requests on every other route throttled at `per_minute(60)`. If you'd like a route to keep a count of its own, give its throttle a bucket name:

```rust
route
    .post("/uploads", uploads::store)
    .middleware(Throttle::new(Limit::per_minute(60)).bucket("uploads"));
```

If a route sits in several groups that each have a throttle, every one of those throttles counts the request. To keep a group's throttle from running on one route, such as a status page your monitoring service checks every few seconds, use [`without_middleware`](middleware.md#excluding-middleware):

```rust
route.get("/status", status::show).without_middleware::<Throttle>();
```

<a name="how-requests-are-counted"></a>
### How requests are counted

A throttle keeps a separate count for each client. When the user is logged in, Laravel counts all of their requests together, whichever device or IP address they come from. A guest's requests are counted by their IP address, as your [trusted proxies](middleware.md#trusting-proxies) report it.

Laravel finds the logged-in user from the session, or from a [request guard](authentication.md#request-guards), such as an `ApiTokens` guard that reads API tokens. A request guard finds the user for each request in its own middleware, `Authenticate::via`, so attach the throttle after it. If the throttle runs first, it doesn't know who the user is yet, and counts every request by IP address:

```rust
use laravel::auth::Authenticate;

route
    .get("/api/me", users::me)
    .middleware(Authenticate::via::<ApiTokens>())
    .middleware(Throttle::new(Limit::per_minute(60)));
```

<a name="several-limits"></a>
### Several limits

Sometimes one limit isn't enough. For example, an export route might allow a burst of 10 exports a minute, but no more than 100 in a day. To apply several limits at once, chain them with `and`. Laravel only lets a request through when it's within every limit:

```rust
route
    .prefix("/exports")
    .middleware(Throttle::new(Limit::per_minute(10)).and(Limit::per_day(100)))
    .group(|route| {
        // ...
    });
```

<a name="one-limit-for-every-client"></a>
### One limit for every client

Some limits protect your application as a whole rather than limiting one client, such as a cap on how many sign-ups you can handle in a minute. Call `global` to count every client's requests together. Give the throttle a bucket name too, so it doesn't share its count with another route's global throttle. For example, this route allows 1,000 sign-ups a minute in total, no matter who makes them:

```rust
route
    .post("/signups", signups::store)
    .middleware(Throttle::new(Limit::per_minute(1_000)).bucket("signups").global());
```

<a name="choosing-a-limit-for-each-request"></a>
### Choosing a limit for each request

Sometimes the right limit depends on who's asking, such as a higher limit for customers on a bigger plan. To choose a limit for each request, write a [`#[middleware]` function](middleware.md#defining-middleware) that builds a `Throttle` and calls its `handle` method. Like any middleware, the function may take `Auth` and the other arguments a handler can.

For example, say each `User` has a `team_id` for the team they're on, and each `Team` has an `api_requests_per_minute` that comes from its plan. This middleware looks up the user's team, counts the team's requests together, and gives guests a lower limit:

```rust
use laravel::auth::Auth;
use laravel::http::middleware::Throttle;
use laravel::http::{Middleware, Next, middleware};
use laravel::rate_limit::Limit;

use crate::models::Team;

#[middleware]
pub async fn throttle_api(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    match auth.user().await? {
        Some(user) => {
            let team = Team::find_or_fail(user.team_id).await?;

            Throttle::new(Limit::per_minute(team.api_requests_per_minute))
                .bucket(format!("team:{}", team.id))
                .global()
                .handle(request, next)
                .await
        }
        None => Throttle::new(Limit::per_minute(10)).handle(request, next).await,
    }
}
```

Then attach `throttle_api` to your routes as you would a middleware of your own, as in `.middleware(throttle_api)`.

<a name="responses"></a>
### Responses

Laravel adds two headers to each response from a throttled route, so the client knows its limit and how many requests it has left:

```text
X-RateLimit-Limit: 60
X-RateLimit-Remaining: 42
```

A request over the limit never reaches your handler. Instead, Laravel responds with a `429 Too Many Requests`, and adds a `Retry-After` header that says how many seconds the client should wait before trying again.

The `429` response comes from a `TooManyAttempts` [error](errors.md), so Laravel renders it as JSON for requests that expect JSON, and as an error page for everyone else. If you'd like to show a page of your own, such as one that tells the user how long to wait, register a renderer for `TooManyAttempts` in `src/app.rs`. Laravel still adds the rate limit headers to your page's response:

```rust
use laravel::http::IntoResponse;
use laravel::inertia::props;
use laravel::rate_limit::TooManyAttempts;

.with_exceptions(|exceptions, _| {
    exceptions.render(|error: &TooManyAttempts, request, status| {
        let seconds = error.retry_after().as_secs().max(1);

        Some(
            request
                .inertia()?
                .render("Errors/TooManyAttempts", props! { seconds => seconds })
                .into_response()
                .with_status(status),
        )
    });
})
```

<a name="limiting-your-own-code"></a>
## Limiting your own code

Not everything you want to limit is a whole route. For example, you might let each user send 5 messages a minute from a handler that does other work too, or limit how fast a job calls an outside API. For these, call the functions in `laravel::rate_limit` yourself. Each one takes a key, which is any string you choose that names what you're counting, such as `messages:` followed by the user's ID. Each key keeps one count, so to count the same thing against two limits, such as a limit per minute and a limit per day, use a different key for each limit.

`attempt` counts one attempt and tells you whether it's within the limit. It returns two nested results. The outer one reports a problem reaching the cache, and the inner one is `Ok` with a `Quota` when the attempt is allowed, or `Err` with a `TooManyAttempts` when it isn't. In a handler, `??` unwraps both, so an attempt over the limit becomes the same `429` response that `Throttle` sends:

```rust
use laravel::auth::Authenticated;
use laravel::rate_limit::{self, Limit};

pub async fn store(user: Authenticated<User>) -> laravel::Result<Redirect> {
    rate_limit::attempt(&format!("messages:{}", user.id), Limit::per_minute(5)).await??;

    // Send the message...

    Ok(Redirect::back())
}
```

<a name="counting-only-some-attempts"></a>
### Counting only some attempts

Sometimes only some outcomes should count against a limit. On a login form, for example, you want to slow down someone guessing passwords, without counting the logins that succeed. Call `check` to see whether the limit allows another attempt without counting one, then call `hit` to count the attempt only when it fails. To forget a key's attempts, such as once a user logs in, call `clear`.

For example, this login handler allows 5 failed attempts a minute for each email address and IP address, and forgets the failures once the user logs in:

```rust
use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::rate_limit::{self, Limit};
use laravel::validation::ValidRequest;

#[laravel::form]
#[validate(anyone)]
pub struct Login {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
}

pub async fn login(auth: Auth<User>, login: ValidRequest<Login>) -> laravel::Result<Redirect> {
    let limit = Limit::per_minute(5);

    let key = format!("login:{}|{}", login.email.to_lowercase(), login.request().ip());

    rate_limit::check(&key, limit).await??;

    if let Err(error) = auth.attempt(&login.email, &login.password).await {
        rate_limit::hit(&key, limit).await?;
        return Err(error);
    }

    rate_limit::clear(&key).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

The handler takes a [`ValidRequest`](validation.md#reading-the-request-with-the-input) rather than `Valid`, so it receives the request along with the validated `Login` form, and can read the client's IP address.

<a name="outside-a-request"></a>
### Outside a request

In a [queued job](queues.md), `??` puts the job back on the queue until the limit allows it to run, rather than failing it. For example, this job sends at most 14 newsletters a second, which keeps your application under its email provider's sending limit:

```rust
use laravel::queue::{Queueable, job};
use laravel::rate_limit::{self, Limit};

#[derive(Queueable)]
pub struct SendNewsletter {
    pub user_id: i64,
}

#[job(retry_for = 1.hours())]
impl SendNewsletter {
    async fn handle(self) -> laravel::Result<()> {
        rate_limit::attempt("newsletter", Limit::per_second(14)).await??;

        // Send the newsletter...

        Ok(())
    }
}
```

A job like this may go back on the queue many times before it runs, so give it a `retry_for` time limit rather than a number of tries. If the limit wouldn't allow the job to run until after its `retry_for` ends, Laravel fails the job right away rather than letting it wait, and records the `TooManyAttempts` error as the reason it failed. To learn more, check out the queues guide's section on [limiting errors](queues.md#limiting-errors).

If you'd like to handle a job over the limit some other way, such as deleting the job, match on the result instead of using `??`:

```rust
use laravel::queue::Attempt;

async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
    match rate_limit::attempt("newsletter", Limit::per_second(14)).await? {
        Ok(_) => {
            // Send the newsletter...
        }
        Err(_) => attempt.delete(),
    }

    Ok(())
}
```

<a name="testing"></a>
## Testing

Each test gets an application of its own, and each application has its own in-memory cache, so one test's attempts never count against another's. To test what happens once time passes, such as the limit letting requests through again, [travel in time](testing.md#time-travel) instead of waiting. For example, this test makes 60 requests, checks that the next one is throttled, and then moves two minutes ahead:

```rust
use laravel::rate_limit::TooManyAttempts;
use laravel::testing::prelude::*;

#[laravel::test]
async fn messages_are_throttled(app: Application) {
    for _ in 0..60 {
        app.post("/messages").await.assert_ok();
    }

    app.post("/messages")
        .await
        .assert_status(429)
        .assert_header("x-ratelimit-remaining", "0")
        .assert_error::<TooManyAttempts>();

    app.travel(2.minutes());

    app.post("/messages").await.assert_ok();
}
```

Requests from a test come from `127.0.0.1`. Since guests are counted by IP address, use `with_ip` to send a request from a different client. To send a request as a logged-in user, whose requests are counted together, use `acting_as`:

```rust
app.post("/messages").with_ip([203, 0, 113, 7]).await.assert_ok();

app.post("/messages").acting_as(&user).await.assert_ok();
```

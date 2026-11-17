# API Authentication

- [Introduction](#introduction)
    - [Tokens or cookies](#tokens-or-cookies)
- [Setting up personal access tokens](#setting-up)
    - [The tokens table](#the-tokens-table)
- [Issuing tokens](#issuing-tokens)
    - [Logging in from a mobile app](#mobile-apps)
    - [Tokens that users create themselves](#tokens-that-users-create)
    - [Token abilities](#token-abilities)
    - [Token expiration](#token-expiration)
- [Protecting routes](#protecting-routes)
    - [Checking abilities](#checking-abilities)
- [Revoking tokens](#revoking-tokens)
- [Pruning expired tokens](#pruning-expired-tokens)
- [Authenticating a single-page app](#single-page-apps)
    - [Sharing the session with the API](#sharing-the-session)
    - [Logging in from the app](#logging-in-from-the-app)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

A mobile app, a command-line tool, or another server can't log in with a form and keep a session cookie. Instead, it sends a token with each request. Laravel issues these personal access tokens to your users: a user may create one on their account's settings page for a deploy script, and your mobile app may exchange the user's email and password for one when they log in. Each token can be limited to some actions, given an expiry, and revoked at any time.

Tokens belong to the users of your [session guard](authentication.md#registering-a-guard). Once you turn them on, `Authenticate`, `Auth<User>`, and `Authenticated<User>` work on your `api` routes as they do on your `web` routes: they find the user by the session where the route has one, and by the token in the request's `Authorization` header where it doesn't.

<a name="tokens-or-cookies"></a>
### Tokens or cookies

Use tokens for clients that you don't serve from your own domain, such as mobile apps and scripts. A single-page app that runs on your own domain, such as `app.example.com` calling `api.example.com`, should use the session cookie instead, as [Authenticating a single-page app](#single-page-apps) describes. Cookies keep the credentials out of reach of the app's JavaScript, and they get CSRF protection.

You may use either one alone, or both on the same routes.

<a name="setting-up"></a>
## Setting up personal access tokens

Turn tokens on in `src/app.rs`, next to the session guard:

```rust
use laravel::model;

use crate::models::User;

Application::configure()
    .with_auth(|auth, _| {
        auth.session::<model::Users<User>>();
        auth.tokens().prefix("acme_");
    })
```

The prefix is optional. Every token starts with it, followed by 59 letters and digits, such as `acme_00000000001hT2…`, so secret scanners, such as GitHub's, can recognize a token that someone commits by accident. Changing the prefix later doesn't affect tokens you've already issued.

<a name="the-tokens-table"></a>
### The tokens table

Laravel keeps tokens in the `personal_access_tokens` table on your default database connection, which the skeleton doesn't create. Create it in a [migration](migrations.md):

```rust
// database/migrations/2026_01_01_000000_create_personal_access_tokens_table.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("personal_access_tokens", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.string("name");
            table.string("token").length(64).unique();
            table.text("abilities");
            table.timestamp("last_used_at").nullable();
            table.timestamp("expires_at").nullable().index();
            table.timestamp("created_at");
        })
        .await
}
```

If your users have UUID or string IDs, make `user_id` a `uuid` or `string` column instead. The table stores a SHA-256 hash of each token, never the token itself, so a copy of your database doesn't give anyone working tokens.

<a name="issuing-tokens"></a>
## Issuing tokens

To issue a token, call `PersonalAccessToken::create` with the user and a name for the token. It stores the token and returns a `NewAccessToken`, whose `plain_text` is the token the client sends. Laravel stores only its hash, so show the plain text once, right after you create it.

<a name="mobile-apps"></a>
### Logging in from a mobile app

Your mobile app's login screen posts the user's email, their password, and a name for the device, such as "Taylor's iPhone". The handler checks the email and password with `validate`, which finds the user without logging them in, and returns a new token. Put the handler in a file such as `src/http/handlers/tokens.rs`:

```rust
use laravel::auth::{Auth, PersonalAccessToken};
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::{Valid, invalid};

#[laravel::form]
#[validate(anyone)]
pub struct CreateToken {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[validate(required, max_length = 255)]
    device_name: String,
}

pub async fn store(auth: Auth<User>, Valid(form): Valid<CreateToken>) -> laravel::Result<Json<serde_json::Value>> {
    let Some(user) = auth.validate(&form.email, &form.password).await? else {
        invalid!(email => "These credentials do not match our records.");
    };

    let token = PersonalAccessToken::create(&user, &form.device_name).await?;

    Ok(Json(json!({ "token": token.plain_text() })))
}
```

Route it in your `api` routes, in `src/routes/api.rs`:

```rust
use laravel::prelude::*;

use crate::http::handlers::tokens;

pub fn routes(route: &mut Router) {
    route.post("/tokens", tokens::store);
}
```

The app stores the token on the device and sends it in an `Authorization: Bearer` header with each request.

> [!NOTE]
> Throttle this route as you would a login form, so an attacker can't try thousands of passwords a minute. [Rate limiting](rate-limiting.md#counting-only-some-attempts) shows how.

<a name="tokens-that-users-create"></a>
### Tokens that users create themselves

Many applications let users create tokens for their own scripts on a settings page. The page lists the user's tokens with `PersonalAccessToken::of`. A `PersonalAccessToken` holds the token's name, abilities, and dates, but never the token or its hash, so you may pass the list straight to the page:

```rust
use laravel::auth::{Authenticated, PersonalAccessToken};
use laravel::inertia::{self, props};
use laravel::prelude::*;
use laravel::validation::Valid;

#[laravel::form]
#[validate(authenticated)]
pub struct NewToken {
    #[validate(required, max_length = 255)]
    name: String,
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<inertia::Response> {
    let tokens = PersonalAccessToken::of(&user).await?;

    inertia::render("settings/Tokens", props! { "tokens" => tokens })
}

pub async fn store(Authenticated(user): Authenticated<User>, Valid(form): Valid<NewToken>) -> laravel::Result<Redirect> {
    let token = PersonalAccessToken::create(&user, &form.name).await?;

    inertia::flash("token", token.plain_text())?;

    Ok(Redirect::back())
}
```

The new token reaches the page once, in its [flash data](inertia.md#flash-data), so it doesn't come back when the user returns to the page through their browser history.

<a name="token-abilities"></a>
### Token abilities

A token may do everything its user may do, unless you limit it to some abilities. An ability is a string you choose, such as `orders:read`. Pass the token's abilities to `abilities` when you create it:

```rust
let token = PersonalAccessToken::create(&user, &form.name)
    .abilities(["orders:read", "orders:create"])
    .await?;
```

`["*"]` gives a token every ability, as leaving out `abilities` does. Keep ability names in constants, so a typo doesn't compile:

```rust
pub const READ_ORDERS: &str = "orders:read";
```

<a name="token-expiration"></a>
### Token expiration

Tokens work until they're revoked. To make a token stop working after a while, give `expires_in` a [span](time.md):

```rust
use laravel::time::ToSpan;

let token = PersonalAccessToken::create(&user, &form.device_name)
    .expires_in(30.days())
    .await?;
```

A token's `expires_at` says when it stops working. To delete expired tokens from the table, see [Pruning expired tokens](#pruning-expired-tokens).

<a name="protecting-routes"></a>
## Protecting routes

Protect `api` routes with `Authenticate`, as you protect `web` routes. On a route without a session, it lets through requests whose token is valid, and gives every other request a `401`:

```rust
use laravel::auth::Authenticate;
use laravel::prelude::*;

use crate::http::handlers::{tokens, users};

pub fn routes(route: &mut Router) {
    route.post("/tokens", tokens::store);

    route.middleware(Authenticate).group(|route| {
        route.get("/user", users::me);
    });
}
```

Handlers on these routes take `Authenticated<User>` or `Auth<User>` and get the token's user:

```rust
use laravel::auth::Authenticated;
use laravel::prelude::*;

pub async fn me(Authenticated(user): Authenticated<User>) -> Json<User> {
    Json(user)
}
```

A token stops working when your `UserProvider` no longer finds its user, such as when the [provider leaves out suspended accounts](authentication.md#writing-your-own-provider).

<a name="checking-abilities"></a>
### Checking abilities

`CheckAbilities::all` lets through requests whose token has every ability you list, and `CheckAbilities::any` those whose token has at least one. A token without them gets a `403`:

```rust
use laravel::auth::{Authenticate, CheckAbilities};

route.middleware(Authenticate).group(|route| {
    route.get("/orders", orders::index).middleware(CheckAbilities::all(["orders:read"]));
    route.post("/orders", orders::store).middleware(CheckAbilities::any(["orders:create", "orders:admin"]));
});
```

In a handler, `token_can` on `Auth<User>` answers the same question for one ability:

```rust
use laravel::auth::Auth;
use laravel::http::NoContent;
use laravel::prelude::*;

pub async fn destroy(auth: Auth<User>, order: Order) -> laravel::Result<NoContent> {
    laravel::abort_unless(auth.token_can("orders:cancel").await?, 403)?;

    auth.authorize(OrderPolicy::cancel, &order).await?;

    // ...
}
```

A request that the session authenticates, such as one from your [single-page app](#single-page-apps), has every ability. Abilities limit a token, not a user, so keep checking what the user may do with [policies](authorization.md), as the handler above does.

<a name="revoking-tokens"></a>
## Revoking tokens

Revoking a token deletes it, and it stops working at once. A mobile app logs out by revoking the token it sent. `token` on `Auth<User>` returns the request's token:

```rust
use laravel::auth::Auth;
use laravel::http::NoContent;
use laravel::prelude::*;

pub async fn destroy(auth: Auth<User>) -> laravel::Result<NoContent> {
    if let Some(token) = auth.token().await? {
        token.revoke().await?;
    }

    Ok(NoContent)
}
```

`auth.logout()` logs out a session, so it fails on a request without one.

To revoke a token from a settings page, find it with `PersonalAccessToken::find`. It looks among the user's own tokens, so an ID from another account finds nothing:

```rust
use laravel::auth::{Authenticated, PersonalAccessToken};
use laravel::prelude::*;

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    if let Some(token) = PersonalAccessToken::find(&user, id).await? {
        token.revoke().await?;
    }

    Ok(Redirect::back())
}
```

`PersonalAccessToken::revoke_all(&user)` revokes every token the user has. Changing or resetting a password doesn't revoke tokens, so a user's scripts keep working. If you want a password change to log out every API client too, call `revoke_all` after `update_password`.

<a name="pruning-expired-tokens"></a>
## Pruning expired tokens

Expired tokens stay in the table until you delete them. The `auth:prune-tokens` command deletes tokens that expired more than 24 hours ago, or `--hours` ago. [Schedule](scheduling.md) it in `src/console/mod.rs`:

```rust
use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("auth:prune-tokens").daily();
}
```

<a name="single-page-apps"></a>
## Authenticating a single-page app

A single-page app, such as a React app at `app.example.com` that calls your API at `api.example.com`, doesn't need tokens. It logs in with your login route, and the browser sends the session cookie with every API call. JavaScript can't read the cookie, and the requests get [CSRF protection](csrf.md).

Your `api` routes don't start sessions, so turn on `stateful_api` in `src/app.rs`:

```rust
use laravel::http::middleware::PreventRequestForgery;

.with_middleware(|middleware, _| {
    middleware.stateful_api();
    middleware.replace(PreventRequestForgery::new().allow_same_site());
})
```

With it, an `api` request that carries the session cookie runs your `web` group's cookie, session, and CSRF middleware, and `Authenticate` finds its user by the session. A request with an `Authorization` header still authenticates by its token, so mobile apps and your single-page app may share routes. `allow_same_site` accepts requests from your other subdomains, such as `app.example.com`. Leave it out when the app is served from the API's own host.

Browsers never send the session to your API from another site's pages, so other sites can't act as your users.

> [!WARNING]
> The app and the API must share a domain, such as `example.com`, though they may be on different subdomains. Browsers treat each app on a shared host such as `laravel.cloud` as its own site, so give both a custom domain, or serve the app from the API's host.

<a name="sharing-the-session"></a>
### Sharing the session with the API

When the app and the API are on different subdomains, set the session cookie's domain in `.env`, so both receive the cookie:

```ini
SESSION_DOMAIN=.example.com
```

Every subdomain of that domain then receives the session cookie. Keep content that you don't control, such as user uploads, on a domain of its own.

The app's requests to the API are cross-origin, so allow its origin to send cookies in your [CORS](routing.md#cors) configuration, in `src/config/cors.rs`. Include the routes the app logs in and out with:

```rust
Cors {
    paths: vec!["api/*".to_owned(), "login".to_owned(), "logout".to_owned()],
    origins: Allowed::only(["https://app.example.com"]),
    credentials: true,
    // ...
}
```

The app's HTTP client must send cookies with each request. With Axios:

```js
axios.defaults.withCredentials = true;
axios.defaults.withXSRFToken = true;
```

<a name="logging-in-from-the-app"></a>
### Logging in from the app

The app logs in by posting to your [login route](authentication.md#attempting-a-login) in the `web` group, which starts the session. Return JSON or `NoContent` from it, since the app reads the response instead of following a redirect. The app's later calls to `api` routes carry the session cookie, and `auth.logout()` on your logout route ends the session.

Over HTTPS, browsers mark these requests as coming from your own site, and `PreventRequestForgery` accepts them. During development over plain HTTP, the app sends the `XSRF-TOKEN` cookie back in an `X-XSRF-TOKEN` header, as Axios does with `withXSRFToken`. Any response from a `web` route sets that cookie, so request a page of your application before the app's first post.

When the session expires, the API answers with a `401`, or a `419` for a stale CSRF token. Send the user to the app's login screen when it gets either.

<a name="testing"></a>
## Testing

To test a route as a token client, create a token and send it with `token`:

```rust
use laravel::auth::PersonalAccessToken;
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn tokens_without_the_ability_cannot_create_orders(app: Application) -> laravel::Result<()> {
    let user = create!(User { name: "Taylor", email: "taylor@laravel.com", password: "password" }).await?;
    let token = PersonalAccessToken::create(&user, "test").abilities(["orders:read"]).await?;

    app.get("/api/orders").token(token.plain_text()).await.assert_ok();
    app.post("/api/orders").token(token.plain_text()).await.assert_forbidden();

    Ok(())
}
```

`acting_as` skips the token. Its user has every ability, unless you limit them with `with_abilities`:

```rust
app.post("/api/orders")
    .acting_as(&user)
    .with_abilities(["orders:read"])
    .await
    .assert_forbidden();
```

On these requests, `auth.token()` returns `None`, since there's no token. To test code that revokes the request's token, send a real token.

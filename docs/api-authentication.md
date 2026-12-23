# API Authentication

- [Introduction](#introduction)
- [Getting started](#getting-started)
    - [The tokens table](#the-tokens-table)
- [Issuing tokens](#issuing-tokens)
    - [Token abilities](#token-abilities)
    - [Token expiration](#token-expiration)
- [Protecting routes](#protecting-routes)
    - [Checking abilities](#checking-abilities)
- [Revoking tokens](#revoking-tokens)
    - [Pruning expired tokens](#pruning-expired-tokens)
- [Authenticating mobile apps](#mobile-apps)
    - [Logging out](#logging-out)
- [Authenticating single-page apps](#single-page-apps)
    - [Sharing a session across subdomains](#sharing-the-session)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel provides built-in personal access tokens and cookie-based session authentication for authenticating routes in `src/routes/api.rs`, whether they are called by mobile applications, scripts, third-party integrations, or your own single-page app, all using your existing user provider and `Authenticate` middleware.

Inspired by GitHub's personal access tokens, Laravel lets each user generate multiple API tokens for their account from an account settings screen without the complexity of OAuth. You may grant each token specific abilities that restrict what it can do, and revoke individual tokens at any time. Tokens are stored hashed in a single database table and authenticate incoming requests through the `Authorization: Bearer` header.

> [!NOTE]
> You are not required to use Laravel's built-in personal access tokens. If you prefer your own API token format, key header, or signed credential scheme, you may register a custom [request guard](authentication.md#request-guards) to authenticate incoming API requests however your application requires.

<a name="getting-started"></a>
## Getting started

To enable personal access tokens, call `auth.tokens()` inside the `with_auth` closure in `src/app.rs` alongside your [session guard](authentication.md#registering-a-guard). Tokens automatically reuse your existing [database connection](database.md#configuration) and user provider:

```rust
use laravel::model;

Application::configure()
    .with_auth(|auth, _| {
        auth.session::<model::Users<User>>();
        auth.tokens().prefix("acme_");
    })
```

The `prefix` is optional. A distinctive prefix lets you configure a secret scanner to recognize tokens that someone accidentally commits to a repository. Changing the prefix only affects new tokens.

<a name="the-tokens-table"></a>
### The tokens table

Next, create a [migration](migrations.md) for the `personal_access_tokens` table:

```shell
laravel make:migration create_personal_access_tokens_table
```

Replace the contents of the generated file in `database/migrations` with the following line, then run `laravel migrate`:

```rust
laravel::auth::tokens_table!();
```

The migration assumes your users have integer IDs. If you use UUIDs or a different table name, you may write out the migration instead and adjust the `user_id` column and its foreign key to match your users:

```rust
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("personal_access_tokens", |table| {
            table.id();

            table
                .foreign_id("user_id")
                .index()
                .constrained()
                .cascade_on_delete();

            table.string("name");
            table.string("token").length(64);
            table.text("abilities");
            table.timestamp("last_used_at").nullable();
            table.timestamp("expires_at").nullable().index();
            table.timestamp("created_at");
        })
        .await
}
```

<a name="issuing-tokens"></a>
## Issuing tokens

To let users create API tokens from their account settings page, register a `POST` route in `src/routes/web.rs` so creating a token requires a browser session. In your handler, pass the logged-in user and a name for the token to `PersonalAccessToken::create`:

```rust
use laravel::auth::PersonalAccessToken;
use laravel::prelude::*;
use serde_json::{Value, json};

#[laravel::input]
#[validate(authenticated)]
pub struct CreateToken {
    #[validate(required, max_length(255))]
    name: String,
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    form: Valid<CreateToken>,
) -> laravel::Result<Json<Value>> {
    let token = PersonalAccessToken::create(&user, &form.name).await?;

    Ok(Json(json!({
        "id": token.token().id,
        "token": token.plain_text(),
    })))
}
```

Awaiting `create` gives you a `NewAccessToken`. Its `token()` method returns the stored `PersonalAccessToken`. Here we return its ID so the settings page can [revoke the token](#revoking-tokens) even if the user gives two tokens the same name.

Laravel stores a SHA-256 hash of the credential. Only `NewAccessToken` gives you the plain text, so display it to the user immediately after creating the token and ask them to store it somewhere safe.

<a name="token-abilities"></a>
### Token abilities

By default, a personal access token is granted every ability. If you want to restrict what a token is allowed to do (similar to OAuth scopes), chain `.abilities(...)` when creating it:

```rust
use laravel::auth::PersonalAccessToken;

let token = PersonalAccessToken::create(&user, &form.name)
    .abilities(["orders:read"])
    .await?;
```

You choose the names of your abilities and [check them](#checking-abilities) on the routes or inside the handlers that require them.

In an account settings UI, you'll typically display the available abilities as checkboxes and let the user choose which permissions to grant the new token. Validate the submitted list against your application's allowed abilities before passing it to `abilities`:

```rust
use laravel::auth::PersonalAccessToken;
use laravel::prelude::*;
use serde_json::{Value, json};

#[laravel::input]
#[validate(authenticated)]
pub struct CreateToken {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(
        min_items(1),
        distinct,
        each(one_of(["orders:read", "orders:create", "orders:delete"])),
    )]
    abilities: Vec<String>,
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    form: Valid<CreateToken>,
) -> laravel::Result<Json<Value>> {
    let token = PersonalAccessToken::create(&user, &form.name)
        .abilities(&form.abilities)
        .await?;

    Ok(Json(json!({
        "id": token.token().id,
        "token": token.plain_text(),
    })))
}
```

<a name="token-expiration"></a>
### Token expiration

Tokens work until you revoke them, even if the user changes or resets their password. For a temporary integration, you may give its token a lifetime when you create it. For example, the following token lets a user import orders for 30 days:

```rust
use laravel::auth::PersonalAccessToken;
use laravel::prelude::*;

let token = PersonalAccessToken::create(&user, "Trial import")
    .abilities(["orders:create"])
    .expires_in(30.days())
    .await?;
```

<a name="protecting-routes"></a>
## Protecting routes

To protect a route in `src/routes/api.rs`, use the same `Authenticate` middleware you use for your web routes:

```rust
use laravel::auth::Authenticate;
use laravel::prelude::*;

pub fn routes(route: &mut Router) {
    route.get("/user", me).middleware(Authenticate);
}

async fn me(Authenticated(user): Authenticated<User>) -> Json<User> {
    Json(user)
}
```

The client sends its token in the `Authorization` header with each request over HTTPS:

```shell
curl https://example.com/api/user -H "Authorization: Bearer $TOKEN"
```

Laravel looks up the token and asks the user provider for its owner. A valid token makes the user available through `Authenticated<User>`, `Auth<User>`, and `request.user()` without starting a session. A bearer token doesn't log the user in to your `web` routes.

When Laravel returns a `401` response, your client can check the `WWW-Authenticate` header to decide what to do next. A value of `Bearer` asks the client to send a token. If the client sent an invalid, expired, or revoked token, the header reads `Bearer error="invalid_token"`. Ask the user for a new token before retrying the request.

<a name="checking-abilities"></a>
### Checking abilities

When you assign [abilities](#token-abilities) to a token, you can enforce them directly on your routes using the `CheckAbilities` middleware. For example, you might allow a read-only integration to list orders while preventing it from creating new ones. Use `CheckAbilities::all` to require every ability in a list, or `CheckAbilities::any` to require at least one of them:

```rust
use laravel::auth::{Authenticate, CheckAbilities};

route.middleware(Authenticate).group(|route| {
    route
        .get("/orders", orders::index)
        .middleware(CheckAbilities::all(["orders:read"]));

    route
        .post("/orders", orders::store)
        .middleware(CheckAbilities::any(["orders:create", "orders:admin"]));
});
```

If the token lacks a required ability, Laravel returns a `403` response. You may also check an individual ability directly on the authenticated user with `user.token_can(...)` (or on `Auth<User>` with `auth.token_can(...)`), and inspect the current token with `auth.token()`:

```rust
if user.token_can("orders:create") {
    // ...
}
```

Abilities limit what a token can do on behalf of its owner, so you should still use a [policy](authorization.md) to verify the user's own permissions. For requests authenticated by a browser session, `user.token_can(...)` always returns `true`, allowing the same policy to protect both your web UI and your API routes:

```rust
use laravel::auth::policy;

use crate::models::{Order, User};

pub struct OrderPolicy;

#[policy]
impl OrderPolicy {
    pub fn update(user: &User, order: &Order) -> bool {
        user.id == order.user_id && user.token_can("orders:update")
    }
}
```

<a name="revoking-tokens"></a>
## Revoking tokens

You may list a user's tokens on their settings page with `PersonalAccessToken::of(&user)`:

```rust
use laravel::auth::PersonalAccessToken;

let tokens = PersonalAccessToken::of(&user).await?;
```

You can pass these records to an Inertia page or JSON response without exposing the credentials or their hashes. Each record includes the token's ID, name, abilities, and `created_at`, `last_used_at`, and `expires_at` timestamps. Laravel updates `last_used_at` at most once a minute so a user can see which devices are still active.

To revoke a single token, look it up through the logged-in user. For example, the handler for `DELETE /tokens/{id}` on your `web` routes might look like this:

```rust
use laravel::auth::PersonalAccessToken;
use laravel::http::NoContent;
use laravel::prelude::*;

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<NoContent> {
    let token = PersonalAccessToken::find(&user, id)
        .await?
        .or_abort(404)?;

    token.revoke().await?;

    Ok(NoContent)
}
```

If the ID was issued to another user, `find` returns `None` and the handler responds with a `404`. To revoke every token belonging to a user at once, call `PersonalAccessToken::revoke_all`:

```rust
PersonalAccessToken::revoke_all(&user).await?;
```

<a name="pruning-expired-tokens"></a>
### Pruning expired tokens

An expired token stops working immediately, but stays in the database until you delete it. The `auth:prune-tokens` command deletes tokens that expired more than 24 hours ago. You may change the retention period with `--hours`, or [schedule](scheduling.md) the command to run daily in `src/console/mod.rs`:

```rust
use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("auth:prune-tokens").daily();
}
```

<a name="mobile-apps"></a>
## Authenticating mobile apps

Instead of asking users to copy a token to their phone, you may let them sign in with their email address and password. First, register a [rate-limited](rate-limiting.md) login route in `src/routes/api.rs`, outside the routes protected by `Authenticate`:

```rust
use laravel::http::middleware::Throttle;

route.post("/tokens", tokens::store).middleware(Throttle::per_minute(5));
```

In your `tokens::store` handler, use `validate` to check the credentials without starting a session. The app should also send a name the user will recognize on their settings page, such as "Taylor's iPhone":

```rust
use laravel::auth::{Auth, PersonalAccessToken};
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::invalid;
use serde_json::{Value, json};

#[laravel::input]
#[validate(anyone)]
pub struct Login {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[validate(required, max_length(255))]
    device_name: String,
}

pub async fn store(
    auth: Auth<User>,
    form: Valid<Login>,
) -> laravel::Result<Json<Value>> {
    let Some(user) = auth.validate(&form.email, &form.password).await? else {
        invalid!(email => "These credentials do not match our records.");
    };

    let token = PersonalAccessToken::create(&user, &form.device_name).await?;

    Ok(Json(json!({ "token": token.plain_text() })))
}
```

If the credentials are incorrect, Laravel returns a `422` response with the validation error. Otherwise, the app should save the token in the device's secure storage and send it as a [bearer token](#protecting-routes) on subsequent requests.

<a name="logging-out"></a>
### Logging out

When a user logs out on their phone, revoke only the token the phone sent. In the handler for a protected `DELETE /tokens/current` API route, retrieve the current token with `auth.token()`:

```rust
use laravel::auth::Auth;
use laravel::http::NoContent;
use laravel::prelude::*;

pub async fn destroy(auth: Auth<User>) -> laravel::Result<NoContent> {
    let token = auth.token().await?.or_abort(401)?;

    token.revoke().await?;

    Ok(NoContent)
}
```

The app may now discard its copy of the token. Calling `auth.logout()` ends a browser session and requires a session, so reserve it for your web logout route.

<a name="single-page-apps"></a>
## Authenticating single-page apps

If your single-page app already signs users in through a `web` route, you may use that session on your `api` routes too. Call `stateful_api` in the `with_middleware` closure in `src/app.rs`. You don't need to enable tokens or create the tokens table if only your own frontend uses the API:

```rust
Application::configure()
    .with_middleware(|middleware, _| {
        middleware.stateful_api();
    })
```

Laravel runs the `web` group's cookie encryption, session, and [CSRF protection](csrf.md) middleware when the browser sends your session or remember cookie. Requests marked `Sec-Fetch-Site: cross-site` never use the session. If the request includes an `Authorization` header, Laravel ignores the cookies, even when the token is invalid or expired.

Use your usual [login route](authentication.md#attempting-a-login) and protect your API routes with `Authenticate`. If the session expires, a protected API route returns a `401`. A `403` with `X-CSRF-Error: token-mismatch` means the client should refresh its CSRF token.

<a name="sharing-the-session"></a>
### Sharing a session across subdomains

If your frontend and API share an origin, you can leave the session cookie's domain unset. For a frontend at `app.example.com` calling `api.example.com`, you may share cookies by setting `SESSION_DOMAIN=.example.com` in `.env`.

> [!WARNING]
> Only share cookies across subdomains you control. Every matching subdomain receives the session cookie. On shared hosting, use a domain you own or serve both the app and the API from the same host.

In `src/config/cors.rs`, allow the exact frontend origin, set `credentials` to `true`, and include the login, logout, and CSRF cookie routes in your [CORS paths](routing.md#cors) along with `api/*`.

Before posting to the login route, make a `GET` request to a `web` route to receive the `XSRF-TOKEN` cookie. If your API doesn't serve a page, you may add this route in `src/routes/web.rs`:

```rust
use laravel::http::NoContent;

route.get("/csrf-cookie", async || NoContent);
```

Configure your HTTP client to include cookies and send the URL-decoded `XSRF-TOKEN` cookie value in the `X-XSRF-TOKEN` header. Using `fetch`, request the CSRF cookie before posting your login credentials:

```js
await fetch('https://api.example.com/csrf-cookie', {
    credentials: 'include',
});

const xsrfToken = decodeURIComponent(
    document.cookie
        .split('; ')
        .find((row) => row.startsWith('XSRF-TOKEN='))
        ?.split('=')[1] ?? '',
);

await fetch('https://api.example.com/login', {
    method: 'POST',
    credentials: 'include',
    headers: {
        'Content-Type': 'application/json',
        'X-XSRF-TOKEN': xsrfToken,
    },
    body: JSON.stringify({ email, password }),
});

const orders = await fetch('https://api.example.com/api/orders', {
    credentials: 'include',
}).then((response) => response.json());
```

<a name="testing"></a>
## Testing

To test which routes a token with specific abilities may call, use `acting_as` with `with_abilities` in a [feature test](testing.md). The test doesn't need to create a token:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_export_cannot_create_orders(
    app: Application,
) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.post("/api/orders")
        .acting_as(&user)
        .with_abilities(["orders:read"])
        .await
        .assert_forbidden();

    Ok(())
}
```

Without `with_abilities`, the user has every ability. To test authentication, expiration, or revocation, create a real token for your test user and send it with `token` instead:

```rust
use laravel::auth::PersonalAccessToken;

let token = PersonalAccessToken::create(&user, "Nightly export")
    .abilities(["orders:read"])
    .await?;

app.get("/api/orders").token(token.plain_text()).await.assert_ok();
```

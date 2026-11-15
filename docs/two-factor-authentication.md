# Two-Factor Authentication

- [Introduction](#introduction)
- [Setting up two-factor authentication](#setting-up)
- [Logging in with a code](#logging-in-with-a-code)
    - [Recovery codes](#recovery-codes)
    - [Failed codes](#failed-codes)
- [Turning two-factor authentication on](#turning-it-on)
    - [Showing the QR code](#showing-the-qr-code)
    - [Confirming the code](#confirming-the-code)
    - [New recovery codes](#new-recovery-codes)
    - [Turning two-factor authentication off](#turning-it-off)
- [Storing credentials with your own provider](#your-own-provider)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

A leaked password is enough to take over an account that has nothing else protecting it. With two-factor authentication, a user who logs in with their password also enters a six-digit code from an authenticator app on their phone, such as 1Password, Google Authenticator, or Authy. An attacker who has the password still needs the phone.

Laravel makes the secret the app shares with your application, renders it as a QR code, checks codes, and keeps the half-finished login in the session until the user enters one. Each user also gets eight recovery codes, for the day they lose their phone. Your application provides two pages: one where users enter a code after their password, and a settings page where they turn two-factor authentication on and off.

Before you start, set up [authentication](authentication.md), so users can log in, and [password confirmation](authentication.md#confirming-the-password), which protects the settings page.

<a name="setting-up"></a>
## Setting up two-factor authentication

To let users turn on two-factor authentication, derive `TwoFactorAuthenticatable` for your `User`, and give it a `two_factor` field. The field holds the user's secret and recovery codes in an `Encrypted` column, as [Encryption](encryption.md) describes, and is `None` until the user turns two-factor authentication on:

```rust
use laravel::auth::{Authenticatable, RememberToken, TwoFactorAuthenticatable, TwoFactorCredentials};
use laravel::crypt::Encrypted;
use laravel::hash::PasswordHash;
use laravel::model::model;

#[model]
#[derive(Authenticatable, TwoFactorAuthenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    #[serde(skip)]
    pub two_factor: Option<Encrypted<TwoFactorCredentials>>,
    // ...
}
```

Authenticator apps list the account by the user's email address, or by the field marked `#[auth(username)]`.

Add the column with a [migration](migrations.md). Encrypted values are text, and the column must be nullable:

```rust
tx.schema()
    .alter("users", |table| {
        table.text("two_factor").nullable();
    })
    .await
```

Next, add the page where users enter their code, and the route its form posts to. Both are for users who haven't finished logging in, so put them in the group with your login routes:

```rust
use laravel::auth::RedirectIfAuthenticated;

route.middleware(RedirectIfAuthenticated).group(|route| {
    route.get("/login", auth::show_login);
    route.post("/login", auth::login);
    route.get("/two-factor-challenge", two_factor::show_challenge);
    route.post("/two-factor-challenge", two_factor::challenge);
});
```

Mark the page's handler with `#[laravel::auth::page(two_factor_challenge)]`, as the next section does, so Laravel knows where to send users after their password. If your `User` derives `TwoFactorAuthenticatable` and no handler is marked, or the marked handler has no route, the application refuses to serve requests, with an error that names the attribute.

<a name="logging-in-with-a-code"></a>
## Logging in with a code

Your login handler doesn't change. When a user with two-factor authentication enters the right password, `attempt` doesn't log them in. It keeps the half-finished login in the session and redirects the browser to your challenge page. `login` does the same, so a user who logs in through [social login](social-login.md) or right after [resetting their password](passwords.md) enters a code too.

The challenge page shows a form with one `code` field. Take `TwoFactor<User>` as a handler argument, and pass the code to `challenge`:

```rust
use laravel::auth::TwoFactor;
use laravel::inertia::{self, props};
use laravel::prelude::*;
use laravel::validation::Valid;

#[laravel::form]
#[validate(anyone)]
pub struct Challenge {
    #[validate(required)]
    code: String,
}

#[laravel::auth::page(two_factor_challenge)]
pub async fn show_challenge(two_factor: TwoFactor<User>) -> laravel::Result<Response> {
    if two_factor.challenged_user().await?.is_none() {
        return Ok(Redirect::route(auth::show_login, ()).into_response());
    }

    Ok(inertia::render("auth/TwoFactorChallenge", props! {})?.into_response())
}

pub async fn challenge(two_factor: TwoFactor<User>, Valid(form): Valid<Challenge>) -> laravel::Result<Redirect> {
    two_factor.challenge(&form.code).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

`challenged_user` returns the user who entered their password, so the page can send everyone else to log in. `challenge` checks the code and logs the user in, remembering them with a cookie when they checked "remember me" on the login form. A wrong code goes back to the form with "The provided two-factor authentication code was invalid." on the `code` field.

The user has ten minutes to enter a code. After that, or if their password changes in the meantime, they log in again.

A JSON client that posts to your login route gets `200` with `{"two_factor": true}` instead of the redirect, so a single-page app knows to ask for a code.

<a name="recovery-codes"></a>
### Recovery codes

A user who has lost their phone enters one of their recovery codes, such as `a7k2m-9xq4p`, in the same `code` field. Six digits are a code from the app, and anything else is a recovery code. Each recovery code works once, and `challenge` removes it from the user's credentials. Tell users on the challenge page that they may enter one.

<a name="failed-codes"></a>
### Failed codes

`challenge` allows 5 wrong codes a minute for each user, so an attacker who has the password can't try every code. Over the limit, the form goes back with "Too many attempts. Please try again in 12 seconds." Each code also works only once, so someone who watches a user type a code can't use it again.

The limit and the used codes live in your [cache's](cache.md) default store, which every server must share, as for [password reset tokens](passwords.md).

Wrong codes after the right password mean the password has leaked. To warn the user, listen for the `TwoFactorFailed<User>` [event](authentication.md#events).

<a name="turning-it-on"></a>
## Turning two-factor authentication on

Users turn two-factor authentication on from a settings page, in two steps. First, `enable` makes a secret, and the page shows it as a QR code that the user scans with their authenticator app. Then the user types the code the app shows, and `confirm` turns two-factor authentication on. Until they confirm, nothing changes, so a user who gives up halfway keeps logging in with their password alone.

The settings page shows secrets, so protect its routes with [`RequirePassword`](authentication.md#confirming-the-password), which asks for the user's password before they reach it:

```rust
use laravel::auth::{Authenticate, RequirePassword};

route.middleware(Authenticate).group(|route| {
    route.get("/confirm-password", password::show_confirm);
    route.post("/confirm-password", password::confirm);

    route.middleware(RequirePassword::default()).group(|route| {
        route.get("/settings/two-factor", settings::two_factor::show);
        route.post("/settings/two-factor", settings::two_factor::enable);
        route.post("/settings/two-factor/confirm", settings::two_factor::confirm);
        route.post("/settings/two-factor/recovery-codes", settings::two_factor::regenerate_recovery_codes);
        route.delete("/settings/two-factor", settings::two_factor::disable);
    });
});
```

<a name="showing-the-qr-code"></a>
### Showing the QR code

The settings page has a button that posts to `enable`. Once it has, `pending` returns the secret, and the page shows its QR code:

```rust
use laravel::auth::{Authenticated, TwoFactor, TwoFactorAuthenticatable};
use laravel::inertia::{self, props};
use laravel::prelude::*;

pub async fn show(user: Authenticated<User>, two_factor: TwoFactor<User>) -> laravel::Result<inertia::Response> {
    let pending = two_factor.pending()?;

    inertia::render("settings/TwoFactor", props! {
        "enabled" => user.has_two_factor(),
        "qr_code" => pending.as_ref().map(|pending| pending.qr_code_svg()),
        "secret" => pending.as_ref().map(|pending| pending.secret().to_owned()),
        "recovery_codes" => user.two_factor.as_ref().map(|two_factor| two_factor.recovery_codes().to_vec()),
    })
}

pub async fn enable(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.enable().await?;

    Ok(Redirect::back())
}
```

`qr_code_svg` returns an SVG document, which your page inserts as HTML. Show the `secret` beside it, for users who type it into their app. `enable` keeps a secret that's already pending, so a second click doesn't replace the QR code the user just scanned. The secret waits in the session, encrypted, until the user confirms it.

To draw the QR code yourself, such as with a JavaScript library, use `otpauth_url`, which returns the URL the QR code holds. Authenticator apps show your `APP_NAME` as the account's issuer.

<a name="confirming-the-code"></a>
### Confirming the code

Next to the QR code, a form asks for the code the app shows, and posts it to `confirm`:

```rust
use laravel::auth::TwoFactor;
use laravel::prelude::*;
use laravel::validation::Valid;

#[laravel::form]
#[validate(authenticated)]
pub struct ConfirmTwoFactor {
    #[validate(required)]
    code: String,
}

pub async fn confirm(two_factor: TwoFactor<User>, Valid(form): Valid<ConfirmTwoFactor>) -> laravel::Result<Redirect> {
    two_factor.confirm(&form.code).await?;

    Ok(Redirect::back().with("status", "Two-factor authentication is on. Save your recovery codes."))
}
```

`confirm` stores the secret in the user's `two_factor` column, with eight new recovery codes. A wrong code goes back to the form with an error on `code`, as at the challenge. Show the recovery codes once two-factor authentication is on, and ask the user to save them somewhere other than their phone. The settings page can show them again later, behind `RequirePassword`.

Turning two-factor authentication on, or off, logs the user out on their other devices and keeps the current one logged in. A user who turns it on because they suspect someone has their password gets that person logged out.

<a name="new-recovery-codes"></a>
### New recovery codes

A user who has used most of their recovery codes, or who thinks someone has seen them, asks for new ones. `regenerate_recovery_codes` replaces all eight:

```rust
use laravel::auth::TwoFactor;
use laravel::prelude::*;

pub async fn regenerate_recovery_codes(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.regenerate_recovery_codes().await?;

    Ok(Redirect::back())
}
```

When a user logs in with a recovery code, Laravel dispatches `RecoveryCodeUsed<User>`, whose `remaining` field says how many they have left. Listen for it to remind a user with two left to make new ones.

<a name="turning-it-off"></a>
### Turning two-factor authentication off

`disable` removes the user's secret and recovery codes, and the user logs in with their password alone again:

```rust
use laravel::auth::TwoFactor;
use laravel::prelude::*;

pub async fn disable(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.disable().await?;

    Ok(Redirect::back().with("status", "Two-factor authentication is off."))
}
```

<a name="your-own-provider"></a>
## Storing credentials with your own provider

`model::Users` stores the credentials for you. If you [wrote your own provider](authentication.md#writing-your-own-provider), implement `update_two_factor` too. `None` turns two-factor authentication off:

```rust
use laravel::auth::TwoFactorCredentials;
use laravel::model::update;

async fn update_two_factor(&self, user: &User, two_factor: Option<&TwoFactorCredentials>) -> laravel::Result<()> {
    let mut user = user.clone();

    update!(user { two_factor: two_factor.cloned() }).await
}
```

<a name="testing"></a>
## Testing

To test a user with two-factor authentication, create one with `TwoFactorCredentials::generate()`. Its `current_code` returns the code the user's authenticator app would show:

```rust
use laravel::auth::TwoFactorCredentials;
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_with_two_factor_enter_a_code(app: Application) -> laravel::Result<()> {
    let two_factor = TwoFactorCredentials::generate()?;

    create!(User { name: "Taylor", email: "taylor@laravel.com", password: "password", two_factor: &two_factor })
        .await?;

    let response = app
        .post("/login")
        .form([("email", "taylor@laravel.com"), ("password", "password")])
        .await;

    response.assert_redirect_to("/two-factor-challenge");

    let response = app
        .post("/two-factor-challenge")
        .with_cookies_from(&response)
        .form([("code", two_factor.current_code().as_str())])
        .await;

    response.assert_redirect_to("/dashboard");

    Ok(())
}
```

The settings routes sit behind `RequirePassword`, so add `.password_confirmed()` to a test request that visits them, after `acting_as`.

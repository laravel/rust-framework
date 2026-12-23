# Two-Factor Authentication

- [Introduction](#introduction)
- [Setting up](#setting-up)
- [Challenging users at login](#challenging-users-at-login)
- [Managing two-factor authentication](#managing-two-factor-authentication)
    - [Displaying the QR code](#displaying-the-qr-code)
    - [Confirming setup](#confirming-setup)
    - [Replacing recovery codes](#replacing-recovery-codes)
    - [Disabling two-factor authentication](#disabling-two-factor-authentication)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

If someone learns a user's password, you can still keep them out of the account by asking for a code from the user's phone. With two-factor authentication, users enter a six-digit code from an authenticator app after entering their password. If they lose their phone, they can use a recovery code instead.

Laravel generates the QR code users scan to set up their authenticator app and checks both kinds of codes. Your application provides a settings page and a challenge page where users enter a code to finish logging in.

<a name="setting-up"></a>
## Setting up

Once you've set up [session authentication](authentication.md), add a nullable text column to your `users` table in a [migration](migrations.md):

```rust
tx.schema()
    .alter("users", |table| {
        table.text("two_factor").nullable();
    })
    .await
```

Next, add the corresponding field to your `User` model in `src/models/user.rs`. The `Authenticatable` derive recognizes `two_factor` by name. The [encrypted column](encryption.md) holds the user's secret and unused recovery codes. It stays empty until the user confirms setup:

```rust
use laravel::auth::{Authenticatable, RememberToken, TwoFactorCredentials};
use laravel::crypt::Encrypted;
use laravel::hash::PasswordHash;
use laravel::model::model;

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: u64,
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

<a name="challenging-users-at-login"></a>
## Challenging users at login

Your [login handler](authentication.md#attempting-a-login) stays the same. When a user has enabled two-factor authentication, `attempt` redirects them to your challenge page. The user remains a guest until they enter a valid code.

Calling `login` directly signs the user in immediately. If you handle sign-in yourself, such as in a [social login callback](social-login.md#logging-the-user-in), use `auth.login(&user).with_two_factor().await?` to ask for a code when the user has enabled two-factor authentication.

Add the challenge routes alongside your login routes in `src/routes/web.rs`:

```rust
use laravel::auth::RedirectIfAuthenticated;

route.middleware(RedirectIfAuthenticated).group(|route| {
    route.get("/two-factor-challenge", two_factor::show_challenge);
    route.post("/two-factor-challenge", two_factor::challenge);
});
```

Mark the handler that displays the form with `#[laravel::auth::page(two_factor_challenge)]` so Laravel knows where to redirect the user. In `src/http/handlers/two_factor.rs`, take `TwoFactor<User>` as a handler argument and pass the submitted code to `challenge`:

```rust
use laravel::auth::TwoFactor;
use laravel::hash::Password;
use laravel::inertia::{self, props};
use laravel::prelude::*;

use crate::http::handlers::{auth, dashboard};
use crate::models::User;

#[laravel::auth::page(two_factor_challenge)]
pub async fn show_challenge(two_factor: TwoFactor<User>) -> laravel::Result<Response> {
    if two_factor.challenged_user().await?.is_none() {
        return Ok(redirect!(auth::show_login).into_response());
    }

    Ok(inertia::render("auth/TwoFactorChallenge", props! {}).into_response())
}

#[laravel::input]
#[validate(anyone)]
pub struct Challenge {
    #[validate(required)]
    code: Password,
}

pub async fn challenge(two_factor: TwoFactor<User>, form: Valid<Challenge>) -> laravel::Result<Redirect> {
    two_factor.challenge(&form.code).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

Use a text field so users can enter a leading zero or paste a recovery code. Declaring `code` as a [`Password`](hashing.md#password-fields) keeps it out of logs and old input. Each code works once. On success, Laravel signs the user in and honors the "remember me" option from the login form.

Display validation errors on the `code` field. Laravel allows five attempts per minute per account, even if the user starts a new login. After ten minutes, the challenge expires and `challenged_user` returns `None`. Display the session's `status` message on the login page so users know why they need to log in again.

A login request that expects JSON receives `{"two_factor": true}` instead of a redirect. Submit the code using the same session. An incorrect code returns a `422` response. Too many attempts return a `429`. Your handler chooses the response on success. For a JSON client, return JSON instead of the redirect in the example above.

<a name="managing-two-factor-authentication"></a>
## Managing two-factor authentication

Someone who finds an unlocked laptop shouldn't be able to pair their own phone or read the user's recovery codes. Protect the settings page and all its actions with [password confirmation](authentication.md#confirming-the-password):

```rust
use laravel::auth::RequirePassword;

route.middleware(RequirePassword::default()).group(|route| {
    route.get("/settings/security", security::show);
    route.post("/settings/two-factor", security::enable);
    route.post("/settings/two-factor/confirm", security::confirm);
    route.post("/settings/two-factor/recovery-codes", security::regenerate);
    route.delete("/settings/two-factor", security::disable);
});
```

<a name="displaying-the-qr-code"></a>
### Displaying the QR code

When the user chooses to enable two-factor authentication, call `enable` to start setup. Laravel keeps the pending setup in the session, so refreshing the page displays the same QR code. In `src/http/handlers/security.rs`, pass the QR code and manual setup key to your page:

```rust
use laravel::auth::TwoFactor;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;
use serde_json::json;

use crate::models::User;

pub async fn enable(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.enable().await?;

    Ok(Redirect::back())
}

pub async fn show(user: Authenticated<User>, two_factor: TwoFactor<User>) -> laravel::Result<Page> {
    let setup = match two_factor.pending()? {
        Some(setup) => Some(json!({ "qrCode": setup.qr_code_svg()?, "key": setup.secret() })),
        None => None,
    };

    Ok(inertia::render("settings/Security", props! {
        setup => setup,
        recoveryCodes => user.two_factor.as_ref().map(|credentials| credentials.recovery_codes()),
    }))
}
```

When `setup` is present, display the SVG and ask the user to scan it with their authenticator app. If they can't scan it, they can enter the setup key manually. A `null` value for `recoveryCodes` means the user hasn't enabled two-factor authentication. An empty list means they've used their last code.

With Inertia, enable [history encryption](inertia.md#history-encryption) and clear the history on logout to keep these values out of reach of the browser's back button.

<a name="confirming-setup"></a>
### Confirming setup

Before requiring a code at login, make sure the user can generate one. Ask them to enter the first code from their app and pass it to `confirm`:

```rust
use laravel::auth::TwoFactor;
use laravel::hash::Password;
use laravel::prelude::*;

#[laravel::input]
#[validate(authenticated)]
pub struct ConfirmTwoFactor {
    #[validate(required)]
    code: Password,
}

pub async fn confirm(two_factor: TwoFactor<User>, form: Valid<ConfirmTwoFactor>) -> laravel::Result<Redirect> {
    two_factor.confirm(&form.code).await?;

    Ok(Redirect::back())
}
```

Once the code matches, Laravel enables two-factor authentication and generates eight recovery codes. Display the codes on the settings page and ask the user to save them somewhere they can access without their phone. If they sign out to try their new authenticator, they'll need to wait for the next code. The code they used to confirm setup won't work again.

<a name="replacing-recovery-codes"></a>
### Replacing recovery codes

If the user loses their codes or uses the last one, call `regenerate_recovery_codes`. The new codes replace all previous codes immediately:

```rust
use laravel::auth::TwoFactor;
use laravel::prelude::*;

pub async fn regenerate(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.regenerate_recovery_codes().await?;

    Ok(Redirect::back())
}
```

<a name="disabling-two-factor-authentication"></a>
### Disabling two-factor authentication

Call `disable` to cancel setup or remove the authenticator and all remaining recovery codes. Both enabling and disabling two-factor authentication sign the user out of their other browser sessions:

```rust
use laravel::auth::TwoFactor;
use laravel::prelude::*;

pub async fn disable(two_factor: TwoFactor<User>) -> laravel::Result<Redirect> {
    two_factor.disable().await?;

    Ok(Redirect::back())
}
```

<a name="testing"></a>
## Testing

To test a login without scanning a QR code, create a user with `TwoFactorCredentials::generate()` and submit the code returned by `current_code`. You may [fake the login event](events.md#testing-events) to check that Laravel waits for the second factor:

```rust
use app::models::User;
use laravel::auth::{TwoFactorCredentials, events::LoggedIn};
use laravel::event;
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn a_login_requires_both_factors(app: Application) -> laravel::Result<()> {
    let credentials = TwoFactorCredentials::generate()?;
    let user = create!(User::factory() { password: "password", two_factor: &credentials }).await?;
    let events = event::fake().only::<LoggedIn<User>>();

    let response = app.post("/login")
        .form([("email", user.email.as_str()), ("password", "password")])
        .await;

    response.assert_redirect_to("/two-factor-challenge").assert_guest();
    events.assert_not_dispatched::<LoggedIn<User>>();

    app.post("/two-factor-challenge")
        .with_cookies_from(&response)
        .form([("code", credentials.current_code())])
        .await
        .assert_authenticated_as(&user);

    events.assert_dispatched_times::<LoggedIn<User>>(1);

    Ok(())
}
```

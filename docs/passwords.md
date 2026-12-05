# Resetting Passwords

- [Introduction](#introduction)
- [Preparing your application](#preparing-your-application)
- [Configuring reset tokens](#configuring-reset-tokens)
    - [Storing tokens in the database](#storing-tokens-in-the-database)
- [Routing](#routing)
- [Sending reset links](#sending-reset-links)
- [Resetting the password](#resetting-the-password)
    - [Logging the user in after a reset](#logging-in-after-a-reset)
    - [Checking a link before showing the form](#checking-a-link)
- [Customizing the reset email](#customizing-the-reset-email)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel can handle generating and verifying password reset tokens, sending reset emails, and updating user passwords through the `Passwords<User>` extractor, while leaving your application in charge of the routes and forms.

Before getting started, configure [authentication](authentication.md) so users can sign in.

<a name="preparing-your-application"></a>
## Preparing your application

Laravel sends password reset emails using the [mail](mail.md) system by passing your user to `mail::to(&user)`. To make `User` usable as a recipient, implement `From<&User> for Address` in `src/models/user.rs` (see [Recipients](mail.md#recipients)):

```rust
use laravel::mail::Address;

impl From<&User> for Address {
    fn from(user: &User) -> Self {
        Address::new(&user.email).with_name(&user.name)
    }
}
```

Reset emails are [queued](mail.md#queueing-mail) so the response doesn't wait for your mail provider, which means a [queue worker](queues.md#running-the-worker) must be running to deliver them.

By default, Laravel keeps reset tokens in your default [cache](cache.md) store. When you run more than one server, use a store that every server shares, such as `database` or `redis`, not `memory`. [Clearing the cache](cache.md) deletes every outstanding token, so to keep tokens when the cache is cleared, [configure the token store](#configuring-reset-tokens).

Reset links start with the request's host. In production, Laravel answers only requests for the host in your `APP_URL` and its subdomains, so a forged `Host` header can't point a link at another site. If you serve other domains too, add them to your [trusted hosts](middleware.md#trusting-hosts).

<a name="configuring-reset-tokens"></a>
## Configuring reset tokens

Configure password resets with `passwords` on the `AuthConfig` that `with_auth` gives you. Each option is optional, and the defaults are the cache's default store, a lifetime of 60 minutes, and a resend window of 60 seconds:

```rust
use std::time::Duration;

Application::configure().with_auth(|auth, _| {
    auth.session::<Users>();
    auth.passwords()
        .cache_store("redis")
        .lifetime(Duration::from_secs(30 * 60))
        .resend_window(Duration::from_secs(5 * 60));
});
```

| Method | Default | Description |
| --- | --- | --- |
| `cache_store(name)` | the default cache store | Keeps tokens in the cache store with this name. |
| `database()` | off | Keeps tokens in a [database table](#storing-tokens-in-the-database) instead of the cache. |
| `connection(name)` | the default connection | The connection of the `database` driver. |
| `table(name)` | `password_reset_tokens` | The table of the `database` driver. |
| `lifetime(duration)` | 60 minutes | How long a reset link works. The reset email shows it in whole minutes. |
| `resend_window(duration)` | 60 seconds | How long after a link is sent that another request for a link sends nothing. A zero window sends a new link for every request. |

`cache_store` fails the request that uses it when no store has that name. `database`, `connection` and `table` need a database driver feature.

<a name="storing-tokens-in-the-database"></a>
### Storing tokens in the database

The `database` driver keeps tokens in a `password_reset_tokens` table, so clearing the cache doesn't invalidate the links your users were just sent. The table has the shape of Laravel PHP's, so an application that moves from Laravel PHP can keep its table. Each row has the user's `email` as its primary key, the keyed `token` hash, and a nullable `created_at`.

Create the table with a migration that holds only the `auth::password_reset_table!` macro (see [migrations](migrations.md)), then turn the driver on:

```rust
// database/migrations/0001_01_01_000003_create_password_reset_tokens_table.rs
laravel::auth::password_reset_table!();
```

```rust
Application::configure().with_auth(|auth, _| {
    auth.session::<Users>();
    auth.passwords().database();
});
```

The table keeps one row per email, and a new link replaces the row. A link works once and expires after the configured lifetime, and Laravel treats a row without a `created_at` as expired. Expired rows stay in the table until the user asks for a new link or resets the password, so delete old rows with a [scheduled](scheduling.md) task if you want the table to stay small. Because the table is keyed by the email you pass to `send_reset_link`, give the form's email the same spelling every time.

<a name="routing"></a>
## Routing

A reset needs four routes: two to show the forgot password form and send the link, and two to show the reset form and save the new password. Add them to your `web` routes, behind `RedirectIfAuthenticated`, which sends a user who is already logged in to their home page instead:

```rust
use laravel::auth::RedirectIfAuthenticated;

route.middleware(RedirectIfAuthenticated).group(|route| {
    route.get("/forgot-password", passwords::show_forgot_password);
    route.post("/forgot-password", passwords::send_reset_link);
    route.get("/reset-password/{token}", passwords::show_reset_password);
    route.post("/reset-password", passwords::reset_password);
});
```

<a name="sending-reset-links"></a>
## Sending reset links

Your forgot password page should show a form with an `email` field. When the user submits it, validate the email and pass it to `send_reset_link`, which emails the user a link to your reset page:

```rust
use laravel::auth::Passwords;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct ForgotPassword {
    #[validate(required, email)]
    email: String,
}

pub async fn show_forgot_password() -> Page {
    inertia::render("auth/ForgotPassword", props! {})
}

pub async fn send_reset_link(
    passwords: Passwords<User>,
    Valid(form): Valid<ForgotPassword>,
) -> laravel::Result<Redirect> {
    passwords.send_reset_link(&form.email).await?;

    Ok(
        Redirect::back()
            .with("status", "If that email has an account, we've sent it a reset link."),
    )
}
```

When no user matches the email, `send_reset_link` sends nothing and returns the same outcome so the response never reveals whether an account exists. Keep your status message identical in both cases. If the user requests another link within the resend window, which is 60 seconds unless you [configure it](#configuring-reset-tokens), `send_reset_link` skips sending; otherwise, the new link replaces the previous one.

<a name="resetting-the-password"></a>
## Resetting the password

The link in the email opens the handler you [marked](authentication.md#marking-pages) with `#[laravel::auth::page(reset_password)]`. The reset token arrives in the `{token}` route parameter and the email address arrives in the query string, as in `https://acme.test/reset-password/4Fq…?email=taylor%40laravel.com`.

Your reset page should show a form with the email, a new password and its confirmation, and the token in a hidden field. When the user submits it, pass the form's values to `reset`:

```rust
use laravel::auth::Passwords;
use laravel::hash::Password;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct ResetPassword {
    #[validate(required)]
    token: String,
    #[validate(required, email)]
    email: String,
    #[validate(required, password, confirmed)]
    password: Password,
}

#[laravel::query]
pub struct ResetLink {
    #[default]
    email: String,
}

#[laravel::auth::page(reset_password)]
pub async fn show_reset_password(
    Params(token): Params<String>,
    Query(ResetLink { email }): Query<ResetLink>,
) -> Page {
    inertia::render(
        "auth/ResetPassword",
        props! { "token" => token, "email" => email },
    )
}

pub async fn reset_password(
    passwords: Passwords<User>,
    Valid(form): Valid<ResetPassword>,
) -> laravel::Result<Redirect> {
    passwords.reset(&form.email, &form.token, &form.password).await?;

    Ok(redirect!(auth::show_login).with("status", "Your password has been reset."))
}
```

Make the email field read-only, with `autocomplete="username"`, so a password manager saves the new password for that account.

`reset` verifies the reset token, stores the new password, and returns the user. Each reset token is single-use and valid for 60 minutes, or for the [configured lifetime](#configuring-reset-tokens). If a reset token is invalid or expired, `reset` returns a validation error on the `email` field with the message `"This password reset token is invalid."`, so display errors for that field. Like [changing a password](authentication.md#changing-a-password), a reset logs the user out on every device.

<a name="logging-in-after-a-reset"></a>
### Logging the user in after a reset

`reset` doesn't log the user in. To log them in instead of sending them to the login page, pass the user that `reset` returns to `login`:

```rust
use laravel::auth::{Auth, Passwords};
use laravel::prelude::*;

pub async fn reset_password(
    passwords: Passwords<User>,
    auth: Auth<User>,
    Valid(form): Valid<ResetPassword>,
) -> laravel::Result<Redirect> {
    let user = passwords.reset(&form.email, &form.token, &form.password).await?;

    auth.login(&user).await?;

    Ok(redirect!(dashboard::show))
}
```

<a name="checking-a-link"></a>
### Checking a link before showing the form

A user may open an expired or already-used link. To notify them before they enter a new password, call `validate` on the reset page. It returns the matching user, or `None`, without consuming the reset token:

```rust
use laravel::auth::Passwords;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;

#[laravel::auth::page(reset_password)]
pub async fn show_reset_password(
    passwords: Passwords<User>,
    Params(token): Params<String>,
    Query(ResetLink { email }): Query<ResetLink>,
) -> laravel::Result<Page> {
    if passwords.validate(&email, &token).await?.is_none() {
        return Ok(inertia::render("auth/ResetLinkExpired", props! {}));
    }

    Ok(inertia::render(
        "auth/ResetPassword",
        props! { "token" => token, "email" => email },
    ))
}
```

<a name="customizing-the-reset-email"></a>
## Customizing the reset email

By default, Laravel sends password reset links using the built-in `laravel::auth::ResetPasswordEmail` mailable, which uses the subject "Reset your password" and renders with Laravel's [mail components](mail.md#mail-components).

To customize the email's wording or layout without writing a custom mailable, copy `resources/views/auth/reset-password.html` to `resources/views/vendor/laravel/auth/reset-password.html` in your application and edit it to fit your brand. The template receives `url` for the reset link and `minutes` for the expiration window. When you build a `ResetPasswordEmail` yourself, set its `minutes` field to the lifetime you configured, in whole minutes.

To send a custom [mailable](mail.md#writing-mailables), such as a `ResetYourPassword` email greeting the user by name, call `send_reset_link_with`. It generates a reset token and passes both the user and reset token to your closure so you can build the link and queue the email. Because each reset token is bound to the email address passed in, include that same email address in the link:

```rust
use laravel::auth::Passwords;
use laravel::mail;
use laravel::prelude::*;

pub async fn send_reset_link(
    passwords: Passwords<User>,
    Valid(form): Valid<ForgotPassword>,
) -> laravel::Result<Redirect> {
    passwords
        .send_reset_link_with(&form.email, async |user, token| {
            let url = route!(show_reset_password, token = &token, email = &form.email)?;

            mail::to(&user).queue(ResetYourPassword { name: user.name.clone(), url }).await
        })
        .await?;

    Ok(
        Redirect::back()
            .with("status", "If that email has an account, we've sent it a reset link."),
    )
}
```

Because a reset token allows changing the user's password, keep it out of unencrypted storage. Queue the email via `mail::to(..).queue(..)`, which encrypts queued mail, rather than placing the reset token in a plain [queued job](queues.md).

<a name="testing"></a>
## Testing

To test a password reset, [fake mail](mail.md#testing), read the `token` from the queued `ResetPasswordEmail`, and submit the reset form with it:

```rust
use app::models::User;
use laravel::auth::ResetPasswordEmail;
use laravel::mail;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_can_reset_their_password(app: Application) -> laravel::Result<()> {
    let mail = mail::fake();
    let user = User::factory().create().await?;

    app.post("/forgot-password")
        .form([("email", user.email.as_str())])
        .await
        .assert_redirect();

    let emails = mail.queued::<ResetPasswordEmail>();
    let token = &emails[0].mailable().token;

    app.post("/reset-password")
        .form([
            ("token", token.as_str()),
            ("email", user.email.as_str()),
            ("password", "new-password"),
            ("password_confirmation", "new-password"),
        ])
        .await
        .assert_redirect_to(route!(auth::show_login)?);

    Ok(())
}
```

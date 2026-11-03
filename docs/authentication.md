# Authentication

- [Introduction](#introduction)
- [Setting up](#setting-up)
    - [Your user type](#your-user-type)
    - [Your user provider](#your-user-provider)
    - [Registering the session guard](#registering-a-guard)
    - [Marking pages](#marking-pages)
- [Logging users in](#logging-users-in)
    - [Attempting a login](#attempting-a-login)
    - [Handling a failed login yourself](#handling-a-failed-login-yourself)
    - [Logging in a user you already have](#logging-in-a-user-you-already-have)
    - [Remembering users](#remembering-users)
- [Retrieving the logged-in user](#retrieving-the-logged-in-user)
- [Protecting routes](#protecting-routes)
    - [Redirecting guests](#redirecting-guests)
    - [Pages for guests only](#pages-for-guests-only)
- [Authorization](#authorization)
- [Logging out](#logging-out)
    - [Logging out other devices](#logging-out-other-devices)
- [Authenticating requests without a session](#request-guards)
- [Passwords](#passwords)
    - [Password fields](#password-fields)
    - [Changing a password](#changing-a-password)
    - [Users without passwords](#users-without-passwords)
- [Resetting passwords](#resetting-passwords)
    - [Sending reset links](#sending-reset-links)
    - [Customizing the reset email](#customizing-the-reset-email)
    - [Resetting the password](#resetting-the-password)
    - [Logging the user in after a reset](#logging-in-after-a-reset)
    - [Checking a link before showing the form](#checking-a-link)
    - [Where tokens are stored](#where-tokens-are-stored)
- [Verifying email addresses](#verifying-email-addresses)
    - [Setting up verification](#setting-up-verification)
    - [Sending verification links](#sending-verification-links)
    - [Verifying the email](#verifying-the-email)
    - [Changing a user's email](#changing-the-email)
    - [Requiring a verified email](#requiring-a-verified-email)
    - [Customizing the verification email](#customizing-the-verification-email)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel Omega handles logins, sessions, remember cookies, password resets, and email verification for you, so you can focus on your users. Once a user logs in, the [session](session.md) remembers them on every later request, and a remember cookie can keep them logged in after the session ends.

You decide where users live and implement two traits that tell Laravel Omega how to find them. The `Auth` extractor then logs users in and out, and the `Authenticate` middleware protects routes:

```rust
use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::validation::Valid;

pub async fn login(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<Redirect> {
    auth.attempt(&form.email, &form.password).remember(form.remember).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

Authentication needs a session, so it works on routes in the `web` group.

<a name="setting-up"></a>
## Setting up

<a name="your-user-type"></a>
### Your user type

Derive `Authenticatable` for your user type. It reads the user's ID, password hash, and remember token from the `id`, `password`, and `remember_token` fields:

```rust
use laravel::auth::Authenticatable;
use laravel::db;
use laravel::hash::PasswordHash;

#[derive(Clone, db::FromRow, Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub password: Option<PasswordHash>,
    pub remember_token: Option<String>,
}
```

If your fields have other names, mark them with `#[auth(id)]`, `#[auth(password)]`, and `#[auth(remember_token)]`. The password field can be a `PasswordHash` or an `Option<PasswordHash>`, and the remember token field can be a `String` or an `Option<String>`. A struct without one of the three fields doesn't compile. To compute a value another way, implement `Authenticatable` yourself instead. Its `auth_id`, `auth_password`, and `remember_token` methods return the three values.

The session and the remember cookie store the ID, so the ID type must implement `Serialize` and `Deserialize`, as numbers and strings do. [`PasswordHash`](hashing.md#storing-hashes) doesn't implement `Serialize`, so a JSON response can't include the hash by accident.

Your `users` table needs a nullable `password` column and a nullable `remember_token` column of at least 60 characters. Laravel Omega doesn't create the table. On PostgreSQL, a table for the `User` above looks like this:

```sql
CREATE TABLE users (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name VARCHAR(255) NOT NULL,
    email VARCHAR(255) NOT NULL UNIQUE,
    password VARCHAR(255) NULL,
    remember_token VARCHAR(100) NULL
);
```

On SQLite, declare `id` as `INTEGER PRIMARY KEY AUTOINCREMENT`. On MySQL, declare it as `BIGINT AUTO_INCREMENT PRIMARY KEY`.

<a name="your-user-provider"></a>
### Your user provider

Next, implement `UserProvider` for a [service](container.md) that finds and updates your users, such as a `Users` repository:

```rust
use laravel::auth::UserProvider;
use laravel::db;
use laravel::hash::PasswordHash;

pub struct Users;

impl UserProvider for Users {
    type User = User;

    async fn find(&self, id: &i64) -> laravel::Result<Option<User>> {
        db::query!("SELECT * FROM users WHERE id = {id}").select_one_as().await
    }

    async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
        db::query!("SELECT * FROM users WHERE email = {email}").select_one_as().await
    }

    async fn update_password(&self, user: &User, password: &PasswordHash) -> laravel::Result<()> {
        let id = user.id;
        db::query!("UPDATE users SET password = {password} WHERE id = {id}").update().await?;
        Ok(())
    }

    async fn update_remember_token(&self, user: &User, token: &str) -> laravel::Result<()> {
        let id = user.id;
        db::query!("UPDATE users SET remember_token = {token} WHERE id = {id}").update().await?;
        Ok(())
    }
}
```

`find_for_login` finds the user for a login form. `find` loads the logged-in user on every later request, from the ID in the session or the remember cookie. If your users [verify their email](#setting-up-verification), the provider also implements `mark_email_as_verified`.

To keep some users from logging in, leave them out of `find_for_login`'s query. To also log out users who are already logged in, such as when you suspend an account, leave them out of `find` too. A session or remember cookie whose user `find` doesn't return logs nobody in, and Laravel Omega removes it. With a nullable `suspended_at` column, both queries leave suspended users out:

```rust
async fn find(&self, id: &i64) -> laravel::Result<Option<User>> {
    db::query!("SELECT * FROM users WHERE id = {id} AND suspended_at IS NULL").select_one_as().await
}

async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
    db::query!("SELECT * FROM users WHERE email = {email} AND suspended_at IS NULL").select_one_as().await
}
```

Register the provider as you would any other service, such as with a [service function](container.md#service-functions) or by deriving `Service`.

<a name="registering-a-guard"></a>
### Registering the session guard

Register the session guard, which ties your provider to the session, in `src/app.rs`:

```rust
Application::configure()
    .with_auth(|auth, _| {
        auth.session::<Users>();
    })
```

An application has one session guard, for one user type. `Auth<User>`, `Authenticated<User>`, `Authenticate`, and `RedirectIfAuthenticated` all use it. Its remember cookie is `remember_web`.

For roles such as administrators, store the role on your `User` and check it in a [policy](authorization.md). A [request guard](#request-guards) can authenticate requests without a session, such as from an API client.

<a name="marking-pages"></a>
### Marking pages

Authentication sends users to some of your pages. Mark the handler of each page with `#[auth::page(..)]`:

```rust
use laravel::auth;

#[auth::page(login)]
pub async fn show_login() -> laravel::Result<Response> {
    inertia::render("auth/Login", props! {})
}
```

| Attribute | Page | Who sends users there |
| --- | --- | --- |
| `#[auth::page(login)]` | The login page | [`Authenticate`](#redirecting-guests), for guests |
| `#[auth::page(home)]` | The logged-in user's home, such as a dashboard | [`RedirectIfAuthenticated`](#pages-for-guests-only), for logged-in users |
| `#[auth::page(reset_password)]` | The form that sets a new password | The link in [password reset emails](#sending-reset-links) |
| `#[auth::page(verification_notice)]` | The page that asks the user to verify their email | [`EnsureEmailIsVerified`](#requiring-a-verified-email), for users who haven't |
| `#[auth::page(verify_email)]` | The handler that verifies the email | The link in [verification emails](#sending-verification-links) |

The attribute doesn't change the handler, so route it and link to it as usual. Laravel Omega finds marked handlers anywhere in your application's `app` library. A package, or an application whose library has another name, adds its marked handlers with `auth.discover(env!("CARGO_CRATE_NAME"))` in `with_auth`.

The application fails to start when you mark two handlers as the same page. It also refuses to serve requests, from `serve` or from a test request, in these cases:

- No route uses a marked handler.
- The route of the `reset_password` page has no `{token}` parameter, or the route of the `verify_email` page lacks `{id}` or `{hash}`.
- You mark a verification page, but your user type doesn't [derive `MustVerifyEmail`](#setting-up-verification), or your user type derives it and no handler is marked `#[auth::page(verify_email)]`.

The error names the file and line of each attribute. Console commands such as `migrate` and `route:list` still run, so you can set up your database before the pages exist.

<a name="logging-users-in"></a>
## Logging users in

<a name="attempting-a-login"></a>
### Attempting a login

`attempt` finds the user with your provider's `find_for_login`, checks their password, and logs them in:

```rust
use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
#[validate(public)]
pub struct Login {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[serde(default)]
    remember: bool,
}

pub async fn login(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<Redirect> {
    auth.attempt(&form.email, &form.password).remember(form.remember).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

When the user isn't found, has no password, or the password doesn't match, `attempt` fails as a [validation](validation.md) error does. The browser goes back to the form with "These credentials do not match our records." on the `email` field, and a JSON client gets a `422`. A failure takes as long whether or not the account exists.

On success, `attempt` gives the session a new ID to prevent session fixation, stores the user in the session, and returns the user. When the user's password hash [needs rehashing](hashing.md#determining-if-a-password-needs-to-be-rehashed), such as after you raise `BCRYPT_ROUNDS`, `attempt` stores a new hash first. Like any new hash, it [logs the user out](#changing-a-password) of their other devices.

`Redirect::intended` sends the user to the page they tried to visit before [`Authenticate`](#redirecting-guests) sent them to log in, or else to the route you give it.

<a name="handling-a-failed-login-yourself"></a>
### Handling a failed login yourself

`attempt` calls `validate`, then `login`. To decide what a failed login does, call them yourself. `validate` returns the user whose credentials match, without logging them in:

```rust
use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::validation::{Valid, invalid};

pub async fn login(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<Redirect> {
    let Some(user) = auth.validate(&form.email, &form.password).await? else {
        tracing::info!(email = form.email, "failed login");

        invalid!(email => "These credentials do not match our records.");
    };

    if user.suspended {
        invalid!(email => "This account has been suspended.");
    }

    auth.login(&user).remember(form.remember).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}
```

Here, `find_for_login` returns suspended users so the handler can tell them why they can't log in. Leave them out of `find`, so suspending a user also logs them out. Like `attempt`, `validate` takes as long to fail whether or not the account exists, and it replaces outdated hashes.

<a name="logging-in-a-user-you-already-have"></a>
### Logging in a user you already have

To log in a user without checking a password, such as one who just signed up, pass them to `login`:

```rust
use laravel::auth::Auth;
use laravel::hash;
use laravel::prelude::*;
use laravel::validation::Valid;

pub async fn sign_up(auth: Auth<User>, users: Inject<Users>, Valid(form): Valid<SignUp>) -> laravel::Result<Redirect> {
    let password = hash::make(&form.password).await?;
    let user = users.create(&form.name, &form.email, password).await?;

    auth.login(&user).await?;

    Ok(Redirect::route(dashboard::show, ()))
}
```

<a name="remembering-users"></a>
### Remembering users

`remember(true)` also sets an encrypted remember cookie that lasts 400 days. After the session ends, the cookie logs the user in on their next visit and starts a new session. The cookie holds the user's remember token, which your provider stores the first time the user asks to be remembered. [Logging out](#logging-out) gives the user a new token, which logs out their remember cookies everywhere.

<a name="retrieving-the-logged-in-user"></a>
## Retrieving the logged-in user

For a page that only logged-in users see, take an `Authenticated<User>` argument. It derefs to your `User`:

```rust
use laravel::auth::Authenticated;
use laravel::inertia::{self, Response, props};

pub async fn show(user: Authenticated<User>) -> laravel::Result<Response> {
    inertia::render("Dashboard", props! { "name" => &user.name })
}
```

For a guest, `Authenticated<User>` responds as the `Authenticate` middleware does. [Redirecting guests](#redirecting-guests) describes that response.

For a page that guests see too, call `user` on `Auth`. It returns the logged-in user, or `None` for a guest:

```rust
use laravel::auth::Auth;
use laravel::inertia::{self, Response, props};

pub async fn home(auth: Auth<User>) -> laravel::Result<Response> {
    let name = auth.user().await?.map(|user| user.name);

    inertia::render("Home", props! { "name" => name })
}
```

Where you have a `Request` but no extractors, such as in Inertia's [`share`](inertia.md#shared-data), call `request.user()` and annotate the user type:

```rust
let user: Option<User> = request.user().await?;
```

Where you have no `Request`, such as in a service or an event listener, call `laravel::auth::user` with the user type:

```rust
pub async fn greeting() -> laravel::Result<String> {
    Ok(match laravel::auth::user::<User>().await? {
        Some(user) => format!("Hello, {}!", user.name),
        None => "Hello, guest!".to_owned(),
    })
}
```

It returns the user that `request.user()` returns in the middleware or handler that's running. In a console command, in `app.scope(..)`, or in a test without a request, it returns `None`.

`Auth`, `Authenticated`, `request.user()`, and `laravel::auth::user` read the same user, which Laravel Omega loads once per request from the session or else a remember cookie. Each call returns a clone. On `Auth`, `id` returns the user's ID, and `check` returns whether a user is logged in.

`Auth` works wherever extractors do, such as middleware and [broadcast channel](broadcasting.md#authorizing-subscriptions) callbacks.

<a name="protecting-routes"></a>
## Protecting routes

The `Authenticate` middleware lets only logged-in users through:

```rust
use laravel::auth::Authenticate;

route.middleware(Authenticate).group(|route| {
    route.get("/dashboard", dashboard::show);
    route.get("/settings", settings::show);
});
```

<a name="redirecting-guests"></a>
### Redirecting guests

`Authenticate` sends a guest to the [login page](#marking-pages). If the guest was visiting a page with `GET`, the session remembers it, so `Redirect::intended` can send them there once they log in. A request that expects JSON, or an application without a login page, gets a `401` instead.

<a name="pages-for-guests-only"></a>
### Pages for guests only

`RedirectIfAuthenticated` sends logged-in users to the [home page](#marking-pages), or else to `/`. Use it for pages only guests need:

```rust
use laravel::auth::RedirectIfAuthenticated;

route.middleware(RedirectIfAuthenticated).group(|route| {
    route.get("/login", auth::show_login);
    route.post("/login", auth::login);
});
```

<a name="authorization"></a>
## Authorization

To decide what a logged-in user may do, such as whether they may edit a post, write a [policy](authorization.md) and check it in the handler:

```rust
pub async fn edit(user: Authenticated<User>, Bound(post): Bound<Post>) -> laravel::Result<Response> {
    user.authorize(PostPolicy::update, &post).await?;

    inertia::render("posts/Edit", props! { "post" => post })
}
```

For a rule about the user alone, such as an administrator role, `laravel::abort_unless(user.is_admin, 403)?` also works.

<a name="logging-out"></a>
## Logging out

`logout` logs the user out on this device, and their remember cookies out everywhere:

```rust
use laravel::auth::Auth;
use laravel::inertia::Inertia;
use laravel::prelude::*;

pub async fn logout(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    auth.logout().await?;
    inertia.clear_history();

    Ok(Redirect::to("/"))
}
```

`logout` gives the user a new remember token and deletes the remember cookie. Then it removes the session's data and gives the session a new ID and CSRF token.

After a logout, the browser's back button can still show pages from the user's session. With Inertia, encrypt the history of every page in your [Inertia middleware](inertia.md#the-inertia-middleware), and call `clear_history` when the user logs out, as above. The next page then deletes the encrypted history, so the back button can't restore those pages. Without Inertia, leave out the `Inertia` argument and the `clear_history` call.

```rust
fn configure(&self, config: inertia::Config) -> inertia::Config {
    config.encrypt_history(true)
}
```

<a name="logging-out-other-devices"></a>
### Logging out other devices

To log the user out on their other devices and keep this one logged in, ask for their password and pass it to [`update_password`](#changing-a-password):

```rust
use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::{Valid, Validate, ValidatesRequest};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
pub struct LogoutOtherDevices {
    #[validate(required, current_password)]
    password: Password,
}

impl ValidatesRequest for LogoutOtherDevices {
    async fn authorize(_: &Request) -> laravel::Result<bool> {
        Ok(true)
    }
}

pub async fn logout_other_devices(auth: Auth<User>, Valid(form): Valid<LogoutOtherDevices>) -> laravel::Result<Redirect> {
    auth.update_password(&form.password).await?;

    Ok(Redirect::back().with("status", "You're logged out on your other devices."))
}
```

Each hash has a new random salt, so the stored hash changes even though the password doesn't, and sessions and remember cookies on other devices stop working.

<a name="request-guards"></a>
## Authenticating requests without a session

To authenticate requests that carry their own credentials, such as an API key in the `Authorization` header, implement `RequestGuard` for a [service](container.md). Its `user` method returns the user that the request authenticates, or `None`:

```rust
use laravel::auth::RequestGuard;
use laravel::container::{Inject, Service};
use laravel::http::Request;

#[derive(Service)]
pub struct ApiKeys {
    users: Inject<Users>,
}

impl RequestGuard for ApiKeys {
    type User = User;

    async fn user(&self, request: &Request) -> laravel::Result<Option<User>> {
        let Some(key) = request.bearer_token() else {
            return Ok(None);
        };

        self.users.find_by_api_key(key).await
    }
}
```

`find_by_api_key` is a method you write. Store a hash of each API key instead of the key, and find the user by that hash.

To protect routes with the guard, use `Authenticate::via`, which resolves the guard and runs it for each request:

```rust
use laravel::auth::Authenticate;

route.middleware(Authenticate::via::<ApiKeys>()).group(|route| {
    route.get("/orders", orders::index);
});
```

If the guard returns `None`, the request gets what `Authenticate` gives a guest: a redirect to the login page, or a `401` for a request that expects JSON. Otherwise, `Authenticated<User>`, `Auth<User>`, and `request.user()` return the guard's user in your handlers and in later middleware:

```rust
use laravel::auth::Authenticated;
use laravel::prelude::*;

pub async fn index(user: Authenticated<User>, orders: Inject<Orders>) -> laravel::Result<Json<Vec<Order>>> {
    Ok(Json(orders.for_user(user.id).await?))
}
```

A request guard needs no `with_auth` call, no `UserProvider`, and no session, so it works on routes in the `api` group. If the guard derives `Service`, Laravel Omega registers it for you. The guard's user type must still implement `Authenticatable`. One user type can use a different guard on each route, such as `Authenticate::via::<ApiKeys>()` for your API and `Authenticate` for your pages.

`login`, `attempt`, `validate`, `logout`, and `update_password` need a session and work only for the session guard's user type. Routes in the `api` group have no session, so these methods return a server error there.

In tests, [`acting_as`](#testing) works on routes that a request guard protects. The guard doesn't run for those requests.

<a name="passwords"></a>
## Passwords

<a name="password-fields"></a>
### Password fields

Use `laravel::hash::Password` for password fields in forms. Its debug output is `Password([redacted])`, and it doesn't serialize, so a form struct can't write the password to a log line or a response. `hash::make` and `hash::check` take it directly.

In a struct that derives `Validate`, a `Password` field must be a string of at most 72 bytes. A longer password fails validation with a message on its field. Other rules, such as `min_length` and `confirmed`, work as they do on a `String`.

<a name="changing-a-password"></a>
### Changing a password

When the user's password hash changes, sessions and remember cookies made before the change no longer log the user in. Changing a password logs the user out on every device, including any an attacker is using.

To change the logged-in user's password, use `update_password`. It hashes the password, stores the hash with your provider's `update_password`, and keeps the current device logged in with a new session ID:

```rust
use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::{Valid, Validate, ValidatesRequest};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
pub struct UpdatePassword {
    #[validate(required, current_password)]
    current_password: Password,
    #[validate(required, min_length = 8, confirmed)]
    password: Password,
}

impl ValidatesRequest for UpdatePassword {
    async fn authorize(_: &Request) -> laravel::Result<bool> {
        Ok(true)
    }
}

pub async fn update(auth: Auth<User>, Valid(form): Valid<UpdatePassword>) -> laravel::Result<Redirect> {
    auth.update_password(&form.password).await?;

    Ok(Redirect::back().with("status", "Password updated."))
}
```

The [`current_password`](validation.md#current-password) rule rejects the form when its field doesn't match the logged-in user's password. To check a password yourself, call `auth.check_password(&password)`. It returns whether the password matches, and `false` for a guest.

With the `database` and `memory` session drivers, `update_password` also deletes the user's other sessions. With the `file`, `redis`, and `cookie` drivers, those sessions last until they expire but no longer log the user in. A hash you store another way, such as from a console command, also logs out existing sessions and remember cookies.

<a name="users-without-passwords"></a>
### Users without passwords

A user whose `auth_password` is `None`, such as one who signs in through another service, can't log in with a password. `validate` and `attempt` treat them as not found. Log them in with `login` instead. To let them set a first password, skip the `check_password` step and call `update_password`.

<a name="resetting-passwords"></a>
## Resetting passwords

Laravel Omega takes care of reset tokens and the reset email, so your application only shows the forms. `Passwords<User>` makes and checks the tokens, emails the link, and saves the new password.

A reset needs the four routes below. Put them in the `web` group, behind `RedirectIfAuthenticated`:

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
### Sending reset links

`send_reset_link` finds the user with your provider's `find_for_login`, makes a token, and [queues](mail.md#queueing-mail) an email with a link to your reset page:

```rust
use laravel::auth::Passwords;
use laravel::prelude::*;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
#[validate(public)]
pub struct ForgotPassword {
    #[validate(required, email)]
    email: String,
}

pub async fn send_reset_link(
    passwords: Passwords<User>,
    Valid(form): Valid<ForgotPassword>,
) -> laravel::Result<Redirect> {
    passwords.send_reset_link(&form.email).await?;

    Ok(Redirect::back().with("status", "If that email has an account, we've sent it a reset link."))
}
```

The link opens the handler marked `#[auth::page(reset_password)]`, as [Resetting the password](#resetting-the-password) shows. The token fills the route's `{token}` parameter, and the email goes in the query string, as in `https://acme.test/reset-password/4Fq…?email=taylor%40laravel.com`. If no handler is marked `#[auth::page(reset_password)]`, `send_reset_link` returns a server error.

The email goes to `mail::to(&user)`, so it needs `From<&User> for Address`, as [Recipients](mail.md#recipients) shows. A [queue worker](queues.md#running-the-worker) sends it, so the response doesn't wait for the mail provider. The queue encrypts queued email, so the token stays secret.

`send_reset_link` sends an email only when `find_for_login` finds the user and the user didn't get a link in the last 60 seconds. Otherwise, it does nothing. The response is the same either way, so it doesn't reveal who has an account.

A new link replaces the user's previous one, so only the newest link works. If rendering or queueing the email fails, `send_reset_link` deletes the token and returns the error, so the user can ask again right away.

<a name="customizing-the-reset-email"></a>
### Customizing the reset email

The email is `laravel::auth::ResetPasswordEmail`, with the subject "Reset your password". Its view, `laravel::auth.reset-password`, is built from the [mail components](mail.md#mail-components). It shows a heading, a button that opens the link, how long the link works, and the link as text for mail clients that hide the button.

To change the wording or the layout, copy the framework's `resources/views/auth/reset-password.html` to `resources/views/vendor/laravel/auth/reset-password.html` and edit your copy. The view receives `url`, which is the link, and `minutes`, which is how long the link works. To use your own [base view](mail.md#customizing-the-layout), extend it in your copy instead of `laravel::mail.message`.

To build the link yourself, or to send a mailable of your own, use `send_reset_link_with`. It makes the token and passes the user and the token to your closure:

```rust
use laravel::mail;

passwords
    .send_reset_link_with(&form.email, async |user, token| {
        let url = laravel::url::route(show_reset_password, [("token", &token), ("email", &form.email)])?;

        mail::to(&user).queue(WelcomeBack { name: user.name.clone(), url }).await
    })
    .await?;
```

`WelcomeBack` is a [mailable](mail.md#writing-mailables) of your own. To keep the built-in email with a link of your own, queue `ResetPasswordEmail { url }` instead.

Put the email in the link exactly as you passed it to `send_reset_link_with`. The token works only with that email, so a link stops working once the user changes their email. Queue the email, as above. Don't put the token in a [job](queues.md) of your own, because the queue stores other jobs' payloads unencrypted.

The closure runs only when `send_reset_link` would send an email. If it returns an error, `send_reset_link_with` deletes the token and returns the error.

<a name="resetting-the-password"></a>
### Resetting the password

The link opens your reset page with the token in its path and the email in its query string. The page shows a form with the email, a new password, and the token in a hidden field:

```rust
use laravel::auth::{self, Passwords};
use laravel::hash::Password;
use laravel::inertia::{self, Response, props};
use laravel::prelude::*;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
#[validate(public)]
pub struct ResetPassword {
    #[validate(required)]
    token: String,
    #[validate(required, email)]
    email: String,
    #[validate(required, min_length = 8, confirmed)]
    password: Password,
}

#[auth::page(reset_password)]
pub async fn show_reset_password(Params(token): Params<String>, request: Request) -> laravel::Result<Response> {
    let email = request.query("email").unwrap_or_default();

    inertia::render("auth/ResetPassword", props! { "token" => token, "email" => email })
}

pub async fn reset_password(passwords: Passwords<User>, Valid(form): Valid<ResetPassword>) -> laravel::Result<Redirect> {
    passwords.reset(&form.email, &form.token, &form.password).await?;

    Ok(Redirect::route(auth::show_login, ()).with("status", "Your password has been reset."))
}
```

Make the email field read-only, with `autocomplete="username"`, so a password manager saves the new password for that account.

`reset` checks that the token is the live token of the user that `find_for_login` finds for the email, and that the token was sent for that email. Then it hashes the password, deletes the token, and stores the hash with your provider's `update_password`. A token works once, for 60 minutes.

When the token doesn't check out, `reset` fails as a [validation](validation.md) error does. The browser goes back to the form with "This password reset token is invalid." on the `email` field, and a JSON client gets a `422`. A failed check leaves the token in place, so a wrong guess doesn't cancel the user's link.

The new hash logs the user out of every session and remember cookie, as [changing a password](#changing-a-password) does. With the `database` and `memory` session drivers, `reset` also deletes the user's stored sessions. A reset also gives a [user without a password](#users-without-passwords) their first one.

<a name="logging-in-after-a-reset"></a>
### Logging the user in after a reset

`reset` returns the user, so you can log them in instead of sending them to the login page:

```rust
pub async fn reset_password(
    passwords: Passwords<User>,
    auth: Auth<User>,
    Valid(form): Valid<ResetPassword>,
) -> laravel::Result<Redirect> {
    let user = passwords.reset(&form.email, &form.token, &form.password).await?;
    auth.login(&user).await?;

    Ok(Redirect::route(dashboard::show, ()))
}
```

`login` gives the session a new ID, so the session that asked for the reset doesn't carry over.

<a name="checking-a-link"></a>
### Checking a link before showing the form

`validate` returns the user whose live token it is, or `None`, without using the token up. Use it to show an expired link's page before the user types a new password:

```rust
#[auth::page(reset_password)]
pub async fn show_reset_password(
    passwords: Passwords<User>,
    Params(token): Params<String>,
    request: Request,
) -> laravel::Result<Response> {
    let email = request.query("email").unwrap_or_default();

    if passwords.validate(&email, &token).await?.is_none() {
        return inertia::render("auth/ResetLinkExpired", props! {});
    }

    inertia::render("auth/ResetPassword", props! { "token" => token, "email" => email })
}
```

<a name="where-tokens-are-stored"></a>
### Where tokens are stored

The [cache](cache.md)'s default store, which `CACHE_STORE` names, keeps each user's token for 60 minutes. It stores an HMAC keyed with your `APP_KEY`, not the token itself. Tokens made before you rotate the key keep working while the old key is in `APP_PREVIOUS_KEYS`.

Every server that handles requests must share the store, so behind a load balancer, use a shared store such as `database` or `redis`, not `memory`. With the `discard` store, no link works. Running `cache:clear` deletes every outstanding token.

The request log records each request's path. For the reset page, the path includes the token, which works until the user resets their password or 60 minutes pass.

<a name="verifying-email-addresses"></a>
## Verifying email addresses

To make sure users own the address they signed up with, Laravel Omega can email them a link that verifies it. Routes behind `EnsureEmailIsVerified` then wait until they've opened the link.

<a name="setting-up-verification"></a>
### Setting up verification

Derive `MustVerifyEmail` for your user type. That turns verification on: the derive reads the user's address from the `email` field, and whether they've verified it from the `email_verified_at` field:

```rust
use laravel::auth::{Authenticatable, MustVerifyEmail};
use laravel::db;
use laravel::hash::PasswordHash;
use laravel::time::Timestamp;

#[derive(Clone, db::FromRow, Authenticatable, MustVerifyEmail)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    pub password: Option<PasswordHash>,
    pub remember_token: Option<String>,
}
```

The `email_verified_at` field can be an `Option` of a `Timestamp`, a `civil::DateTime`, or a `Zoned`, or a `bool`. Mark fields with other names with `#[auth(email)]` and `#[auth(email_verified_at)]`. The derive is the only way to implement `MustVerifyEmail`, and it doesn't work on generic structs.

Add a nullable `email_verified_at` column to your `users` table, of the type that [decodes](database.md#dates-timestamps-and-decimals) to your field. For an `Option<Timestamp>` on PostgreSQL, that's `TIMESTAMPTZ`:

```sql
ALTER TABLE users ADD COLUMN email_verified_at TIMESTAMPTZ NULL;
```

An `Option<civil::DateTime>` needs a `TIMESTAMP` column instead, and a `bool` needs a `BOOLEAN` column.

Then add `mark_email_as_verified` to your [provider](#your-user-provider), so it can store the verification:

```rust
impl UserProvider for Users {
    // ...

    async fn mark_email_as_verified(&self, user: &User) -> laravel::Result<()> {
        let id = user.id;
        db::query!("UPDATE users SET email_verified_at = CURRENT_TIMESTAMP WHERE id = {id}").update().await?;
        Ok(())
    }
}
```

Until you add it, opening a verification link fails with a server error that names your provider and says to add it.

Verification needs three routes, for logged-in users. Laravel Omega fills the link route's `{id}` and `{hash}` parameters. Give each throttle its own [bucket](rate-limiting.md), so that asking for links doesn't use up the counts for opening them:

```rust
use laravel::auth::Authenticate;
use laravel::http::middleware::Throttle;
use laravel::rate_limit::Limit;

route.middleware(Authenticate).group(|route| {
    route.get("/verify-email", verification::notice);
    route.post("/verify-email", verification::resend).middleware(Throttle::new(Limit::per_minute(6)).bucket("verification-resend"));
    route.get("/verify-email/{id}/{hash}", verification::verify).middleware(Throttle::new(Limit::per_minute(6)).bucket("verification-verify"));
});
```

<a name="sending-verification-links"></a>
### Sending verification links

Take `EmailVerification<User>` as a handler argument and pass the user to `send_link`. Send a link when the user signs up:

```rust
use laravel::auth::{Auth, EmailVerification};

pub async fn sign_up(
    auth: Auth<User>,
    verification: EmailVerification<User>,
    users: Inject<Users>,
    Valid(form): Valid<SignUp>,
) -> laravel::Result<Redirect> {
    let password = hash::make(&form.password).await?;
    let user = users.create(&form.name, &form.email, password).await?;

    auth.login(&user).await?;
    verification.send_link(&user).await?;

    Ok(Redirect::route(dashboard::show, ()))
}
```

The notice page asks the user to open the link, and its form asks for a new one. Both send a user who has already verified their email on to the page they wanted:

```rust
use laravel::auth::{self, Authenticated, EmailVerification, MustVerifyEmail};
use laravel::http::Response;

#[auth::page(verification_notice)]
pub async fn notice(user: Authenticated<User>) -> Response {
    if user.has_verified_email() {
        return Redirect::intended(dashboard::show, ()).into_response();
    }

    inertia::render("auth/VerifyEmail", props! { "email" => &user.email }).into_response()
}

pub async fn resend(user: Authenticated<User>, verification: EmailVerification<User>) -> laravel::Result<Redirect> {
    if user.has_verified_email() {
        return Ok(Redirect::intended(dashboard::show, ()));
    }

    verification.send_link(&user).await?;

    Ok(Redirect::back().with("status", "We've sent you a new verification link."))
}
```

The notice returns a [`Response`](responses.md) because its two branches return different kinds of responses. `send_link` [queues](mail.md#queueing-mail) an email to `mail::to(&user)`, so it needs `From<&User> for Address`, as [Recipients](mail.md#recipients) shows. It sends nothing to a user who has already verified their email.

A link is a [temporary signed URL](urls.md#signed-urls) to the page marked `#[auth::page(verify_email)]`, such as `https://acme.test/verify-email/1/8d0c…?expires=…&signature=…`. It holds the user's ID and a hash of their address, and works for 60 minutes. It stops working when the user changes their address. Links need no storage, so a new link leaves earlier ones working until they expire.

<a name="verifying-the-email"></a>
### Verifying the email

The link opens the handler marked `#[auth::page(verify_email)]`. Call `verify` there:

```rust
#[auth::page(verify_email)]
pub async fn verify(verification: EmailVerification<User>) -> laravel::Result<Redirect> {
    verification.verify().await?;

    Ok(Redirect::intended(dashboard::show, ()).with("status", "Your email is verified."))
}
```

`verify` checks that the link's signature is valid and hasn't expired, and that the link was sent to the logged-in user at their current address. Then it stores the verification with your provider's `mark_email_as_verified` and returns the user. A user who already verified their email gets the same result, so opening a link twice works.

When the link doesn't check out, `verify` fails:

- A guest goes to the login page, as [`Authenticate`](#redirecting-guests) sends them. Once they log in, `Redirect::intended` brings them back to the link.
- A changed or expired link gets a `403` with an [`InvalidSignature`](urls.md#responding-to-invalid-signed-routes) error. Render it to offer a new link.
- A link for another user, or for an address the user no longer has, gets a `403` with an `InvalidVerificationLink` error. Render it the same way to offer a new link.

<a name="changing-the-email"></a>
### Changing a user's email

A new address needs verifying too. When a user changes their email, clear `email_verified_at` in the same update, then send a link to the new address:

```rust
let (id, email) = (user.id, &form.email);
let user = db::query!("UPDATE users SET email = {email}, email_verified_at = NULL WHERE id = {id} RETURNING *")
    .update_returning_as::<User>()
    .await?
    .or_abort(404)?;

verification.send_link(&user).await?;
```

Links sent to the old address stop working, because each link holds a hash of the address it was sent to.

<a name="requiring-a-verified-email"></a>
### Requiring a verified email

The `EnsureEmailIsVerified` middleware lets only users who have verified their email through:

```rust
use laravel::auth::{Authenticate, EnsureEmailIsVerified};

route.middleware(Authenticate).middleware(EnsureEmailIsVerified).group(|route| {
    route.get("/billing", billing::show);
});
```

It sends a user who hasn't verified their email to the page marked `#[auth::page(verification_notice)]`. If they were visiting a page with `GET`, the session remembers it, so `Redirect::intended` in your `verify` handler sends them there. A request that expects JSON, or an application without a notice page, gets a `403` instead. A guest gets what `Authenticate` gives them. If your user type doesn't derive `MustVerifyEmail`, every user gets through.

To check a user yourself, call `user.has_verified_email()`.

<a name="customizing-the-verification-email"></a>
### Customizing the verification email

The email is `laravel::auth::VerificationEmail`, with the subject "Verify your email address". To change the wording or the layout, copy the framework's `resources/views/auth/verify-email.html` to `resources/views/vendor/laravel/auth/verify-email.html` and edit your copy. The view receives `url`, which is the link, and `minutes`, which is how long the link works.

To send a mailable of your own, build the link with `url` and queue your mailable:

```rust
if !user.has_verified_email() {
    let url = verification.url(&user)?;

    mail::to(&user).queue(Welcome { name: user.name.clone(), url }).await?;
}
```

<a name="testing"></a>
## Testing

To send a test request as a logged-in user, use `acting_as`:

```rust
use laravel::hash;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_dashboard_greets_the_user(app: Application) -> laravel::Result<()> {
    let password = hash::make("password").await?;
    let user = Users.create("Taylor", "taylor@example.com", password).await?;

    app.get("/dashboard")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_see("Hello, Taylor");

    Ok(())
}
```

The request acts as the user for the guard that authenticates the user's type, without the session. To test logging in itself, post to your login route, then send the response's cookies with `with_cookies_from` on the next request.

To test email verification, [fake mail](mail.md#testing), take the link from the queued `VerificationEmail`, and open it as the user:

```rust
use laravel::auth::VerificationEmail;
use laravel::mail;

let mail = mail::fake();

app.post("/verify-email").acting_as(&user).await.assert_redirect();

let emails = mail.queued::<VerificationEmail>();
let link = emails[0].text().unwrap().split_whitespace().find(|word| word.starts_with("http://localhost/verify-email/")).unwrap();

app.get(link.trim_start_matches("http://localhost"))
    .acting_as(&user)
    .await
    .assert_redirect_to_route(dashboard::show, ());
```

To test a page for verified users, act as a user whose `email_verified_at` is already set.

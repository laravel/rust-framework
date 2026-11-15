//! Authentication: logging users in and out, and checking what they may do.
//!
//! Most applications let users log in and keep some pages for them alone. This module logs users
//! in with the session, protects routes, resets passwords, verifies email addresses, and checks
//! [policies](crate::auth::policy) before a user acts on a record. The
//! [authentication guide](https://github.com/laravel/rust-framework/blob/1.x/docs/authentication.md)
//! and the [authorization guide](https://github.com/laravel/rust-framework/blob/1.x/docs/authorization.md)
//! walk through each part.
//!
//! Your application tells Laravel how to find its users with a [`UserProvider`], and derives
//! [`Authenticatable`] for its user type. For a [model](crate::model) user, the provider is
//! [`model::Users`](crate::model::Users). Otherwise, implement the trait for a service, such as a
//! `Users` repository. Register the session guard for them in `src/app.rs`:
//!
//! ```no_run
//! # mod app {
//! # use laravel::auth::{Authenticatable, UserProvider};
//! # use laravel::hash::PasswordHash;
//! # #[derive(Clone)] pub struct User;
//! # impl Authenticatable for User {
//! #     type Id = u64;
//! #     fn auth_id(&self) -> u64 { 1 }
//! #     fn auth_password(&self) -> Option<&PasswordHash> { None }
//! #     fn remember_token(&self) -> Option<&str> { None }
//! # }
//! # pub struct Users;
//! # impl UserProvider for Users {
//! #     type User = User;
//! #     async fn find(&self, _: &u64) -> laravel::Result<Option<User>> { Ok(None) }
//! #     async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) }
//! #     async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> { Ok(()) }
//! #     async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> { Ok(()) }
//! # }
//! # }
//! # use app::*;
//! laravel::Application::configure().with_auth(|auth, _| {
//!     auth.session::<Users>();
//! });
//! ```
//!
//! Mark the handlers of the login page, the password reset page, and the home page of logged-in
//! users with [`#[laravel::auth::page(..)]`](macro@page), so authentication knows where to send
//! users.
//!
//! Then take [`Auth`] as a handler argument to log users in and out, and protect routes with the
//! [`Authenticate`] middleware. [`Passwords`] sends password reset links and resets passwords.
//! [`EmailVerification`] sends email verification links and verifies emails, and
//! [`EnsureEmailIsVerified`] keeps users who haven't verified their email out of routes.
//!
//! To authenticate requests by something other than the session, such as an API key, implement
//! [`RequestGuard`] and protect routes with [`Authenticate::via`].

pub mod events;
mod guard;
mod middleware;
mod pages;
mod passwords;
mod policy;
mod remember_token;
pub mod social;
mod two_factor;
mod verification;

use std::any::{Any, type_name};
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;

use self::guard::ErasedRequestUser;
pub use self::guard::{Auth, Authenticated, PendingAttempt, PendingLogin};
pub(crate) use self::guard::{AuthCache, RequestUser};
pub use self::middleware::{
    Authenticate, AuthenticateVia, EnsureEmailIsVerified, RedirectIfAuthenticated, RequirePassword,
};
pub(crate) use self::middleware::{redirect_guest, unauthenticated};
pub(crate) use self::pages::Pages;
#[doc(hidden)]
pub use self::pages::{__Page, __PageKind};
pub use self::passwords::{Passwords, ResetPasswordEmail};
pub use self::policy::{Ability, Access, Authorizable, Decision};
pub use self::remember_token::RememberToken;
#[doc(hidden)]
pub use self::two_factor::__TwoFactorUser;
pub(crate) use self::two_factor::render_required as render_two_factor_required;
#[cfg(feature = "database")]
pub(crate) use self::two_factor::set_credentials_of;
pub use self::two_factor::{
    PendingTwoFactor, TwoFactor, TwoFactorAuthenticatable, TwoFactorCredentials, TwoFactorRequired,
};
#[doc(hidden)]
pub use self::verification::__VerifiedUser;
#[cfg(feature = "database")]
pub(crate) use self::verification::verify_of;
pub use self::verification::{EmailVerification, InvalidVerificationLink, MustVerifyEmail, VerificationEmail};
use crate::container::{Container, Services};
use crate::crypt::{Encrypter, hmac};
use crate::error::Result;
use crate::hash::PasswordHash;
use crate::http::Request;
use crate::routing::{HandlerId, RouteHandler};
/// Derives [`Authenticatable`](trait@Authenticatable) from a user's `id`, `password`, and
/// `remember_token` fields. The trait's docs describe the field types and `#[auth(..)]` markers.
pub use laravel_rust_macros::Authenticatable;
/// Derives [`MustVerifyEmail`](trait@MustVerifyEmail) from a user's `email` and
/// `email_verified_at` fields. The trait's docs describe the field types and `#[auth(..)]` markers.
pub use laravel_rust_macros::MustVerifyEmail;
/// Derives [`TwoFactorAuthenticatable`](trait@TwoFactorAuthenticatable) from a user's `two_factor`
/// field. The trait's docs describe the field types and `#[auth(..)]` markers.
pub use laravel_rust_macros::TwoFactorAuthenticatable;
/// Turns an `impl` block's methods into a policy's abilities, which
/// [`can`](Authorizable::can) and [`authorize`](Authorizable::authorize) check.
///
/// ```
/// use laravel::auth::{Access, Authorizable, policy};
///
/// # #[derive(Clone)] pub struct User { pub id: i64, pub is_admin: bool }
/// # impl Authorizable for User {}
/// # pub struct Post { pub user_id: i64, pub published: bool }
/// pub struct PostPolicy;
///
/// #[policy]
/// impl PostPolicy {
///     fn before(user: &User) -> Option<bool> {
///         user.is_admin.then_some(true)
///     }
///
///     pub fn view(user: Option<&User>, post: &Post) -> bool {
///         post.published || user.is_some_and(|user| user.id == post.user_id)
///     }
///
///     pub fn update(user: &User, post: &Post) -> Access {
///         if user.id == post.user_id { Access::allow() } else { Access::deny("You do not own this post.") }
///     }
/// }
/// ```
///
/// Each method takes the user, as `&User` or `Option<&User>`, and up to three more arguments. It
/// returns `bool`, [`Access`], or a `laravel::Result` of either, and may be async. A method that
/// takes `&User` denies guests without running.
///
/// The optional `before` method takes the user, and optionally the ability's name as a `&str`. It
/// runs at the start of every other method when there's a user. `Some(true)` allows the action,
/// `Some(false)` denies it, and `None` lets the method decide. The macro keeps every signature as
/// written and checks that every method's first parameter has the same user type, and that
/// async methods' futures are `Send`.
///
/// A policy checks one type, so a method that takes another doesn't compile:
///
/// ```compile_fail
/// # use laravel::auth::policy;
/// # pub struct User; pub struct Team;
/// pub struct ProjectPolicy;
///
/// #[policy]
/// impl ProjectPolicy {
///     pub fn view(user: &User) -> bool { true }
///     pub fn create(team: &Team) -> bool { true }
/// }
/// ```
///
/// Neither does an async method whose future isn't `Send`:
///
/// ```compile_fail
/// # use laravel::auth::policy;
/// # pub struct User { id: i64 }
/// pub struct PostPolicy;
///
/// #[policy]
/// impl PostPolicy {
///     pub async fn create(user: &User) -> bool {
///         let id = std::rc::Rc::new(user.id);
///         std::future::ready(()).await;
///         *id > 0
///     }
/// }
/// ```
pub use laravel_rust_macros::policy;

/// Marks a handler as a page that authentication sends users to.
///
/// - `#[laravel::auth::page(login)]`: the login page, where [`Authenticate`] sends guests.
///   Without it, guests get a `401`.
/// - `#[laravel::auth::page(reset_password)]`: the page that [`Passwords::send_reset_link`] links
///   to. Its route needs a `{token}` parameter, and the link puts the email in the query string.
/// - `#[laravel::auth::page(home)]`: where [`RedirectIfAuthenticated`] sends logged-in users,
///   usually their dashboard. Without it, they go to `/`.
/// - `#[laravel::auth::page(verification_notice)]`: where [`EnsureEmailIsVerified`] sends users
///   who haven't verified their email. Without it, they get a `403`.
/// - `#[laravel::auth::page(verify_email)]`: the handler that [`EmailVerification::send_link`]
///   links to, which verifies the email. Its route needs `{id}` and `{hash}` parameters.
/// - `#[laravel::auth::page(confirm_password)]`: where [`RequirePassword`] sends users who haven't
///   entered their password recently. Without it, they get a `423`.
/// - `#[laravel::auth::page(two_factor_challenge)]`: where [`Auth::attempt`] and [`Auth::login`]
///   send users with two-factor authentication to enter a code.
///
/// ```
/// #[laravel::auth::page(login)]
/// async fn show_login() -> &'static str {
///     "Log in"
/// }
/// ```
///
/// The attribute doesn't change the function, so route it as usual. Laravel finds marked
/// handlers in the application's `app` library crate. [`AuthConfig::discover`] adds other crates.
/// The application fails to start when two handlers are marked as the same page. It refuses to
/// serve requests, including test requests, when no route uses a marked handler, when a page's
/// route lacks a parameter its links fill, when a verification page is marked but the session
/// guard's user type doesn't derive [`MustVerifyEmail`](trait@MustVerifyEmail), or when the type
/// derives it without a `verify_email` page. The same goes for the `two_factor_challenge` page
/// and [`TwoFactorAuthenticatable`](trait@TwoFactorAuthenticatable). Console commands still run.
pub use laravel_rust_macros::auth_page as page;

/// The session key of the page a guest tried to visit before logging in.
pub(crate) const INTENDED: &str = "url.intended";

/// The session key of when the logged-in user last confirmed their password, in seconds since the
/// Unix epoch, as Laravel Classic names it.
pub(crate) const PASSWORD_CONFIRMED_AT: &str = "auth.password_confirmed_at";

/// The session key of a login that waits for a two-factor code.
pub(crate) const CHALLENGE_KEY: &str = "_auth.challenge";

/// Whether `signature` is the keyed hash of `value`, in hex, with the application's current key or
/// a previous one.
fn signed(encrypter: &Encrypter, value: &[u8], signature: &str) -> bool {
    encrypter.keys().any(|key| hmac::verify(key, [value], signature))
}

/// A user that can log in.
///
/// Derive it. The derive reads the `id`, `password`, and `remember_token` fields:
///
/// ```
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
/// }
/// ```
///
/// The ID field's type is the [`Id`](Self::Id). The password field is a [`PasswordHash`] or an
/// `Option<PasswordHash>`, and the remember token field is a [`RememberToken`] or an
/// `Option<RememberToken>`. Neither type implements `Serialize`, so a user that derives `Serialize`
/// can't send the hash or the token in a response by accident. Mark fields with other names with
/// `#[auth(id)]`, `#[auth(password)]`, or `#[auth(remember_token)]`:
///
/// ```
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct Member {
///     #[auth(id)]
///     pub member_id: String,
///     #[auth(password)]
///     pub password_hash: PasswordHash,
///     #[auth(remember_token)]
///     pub remember: Option<RememberToken>,
/// }
/// ```
///
/// For a [model](crate::model) user, [`model::Users`](crate::model::Users) finds the user who logs
/// in by the `email` field. To log users in by another field, mark it with `#[auth(username)]`.
///
/// A struct without one of the three fields doesn't compile:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub password: Option<laravel::hash::PasswordHash>,
/// }
/// ```
///
/// Neither does a field of another type:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub password: String,
///     pub remember_token: Option<laravel::auth::RememberToken>,
/// }
/// ```
///
/// To compute these values another way, implement the trait yourself:
///
/// ```
/// use laravel::auth::Authenticatable;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone)]
/// pub struct User {
///     pub id: i64,
///     pub credentials: Option<(PasswordHash, String)>,
/// }
///
/// impl Authenticatable for User {
///     type Id = i64;
///
///     fn auth_id(&self) -> i64 {
///         self.id
///     }
///
///     fn auth_password(&self) -> Option<&PasswordHash> {
///         self.credentials.as_ref().map(|(hash, _)| hash)
///     }
///
///     fn remember_token(&self) -> Option<&str> {
///         self.credentials.as_ref().map(|(_, token)| token.as_str())
///     }
/// }
/// ```
pub trait Authenticatable: Clone + Send + Sync + 'static {
    /// The user's ID, as the session and the remember cookie store it.
    type Id: Serialize + DeserializeOwned + PartialEq + Send + Sync + 'static;

    /// The login form field that [`Auth::attempt`] reports a failed login on. The derive sets it
    /// to the field marked `#[auth(username)]`, or else the email field. When you implement the
    /// trait yourself for a user who logs in by another field, set it to that field's name.
    const LOGIN_FIELD: &'static str = "email";

    /// The ID that [`UserProvider::find`] finds the user by.
    fn auth_id(&self) -> Self::Id;

    /// The user's password hash. `None` for a user without a password, such as one who signs in
    /// through another service, who can't log in with a password.
    ///
    /// The session and the remember cookie keep a fingerprint of the hash. When the hash changes,
    /// every session and remember cookie made before the change stops working.
    fn auth_password(&self) -> Option<&PasswordHash>;

    /// The token that the user's remember cookies hold, if the user has one.
    fn remember_token(&self) -> Option<&str>;
}

/// Finds and updates an application's users, for a guard.
///
/// For a [model](crate::model) user, register the session guard with
/// [`model::Users`](crate::model::Users), which implements this trait. For users stored some other
/// way, or found with conditions such as a suspended account, implement it for a
/// [service](crate::container), such as a `Users` repository, and register the session guard for it
/// with [`AuthConfig::session`]. The container resolves the service when a request first uses the
/// guard.
///
/// ```no_run
/// # #[cfg(feature = "database")] mod example {
/// use laravel::auth::{Authenticatable, UserProvider};
/// use laravel::db;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, db::FromRow)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<String>,
/// }
/// # impl Authenticatable for User {
/// #     type Id = i64;
/// #     fn auth_id(&self) -> i64 { self.id }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { self.password.as_ref() }
/// #     fn remember_token(&self) -> Option<&str> { self.remember_token.as_deref() }
/// # }
///
/// pub struct Users;
///
/// impl UserProvider for Users {
///     type User = User;
///
///     async fn find(&self, id: &i64) -> laravel::Result<Option<User>> {
///         db::query!("select * from users where id = {id}").select_one_as().await
///     }
///
///     async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
///         db::query!("select * from users where email = {email}").select_one_as().await
///     }
///
///     async fn update_password(&self, user: &User, password: &PasswordHash) -> laravel::Result<()> {
///         let id = user.id;
///         db::query!("update users set password = {password} where id = {id}").update().await?;
///         Ok(())
///     }
///
///     async fn update_remember_token(&self, user: &User, token: &str) -> laravel::Result<()> {
///         let id = user.id;
///         db::query!("update users set remember_token = {token} where id = {id}").update().await?;
///         Ok(())
///     }
/// }
/// # }
/// ```
pub trait UserProvider: Send + Sync + 'static {
    /// The users this provider finds.
    type User: Authenticatable;

    /// The user with this ID, which the session or a remember cookie holds. It runs on every
    /// request that asks for the user.
    ///
    /// Add the conditions a logged-in user must keep meeting here, such as an account that isn't
    /// suspended. A user it doesn't find is logged out.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up, such as when the database is down. A missing user
    /// is `Ok(None)`.
    fn find(&self, id: &<Self::User as Authenticatable>::Id)
    -> impl Future<Output = Result<Option<Self::User>>> + Send;

    /// The user who logs in as `login`, such as by their email address.
    ///
    /// Add the conditions a user must meet to log in here, such as the current tenant, so a user
    /// who doesn't meet them isn't found. This doesn't log out users who are already logged in. For
    /// a condition that should, such as a suspended account, add it to [`find`](Self::find) too.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up. A missing user is `Ok(None)`.
    fn find_for_login(&self, login: &str) -> impl Future<Output = Result<Option<Self::User>>> + Send;

    /// Store the user's new password hash.
    ///
    /// # Errors
    ///
    /// Fails when the hash can't be stored.
    fn update_password(&self, user: &Self::User, password: &PasswordHash) -> impl Future<Output = Result<()>> + Send;

    /// Store the user's new remember token.
    ///
    /// # Errors
    ///
    /// Fails when the token can't be stored.
    fn update_remember_token(&self, user: &Self::User, token: &str) -> impl Future<Output = Result<()>> + Send;

    /// Store that the user has verified their email address, for a user type that derives
    /// [`MustVerifyEmail`](trait@MustVerifyEmail), such as by setting `email_verified_at` to now.
    /// [`EmailVerification::verify`] calls it.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database")] mod example {
    /// # use laravel::auth::{Authenticatable, UserProvider};
    /// # use laravel::hash::PasswordHash;
    /// # #[derive(Clone)] pub struct User { pub id: i64 }
    /// # impl Authenticatable for User {
    /// #     type Id = i64;
    /// #     fn auth_id(&self) -> i64 { self.id }
    /// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # pub struct Users;
    /// use laravel::db;
    ///
    /// impl UserProvider for Users {
    ///     # type User = User;
    ///     # async fn find(&self, _: &i64) -> laravel::Result<Option<User>> { Ok(None) }
    ///     # async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) }
    ///     # async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> { Ok(()) }
    ///     # async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> { Ok(()) }
    ///     // ...
    ///
    ///     async fn mark_email_as_verified(&self, user: &User) -> laravel::Result<()> {
    ///         let id = user.id;
    ///         db::query!("UPDATE users SET email_verified_at = CURRENT_TIMESTAMP WHERE id = {id}").update().await?;
    ///         Ok(())
    ///     }
    /// }
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the change can't be stored. Unless you implement it, it fails with a server
    /// error that names the provider and says to.
    fn mark_email_as_verified(&self, user: &Self::User) -> impl Future<Output = Result<()>> + Send {
        let _ = user;
        std::future::ready(Err(crate::error::fail(format!(
            "`{}` derives `MustVerifyEmail`, so its provider must store verifications: implement \
                 `mark_email_as_verified` in `impl UserProvider for {}`",
            type_name::<Self::User>(),
            type_name::<Self>(),
        ))))
    }

    /// Store the user's two-factor credentials, or remove them with `None`, for a user type that
    /// derives [`TwoFactorAuthenticatable`](trait@TwoFactorAuthenticatable). [`TwoFactor`] calls it
    /// when the user turns two-factor authentication on or off, uses a recovery code, or makes
    /// new ones.
    ///
    /// # Errors
    ///
    /// Fails when the change can't be stored. Unless you implement it, it fails with a server
    /// error that names the provider and says to.
    fn update_two_factor(
        &self,
        user: &Self::User,
        two_factor: Option<&TwoFactorCredentials>,
    ) -> impl Future<Output = Result<()>> + Send {
        let _ = (user, two_factor);
        std::future::ready(Err(crate::error::fail(format!(
            "`{}` derives `TwoFactorAuthenticatable`, so its provider must store credentials: implement \
                 `update_two_factor` in `impl UserProvider for {}`",
            type_name::<Self::User>(),
            type_name::<Self>(),
        ))))
    }

    /// The column that holds the users' IDs, for rules that skip the logged-in user's row.
    /// [`model::Users`](crate::model::Users) returns the model's key column.
    #[doc(hidden)]
    fn __id_column() -> &'static str {
        "id"
    }

    /// The provider for a request, which the container resolves unless the provider builds itself,
    /// as [`model::Users`](crate::model::Users) does.
    #[doc(hidden)]
    fn __resolve(container: Container) -> impl Future<Output = Result<Arc<Self>>> + Send
    where
        Self: Sized,
    {
        async move { container.resolve::<Self>().await }
    }
}

/// Authenticates a request by the credentials it carries, such as an API key in its
/// `Authorization` header, without a session.
///
/// A request guard is a [service](crate::container). [`Authenticate::via`] resolves it from the
/// container and runs it for each request. [`Auth`] then returns the guard's user in handlers and
/// later middleware.
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::Authenticatable;
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User;
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # #[derive(laravel::container::Service)] pub struct Users;
/// # impl Users { pub async fn find_by_api_key(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) } }
/// # }
/// # use app::{User, Users};
/// use laravel::auth::RequestGuard;
/// use laravel::container::{Inject, Service};
/// use laravel::http::Request;
///
/// #[derive(Service)]
/// pub struct ApiKeys {
///     users: Inject<Users>,
/// }
///
/// impl RequestGuard for ApiKeys {
///     type User = User;
///
///     async fn user(&self, request: &Request) -> laravel::Result<Option<User>> {
///         let Some(key) = request.bearer_token() else {
///             return Ok(None);
///         };
///
///         self.users.find_by_api_key(key).await
///     }
/// }
/// ```
pub trait RequestGuard: Send + Sync + 'static {
    /// The users this guard authenticates.
    type User: Authenticatable;

    /// The user the request authenticates as, or `None` when it doesn't authenticate anyone.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up, such as when the database is down.
    fn user(&self, request: &Request) -> impl Future<Output = Result<Option<Self::User>>> + Send;
}

/// The application's session guard and its pages, which
/// [`with_auth`](crate::foundation::ApplicationBuilder::with_auth) registers.
///
/// An application logs users in with one session guard, for one user type. To authenticate requests
/// some other way, such as by an API key, implement a [`RequestGuard`] instead.
#[derive(Default)]
pub struct AuthConfig {
    guard: Option<Arc<dyn ErasedGuard>>,
    marks: pages::Marks,
}

/// Resolves a guard's provider from the container.
pub(crate) type ResolveProvider<U> = fn(Services) -> BoxFuture<'static, Result<Arc<dyn Provider<U>>>>;

impl AuthConfig {
    /// Log users in with the session, and remember them with a cookie, for the users a provider
    /// finds. When the user type derives [`MustVerifyEmail`](trait@MustVerifyEmail), the guard
    /// verifies their emails too.
    ///
    /// # Panics
    ///
    /// Panics when the application already has a session guard.
    #[track_caller]
    pub fn session<P: UserProvider>(&mut self) -> &mut Self {
        if let Some(guard) = &self.guard {
            panic!(
                "the session guard already logs in `{}`: an application has one session guard, so \
                 authenticate other users with a `RequestGuard`",
                guard.user_type()
            );
        }

        self.guard = Some(Arc::new(guard::Definition::<P::User>::new(
            provider::<P>,
            P::__id_column(),
            verification::verified_of::<P::User>(),
            two_factor::credentials_of::<P::User>(),
        )));
        self
    }

    /// Add the handlers that [`#[laravel::auth::page(..)]`](macro@page) marks in another crate,
    /// such as a package. Laravel adds the application's `app` crate itself. Adding a crate
    /// again does nothing.
    ///
    /// ```no_run
    /// laravel::Application::configure().with_auth(|auth, _| {
    ///     auth.discover(env!("CARGO_CRATE_NAME"));
    /// });
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if self.marks.discover(crate_name) {
            pages::discover(self, crate_name);
        }
        self
    }

    #[doc(hidden)]
    pub fn __page<H: RouteHandler<T>, T>(&mut self, kind: __PageKind, handler: H, location: &'static str) {
        self.marks.mark(kind, HandlerId::of(handler), location);
    }

    /// The registry and the problems with the verification pages, or the pages marked more than
    /// once.
    pub(crate) fn finish(self) -> std::result::Result<(Registry, Vec<String>), Vec<String>> {
        if !self.marks.conflicts.is_empty() {
            return Err(self.marks.conflicts);
        }
        let verifies_emails = self.guard.as_ref().is_some_and(|guard| guard.verifies_emails());
        let challenges = self.guard.as_ref().is_some_and(|guard| guard.challenges());
        let mut problems = self.marks.pages.check_verification(verifies_emails);
        problems.extend(self.marks.pages.check_two_factor(challenges));

        let registry = Registry {
            guard: self.guard,
            pages: self.marks.pages,
        };

        Ok((registry, problems))
    }
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("session", &self.guard.as_ref().map(|guard| guard.user_type()))
            .field("pages", &self.marks.pages)
            .finish()
    }
}

/// The session guard, if the application has one, and the marked pages, as the container holds them.
pub(crate) struct Registry {
    guard: Option<Arc<dyn ErasedGuard>>,
    pub(crate) pages: Pages,
}

/// The session key under which the session guard stores its logged-in user.
pub(crate) const SESSION_KEY: &str = "_auth.web";

/// The session key of the logged-in user's ID, inside [`SESSION_KEY`], which the `database` session
/// store records as the session's `user_id`.
pub(crate) const USER_ID_KEY: &str = "_auth.web.id";

impl Registry {
    fn find<U: Authenticatable>(&self) -> Option<Arc<guard::Definition<U>>> {
        let guard = Arc::clone(self.guard.as_ref()?);

        (guard as Arc<dyn Any + Send + Sync>).downcast().ok()
    }

    fn definition<U: Authenticatable>(&self) -> Result<Arc<guard::Definition<U>>> {
        self.find().ok_or_else(|| {
            let user = type_name::<U>();
            crate::error::fail(format!(
                "no session guard logs in `{user}`: `with_auth` registers the application's one session guard, as in \
                     `auth.session::<Users>()`, and a `RequestGuard` authenticates other user types"
            ))
        })
    }

    fn guard(&self) -> Result<&Arc<dyn ErasedGuard>> {
        self.guard
            .as_ref()
            .ok_or_else(|| crate::error::fail("there's no session guard: register one with `with_auth`"))
    }
}

/// The session guard, without its user type, for the middleware. [`Auth`] downcasts it to its
/// definition.
pub(crate) trait ErasedGuard: Any + Send + Sync {
    /// Whether the request's user is logged in, after logging them in from a remember cookie.
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>>;

    /// The name of the guard's user type.
    fn user_type(&self) -> &'static str;

    /// Whether the user type derives [`MustVerifyEmail`].
    fn verifies_emails(&self) -> bool;

    /// Whether the user type derives [`TwoFactorAuthenticatable`].
    fn challenges(&self) -> bool;

    /// The column that holds the users' IDs.
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the `unique` rule reads it")
    )]
    fn id_column(&self) -> &'static str;

    /// The ID of the request's user, as JSON, or `None` for a guest.
    fn user_id<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<serde_json::Value>>>;

    /// Whether the password matches the request's user's, as [`Auth::check_password`] checks it.
    fn check_password<'a>(
        &'a self,
        request: &'a Request,
        password: &'a crate::hash::Password,
    ) -> BoxFuture<'a, Result<bool>>;

    /// Whether the request's user has verified their email, or `None` for a guest. Users whose type
    /// doesn't derive [`MustVerifyEmail`] count as verified.
    fn email_verified<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<bool>>>;
}

/// The ID of the request's user, as JSON, and the column that holds it, for code that doesn't know
/// the user type, such as the `unique` validation rule. The user is the one a request guard
/// authenticated, or else the session guard's. A request guard's user of the session guard's type
/// has its ID in the same column, and other users' are in `id`.
#[cfg(feature = "database")]
pub(crate) async fn user_id(request: &Request) -> Result<Option<(serde_json::Value, &'static str)>> {
    if let Some(user) = request.extension::<ErasedRequestUser>() {
        let registry = services(&request.parts().extensions)?.resolve::<Registry>().await?;
        let column = match &registry.guard {
            Some(guard) if guard.user_type() == user.user_type => guard.id_column(),
            _ => "id",
        };

        return Ok(Some((user.id.clone(), column)));
    }

    let guard = middleware::session_guard(request).await?;

    Ok(guard.user_id(request).await?.map(|id| (id, guard.id_column())))
}

/// The request's user's type and ID, as JSON, for code that counts each user, or `None` for a guest.
/// Users of different types with the same ID get different values.
/// The user is the one a request guard authenticated, or else the session guard's. A request
/// without either, such as one to an API route without a guard, is a guest's.
pub(crate) async fn request_user_id(request: &Request) -> Result<Option<String>> {
    if let Some(user) = request.extension::<ErasedRequestUser>() {
        return Ok(Some(format!("{}:{}", user.user_type, user.id)));
    }
    if request.extension::<crate::session::Session>().is_none() {
        return Ok(None);
    }
    let Some(guard) = services(&request.parts().extensions)?
        .resolve::<Registry>()
        .await?
        .guard
        .clone()
    else {
        return Ok(None);
    };

    let id = guard.user_id(request).await?;

    Ok(id.map(|id| format!("{}:{id}", guard.user_type())))
}

/// `Ok(true)` when the request has a logged-in user, for `#[validate(authenticated)]`. A guest
/// gets what [`Authenticate`] gives one: a redirect to the login page, or a `401`.
#[doc(hidden)]
pub async fn __authenticated(request: &Request) -> Result<bool> {
    match request_user_id(request).await? {
        Some(_) => Ok(true),
        None => Err(middleware::unauthenticated()),
    }
}

/// Whether the password matches the request's user's, for code that doesn't know the user type,
/// such as the `current_password` validation rule. The user is the one a request guard
/// authenticated, or else the session guard's.
pub(crate) async fn check_password(request: &Request, password: &crate::hash::Password) -> Result<bool> {
    if let Some(user) = request.extension::<ErasedRequestUser>() {
        return Ok(match &user.password {
            Some(hash) => crate::hash::check(password, hash).await,
            None => false,
        });
    }

    middleware::session_guard(request)
        .await?
        .check_password(request, password)
        .await
}

/// The application's services, which authentication resolves its guard and provider from.
fn services(extensions: &http::Extensions) -> Result<&Services> {
    extensions
        .get::<Services>()
        .ok_or_else(|| crate::error::fail("authentication needs the application's services"))
}

/// A user's ID as a string, as cache keys and links hold it.
pub(crate) fn id_string<Id: Serialize>(id: &Id) -> Result<String> {
    Ok(match serde_json::to_value(id)? {
        serde_json::Value::String(id) => id,
        id => id.to_string(),
    })
}

fn provider<P: UserProvider>(services: Services) -> BoxFuture<'static, Result<Arc<dyn Provider<P::User>>>> {
    Box::pin(async move { Ok(P::__resolve(services.container()).await? as Arc<dyn Provider<P::User>>) })
}

/// A [`UserProvider`], without its type.
pub(crate) trait Provider<U: Authenticatable>: Send + Sync {
    fn find<'a>(&'a self, id: &'a U::Id) -> BoxFuture<'a, Result<Option<U>>>;
    fn find_for_login<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<U>>>;
    fn update_password<'a>(&'a self, user: &'a U, password: &'a PasswordHash) -> BoxFuture<'a, Result<()>>;
    fn update_remember_token<'a>(&'a self, user: &'a U, token: &'a str) -> BoxFuture<'a, Result<()>>;
    fn mark_email_as_verified<'a>(&'a self, user: &'a U) -> BoxFuture<'a, Result<()>>;
    fn update_two_factor<'a>(
        &'a self,
        user: &'a U,
        two_factor: Option<&'a TwoFactorCredentials>,
    ) -> BoxFuture<'a, Result<()>>;
}

impl<P: UserProvider> Provider<P::User> for P {
    fn find<'a>(&'a self, id: &'a <P::User as Authenticatable>::Id) -> BoxFuture<'a, Result<Option<P::User>>> {
        Box::pin(UserProvider::find(self, id))
    }

    fn find_for_login<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<P::User>>> {
        Box::pin(UserProvider::find_for_login(self, login))
    }

    fn update_password<'a>(&'a self, user: &'a P::User, password: &'a PasswordHash) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::update_password(self, user, password))
    }

    fn update_remember_token<'a>(&'a self, user: &'a P::User, token: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::update_remember_token(self, user, token))
    }

    fn mark_email_as_verified<'a>(&'a self, user: &'a P::User) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::mark_email_as_verified(self, user))
    }

    fn update_two_factor<'a>(
        &'a self,
        user: &'a P::User,
        two_factor: Option<&'a TwoFactorCredentials>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::update_two_factor(self, user, two_factor))
    }
}

#[doc(hidden)]
pub mod __private {
    use super::RememberToken;
    use crate::hash::PasswordHash;

    /// What `#[derive(Authenticatable)]` knows about a user's fields beyond the trait, which
    /// [`model::Users`](crate::model::Users) needs to find and update the user.
    #[diagnostic::on_unimplemented(
        message = "`model::Users` finds and updates users of types that derive `Authenticatable`",
        label = "`{Self}` doesn't derive `Authenticatable`"
    )]
    pub trait DerivedAuthenticatable {
        /// The field that a login form's username matches, such as `email`, if the user has one.
        const USERNAME: Option<&'static str>;

        fn set_password(&mut self, password: PasswordHash);

        fn set_remember_token(&mut self, token: String);
    }

    /// The password field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` password field",
        label = "expected `PasswordHash` or `Option<PasswordHash>`"
    )]
    pub trait PasswordField {
        fn password(&self) -> Option<&PasswordHash>;

        fn set_password(&mut self, password: PasswordHash);
    }

    impl PasswordField for PasswordHash {
        fn password(&self) -> Option<&PasswordHash> {
            Some(self)
        }

        fn set_password(&mut self, password: PasswordHash) {
            *self = password;
        }
    }

    impl PasswordField for Option<PasswordHash> {
        fn password(&self) -> Option<&PasswordHash> {
            self.as_ref()
        }

        fn set_password(&mut self, password: PasswordHash) {
            *self = Some(password);
        }
    }

    /// The remember token field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` remember token field",
        label = "expected `RememberToken` or `Option<RememberToken>`"
    )]
    pub trait RememberTokenField {
        fn remember_token(&self) -> Option<&str>;

        fn set_remember_token(&mut self, token: String);
    }

    impl RememberTokenField for RememberToken {
        fn remember_token(&self) -> Option<&str> {
            Some(self.as_str())
        }

        fn set_remember_token(&mut self, token: String) {
            *self = token.into();
        }
    }

    impl RememberTokenField for Option<RememberToken> {
        fn remember_token(&self) -> Option<&str> {
            self.as_ref().map(RememberToken::as_str)
        }

        fn set_remember_token(&mut self, token: String) {
            *self = Some(token.into());
        }
    }

    /// Implemented only by `#[derive(MustVerifyEmail)]`, which registers the user type with the
    /// session guard.
    pub trait DerivedMustVerifyEmail {}

    /// Implemented only by `#[derive(TwoFactorAuthenticatable)]`, which registers the user type
    /// with the session guard.
    pub trait DerivedTwoFactor {}

    /// The two-factor field types `#[derive(TwoFactorAuthenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a `TwoFactorAuthenticatable` field",
        label = "expected `Option<Encrypted<TwoFactorCredentials>>` or `Option<TwoFactorCredentials>`"
    )]
    pub trait TwoFactorField {
        fn credentials(&self) -> Option<&super::TwoFactorCredentials>;

        /// Replace the credentials, encrypting them for an `Encrypted` field.
        fn set(&mut self, credentials: Option<super::TwoFactorCredentials>) -> crate::Result<()>;
    }

    impl TwoFactorField for Option<super::TwoFactorCredentials> {
        fn credentials(&self) -> Option<&super::TwoFactorCredentials> {
            self.as_ref()
        }

        fn set(&mut self, credentials: Option<super::TwoFactorCredentials>) -> crate::Result<()> {
            *self = credentials;
            Ok(())
        }
    }

    #[cfg(feature = "database")]
    impl TwoFactorField for Option<crate::crypt::Encrypted<super::TwoFactorCredentials>> {
        fn credentials(&self) -> Option<&super::TwoFactorCredentials> {
            self.as_deref()
        }

        fn set(&mut self, credentials: Option<super::TwoFactorCredentials>) -> crate::Result<()> {
            *self = credentials.map(crate::crypt::Encrypted::new).transpose()?;
            Ok(())
        }
    }

    /// The email verification field types `#[derive(MustVerifyEmail)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a `MustVerifyEmail` verification field",
        label = "expected an `Option` of `Timestamp`, `civil::DateTime`, or `Zoned`, or a `bool`"
    )]
    pub trait EmailVerifiedField {
        fn verified(&self) -> bool;

        /// Record that the user verified their email now.
        fn verify(&mut self);
    }

    impl EmailVerifiedField for bool {
        fn verified(&self) -> bool {
            *self
        }

        fn verify(&mut self) {
            *self = true;
        }
    }

    impl EmailVerifiedField for Option<crate::time::Timestamp> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now().timestamp());
        }
    }

    impl EmailVerifiedField for Option<crate::time::civil::DateTime> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now().datetime());
        }
    }

    impl EmailVerifiedField for Option<crate::time::Zoned> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now());
        }
    }
}

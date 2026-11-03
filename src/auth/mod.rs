//! Authentication: logging users in and out with the session.
//!
//! Your application tells Laravel Omega how to find its users by implementing [`UserProvider`] for
//! a service, such as a `Users` repository, and [`Authenticatable`] for its user type. Register the
//! session guard for them in `src/app.rs`:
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
//! users with [`#[auth::page(..)]`](macro@page), so authentication knows where to send users.
//!
//! Then take [`Auth`] as a handler argument to log users in and out, and protect routes with the
//! [`Authenticate`] middleware. [`Passwords`] sends password reset links and resets passwords.
//! [`EmailVerification`] sends email verification links and verifies emails, and
//! [`EnsureEmailIsVerified`] keeps users who haven't verified their email out of routes.
//!
//! To authenticate requests by something other than the session, such as an API key, implement
//! [`RequestGuard`] and protect routes with [`Authenticate::via`].

mod guard;
mod middleware;
mod pages;
mod passwords;
mod policy;
mod verification;

use std::any::{Any, type_name};
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;
use subtle::ConstantTimeEq;

pub use self::guard::{Auth, Authenticated, PendingAttempt, PendingLogin};
pub(crate) use self::guard::{AuthCache, AuthSource, RequestUser};
pub use self::middleware::{Authenticate, AuthenticateVia, EnsureEmailIsVerified, RedirectIfAuthenticated};
pub(crate) use self::middleware::{redirect_guest, unauthenticated};
pub(crate) use self::pages::Pages;
#[doc(hidden)]
pub use self::pages::{__Page, __PageKind};
pub use self::passwords::{Passwords, ResetPasswordEmail};
pub use self::policy::{Ability, Access, Authorizable, Decision};
#[doc(hidden)]
pub use self::verification::__VerifiedUser;
pub use self::verification::{EmailVerification, InvalidVerificationLink, MustVerifyEmail, VerificationEmail};
use crate::container::Services;
use crate::crypt::Encrypter;
use crate::error::Result;
use crate::hash::PasswordHash;
use crate::http::Request;
use crate::routing::{HandlerId, RouteHandler};
/// Implement [`Authenticatable`](trait@Authenticatable) from a user's fields. See the trait.
pub use laravel_omega_macros::Authenticatable;
/// Implement [`MustVerifyEmail`](trait@MustVerifyEmail) from a user's fields. See the trait.
pub use laravel_omega_macros::MustVerifyEmail;
/// Make an `impl` block's methods a policy's abilities, which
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
pub use laravel_omega_macros::policy;

/// Mark a handler as a page that authentication sends users to.
///
/// - `#[auth::page(login)]`: the login page, where [`Authenticate`] sends guests. Without it,
///   guests get a `401`.
/// - `#[auth::page(reset_password)]`: the page that [`Passwords::send_reset_link`] links to. Its
///   route needs a `{token}` parameter, and the link puts the email in the query string.
/// - `#[auth::page(home)]`: where [`RedirectIfAuthenticated`] sends logged-in users, usually
///   their dashboard. Without it, they go to `/`.
/// - `#[auth::page(verification_notice)]`: where [`EnsureEmailIsVerified`] sends users who haven't
///   verified their email. Without it, they get a `403`.
/// - `#[auth::page(verify_email)]`: the handler that [`EmailVerification::send_link`] links to,
///   which verifies the email. Its route needs `{id}` and `{hash}` parameters.
///
/// ```
/// use laravel::auth;
///
/// #[auth::page(login)]
/// async fn show_login() -> &'static str {
///     "Log in"
/// }
/// ```
///
/// The attribute doesn't change the function, so route it as usual. Laravel Omega finds marked
/// handlers in the application's `app` library crate. [`AuthConfig::discover`] adds other crates.
/// The application fails to start when two handlers are marked as the same page. It refuses to
/// serve requests, including test requests, when no route uses a marked handler, when a page's
/// route lacks a parameter its links fill, when a verification page is marked but the session
/// guard's user type doesn't derive [`MustVerifyEmail`](trait@MustVerifyEmail), or when the type
/// derives it without a `verify_email` page. Console commands still run.
pub use laravel_omega_macros::auth_page as page;

/// The logged-in user of the current request, or `None` for a guest or outside a request, for
/// code that has no [`Request`], such as a service or an event listener.
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::Authenticatable;
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User { pub name: String }
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # }
/// # use app::User;
/// async fn greeting() -> laravel::Result<String> {
///     Ok(match laravel::auth::user::<User>().await? {
///         Some(user) => format!("Hello, {}!", user.name),
///         None => "Hello, guest!".to_owned(),
///     })
/// }
/// ```
///
/// The user is the one [`Request::user`] returns in the middleware or handler running now, and
/// they share one lookup. It sees the user that a [`RequestGuard`] or
/// [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as) authenticated.
///
/// # Errors
///
/// Fails as [`Request::user`] does, such as in middleware that runs before
/// [`StartSession`](crate::session::StartSession), or on a route with neither a session nor a
/// request guard for `U`.
///
/// # Panics
///
/// Panics outside the application. See [`Context`](crate::context::Context).
#[track_caller]
pub fn user<U: Authenticatable>() -> impl Future<Output = Result<Option<U>>> + Send {
    let caller = std::panic::Location::caller();

    async move {
        let context = crate::context::Context::expect_for("laravel::auth::user()", caller);
        let Some(source) = context.auth_source() else {
            return Ok(None);
        };

        Auth::<U>::of_source(&source).await?.user().await
    }
}

/// The session key of the page a guest tried to visit before logging in.
pub(crate) const INTENDED: &str = "url.intended";

/// A keyed hash of `value`, in hex.
fn sign(key: &[u8], value: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(value);

    hex::encode(mac.finalize().into_bytes())
}

/// Whether `signature` is [`sign`]'s hash of `value` with the application's current key or a
/// previous one, compared in constant time.
fn signed(encrypter: &Encrypter, value: &[u8], signature: &str) -> bool {
    encrypter
        .keys()
        .any(|key| bool::from(sign(key, value).as_bytes().ct_eq(signature.as_bytes())))
}

/// A user that can log in.
///
/// Derive it. The derive reads the `id`, `password`, and `remember_token` fields:
///
/// ```
/// use laravel::auth::Authenticatable;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<String>,
/// }
/// ```
///
/// The ID field's type is the [`Id`](Self::Id). The password field is a [`PasswordHash`] or an
/// `Option<PasswordHash>`, and the remember token field is a `String` or an `Option<String>`. Mark
/// fields with other names with `#[auth(id)]`, `#[auth(password)]`, or `#[auth(remember_token)]`:
///
/// ```
/// use laravel::auth::Authenticatable;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct Member {
///     #[auth(id)]
///     pub member_id: String,
///     #[auth(password)]
///     pub password_hash: PasswordHash,
///     #[auth(remember_token)]
///     pub remember: Option<String>,
/// }
/// ```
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
///     pub remember_token: Option<String>,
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
/// Implement it for a [service](crate::container), such as a `Users` repository that queries the
/// `users` table, and register the session guard for it with
/// [`AuthConfig::session`]. The container resolves the service when a request first uses the guard.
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
        std::future::ready(Err(crate::abort_with(
            500,
            format!(
                "`{}` derives `MustVerifyEmail`, so its provider must store verifications: implement \
                 `mark_email_as_verified` in `impl UserProvider for {}`",
                type_name::<Self::User>(),
                type_name::<Self>(),
            ),
        )))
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
            verification::verified_of::<P::User>(),
        )));
        self
    }

    /// Add the handlers that [`#[auth::page(..)]`](macro@page) marks in another crate, such as a
    /// package. Laravel Omega adds the application's `app` crate itself. Adding a crate again does
    /// nothing.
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
        let problems = self.marks.pages.check_verification(verifies_emails);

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
            crate::abort_with(
                500,
                format!(
                    "no session guard logs in `{user}`: `with_auth` registers the application's one session guard, as in \
                     `auth.session::<Users>()`, and a `RequestGuard` authenticates other user types"
                ),
            )
        })
    }

    fn guard(&self) -> Result<&Arc<dyn ErasedGuard>> {
        self.guard
            .as_ref()
            .ok_or_else(|| crate::abort_with(500, "there's no session guard: register one with `with_auth`"))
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

/// The ID of the request's user, as JSON, for code that doesn't know the user type, such as the
/// `unique` validation rule. The user is the one a request guard authenticated, or else the session
/// guard's.
#[cfg(feature = "database")]
pub(crate) async fn user_id(request: &Request) -> Result<Option<serde_json::Value>> {
    if let Some(id) = request.extension::<RequestUser>().and_then(|user| user.id.clone()) {
        return Ok(Some(id));
    }

    middleware::session_guard(request).await?.user_id(request).await
}

/// The request's user's type and ID, as JSON, for code that counts each user, or `None` for a guest.
/// Users of different types with the same ID get different values.
/// The user is the one a request guard authenticated, or else the session guard's. A request
/// without either, such as one to an API route without a guard, is a guest's.
pub(crate) async fn request_user_id(request: &Request) -> Result<Option<String>> {
    if let Some(user) = request.extension::<RequestUser>()
        && let Some(id) = &user.id
    {
        return Ok(Some(format!("{}:{id}", user.user_type)));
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

/// Whether the password matches the request's user's, for code that doesn't know the user type,
/// such as the `current_password` validation rule. The user is the one a request guard
/// authenticated, or else the session guard's.
pub(crate) async fn check_password(request: &Request, password: &crate::hash::Password) -> Result<bool> {
    if let Some(user) = request.extension::<RequestUser>() {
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
    extensions.get::<Services>().ok_or_else(missing_services)
}

fn missing_services() -> crate::Error {
    crate::abort_with(500, "authentication needs the application's services")
}

/// A user's ID as a string, as cache keys and links hold it.
fn id_string<Id: Serialize>(id: &Id) -> Result<String> {
    Ok(match serde_json::to_value(id)? {
        serde_json::Value::String(id) => id,
        id => id.to_string(),
    })
}

fn provider<P: UserProvider>(services: Services) -> BoxFuture<'static, Result<Arc<dyn Provider<P::User>>>> {
    Box::pin(async move { Ok(services.resolve::<P>().await? as Arc<dyn Provider<P::User>>) })
}

/// A [`UserProvider`], without its type.
pub(crate) trait Provider<U: Authenticatable>: Send + Sync {
    fn find<'a>(&'a self, id: &'a U::Id) -> BoxFuture<'a, Result<Option<U>>>;
    fn find_for_login<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<U>>>;
    fn update_password<'a>(&'a self, user: &'a U, password: &'a PasswordHash) -> BoxFuture<'a, Result<()>>;
    fn update_remember_token<'a>(&'a self, user: &'a U, token: &'a str) -> BoxFuture<'a, Result<()>>;
    fn mark_email_as_verified<'a>(&'a self, user: &'a U) -> BoxFuture<'a, Result<()>>;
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
}

#[doc(hidden)]
pub mod __private {
    use crate::hash::PasswordHash;

    /// The password field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` password field",
        label = "expected `PasswordHash` or `Option<PasswordHash>`"
    )]
    pub trait PasswordField {
        fn password(&self) -> Option<&PasswordHash>;
    }

    impl PasswordField for PasswordHash {
        fn password(&self) -> Option<&PasswordHash> {
            Some(self)
        }
    }

    impl PasswordField for Option<PasswordHash> {
        fn password(&self) -> Option<&PasswordHash> {
            self.as_ref()
        }
    }

    /// The remember token field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` remember token field",
        label = "expected `String` or `Option<String>`"
    )]
    pub trait RememberTokenField {
        fn remember_token(&self) -> Option<&str>;
    }

    impl RememberTokenField for String {
        fn remember_token(&self) -> Option<&str> {
            Some(self)
        }
    }

    impl RememberTokenField for Option<String> {
        fn remember_token(&self) -> Option<&str> {
            self.as_deref()
        }
    }

    /// Implemented only by `#[derive(MustVerifyEmail)]`, which registers the user type with the
    /// session guard.
    pub trait DerivedMustVerifyEmail {}

    /// The email verification field types `#[derive(MustVerifyEmail)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a `MustVerifyEmail` verification field",
        label = "expected an `Option` of `Timestamp`, `civil::DateTime`, or `Zoned`, or a `bool`"
    )]
    pub trait EmailVerifiedField {
        fn verified(&self) -> bool;
    }

    impl EmailVerifiedField for bool {
        fn verified(&self) -> bool {
            *self
        }
    }

    impl EmailVerifiedField for Option<crate::time::Timestamp> {
        fn verified(&self) -> bool {
            self.is_some()
        }
    }

    impl EmailVerifiedField for Option<crate::time::civil::DateTime> {
        fn verified(&self) -> bool {
            self.is_some()
        }
    }

    impl EmailVerifiedField for Option<crate::time::Zoned> {
        fn verified(&self) -> bool {
            self.is_some()
        }
    }
}

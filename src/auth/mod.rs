//! Authentication: logging users in and out with the session.
//!
//! Your application tells Laravel Omega how to find its users by implementing [`UserProvider`] for
//! a service, such as a `Users` repository, and [`Authenticatable`] for its user type. Register a
//! guard for them in `src/app.rs`:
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
//! # pub async fn login() {}
//! # pub async fn dashboard() {}
//! # }
//! # use app::*;
//! laravel::Application::configure().with_auth(|guards, _| {
//!     guards
//!         .session::<Users>("web")
//!         .redirect_guests_to(login)
//!         .redirect_users_to(dashboard);
//! });
//! ```
//!
//! Then take [`Auth`] as a handler argument to log users in and out, and protect routes with the
//! [`Authenticate`] middleware.
//!
//! To authenticate requests by something other than the session, such as an API key, implement
//! [`RequestGuard`] and protect routes with [`Authenticate::via`].

mod guard;
mod middleware;

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use self::guard::{Auth, Authenticated};
pub(crate) use self::guard::{AuthCache, RequestUser};
pub use self::middleware::{Authenticate, AuthenticateVia, RedirectIfAuthenticated};
use crate::container::Services;
use crate::error::Result;
use crate::hash::PasswordHash;
use crate::http::Request;
use crate::routing::{HandlerId, RouteHandler};

/// The session key of the page a guest tried to visit before logging in.
pub(crate) const INTENDED: &str = "url.intended";

/// A user that can log in.
///
/// ```
/// use laravel::auth::Authenticatable;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<String>,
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
///         self.password.as_ref()
///     }
///
///     fn remember_token(&self) -> Option<&str> {
///         self.remember_token.as_deref()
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
/// `users` table, and register a guard for it with
/// [`Guards::session`]. The container resolves the service when a request first uses the guard.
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

    /// The user with this ID, which the session or a remember cookie holds.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up, such as when the database is down. A missing user
    /// is `Ok(None)`.
    fn find(&self, id: &<Self::User as Authenticatable>::Id)
    -> impl Future<Output = Result<Option<Self::User>>> + Send;

    /// The user who logs in as `login`, such as by their email address.
    ///
    /// Add the conditions a user must meet to log in here, such as an active account or the
    /// current tenant, so a user who doesn't meet them isn't found.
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

/// The application's guards, which [`with_auth`](crate::foundation::ApplicationBuilder::with_auth)
/// registers.
///
/// Each guard authenticates one user type, so [`Auth<User>`](Auth) finds its guard by the type.
/// The first guard is the default guard, which [`Authenticate`] and [`RedirectIfAuthenticated`]
/// check.
#[derive(Default)]
pub struct Guards {
    entries: Vec<Entry>,
}

/// Resolves a guard's provider from the container.
pub(crate) type ResolveProvider<U> = fn(Services) -> BoxFuture<'static, Result<Arc<dyn Provider<U>>>>;

struct Entry {
    name: String,
    user: TypeId,
    user_type: &'static str,
    redirects: Redirects,
    build: fn(&str, Redirects) -> Arc<dyn ErasedGuard>,
}

/// Where a guard's middleware send users, set on [`SessionGuard`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Redirects {
    pub(crate) guests: Option<HandlerId>,
    pub(crate) users: Option<HandlerId>,
}

impl Guards {
    /// Register a guard that keeps users logged in with the session, and remembers them with a
    /// cookie, for the users a provider finds.
    ///
    /// The name keeps this guard's session values and cookies apart from other guards'. The
    /// remember cookie is `remember_{name}`.
    ///
    /// # Panics
    ///
    /// Panics when another guard has the same name or authenticates the same user type.
    #[track_caller]
    pub fn session<P: UserProvider>(&mut self, name: &str) -> SessionGuard<'_> {
        let user = TypeId::of::<P::User>();
        let user_type = type_name::<P::User>();

        if self.entries.iter().any(|entry| entry.name == name) {
            panic!("a guard named `{name}` is already registered");
        }
        if self.entries.iter().any(|entry| entry.user == user) {
            panic!("a guard for `{user_type}` is already registered: each user type has one guard");
        }

        self.entries.push(Entry {
            name: name.to_owned(),
            user,
            user_type,
            redirects: Redirects::default(),
            build: build::<P>,
        });

        let entry = self.entries.last_mut().expect("the guard was just pushed");
        SessionGuard(&mut entry.redirects)
    }

    pub(crate) fn finish(self) -> Registry {
        let mut registry = Registry::default();

        for entry in self.entries {
            registry.default.get_or_insert(entry.user);
            registry
                .guards
                .insert(entry.user, (entry.build)(&entry.name, entry.redirects));
        }

        registry
    }
}

impl fmt::Debug for Guards {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|entry| (&entry.name, entry.user_type)))
            .finish()
    }
}

/// A session guard's options, from [`Guards::session`].
#[derive(Debug)]
pub struct SessionGuard<'a>(&'a mut Redirects);

impl SessionGuard<'_> {
    /// The route that [`Authenticate`] sends guests to, usually the login page. Without it, guests
    /// get a `401`.
    pub fn redirect_guests_to<H: RouteHandler<T>, T>(&mut self, handler: H) -> &mut Self {
        self.0.guests = Some(HandlerId::of(handler));
        self
    }

    /// The route that [`RedirectIfAuthenticated`] sends logged-in users to, usually their
    /// dashboard. Without it, they go to the home page.
    pub fn redirect_users_to<H: RouteHandler<T>, T>(&mut self, handler: H) -> &mut Self {
        self.0.users = Some(HandlerId::of(handler));
        self
    }
}

/// The registered guards, by user type, as the container holds them. The first is the default.
#[derive(Default)]
pub(crate) struct Registry {
    guards: HashMap<TypeId, Arc<dyn ErasedGuard>>,
    default: Option<TypeId>,
}

/// The session key under which a guard stores its logged-in user.
pub(crate) fn session_key(guard: &str) -> String {
    format!("_auth.{guard}")
}

/// The session key of a guard's logged-in user ID, under its session key.
pub(crate) fn user_id_key(session_key: &str) -> String {
    format!("{session_key}.id")
}

impl Registry {
    /// The session key of the default guard's user ID, which the `database` session store
    /// records as the session's `user_id`.
    pub(crate) fn default_user_key(&self) -> Option<String> {
        let guard = self.guards.get(&self.default?)?;

        Some(user_id_key(guard.session_key()))
    }

    fn find<U: Authenticatable>(&self) -> Option<Arc<guard::Definition<U>>> {
        let guard = Arc::clone(self.guards.get(&TypeId::of::<U>())?);

        (guard as Arc<dyn Any + Send + Sync>).downcast().ok()
    }

    fn definition<U: Authenticatable>(&self) -> Result<Arc<guard::Definition<U>>> {
        self.find().ok_or_else(|| {
            let user = type_name::<U>();
            crate::abort_with(
                500,
                format!("no guard authenticates `{user}`: register one with `with_auth`, as in `guards.session::<Users>(\"web\")`"),
            )
        })
    }

    fn default_guard(&self) -> Result<&Arc<dyn ErasedGuard>> {
        self.default
            .and_then(|user| self.guards.get(&user))
            .ok_or_else(|| crate::abort_with(500, "there's no guard: register one with `with_auth`"))
    }
}

/// A guard, without its user type, for the middleware. [`Auth`] downcasts it to its definition.
pub(crate) trait ErasedGuard: Any + Send + Sync {
    /// Whether the request's user is logged in, after logging them in from a remember cookie.
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>>;

    fn redirects(&self) -> Redirects;

    /// The session key under which the guard stores its logged-in user.
    fn session_key(&self) -> &str;
}

fn build<P: UserProvider>(name: &str, redirects: Redirects) -> Arc<dyn ErasedGuard> {
    Arc::new(guard::Definition::<P::User>::new(name, redirects, provider::<P>))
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
}

/// A login, from [`Auth::login`]. Await it to log the user in.
#[must_use = "a login does nothing unless awaited"]
pub struct PendingLogin<'a, U: Authenticatable> {
    auth: &'a Auth<U>,
    user: &'a U,
    remember: bool,
}

impl<U: Authenticatable> fmt::Debug for PendingLogin<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingLogin<'_, U> {
    /// Also remember the user with a cookie, so they stay logged in after the session ends.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingLogin<'a, U> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.auth.log_in(self.user, self.remember))
    }
}

/// A login attempt, from [`Auth::attempt`]. Await it to check the credentials and log the user in.
#[must_use = "a login attempt does nothing unless awaited"]
pub struct PendingAttempt<'a, U: Authenticatable> {
    auth: &'a Auth<U>,
    login: &'a str,
    password: &'a crate::hash::Password,
    remember: bool,
}

impl<U: Authenticatable> fmt::Debug for PendingAttempt<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAttempt")
            .field("login", &self.login)
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingAttempt<'_, U> {
    /// Also remember the user with a cookie, so they stay logged in after the session ends.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingAttempt<'a, U> {
    type Output = Result<U>;
    type IntoFuture = BoxFuture<'a, Result<U>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.auth.attempt_login(self.login, self.password, self.remember))
    }
}

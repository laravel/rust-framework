use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::FromRequestParts;
use futures_util::future::BoxFuture;
use http::request::Parts;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::events::{Failed, Lockout, Login, Logout, OtherDeviceLogout, PasswordUpdated, TwoFactorChallenged};
use super::two_factor::CredentialsOf;
use super::{Ability, Authenticatable, CHALLENGE_KEY, ErasedGuard, Provider, Registry, ResolveProvider, SESSION_KEY};
use crate::cookie::{Cookie, EncryptCookies, QueuedCookies, Removal};
use crate::crypt::{Encrypter, hmac};
use crate::error::{Error, Result};
use crate::event::dispatch;
use crate::hash::{self, MAX_PASSWORD_BYTES, Password, PasswordHash};
use crate::http::Request;
use crate::rate_limit::{self, Limit};
use crate::session::Session;
use crate::str::try_random;
use crate::type_map::TypeMap;
use crate::validation::InvalidInput;

/// The length of the remember tokens that guards generate.
const TOKEN_LENGTH: usize = 60;

/// The message a failed [`Auth::attempt`] gives the user type's login field.
const FAILED: &str = "These credentials do not match our records.";

/// The session guard's remember cookie.
const COOKIE: &str = "remember_web";

/// How many failed logins [`Auth::validate`] allows for each login and IP address.
const LOGIN_LIMIT: Limit = Limit::per_minute(5);

/// The message a wrong password gives its field, when the user confirms it.
const INCORRECT_PASSWORD: &str = "The provided password is incorrect.";

/// How long a user has to enter their two-factor code after their password, in seconds.
const CHALLENGE_SECONDS: i64 = 10 * 60;

/// The session guard's provider, for its user type, and whether a user has verified their email,
/// when the type derives `MustVerifyEmail`.
pub(crate) struct Definition<U: Authenticatable> {
    pub(super) provider: ResolveProvider<U>,
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the `unique` rule reads it")
    )]
    id_column: &'static str,
    verified: Option<fn(&dyn std::any::Any) -> bool>,
    /// A user's two-factor credentials, when the type derives `TwoFactorAuthenticatable`.
    two_factor: Option<CredentialsOf>,
}

impl<U: Authenticatable> Definition<U> {
    pub(crate) fn new(
        provider: ResolveProvider<U>,
        id_column: &'static str,
        verified: Option<fn(&dyn std::any::Any) -> bool>,
        two_factor: Option<CredentialsOf>,
    ) -> Self {
        Self {
            provider,
            id_column,
            verified,
            two_factor,
        }
    }
}

impl<U: Authenticatable> ErasedGuard for Definition<U> {
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.check().await })
    }

    fn user_type(&self) -> &'static str {
        std::any::type_name::<U>()
    }

    fn verifies_emails(&self) -> bool {
        self.verified.is_some()
    }

    fn challenges(&self) -> bool {
        self.two_factor.is_some()
    }

    fn id_column(&self) -> &'static str {
        self.id_column
    }

    fn user_id<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<serde_json::Value>>> {
        Box::pin(async move {
            let id = Auth::<U>::of(request.parts()).await?.id().await?;

            Ok(id.map(serde_json::to_value).transpose()?)
        })
    }

    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.check_password(password).await })
    }

    fn email_verified<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let user = Auth::<U>::of(request.parts()).await?.user().await?;

            Ok(user.map(|user| self.verified.is_none_or(|verified| verified(&user))))
        })
    }
}

/// A user that something other than the session already authenticated for this request: a
/// [`RequestGuard`](super::RequestGuard) that [`Authenticate::via`](super::Authenticate::via) ran, or
/// [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as).
#[derive(Clone)]
pub(crate) struct RequestUser<U>(pub(crate) U);

/// The [`RequestUser`] without its type, for code that doesn't know the user type, such as
/// [`Throttle`](crate::http::middleware::Throttle) and the `current_password` validation rule.
#[derive(Clone)]
pub(crate) struct ErasedRequestUser {
    pub(crate) user_type: &'static str,
    pub(crate) id: serde_json::Value,
    pub(crate) password: Option<PasswordHash>,
}

impl<U: Authenticatable> RequestUser<U> {
    pub(crate) fn insert(extensions: &mut http::Extensions, user: U) {
        if let Ok(id) = serde_json::to_value(user.auth_id()) {
            extensions.insert(ErasedRequestUser {
                user_type: std::any::type_name::<U>(),
                id,
                password: user.auth_password().cloned(),
            });
        }
        extensions.insert(Self(user));
    }
}

/// The request's [`Auth`]s, one for each user type, so extractors, middleware and
/// [`Request::user`] share them. Every request gets one before its middleware run.
#[derive(Clone, Default)]
pub(crate) struct AuthCache(Arc<Mutex<TypeMap>>);

impl AuthCache {
    fn lock(&self) -> MutexGuard<'_, TypeMap> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forget the `Auth` for `U`, so the next one sees a user that a request guard found.
    pub(crate) fn forget<U: Authenticatable>(&self) {
        let removed = self.lock().remove::<Auth<U>>();
        // Drop the `Auth` after the lock, since it can hold the last copy of a loaded user...
        drop(removed);
    }
}

/// The current request's authentication, for users of type `U`. Clones share it.
///
/// Take it as a handler or middleware argument, on routes in the `web` group:
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::{Authenticatable, UserProvider};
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
/// use laravel::auth::Auth;
///
/// async fn home(auth: Auth<User>) -> laravel::Result<String> {
///     Ok(match auth.user().await? {
///         Some(user) => format!("Hello, {}!", user.name),
///         None => "Hello, guest!".to_owned(),
///     })
/// }
/// ```
///
/// A handler that only logged-in users reach can take [`Authenticated`] instead.
///
/// It loads the user once per request, from the session or else from a remember cookie. A session
/// or remember cookie made before the user's password changed doesn't log them in, so changing a
/// password logs the user out everywhere else.
///
/// On a route that [`Authenticate::via`](super::Authenticate::via) protects, the user is the one
/// that route's [`RequestGuard`](super::RequestGuard) authenticated. When `U` isn't the session guard's user
/// type, the methods that use the session, such as `login` and `logout`, fail there.
pub struct Auth<U: Authenticatable>(Arc<State<U>>);

struct State<U: Authenticatable> {
    session: Option<Stateful<U>>,
    current: Mutex<Current<U>>,
}

/// The session guard's parts, which only `Auth`s for the session guard's user type, on a route with a
/// session, have.
struct Stateful<U: Authenticatable> {
    provider: Arc<dyn Provider<U>>,
    session: Session,
    encrypter: Encrypter,
    cookies: Option<QueuedCookies>,
    remembered: Option<Remembered<U::Id>>,
    /// The client's IP address, which failed logins are counted by.
    ip: Option<std::net::IpAddr>,
    /// A user's two-factor credentials, when the type derives `TwoFactorAuthenticatable`.
    two_factor: Option<CredentialsOf>,
}

/// What a request knows about its user. A user's remember token is kept once this request knows
/// it, so a new remember cookie can reuse it.
struct Current<U> {
    user: Loaded<U>,
    remember_token: Option<String>,
}

/// Whether the request has loaded its user yet. Holding the user in an `Arc` lets `Auth` clone it
/// after releasing the lock.
#[derive(Clone)]
enum Loaded<U> {
    NotYet,
    Guest,
    User(Arc<U>),
}

impl<U> Loaded<U> {
    fn of(user: Option<U>) -> Self {
        user.map_or(Self::Guest, |user| Self::User(Arc::new(user)))
    }
}

/// Whether a remember cookie logged the request's user in, because their session had ended.
#[derive(Clone, Copy)]
enum Recalled {
    Yes,
    No,
}

/// The session's record of a logged-in user.
#[derive(Serialize, Deserialize)]
struct Stored<Id> {
    id: Id,
    fingerprint: String,
}

/// The session's record of a user who entered their password and has yet to enter a two-factor
/// code.
#[derive(Serialize, Deserialize)]
struct Challenge<Id> {
    id: Id,
    fingerprint: String,
    remember: bool,
    /// When the challenge ends, in seconds since the Unix epoch.
    expires_at: i64,
}

/// A remember cookie's value.
#[derive(Serialize, Deserialize)]
struct Remembered<Id> {
    id: Id,
    token: String,
    fingerprint: String,
}

impl<U: Authenticatable> Clone for Auth<U> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<U: Authenticatable> fmt::Debug for Auth<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth").finish_non_exhaustive()
    }
}

impl<U: Authenticatable, S: Send + Sync> FromRequestParts<S> for Auth<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        Self::of(parts).await
    }
}

/// The logged-in user, for handlers that only logged-in users should reach. It derefs to the user.
///
/// A guest gets what [`Authenticate`](super::Authenticate) gives them: a redirect to the
/// [login page](macro@super::page), which remembers the page for
/// [`Redirect::intended`](crate::http::Redirect::intended), or a `401` for a request that expects
/// JSON or an application without a login page. It rejects a guest with a [`laravel::Error`](Error)
/// that renders as that response, so an extractor of your own can build on it with `?`.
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
/// use laravel::auth::Authenticated;
///
/// async fn dashboard(user: Authenticated<User>) -> String {
///     format!("Hello, {}!", user.name)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Authenticated<U>(pub U);

impl<U> Deref for Authenticated<U> {
    type Target = U;

    fn deref(&self) -> &U {
        &self.0
    }
}

impl<U: Authenticatable, S: Send + Sync> FromRequestParts<S> for Authenticated<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        if let Some(user) = Auth::<U>::of(parts).await?.user().await? {
            return Ok(Self(user));
        }

        Err(super::unauthenticated())
    }
}

impl<U: Authenticatable> Auth<U> {
    /// The request's `Auth`, which the first extractor, middleware or [`Request::user`] call to
    /// need it creates.
    pub(crate) async fn of(parts: &Parts) -> Result<Self> {
        let cache = parts.extensions.get::<AuthCache>();
        if let Some(auth) = cache.and_then(|cache| cache.lock().get::<Self>().cloned()) {
            return Ok(auth);
        }

        let auth = Self::create(parts).await?;
        let Some(cache) = cache else {
            return Ok(auth);
        };

        let mut cached = cache.lock();
        if let Some(existing) = cached.get::<Self>() {
            return Ok(existing.clone());
        }
        cached.insert(auth.clone());

        Ok(auth)
    }

    async fn create(parts: &Parts) -> Result<Self> {
        let Parts {
            extensions, headers, ..
        } = parts;

        let services = super::services(extensions)?.clone();
        let registry = services.resolve::<Registry>().await?;
        let preset = extensions.get::<RequestUser<U>>().map(|user| user.0.clone());

        let session = match (&preset, registry.find::<U>(), extensions.get::<Session>()) {
            (Some(_), None, _) | (Some(_), _, None) => None,
            (_, definition, session) => {
                let definition = definition.map_or_else(|| registry.definition::<U>(), Ok)?;
                let session = session.cloned().ok_or_else(|| {
                    crate::error::fail(
                        "can't authenticate the user: this route has no request guard and no session; add \
                         `Authenticate::via::<G>()` to the route, or move it to the `web` group",
                    )
                })?;
                let encrypter = crate::crypt::of_request(extensions)?.clone();
                let provider = (definition.provider)(services).await?;
                let remembered = extensions
                    .get::<EncryptCookies>()
                    .filter(|cookies| cookies.encrypts(COOKIE))
                    .and_then(|_| crate::cookie::parse(headers).find(|cookie| cookie.name() == COOKIE))
                    .and_then(|cookie| serde_json::from_str(cookie.value()).ok());

                Some(Stateful {
                    provider,
                    session,
                    encrypter,
                    cookies: extensions.get::<QueuedCookies>().cloned(),
                    remembered,
                    ip: crate::http::request::client_ip(extensions),
                    two_factor: definition.two_factor,
                })
            }
        };

        Ok(Self(Arc::new(State {
            session,
            current: Mutex::new(Current {
                user: preset.map_or(Loaded::NotYet, |user| Loaded::User(Arc::new(user))),
                remember_token: None,
            }),
        })))
    }

    /// The logged-in user, or `None` for a guest.
    ///
    /// # Errors
    ///
    /// Fails when the [`UserProvider`](super::UserProvider) fails, or when the session can't be
    /// regenerated after a remember cookie logs the user in, or invalidated after a password change
    /// logs them out.
    pub async fn user(&self) -> Result<Option<U>> {
        // Clone the user after the lock, since the user type's `Clone` is application code...
        let loaded = self.current().user.clone();
        match loaded {
            Loaded::NotYet => {}
            Loaded::Guest => return Ok(None),
            Loaded::User(user) => return Ok(Some(U::clone(&user))),
        }

        let user = self.load().await?;
        self.set_user(Loaded::of(user.clone().map(|(user, _)| user)));

        match user {
            Some((user, Recalled::Yes)) => {
                dispatch(Login {
                    user: user.clone(),
                    remember: true,
                })
                .await?;
                Ok(Some(user))
            }
            Some((user, Recalled::No)) => Ok(Some(user)),
            None => Ok(None),
        }
    }

    /// The logged-in user's ID, or `None` for a guest.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn id(&self) -> Result<Option<U::Id>> {
        Ok(self.user().await?.map(|user| user.auth_id()))
    }

    /// Whether a user is logged in.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn check(&self) -> Result<bool> {
        Ok(self.user().await?.is_some())
    }

    /// Whether the policy method allows the logged-in user the action, as
    /// [`Authorizable::can`](super::Authorizable::can) does. A guest is denied unless the method
    /// takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does, or when the method fails.
    pub async fn can<Args: Send, M>(&self, ability: impl Ability<U, Args, M>, args: Args) -> Result<bool> {
        Ok(ability.check(self.user().await?.as_ref(), args).await?.allowed())
    }

    /// `Ok` when the policy method allows the logged-in user the action, or else the HTTP error
    /// for the denial, as [`Authorizable::authorize`](super::Authorizable::authorize) does. A guest
    /// gets a `403` unless the method takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// The denial's HTTP error, or the error of [`user`](Self::user) or the method.
    pub async fn authorize<Args: Send, M>(&self, ability: impl Ability<U, Args, M>, args: Args) -> Result<()> {
        ability.check(self.user().await?.as_ref(), args).await?.authorize()
    }

    /// The user who logs in as `login` with this password, without logging them in. `None` when
    /// the provider doesn't find the user, the user has no password, or the password doesn't
    /// match, after dispatching [`Failed`](super::events::Failed).
    ///
    /// A failure takes as long whether or not the user exists. When the user's hash
    /// [needs rehashing](crate::hash::needs_rehash), it's replaced, and the user is found again
    /// with the new hash.
    ///
    /// It allows 5 failures a minute for each login and IP address, counted in the default cache
    /// store. A match clears the count. Over the limit, it dispatches
    /// [`Lockout`](super::events::Lockout) and fails without checking the password.
    ///
    /// Use it to decide yourself what a failed login does. [`attempt`](Self::attempt) also logs
    /// the user in.
    ///
    /// # Errors
    ///
    /// Over the limit, fails like a failed validation with a `429` status, and "Too many login
    /// attempts. Please try again in 42 seconds." on the user type's
    /// [`LOGIN_FIELD`](Authenticatable::LOGIN_FIELD).
    /// Fails when the provider, the cache, or a listener fails, or the new hash can't be made or
    /// stored. Fails with a `500` when the request has no session guard for `U`, such as on a route
    /// without a session or one whose user came from a [`RequestGuard`](super::RequestGuard).
    pub async fn validate(&self, login: &str, password: &Password) -> Result<Option<U>> {
        let state = self.stateful("validate")?;
        let key = login_key(login, state.ip);
        if let Err(limited) = rate_limit::check(&key, LOGIN_LIMIT).await? {
            dispatch(Lockout {
                login: login.to_owned(),
                ip: state.ip,
            })
            .await?;
            let seconds = limited.retry_after().as_secs().max(1);
            let message = format!("Too many login attempts. Please try again in {seconds} seconds.");

            return Err(Error::new(429, InvalidInput::new().with(U::LOGIN_FIELD, message)));
        }

        let provider = &state.provider;
        let user = provider.find_for_login(login).await?;
        let matches = hash::check_login(password.as_str(), user.as_ref().and_then(U::auth_password)).await;
        let user = match user {
            Some(user) if matches => user,
            user => {
                rate_limit::hit(&key, LOGIN_LIMIT).await?;
                dispatch(Failed {
                    login: login.to_owned(),
                    user,
                })
                .await?;

                return Ok(None);
            }
        };
        rate_limit::clear(&key, LOGIN_LIMIT).await?;

        if user.auth_password().is_some_and(hash::needs_rehash) && password.as_str().len() <= MAX_PASSWORD_BYTES {
            let rehashed = hash::make(password).await?;
            provider.update_password(&user, &rehashed).await?;

            return provider.find(&user.auth_id()).await;
        }

        Ok(Some(user))
    }

    /// Log a user in: give the session a new ID, against session fixation, and store the user in
    /// it. Add [`remember`](PendingLogin::remember) to keep them logged in with a cookie, too.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, user: U) -> laravel::Result<()> {
    /// auth.login(&user).remember(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the session can't be regenerated, or a remember token can't be stored. A
    /// remember cookie needs the `EncryptCookies` middleware, as in the `web` group. Fails with a
    /// `500` when the request has no session guard for `U`, as [`validate`](Self::validate) does.
    pub fn login<'a>(&'a self, user: &'a U) -> PendingLogin<'a, U> {
        PendingLogin {
            auth: self,
            user,
            remember: false,
        }
    }

    /// Log in the user who logs in as `login` with this password, as [`validate`](Self::validate)
    /// finds them, and return them. Add [`remember`](PendingAttempt::remember) to keep them logged
    /// in with a cookie, too.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.attempt("taylor@example.com", &password).remember(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When no user matches, fails like a failed validation, with "These credentials do not match
    /// our records." on the user type's [`LOGIN_FIELD`](Authenticatable::LOGIN_FIELD), such as
    /// `email`. A browser form goes back with the error and its input, and a JSON client gets a
    /// `422`. Otherwise, fails as [`validate`](Self::validate) and
    /// [`login`](Self::login) do.
    pub fn attempt<'a>(&'a self, login: &'a str, password: &'a Password) -> PendingAttempt<'a, U> {
        PendingAttempt {
            auth: self,
            login,
            password,
            remember: false,
        }
    }

    /// Log the user out: forget their remember cookie and give them a new remember token, which
    /// logs out their remember cookies on other devices too, then remove the session's data and
    /// give it a new ID and CSRF token. Dispatches [`Logout`](super::events::Logout) when a user
    /// was logged in.
    ///
    /// # Errors
    ///
    /// Fails when the provider can't store the new remember token, the session can't be
    /// invalidated, or a listener fails. Fails with a `500` when the request has no session guard
    /// for `U`, as [`validate`](Self::validate) does.
    pub async fn logout(&self) -> Result<()> {
        let state = self.stateful("logout")?;

        let user = self.user().await?;
        if let Some(user) = &user {
            state
                .provider
                .update_remember_token(user, &try_random(TOKEN_LENGTH)?)
                .await?;
        }

        self.forget_remember_cookie(state);
        state.session.invalidate()?;
        let replaced = std::mem::replace(
            &mut *self.current(),
            Current {
                user: Loaded::Guest,
                remember_token: None,
            },
        );
        // Drop the logged-out user after the lock, since the user type's `Drop` is application code...
        drop(replaced);

        if let Some(user) = user {
            dispatch(Logout { user }).await?;
        }

        Ok(())
    }

    /// Whether the password matches the logged-in user's, such as a "current password" field's.
    /// `false` for a guest or a user without a password.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn check_password(&self, password: &Password) -> Result<bool> {
        let Some(hash) = self.user().await?.and_then(|user| user.auth_password().cloned()) else {
            return Ok(false);
        };

        Ok(hash::check(password, &hash).await)
    }

    /// Hash and store a new password for the logged-in user, through the provider. Sessions and
    /// remember cookies on the user's other devices stop working, and this one carries on with a
    /// new session ID. With the `database` and `memory` session drivers, the user's other stored
    /// sessions are deleted too. With other drivers, they last until they expire.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, current: laravel::hash::Password, new: laravel::hash::Password) -> laravel::Result<()> {
    /// if !auth.check_password(&current).await? {
    ///     laravel::validation::invalid!(current_password => "The password is incorrect.");
    /// }
    ///
    /// auth.update_password(&new).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// Dispatches [`PasswordUpdated`](super::events::PasswordUpdated).
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. Fails when the password
    /// can't be hashed, such as one over [`MAX_PASSWORD_BYTES`], or the provider or a listener
    /// fails. Fails with a `500` when the request has no session guard for `U`, as
    /// [`validate`](Self::validate) does.
    pub async fn update_password(&self, password: &Password) -> Result<()> {
        if let Some(user) = self.store_password("update_password", password).await? {
            dispatch(PasswordUpdated { user }).await?;
        }

        Ok(())
    }

    /// Log the user out on their other devices, and keep this one logged in, by hashing their
    /// current password again. Every other session and remember cookie stops working, as after
    /// [`update_password`](Self::update_password). Dispatches
    /// [`OtherDeviceLogout`](super::events::OtherDeviceLogout).
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.logout_other_devices(&password).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When the password isn't the user's, fails like a failed validation, with "The provided
    /// password is incorrect." on the `password` field, and changes nothing. Otherwise, fails as
    /// [`update_password`](Self::update_password) does.
    pub async fn logout_other_devices(&self, password: &Password) -> Result<()> {
        if self.user().await?.is_none() {
            return Err(super::unauthenticated());
        }
        if !self.check_password(password).await? {
            return Err(InvalidInput::new().with("password", INCORRECT_PASSWORD).into());
        }

        if let Some(user) = self.store_password("logout_other_devices", password).await? {
            dispatch(OtherDeviceLogout { user }).await?;
        }

        Ok(())
    }

    /// Record that the logged-in user just entered their password, so
    /// [`RequirePassword`](super::RequirePassword) lets them through for the next three hours, or
    /// the time it was given. Logging in again forgets the confirmation.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.confirm_password(&password).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. When the password isn't
    /// the user's, fails like a failed validation, with "The provided password is incorrect." on
    /// the `password` field. Fails with a `500` when the request has no session guard for `U`, as
    /// [`validate`](Self::validate) does.
    pub async fn confirm_password(&self, password: &Password) -> Result<()> {
        let state = self.stateful("confirm_password")?;
        if self.user().await?.is_none() {
            return Err(super::unauthenticated());
        }
        if !self.check_password(password).await? {
            return Err(InvalidInput::new().with("password", INCORRECT_PASSWORD).into());
        }

        state
            .session
            .put(super::PASSWORD_CONFIRMED_AT, crate::now().timestamp().as_second());

        Ok(())
    }

    /// Hash and store a new password for the logged-in user, and carry on in this session with the
    /// new fingerprint. The user, as the provider finds them now, or `None` when it no longer does,
    /// which logs them out.
    async fn store_password(&self, method: &str, password: &Password) -> Result<Option<U>> {
        let state = self.stateful(method)?;
        let Some(user) = self.user().await? else {
            return Err(super::unauthenticated());
        };
        let hash = hash::make(password).await?;
        state.provider.update_password(&user, &hash).await?;

        self.refresh(state, &user).await
    }

    /// Find the user again after a change to their credentials, and store them in a session with a
    /// new ID and fingerprint, which logs out their other sessions and remember cookies. A user the
    /// provider no longer finds is logged out, and gets `None`.
    async fn refresh(&self, state: &Stateful<U>, user: &U) -> Result<Option<U>> {
        let Some(user) = state.provider.find(&user.auth_id()).await? else {
            self.logout().await?;
            return Ok(None);
        };

        self.start_session(state, &user)?;
        state
            .session
            .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
        if let Some(token) = self.remember_token(state, &user) {
            self.queue_remember_cookie(state, &user, token)?;
        }
        self.set_user(Loaded::User(Arc::new(user.clone())));

        Ok(Some(user))
    }

    /// Log the user in, or, when they have two-factor authentication, store the half-finished
    /// login in the session and fail with `TwoFactorRequired`.
    async fn log_in(&self, user: &U, remember: bool) -> Result<()> {
        let state = self.stateful("login")?;
        if state.two_factor.is_some_and(|credentials| credentials(user).is_some()) {
            return self.challenge(state, user, remember).await;
        }

        self.complete_login(state, user, remember).await
    }

    /// Store a challenge for the user in a session with a new ID, which logs out whoever was
    /// logged in, then dispatch `TwoFactorChallenged` and fail with `TwoFactorRequired`.
    async fn challenge(&self, state: &Stateful<U>, user: &U, remember: bool) -> Result<()> {
        state.session.regenerate()?;
        state.session.forget(SESSION_KEY);
        state.session.put(
            CHALLENGE_KEY,
            Challenge {
                id: user.auth_id(),
                fingerprint: fingerprint(state, user),
                remember,
                expires_at: unix_seconds() + CHALLENGE_SECONDS,
            },
        );
        self.set_user(Loaded::Guest);

        dispatch(TwoFactorChallenged { user: user.clone() }).await?;

        Err(super::two_factor::required())
    }

    /// The user of the session's live two-factor challenge, and whether to remember them. A
    /// challenge that expired, or whose user changed their password or turned off two-factor
    /// authentication since, is removed.
    pub(super) async fn challenged(&self) -> Result<Option<(U, bool)>> {
        let state = self.stateful("challenge")?;
        let Some(challenge) = state.session.get::<Challenge<U::Id>>(CHALLENGE_KEY) else {
            return Ok(None);
        };

        let user = if challenge.expires_at > unix_seconds() {
            state.provider.find(&challenge.id).await?
        } else {
            None
        };
        let user = user.filter(|user| {
            state.two_factor.is_some_and(|credentials| credentials(user).is_some())
                && fingerprint_matches(state, user, &challenge.fingerprint)
        });
        if user.is_none() {
            state.session.forget(CHALLENGE_KEY);
        }

        Ok(user.map(|user| (user, challenge.remember)))
    }

    /// Log in the user who passed the two-factor challenge.
    pub(super) async fn finish_challenge(&self, user: &U, remember: bool) -> Result<()> {
        let state = self.stateful("challenge")?;

        self.complete_login(state, user, remember).await
    }

    /// Find the logged-in user again after a change to their two-factor credentials, as
    /// [`refresh`](Self::refresh) does.
    pub(super) async fn refreshed(&self, method: &str, user: &U) -> Result<Option<U>> {
        self.refresh(self.stateful(method)?, user).await
    }

    async fn complete_login(&self, state: &Stateful<U>, user: &U, remember: bool) -> Result<()> {
        self.start_session(state, user)?;
        state.session.forget(CHALLENGE_KEY);
        state.session.forget(super::PASSWORD_CONFIRMED_AT);

        if remember {
            let token = match user.remember_token().filter(|token| !token.is_empty()) {
                Some(token) => token.to_owned(),
                None => {
                    let token = try_random(TOKEN_LENGTH)?;
                    state.provider.update_remember_token(user, &token).await?;
                    token
                }
            };

            self.queue_remember_cookie(state, user, token)?;
        }

        self.set_user(Loaded::User(Arc::new(user.clone())));

        dispatch(Login {
            user: user.clone(),
            remember,
        })
        .await
    }

    async fn attempt_login(&self, login: &str, password: &Password, remember: bool) -> Result<U> {
        let Some(user) = self.validate(login, password).await? else {
            return Err(InvalidInput::new().with(U::LOGIN_FIELD, FAILED).into());
        };

        self.log_in(&user, remember).await?;

        Ok(user)
    }

    /// The user from the session, or else from the remember cookie, and which one. A session or
    /// cookie whose password fingerprint is stale logs nobody in, and is removed.
    async fn load(&self) -> Result<Option<(U, Recalled)>> {
        let Some(state) = &self.0.session else {
            return Ok(None);
        };

        if let Some(stored) = state.session.get::<Stored<U::Id>>(SESSION_KEY) {
            let user = state.provider.find(&stored.id).await?;

            if let Some(user) = user.filter(|user| fingerprint_matches(state, user, &stored.fingerprint)) {
                return Ok(Some((user, Recalled::No)));
            }

            state.session.invalidate()?;
            self.forget_remember_cookie(state);
            return Ok(None);
        }

        let Some(remembered) = &state.remembered else {
            return Ok(None);
        };

        let user = state.provider.find(&remembered.id).await?.filter(|user| {
            user.remember_token()
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(remembered.token.as_bytes())))
                && fingerprint_matches(state, user, &remembered.fingerprint)
        });

        match user {
            Some(user) => {
                self.start_session(state, &user)?;
                self.current().remember_token = Some(remembered.token.clone());
                Ok(Some((user, Recalled::Yes)))
            }
            None => {
                self.forget_remember_cookie(state);
                Ok(None)
            }
        }
    }

    fn start_session(&self, state: &Stateful<U>, user: &U) -> Result<()> {
        state.session.regenerate()?;
        state.session.put(
            SESSION_KEY,
            Stored {
                id: user.auth_id(),
                fingerprint: fingerprint(state, user),
            },
        );

        Ok(())
    }

    /// The remember token to reuse for a new remember cookie: one this request set or logged in
    /// with, or the one in a remember cookie the browser sent for this user.
    fn remember_token(&self, state: &Stateful<U>, user: &U) -> Option<String> {
        if let Some(token) = self.current().remember_token.clone() {
            return Some(token);
        }

        state
            .remembered
            .as_ref()
            .filter(|remembered| remembered.id == user.auth_id() && user.remember_token() == Some(&remembered.token))
            .map(|remembered| remembered.token.clone())
    }

    fn queue_remember_cookie(&self, state: &Stateful<U>, user: &U, token: String) -> Result<()> {
        let cookies = state.cookies.as_ref().ok_or_else(|| {
            crate::error::fail("remember cookies need the EncryptCookies middleware, as in the `web` group")
        })?;

        let value = serde_json::to_string(&Remembered {
            id: user.auth_id(),
            token: token.clone(),
            fingerprint: fingerprint(state, user),
        })?;
        cookies.queue(Cookie::new(COOKIE, value).forever());
        self.current().remember_token = Some(token);

        Ok(())
    }

    fn forget_remember_cookie(&self, state: &Stateful<U>) {
        if (state.remembered.is_some() || self.current().remember_token.is_some())
            && let Some(cookies) = &state.cookies
        {
            cookies.queue(Removal::from(COOKIE).0);
        }
    }

    /// The session guard's parts, for a method that needs them.
    fn stateful(&self, method: &str) -> Result<&Stateful<U>> {
        self.0.session.as_ref().ok_or_else(|| {
            crate::error::fail(format!(
                    "`Auth::{method}` needs a session guard for `{}` and a session, but this request's user came from a request guard",
                    std::any::type_name::<U>()
                ),
            )
        })
    }

    fn current(&self) -> MutexGuard<'_, Current<U>> {
        self.0.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_user(&self, user: Loaded<U>) {
        let replaced = std::mem::replace(&mut self.current().user, user);
        // Drop the replaced user after the lock, since the user type's `Drop` is application code...
        drop(replaced);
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
    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days and holds the
    /// user's remember token. `false` is the default.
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
    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days and holds the
    /// user's remember token. `false` is the default.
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

/// The rate limiter key that counts failed logins as `login` from `ip`.
fn login_key(login: &str, ip: Option<std::net::IpAddr>) -> String {
    let ip = ip.map(|ip| ip.to_string()).unwrap_or_default();

    format!("login:{}|{ip}", login.to_lowercase())
}

/// A keyed hash of the user's password hash and the time they turned on two-factor
/// authentication, which changes whenever either does.
fn fingerprint<U: Authenticatable>(state: &Stateful<U>, user: &U) -> String {
    hmac::sign(state.encrypter.key(), [fingerprinted(state, user)])
}

fn fingerprint_matches<U: Authenticatable>(state: &Stateful<U>, user: &U, fingerprint: &str) -> bool {
    super::signed(&state.encrypter, &fingerprinted(state, user), fingerprint)
}

/// What the fingerprint signs: the password hash, followed by when the user turned on two-factor
/// authentication, if they have. Users without it sign their hash alone, as before two-factor
/// authentication existed, so their sessions survive the upgrade.
fn fingerprinted<U: Authenticatable>(state: &Stateful<U>, user: &U) -> Vec<u8> {
    let mut signed = user
        .auth_password()
        .map_or("", |hash| hash.as_str())
        .as_bytes()
        .to_vec();
    if let Some(credentials) = state.two_factor.and_then(|credentials| credentials(user)) {
        signed.extend_from_slice(format!("|two_factor:{}", credentials.enabled_at().as_second()).as_bytes());
    }

    signed
}

/// The application clock's time, in seconds since the Unix epoch.
fn unix_seconds() -> i64 {
    crate::clock::system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

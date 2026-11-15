use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::FromRequestParts;
use futures_util::future::BoxFuture;
use http::request::Parts;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::{
    Abilities, Ability, Authenticatable, ErasedGuard, PersonalAccessToken, Provider, Registry, ResolveProvider,
    SESSION_KEY,
};
use crate::cookie::{Cookie, EncryptCookies, QueuedCookies, Removal};
use crate::crypt::{Encrypter, hmac};
use crate::error::{Error, Result};
use crate::hash::{self, MAX_PASSWORD_BYTES, Password, PasswordHash};
use crate::http::Request;
use crate::session::Session;
use crate::str::try_random;
use crate::type_map::TypeMap;
use crate::validation::InvalidInput;

/// The length of the remember tokens that guards generate.
const TOKEN_LENGTH: usize = 60;

/// The message a failed [`Auth::attempt`] gives the user type's login field.
const FAILED: &str = "These credentials do not match our records.";

/// The session guard's remember cookie.
pub(crate) const COOKIE: &str = "remember_web";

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
}

impl<U: Authenticatable> Definition<U> {
    pub(crate) fn new(
        provider: ResolveProvider<U>,
        id_column: &'static str,
        verified: Option<fn(&dyn std::any::Any) -> bool>,
    ) -> Self {
        Self {
            provider,
            id_column,
            verified,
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

    fn id_column(&self) -> &'static str {
        self.id_column
    }

    fn abilities<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<Abilities>>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.abilities().await })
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

/// The abilities of the [`RequestUser`], which
/// [`TestRequest::with_abilities`](crate::testing::TestRequest::with_abilities) sets. A request user
/// without them has every ability.
#[derive(Clone)]
pub(crate) struct PresetAbilities(pub(crate) Abilities);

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
/// On a route without a session, such as one in the `api` group, the user is the one whose
/// [personal access token](super::PersonalAccessToken) the request sends, when
/// [`AuthConfig::tokens`](super::AuthConfig::tokens) is on. The methods that use the session, such as
/// `login` and `logout`, fail there.
///
/// On a route that [`Authenticate::via`](super::Authenticate::via) protects, the user is the one
/// that route's [`RequestGuard`](super::RequestGuard) authenticated. When `U` isn't the session guard's user
/// type, the methods that use the session or the provider, such as `login` and `validate`, fail there.
pub struct Auth<U: Authenticatable>(Arc<State<U>>);

struct State<U: Authenticatable> {
    /// The session guard's provider, when `U` is the session guard's user type.
    provider: Option<Arc<dyn Provider<U>>>,
    credentials: Credentials<U>,
    current: Mutex<Current<U>>,
}

/// What the request can authenticate with.
enum Credentials<U: Authenticatable> {
    /// The route has a session: the session, and possibly a remember cookie.
    Session(Stateful<U>),
    /// The route has no session and personal access tokens are on: the bearer token, if the
    /// request sent one.
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the token store reads tokens")
    )]
    Token(Option<String>),
    /// Neither, such as on a route whose request guard set a user, or for a `U` that isn't the
    /// session guard's user type.
    None,
}

/// The session guard's parts, which only `Auth`s for the session guard's user type, on a route with a
/// session, have.
struct Stateful<U: Authenticatable> {
    session: Session,
    encrypter: Encrypter,
    cookies: Option<QueuedCookies>,
    remembered: Option<Remembered<U::Id>>,
}

/// What a request knows about its user. A user's remember token is kept once this request knows
/// it, so a new remember cookie can reuse it.
struct Current<U> {
    user: Loaded<U>,
    via: Via,
    remember_token: Option<String>,
}

/// How the request's user authenticated.
#[derive(Clone)]
enum Via {
    /// The session or a remember cookie.
    Session,
    /// A personal access token.
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the token store authenticates tokens")
    )]
    Token(PersonalAccessToken),
    /// A request guard or `acting_as` set the user, with these abilities.
    Preset(Abilities),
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

/// The session's record of a logged-in user.
#[derive(Serialize, Deserialize)]
struct Stored<Id> {
    id: Id,
    fingerprint: String,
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
        let definition = match (&preset, registry.find::<U>()) {
            (_, Some(definition)) => Some(definition),
            (Some(_), None) => None,
            (None, None) => Some(registry.definition::<U>()?),
        };
        let provider = match &definition {
            Some(definition) => Some((definition.provider)(services).await?),
            None => None,
        };

        let credentials = match (definition.is_some(), extensions.get::<Session>()) {
            (true, Some(session)) => {
                let remembered = extensions
                    .get::<EncryptCookies>()
                    .filter(|cookies| cookies.encrypts(COOKIE))
                    .and_then(|_| crate::cookie::parse(headers).find(|cookie| cookie.name() == COOKIE))
                    .and_then(|cookie| serde_json::from_str(cookie.value()).ok());

                Credentials::Session(Stateful {
                    session: session.clone(),
                    encrypter: crate::crypt::of_request(extensions)?.clone(),
                    cookies: extensions.get::<QueuedCookies>().cloned(),
                    remembered,
                })
            }
            (true, None) if preset.is_none() && registry.has_tokens() => {
                Credentials::Token(crate::http::request::bearer_token(headers).map(str::to_owned))
            }
            (true, None) if preset.is_none() => {
                return Err(crate::error::fail(
                    "can't authenticate the user: this route has no request guard and no session; add \
                     `Authenticate::via::<G>()` to the route, move it to the `web` group, or turn on personal \
                     access tokens with `auth.tokens()`",
                ));
            }
            _ => Credentials::None,
        };
        let via = match &preset {
            Some(_) => Via::Preset(
                extensions
                    .get::<PresetAbilities>()
                    .map_or(Abilities::All, |preset| preset.0.clone()),
            ),
            None => Via::Session,
        };

        Ok(Self(Arc::new(State {
            provider,
            credentials,
            current: Mutex::new(Current {
                user: preset.map_or(Loaded::NotYet, |user| Loaded::User(Arc::new(user))),
                via,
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
        Ok(self.loaded().await?.map(|user| U::clone(&user)))
    }

    /// The logged-in user, loading them on the first call.
    async fn loaded(&self) -> Result<Option<Arc<U>>> {
        let loaded = self.current().user.clone();
        match loaded {
            Loaded::NotYet => {}
            Loaded::Guest => return Ok(None),
            Loaded::User(user) => return Ok(Some(user)),
        }

        let Some((user, via)) = self.load().await? else {
            self.set_user(Loaded::Guest, Via::Session);
            return Ok(None);
        };
        let user = Arc::new(user);
        self.set_user(Loaded::User(Arc::clone(&user)), via);

        Ok(Some(user))
    }

    /// The personal access token that authenticated the request, or `None` when the user
    /// authenticated another way, such as with the session, or is a guest.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>) -> laravel::Result<()> {
    /// if let Some(token) = auth.token().await? {
    ///     token.revoke().await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn token(&self) -> Result<Option<PersonalAccessToken>> {
        if self.loaded().await?.is_none() {
            return Ok(None);
        }

        Ok(match &self.current().via {
            Via::Token(token) => Some(token.clone()),
            Via::Session | Via::Preset(_) => None,
        })
    }

    /// Whether the request's user may use the ability, such as `orders:create`. A personal access
    /// token allows its own abilities, and the session allows every ability. A guest has none.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn token_can(&self, ability: impl AsRef<str>) -> Result<bool> {
        Ok(self
            .abilities()
            .await?
            .is_some_and(|abilities| abilities.allows(ability.as_ref())))
    }

    /// What the request's user may do, or `None` for a guest.
    pub(crate) async fn abilities(&self) -> Result<Option<Abilities>> {
        if self.loaded().await?.is_none() {
            return Ok(None);
        }

        Ok(Some(match &self.current().via {
            Via::Session => Abilities::All,
            Via::Token(token) => token.abilities.clone(),
            Via::Preset(abilities) => abilities.clone(),
        }))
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
    /// match.
    ///
    /// A failure takes as long whether or not the user exists. When the user's hash
    /// [needs rehashing](crate::hash::needs_rehash), it's replaced, and the user is found again
    /// with the new hash.
    ///
    /// Use it to decide yourself what a failed login does. [`attempt`](Self::attempt) also logs
    /// the user in.
    ///
    /// It works on every route, with or without a session, so an API route can check the
    /// credentials that a mobile app sends before it issues a
    /// [personal access token](super::PersonalAccessToken).
    ///
    /// # Errors
    ///
    /// Fails when the provider fails, or the new hash can't be made or stored. Fails with a `500`
    /// when `U` isn't the session guard's user type.
    pub async fn validate(&self, login: &str, password: &Password) -> Result<Option<U>> {
        let provider = self.provider("validate")?;
        let user = provider.find_for_login(login).await?;
        let matches = hash::check_login(password.as_str(), user.as_ref().and_then(U::auth_password)).await;
        let Some(user) = user.filter(|_| matches) else {
            return Ok(None);
        };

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
    /// `500` when the request has no session, or no session guard for `U`.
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
    /// give it a new ID and CSRF token.
    ///
    /// # Errors
    ///
    /// Fails when the provider can't store the new remember token, or the session can't be
    /// invalidated. Fails with a `500` when the request has no session, or no session guard for
    /// `U`. On a request that a personal access token authenticated, revoke the token instead.
    pub async fn logout(&self) -> Result<()> {
        let state = self.stateful("logout")?;
        let provider = self.provider("logout")?;

        if let Some(user) = self.user().await? {
            provider
                .update_remember_token(&user, &try_random(TOKEN_LENGTH)?)
                .await?;
        }

        self.forget_remember_cookie(state);
        state.session.invalidate()?;
        let replaced = std::mem::replace(
            &mut *self.current(),
            Current {
                user: Loaded::Guest,
                via: Via::Session,
                remember_token: None,
            },
        );
        // Drop the logged-out user after the lock, since the user type's `Drop` is application code...
        drop(replaced);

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
    /// sessions are deleted too. With other drivers, they last until they expire. The user's
    /// [personal access tokens](super::PersonalAccessToken) keep working.
    ///
    /// On a request without a session, such as one a personal access token authenticated, it
    /// stores the hash, and every session and remember cookie stops working.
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
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. Fails when the password
    /// can't be hashed, such as one over [`MAX_PASSWORD_BYTES`], or the provider fails. Fails with a
    /// `500` when `U` isn't the session guard's user type.
    pub async fn update_password(&self, password: &Password) -> Result<()> {
        let provider = self.provider("update_password")?;
        let Some(user) = self.user().await? else {
            return Err(super::unauthenticated());
        };
        let hash = hash::make(password).await?;
        provider.update_password(&user, &hash).await?;

        let found = provider.find(&user.auth_id()).await?;
        let Credentials::Session(state) = &self.0.credentials else {
            let via = self.current().via.clone();
            self.set_user(Loaded::of(found), via);
            return Ok(());
        };
        let Some(user) = found else {
            return self.logout().await;
        };

        self.start_session(state, &user)?;
        state
            .session
            .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
        if let Some(token) = self.remember_token(state, &user) {
            self.queue_remember_cookie(state, &user, token)?;
        }
        let via = self.current().via.clone();
        self.set_user(Loaded::User(Arc::new(user)), via);

        Ok(())
    }

    async fn log_in(&self, user: &U, remember: bool) -> Result<()> {
        let state = self.stateful("login")?;
        let provider = self.provider("login")?;
        self.start_session(state, user)?;

        if remember {
            let token = match user.remember_token().filter(|token| !token.is_empty()) {
                Some(token) => token.to_owned(),
                None => {
                    let token = try_random(TOKEN_LENGTH)?;
                    provider.update_remember_token(user, &token).await?;
                    token
                }
            };

            self.queue_remember_cookie(state, user, token)?;
        }

        self.set_user(Loaded::User(Arc::new(user.clone())), Via::Session);

        Ok(())
    }

    async fn attempt_login(&self, login: &str, password: &Password, remember: bool) -> Result<U> {
        let Some(user) = self.validate(login, password).await? else {
            return Err(InvalidInput::new().with(U::LOGIN_FIELD, FAILED).into());
        };

        self.log_in(&user, remember).await?;

        Ok(user)
    }

    /// The user from the session or a remember cookie, or else from a personal access token.
    async fn load(&self) -> Result<Option<(U, Via)>> {
        let Some(provider) = &self.0.provider else {
            return Ok(None);
        };

        match &self.0.credentials {
            Credentials::Session(state) => Ok(self
                .load_from_session(state, provider.as_ref())
                .await?
                .map(|user| (user, Via::Session))),
            #[cfg(feature = "database")]
            Credentials::Token(Some(bearer)) => Ok(super::tokens::authenticate(provider.as_ref(), bearer)
                .await?
                .map(|(user, token)| (user, Via::Token(token)))),
            _ => Ok(None),
        }
    }

    /// The user from the session, or else from the remember cookie. A session or cookie whose
    /// password fingerprint is stale logs nobody in, and is removed.
    async fn load_from_session(&self, state: &Stateful<U>, provider: &dyn Provider<U>) -> Result<Option<U>> {
        if let Some(stored) = state.session.get::<Stored<U::Id>>(SESSION_KEY) {
            let user = provider.find(&stored.id).await?;

            if let Some(user) = user.filter(|user| fingerprint_matches(state, user, &stored.fingerprint)) {
                return Ok(Some(user));
            }

            state.session.invalidate()?;
            self.forget_remember_cookie(state);
            return Ok(None);
        }

        let Some(remembered) = &state.remembered else {
            return Ok(None);
        };

        let user = provider.find(&remembered.id).await?.filter(|user| {
            user.remember_token()
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(remembered.token.as_bytes())))
                && fingerprint_matches(state, user, &remembered.fingerprint)
        });

        match user {
            Some(user) => {
                self.start_session(state, &user)?;
                self.current().remember_token = Some(remembered.token.clone());
                Ok(Some(user))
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
                fingerprint: fingerprint(user, state.encrypter.key()),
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
            fingerprint: fingerprint(user, state.encrypter.key()),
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
        let user_type = std::any::type_name::<U>();
        match &self.0.credentials {
            Credentials::Session(state) => Ok(state),
            Credentials::Token(_) => Err(crate::error::fail(format!(
                "`Auth::{method}` needs a session, and this route has none: on a request that a personal access \
                 token authenticated, revoke the token from `auth.token()` instead of logging out"
            ))),
            Credentials::None => Err(crate::error::fail(format!(
                "`Auth::{method}` needs a session guard for `{user_type}` and a session, which this request doesn't have"
            ))),
        }
    }

    /// The session guard's provider, for a method that needs it.
    fn provider(&self, method: &str) -> Result<&Arc<dyn Provider<U>>> {
        self.0.provider.as_ref().ok_or_else(|| {
            crate::error::fail(format!(
                "`Auth::{method}` needs the session guard's provider, and the session guard doesn't log in `{}`",
                std::any::type_name::<U>()
            ))
        })
    }

    fn current(&self) -> MutexGuard<'_, Current<U>> {
        self.0.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_user(&self, user: Loaded<U>, via: Via) {
        let replaced = {
            let mut current = self.current();
            current.via = via;
            std::mem::replace(&mut current.user, user)
        };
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

/// A keyed hash of the user's password hash, which changes whenever the password does.
fn fingerprint<U: Authenticatable>(user: &U, key: &[u8]) -> String {
    hmac::sign(key, [password_hash(user)])
}

fn fingerprint_matches<U: Authenticatable>(state: &Stateful<U>, user: &U, fingerprint: &str) -> bool {
    super::signed(&state.encrypter, password_hash(user), fingerprint)
}

fn password_hash<U: Authenticatable>(user: &U) -> &[u8] {
    user.auth_password().map_or("", |hash| hash.as_str()).as_bytes()
}

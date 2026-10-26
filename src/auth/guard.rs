use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Body;
use axum::extract::FromRequestParts;
use futures_util::future::BoxFuture;
use hmac::{Hmac, KeyInit, Mac};
use http::request::Parts;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use super::{
    Authenticatable, ErasedGuard, PendingAttempt, PendingLogin, Provider, Redirects, Registry, ResolveProvider,
};
use crate::container::Services;
use crate::cookie::{Cookie, CookiesDecrypted, QueuedCookies};
use crate::crypt::{AppEncrypter, Encrypter, KeyError};
use crate::error::{Error, Result};
use crate::hash::{self, MAX_PASSWORD_BYTES, Password};
use crate::http::Request;
use crate::session::Session;
use crate::str::try_random;
use crate::type_map::TypeMap;
use crate::validation::InvalidInput;

/// The length of the remember tokens that guards generate.
const TOKEN_LENGTH: usize = 60;

/// The message a failed [`Auth::attempt`] gives the `email` field.
const FAILED: &str = "These credentials do not match our records.";

/// A guard's options and provider, for one user type.
pub(crate) struct Definition<U: Authenticatable> {
    session_key: String,
    cookie: String,
    redirects: Redirects,
    provider: ResolveProvider<U>,
}

impl<U: Authenticatable> Definition<U> {
    pub(crate) fn new(name: &str, redirects: Redirects, provider: ResolveProvider<U>) -> Self {
        Self {
            session_key: super::session_key(name),
            cookie: format!("remember_{name}"),
            redirects,
            provider,
        }
    }
}

impl<U: Authenticatable> ErasedGuard for Definition<U> {
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.check().await })
    }

    fn redirects(&self) -> Redirects {
        self.redirects
    }

    fn session_key(&self) -> &str {
        &self.session_key
    }
}

/// A user that something other than the session already authenticated for this request: a
/// [`RequestGuard`](super::RequestGuard) that [`Authenticate::via`](super::Authenticate::via) ran, or
/// [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as).
#[derive(Clone)]
pub(crate) struct RequestUser<U>(pub(crate) U);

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
/// that route's [`RequestGuard`](super::RequestGuard) authenticated. Without a session guard for `U`, the methods
/// that use the session, such as `login` and `logout`, fail there.
pub struct Auth<U: Authenticatable>(Arc<State<U>>);

struct State<U: Authenticatable> {
    session: Option<Stateful<U>>,
    current: Mutex<Current<U>>,
}

/// The session guard's parts, which only `Auth`s for a user type with a session guard, on a route
/// with a session, have.
struct Stateful<U: Authenticatable> {
    definition: Arc<Definition<U>>,
    provider: Arc<dyn Provider<U>>,
    session: Session,
    encrypter: Arc<Encrypter>,
    cookies: Option<QueuedCookies>,
    remembered: Option<Remembered<U::Id>>,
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
/// A guest gets what [`Authenticate`](super::Authenticate) gives them: a redirect to the guard's
/// [`redirect_guests_to`](super::SessionGuard::redirect_guests_to) route, which remembers the
/// page for [`Redirect::intended`](crate::http::Redirect::intended), or a `401` for a request
/// that expects JSON or a guard without that route.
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
    type Rejection = crate::http::Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let rejected = match Auth::<U>::of(parts).await {
            Ok(auth) => match auth.user().await {
                Ok(Some(user)) => return Ok(Self(user)),
                Ok(None) => guest::<U>(parts).await,
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };

        Err(rejected.unwrap_or_else(crate::http::Response::new))
    }
}

/// What a guest gets from `Authenticated<U>`, as `U`'s guard redirects them.
async fn guest<U: Authenticatable>(parts: &Parts) -> Result<crate::http::Response> {
    let services = parts
        .extensions
        .get::<Services>()
        .ok_or_else(|| crate::abort_with(500, "`Authenticated` needs the application's services"))?;
    let redirects = services
        .resolve::<Registry>()
        .await?
        .find::<U>()
        .map(|definition| definition.redirects())
        .unwrap_or_default();
    let request = Request::from_http(http::Request::from_parts(parts.clone(), Body::empty()));

    super::middleware::reject_guest(&request, redirects)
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

        let services = extensions
            .get::<Services>()
            .cloned()
            .ok_or_else(|| crate::abort_with(500, "`Auth` needs the application's services"))?;
        let registry = services.resolve::<Registry>().await?;
        let preset = extensions.get::<RequestUser<U>>().map(|user| user.0.clone());

        let session = match (&preset, registry.find::<U>(), extensions.get::<Session>()) {
            (Some(_), None, _) | (Some(_), _, None) => None,
            (_, definition, session) => {
                let definition = definition.map_or_else(|| registry.definition::<U>(), Ok)?;
                let session = session.cloned().ok_or_else(|| {
                    crate::abort_with(
                        500,
                        "can't authenticate the user: this route has no request guard and no session; add \
                         `Authenticate::via::<G>()` to the route, or move it to the `web` group",
                    )
                })?;
                let encrypter = extensions.get::<AppEncrypter>().ok_or(KeyError::Missing)?.shared()?;
                let provider = (definition.provider)(services).await?;
                let remembered = extensions
                    .get::<CookiesDecrypted>()
                    .filter(|cookies| cookies.decrypted(&definition.cookie))
                    .and_then(|_| crate::cookie::parse(headers).find(|cookie| cookie.name() == definition.cookie))
                    .and_then(|cookie| serde_json::from_str(cookie.value()).ok());

                Some(Stateful {
                    definition,
                    provider,
                    session,
                    encrypter,
                    cookies: extensions.get::<QueuedCookies>().cloned(),
                    remembered,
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
    /// Fails when the [`UserProvider`](super::UserProvider) can't find the user, or the session
    /// can't be regenerated after a remember cookie logs the user in.
    pub async fn user(&self) -> Result<Option<U>> {
        // Clone the user after the lock, since the user type's `Clone` is application code...
        let loaded = self.current().user.clone();
        match loaded {
            Loaded::NotYet => {}
            Loaded::Guest => return Ok(None),
            Loaded::User(user) => return Ok(Some(U::clone(&user))),
        }

        let user = self.load().await?;
        self.set_user(Loaded::of(user.clone()));

        Ok(user)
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
    /// # Errors
    ///
    /// Fails when the provider fails, or the new hash can't be made or stored.
    pub async fn validate(&self, login: &str, password: &Password) -> Result<Option<U>> {
        let provider = &self.stateful("validate")?.provider;
        let Some(user) = provider.find_for_login(login).await? else {
            hash::waste_time(password.as_str()).await;
            return Ok(None);
        };
        let Some(hash) = user.auth_password() else {
            hash::waste_time(password.as_str()).await;
            return Ok(None);
        };

        if !hash::check(password, hash).await {
            return Ok(None);
        }

        if hash::needs_rehash(hash) && password.as_str().len() <= MAX_PASSWORD_BYTES {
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
    /// remember cookie needs the `EncryptCookies` middleware, as in the `web` group.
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
    /// our records." on the `email` field. A browser form goes back with the error and its input,
    /// and a JSON client gets a `422`. Otherwise, fails as [`validate`](Self::validate) and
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
    /// invalidated.
    pub async fn logout(&self) -> Result<()> {
        let state = self.stateful("logout")?;

        if let Some(user) = self.user().await? {
            state
                .provider
                .update_remember_token(&user, &try_random(TOKEN_LENGTH)?)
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
    /// new session ID.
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
    /// Fails with a `401` for a guest. Fails when the password can't be hashed, such as one over
    /// [`MAX_PASSWORD_BYTES`], or the provider fails.
    pub async fn update_password(&self, password: &Password) -> Result<()> {
        let state = self.stateful("update_password")?;
        let user = self.user().await?.ok_or_else(unauthenticated)?;
        let hash = hash::make(password).await?;
        state.provider.update_password(&user, &hash).await?;

        let Some(user) = state.provider.find(&user.auth_id()).await? else {
            return self.logout().await;
        };

        self.start_session(state, &user)?;
        state
            .session
            .destroy_other_sessions(&super::user_id_key(&state.definition.session_key));
        if let Some(token) = self.remember_token(state, &user) {
            self.queue_remember_cookie(state, &user, token)?;
        }
        self.set_user(Loaded::User(Arc::new(user)));

        Ok(())
    }

    pub(super) async fn log_in(&self, user: &U, remember: bool) -> Result<()> {
        let state = self.stateful("login")?;
        self.start_session(state, user)?;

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

        Ok(())
    }

    pub(super) async fn attempt_login(&self, login: &str, password: &Password, remember: bool) -> Result<U> {
        let Some(user) = self.validate(login, password).await? else {
            return Err(InvalidInput::new().with("email", FAILED).into());
        };

        self.log_in(&user, remember).await?;

        Ok(user)
    }

    /// The user from the session, or else from the remember cookie. A session or cookie whose
    /// password fingerprint is stale logs nobody in, and is removed.
    async fn load(&self) -> Result<Option<U>> {
        let Some(state) = &self.0.session else {
            return Ok(None);
        };

        if let Some(stored) = state.session.get::<Stored<U::Id>>(&state.definition.session_key) {
            let user = state.provider.find(&stored.id).await?;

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

        let user = state.provider.find(&remembered.id).await?.filter(|user| {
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
            &state.definition.session_key,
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
            crate::abort_with(
                500,
                "remember cookies need the EncryptCookies middleware, as in the `web` group",
            )
        })?;

        let value = serde_json::to_string(&Remembered {
            id: user.auth_id(),
            token: token.clone(),
            fingerprint: fingerprint(user, state.encrypter.key()),
        })?;
        cookies.queue(Cookie::new(state.definition.cookie.clone(), value).forever());
        self.current().remember_token = Some(token);

        Ok(())
    }

    fn forget_remember_cookie(&self, state: &Stateful<U>) {
        if (state.remembered.is_some() || self.current().remember_token.is_some())
            && let Some(cookies) = &state.cookies
        {
            cookies.forget(&state.definition.cookie);
        }
    }

    /// The session guard's parts, for a method that needs them.
    fn stateful(&self, method: &str) -> Result<&Stateful<U>> {
        self.0.session.as_ref().ok_or_else(|| {
            crate::abort_with(
                500,
                format!(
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

/// A keyed hash of the user's password hash, which changes whenever the password does.
fn fingerprint<U: Authenticatable>(user: &U, key: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(user.auth_password().map_or("", |hash| hash.as_str()).as_bytes());

    hex::encode(mac.finalize().into_bytes())
}

fn fingerprint_matches<U: Authenticatable>(state: &Stateful<U>, user: &U, fingerprint: &str) -> bool {
    state
        .encrypter
        .keys()
        .any(|key| bool::from(self::fingerprint(user, key).as_bytes().ct_eq(fingerprint.as_bytes())))
}

fn unauthenticated() -> Error {
    crate::abort_with(401, "Unauthenticated.")
}

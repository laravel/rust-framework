use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use http::{Method, StatusCode};

use super::{AuthCache, ErasedGuard, INTENDED, Registry, RequestGuard, RequestUser};
use crate::error::{Error, Result};
use crate::http::{Middleware, Next};
use crate::http::{Redirect, Request, Response};
use crate::routing::url::route_to;

/// Middleware that lets through only users the session guard logged in.
///
/// It sends a guest to the handler marked [`#[laravel::auth::page(login)]`](macro@super::page). For a `GET`
/// request, the session remembers the page for [`Redirect::intended`]. A request that expects
/// JSON, or an application without a login page, gets a `401` instead.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn show() {}
/// use laravel::auth::Authenticate;
///
/// # fn routes(route: &mut Router) {
/// route.get("/dashboard", show).middleware(Authenticate);
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Authenticate;

impl Middleware for Authenticate {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        if registry.guard()?.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        Err(unauthenticated())
    }
}

/// A guest where a logged-in user is needed. The exception handler sends a browser to the login
/// page, remembering a `GET` request's page for [`Redirect::intended`]. A request that expects
/// JSON, or an application without a login page, gets a `401`.
#[derive(Debug, thiserror::Error)]
#[error("Unauthenticated.")]
struct Unauthenticated;

/// The error that rejects a guest.
#[track_caller]
pub(crate) fn unauthenticated() -> Error {
    Error::new(401, Unauthenticated)
}

/// The built-in rendering of a rejected guest that a browser sent: a redirect to the login page.
pub(crate) fn redirect_guest(
    error: &Error,
    request: &Request,
    _status: StatusCode,
) -> Option<axum::response::Response> {
    error.downcast_ref::<Unauthenticated>()?;
    if request.expects_json() {
        return None;
    }
    let login = super::services(&request.parts().extensions)
        .ok()?
        .built::<Registry>()?
        .pages
        .login?;

    remember_intended(request);
    let redirect = route_to(login.handler, ()).map(Redirect::to);

    Some(crate::http::IntoResponse::into_response(redirect).into_http())
}

/// Remembers a `GET` request's page for [`Redirect::intended`]. A route without a session, such as
/// one outside the `web` group that a [`RequestGuard`] protects, still redirects, to the default
/// page after the login.
fn remember_intended(request: &Request) {
    if *request.method() == Method::GET
        && let Ok(session) = request.session()
    {
        session.put(INTENDED, request.full_url());
    }
}

impl Authenticate {
    /// Lets through only requests that a [`RequestGuard`] authenticates, such as by an API key.
    /// Others get what [`Authenticate`] gives a guest. The middleware resolves the guard from the
    /// container, so register it as a service, such as by deriving `Service`. On these routes,
    /// [`Auth`](super::Auth) returns the user the guard found.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RequestGuard};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiKeys;
    /// # impl RequestGuard for ApiKeys {
    /// #     type User = User;
    /// #     async fn user(&self, _: &laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn index() {}
    /// use laravel::auth::Authenticate;
    ///
    /// # fn routes(route: &mut Router) {
    /// route.get("/orders", index).middleware(Authenticate::via::<ApiKeys>());
    /// # }
    /// ```
    #[must_use]
    pub fn via<G: RequestGuard>() -> AuthenticateVia<G> {
        AuthenticateVia(PhantomData)
    }
}

/// Lets through only requests that a [`RequestGuard`] authenticates. See [`Authenticate::via`].
pub struct AuthenticateVia<G>(PhantomData<fn() -> G>);

impl<G> fmt::Debug for AuthenticateVia<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AuthenticateVia")
            .field(&std::any::type_name::<G>())
            .finish()
    }
}

impl<G: RequestGuard> Middleware for AuthenticateVia<G> {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if request.extension::<RequestUser<G::User>>().is_none() {
            let guard = super::services(&request.parts().extensions)?.resolve::<G>().await?;
            let Some(user) = guard.user(&request).await? else {
                return Err(unauthenticated());
            };

            if let Some(cache) = request.extension::<AuthCache>() {
                cache.forget::<G::User>();
            }
            RequestUser::insert(request.extensions_mut(), user);
        }

        Ok(next.run(request).await)
    }
}

/// Middleware that sends users the session guard logged in to the handler marked
/// [`#[laravel::auth::page(home)]`](macro@super::page), or else to `/`. Use it for pages only guests need,
/// such as the login page.
#[derive(Debug, Clone, Copy, Default)]
pub struct RedirectIfAuthenticated;

impl Middleware for RedirectIfAuthenticated {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        if !registry.guard()?.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        let home = match registry.pages.home {
            Some(home) => route_to(home.handler, ())?,
            None => crate::url::to("/"),
        };

        Ok(Response::new(Redirect::to(home)))
    }
}

/// Middleware that lets through only users who have verified their email address. Users whose type doesn't
/// derive [`MustVerifyEmail`](trait@super::MustVerifyEmail) always get through.
///
/// It sends a user who hasn't verified their email to the handler marked
/// [`#[laravel::auth::page(verification_notice)]`](macro@super::page). For a `GET` request, the session
/// remembers the page for [`Redirect::intended`]. A request that expects JSON, or an application
/// without a notice page, gets a `403` instead. A guest gets what [`Authenticate`] gives them.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn show() {}
/// use laravel::auth::{Authenticate, EnsureEmailIsVerified};
///
/// # fn routes(route: &mut Router) {
/// route.get("/billing", show).middleware(Authenticate).middleware(EnsureEmailIsVerified);
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct EnsureEmailIsVerified;

impl Middleware for EnsureEmailIsVerified {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        let notice = match registry.guard()?.email_verified(&request).await? {
            Some(true) => return Ok(next.run(request).await),
            None => return Err(unauthenticated()),
            Some(false) => registry.pages.verification_notice.filter(|_| !request.expects_json()),
        };
        let Some(notice) = notice else {
            return Err(crate::abort_with(403, "Your email address is not verified."));
        };

        remember_intended(&request);

        Ok(Response::new(Redirect::to(route_to(notice.handler, ())?)))
    }
}

/// Middleware that asks the logged-in user for their password again before a sensitive page, such
/// as their two-factor authentication settings, unless they entered it in the last three hours.
///
/// It sends a user who hasn't to the handler marked
/// [`#[laravel::auth::page(confirm_password)]`](macro@super::page), whose form calls
/// [`Auth::confirm_password`](super::Auth::confirm_password). For a `GET` request, the session
/// remembers the page for [`Redirect::intended`]. A request that expects JSON, or an application
/// without a confirmation page, gets a `423` instead. A guest gets what [`Authenticate`] gives
/// them.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # use laravel::time::ToSpan;
/// # async fn show() {}
/// # async fn destroy() {}
/// use laravel::auth::{Authenticate, RequirePassword};
///
/// # fn routes(route: &mut Router) {
/// route.middleware(Authenticate).middleware(RequirePassword::default()).group(|route| {
///     route.get("/settings/two-factor", show);
/// });
/// route.delete("/account", destroy).middleware(Authenticate).middleware(RequirePassword::within(15.minutes()));
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct RequirePassword {
    within: std::time::Duration,
}

impl Default for RequirePassword {
    /// Lets through users who confirmed their password in the last three hours.
    fn default() -> Self {
        Self {
            within: std::time::Duration::from_secs(3 * 60 * 60),
        }
    }
}

impl RequirePassword {
    /// Lets through users who confirmed their password within `span`, such as `15.minutes()`.
    #[must_use]
    pub fn within(span: impl Into<jiff::ZonedArithmetic>) -> Self {
        Self {
            within: crate::clock::exact_duration(span),
        }
    }
}

impl Middleware for RequirePassword {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;
        if !registry.guard()?.authenticated(&request).await? {
            return Err(unauthenticated());
        }

        let confirmed_at = request.session()?.get::<i64>(super::PASSWORD_CONFIRMED_AT);
        let now = crate::now().timestamp().as_second();
        let within = i64::try_from(self.within.as_secs()).unwrap_or(i64::MAX);
        if confirmed_at.is_some_and(|confirmed_at| now.saturating_sub(confirmed_at) < within) {
            return Ok(next.run(request).await);
        }

        let Some(page) = registry.pages.confirm_password.filter(|_| !request.expects_json()) else {
            return Err(crate::abort_with(423, "Password confirmation required."));
        };

        remember_intended(&request);

        Ok(Response::new(Redirect::to(route_to(page.handler, ())?)))
    }
}

pub(super) async fn session_guard(request: &Request) -> Result<Arc<dyn ErasedGuard>> {
    Ok(Arc::clone(registry(request).await?.guard()?))
}

async fn registry(request: &Request) -> Result<Arc<Registry>> {
    super::services(&request.parts().extensions)?
        .resolve::<Registry>()
        .await
}

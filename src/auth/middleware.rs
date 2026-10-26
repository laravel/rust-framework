use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use http::Method;

use super::{AuthCache, ErasedGuard, INTENDED, Redirects, Registry, RequestGuard, RequestUser};
use crate::container::Services;
use crate::error::Result;
use crate::http::middleware::{Middleware, Next};
use crate::http::{Redirect, Request, Response};
use crate::routing::url::route_to;

/// Lets only logged-in users through, as the default guard decides.
///
/// It sends a guest to the guard's [`redirect_guests_to`](super::SessionGuard::redirect_guests_to)
/// route. For a `GET` request, the session remembers the page for [`Redirect::intended`]. A
/// request that expects JSON, or a guard without that route, gets a `401` instead.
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
        let guard = default_guard(&request).await?;

        if guard.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        reject_guest(&request, guard.redirects())
    }
}

/// Send a guest to the login route, remembering the page they wanted, or give them a `401`.
pub(super) fn reject_guest(request: &Request, redirects: Redirects) -> Result<Response> {
    let login = redirects.guests.filter(|_| !request.expects_json());
    let Some(login) = login else {
        return Err(crate::abort_with(401, "Unauthenticated."));
    };

    if *request.method() == Method::GET {
        request.session()?.put(INTENDED, request.full_url());
    }

    Ok(Response::new(Redirect::to(route_to(login, ())?)))
}

impl Authenticate {
    /// Lets through only requests that a [`RequestGuard`] authenticates, such as by an API key.
    /// Others get a `401`. The middleware resolves the guard from the container, so register it
    /// as a service, such as by deriving `Service`. On these routes, [`Auth`] returns the user the
    /// guard found.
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
            let guard = services(&request)?.resolve::<G>().await?;
            let Some(user) = guard.user(&request).await? else {
                return Err(crate::abort_with(401, "Unauthenticated."));
            };

            if let Some(cache) = request.extension::<AuthCache>() {
                cache.forget::<G::User>();
            }
            request.extensions_mut().insert(RequestUser(user));
        }

        Ok(next.run(request).await)
    }
}

/// Sends logged-in users, as the default guard decides, to the guard's
/// [`redirect_users_to`](super::SessionGuard::redirect_users_to) route, or else the home page.
/// Use it for pages only guests need, such as the login page.
#[derive(Debug, Clone, Copy, Default)]
pub struct RedirectIfAuthenticated;

impl Middleware for RedirectIfAuthenticated {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let guard = default_guard(&request).await?;

        if !guard.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        let home = match guard.redirects().users {
            Some(home) => route_to(home, ())?,
            None => crate::url::to("/"),
        };

        Ok(Response::new(Redirect::to(home)))
    }
}

async fn default_guard(request: &Request) -> Result<Arc<dyn ErasedGuard>> {
    Ok(Arc::clone(
        services(request)?.resolve::<Registry>().await?.default_guard()?,
    ))
}

fn services(request: &Request) -> Result<&Services> {
    request
        .extension::<Services>()
        .ok_or_else(|| crate::abort_with(500, "authentication needs the application's services"))
}

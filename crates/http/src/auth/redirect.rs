use super::INTENDED;
use crate::context::{Context, Internals};
use crate::http::{Redirect, Request};
use crate::routing::RouteHandler;
use crate::session::Session;
use crate::session::SessionInternals as _;
use crate::url::RouteParams;

impl Redirect {
    /// Redirects to the page a guest tried to visit before [`Authenticate`](super::Authenticate)
    /// sent them to log in. Without an intended page, it redirects to `fallback`'s route, with
    /// `parameters` given as [`route`](crate::url::route) takes them. The session forgets the
    /// intended page once a redirect uses it.
    ///
    /// ```no_run
    /// use laravel::http::Redirect;
    ///
    /// # mod dashboard { pub async fn show() {} }
    /// async fn login() -> Redirect {
    ///     // Log the user in...
    ///     Redirect::intended(dashboard::show, ())
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn intended<H, T>(fallback: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        let intended =
            Session::of(&Context::expect("Redirect::intended()")).and_then(|session| session.pull::<String>(INTENDED));

        match intended {
            Some(url) => Self::to(url),
            None => Self::route(fallback, parameters),
        }
    }

    /// Redirects a guest to `to`'s route, and remembers the page they asked for so that
    /// [`Redirect::intended`] can send them back to it. `parameters` are given as
    /// [`route`](crate::url::route) takes them.
    ///
    /// [`Authenticate`](super::Authenticate) does this for pages that need a logged-in user, and
    /// `guest` remembers the page exactly as it does. Use `guest` in your own middleware that turns
    /// guests away, such as one that keeps visitors on a launch page until a site opens. Only a
    /// `GET` request's page is remembered, and a route without a session remembers nothing.
    ///
    /// ```no_run
    /// use laravel::http::{IntoResponse, Next, Redirect, Request, Response, middleware};
    ///
    /// # mod launch { pub async fn show() {} }
    /// # fn site_has_launched() -> bool { true }
    /// #[middleware]
    /// pub async fn ensure_site_is_launched(request: Request, next: Next) -> Response {
    ///     if site_has_launched() {
    ///         return next.run(request).await;
    ///     }
    ///
    ///     Redirect::guest(&request, launch::show, ()).into_response()
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn guest<H, T>(request: &Request, to: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        super::middleware::remember_intended(request);

        Self::route(to, parameters)
    }
}

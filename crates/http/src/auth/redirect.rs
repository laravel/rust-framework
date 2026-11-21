use super::INTENDED;
use crate::context::{Context, Internals};
use crate::http::Redirect;
use crate::routing::RouteHandler;
use crate::session::Session;
use crate::session::SessionInternals as _;
use crate::url::RouteParams;

impl Redirect {
    /// Redirect to the page a guest tried to visit before [`Authenticate`](super::Authenticate)
    /// sent them to log in, or else to the route a handler handles, with parameters as [`route`](crate::url::route)
    /// takes them. Each intended page is used once.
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
}

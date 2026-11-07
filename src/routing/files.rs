//! The application's route files, registered with
//! [`ApplicationBuilder::with_routing`](crate::foundation::ApplicationBuilder::with_routing).

use super::router::join;
use super::table::{Group, RouteFiles};
use super::{Route, Router};
use crate::embed::Embedded;

type RouteFile = Box<dyn FnOnce(&mut Router)>;

/// The application's route files, which
/// [`ApplicationBuilder::with_routing`](crate::foundation::ApplicationBuilder::with_routing)
/// passes to its closure.
#[derive(Default)]
pub struct Routing {
    files: Vec<(Option<Group>, RouteFile)>,
    api_prefix: Option<String>,
    pub(crate) health: Option<String>,
    pub(crate) ready: Option<String>,
    pub(crate) assets: Vec<(String, Embedded)>,
}

impl Routing {
    /// Register broadcast channel authorization at `POST /broadcasting/auth`, in the `web` group.
    ///
    /// Each channel's handler decides who may join it. The endpoint denies a channel that no
    /// handler's pattern matches with a `403`. For a custom path, middleware, or connection, register
    /// [`Channels`](crate::broadcast::Channels) as an ordinary `POST` handler instead.
    pub fn channels(&mut self, register: impl FnOnce(&mut crate::broadcast::Channels) + 'static) -> &mut Self {
        self.web(move |routes| {
            let mut channels = crate::broadcast::Channels::default();
            register(&mut channels);
            routes.post("/broadcasting/auth", channels);
        })
    }

    /// Register web routes: pages and forms, with the `web` middleware group.
    pub fn web(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Web), Box::new(routes)));
        self
    }

    /// Register API routes, prefixed with `/api`, with the `api` middleware group.
    pub fn api(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Api), Box::new(routes)));
        self
    }

    /// Register routes without a middleware group.
    pub fn routes(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((None, Box::new(routes)));
        self
    }

    /// Serve a package's assets, embedded with [`embed!`](crate::embed!), at
    /// `/vendor/<namespace>/<path>`. Link to them with
    /// [`url::vendor_asset`](crate::url::vendor_asset).
    ///
    /// A file in the application's `public/vendor/<namespace>` takes the place of the package's.
    /// Registering a namespace again replaces its assets.
    ///
    /// # Panics
    ///
    /// Panics when the namespace isn't a plain name like `inspire`, such as
    /// when it contains a `/`.
    #[track_caller]
    pub fn assets(&mut self, namespace: &str, files: Embedded) -> &mut Self {
        assert!(
            crate::embed::is_plain_path(namespace) && !namespace.contains('/'),
            "`{namespace}` isn't an asset namespace: namespaces are plain names, like `inspire`"
        );
        self.assets.push((namespace.to_owned(), files));
        self
    }

    /// Answer health checks, such as a load balancer's, at `path`. The response is `200 OK` once
    /// the application has booted, and `503 Service Unavailable` if it can't boot.
    ///
    /// The health check runs before any middleware, since load balancers often probe by IP
    /// address. The application logs each check at the `debug` level, so frequent probes don't
    /// hide other requests in the log. The application fails to start if the path hides a
    /// registered route.
    pub fn health(&mut self, path: &str) -> &mut Self {
        self.health = Some(join("", path));
        self
    }

    /// Answer readiness checks, such as a load balancer's or Kubernetes', at `path`. The response
    /// is `200 OK` when every [health check](crate::health::Checks) passes, and `503 Service
    /// Unavailable` when one fails, the application can't boot, or the server is stopping, so load
    /// balancers stop sending it requests. The body is JSON, such as `{"status":"healthy"}`. In
    /// debug mode, it also holds each failing check's error.
    ///
    /// Like the health check, the readiness check runs before any middleware and logs at the
    /// `debug` level, and the application fails to start if the path hides a registered route.
    ///
    /// ```
    /// laravel::Application::configure().with_routing(|routing, _| {
    ///     routing.health("/up").ready("/ready");
    /// });
    /// ```
    pub fn ready(&mut self, path: &str) -> &mut Self {
        self.ready = Some(join("", path));
        self
    }

    /// Change the prefix of API routes. The default prefix is `/api`.
    pub fn api_prefix(&mut self, prefix: &str) -> &mut Self {
        self.api_prefix = Some(prefix.to_owned());
        self
    }

    pub(crate) fn collect(self) -> RouteFiles {
        let api_prefix = self.api_prefix.unwrap_or_else(|| "/api".to_owned());
        let mut files = RouteFiles {
            routes: Vec::new(),
            fallbacks: Vec::new(),
        };

        for (group, register) in self.files {
            let mut router = Router::default();

            match group {
                Some(Group::Api) => router.prefix(&api_prefix).group(register),
                _ => register(&mut router),
            }

            let (routes, fallbacks) = router.into_parts();
            files
                .routes
                .extend(routes.into_iter().map(|route| Route { group, ..route }));
            files
                .fallbacks
                .extend(fallbacks.into_iter().map(|fallback| Route { group, ..fallback }));
        }

        files
    }
}

impl std::fmt::Debug for Routing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routing")
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

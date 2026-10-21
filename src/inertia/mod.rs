//! First-party [Inertia](https://inertiajs.com) support: single-page apps
//! with React, Vue or Svelte, routed and rendered by Laravel Omega.
//!
//! Add a `HandleInertiaRequests` middleware to the `web` group:
//!
//! ```
//! use laravel::Request;
//! use laravel::http::MiddlewareConfig;
//! use laravel::inertia::{self, Props, props};
//!
//! pub struct HandleInertiaRequests;
//!
//! impl inertia::Middleware for HandleInertiaRequests {
//!     async fn share(&self, _request: &Request) -> laravel::Result<Props> {
//!         Ok(props! { name => laravel::config().app.name.clone() })
//!     }
//! }
//!
//! fn configure(middleware: &mut MiddlewareConfig) {
//!     middleware.web(|web| {
//!         web.append(inertia::middleware(HandleInertiaRequests));
//!     });
//! }
//! ```
//!
//! Handlers then render pages with [`render`]:
//!
//! ```no_run
//! use laravel::inertia::{self, Response, props};
//!
//! pub async fn show() -> laravel::Result<Response> {
//!     inertia::render("Users/Show", props! { name => "Taylor" })
//! }
//! ```
//!
//! [`flash`] and [`location`] work the same way. For everything else, take
//! the request's [`Inertia`] as a handler argument.
//!
//! By convention, first visits render the [view](mod@crate::view) `app`, at
//! `resources/views/app.html`, as the root view. Assets come from Vite, and
//! the asset version is a hash of Vite's build manifest. Pages are
//! server-side rendered when [`config::Inertia::ssr`](crate::config::Inertia::ssr)
//! is on, as with `INERTIA_SSR=true`.

use std::any::{TypeId, type_name};
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::body::Body;
use axum::response::IntoResponse;
use http::request::Parts;

use ::inertia::axum::InertiaLayer;
use ::inertia::ssr::HttpGateway;
pub use ::inertia::testing::AssertablePage;
pub use ::inertia::{
    Config, HttpResponse, Inertia, IntoProp, IntoProps, Page, Paginator, Prop, Props, ProvidesScrollMetadata, Response,
    ScrollMetadata, ValidationErrors, always, deep_merge, defer, lazy, merge, once, optional, props, scroll,
    scroll_with, try_lazy,
};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::exceptions::{ErrorPages, RenderRequest};
use crate::html::escape;
use crate::http::{IntoMiddleware, MiddlewareGroup, Next, Request};
use crate::view::{Html, View, ViewData};

/// Handles Inertia requests. Override its methods to share data with every
/// page and customize how pages are rendered.
///
/// Append it to the `web` group with [`middleware`]:
/// `web.append(inertia::middleware(HandleInertiaRequests))`.
pub trait Middleware: Send + Sync + 'static {
    /// Render the root view, the HTML document that a first visit's page
    /// renders in. By default, the root view is the view `app`, rendered
    /// with [`RootPage::view`]. With the default engine, that view is
    /// `resources/views/app.html`.
    ///
    /// Override this method to render another view or HTML of your own.
    ///
    /// ```
    /// use laravel::inertia::{self, RootPage};
    /// use laravel::view::Html;
    ///
    /// struct HandleInertiaRequests;
    ///
    /// impl inertia::Middleware for HandleInertiaRequests {
    ///     fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
    ///         Ok(Html::raw(format!(
    ///             "<!DOCTYPE html><html><head>{}</head><body>{}</body></html>",
    ///             page.head(),
    ///             page.body()
    ///         )))
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with a server error when the root view can't be rendered, as
    /// with any view.
    fn root_view(&self, page: &RootPage<'_>) -> Result<Html> {
        page.view("app").render()
    }

    /// The asset version. When a client runs another version, its next
    /// visit is a full page load. Defaults to a hash of Vite's build manifest.
    fn version(&self) -> Option<String> {
        None
    }

    /// Props shared with every page, such as the application's name or the
    /// signed-in user.
    ///
    /// This method runs on every request through this middleware, before the
    /// handler and before middleware that run after this one. Make values
    /// that depend on the handler's work, or that are expensive, [`lazy`].
    /// Lazy values are computed when a page renders.
    ///
    /// ```
    /// use laravel::Request;
    /// use laravel::inertia::{self, Props, props};
    ///
    /// struct HandleInertiaRequests;
    ///
    /// impl inertia::Middleware for HandleInertiaRequests {
    ///     async fn share(&self, request: &Request) -> laravel::Result<Props> {
    ///         let session = request.session()?.clone();
    ///
    ///         Ok(props! {
    ///             status => session.get::<String>("status"),
    ///             cartCount => inertia::lazy(move || async move {
    ///                 session.get::<Vec<String>>("cart").unwrap_or_default().len()
    ///             }),
    ///         })
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// A failure fails the request. The error renders as errors outside
    /// Inertia do, with the application's error views or the built-in page.
    /// It does not render as [`error_page`](Self::error_page), because that
    /// page would share the same props.
    fn share(&self, request: &Request) -> impl Future<Output = Result<Props>> + Send {
        let _ = request;
        async { Ok(Props::new()) }
    }

    /// Adjust anything else about how pages render, such as encrypting
    /// the history of every page.
    ///
    /// Render the root view with [`root_view`](Self::root_view) rather than
    /// [`Config::root_view`], which `root_view` replaces. Only `root_view`'s
    /// failures reach the application's error handling.
    fn configure(&self, config: Config) -> Config {
        config
    }

    /// The page component that renders errors, such as `Error`, with
    /// `status` and `message` props and the shared props. `None`, the
    /// default, renders errors as they render outside Inertia, with the
    /// application's error views or the built-in page. Requests that expect
    /// JSON still get JSON, and server errors in debug mode still get the
    /// debug page.
    fn error_page(&self) -> Option<&str> {
        None
    }
}

/// Use an Inertia [`Middleware`] as middleware, as tower layers are used
/// with [`layer`](crate::http::layer):
///
/// ```
/// # use laravel::http::MiddlewareGroup;
/// # use laravel::inertia;
/// # struct HandleInertiaRequests;
/// # impl inertia::Middleware for HandleInertiaRequests {}
/// # fn configure(web: &mut MiddlewareGroup) {
/// web.append(inertia::middleware(HandleInertiaRequests));
/// # }
/// ```
///
/// It's still known by its own type, so `web.remove::<HandleInertiaRequests>()`
/// finds it, and `route:list` lists it as `HandleInertiaRequests`.
pub const fn middleware<M: Middleware>(middleware: M) -> Adapter<M> {
    Adapter(middleware)
}

/// Render a page component with its props, as the current request's page.
///
/// ```no_run
/// use laravel::inertia::{self, Response, props};
///
/// pub async fn show() -> laravel::Result<Response> {
///     inertia::render("Users/Show", props! { name => "Taylor" })
/// }
/// ```
///
/// # Errors
///
/// Fails with a server error on routes without Inertia's middleware, such
/// as those of the `api` group.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn render(component: impl Into<String>, props: impl IntoProps) -> Result<Response> {
    Ok(current("laravel::inertia::render()")?.render(component, props))
}

/// Flash data to the next page, in its `flash` field rather than its props,
/// so the browser's history doesn't keep it. Use it for notifications:
///
/// ```no_run
/// use laravel::Redirect;
/// use laravel::inertia;
///
/// pub async fn store() -> laravel::Result<Redirect> {
///     inertia::flash("toast", "User created!")?;
///
///     Ok(Redirect::back())
/// }
/// ```
///
/// # Errors
///
/// Fails as [`render`] does, or when the value can't be serialized to JSON.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn flash(key: impl Into<String>, value: impl serde::Serialize) -> Result<()> {
    let inertia = current("laravel::inertia::flash()")?;
    let key = key.into();
    let value = serde_json::to_value(value).map_err(|error| {
        Error::msg(
            500,
            format!("The Inertia flash data `{key}` can't be serialized: {error}"),
        )
    })?;

    inertia.flash(key, value);
    Ok(())
}

/// Send the browser to a URL with a full page load, such as an external
/// payment page, rather than an Inertia visit.
///
/// # Errors
///
/// Fails as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn location(url: impl AsRef<str>) -> Result<HttpResponse> {
    Ok(current("laravel::inertia::location()")?.location(url))
}

/// The current request's Inertia.
#[track_caller]
fn current(helper: &str) -> Result<Inertia> {
    Context::expect(helper).inertia().ok_or_else(|| {
        Error::msg(
            http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("`{helper}` needs Inertia's middleware: use it in routes of the `web` group, which has it"),
        )
    })
}

/// An Inertia [`Middleware`], adapted into middleware. Create one with
/// [`middleware()`].
// A wrapper avoids a blanket implementation that would prevent adapting closures or other middleware traits...
#[derive(Debug, Clone)]
pub struct Adapter<M>(M);

impl<M: Middleware> IntoMiddleware for Adapter<M> {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of(
            Handle(Arc::new(self.0)),
            [TypeId::of::<M>(), TypeId::of::<Self>()],
            type_name::<M>(),
        )
    }
}

/// Handles requests with an Inertia middleware's settings.
struct Handle<M>(Arc<M>);

impl<M: Middleware> crate::http::Middleware for Handle<M> {
    async fn handle(&self, request: Request, next: Next) -> Result<crate::http::Response> {
        let middleware = &self.0;
        let root_view = AppRootView {
            middleware: Arc::clone(middleware),
            title: request.shared_config().app.name.clone(),
            failure: Arc::default(),
        };
        let failure = Arc::clone(&root_view.failure);

        let layer = InertiaLayer::new(middleware.configure(config(middleware.as_ref(), root_view, &request)))
            .session(|parts| parts.extensions.get::<crate::session::Session>().cloned());
        let shared = middleware.share(&request).await?;
        let error_page = middleware.error_page().map(str::to_owned);

        let handled = OnceLock::new();
        let handled = &handled;

        let response = layer
            .handle_with(
                request.into_http(),
                |mut request| async move {
                    let inertia = request
                        .extensions()
                        .get::<Inertia>()
                        .cloned()
                        .expect("InertiaLayer installs Inertia before calling its handler");
                    if let Some(context) = Context::current() {
                        context.set_inertia(Some(inertia.clone()));
                    }

                    for (key, prop) in shared {
                        inertia.share(key, prop);
                    }

                    if let Some(component) = error_page {
                        request.extensions_mut().insert(error_pages(inertia, component));
                    }

                    let mut response = next.run(Request::from_http(request)).await;
                    if let Some(RenderRequest(parts)) = response.extensions_mut().remove::<RenderRequest>() {
                        let _ = handled.set(parts);
                    }

                    Ok::<_, Infallible>(response.into_http())
                },
                |error| render_prop_failure(Error::from_boxed(error.into_inner()), handled.get()),
            )
            .await;
        if let Some(context) = Context::current() {
            context.set_inertia(None);
        }

        // Inertia's root view can't return an error, so defer failures to the normal exception boundary...
        if let Some(error) = failure.lock().unwrap_or_else(PoisonError::into_inner).take() {
            return Err(error);
        }

        let response = crate::http::Response::from_http(response.unwrap_or_else(|never| match never {}));

        crate::http::middleware::cache::tag_rendered(response).await
    }
}

/// Render a prop's failure the way the boundary around the page's handler
/// would have rendered the handler's failure. It uses the request the
/// handler got and the application's error pages, which may be Inertia
/// pages themselves. A prop's error may be a `laravel::Error` with a status
/// of its own, such as an `abort(404)`.
fn render_prop_failure(error: Error, request: Option<&Arc<http::request::Parts>>) -> axum::response::Response {
    match (Context::current(), request) {
        (Some(context), Some(parts)) => {
            let request = Request::from_http(http::Request::from_parts(Parts::clone(parts), Body::empty()));
            context.exceptions().respond(Arc::new(error), &request)
        }
        _ => error.into_response(),
    }
}

/// Renders the root view with the application's middleware, keeping a
/// failure for [`Handle`] to return.
struct AppRootView<M> {
    middleware: Arc<M>,
    title: String,
    failure: Arc<Mutex<Option<Error>>>,
}

impl<M: Middleware> ::inertia::RootView for AppRootView<M> {
    fn render(&self, view: &::inertia::View<'_>) -> String {
        let page = RootPage {
            view,
            title: &self.title,
        };
        match self.middleware.root_view(&page) {
            Ok(html) => html.into_string(),
            Err(error) => {
                *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                String::new()
            }
        }
    }
}

/// A first visit's page: its body, head elements and data for the root view.
pub struct RootPage<'a> {
    view: &'a ::inertia::View<'a>,
    title: &'a str,
}

impl RootPage<'_> {
    /// The page: its component, props, URL and asset version.
    #[must_use]
    pub const fn page(&self) -> &Page {
        self.view.page
    }

    /// The page's `<head>` elements. These are the elements SSR rendered, or
    /// else a `<title>` with the application's name for the client to replace.
    pub fn head(&self) -> Html {
        if self.view.ssr {
            Html::raw(self.view.head)
        } else {
            Html::raw(format!("<title>{}</title>", escape(self.title)))
        }
    }

    /// The page itself, with its data and the element the app mounts in.
    /// The element is server-side rendered when SSR is on.
    pub fn body(&self) -> Html {
        Html::raw(self.view.body)
    }

    /// Whether the page was server-side rendered.
    #[must_use]
    pub const fn ssr(&self) -> bool {
        self.view.ssr
    }

    /// The data for the root view only, from
    /// [`Response::with_view_data`].
    #[must_use]
    pub const fn view_data(&self) -> &serde_json::Map<String, serde_json::Value> {
        self.view.data
    }

    /// A view to render as the root view, with the page as data:
    ///
    /// - `page`: the page, as in `{{ page.component }}`.
    /// - `inertia`: the page itself, as markup.
    /// - `inertia_head`: its head, as markup.
    /// - The response's [view data](Response::with_view_data).
    ///
    /// ```html
    /// <head>
    ///   {{ vite("resources/js/app.tsx", "resources/js/pages/" ~ page.component ~ ".tsx") }}
    ///   {{ inertia_head }}
    /// </head>
    /// <body>
    ///   {{ inertia }}
    /// </body>
    /// ```
    pub fn view(&self, name: &str) -> View {
        let mut data = ViewData::new();
        for (key, value) in self.view.data {
            data.insert(key.as_str(), value);
        }
        data.insert("page", self.view.page);

        crate::view::view(name, data)
            .with_html("inertia", self.body())
            .with_html("inertia_head", self.head())
    }
}

impl fmt::Debug for RootPage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootPage")
            .field("component", &self.view.page.component)
            .field("ssr", &self.view.ssr)
            .finish_non_exhaustive()
    }
}

/// Errors rendered as the page component, through the request's Inertia.
fn error_pages(inertia: Inertia, component: String) -> ErrorPages {
    ErrorPages(Arc::new(move |status, message| {
        let props = props! { status => status.as_u16(), message };

        (status, inertia.render(component.as_str(), props)).into_response()
    }))
}

/// The conventional configuration: the application's root view, Vite's
/// manifest as the asset version, and SSR when enabled.
///
/// The configuration checks the manifest, Vite's hot file and the SSR bundle
/// for changes only in debug mode. In production they change only with a
/// deploy, which restarts the application. Each is therefore read once
/// instead of checked on every render.
///
/// The configuration is built per request, so middleware overrides can use
/// request-local state.
fn config<T: Middleware>(middleware: &T, root_view: AppRootView<T>, request: &Request) -> Config {
    let settings = request.shared_config();
    let vite = crate::view::assets(&settings);

    let config = Config::new().root_view(root_view);

    let config = match middleware.version() {
        Some(version) => config.version(version),
        None => config.version_with(move || vite.manifest_hash().unwrap_or_default()),
    };

    if settings.inertia.ssr {
        config.ssr(
            HttpGateway::new()
                .hot_file(settings.app.public_path("hot"))
                .bundle(settings.app.base_path.join("bootstrap/ssr/app.js"))
                .watch(settings.app.debug),
        )
    } else {
        config
    }
}

/// Inertia keeps its flash data and validation errors in Laravel Omega's session.
impl ::inertia::Session for crate::session::Session {
    async fn get(&self, key: &str) -> Option<serde_json::Value> {
        Self::get(self, key)
    }

    async fn put(&self, key: &str, value: serde_json::Value) {
        Self::put(self, key, value);
    }

    async fn pull(&self, key: &str) -> Option<serde_json::Value> {
        let stored: Option<serde_json::Value> = Self::pull(self, key);
        if key != ::inertia::session::key::ERRORS {
            return stored;
        }

        let Some(flashed) = Self::pull::<serde_json::Map<String, serde_json::Value>>(self, "errors") else {
            return stored;
        };

        let mut bags = stored.and_then(|value| value.as_object().cloned()).unwrap_or_default();
        for (form, errors) in flashed {
            let (Some(stored), Some(errors)) = (
                bags.entry(form)
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut(),
                errors.as_object(),
            ) else {
                continue;
            };
            for (field, messages) in errors {
                let stored = stored.entry(field).or_insert_with(|| serde_json::json!([]));
                if let (Some(stored), Some(messages)) = (stored.as_array_mut(), messages.as_array()) {
                    stored.extend(messages.iter().cloned());
                }
            }
        }

        Some(serde_json::Value::Object(bags))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct HandleInertiaRequests;

    impl Middleware for HandleInertiaRequests {}

    fn group() -> MiddlewareGroup {
        MiddlewareGroup::new().with(middleware(HandleInertiaRequests))
    }

    #[test]
    fn adapted_middleware_is_listed_by_its_own_type() {
        assert!(group().names().eq([type_name::<HandleInertiaRequests>()]));
    }

    #[test]
    fn adapted_middleware_is_removed_by_its_own_type() {
        let mut group = group();
        group.remove::<HandleInertiaRequests>();

        assert!(group.is_empty());
    }

    #[test]
    fn adapted_middleware_is_removed_by_the_adapter_type() {
        let mut group = group();
        group.remove::<Adapter<HandleInertiaRequests>>();

        assert!(group.is_empty());
    }
}

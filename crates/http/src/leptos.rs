//! Leptos handlers registered through Laravel's routing and middleware pipeline.

use axum::extract::Request;
use axum::response::IntoResponse;
use leptos::prelude::{IntoView, LeptosOptions, provide_context, use_context};
use leptos_router::{Method, SsrMode};

pub use leptos_axum::{AxumRouteListing, ResponseOptions, generate_route_list, redirect};

use crate::context::Context;
use crate::routing::Router;

/// Run Laravel operations in the request context, including inside Leptos resources.
///
/// Leptos may spawn resource futures independently of Laravel's request task. This carries
/// the original application context into those futures, without changing Leptos's executor.
///
/// # Panics
///
/// Panics outside a Laravel request or a Leptos owner created by this integration.
pub async fn scope<F: Future>(future: F) -> F::Output {
    let context = Context::current()
        .or_else(use_context::<Context>)
        .expect("Leptos Laravel operations need a Laravel request context");
    context.scope(future).await
}

/// Extract Laravel request services inside a component, resource, or server function.
///
/// # Errors
///
/// Returns Leptos's extraction error when request parts are absent or the extractor rejects them.
///
/// # Panics
///
/// Panics without a Laravel request context, as [`scope`] does.
pub async fn extract<T>() -> Result<T, leptos::server_fn::error::ServerFnErrorErr>
where
    T: axum::extract::FromRequestParts<()> + Send + 'static,
    T::Rejection: std::fmt::Debug,
{
    scope(leptos_axum::extract::<T>()).await
}

impl Router {
    /// Register Leptos pages using their native rendering modes.
    ///
    /// Register these in `routing.web` to use Laravel's sessions and CSRF protection.
    /// Register server functions separately with [`Self::leptos_server_functions`], so they
    /// can have their own authentication and authorization middleware.
    ///
    /// # Panics
    ///
    /// Panics for static-generation routes. This integration serves request-time SSR.
    pub fn leptos_routes<IV>(
        &mut self,
        options: &LeptosOptions,
        paths: Vec<AxumRouteListing>,
        shell: impl Fn() -> IV + Clone + Send + Sync + 'static,
    ) where
        IV: IntoView + 'static,
    {
        self.leptos_routes_with_context(options, paths, || {}, shell);
    }

    /// Register pages with additional native Leptos context, provided for each render.
    ///
    /// # Panics
    ///
    /// Panics for static-generation routes, as [`Self::leptos_routes`] does.
    pub fn leptos_routes_with_context<IV>(
        &mut self,
        options: &LeptosOptions,
        paths: Vec<AxumRouteListing>,
        context: impl Fn() + Clone + Send + Sync + 'static,
        shell: impl Fn() -> IV + Clone + Send + Sync + 'static,
    ) where
        IV: IntoView + 'static,
    {
        for listing in paths {
            assert!(
                !matches!(listing.mode(), SsrMode::Static(_)),
                "Laravel Leptos routes require request-time SSR"
            );
            let options = options.clone();
            let context = context.clone();
            let mode = listing.mode().clone();
            let shell = shell.clone();
            let methods: Vec<_> = listing.methods().map(http_method).collect();
            self.on(&methods, listing.path(), move |request: Request| {
                let method = match *request.method() {
                    http::Method::POST => Method::Post,
                    http::Method::PUT => Method::Put,
                    http::Method::DELETE => Method::Delete,
                    http::Method::PATCH => Method::Patch,
                    _ => Method::Get,
                };
                let request_context = Context::current().expect("Leptos routes need the Laravel HTTP kernel");
                let context = context.clone();
                let provided_options = options.clone();
                let context = move || {
                    provide_context(request_context.clone());
                    provide_context(provided_options.clone());
                    provide_context(method);
                    context();
                };
                let shell = shell.clone();
                let mode = mode.clone();
                async move {
                    match mode {
                        SsrMode::OutOfOrder => {
                            leptos_axum::render_app_to_stream_with_context(context, shell)(request).await
                        }
                        SsrMode::PartiallyBlocked => {
                            leptos_axum::render_app_to_stream_with_context_and_replace_blocks(context, shell, true)(
                                request,
                            )
                            .await
                        }
                        SsrMode::InOrder => {
                            leptos_axum::render_app_to_stream_in_order_with_context(context, shell)(request).await
                        }
                        SsrMode::Async => {
                            leptos_axum::render_app_async_stream_with_context(context, shell)(request).await
                        }
                        SsrMode::Static(_) => unreachable!("static routes rejected during registration"),
                    }
                }
            });
        }
    }

    /// Register typed server functions at their declared paths and HTTP methods.
    ///
    /// Call inside `routing.web` so Laravel validates CSRF tokens before dispatching a
    /// state-changing function. A server function's declared prefix is already part of its
    /// path; do not add another Laravel route-group prefix.
    pub fn leptos_server_functions(&mut self) {
        self.leptos_server_functions_with_context(|| {});
    }

    /// Register server functions with context also supplied to the application's SSR pages.
    ///
    /// # Panics
    ///
    /// The handler panics if invoked outside Laravel's HTTP kernel.
    pub fn leptos_server_functions_with_context(&mut self, context: impl Fn() + Clone + Send + Sync + 'static) {
        for (path, method) in leptos::server_fn::axum::server_fn_paths() {
            let context = context.clone();
            self.on(&[method], path, move |request: Request| {
                let context = context.clone();
                let request_context = Context::current().expect("Leptos routes need the Laravel HTTP kernel");
                async move {
                    leptos_axum::handle_server_fns_with_context(
                        move || {
                            provide_context(request_context.clone());
                            context();
                        },
                        request,
                    )
                    .await
                    .into_response()
                }
            });
        }
    }
}

fn http_method(method: Method) -> http::Method {
    match method {
        Method::Get => http::Method::GET,
        Method::Post => http::Method::POST,
        Method::Put => http::Method::PUT,
        Method::Delete => http::Method::DELETE,
        Method::Patch => http::Method::PATCH,
    }
}

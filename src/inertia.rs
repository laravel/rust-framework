//! [Inertia](https://inertiajs.com) lets you build a single-page app with React, Vue, or Svelte
//! while your Rust handlers keep the routing, controllers, and data.
//!
//! This module provides the [`Middleware`] trait for sharing props and configuring pages,
//! [`render`], [`flash`], and [`location`] for handlers, prop helpers such as [`lazy`] and
//! [`defer`], and live props with [`on`]. See the
//! [Inertia guide](https://github.com/laravel/rust-framework/blob/1.x/docs/inertia.md).
//!
//! Add a `HandleInertiaRequests` middleware to the `web` group:
//!
//! ```
//! use laravel::http::{MiddlewareConfig, Request};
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
//! [`flash`] and [`location`] work the same way. For everything else, take the request's
//! [`Inertia`] as a handler argument.
//!
//! By default, first visits render the [view](mod@crate::view) `app`, at
//! `resources/views/app.html`, as the root view. Assets come from Vite, and the asset version is
//! a hash of Vite's build manifest. Pages are server-side rendered when
//! [`config::inertia::Inertia::ssr`](crate::config::inertia::Inertia::ssr) is on, as with
//! `INERTIA_SSR=true`.

#[doc(inline)]
pub use laravel_http::inertia::{
    Adapter, AssertablePage, ChannelType, Config, HttpResponse, Inertia, IntoProp, IntoProps, LiveChannel,
    LiveListener, Middleware, Page, Prop, Props, ProvidesScrollMetadata, Response, RootPage, ScrollMetadata,
    ValidationErrors, always, deep_merge, defer, flash, lazy, live, location, merge, middleware, on, on_channel, once,
    optional, props, render, scroll, scroll_with, try_lazy,
};

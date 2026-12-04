//! Server-rendered Rust applications with Leptos, using Laravel's routes and web middleware.
//!
//! Enable the `leptos` feature and register pages and server functions in `routing.web`.
//! See the [Leptos guide](https://github.com/laravel/rust-framework/blob/0.x/docs/leptos.md).
//!
//! ```no_run
//! use laravel::Application;
//! use leptos::prelude::*;
//!
//! let options = LeptosOptions::builder().output_name("app").build();
//! let paths = laravel::leptos::generate_route_list(|| view! { <p>"Hello"</p> });
//! let app = Application::configure()
//!     .with_routing(move |routing, _| {
//!         routing.web(move |route| {
//!             route.leptos_routes(&options, paths, || view! { <p>"Hello"</p> });
//!             route.leptos_server_functions();
//!         });
//!     })
//!     .create();
//! ```

pub use laravel_http::leptos::*;

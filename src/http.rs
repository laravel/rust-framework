//! Requests, responses, and middleware for the routes your application serves, and the
//! [`client`] for the requests it sends.
//!
//! A handler receives a [`Request`], or extractors such as [`Json`], and returns anything that
//! implements [`IntoResponse`]: a string, [`Json`], a [`Redirect`], a [`Download`], a
//! [`Streamed`] body, or a [`Response`] you build. [`Middleware`] runs around handlers, and
//! [`MiddlewareConfig`] holds the application's global middleware and route groups.
//!
//! ```
//! use laravel::http::{Json, Request};
//! use serde_json::{Value, json};
//!
//! pub async fn show(request: Request) -> Json<Value> {
//!     Json(json!({ "path": request.path() }))
//! }
//! ```
//!
//! The [requests](https://github.com/laravel/rust-framework/blob/1.x/docs/requests.md),
//! [responses](https://github.com/laravel/rust-framework/blob/1.x/docs/responses.md), and
//! [middleware](https://github.com/laravel/rust-framework/blob/1.x/docs/middleware.md) guides
//! cover each in depth.

#[doc(inline)]
pub use laravel_http::http::*;

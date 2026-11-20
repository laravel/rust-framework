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

pub mod client;
mod download;
pub(crate) mod file;
pub(crate) mod input;
mod into_response;
mod json;
pub mod middleware;
pub(crate) mod redirect;
pub(crate) mod request;
pub(crate) mod request_id;
mod response;
pub(crate) mod response_headers;
pub mod sse;
pub(crate) use laravel_core::http::status;
mod streamed;
mod success;
pub(crate) mod typed;
pub(crate) mod upload;

pub use http::{HeaderMap, HeaderValue, Method, StatusCode, header};

pub use self::download::Download;
pub use self::file::File;
pub use self::into_response::IntoResponse;
pub use self::json::Json;
#[doc(hidden)]
pub use self::middleware::pipeline::{__MiddlewareResult, __extract};
pub use self::middleware::pipeline::{
    IntoMiddleware, Layer, Middleware, MiddlewareConfig, MiddlewareGroup, Next, layer,
};
pub use self::redirect::Redirect;
pub use self::request::Request;
pub use self::request_id::RequestId;
pub use self::response::Response;
pub use self::status::IntoStatusCode;
pub use self::streamed::{ClientGone, JsonStream, Sender, Streamed};
pub use self::success::{Created, NoContent};
pub use self::upload::{PendingStore, UploadedFile};
/// Turn an async function into middleware.
///
/// The function takes `request: Request, next: Next` and returns a `Response`, or a
/// `laravel::Result<Response>` when it can fail, as [`Middleware::handle`] does.
///
/// Arguments before `request` come from the request, the same way a handler's arguments do:
/// [`Inject<T>`](crate::container::Inject) services, [`Section<T>`](struct@crate::config::Section)
/// config sections, route [`Params<T>`](crate::routing::Params), or your own extractors. If one
/// can't be extracted, the function doesn't run, and the response is the rejection.
///
/// The attribute turns the function into a struct with the same name. You attach, remove, and
/// list it like any other middleware:
///
/// ```
/// use laravel::container::Inject;
/// use laravel::http::{Next, Request, Response, middleware};
/// use laravel::routing::Router;
///
/// pub struct Maintenance;
/// impl Maintenance { fn is_down(&self) -> bool { false } }
///
/// /// Respond with a `503` while the application is down for maintenance.
/// #[middleware]
/// pub async fn check_maintenance(maintenance: Inject<Maintenance>, request: Request, next: Next) -> laravel::Result<Response> {
///     laravel::abort_if(maintenance.is_down(), 503)?;
///
///     Ok(next.run(request).await)
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/", || async { "Hello" }).middleware(check_maintenance);
///     route.get("/up", || async { "Up" }).without_middleware::<check_maintenance>();
/// }
/// ```
///
/// Arguments after `next` are parameters, which come from the route. To attach the middleware,
/// call its name with the parameters, in the order you declare them. They become the struct's
/// fields, and each request gets a clone:
///
/// ```
/// use laravel::http::{Next, Request, Response, middleware};
/// use laravel::routing::Router;
///
/// #[derive(Clone, Copy, PartialEq)]
/// pub enum Role {
///     Editor,
///     Admin,
/// }
///
/// # fn role_of(_: &Request) -> Role { Role::Admin }
/// #[middleware]
/// pub async fn ensure_role(request: Request, next: Next, role: Role) -> laravel::Result<Response> {
///     laravel::abort_unless(role_of(&request) == role, 403)?;
///
///     Ok(next.run(request).await)
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/drafts", || async { "Drafts" }).middleware(ensure_role(Role::Editor));
///     route.get("/settings", || async { "Settings" }).middleware(ensure_role(Role::Admin));
/// }
/// ```
///
/// ```compile_fail
/// #[laravel::http::middleware]
/// async fn invalid(request: laravel::http::Request) -> laravel::Result<laravel::http::Response> {
///     unimplemented!()
/// }
/// ```
pub use laravel_rust_macros::middleware;

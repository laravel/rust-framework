//! HTTP: requests, responses and middleware, and the `client` for outgoing requests.

pub mod client;
mod download;
pub(crate) mod file;
pub(crate) mod input;
pub mod middleware;
pub(crate) mod redirect;
pub(crate) mod request;
pub(crate) mod request_id;
mod response;
pub(crate) mod response_headers;
pub mod sse;
mod status;
mod streamed;
mod success;
pub(crate) mod typed;
pub(crate) mod upload;

pub use axum::Json;
pub use axum::response::IntoResponse;
/// The `http` crate's response, which [`IntoResponse`] returns, as Axum and
/// tower use it. Laravel Omega's own response type is [`Response`].
pub use axum::response::Response as HttpResponse;
pub use http::{HeaderMap, HeaderValue, Method, StatusCode, header};

pub use self::download::Download;
pub use self::file::File;
pub use self::middleware::{IntoMiddleware, Layer, Middleware, MiddlewareConfig, MiddlewareGroup, Next, layer};
pub use self::redirect::Redirect;
pub use self::request::Request;
pub use self::request_id::RequestId;
pub use self::response::Response;
pub use self::response_headers::ResponseExt;
pub use self::status::IntoStatusCode;
pub use self::streamed::{ClientGone, JsonStream, Sender, Streamed};
pub use self::success::{Created, NoContent};
pub use self::upload::{PendingStore, UploadedFile};
pub use crate::view::Html;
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
pub use laravel_omega_macros::middleware;

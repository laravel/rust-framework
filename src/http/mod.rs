//! HTTP: requests, responses and middleware, and the `client` for outgoing requests.

#[cfg(feature = "http-client")]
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
pub(crate) mod typed;
pub(crate) mod upload;

pub use axum::Json;
pub use axum::response::IntoResponse;
/// The `http` crate's response, which [`IntoResponse`] returns, as Axum and
/// tower use it. Laravel Omega's own is [`Response`].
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
pub use self::upload::UploadedFile;
pub use crate::view::Html;

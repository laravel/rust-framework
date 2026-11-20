//! Outgoing HTTP requests, for when your application calls another service's API, such as
//! GitHub's or a payment provider's, and fakes of those requests for tests.
//!
//! Start a request with a verb, chain its options, and await it:
//!
//! ```no_run
//! use laravel::http::client;
//! use laravel::time::ToSpan;
//! # #[derive(serde::Deserialize)] struct User { name: String }
//!
//! # async fn example(token: &str) -> laravel::Result<()> {
//! let user: User = client::get("https://api.github.com/user")
//!     .token(token)
//!     .accept_json()
//!     .ensure_successful()
//!     .await?
//!     .json()?;
//!
//! client::post("https://example.com/users")
//!     .json(serde_json::json!({ "name": "Steve" }))
//!     .retry(3, 100.milliseconds())
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! Awaiting a request returns its [`Response`] with the body already read, whatever its status,
//! unless the request asked to [`ensure_successful`](PendingRequest::ensure_successful). Errors
//! are [`Error`]s, which convert into [`laravel::Error`](crate::Error) with `?`.
//!
//! Module helpers send each request with the application's [`Client`], looked up at send time.
//! An explicitly constructed client can start requests too, using its own settings and shared
//! connections. Both work wherever the application's other helpers do, and [`fake`] answers both
//! in tests. See the [HTTP client guide](https://github.com/laravel/rust-framework/blob/1.x/docs/http-client.md).

mod attachment;
mod body;
mod error;
mod fake;
mod pending;
mod request;
mod response;
mod retry;
mod sending;
mod service;
mod stream;
mod template;

use http::Method;

pub use self::attachment::Attachment;
pub(crate) use self::error::is_permanent_status;
pub use self::error::{ConnectionError, DecodeError, Error, InvalidRequest};
pub(crate) use self::fake::Fakes;
pub use self::fake::{FakeHandler, FakeResponse, HttpFake, Sequence, failed_connection, fake, response, sequence};
pub use self::pending::PendingRequest;
pub use self::request::{Request, SentFile};
pub use self::response::Response;
pub use self::retry::Backoff;
pub use self::service::Client;
pub(crate) use self::service::ClientServiceProvider;
pub use self::stream::{ServerSentEvent, StreamedResponse};
/// The [reqwest](https://docs.rs/reqwest) crate the client is built on, for naming its types in
/// [`configure_transport`](Client::configure_transport) callbacks.
///
/// TLS uses rustls with its `ring` crypto provider, which Laravel installs for the whole
/// process unless the application installed one first. To use a reqwest feature that Laravel
/// doesn't enable, add `reqwest = { version = "0.13", default-features = false, features =
/// ["rustls-no-provider"] }` and that feature to the application's dependencies. Avoid reqwest's
/// `rustls` feature, which adds the `aws-lc-rs` provider and its C library.
pub use reqwest;

/// Start a `GET` request.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let response = laravel::http::client::get("https://example.com/users")
///     .query([("page", 2)])
///     .await?;
/// # Ok(()) }
/// ```
pub fn get(url: impl Into<String>) -> PendingRequest {
    request(Method::GET, url)
}

/// Start a `HEAD` request.
pub fn head(url: impl Into<String>) -> PendingRequest {
    request(Method::HEAD, url)
}

/// Start a `POST` request. Give it a body with [`json`](PendingRequest::json),
/// [`form`](PendingRequest::form) or [`body`](PendingRequest::body).
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// laravel::http::client::post("https://example.com/users")
///     .json(serde_json::json!({ "name": "Taylor" }))
///     .await?;
/// # Ok(()) }
/// ```
pub fn post(url: impl Into<String>) -> PendingRequest {
    request(Method::POST, url)
}

/// Start a `PUT` request.
pub fn put(url: impl Into<String>) -> PendingRequest {
    request(Method::PUT, url)
}

/// Start a `PATCH` request.
pub fn patch(url: impl Into<String>) -> PendingRequest {
    request(Method::PATCH, url)
}

/// Start a `DELETE` request.
pub fn delete(url: impl Into<String>) -> PendingRequest {
    request(Method::DELETE, url)
}

/// Start a request with any method.
///
/// ```no_run
/// use laravel::http::Method;
///
/// # async fn example() -> laravel::Result<()> {
/// laravel::http::client::request(Method::OPTIONS, "https://example.com").await?;
/// # Ok(()) }
/// ```
pub fn request(method: Method, url: impl Into<String>) -> PendingRequest {
    PendingRequest::new().request(method, url)
}

/// Start a reusable request whose relative URLs resolve against `url`. Configure it once, then
/// start each request from it with a verb:
///
/// ```no_run
/// use laravel::http::client::{self, PendingRequest};
/// # #[derive(serde::Deserialize)] struct User;
///
/// fn github(token: &str) -> PendingRequest {
///     client::base_url("https://api.github.com")
///         .token(token)
///         .accept_json()
///         .ensure_successful()
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// let github = github("secret");
/// let user: User = github.get("/user").await?.json()?;
/// let repos: Vec<User> = github.get("/user/repos").await?.json()?;
/// # Ok(()) }
/// ```
pub fn base_url(url: impl Into<String>) -> PendingRequest {
    PendingRequest::new().base_url(url)
}

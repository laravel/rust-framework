//! `laravel::image`, which the `laravel-rust` package documents.

mod codec;
mod error;
mod pending;
mod process;
mod processed;
mod source;
mod store;
mod transform;

use std::path::PathBuf;

use bytes::Bytes;

pub use self::error::InvalidImage;
pub use self::pending::PendingImage;
pub use self::processed::Image;
use self::source::Source;
pub use self::store::PendingStore;

/// Reads an image from its encoded bytes, such as the body of a request.
///
/// ```no_run
/// # async fn example(contents: Vec<u8>) -> laravel::Result<()> {
/// let thumbnail = laravel::image::from_bytes(contents).cover(200, 200).to_webp().await?;
/// # Ok(()) }
/// ```
pub fn from_bytes(bytes: impl Into<Bytes>) -> PendingImage {
    PendingImage::new(Source::Bytes(bytes.into()))
}

/// Reads an image from its Base64-encoded bytes. Awaiting the image fails with [`InvalidImage`]
/// when the text isn't standard Base64.
pub fn from_base64(base64: impl Into<String>) -> PendingImage {
    PendingImage::new(Source::Base64(base64.into()))
}

/// Reads an image from a file. A relative path is relative to the current directory. To read an
/// image from a storage disk, use [`Disk::image`](crate::storage::Disk::image) instead.
pub fn from_path(path: impl Into<PathBuf>) -> PendingImage {
    PendingImage::new(Source::Path(path.into()))
}

/// Downloads an image with the [HTTP client](crate::http::client). Awaiting the image fails when
/// the response's status isn't successful, as
/// [`ensure_successful`](crate::http::client::PendingRequest::ensure_successful) does, and the
/// client's fakes answer the request in tests.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let path = laravel::image::from_url("https://example.com/photo.jpg")
///     .scale(1200, None)
///     .to_webp()
///     .store("photos")
///     .await?;
/// # Ok(()) }
/// ```
pub fn from_url(url: impl Into<String>) -> PendingImage {
    PendingImage::new(Source::Url(url.into()))
}

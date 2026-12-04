//! A processed image.

use std::fmt;

use base64::Engine as _;
use bytes::Bytes;

use super::codec::Format;
use super::store::{PendingStore, Stored};
use crate::http::{IntoResponse, Response, header};

/// A processed image: its encoded bytes, its format, and its size. Awaiting a
/// [`PendingImage`](super::PendingImage) returns one.
///
/// ```no_run
/// # async fn example(contents: Vec<u8>) -> laravel::Result<()> {
/// let image = laravel::image::from_bytes(contents).scale(800, None).await?;
///
/// let (width, height) = image.dimensions();
/// let data_uri = image.to_data_uri();
/// let path = image.store("photos").await?;
/// # Ok(()) }
/// ```
///
/// A handler may return an image, as a response with the image's content type.
#[derive(Clone)]
pub struct Image {
    bytes: Bytes,
    format: Format,
    width: u32,
    height: u32,
}

impl Image {
    pub(super) fn new(bytes: Bytes, format: Format, width: u32, height: u32) -> Self {
        Self {
            bytes,
            format,
            width,
            height,
        }
    }

    /// The image's encoded bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// The image's encoded bytes, without copying them.
    #[must_use]
    pub fn into_bytes(self) -> Bytes {
        self.bytes
    }

    /// The image's encoded bytes, in standard Base64.
    #[must_use]
    pub fn to_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    /// The image as a `data:` URI, such as `data:image/webp;base64,UklGR...`, for an `<img>` tag's
    /// `src`.
    #[must_use]
    pub fn to_data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime_type(), self.to_base64())
    }

    /// The image's width, in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The image's height, in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The image's width and height, in pixels.
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The image's MIME type, such as `image/webp`.
    #[must_use]
    pub fn mime_type(&self) -> &'static str {
        self.format.mime_type()
    }

    /// The extension for the image's format, such as `webp`. A JPEG image's is `jpg`.
    #[must_use]
    pub fn extension(&self) -> &'static str {
        self.format.extension()
    }

    /// Stores the image in a directory of the default disk, under a random 40-character name with
    /// the image's [`extension`](Self::extension), and returns its path. To use another disk, call
    /// `.disk("s3")` before awaiting.
    ///
    /// # Errors
    ///
    /// Awaiting fails when the disk isn't configured, the directory is invalid, or the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn store(&self, directory: impl Into<String>) -> PendingStore {
        PendingStore::new(Stored::Processed(self.clone()), directory.into(), None)
    }

    /// Stores the image as `directory/name` on the default disk, and returns its path. To use
    /// another disk, call `.disk("s3")` before awaiting.
    ///
    /// # Errors
    ///
    /// Fails as [`store`](Self::store) does, and when the name is invalid.
    ///
    /// # Panics
    ///
    /// Panics as [`store`](Self::store) does.
    #[track_caller]
    pub fn store_as(&self, directory: impl Into<String>, name: impl Into<String>) -> PendingStore {
        PendingStore::new(Stored::Processed(self.clone()), directory.into(), Some(name.into()))
    }
}

impl IntoResponse for Image {
    fn into_response(self) -> Response {
        ([(header::CONTENT_TYPE, self.mime_type())], self.bytes).into_response()
    }
}

/// Leaves out the bytes.
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("mime_type", &self.mime_type())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("size", &self.bytes.len())
            .finish()
    }
}

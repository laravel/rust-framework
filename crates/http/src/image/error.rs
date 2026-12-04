use std::fmt;

use crate::Error;

/// The error for an image that Laravel can't process, such as a file that isn't an image, an image
/// with corrupt data, or an image over the [pixel limit](super::PendingImage::max_megapixels).
/// When a handler returns it, it is reported as a server error.
///
/// Match it with `error.is::<InvalidImage>()` to answer a user's upload with an error of your own.
///
/// ```no_run
/// use laravel::http::UploadedFile;
/// use laravel::image::InvalidImage;
///
/// # async fn example(avatar: UploadedFile) -> laravel::Result<()> {
/// let path = match avatar.image().cover(400, 400).store("avatars").await {
///     Err(error) if error.is::<InvalidImage>() => return Err(laravel::abort(422)),
///     stored => stored?,
/// };
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct InvalidImage {
    reason: String,
}

impl InvalidImage {
    /// Why Laravel can't process the image, such as `it isn't a JPEG, PNG, GIF, BMP, or WebP image`.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for InvalidImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the image can't be processed: {}", self.reason)
    }
}

impl std::error::Error for InvalidImage {}

#[track_caller]
pub(super) fn invalid(reason: impl Into<String>) -> Error {
    Error::new(500, InvalidImage { reason: reason.into() })
}

#[track_caller]
pub(super) fn unsupported() -> Error {
    invalid("it isn't a JPEG, PNG, GIF, BMP, or WebP image")
}

#[track_caller]
pub(super) fn too_many_pixels(width: u32, height: u32, max_pixels: u64) -> Error {
    invalid(format!(
        "it's {width} by {height} pixels, more than the {}-megapixel limit",
        max_pixels / 1_000_000
    ))
}

#[track_caller]
pub(super) fn result_too_large(width: u32, height: u32, max_pixels: u64) -> Error {
    invalid(format!(
        "the result would be {width} by {height} pixels, more than the {}-megapixel limit",
        max_pixels / 1_000_000
    ))
}

#[track_caller]
pub(super) fn file_too_large(limit: u64) -> Error {
    invalid(format!("its file is larger than {} MiB", limit / (1024 * 1024)))
}

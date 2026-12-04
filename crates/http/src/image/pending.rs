//! An image waiting to be processed.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use super::codec::Format;
use super::process::{self, Plan};
use super::processed::Image;
use super::source::Source;
use super::store::{PendingStore, Stored};
use super::transform::Transformation;
use crate::Result;
use crate::http::UploadedFile;
use crate::storage::Disk;

/// An image to read, the transformations to apply to it in order, and the format to encode it in.
/// Nothing is read until you await it, which returns the processed [`Image`], or until you await
/// [`store`](Self::store).
///
/// ```no_run
/// use laravel::http::UploadedFile;
///
/// async fn store_avatar(avatar: UploadedFile) -> laravel::Result<String> {
///     avatar.image().cover(400, 400).to_webp().quality(80).store("avatars").await
/// }
/// ```
///
/// Laravel decodes, transforms, and encodes the image on Tokio's blocking threads, so it doesn't
/// hold up other requests, and processes at most as many images at once as the machine has cores.
/// A photo is turned upright as its EXIF orientation says before any transformation, and without
/// a format, the image keeps the format it was read in.
#[must_use = "an image is not processed until awaited"]
pub struct PendingImage {
    source: Source,
    plan: Plan,
}

impl PendingImage {
    pub(super) fn new(source: Source) -> Self {
        Self {
            source,
            plan: Plan::default(),
        }
    }

    fn transform(mut self, transformation: Transformation) -> Self {
        self.plan.transformations.push(transformation);
        self
    }

    /// Resizes the image to exactly `width` by `height` pixels, changing its proportions if they
    /// differ. A side you leave out as `None` stays as it is.
    ///
    /// ```no_run
    /// # async fn example(contents: Vec<u8>) -> laravel::Result<()> {
    /// let banner = laravel::image::from_bytes(contents).resize(1200, 300).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when both sides are `None`.
    #[track_caller]
    pub fn resize(self, width: impl Into<Option<u32>>, height: impl Into<Option<u32>>) -> Self {
        let (width, height) = (width.into(), height.into());
        assert!(
            width.is_some() || height.is_some(),
            "resize needs a width, a height, or both"
        );

        self.transform(Transformation::Resize(
            width.map(at_least_one),
            height.map(at_least_one),
        ))
    }

    /// Scales the image down to fit within `width` by `height` pixels, keeping its proportions. A
    /// side you leave out as `None` doesn't limit the size, and an image that already fits stays
    /// as it is: `scale` never enlarges an image.
    ///
    /// ```no_run
    /// # async fn example(contents: Vec<u8>) -> laravel::Result<()> {
    /// let photo = laravel::image::from_bytes(contents).scale(1600, None).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when both sides are `None`.
    #[track_caller]
    pub fn scale(self, width: impl Into<Option<u32>>, height: impl Into<Option<u32>>) -> Self {
        let (width, height) = (width.into(), height.into());
        assert!(
            width.is_some() || height.is_some(),
            "scale needs a width, a height, or both"
        );

        self.transform(Transformation::Scale(width.map(at_least_one), height.map(at_least_one)))
    }

    /// Resizes and crops the image to fill exactly `width` by `height` pixels, keeping its
    /// proportions and its center, as a thumbnail does.
    pub fn cover(self, width: u32, height: u32) -> Self {
        self.transform(Transformation::Cover(at_least_one(width), at_least_one(height)))
    }

    /// Resizes the image to fit within `width` by `height` pixels, keeping its proportions, and
    /// centers it on a white canvas of exactly that size.
    pub fn contain(self, width: u32, height: u32) -> Self {
        self.transform(Transformation::Contain(at_least_one(width), at_least_one(height)))
    }

    /// Cuts out the `width` by `height` pixels whose top left corner is `x` pixels from the
    /// image's left and `y` pixels from its top. Any part of that area outside the image is white.
    pub fn crop(self, width: u32, height: u32, x: i32, y: i32) -> Self {
        self.transform(Transformation::Crop {
            width: at_least_one(width),
            height: at_least_one(height),
            x,
            y,
        })
    }

    /// Rotates the image clockwise by `degrees`. A negative angle rotates it counterclockwise. An
    /// angle other than a quarter turn enlarges the image to hold its corners, and fills the new
    /// area with white.
    pub fn rotate(self, degrees: impl Into<f64>) -> Self {
        self.transform(Transformation::Rotate(degrees.into()))
    }

    /// Mirrors the image left to right.
    pub fn flip_horizontally(self) -> Self {
        self.transform(Transformation::FlipHorizontally)
    }

    /// Mirrors the image top to bottom.
    pub fn flip_vertically(self) -> Self {
        self.transform(Transformation::FlipVertically)
    }

    /// Turns the image's colors to shades of gray.
    pub fn grayscale(self) -> Self {
        self.transform(Transformation::Grayscale)
    }

    /// Blurs the image by an `amount` from 0 to 100, where Laravel's usual amount is 5. A larger
    /// amount is clamped to 100.
    pub fn blur(self, amount: u8) -> Self {
        self.transform(Transformation::Blur(amount.min(100)))
    }

    /// Sharpens the image by an `amount` from 0 to 100, where Laravel's usual amount is 10. A
    /// larger amount is clamped to 100.
    pub fn sharpen(self, amount: u8) -> Self {
        self.transform(Transformation::Sharpen(amount.min(100)))
    }

    /// Encodes the image as a JPEG. JPEG has no transparency, so transparent pixels turn white.
    pub fn to_jpeg(mut self) -> Self {
        self.plan.format = Some(Format::Jpeg);
        self
    }

    /// Encodes the image as a PNG, which is lossless.
    pub fn to_png(mut self) -> Self {
        self.plan.format = Some(Format::Png);
        self
    }

    /// Encodes the image as a WebP, which is lossy, or lossless at a [`quality`](Self::quality) of
    /// 100.
    pub fn to_webp(mut self) -> Self {
        self.plan.format = Some(Format::Webp);
        self
    }

    /// Encodes the image as a GIF, with at most 256 colors.
    pub fn to_gif(mut self) -> Self {
        self.plan.format = Some(Format::Gif);
        self
    }

    /// Encodes the image as an uncompressed BMP.
    pub fn to_bmp(mut self) -> Self {
        self.plan.format = Some(Format::Bmp);
        self
    }

    /// The quality of a JPEG or WebP image, from 1 to 100. A higher quality looks better and takes
    /// more bytes. Without one, the quality is 70, as in Laravel. A quality outside the range is
    /// clamped to it.
    ///
    /// A quality alone re-encodes the image in its own format.
    pub fn quality(mut self, quality: u8) -> Self {
        self.plan.quality = Some(quality.clamp(1, 100));
        self
    }

    /// The most pixels the image may have, in millions, before Laravel decodes it. It's 50
    /// megapixels unless you choose otherwise, enough for a 48-megapixel phone photo.
    ///
    /// Laravel reads an image's size from its header and refuses a larger image before decoding
    /// its pixels, so a small file that claims to be enormous can't exhaust the server's memory.
    /// The limit also applies to the result of each transformation.
    pub fn max_megapixels(mut self, megapixels: u32) -> Self {
        self.plan.max_pixels = u64::from(megapixels.max(1)) * 1_000_000;
        self
    }

    /// Calls `callback` with the image when `condition` is true, and returns the image the
    /// callback returns, so a chain can transform the image only sometimes.
    ///
    /// ```no_run
    /// # async fn example(contents: Vec<u8>, square: bool) -> laravel::Result<()> {
    /// let image = laravel::image::from_bytes(contents)
    ///     .when(square, |image| image.cover(600, 600))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn when(self, condition: bool, callback: impl FnOnce(Self) -> Self) -> Self {
        if condition { callback(self) } else { self }
    }

    /// Processes the image and stores it in a directory of the default disk, under a random
    /// 40-character name with the image's extension, and returns its path. To use another disk,
    /// call `.disk("s3")` before awaiting.
    ///
    /// ```no_run
    /// # async fn example(photo: laravel::http::UploadedFile) -> laravel::Result<()> {
    /// let path = photo.image().scale(1600, None).to_webp().store("photos").disk("s3").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting fails when the image can't be read or processed, the disk isn't configured, the
    /// directory is invalid, or the disk can't be written.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn store(self, directory: impl Into<String>) -> PendingStore {
        PendingStore::new(Stored::Pending(self), directory.into(), None)
    }

    /// Processes the image and stores it as `directory/name` on the default disk, and returns its
    /// path. To use another disk, call `.disk("s3")` before awaiting.
    ///
    /// # Errors
    ///
    /// Fails as [`store`](Self::store) does, and when the name is invalid.
    ///
    /// # Panics
    ///
    /// Panics as [`store`](Self::store) does.
    #[track_caller]
    pub fn store_as(self, directory: impl Into<String>, name: impl Into<String>) -> PendingStore {
        PendingStore::new(Stored::Pending(self), directory.into(), Some(name.into()))
    }

    async fn process(self) -> Result<Image> {
        let bytes = self.source.read().await?;

        process::run(bytes, self.plan).await
    }
}

fn at_least_one(side: u32) -> u32 {
    side.max(1)
}

/// Awaiting an image reads it and processes it, and returns the processed [`Image`].
///
/// # Errors
///
/// Fails with [`InvalidImage`](super::InvalidImage) when the bytes aren't an image in a format
/// Laravel reads, their data is corrupt, the image or a transformation's result is over the
/// [pixel limit](PendingImage::max_megapixels), or the file is over 64 MiB. Also fails when the
/// file, upload, disk, or URL can't be read.
///
/// # Panics
///
/// Panics outside an application context.
impl IntoFuture for PendingImage {
    type Output = Result<Image>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    #[track_caller]
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(crate::error::returned_here(self.process()))
    }
}

impl fmt::Debug for PendingImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingImage")
            .field("source", &self.source)
            .field("transformations", &self.plan.transformations)
            .field("format", &self.plan.format)
            .field("quality", &self.plan.quality)
            .field("max_pixels", &self.plan.max_pixels)
            .finish()
    }
}

impl UploadedFile {
    /// Reads the upload as an image, to transform it, encode it, and store it. This is Laravel's
    /// `$request->image('avatar')`.
    ///
    /// ```no_run
    /// use laravel::http::UploadedFile;
    /// use laravel::validation::{Valid, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// #[validate(anyone)]
    /// struct UpdateAvatar {
    ///     #[validate(required, image, max_kilobytes(10240))]
    ///     avatar: UploadedFile,
    /// }
    ///
    /// async fn update_avatar(Valid(form): Valid<UpdateAvatar>) -> laravel::Result<String> {
    ///     form.avatar.image().cover(400, 400).to_webp().store("avatars").await
    /// }
    /// ```
    pub fn image(&self) -> PendingImage {
        PendingImage::new(Source::Upload(self.clone()))
    }
}

impl Disk {
    /// Reads the file at `path` as an image, to transform it, encode it, and store it.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let disk = laravel::storage::disk("s3")?;
    /// let thumbnail = disk.image("photos/beach.jpg").cover(300, 200).to_webp().store("thumbnails").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// Awaiting the image fails with [`NotFound`](crate::storage::NotFound) when the file doesn't
    /// exist.
    pub fn image(&self, path: impl Into<String>) -> PendingImage {
        PendingImage::new(Source::Disk(self.clone(), path.into()))
    }
}

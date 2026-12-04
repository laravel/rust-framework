//! Image manipulation: read an image, transform it, encode it, and store it.
//!
//! Read an image from an upload, a [storage disk](crate::storage::Disk::image), a path, bytes,
//! Base64, or a URL. Then chain the transformations and the format you want, and await the
//! [`PendingImage`] for the processed [`Image`], or await [`store`](PendingImage::store) to save
//! it on a disk:
//!
//! ```no_run
//! use laravel::http::UploadedFile;
//!
//! async fn store_avatar(avatar: UploadedFile) -> laravel::Result<String> {
//!     avatar.image().cover(400, 400).to_webp().quality(80).store("avatars").await
//! }
//! ```
//!
//! Laravel reads JPEG, PNG, GIF, BMP, and WebP images, the formats the `image` validation rule
//! accepts, and writes them too. Images are processed on Tokio's blocking threads, and Laravel
//! refuses an image over a [pixel limit](PendingImage::max_megapixels) before decoding it. To
//! learn more, check out the
//! [image manipulation guide](https://github.com/laravel/rust-framework/blob/0.x/docs/images.md).
//!
//! This module needs the `image` feature.

#[doc(inline)]
pub use laravel_http::image::{
    Image, InvalidImage, PendingImage, PendingStore, from_base64, from_bytes, from_path, from_url,
};

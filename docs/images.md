# Image Manipulation

- [Introduction](#introduction)
- [Installation](#installation)
- [Reading images](#reading-images)
    - [Uploaded files](#uploaded-files)
    - [Storage files](#storage-files)
    - [Other sources](#other-sources)
- [Manipulating images](#manipulating-images)
    - [Resizing images](#resizing-images)
    - [Other transformations](#other-transformations)
    - [Conditional transformations](#conditional-transformations)
- [Encoding images](#encoding-images)
- [Storing images](#storing-images)
- [Inspecting images](#inspecting-images)
- [Returning images from routes](#returning-images-from-routes)
- [Limits and errors](#limits-and-errors)
- [Performance](#performance)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel provides a fluent image manipulation API that allows you to resize, crop, encode, and store images using the same conventions found throughout the framework. The `laravel::image` module works with uploaded files, files on your [storage disks](filesystem.md), local files, remote URLs, and raw image bytes:

```rust
use laravel::storage;

let path = storage::disk("public")?
    .image("avatars/photo.jpg")
    .cover(400, 400)
    .to_webp()
    .quality(80)
    .store("avatars")
    .disk("public")
    .await?;
```

Laravel reads and writes JPEG, PNG, GIF, BMP, and WebP images, the same formats the [`image` validation rule](validation.md#files) accepts.

> [!NOTE]
> Image manipulation can be CPU and memory intensive. Consider processing large images in a [queued job](#performance) instead of during the HTTP request that receives the upload.

<a name="installation"></a>
## Installation

Image manipulation is an optional Cargo feature. Enable `image` on `laravel-rust` in your application's `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "0.1", features = ["image"] }
```

The feature compiles Google's libwebp, the reference WebP encoder, from source, so your build machine needs a C compiler, such as the one Xcode's command line tools, `build-essential`, or Visual Studio's C++ tools provide. Your application's binary doesn't depend on any system library at runtime.

<a name="reading-images"></a>
## Reading images

Every way of reading an image returns a `PendingImage`. Nothing is read until you await the image or one of its storage methods, so you may build the image's transformations first.

<a name="uploaded-files"></a>
### Uploaded files

You may read an uploaded file as an image using its `image` method. Validate the upload with the `image` rule first, so a file that isn't an image is answered with a validation error:

```rust
use laravel::http::UploadedFile;
use laravel::prelude::*;

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateAvatar {
    #[validate(required, image, max_kilobytes(10240))]
    avatar: UploadedFile,
}

pub async fn update(Valid(form): Valid<UpdateAvatar>) -> laravel::Result<Redirect> {
    let path = form
        .avatar
        .image()
        .cover(400, 400)
        .to_webp()
        .store("avatars")
        .disk("public")
        .await?;

    // Save the path on the user...

    Ok(Redirect::back())
}
```

<a name="storage-files"></a>
### Storage files

You may read a file on one of your application's [storage disks](filesystem.md) using the disk's `image` method:

```rust
use laravel::storage;

let image = storage::disk("public")?.image("avatars/photo.jpg");

let image = storage::default_disk()?.image("photos/beach.png");
```

Awaiting an image whose file doesn't exist fails with `storage::NotFound`.

<a name="other-sources"></a>
### Other sources

The `laravel::image` module also reads images from raw bytes, Base64 encoded text, local file paths, and remote URLs:

```rust
use laravel::image;

let image = image::from_bytes(contents);
let image = image::from_base64(base64);
let image = image::from_path("storage/app/avatars/photo.jpg");
let image = image::from_url("https://example.com/photo.jpg");
```

`from_url` downloads the image with the [HTTP client](http-client.md), so a response whose status isn't successful fails the image, and the client's [fakes](http-client.md#testing) answer the request in your tests.

<a name="manipulating-images"></a>
## Manipulating images

Each manipulation method adds a transformation to the image, so you may chain them:

```rust
let image = form.avatar.image().cover(400, 400).sharpen(10);
```

Transformations run in the order you add them, and the image is encoded only once, at the end.

Laravel turns every photo upright as its EXIF orientation says when it reads it, before any transformation runs. So a photo taken with a phone held sideways is resized, cropped, and stored the way it looks.

<a name="resizing-images"></a>
### Resizing images

The `resize` method resizes an image to the given width and height. You may pass `None` for either one to keep that side as it is:

```rust
let image = image.resize(800, 600);
let image = image.resize(800, None);
let image = image.resize(None, 600);
```

The `scale` method scales an image down, keeping its proportions, so that it fits within the given width and height. This method never increases the size of an image:

```rust
let image = image.scale(800, 600);
let image = image.scale(800, None);
let image = image.scale(None, 600);
```

The `cover` method resizes and crops an image to completely cover the given dimensions, keeping the center of the image:

```rust
let image = image.cover(400, 400);
```

The `contain` method resizes an image to fit within the given dimensions while preserving the entire image. The space around the image is filled with white:

```rust
let image = image.contain(400, 400);
```

You may crop an image using the `crop` method. The first two arguments are the width and height of the crop, and the third and fourth are the `x` and `y` coordinates of its top left corner. Any part of the crop outside the image is filled with white:

```rust
let image = image.crop(300, 200, 0, 0);
let image = image.crop(300, 200, 50, 25);
```

Laravel resizes images with a Lanczos3 filter, which keeps a downscaled photo sharp.

<a name="other-transformations"></a>
### Other transformations

Laravel also provides a variety of additional transformation methods:

```rust
let image = image.rotate(90);
let image = image.rotate(-45.5);
let image = image.blur(5);
let image = image.grayscale();
let image = image.sharpen(10);
let image = image.flip_vertically();
let image = image.flip_horizontally();
```

The `rotate` method rotates the image clockwise by the given angle, in degrees. An angle other than a quarter turn enlarges the image to hold its corners and fills the new area with white. The `blur` and `sharpen` methods accept values between `0` and `100`.

<a name="conditional-transformations"></a>
### Conditional transformations

The `when` method applies transformations only when the given condition is `true`:

```rust
let image = form
    .avatar
    .image()
    .when(form.square, |image| image.cover(400, 400))
    .when(!form.keep_format, |image| image.to_webp());
```

<a name="encoding-images"></a>
## Encoding images

By default, a processed image is encoded in the format it was read in. However, you may convert the image to another format before retrieving or storing it:

```rust
let image = image.to_webp();
let image = image.to_jpeg();
let image = image.to_png();
let image = image.to_gif();
let image = image.to_bmp();
```

You may use the `quality` method to set the quality of a JPEG or WebP image. The quality is clamped between `1` and `100`, and an image without one is encoded at a quality of `70`. A WebP image with a quality of `100` is lossless:

```rust
let image = image.to_webp().quality(80);
```

Laravel stores a JPEG image's colors at half the resolution of its brightness (4:2:0 chroma subsampling), as PHP's GD extension does. The eye barely notices, and the file is smaller, though a sharp edge between two saturated colors, such as red text on a blue background, may look slightly soft.

JPEG has no transparency, so transparent pixels become white when you convert a PNG, GIF, or WebP image to JPEG. Encoded images don't keep the metadata of the original file, such as the location where a photo was taken. An animated GIF or WebP image keeps only its first frame once you transform or convert it.

Awaiting a `PendingImage` processes the image and returns an `Image`. You may retrieve its contents as bytes, Base64 encoded text, or a data URI:

```rust
let image = form.avatar.image().cover(400, 400).to_webp().await?;

let bytes = image.bytes();
let base64 = image.to_base64();
let data_uri = image.to_data_uri();
```

<a name="storing-images"></a>
## Storing images

The `store` method processes the image and stores it on your default disk. Like [uploaded files](filesystem.md#file-uploads), Laravel generates a unique file name with the extension of the image's format, and returns the stored path. Call `disk` to store the image on another disk:

```rust
let path = form.avatar.image().cover(400, 400).store("avatars").await?;

let path = form
    .avatar
    .image()
    .cover(400, 400)
    .store("avatars")
    .disk("s3")
    .await?;
```

You may use the `store_as` method to choose the stored file's name:

```rust
let path = form
    .avatar
    .image()
    .cover(400, 400)
    .to_webp()
    .store_as("avatars", format!("{}.webp", user.id))
    .disk("public")
    .await?;
```

An `Image` you've already processed has the same `store` and `store_as` methods, so you may store one image more than once without processing it again.

Whether a stored file is public depends on the disk, not on the image. To serve stored images directly, store them on the [public disk](filesystem.md#the-public-disk).

<a name="inspecting-images"></a>
## Inspecting images

You may retrieve a processed image's MIME type, extension, dimensions, width, and height:

```rust
let image = form.avatar.image().cover(400, 400).to_webp().await?;

let mime_type = image.mime_type();
let extension = image.extension();

let (width, height) = image.dimensions();
let width = image.width();
let height = image.height();
```

These methods describe the processed image. For example, `width` returns `400` after `cover(400, 400)`. An image's extension describes its contents: a JPEG image's extension is `jpg`.

<a name="returning-images-from-routes"></a>
## Returning images from routes

A route handler may return an `Image`, which Laravel sends with the image's content type:

```rust
use laravel::image::Image;
use laravel::storage;

pub async fn thumbnail() -> laravel::Result<Image> {
    storage::disk("public")?
        .image("photos/beach.jpg")
        .cover(200, 200)
        .to_webp()
        .await
}
```

Processing an image on every request is expensive, so store the thumbnail once and [serve the stored file](filesystem.md#file-urls) instead whenever you can.

<a name="limits-and-errors"></a>
## Limits and errors

An image can be small as a file but enormous once decoded: a few kilobytes of PNG may claim to hold billions of pixels. Laravel reads an image's dimensions from its header and refuses an image of more than 50 megapixels before decoding its pixels, which is enough for a 48 megapixel phone photo. The limit applies to the result of each transformation as well. You may change it for an image using the `max_megapixels` method:

```rust
let image = image::from_path("scans/poster.png").max_megapixels(120);
```

Laravel also refuses to read an image file larger than 64 MiB from an upload, a path, a disk, or a URL. Validate uploads with the `max_kilobytes` rule to give users a smaller limit and a helpful message.

When an image can't be read or processed, because the file isn't an image, its data is corrupt, or it's over a limit, awaiting it fails with `laravel::image::InvalidImage`. Like most errors, it is reported as a server error. To answer a user's upload with your own error instead, match it using the error's `is` method:

```rust
use laravel::image::InvalidImage;

let path = match form.avatar.image().cover(400, 400).store("avatars").await {
    Err(error) if error.is::<InvalidImage>() => return Err(laravel::abort(422)),
    stored => stored?,
};
```

<a name="performance"></a>
## Performance

Decoding, transforming, and encoding an image keeps a CPU core busy for tens of milliseconds, and much longer for large photos. Laravel processes images on Tokio's blocking threads, so other requests keep being served while an image is processed, and processes at most as many images at once as your server has CPU cores. Additional images wait for their turn, which keeps a burst of uploads from exhausting your server's memory.

The user who uploads a large photo still waits for it to be processed. To respond right away, store the original upload and process it in a [queued job](queues.md):

```rust
use laravel::queue::{Queueable, job};
use laravel::storage;

#[derive(Queueable)]
pub struct CreateThumbnail {
    pub path: String,
}

#[job]
impl CreateThumbnail {
    async fn handle(self) -> laravel::Result<()> {
        storage::disk("public")?
            .image(&self.path)
            .cover(400, 400)
            .to_webp()
            .store("thumbnails")
            .disk("public")
            .await?;

        Ok(())
    }
}
```

<a name="testing"></a>
## Testing

Image processing runs for real in your tests, so you may fake the disk an image is stored on using `storage::fake`, then assert that the processed image exists:

```rust
use laravel::http::client::Attachment;
use laravel::storage;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_can_upload_an_avatar(app: Application) -> laravel::Result<()> {
    let disk = storage::fake("public")?;

    let response = app
        .post("/avatar")
        .attach("avatar", Attachment::from_path("tests/fixtures/avatar.jpg"))
        .await;

    response.assert_ok();
    disk.assert_exists(&response.text()).await;

    Ok(())
}
```

Images read with `from_url` are downloaded with the HTTP client, so you may answer those requests with the client's [fakes](http-client.md#testing).

use std::io::Cursor;

use ::image::{DynamicImage, GenericImageView as _, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use base64::Engine as _;
use laravel::Application;
use laravel::config::Env;
use laravel::http::UploadedFile;
use laravel::http::client::{self, Attachment};
use laravel::image::{Image, InvalidImage, PendingImage, from_base64, from_bytes, from_path, from_url};
use laravel::storage::{self, InvalidPath, NotFound};
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate};

const RED: Rgb<u8> = Rgb([220, 0, 0]);
const GREEN: Rgb<u8> = Rgb([0, 220, 0]);
const BLUE: Rgb<u8> = Rgb([0, 0, 220]);
const BLACK: Rgb<u8> = Rgb([0, 0, 0]);
const WHITE: Rgb<u8> = Rgb([255, 255, 255]);

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(laravel::crypt::Encrypter::generate_key(
                laravel::crypt::Cipher::Aes256Cbc,
            ));
            config.session.driver = laravel::config::session::Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/avatar", async |Valid(form): Valid<Avatar>| {
                    form.avatar.image().cover(64, 64).to_webp().store("avatars").await
                });
                route.get("/thumbnail", async || {
                    from_bytes(photo(400, 300)).cover(50, 50).to_png().await
                });
            });
        })
        .create()
}

#[derive(serde::Deserialize, Validate)]
#[validate(anyone)]
struct Avatar {
    #[validate(required, image)]
    avatar: UploadedFile,
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = Vec::new();
    image.write_to(&mut Cursor::new(&mut bytes), format).unwrap();
    bytes
}

fn decode(bytes: &[u8]) -> DynamicImage {
    ::image::load_from_memory(bytes).unwrap()
}

/// A PNG with smooth gradients and some texture, as a photo has.
fn photo(width: u32, height: u32) -> Vec<u8> {
    let pixels = RgbImage::from_fn(width, height, |x, y| {
        let texture = ((x * 7 + y * 13) % 17) as u8 * 3;
        Rgb([
            (x * 255 / width) as u8 / 2 + texture,
            (y * 255 / height) as u8 / 2 + texture,
            ((x + y) % 64) as u8 * 2,
        ])
    });
    encode(&DynamicImage::ImageRgb8(pixels), ImageFormat::Png)
}

/// A PNG with a red top left quarter, a green top right, a blue bottom left, and a black bottom
/// right.
fn quarters(width: u32, height: u32) -> Vec<u8> {
    let pixels = RgbImage::from_fn(width, height, |x, y| match (x < width / 2, y < height / 2) {
        (true, true) => RED,
        (false, true) => GREEN,
        (true, false) => BLUE,
        (false, false) => BLACK,
    });
    encode(&DynamicImage::ImageRgb8(pixels), ImageFormat::Png)
}

fn rgb(image: &DynamicImage, x: u32, y: u32) -> Rgb<u8> {
    image.to_rgb8().get_pixel(x, y).to_owned()
}

fn assert_near(actual: Rgb<u8>, expected: Rgb<u8>) {
    let close = actual.0.iter().zip(expected.0).all(|(a, e)| a.abs_diff(e) <= 12);
    assert!(close, "{actual:?} isn't close to {expected:?}");
}

async fn processed(image: PendingImage) -> (Image, DynamicImage) {
    let image = image.await.unwrap();
    let decoded = decode(image.bytes());
    assert_eq!(decoded.dimensions(), image.dimensions());
    (image, decoded)
}

fn invalid(error: &laravel::Error) -> &str {
    error
        .downcast_ref::<InvalidImage>()
        .unwrap_or_else(|| panic!("{error} isn't an InvalidImage"))
        .reason()
}

/// The sampling factors of a JPEG's components, from its frame header: `0x22` is a component at
/// full resolution beside `0x11` ones at half resolution, and `0x11` alone is a gray image.
fn jpeg_sampling(jpeg: &[u8]) -> Vec<u8> {
    let mut at = 2;
    loop {
        let marker = jpeg[at + 1];
        if (0xC0..=0xC2).contains(&marker) {
            let components = usize::from(jpeg[at + 9]);
            return (0..components).map(|component| jpeg[at + 11 + 3 * component]).collect();
        }
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
}

/// A JPEG of `image` whose EXIF block says to turn it by `orientation`, as a phone writes it.
fn jpeg_with_orientation(image: &DynamicImage, orientation: u8) -> Vec<u8> {
    let jpeg = encode(&DynamicImage::ImageRgb8(image.to_rgb8()), ImageFormat::Jpeg);
    let tiff: &[u8] = &[
        b'M',
        b'M',
        0,
        42,
        0,
        0,
        0,
        8, // A big-endian TIFF header whose first IFD is at 8...
        0,
        1, // One entry...
        0x01,
        0x12,
        0,
        3,
        0,
        0,
        0,
        1,
        0,
        orientation,
        0,
        0, // Orientation, one SHORT...
        0,
        0,
        0,
        0, // No next IFD.
    ];
    let length = (2 + 6 + tiff.len()) as u16;
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&length.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(tiff);

    [&jpeg[..2], &app1, &jpeg[2..]].concat()
}

/// A PNG whose header claims `width` by `height` pixels, with a single pixel of data after it.
fn png_claiming(width: u32, height: u32) -> Vec<u8> {
    let mut png = photo(1, 1);
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    png
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[laravel::test(app = crate::images::application)]
async fn images_are_read_from_bytes_base64_and_paths(_app: Application) {
    let png = photo(40, 30);

    let image = from_bytes(png.clone()).await.unwrap();
    assert_eq!(image.dimensions(), (40, 30));
    assert_eq!((image.width(), image.height()), (40, 30));
    assert_eq!(image.mime_type(), "image/png");
    assert_eq!(image.extension(), "png");
    assert_eq!(image.bytes(), &png, "an unchanged image keeps its bytes");

    let base64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let image = from_base64(base64.clone()).await.unwrap();
    assert_eq!(image.dimensions(), (40, 30));
    assert_eq!(image.to_base64(), base64);
    assert_eq!(image.to_data_uri(), format!("data:image/png;base64,{base64}"));

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("photo.png");
    std::fs::write(&path, &png).unwrap();
    assert_eq!(from_path(&path).await.unwrap().dimensions(), (40, 30));
}

#[laravel::test(app = crate::images::application)]
async fn images_are_read_from_disks(_app: Application) {
    let disk = storage::fake("local").unwrap();
    disk.put("photos/beach.png", photo(400, 300)).await.unwrap();

    let image = disk.image("photos/beach.png").scale(100, None).await.unwrap();
    assert_eq!(image.dimensions(), (100, 75));

    let missing = disk.image("photos/missing.png").await.unwrap_err();
    assert!(missing.is::<NotFound>(), "{missing}");
}

#[laravel::test(app = crate::images::application)]
async fn images_are_downloaded_with_the_http_client(_app: Application) {
    let _http = client::fake()
        .with(
            "https://example.com/photo.png",
            client::response().body(photo(400, 300)),
        )
        .with("https://example.com/missing.png", client::response().status(404));

    let image = from_url("https://example.com/photo.png").scale(200, 200).await.unwrap();
    assert_eq!(image.dimensions(), (200, 150));

    let missing = from_url("https://example.com/missing.png").await.unwrap_err();
    assert!(missing.downcast_ref::<client::Error>().is_some(), "{missing}");
}

#[laravel::test(app = crate::images::application)]
async fn uploads_are_processed_and_stored(app: Application) {
    let disk = storage::fake("local").unwrap();

    let response = app
        .post("/avatar")
        .attach("avatar", Attachment::from_data(photo(400, 300), "me.png"))
        .await;

    response.assert_ok();
    let path = response.text();
    assert!(path.starts_with("avatars/"), "{path}");
    assert!(path.ends_with(".webp"), "{path}");
    assert_eq!(path.len(), "avatars/".len() + 40 + ".webp".len());
    let stored = disk.get(&path).await.unwrap();
    assert_eq!(::image::guess_format(&stored).unwrap(), ImageFormat::WebP);
    assert_eq!(decode(&stored).dimensions(), (64, 64));
}

#[laravel::test(app = crate::images::application)]
async fn each_transformation_sizes_the_image(_app: Application) {
    let png = photo(400, 300);
    let size = async |image: PendingImage| image.await.unwrap().dimensions();

    assert_eq!(size(from_bytes(png.clone()).resize(200, 100)).await, (200, 100));
    assert_eq!(size(from_bytes(png.clone()).resize(200, None)).await, (200, 300));
    assert_eq!(size(from_bytes(png.clone()).resize(None, 100)).await, (400, 100));
    assert_eq!(size(from_bytes(png.clone()).resize(800, 600)).await, (800, 600));
    assert_eq!(size(from_bytes(png.clone()).scale(200, None)).await, (200, 150));
    assert_eq!(size(from_bytes(png.clone()).scale(None, 150)).await, (200, 150));
    assert_eq!(size(from_bytes(png.clone()).scale(200, 200)).await, (200, 150));
    assert_eq!(size(from_bytes(png.clone()).scale(800, 600)).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).cover(100, 100)).await, (100, 100));
    assert_eq!(size(from_bytes(png.clone()).cover(500, 100)).await, (500, 100));
    assert_eq!(size(from_bytes(png.clone()).contain(100, 100)).await, (100, 100));
    assert_eq!(size(from_bytes(png.clone()).crop(100, 50, 10, 20)).await, (100, 50));
    assert_eq!(size(from_bytes(png.clone()).crop(500, 50, -10, 20)).await, (500, 50));
    assert_eq!(size(from_bytes(png.clone()).rotate(90)).await, (300, 400));
    assert_eq!(size(from_bytes(png.clone()).rotate(-90)).await, (300, 400));
    assert_eq!(size(from_bytes(png.clone()).rotate(180)).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).rotate(45)).await, (495, 495));
    assert_eq!(size(from_bytes(png.clone()).flip_horizontally()).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).flip_vertically()).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).grayscale()).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).blur(5)).await, (400, 300));
    assert_eq!(size(from_bytes(png.clone()).sharpen(10)).await, (400, 300));
    assert_eq!(
        size(from_bytes(png.clone()).scale(200, None).cover(50, 50)).await,
        (50, 50)
    );
    assert_eq!(
        size(from_bytes(png.clone()).when(false, |image| image.cover(50, 50))).await,
        (400, 300)
    );
    assert_eq!(
        size(from_bytes(png).when(true, |image| image.cover(50, 50))).await,
        (50, 50)
    );
}

#[laravel::test(app = crate::images::application)]
async fn rotations_and_flips_move_the_pixels(_app: Application) {
    let corners = async |image: PendingImage| {
        let (_, decoded) = processed(image).await;
        let (width, height) = decoded.dimensions();
        [
            rgb(&decoded, 2, 2),
            rgb(&decoded, width - 3, 2),
            rgb(&decoded, 2, height - 3),
            rgb(&decoded, width - 3, height - 3),
        ]
    };
    let png = quarters(40, 20);

    assert_eq!(corners(from_bytes(png.clone())).await, [RED, GREEN, BLUE, BLACK]);
    assert_eq!(
        corners(from_bytes(png.clone()).flip_horizontally()).await,
        [GREEN, RED, BLACK, BLUE]
    );
    assert_eq!(
        corners(from_bytes(png.clone()).flip_vertically()).await,
        [BLUE, BLACK, RED, GREEN]
    );
    assert_eq!(
        corners(from_bytes(png.clone()).rotate(90)).await,
        [BLUE, RED, BLACK, GREEN]
    );
    assert_eq!(
        corners(from_bytes(png.clone()).rotate(-90)).await,
        [GREEN, BLACK, RED, BLUE]
    );
    assert_eq!(
        corners(from_bytes(png.clone()).rotate(180)).await,
        [BLACK, BLUE, GREEN, RED]
    );
    assert_eq!(corners(from_bytes(png).rotate(450)).await, [BLUE, RED, BLACK, GREEN]);
}

#[laravel::test(app = crate::images::application)]
async fn new_areas_are_white_as_in_laravel(_app: Application) {
    let red = encode(
        &DynamicImage::ImageRgb8(RgbImage::from_pixel(40, 20, RED)),
        ImageFormat::Png,
    );

    let (_, contained) = processed(from_bytes(red.clone()).contain(40, 40)).await;
    assert_eq!(rgb(&contained, 20, 2), WHITE);
    assert_eq!(rgb(&contained, 20, 20), RED);
    assert_eq!(rgb(&contained, 20, 37), WHITE);

    let (_, cropped) = processed(from_bytes(red.clone()).crop(60, 40, -10, -10)).await;
    assert_eq!(rgb(&cropped, 2, 2), WHITE);
    assert_eq!(rgb(&cropped, 15, 15), RED);
    assert_eq!(rgb(&cropped, 55, 35), WHITE);

    let (_, rotated) = processed(from_bytes(red).rotate(30)).await;
    let (width, height) = rotated.dimensions();
    assert!(!rotated.color().has_alpha(), "an opaque image stays opaque");
    assert_eq!(rgb(&rotated, 0, 0), WHITE);
    assert_near(rgb(&rotated, width / 2, height / 2), RED);

    let transparent = encode(
        &DynamicImage::ImageRgba8(RgbaImage::from_pixel(40, 20, Rgba([0, 0, 0, 0]))),
        ImageFormat::Png,
    );
    let (_, contained) = processed(from_bytes(transparent).contain(40, 40)).await;
    assert_eq!(contained.to_rgba8().get_pixel(20, 2), &Rgba([255, 255, 255, 255]));
    assert_eq!(
        contained.to_rgba8().get_pixel(20, 20).0[3],
        0,
        "the image keeps its transparency"
    );
}

#[laravel::test(app = crate::images::application)]
async fn filters_change_the_pixels_but_not_the_size(_app: Application) {
    let edge = encode(
        &DynamicImage::ImageRgb8(RgbImage::from_fn(40, 40, |x, _| {
            if x < 20 { Rgb([60; 3]) } else { Rgb([180; 3]) }
        })),
        ImageFormat::Png,
    );

    let (_, gray) = processed(from_bytes(photo(40, 30)).grayscale()).await;
    assert!(gray.to_rgb8().pixels().all(|&Rgb([r, g, b])| r == g && g == b));

    let (_, blurred) = processed(from_bytes(edge.clone()).blur(10)).await;
    let [left, right] = [rgb(&blurred, 19, 20).0[0], rgb(&blurred, 20, 20).0[0]];
    assert!(left > 60 && right < 180, "the edge is softer: {left} {right}");

    let (_, sharpened) = processed(from_bytes(edge.clone()).sharpen(50)).await;
    let [left, right] = [rgb(&sharpened, 19, 20).0[0], rgb(&sharpened, 20, 20).0[0]];
    assert!(left < 60 && right > 180, "the edge is harder: {left} {right}");

    let (unchanged, _) = processed(from_bytes(edge.clone()).blur(0)).await;
    assert_eq!(decode(unchanged.bytes()), decode(&edge));
}

#[laravel::test(app = crate::images::application)]
async fn images_are_encoded_in_each_format(_app: Application) {
    let png = photo(64, 48);
    let formats = [
        (
            from_bytes(png.clone()).to_jpeg(),
            ImageFormat::Jpeg,
            "image/jpeg",
            "jpg",
        ),
        (from_bytes(png.clone()).to_png(), ImageFormat::Png, "image/png", "png"),
        (
            from_bytes(png.clone()).to_webp(),
            ImageFormat::WebP,
            "image/webp",
            "webp",
        ),
        (from_bytes(png.clone()).to_gif(), ImageFormat::Gif, "image/gif", "gif"),
        (from_bytes(png.clone()).to_bmp(), ImageFormat::Bmp, "image/bmp", "bmp"),
    ];

    for (image, format, mime_type, extension) in formats {
        let (image, decoded) = processed(image).await;
        assert_eq!(::image::guess_format(image.bytes()).unwrap(), format);
        assert_eq!(image.mime_type(), mime_type);
        assert_eq!(image.extension(), extension);
        assert_eq!(decoded.dimensions(), (64, 48));

        // Each format reads back...
        let again = from_bytes(image.into_bytes()).to_png().await.unwrap();
        assert_eq!(again.dimensions(), (64, 48));
    }

    let webp = from_bytes(png.clone()).to_webp().await.unwrap();
    let jpeg = from_bytes(webp.into_bytes()).to_jpeg().await.unwrap();
    assert_eq!(jpeg.mime_type(), "image/jpeg");
    let kept = from_bytes(jpeg.into_bytes()).scale(32, None).await.unwrap();
    assert_eq!(
        kept.mime_type(),
        "image/jpeg",
        "without a format, an image keeps its own"
    );
}

#[laravel::test(app = crate::images::application)]
async fn quality_trades_bytes_for_detail(_app: Application) {
    let png = photo(256, 256);
    let size = async |image: PendingImage| image.await.unwrap().bytes().len();

    let jpeg = [20, 70, 95].map(|quality| from_bytes(png.clone()).to_jpeg().quality(quality));
    let [low, usual, high] = jpeg;
    let (low, usual, high) = (size(low).await, size(usual).await, size(high).await);
    assert!(low < usual && usual < high, "{low} {usual} {high}");
    assert_eq!(
        size(from_bytes(png.clone()).to_jpeg()).await,
        usual,
        "the usual quality is 70"
    );

    let [low, high] = [20, 95].map(|quality| from_bytes(png.clone()).to_webp().quality(quality));
    let (low, high) = (size(low).await, size(high).await);
    assert!(low < high, "{low} {high}");

    let (_, lossless) = processed(from_bytes(png.clone()).to_webp().quality(100)).await;
    assert_eq!(lossless.to_rgb8(), decode(&png).to_rgb8(), "quality 100 is lossless");

    let jpeg = from_bytes(png).to_jpeg().quality(95).await.unwrap();
    let requality = from_bytes(jpeg.bytes().clone()).quality(20).await.unwrap();
    assert_eq!(requality.mime_type(), "image/jpeg");
    assert!(
        requality.bytes().len() < jpeg.bytes().len(),
        "a quality alone re-encodes"
    );
}

#[laravel::test(app = crate::images::application)]
async fn jpeg_lays_transparency_over_white(_app: Application) {
    let transparent = encode(
        &DynamicImage::ImageRgba8(RgbaImage::from_pixel(16, 16, Rgba([0, 0, 200, 0]))),
        ImageFormat::Png,
    );

    let (_, jpeg) = processed(from_bytes(transparent).to_jpeg()).await;
    assert_near(rgb(&jpeg, 8, 8), WHITE);
}

#[laravel::test(app = crate::images::application)]
async fn jpeg_keeps_color_at_half_resolution_as_gd_does(_app: Application) {
    for quality in [20, 70, 100] {
        let jpeg = from_bytes(photo(64, 48)).to_jpeg().quality(quality).await.unwrap();
        assert_eq!(
            jpeg_sampling(jpeg.bytes()),
            [0x22, 0x11, 0x11],
            "4:2:0 at quality {quality}"
        );
    }

    let (odd, decoded) = processed(from_bytes(quarters(131, 67)).to_jpeg()).await;
    assert_eq!(odd.dimensions(), (131, 67));
    assert_near(rgb(&decoded, 32, 16), RED);
    assert_near(rgb(&decoded, 98, 16), GREEN);
    assert_near(rgb(&decoded, 32, 50), BLUE);
    assert_near(rgb(&decoded, 98, 50), BLACK);

    let gray = from_bytes(photo(64, 48)).grayscale().to_jpeg().await.unwrap();
    assert_eq!(jpeg_sampling(gray.bytes()), [0x11], "a gray image stays gray");
}

#[laravel::test(app = crate::images::application)]
async fn photos_are_turned_upright_by_their_exif_orientation(_app: Application) {
    let photo = decode(&quarters(80, 40));
    let rotated = jpeg_with_orientation(&photo, 6);

    let unchanged = from_bytes(rotated.clone()).await.unwrap();
    assert_eq!(unchanged.dimensions(), (40, 80));
    assert_eq!(unchanged.bytes(), &rotated);

    let (upright, decoded) = processed(from_bytes(rotated.clone()).to_png()).await;
    assert_eq!(upright.dimensions(), (40, 80));
    assert_near(rgb(&decoded, 2, 2), BLUE);
    assert_near(rgb(&decoded, 37, 2), RED);
    assert_near(rgb(&decoded, 37, 77), GREEN);

    let (_, mirrored) = processed(from_bytes(jpeg_with_orientation(&photo, 2)).to_png()).await;
    assert_eq!(mirrored.dimensions(), (80, 40));
    assert_near(rgb(&mirrored, 2, 2), GREEN);

    let (_, cover) = processed(from_bytes(rotated).cover(10, 20).to_png()).await;
    assert_eq!(cover.dimensions(), (10, 20), "transformations see the upright photo");
    assert_near(rgb(&cover, 2, 2), BLUE);
}

#[laravel::test(app = crate::images::application)]
async fn stored_images_get_random_names_or_the_ones_given(_app: Application) {
    let local = storage::fake("local").unwrap();
    let public = storage::fake("public").unwrap();

    let path = from_bytes(photo(40, 30)).to_webp().store("photos").await.unwrap();
    assert!(path.starts_with("photos/") && path.ends_with(".webp"), "{path}");
    assert_eq!(decode(&local.get(&path).await.unwrap()).dimensions(), (40, 30));

    let path = from_bytes(photo(40, 30)).to_jpeg().store("").await.unwrap();
    assert!(!path.contains('/') && path.ends_with(".jpg"), "{path}");

    let path = from_bytes(photo(40, 30))
        .store_as("covers/", "beach.png")
        .disk("public")
        .await
        .unwrap();
    assert_eq!(path, "covers/beach.png");
    public.assert_exists("covers/beach.png").await;
    local.assert_missing("covers/beach.png").await;

    let image = from_bytes(photo(40, 30)).scale(20, None).await.unwrap();
    let path = image.store_as("thumbnails", "beach.png").await.unwrap();
    local.assert_contents(&path, image.bytes()).await;
    let path = image.store("thumbnails").await.unwrap();
    local.assert_contents(&path, image.bytes()).await;

    let line = line!() + 1;
    let error = from_bytes(photo(40, 30)).store("../outside").await.unwrap_err();
    assert!(error.is::<InvalidPath>(), "{error}");
    assert_eq!(
        error.location().map(|location| (location.file(), location.line())),
        Some((file!(), line))
    );
}

#[laravel::test(app = crate::images::application)]
async fn a_handler_may_return_an_image(app: Application) {
    let response = app.get("/thumbnail").await;

    response.assert_ok().assert_header("content-type", "image/png");
    let thumbnail = from_bytes(photo(400, 300)).cover(50, 50).to_png().await.unwrap();
    assert_eq!(response.text(), String::from_utf8_lossy(thumbnail.bytes()));
}

#[laravel::test(app = crate::images::application)]
async fn files_that_arent_images_are_refused(_app: Application) {
    let line = line!() + 1;
    let error = from_bytes("not an image").cover(10, 10).await.unwrap_err();
    assert_eq!(invalid(&error), "it isn't a JPEG, PNG, GIF, BMP, or WebP image");
    assert_eq!(error.status(), 500);
    assert_eq!(
        error.location().map(|location| (location.file(), location.line())),
        Some((file!(), line))
    );

    let svg = from_bytes(r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#)
        .await
        .unwrap_err();
    assert_eq!(invalid(&svg), "it isn't a JPEG, PNG, GIF, BMP, or WebP image");

    let base64 = from_base64("not base64!").await.unwrap_err();
    assert_eq!(invalid(&base64), "it isn't valid Base64");

    let png = photo(40, 30);
    let truncated = from_bytes(png[..png.len() / 2].to_vec()).to_jpeg().await.unwrap_err();
    assert!(
        invalid(&truncated).starts_with("its data can't be decoded"),
        "{truncated}"
    );
}

#[laravel::test(app = crate::images::application)]
async fn images_over_the_pixel_limit_are_refused_before_decoding(_app: Application) {
    let large = from_bytes(png_claiming(1500, 1000))
        .max_megapixels(1)
        .await
        .unwrap_err();
    assert_eq!(
        invalid(&large),
        "it's 1500 by 1000 pixels, more than the 1-megapixel limit"
    );
    let small = from_bytes(photo(400, 300))
        .max_megapixels(1)
        .cover(100, 100)
        .await
        .unwrap();
    assert_eq!(small.dimensions(), (100, 100));

    let bomb = from_bytes(png_claiming(100_000, 100_000)).to_webp().await.unwrap_err();
    assert_eq!(
        invalid(&bomb),
        "it's 100000 by 100000 pixels, more than the 50-megapixel limit"
    );

    let enlarged = from_bytes(photo(40, 30)).resize(10_000, 10_000).await.unwrap_err();
    assert_eq!(
        invalid(&enlarged),
        "the result would be 10000 by 10000 pixels, more than the 50-megapixel limit"
    );
}

#[laravel::test(app = crate::images::application)]
async fn files_over_64_mib_are_refused_before_reading(_app: Application) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("huge.png");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();

    let error = from_path(&path).await.unwrap_err();
    assert_eq!(invalid(&error), "its file is larger than 64 MiB");

    let disk = storage::fake("local").unwrap();
    disk.put("huge.png", vec![0; 64 * 1024 * 1024 + 1]).await.unwrap();
    let error = disk.image("huge.png").await.unwrap_err();
    assert_eq!(invalid(&error), "its file is larger than 64 MiB");

    let missing = from_path(directory.path().join("missing.png")).await.unwrap_err();
    assert!(missing.to_string().contains("missing.png"), "{missing}");
}

#[test]
#[should_panic(expected = "resize needs a width, a height, or both")]
fn resizing_needs_a_side() {
    let _ = from_bytes(Vec::new()).resize(None, None);
}

#[test]
#[should_panic(expected = "scale needs a width, a height, or both")]
fn scaling_needs_a_side() {
    let _ = from_bytes(Vec::new()).scale(None, None);
}

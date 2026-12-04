//! Reads and writes the image formats.

use std::io::Cursor;

use ::image::codecs::png::{CompressionType, FilterType, PngEncoder};
use ::image::metadata::Orientation;
use ::image::{DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, RgbImage};
use jpeg_encoder::{ChromaSubsamplingMethod, ColorType, Encoder, SamplingFactor};

use super::error::{invalid, too_many_pixels, unsupported};
use crate::Result;

/// The quality of a lossy image when the image doesn't choose its own, as in Laravel.
pub(super) const DEFAULT_QUALITY: u8 = 70;

/// The most pixels libwebp encodes in a row or a column.
const WEBP_MAX_SIDE: u32 = 16_383;

/// The most pixels a JPEG image holds in a row or a column.
const JPEG_MAX_SIDE: u32 = 65_535;

/// A format that Laravel reads and writes: the formats that the `image` validation rule accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Jpeg,
    Png,
    Webp,
    Gif,
    Bmp,
}

impl Format {
    /// The format of an image's bytes, from their signature.
    pub(super) fn detect(bytes: &[u8]) -> Option<Self> {
        match ::image::guess_format(bytes).ok()? {
            ImageFormat::Jpeg => Some(Self::Jpeg),
            ImageFormat::Png => Some(Self::Png),
            ImageFormat::WebP => Some(Self::Webp),
            ImageFormat::Gif => Some(Self::Gif),
            ImageFormat::Bmp => Some(Self::Bmp),
            _ => None,
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Png => ImageFormat::Png,
            Self::Webp => ImageFormat::WebP,
            Self::Gif => ImageFormat::Gif,
            Self::Bmp => ImageFormat::Bmp,
        }
    }

    pub(super) fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Bmp => "image/bmp",
        }
    }

    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
        }
    }
}

/// An image whose header is read, ready to decode.
pub(super) struct Header<'a> {
    decoder: Box<dyn ImageDecoder + 'a>,
    pub(super) format: Format,
    pub(super) orientation: Orientation,
}

impl Header<'_> {
    /// The image's width and height once its orientation is applied.
    pub(super) fn oriented_dimensions(&self) -> (u32, u32) {
        let (width, height) = self.decoder.dimensions();
        match self.orientation {
            Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH => (height, width),
            _ => (width, height),
        }
    }

    /// Decodes the image's pixels, turned the way its EXIF orientation says.
    pub(super) fn decode(self) -> Result<DynamicImage> {
        let mut image = DynamicImage::from_decoder(self.decoder).map_err(decoding)?;
        image.apply_orientation(self.orientation);

        Ok(image)
    }
}

/// Reads the header of an image in one of the formats, refusing an image of more than `max_pixels`
/// pixels before its pixels are decoded.
pub(super) fn read_header(bytes: &[u8], max_pixels: u64) -> Result<Header<'_>> {
    let format = Format::detect(bytes).ok_or_else(unsupported)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.image_format());
    let mut limits = Limits::default();
    // A decoder may hold up to eight bytes a pixel, for 16-bit RGBA...
    limits.max_alloc = Some(max_pixels.saturating_mul(8).max(limits.max_alloc.unwrap_or(0)));
    reader.limits(limits);

    let mut decoder = reader.into_decoder().map_err(decoding)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(too_many_pixels(width, height, max_pixels));
    }
    // A malformed EXIF block shouldn't stop an otherwise readable image...
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);

    Ok(Header {
        decoder: Box::new(decoder),
        format,
        orientation,
    })
}

#[track_caller]
fn decoding(error: ImageError) -> crate::Error {
    match error {
        ImageError::Limits(_) => invalid("decoding it needs more memory than its pixels allow"),
        error => invalid(format!("its data can't be decoded: {error}")),
    }
}

/// Encodes an image in `format`. `quality`, from 1 to 100, applies to JPEG and WebP, and a WebP
/// image of quality 100 is lossless, as with Laravel's GD and Imagick drivers.
pub(super) fn encode(image: &DynamicImage, format: Format, quality: u8) -> Result<Vec<u8>> {
    let mut encoded = Vec::new();
    match format {
        Format::Jpeg => return encode_jpeg(image, quality),
        Format::Png => {
            let encoder = PngEncoder::new_with_quality(&mut encoded, CompressionType::Default, FilterType::Adaptive);
            image.write_with_encoder(encoder).map_err(|error| encoding(&error))?;
        }
        Format::Webp => return encode_webp(image, quality),
        Format::Gif => {
            DynamicImage::ImageRgba8(image.to_rgba8())
                .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Gif)
                .map_err(|error| encoding(&error))?;
        }
        Format::Bmp => {
            let image = if image.color().has_alpha() {
                DynamicImage::ImageRgba8(image.to_rgba8())
            } else {
                DynamicImage::ImageRgb8(image.to_rgb8())
            };
            image
                .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Bmp)
                .map_err(|error| encoding(&error))?;
        }
    }

    Ok(encoded)
}

#[track_caller]
fn encoding(error: &ImageError) -> crate::Error {
    invalid(format!("it can't be encoded: {error}"))
}

/// The image's pixels with any transparency laid over white, for a format without an alpha
/// channel, as Laravel's drivers do.
fn opaque(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }

    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0;
        let over_white = |channel: u8| {
            let alpha = u16::from(alpha);
            ((u16::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        };
        ::image::Rgb([over_white(red), over_white(green), over_white(blue)])
    })
}

/// Encodes a JPEG as GD's libjpeg does: the color channels at half resolution (4:2:0), each
/// sample averaged from the four pixels it covers, so the file is the size of GD's at the same
/// quality.
fn encode_jpeg(image: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let (Ok(width), Ok(height)) = (u16::try_from(image.width()), u16::try_from(image.height())) else {
        return Err(invalid(format!(
            "it's {} by {} pixels, and JPEG images are at most {JPEG_MAX_SIDE} pixels a side",
            image.width(),
            image.height()
        )));
    };

    let mut encoded = Vec::new();
    let mut encoder = Encoder::new(&mut encoded, quality);
    encoder.set_sampling_factor(SamplingFactor::R_4_2_0);
    encoder.set_chroma_subsampling_method(ChromaSubsamplingMethod::Average);
    // Optimized Huffman tables would save about 5% more, but with them jpeg-encoder writes one
    // scan per component, which zune-jpeg, the decoder that reads JPEGs here, gets the colors of
    // wrong...
    match image {
        DynamicImage::ImageLuma8(gray) => encoder.encode(gray.as_raw(), width, height, ColorType::Luma),
        DynamicImage::ImageLuma16(_) => encoder.encode(image.to_luma8().as_raw(), width, height, ColorType::Luma),
        _ => encoder.encode(opaque(image).as_raw(), width, height, ColorType::Rgb),
    }
    .map_err(|error| invalid(format!("it can't be encoded: {error}")))?;

    Ok(encoded)
}

fn encode_webp(image: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let (width, height) = (image.width(), image.height());
    if width > WEBP_MAX_SIDE || height > WEBP_MAX_SIDE {
        return Err(invalid(format!(
            "it's {width} by {height} pixels, and WebP images are at most {WEBP_MAX_SIDE} pixels a side"
        )));
    }

    let alpha = image.color().has_alpha();
    let pixels = if alpha {
        image.to_rgba8().into_raw()
    } else {
        image.to_rgb8().into_raw()
    };
    let channels = if alpha { 4 } else { 3 };
    // Both sides are at most 16,383, so these fit in an `i32`...
    let (width, height, stride) = (width as i32, height as i32, (width * channels) as i32);
    let lossless = quality >= 100;

    let mut output: *mut u8 = std::ptr::null_mut();
    // SAFETY: `pixels` holds `height` rows of `stride` bytes in the order the function reads them,
    // and the function only writes the address of a buffer it allocates to `output`.
    let size = unsafe {
        match (alpha, lossless) {
            (false, false) => {
                libwebp_sys::WebPEncodeRGB(pixels.as_ptr(), width, height, stride, f32::from(quality), &mut output)
            }
            (true, false) => {
                libwebp_sys::WebPEncodeRGBA(pixels.as_ptr(), width, height, stride, f32::from(quality), &mut output)
            }
            (false, true) => libwebp_sys::WebPEncodeLosslessRGB(pixels.as_ptr(), width, height, stride, &mut output),
            (true, true) => libwebp_sys::WebPEncodeLosslessRGBA(pixels.as_ptr(), width, height, stride, &mut output),
        }
    };
    let encoded = WebpBuffer(output);
    if size == 0 || encoded.0.is_null() {
        return Err(invalid("libwebp couldn't encode it"));
    }

    // SAFETY: libwebp wrote `size` bytes to the buffer, which stays allocated until `encoded` drops.
    Ok(unsafe { std::slice::from_raw_parts(encoded.0, size) }.to_vec())
}

/// A buffer that libwebp allocated, freed when dropped.
struct WebpBuffer(*mut u8);

impl Drop for WebpBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: libwebp allocated the buffer, and nothing reads it after this.
            unsafe { libwebp_sys::WebPFree(self.0.cast()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use ::image::{Rgba, RgbaImage};

    use super::*;

    #[test]
    fn formats_are_detected_from_their_signatures() {
        assert_eq!(Format::detect(b"\xFF\xD8\xFF\xE0"), Some(Format::Jpeg));
        assert_eq!(Format::detect(b"\x89PNG\r\n\x1a\n"), Some(Format::Png));
        assert_eq!(Format::detect(b"RIFF\0\0\0\0WEBPVP8 "), Some(Format::Webp));
        assert_eq!(Format::detect(b"GIF89a"), Some(Format::Gif));
        assert_eq!(Format::detect(b"BM\0\0"), Some(Format::Bmp));
        assert_eq!(Format::detect(b"II*\0"), None, "TIFF isn't one of Laravel's formats");
        assert_eq!(Format::detect(b"<svg"), None);
    }

    #[test]
    fn transparency_is_laid_over_white() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(3, 1, |x, _| match x {
            0 => Rgba([0, 0, 0, 0]),
            1 => Rgba([0, 0, 0, 255]),
            _ => Rgba([0, 0, 0, 128]),
        }));

        let pixels = opaque(&image).into_raw();

        assert_eq!(pixels, [255, 255, 255, 0, 0, 0, 127, 127, 127]);
    }

    #[test]
    fn webp_refuses_sides_libwebp_cant_encode() {
        let wide = DynamicImage::new_rgb8(WEBP_MAX_SIDE + 1, 1);

        let error = encode(&wide, Format::Webp, DEFAULT_QUALITY).unwrap_err();

        assert_eq!(
            error.downcast_ref::<super::super::InvalidImage>().unwrap().reason(),
            "it's 16384 by 1 pixels, and WebP images are at most 16383 pixels a side"
        );
        assert!(encode(&DynamicImage::new_rgb8(WEBP_MAX_SIDE, 1), Format::Webp, DEFAULT_QUALITY).is_ok());
    }

    #[test]
    fn jpeg_refuses_sides_its_header_cant_hold() {
        let tall = DynamicImage::new_rgb8(1, JPEG_MAX_SIDE + 1);

        let error = encode(&tall, Format::Jpeg, DEFAULT_QUALITY).unwrap_err();

        assert_eq!(
            error.downcast_ref::<super::super::InvalidImage>().unwrap().reason(),
            "it's 1 by 65536 pixels, and JPEG images are at most 65535 pixels a side"
        );
        assert!(encode(&DynamicImage::new_rgb8(1, JPEG_MAX_SIDE), Format::Jpeg, DEFAULT_QUALITY).is_ok());
    }
}

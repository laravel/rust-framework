//! The transformations an image's pipeline applies, in the order they were added.

use ::image::imageops;
use ::image::{DynamicImage, GenericImageView as _, ImageBuffer, Pixel, Primitive, RgbaImage};
use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};

use super::error::result_too_large;
use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Transformation {
    Resize(Option<u32>, Option<u32>),
    Scale(Option<u32>, Option<u32>),
    Cover(u32, u32),
    Contain(u32, u32),
    Crop { width: u32, height: u32, x: i32, y: i32 },
    Rotate(f64),
    FlipHorizontally,
    FlipVertically,
    Grayscale,
    Blur(u8),
    Sharpen(u8),
}

impl Transformation {
    /// Applies the transformation, refusing a result of more than `max_pixels` pixels before
    /// allocating it.
    pub(super) fn apply(self, image: DynamicImage, max_pixels: u64) -> Result<DynamicImage> {
        let size = image.dimensions();
        let within = |(width, height): (u32, u32)| {
            if u64::from(width) * u64::from(height) > max_pixels {
                Err(result_too_large(width, height, max_pixels))
            } else {
                Ok((width, height))
            }
        };

        Ok(match self {
            Self::Resize(width, height) => {
                let (width, height) = within(resized(size, width, height))?;
                resample(&image, width, height, None)?
            }
            Self::Scale(width, height) => {
                let (width, height) = scaled_down(size, width, height);
                resample(&image, width, height, None)?
            }
            Self::Cover(width, height) => {
                let (width, height) = within((width, height))?;
                resample(&image, width, height, Some(cover_crop(size, width, height)))?
            }
            Self::Contain(width, height) => {
                let (width, height) = within((width, height))?;
                let (inner_width, inner_height) = contained(size, width, height);
                let inner = resample(&image, inner_width, inner_height, None)?;
                if (inner_width, inner_height) == (width, height) {
                    inner
                } else {
                    place(
                        &inner,
                        width,
                        height,
                        i64::from((width - inner_width) / 2),
                        i64::from((height - inner_height) / 2),
                    )
                }
            }
            Self::Crop { width, height, x, y } => {
                let (width, height) = within((width, height))?;
                let inside = |offset: i32, side: u32, image_side: u32| {
                    u32::try_from(offset)
                        .ok()
                        .filter(|offset| u64::from(*offset) + u64::from(side) <= u64::from(image_side))
                };
                match (inside(x, width, size.0), inside(y, height, size.1)) {
                    (Some(x), Some(y)) => image.crop_imm(x, y, width, height),
                    _ => place(&image, width, height, -i64::from(x), -i64::from(y)),
                }
            }
            Self::Rotate(degrees) => rotate(image, degrees, within)?,
            Self::FlipHorizontally => image.fliph(),
            Self::FlipVertically => image.flipv(),
            Self::Grayscale => image.grayscale(),
            Self::Blur(0) | Self::Sharpen(0) => image,
            // Imagick's radius and sigma for Laravel's amounts...
            Self::Blur(amount) => image.fast_blur(f32::from(amount) / 2.0),
            Self::Sharpen(amount) => sharpen(image, f32::from(amount) / 6.25),
        })
    }
}

/// The size of `resize`: each given side, and the image's own side where none is given.
fn resized((width, height): (u32, u32), target_width: Option<u32>, target_height: Option<u32>) -> (u32, u32) {
    (target_width.unwrap_or(width), target_height.unwrap_or(height))
}

/// The size of `scale`: the image's proportions, fit within the given sides and never larger than
/// the image, as Intervention Image's `scaleDown` sizes it.
fn scaled_down(size: (u32, u32), target_width: Option<u32>, target_height: Option<u32>) -> (u32, u32) {
    let (width, height) = size;
    let proportional_width = target_height.map_or(width, |target| proportional(target, width, height));
    let proportional_height = target_width.map_or(height, |target| proportional(target, height, width));

    (
        proportional_width.min(target_width.unwrap_or(u32::MAX)).min(width),
        proportional_height.min(target_height.unwrap_or(u32::MAX)).min(height),
    )
}

/// The side that keeps the image's proportions when its other side is `target`.
fn proportional(target: u32, side: u32, other_side: u32) -> u32 {
    let scaled = (f64::from(target) * f64::from(side) / f64::from(other_side)).round();

    (scaled.min(f64::from(u32::MAX)) as u32).max(1)
}

/// The size `contain` resizes the image to: its proportions, as large as fits within the given
/// sides.
fn contained(size: (u32, u32), target_width: u32, target_height: u32) -> (u32, u32) {
    let (width, height) = size;
    let by_width = (target_width, proportional(target_width, height, width));

    if by_width.1 <= target_height {
        by_width
    } else {
        (proportional(target_height, width, height), target_height)
    }
}

/// The centered part of the image, in its own pixels, that `cover` scales to the given sides.
fn cover_crop((width, height): (u32, u32), target_width: u32, target_height: u32) -> (f64, f64, f64, f64) {
    let (width, height) = (f64::from(width), f64::from(height));
    let scale = (f64::from(target_width) / width).max(f64::from(target_height) / height);
    let (crop_width, crop_height) = (f64::from(target_width) / scale, f64::from(target_height) / scale);

    (
        (width - crop_width) / 2.0,
        (height - crop_height) / 2.0,
        crop_width,
        crop_height,
    )
}

/// Resizes the image, or the part of it in `crop`, to exactly `width` by `height` with a Lanczos3
/// filter, which keeps a downscaled photo sharp.
fn resample(image: &DynamicImage, width: u32, height: u32, crop: Option<(f64, f64, f64, f64)>) -> Result<DynamicImage> {
    let (width, height) = (width.max(1), height.max(1));
    if crop.is_none() && image.dimensions() == (width, height) {
        return Ok(image.clone());
    }

    let mut options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    if let Some((left, top, crop_width, crop_height)) = crop {
        options = options.crop(left, top, crop_width, crop_height);
    }
    let mut resized = DynamicImage::new(width, height, image.color());
    Resizer::new().resize(image, &mut resized, &options)?;

    Ok(resized)
}

/// A white `width` by `height` canvas with the image drawn at `x` and `y`, keeping its pixel
/// format, as Laravel fills the space that `contain` and `crop` add. The image's own transparent
/// pixels stay transparent.
fn place(image: &DynamicImage, width: u32, height: u32, x: i64, y: i64) -> DynamicImage {
    fn draw<P: Pixel>(
        image: &ImageBuffer<P, Vec<P::Subpixel>>,
        width: u32,
        height: u32,
        x: i64,
        y: i64,
    ) -> ImageBuffer<P, Vec<P::Subpixel>> {
        let white = [<P::Subpixel as Primitive>::DEFAULT_MAX_VALUE; 4];
        let mut canvas =
            ImageBuffer::from_pixel(width, height, *P::from_slice(&white[..usize::from(P::CHANNEL_COUNT)]));
        imageops::replace(&mut canvas, image, x, y);
        canvas
    }

    match image {
        DynamicImage::ImageLuma8(image) => DynamicImage::ImageLuma8(draw(image, width, height, x, y)),
        DynamicImage::ImageLumaA8(image) => DynamicImage::ImageLumaA8(draw(image, width, height, x, y)),
        DynamicImage::ImageRgb8(image) => DynamicImage::ImageRgb8(draw(image, width, height, x, y)),
        DynamicImage::ImageRgba8(image) => DynamicImage::ImageRgba8(draw(image, width, height, x, y)),
        DynamicImage::ImageLuma16(image) => DynamicImage::ImageLuma16(draw(image, width, height, x, y)),
        DynamicImage::ImageLumaA16(image) => DynamicImage::ImageLumaA16(draw(image, width, height, x, y)),
        DynamicImage::ImageRgb16(image) => DynamicImage::ImageRgb16(draw(image, width, height, x, y)),
        DynamicImage::ImageRgba16(image) => DynamicImage::ImageRgba16(draw(image, width, height, x, y)),
        DynamicImage::ImageRgb32F(image) => DynamicImage::ImageRgb32F(draw(image, width, height, x, y)),
        DynamicImage::ImageRgba32F(image) => DynamicImage::ImageRgba32F(draw(image, width, height, x, y)),
        image => DynamicImage::ImageRgba8(draw(&image.to_rgba8(), width, height, x, y)),
    }
}

/// Rotates the image clockwise. Quarter turns move pixels without resampling. Other angles
/// enlarge the image to hold its corners and fill the new area with white, as Laravel does.
fn rotate(
    image: DynamicImage,
    degrees: f64,
    within: impl Fn((u32, u32)) -> Result<(u32, u32)>,
) -> Result<DynamicImage> {
    let degrees = degrees.rem_euclid(360.0);
    if degrees % 90.0 == 0.0 {
        return Ok(match degrees as u32 {
            90 => image.rotate90(),
            180 => image.rotate180(),
            270 => image.rotate270(),
            _ => image,
        });
    }

    let transparent = image.color().has_alpha();
    let source = image.into_rgba8();
    let (width, height) = (f64::from(source.width()), f64::from(source.height()));
    let (sin, cos) = degrees.to_radians().sin_cos();
    let side = |a: f64, b: f64| (a * cos.abs() + b * sin.abs()).round().clamp(1.0, f64::from(u32::MAX)) as u32;
    let (rotated_width, rotated_height) = within((side(width, height), side(height, width)))?;

    let (center_x, center_y) = (f64::from(rotated_width) / 2.0, f64::from(rotated_height) / 2.0);
    let rotated = DynamicImage::ImageRgba8(RgbaImage::from_fn(rotated_width, rotated_height, |x, y| {
        // Turn each pixel's center back counterclockwise to find where it came from...
        let (dx, dy) = (f64::from(x) + 0.5 - center_x, f64::from(y) + 0.5 - center_y);
        let source_x = dx * cos + dy * sin + width / 2.0 - 0.5;
        let source_y = -dx * sin + dy * cos + height / 2.0 - 0.5;

        bilinear(&source, source_x, source_y)
    }));

    // The white corners are opaque, so an opaque image stays opaque...
    Ok(if transparent {
        rotated
    } else {
        DynamicImage::ImageRgb8(rotated.into_rgb8())
    })
}

/// The color at a point between pixels, blending the four nearest by their distance. Pixels
/// outside the image are white, and colors blend by their opacity, so a transparent neighbor
/// doesn't darken an edge.
fn bilinear(image: &RgbaImage, x: f64, y: f64) -> ::image::Rgba<u8> {
    let (left, top) = (x.floor(), y.floor());
    let (right_weight, bottom_weight) = (x - left, y - top);
    let mut sums = [0.0_f64; 4];

    for (dx, dy, weight) in [
        (0, 0, (1.0 - right_weight) * (1.0 - bottom_weight)),
        (1, 0, right_weight * (1.0 - bottom_weight)),
        (0, 1, (1.0 - right_weight) * bottom_weight),
        (1, 1, right_weight * bottom_weight),
    ] {
        if weight == 0.0 {
            continue;
        }
        let (column, row) = (left as i64 + dx, top as i64 + dy);
        let inside = (0..i64::from(image.width())).contains(&column) && (0..i64::from(image.height())).contains(&row);
        let [red, green, blue, alpha] = if inside {
            image.get_pixel(column as u32, row as u32).0
        } else {
            [255; 4]
        };
        let opacity = weight * f64::from(alpha);
        sums[0] += opacity * f64::from(red);
        sums[1] += opacity * f64::from(green);
        sums[2] += opacity * f64::from(blue);
        sums[3] += opacity;
    }

    if sums[3] == 0.0 {
        return ::image::Rgba([0, 0, 0, 0]);
    }
    let channel = |sum: f64| (sum / sums[3]).round().clamp(0.0, 255.0) as u8;
    ::image::Rgba([
        channel(sums[0]),
        channel(sums[1]),
        channel(sums[2]),
        sums[3].round().clamp(0.0, 255.0) as u8,
    ])
}

/// Sharpens the image with an unsharp mask of radius 1, adding `gain` times each color's
/// difference from a blurred copy. Transparency stays as it is.
fn sharpen(image: DynamicImage, gain: f32) -> DynamicImage {
    let (mut image, channels, colors) = match image {
        image @ DynamicImage::ImageLuma8(_) => (image, 1, 1),
        image @ DynamicImage::ImageLumaA8(_) => (image, 2, 1),
        image @ (DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_)) => {
            let channels = if image.color().has_alpha() { 4 } else { 3 };
            (image, channels, 3)
        }
        image if image.color().has_alpha() => (DynamicImage::ImageRgba8(image.into_rgba8()), 4, 3),
        image => (DynamicImage::ImageRgb8(image.into_rgb8()), 3, 3),
    };
    let blurred = image.blur(1.0);
    let pixels: &mut [u8] = match &mut image {
        DynamicImage::ImageLuma8(buffer) => buffer,
        DynamicImage::ImageLumaA8(buffer) => buffer,
        DynamicImage::ImageRgb8(buffer) => buffer,
        DynamicImage::ImageRgba8(buffer) => buffer,
        _ => unreachable!("the image was converted to 8-bit channels"),
    };

    for (index, (value, blurred)) in pixels.iter_mut().zip(blurred.as_bytes()).enumerate() {
        if index % channels < colors {
            let value_f = f32::from(*value);
            *value = (value_f + gain * (value_f - f32::from(*blurred)))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_changes_only_the_given_sides() {
        assert_eq!(resized((4000, 3000), Some(800), Some(600)), (800, 600));
        assert_eq!(resized((4000, 3000), Some(800), None), (800, 3000));
        assert_eq!(resized((4000, 3000), None, Some(600)), (4000, 600));
    }

    #[test]
    fn scale_keeps_the_proportions_and_never_enlarges() {
        assert_eq!(scaled_down((4000, 3000), Some(800), Some(600)), (800, 600));
        assert_eq!(scaled_down((4000, 3000), Some(800), Some(800)), (800, 600));
        assert_eq!(scaled_down((4000, 3000), Some(1000), Some(500)), (667, 500));
        assert_eq!(scaled_down((4000, 3000), Some(800), None), (800, 600));
        assert_eq!(scaled_down((4000, 3000), None, Some(600)), (800, 600));
        assert_eq!(scaled_down((100, 50), Some(800), Some(600)), (100, 50));
        assert_eq!(scaled_down((100, 50), Some(8000), None), (100, 50));
    }

    #[test]
    fn contain_fits_the_proportions_within_both_sides() {
        assert_eq!(contained((4000, 3000), 400, 400), (400, 300));
        assert_eq!(contained((3000, 4000), 400, 400), (300, 400));
        assert_eq!(contained((100, 50), 400, 400), (400, 200));
    }

    #[test]
    fn cover_crops_the_middle_of_the_longer_side() {
        assert_eq!(cover_crop((4000, 3000), 400, 400), (500.0, 0.0, 3000.0, 3000.0));
        assert_eq!(cover_crop((3000, 4000), 300, 100), (0.0, 1500.0, 3000.0, 1000.0));
    }
}

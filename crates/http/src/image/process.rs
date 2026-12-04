//! Runs an image's pipeline: decode, transform, encode.

use std::sync::LazyLock;

use bytes::Bytes;
use tokio::sync::Semaphore;

use super::codec::{self, DEFAULT_QUALITY, Format};
use super::processed::Image;
use super::transform::Transformation;
use crate::Result;

/// The most pixels an image may have unless it sets its own limit: enough for a 48-megapixel phone
/// photo.
pub(super) const DEFAULT_MAX_PIXELS: u64 = 50_000_000;

/// What to do to an image, in order, and how to encode the result.
#[derive(Clone, Debug)]
pub(super) struct Plan {
    pub(super) transformations: Vec<Transformation>,
    pub(super) format: Option<Format>,
    pub(super) quality: Option<u8>,
    pub(super) max_pixels: u64,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            transformations: Vec::new(),
            format: None,
            quality: None,
            max_pixels: DEFAULT_MAX_PIXELS,
        }
    }
}

impl Plan {
    /// Whether the plan keeps the image's bytes as they are.
    pub(super) fn is_unchanged(&self) -> bool {
        self.transformations.is_empty() && self.format.is_none() && self.quality.is_none()
    }
}

/// Image processing holds a decoded image in memory and keeps a core busy, so only as many images
/// as the machine has cores are processed at once. The others wait their turn.
static PERMITS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(std::thread::available_parallelism().map_or(4, usize::from)));

/// Runs the plan on Tokio's blocking pool, so decoding and encoding don't hold up the async
/// workers.
pub(super) async fn run(bytes: Bytes, plan: Plan) -> Result<Image> {
    let permit = PERMITS.acquire().await.expect("the image permits are never closed");

    crate::task::spawn_blocking(move || {
        let _permit = permit;
        process(bytes, &plan)
    })
    .await?
}

fn process(bytes: Bytes, plan: &Plan) -> Result<Image> {
    let header = codec::read_header(&bytes, plan.max_pixels)?;
    if plan.is_unchanged() {
        let (width, height) = header.oriented_dimensions();
        let format = header.format;
        drop(header);

        return Ok(Image::new(bytes, format, width, height));
    }

    let format = plan.format.unwrap_or(header.format);
    let mut image = header.decode()?;
    for transformation in &plan.transformations {
        image = transformation.apply(image, plan.max_pixels)?;
    }
    let encoded = codec::encode(&image, format, plan.quality.unwrap_or(DEFAULT_QUALITY))?;

    Ok(Image::new(encoded.into(), format, image.width(), image.height()))
}

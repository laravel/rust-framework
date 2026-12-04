//! Stores an image on a disk.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

use futures_util::TryFutureExt as _;

use super::pending::PendingImage;
use super::processed::Image;
use crate::Result;
use crate::error::ErrorInternals as _;

/// An image waiting to be stored on a disk, from [`PendingImage::store`], [`Image::store`], or
/// their `store_as`. Awaiting it processes the image, when it isn't yet, writes it to the disk, and
/// returns its path relative to the disk's root, such as `avatars/7kQ2...x9.webp`.
#[must_use = "an image is not stored until awaited"]
pub struct PendingStore {
    image: Stored,
    directory: String,
    name: Option<String>,
    disk: Option<String>,
    caller: &'static Location<'static>,
}

pub(super) enum Stored {
    Pending(PendingImage),
    Processed(Image),
}

impl PendingStore {
    #[track_caller]
    pub(super) fn new(image: Stored, directory: String, name: Option<String>) -> Self {
        Self {
            image,
            directory,
            name,
            disk: None,
            caller: Location::caller(),
        }
    }

    /// Store on this configured disk, such as `"s3"`, instead of the default.
    pub fn disk(mut self, name: impl Into<String>) -> Self {
        self.disk = Some(name.into());
        self
    }
}

impl IntoFuture for PendingStore {
    type Output = Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        let caller = self.caller;
        let stored = async move {
            let manager = crate::storage::manager();
            let disk = match &self.disk {
                Some(name) => manager.disk(name)?,
                None => manager.default_disk()?,
            };
            let image = match self.image {
                Stored::Pending(image) => image.await?,
                Stored::Processed(image) => image,
            };
            let name = match self.name {
                Some(name) => name,
                None => format!("{}.{}", crate::str::random(40), image.extension()),
            };
            let path = crate::storage::file_path(&self.directory, &name)?;
            disk.put(&path, image.into_bytes()).await?;

            Ok::<_, crate::Error>(path)
        };

        Box::pin(stored.map_err(move |error| error.returned_at(caller)))
    }
}

impl fmt::Debug for PendingStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("PendingStore");
        match &self.image {
            Stored::Pending(image) => debug.field("image", image),
            Stored::Processed(image) => debug.field("image", image),
        };
        debug
            .field("directory", &self.directory)
            .field("name", &self.name)
            .field("disk", &self.disk)
            .finish()
    }
}

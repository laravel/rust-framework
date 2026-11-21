//! Copying an uploaded file to a disk.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use crate::http::PendingStore;

impl<'a> IntoFuture for PendingStore<'a> {
    type Output = crate::Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let manager = super::manager();
            let disk = match self.disk {
                Some(name) => manager.disk(&name)?,
                None => manager.default_disk()?,
            };
            match self.name {
                Some(name) => disk.put_file_as(&self.directory, self.file, &name).await,
                None => disk.put_file(&self.directory, self.file).await,
            }
        })
    }
}

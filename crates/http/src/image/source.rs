//! Where an image's bytes come from.

use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt as _;
use tokio::io::AsyncReadExt as _;

use super::error::{file_too_large, invalid};
use crate::Result;
use crate::http::UploadedFile;
use crate::storage::{Disk, TooLarge};

/// The largest file Laravel reads as an image, from a path, an upload, a disk, or a URL. Bytes that
/// are already in memory have no such limit.
pub(super) const MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;

pub(super) enum Source {
    Bytes(Bytes),
    Base64(String),
    Path(PathBuf),
    Upload(UploadedFile),
    Disk(Disk, String),
    Url(String),
}

impl Source {
    /// Reads the image's encoded bytes.
    pub(super) async fn read(self) -> Result<Bytes> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Base64(text) => base64::engine::general_purpose::STANDARD
                .decode(text)
                .map(Bytes::from)
                .map_err(|_| invalid("it isn't valid Base64")),
            Self::Path(path) => read_file(&path).await,
            Self::Upload(file) => {
                if file.size() > MAX_FILE_SIZE {
                    return Err(file_too_large(MAX_FILE_SIZE));
                }
                read_file(file.path()).await
            }
            Self::Disk(disk, path) => disk.get_with_limit(&path, MAX_FILE_SIZE).await.map_err(|error| {
                if error.is::<TooLarge>() {
                    file_too_large(MAX_FILE_SIZE)
                } else {
                    error
                }
            }),
            Self::Url(url) => download(url).await,
        }
    }
}

async fn read_file(path: &Path) -> Result<Bytes> {
    let unreadable = |error: std::io::Error| {
        std::io::Error::new(
            error.kind(),
            format!("the image at {} can't be read: {error}", path.display()),
        )
    };

    let file = tokio::fs::File::open(path).await.map_err(unreadable)?;
    if file.metadata().await.map_err(unreadable)?.len() > MAX_FILE_SIZE {
        return Err(file_too_large(MAX_FILE_SIZE));
    }
    // The file may grow after its size is read...
    let mut contents = Vec::new();
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut contents)
        .await
        .map_err(unreadable)?;
    if contents.len() as u64 > MAX_FILE_SIZE {
        return Err(file_too_large(MAX_FILE_SIZE));
    }

    Ok(contents.into())
}

async fn download(url: String) -> Result<Bytes> {
    let response = crate::http::client::get(url).ensure_successful().stream().await?;
    let length = response
        .header("content-length")
        .and_then(|length| length.parse::<u64>().ok());
    if length.is_some_and(|length| length > MAX_FILE_SIZE) {
        return Err(file_too_large(MAX_FILE_SIZE));
    }

    let mut chunks = response.chunks();
    let mut bytes = BytesMut::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if (bytes.len() + chunk.len()) as u64 > MAX_FILE_SIZE {
            return Err(file_too_large(MAX_FILE_SIZE));
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(bytes.freeze())
}

/// Leaves out the bytes, and the URL, whose query may hold a token.
impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => f.debug_struct("Bytes").field("len", &bytes.len()).finish(),
            Self::Base64(text) => f.debug_struct("Base64").field("len", &text.len()).finish(),
            Self::Path(path) => f.debug_tuple("Path").field(path).finish(),
            Self::Upload(file) => f.debug_tuple("Upload").field(file).finish(),
            Self::Disk(_, path) => f.debug_struct("Disk").field("path", path).finish_non_exhaustive(),
            Self::Url(_) => f.debug_struct("Url").finish_non_exhaustive(),
        }
    }
}

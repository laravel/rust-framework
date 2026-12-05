use std::{
    collections::HashSet,
    time::{Duration, SystemTime},
};

use futures_util::{StreamExt, TryStreamExt};
use opendal::{EntryMode, ErrorKind, Operator};

use super::{ByteStream, EntryStream, Metadata, ReadFile, SignedRequest, error};
use crate::{Result, config::filesystems::OpendalDisk};

#[derive(Debug, Clone)]
pub(crate) struct Opendal {
    operator: Operator,
    public_url: Option<String>,
}

impl Opendal {
    pub fn new(config: &OpendalDisk) -> Self {
        // OpenDAL leaves the default transport uninstalled with rustls-no-provider.
        // Installing its lazy default preserves per-operator and existing process transports.
        #[cfg(feature = "opendal-http")]
        opendal_http_transport_reqwest::install_default();
        Self {
            operator: config.operator.clone(),
            public_url: config.public_url.clone(),
        }
    }

    pub fn operator(&self) -> &Operator {
        &self.operator
    }

    pub fn public_url(&self) -> Option<String> {
        self.public_url.clone()
    }

    async fn stat_file(&self, path: &str) -> Result<opendal::Metadata> {
        let meta = self.operator.stat(path).await.map_err(|err| map_err(path, err))?;
        if !meta.is_file() {
            return Err(error::not_found(path));
        }
        Ok(meta)
    }

    pub async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        let meta = self.stat_file(path).await?;
        let metadata = file_metadata(path, &meta);
        let selected = match range.map(|value| super::web::byte_range(value, metadata.size)) {
            Some(Ok(Some((start, length)))) => Some(start..start + length),
            Some(Err(())) => {
                return Ok(ReadFile {
                    metadata,
                    stream: Box::pin(futures_util::stream::empty()),
                });
            }
            Some(Ok(None)) | None => None,
        };
        let mut reader = self.operator.reader_with(path);
        if self.operator.info().capability().read_with_if_match
            && let Some(etag) = meta.etag()
        {
            reader = reader.if_match(etag);
        }
        let reader = reader.await.map_err(|err| map_err(path, err))?;
        let stream = match selected {
            Some(range) => reader.into_bytes_stream(range).await,
            None => reader.into_bytes_stream(..).await,
        }
        .map_err(|err| map_err(path, err))?;
        let path = path.to_owned();
        Ok(ReadFile {
            metadata,
            stream: Box::pin(stream.map_err(move |err| error::io(&path, err))),
        })
    }

    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        Ok(file_metadata(path, &self.stat_file(path).await?))
    }

    pub async fn write(&self, path: &str, mut stream: ByteStream) -> Result<()> {
        let mut writer = self.operator.writer_with(path);
        if self.operator.info().capability().write_with_content_type
            && let Some(content_type) = mime_guess::from_path(path).first_raw()
        {
            writer = writer.content_type(content_type);
        }
        let mut writer = writer.await.map_err(|err| map_err(path, err))?;
        while let Some(chunk) = stream.next().await {
            let result = match chunk {
                Ok(bytes) => writer.write(bytes).await.map_err(|err| map_err(path, err)),
                Err(err) => Err(err),
            };
            if let Err(err) = result {
                let _ = writer.abort().await;
                return Err(err);
            }
        }
        writer.close().await.map_err(|err| map_err(path, err))?;
        Ok(())
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        ignore_missing(path, self.operator.delete(path).await)
    }

    pub async fn make_directory(&self, path: &str) -> Result<()> {
        // OpenDAL simulates create_dir on object stores by writing an empty directory marker.
        self.operator
            .create_dir(&format!("{path}/"))
            .await
            .map_err(|err| map_err(path, err))
    }

    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        let dir = format!("{path}/");
        match self.operator.stat(&dir).await {
            Ok(meta) if meta.is_dir() => return Ok(true),
            Err(err) if err.kind() != ErrorKind::NotFound => return Err(map_err(path, err)),
            _ => {}
        }
        let first = async {
            let mut entries = self.operator.lister_with(&dir).limit(1).await?;
            entries.try_next().await
        }
        .await;
        match first {
            Ok(entry) => Ok(entry.is_some()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(map_err(path, err)),
        }
    }

    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        ignore_missing(
            path,
            self.operator.delete_with(&format!("{path}/")).recursive(true).await,
        )
    }

    pub fn list(self, path: String, recursive: bool, directories: bool) -> EntryStream {
        let operator = self.operator;
        Box::pin(async_stream::try_stream! {
            let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
            let mut entries = match operator.lister_with(&prefix).recursive(recursive).await {
                Err(err) if err.kind() == ErrorKind::NotFound => return,
                other => other.map_err(|err| map_err(&path, err))?,
            };
            let mut seen = HashSet::new();
            while let Some(entry) = entries.next().await {
                let entry = match entry {
                    Err(err) if err.kind() == ErrorKind::NotFound => break,
                    other => other.map_err(|err| map_err(&path, err))?,
                };
                let key = entry.path().trim_matches('/');
                if key.is_empty() || key == path { continue; }
                let mode = match entry.metadata().mode() {
                    EntryMode::Unknown => operator.stat(entry.path()).await.map_err(|err| map_err(key, err))?.mode(),
                    mode => mode,
                };
                if directories {
                    if recursive && let Some(relative) = key.strip_prefix(&prefix) {
                        for (slash, _) in relative.match_indices('/') {
                            let parent = &key[..prefix.len() + slash];
                            if seen.insert(parent.to_owned()) { yield parent.to_owned(); }
                        }
                    }
                    if mode == EntryMode::DIR && seen.insert(key.to_owned()) { yield key.to_owned(); }
                } else if mode == EntryMode::FILE {
                    yield key.to_owned();
                }
            }
        })
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<bool> {
        if !self.operator.info().capability().copy {
            return Ok(false);
        }
        native_transfer(from, self.operator.copy(from, to).await)
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<bool> {
        if !self.operator.info().capability().rename {
            return Ok(false);
        }
        native_transfer(from, self.operator.rename(from, to).await)
    }

    pub async fn presign(&self, path: &str, expires: SystemTime, upload: bool) -> Result<SignedRequest> {
        let duration = time_to_expiry(expires)?;
        let cap = self.operator.info().capability();
        let request = if upload {
            if !cap.presign_write {
                return Err(error::unsupported("this disk cannot sign upload URLs"));
            }
            self.operator
                .presign_write(path, duration)
                .await
                .map_err(|err| map_err(path, err))?
        } else {
            if !cap.presign_read {
                return Err(error::unsupported("this disk cannot sign download URLs"));
            }
            self.operator
                .presign_read(path, duration)
                .await
                .map_err(|err| map_err(path, err))?
        };
        Ok(SignedRequest {
            url: request.uri().to_string(),
            method: request.method().clone(),
            headers: request.header().clone(),
        })
    }
}

fn file_metadata(path: &str, meta: &opendal::Metadata) -> Metadata {
    Metadata {
        size: meta.content_length(),
        content_type: meta
            .content_type()
            .or_else(|| mime_guess::from_path(path).first_raw())
            .map(str::to_owned),
        last_modified: meta.last_modified().map(Into::into),
    }
}

fn map_err(path: &str, err: opendal::Error) -> crate::Error {
    if err.kind() == ErrorKind::NotFound {
        error::not_found(path)
    } else {
        err.into()
    }
}

fn ignore_missing(path: &str, result: opendal::Result<()>) -> Result<()> {
    match result {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        other => other.map_err(|err| map_err(path, err)),
    }
}

fn native_transfer<T>(path: &str, result: opendal::Result<T>) -> Result<bool> {
    match result {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::Unsupported => Ok(false),
        Err(err) => Err(map_err(path, err)),
    }
}

fn time_to_expiry(expires: SystemTime) -> Result<Duration> {
    expires
        .duration_since(SystemTime::now())
        .map_err(|_| error::unsupported("temporary URLs need a future expiration"))
}

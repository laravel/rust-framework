//! The `file` store: one file per key.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::sync::Mutex;

use super::store::{NotAnInteger, Store};
use crate::error::Result;

/// Seconds since the Unix epoch that means "until forgotten", as PHP Laravel writes it.
const FOREVER: u64 = 9_999_999_999;

/// Keeps each value in a file: the `file` store.
///
/// The file for a key is the hex SHA-1 of the key, at `ab/cd/<hash>`. Its
/// contents are a 10-digit Unix expiry — `9999999999` when the value is kept
/// until forgotten — followed by the value. Locks use the same layout under
/// `locks/`.
///
/// [`add`](Store::add), [`increment`](Store::increment), [`touch`](Store::touch)
/// and the lock methods are atomic in this process.
///
/// ```
/// use std::time::Duration;
///
/// use laravel::cache::{Cache, FileStore};
///
/// # async fn example() -> laravel::Result<()> {
/// let cache = Cache::new(FileStore::new("storage/framework/cache/data"));
/// cache.put("greeting", "Hello", Duration::from_secs(60)).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct FileStore {
    directory: PathBuf,
    // ponytail: one mutex per process. Other processes sharing the directory can still race; use file locks if they do.
    gate: Arc<Mutex<()>>,
}

impl std::fmt::Debug for FileStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileStore")
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl FileStore {
    /// Keep cached values in `directory`, which is created when a value is written.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            gate: Arc::new(Mutex::new(())),
        }
    }

    fn path(&self, key: &str) -> PathBuf {
        hashed_path(&self.directory, key)
    }

    fn lock_path(&self, name: &str) -> PathBuf {
        hashed_path(&self.directory.join("locks"), name)
    }
}

impl Store for FileStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        let _gate = self.gate.lock().await;
        Ok(live(&self.path(key)).await?.map(|payload| payload.value))
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        let _gate = self.gate.lock().await;
        write_file(&self.path(key), expiry_after(Some(ttl)), &value).await?;
        Ok(true)
    }

    async fn forever(&self, key: &str, value: String) -> Result<bool> {
        let _gate = self.gate.lock().await;
        write_file(&self.path(key), FOREVER, &value).await?;
        Ok(true)
    }

    async fn add(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let path = self.path(key);
        if live(&path).await?.is_some() {
            return Ok(false);
        }
        write_file(&path, expiry_after(ttl), &value).await?;
        Ok(true)
    }

    async fn increment(&self, key: &str, by: i64) -> Result<i64> {
        let _gate = self.gate.lock().await;
        let path = self.path(key);
        let Some(payload) = live(&path).await? else {
            write_file(&path, FOREVER, &by.to_string()).await?;
            return Ok(by);
        };

        let value = payload
            .value
            .parse::<i64>()
            .map_err(|_| NotAnInteger::new(key))?
            .saturating_add(by);
        write_file(&path, payload.expiry, &value.to_string()).await?;
        Ok(value)
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let path = self.path(key);
        let Some(payload) = live(&path).await? else {
            return Ok(false);
        };
        write_file(&path, expiry_after(Some(ttl)), &payload.value).await?;
        Ok(true)
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let _gate = self.gate.lock().await;
        remove_file(&self.path(key)).await
    }

    async fn flush(&self) -> Result<bool> {
        let _gate = self.gate.lock().await;
        match tokio::fs::remove_dir_all(&self.directory).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error.into()),
        }
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let path = self.lock_path(name);
        if live(&path).await?.is_some() {
            return Ok(false);
        }
        write_file(&path, expiry_after(ttl), owner).await?;
        Ok(true)
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let path = self.lock_path(name);
        if live(&path).await?.is_none_or(|lock| lock.value != owner) {
            return Ok(false);
        }
        remove_file(&path).await
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        let _gate = self.gate.lock().await;
        remove_file(&self.lock_path(name)).await?;
        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let path = self.lock_path(name);
        if live(&path).await?.is_none_or(|lock| lock.value != owner) {
            return Ok(false);
        }
        write_file(&path, expiry_after(ttl), owner).await?;
        Ok(true)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let _gate = self.gate.lock().await;
        Ok(live(&self.lock_path(name)).await?.map(|lock| lock.value))
    }
}

struct Payload {
    expiry: u64,
    value: String,
}

fn hashed_path(root: &Path, key: &str) -> PathBuf {
    let hash = hex::encode(Sha1::digest(key.as_bytes()));
    root.join(&hash[..2]).join(&hash[2..4]).join(hash)
}

fn expiry_after(ttl: Option<Duration>) -> u64 {
    let Some(ttl) = ttl else {
        return FOREVER;
    };

    // Whole seconds, as PHP Laravel writes them, rounded up so a value is
    // never expired before its TTL.
    let seconds = ttl.as_secs() + u64::from(ttl.subsec_nanos() > 0);
    super::unix_now().saturating_add(seconds).min(FOREVER)
}

fn is_expired(expiry: u64) -> bool {
    expiry < FOREVER && super::unix_now() >= expiry
}

async fn read_payload(path: &Path) -> Result<Option<Payload>> {
    let contents = match tokio::fs::read_to_string(path).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };

    Ok(parse_payload(&contents))
}

fn parse_payload(contents: &str) -> Option<Payload> {
    let (expiry, value) = contents.split_at_checked(10)?;
    Some(Payload {
        expiry: expiry.parse().ok()?,
        value: value.to_owned(),
    })
}

/// The value at `path` when it hasn't expired. Deletes it when it has.
async fn live(path: &Path) -> Result<Option<Payload>> {
    let Some(payload) = read_payload(path).await? else {
        return Ok(None);
    };
    if !is_expired(payload.expiry) {
        return Ok(Some(payload));
    }

    remove_file(path).await?;
    Ok(None)
}

async fn write_file(path: &Path, expiry: u64, value: &str) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::other("cache path has no directory").into());
    };
    tokio::fs::create_dir_all(parent).await?;

    // A temporary file in the same directory, then rename, so a reader never
    // sees a half-written value. Each write names its own file.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or(std::ffi::OsStr::new("value"));
    let temporary = parent.join(format!(
        ".{}.{}.{write}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));

    let written = match tokio::fs::write(&temporary, format!("{expiry:010}{value}")).await {
        Ok(()) => tokio::fs::rename(&temporary, path).await,
        Err(error) => Err(error),
    };
    if written.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }

    Ok(written?)
}

async fn remove_file(path: &Path) -> Result<bool> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

//! The `file` store: one file per key.

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest, Sha1};
use tokio::sync::Mutex;

use super::parse_integer;
use super::store::{Hits, NotAnInteger, Overflow, Store};
use crate::error::Result;

/// Seconds since the Unix epoch that means "until forgotten", as PHP Laravel writes it.
const FOREVER: u64 = 9_999_999_999;

/// The file every process using the directory locks around each change.
const GATE: &str = ".lock";

/// The fewest changes between sweeps for expired files.
const SWEEP_AFTER: usize = 1000;

/// How many expired files a sweep removes per hold of the directory lock,
/// so it never holds up other changes for long.
const SWEEP_BATCH: usize = 256;

/// How old a temporary file must be before a sweep removes it: one left by
/// a process that died mid-write, not one being written.
const ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

/// Keeps each value in a file: the `file` store.
///
/// The file for a key is the hex SHA-1 of the key, at `ab/cd/<hash>`. Its
/// contents are a 10-digit Unix expiry — `9999999999` when the value is kept
/// until forgotten — followed by the value. Locks use the same layout under
/// `locks/`.
///
/// Every change takes an exclusive OS file lock on the directory's `.lock`
/// file, so [`add`](Store::add), [`increment`](Store::increment),
/// [`touch`](Store::touch) and the lock methods are atomic for every process
/// and store using the directory. The directory must be on a filesystem
/// with working file locks: a local disk, not an NFS mount without them.
///
/// Expired files are removed when they're read, and swept in the
/// background now and then, so values that are never read again don't
/// stay on disk.
/// ```
/// use std::time::Duration;
///
/// use laravel::cache::{Cache, FileStore};
///
/// # async fn example() -> laravel::Result<()> {
/// let cache = Cache::new(FileStore::new("/var/cache/reports"));
/// cache.put("greeting", "Hello", Duration::from_secs(60)).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct FileStore {
    directory: PathBuf,
    /// Queues this store's changes, so they wait here rather than each
    /// holding a blocking thread while it waits for the file lock.
    queue: Arc<Mutex<()>>,
    sweeper: Arc<Sweeper>,
}

/// When to sweep: after as many changes as the directory held files at the
/// last sweep, and at least [`SWEEP_AFTER`], so sweeping costs a constant
/// amount per change.
#[derive(Debug)]
struct Sweeper {
    changes: AtomicUsize,
    due: AtomicUsize,
    sweeping: AtomicBool,
}

impl Default for Sweeper {
    fn default() -> Self {
        Self {
            changes: AtomicUsize::new(0),
            due: AtomicUsize::new(SWEEP_AFTER),
            sweeping: AtomicBool::new(false),
        }
    }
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
            queue: Arc::new(Mutex::new(())),
            sweeper: Arc::default(),
        }
    }

    /// Run a change with the directory locked, on a blocking thread, whole:
    /// a caller that stops waiting can't leave it half done.
    ///
    /// The change gets the application's time, read here, since the
    /// blocking thread is outside the application's context.
    async fn locked<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Path, SystemTime) -> std::io::Result<T> + Send + 'static,
    ) -> Result<T> {
        let _queue = self.queue.lock().await;
        let directory = self.directory.clone();
        let now = crate::clock::system_now();

        let changed = tokio::task::spawn_blocking(move || with_gate(&directory, || change(&directory, now))).await?;
        self.sweep_now_and_then(now);

        Ok(changed?)
    }

    /// Remove expired files in the background, now and then, since files
    /// that are never read again, such as a rate limiter's per-client
    /// counts, would otherwise stay until the cache is flushed.
    fn sweep_now_and_then(&self, now: SystemTime) {
        let sweeper = &self.sweeper;
        let changes = sweeper.changes.fetch_add(1, Ordering::Relaxed) + 1;
        if changes < sweeper.due.load(Ordering::Relaxed) || sweeper.sweeping.swap(true, Ordering::Acquire) {
            return;
        }
        sweeper.changes.store(0, Ordering::Relaxed);

        let (sweeper, directory) = (Arc::clone(sweeper), self.directory.clone());
        tokio::task::spawn_blocking(move || {
            match sweep(&directory, now) {
                Ok(files) => sweeper.due.store(files.max(SWEEP_AFTER), Ordering::Relaxed),
                Err(error) => tracing::warn!(%error, "sweeping expired cache files failed"),
            }
            sweeper.sweeping.store(false, Ordering::Release);
        });
    }
}

impl Store for FileStore {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        // Values are replaced by renaming, so reading needs no lock: only
        // removing one that has expired does.
        let path = key_path(&self.directory, key);
        let Some(payload) = read_payload(&path).await? else {
            return Ok(None);
        };
        if !payload.is_expired(crate::clock::system_now()) {
            return Ok(Some(payload.value));
        }

        self.locked(move |_, now| live(&path, now).map(|_| ())).await?;
        Ok(None)
    }

    async fn put(&self, key: &str, value: Vec<u8>, ttl: Duration) -> Result<bool> {
        let key = key.to_owned();
        self.locked(move |directory, now| {
            write_file(&key_path(directory, &key), expires_after(now, Some(ttl)), &value)?;
            Ok(true)
        })
        .await
    }

    async fn forever(&self, key: &str, value: Vec<u8>) -> Result<bool> {
        let key = key.to_owned();
        self.locked(move |directory, _| {
            write_file(&key_path(directory, &key), FOREVER, &value)?;
            Ok(true)
        })
        .await
    }

    async fn add(&self, key: &str, value: Vec<u8>, ttl: Option<Duration>) -> Result<bool> {
        let key = key.to_owned();
        self.locked(move |directory, now| {
            let path = key_path(directory, &key);
            if live(&path, now)?.is_some() {
                return Ok(false);
            }
            write_file(&path, expires_after(now, ttl), &value)?;
            Ok(true)
        })
        .await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<i64> {
        let key = key.to_owned();
        self.locked(move |directory, now| {
            let path = key_path(directory, &key);
            let Some(payload) = live(&path, now)? else {
                write_file(&path, FOREVER, by.to_string().as_bytes())?;
                return Ok(Ok(by));
            };

            let Some(value) = parse_integer::<i64>(&payload.value) else {
                return Ok(Err(NotAnInteger::new(&key).into()));
            };
            let Some(value) = value.checked_add(by) else {
                return Ok(Err(Overflow::new(&key).into()));
            };
            write_file(&path, payload.expiry, value.to_string().as_bytes())?;
            Ok(Ok(value))
        })
        .await?
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let key = key.to_owned();
        self.locked(move |directory, now| {
            let path = key_path(directory, &key);
            let Some(payload) = live(&path, now)? else {
                return Ok(false);
            };
            write_file(&path, expires_after(now, Some(ttl)), &payload.value)?;
            Ok(true)
        })
        .await
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let key = key.to_owned();
        self.locked(move |directory, _| remove_file(&key_path(directory, &key)))
            .await
    }

    async fn flush(&self) -> Result<bool> {
        self.locked(|directory, _| {
            // Every value's directory, leaving the locks and dotfiles such as
            // `.gitignore` and the gate.
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                let name = entry.file_name();
                if name == "locks" || name.to_string_lossy().starts_with('.') {
                    continue;
                }
                match std::fs::remove_dir_all(entry.path()) {
                    Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
            }
            Ok(true)
        })
        .await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let (name, owner) = (name.to_owned(), owner.to_owned());
        self.locked(move |directory, now| {
            let path = lock_path(directory, &name);
            if live(&path, now)?.is_some() {
                return Ok(false);
            }
            write_file(&path, expires_after(now, ttl), owner.as_bytes())?;
            Ok(true)
        })
        .await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let (name, owner) = (name.to_owned(), owner.to_owned());
        self.locked(move |directory, now| {
            let path = lock_path(directory, &name);
            if live(&path, now)?.is_none_or(|lock| lock.value != owner.as_bytes()) {
                return Ok(false);
            }
            remove_file(&path)
        })
        .await
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        let name = name.to_owned();
        self.locked(move |directory, _| remove_file(&lock_path(directory, &name)).map(|_| ()))
            .await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let (name, owner) = (name.to_owned(), owner.to_owned());
        self.locked(move |directory, now| {
            let path = lock_path(directory, &name);
            if live(&path, now)?.is_none_or(|lock| lock.value != owner.as_bytes()) {
                return Ok(false);
            }
            write_file(&path, expires_after(now, ttl), owner.as_bytes())?;
            Ok(true)
        })
        .await
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let path = lock_path(&self.directory, name);
        let now = crate::clock::system_now();

        Ok(read_payload(&path)
            .await?
            .filter(|lock| !lock.is_expired(now))
            .and_then(|lock| String::from_utf8(lock.value).ok()))
    }

    async fn hit(&self, key: &str, window: Duration) -> Result<Hits> {
        let key = key.to_owned();
        self.locked(move |directory, now| {
            let path = key_path(directory, &key);
            let (count, expiry) = match live(&path, now)? {
                None => (0, FOREVER),
                Some(payload) => match parse_integer::<u64>(&payload.value) {
                    Some(count) => (count, payload.expiry),
                    None => return Ok(Err(NotAnInteger::new(&key).into())),
                },
            };
            let Some(count) = count.checked_add(1) else {
                return Ok(Err(Overflow::new(&key).into()));
            };
            let expiry = if expiry == FOREVER {
                expires_after(now, Some(window))
            } else {
                expiry
            };

            write_file(&path, expiry, count.to_string().as_bytes())?;
            Ok(Ok(Hits {
                count,
                resets_in: resets_in(expiry, now),
            }))
        })
        .await?
    }

    async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        let now = crate::clock::system_now();
        let Some(payload) = read_payload(&key_path(&self.directory, key)).await? else {
            return Ok(None);
        };
        if payload.is_expired(now) {
            return Ok(None);
        }

        Ok(Some(Hits {
            count: parse_integer(&payload.value).ok_or_else(|| NotAnInteger::new(key))?,
            resets_in: resets_in(payload.expiry, now),
        }))
    }
}

/// How long from `now` until a whole-second expiry, or [`Duration::MAX`] for none.
fn resets_in(expiry: u64, now: SystemTime) -> Duration {
    if expiry >= FOREVER {
        return Duration::MAX;
    }
    (UNIX_EPOCH + Duration::from_secs(expiry))
        .duration_since(now)
        .unwrap_or_default()
}

struct Payload {
    expiry: u64,
    value: Vec<u8>,
}

impl Payload {
    fn parse(mut contents: Vec<u8>) -> Option<Self> {
        let expiry = parse_integer(contents.get(..10)?)?;
        contents.drain(..10);

        Some(Self {
            expiry,
            value: contents,
        })
    }

    fn is_expired(&self, now: SystemTime) -> bool {
        is_expired(self.expiry, now)
    }
}

/// Run `change` with the directory's lock, which every process using the
/// directory takes around each change.
fn with_gate<T>(directory: &Path, change: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
    std::fs::create_dir_all(directory)?;
    let gate = File::options().create(true).append(true).open(directory.join(GATE))?;
    // Released when `gate` is dropped, or by the OS if the process dies.
    gate.lock()?;
    change()
}

/// Remove the directory's expired values and locks, and temporary files
/// abandoned mid-write. Returns how many files it found.
///
/// Expired files are found without the lock, then each is checked again
/// and removed with it, in batches, so a value written since is kept.
fn sweep(directory: &Path, now: SystemTime) -> std::io::Result<usize> {
    let mut files = 0;
    let mut expired = Vec::new();
    let mut directories = vec![directory.to_owned()];

    while let Some(current) = directories.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();

            if entry.file_type()?.is_dir() {
                directories.push(path);
            } else if name.ends_with(".tmp") {
                let abandoned = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age > ABANDONED_AFTER));
                if abandoned {
                    remove_file(&path)?;
                }
            } else if !name.starts_with('.') {
                files += 1;
                if read_expiry(&path).is_some_and(|expiry| is_expired(expiry, now)) {
                    expired.push(path);
                }
            }
        }
    }

    for batch in expired.chunks(SWEEP_BATCH) {
        with_gate(directory, || {
            for path in batch {
                live(path, now)?;
            }
            Ok(())
        })?;
    }

    Ok(files)
}

/// A file's expiry, from its first 10 bytes.
fn read_expiry(path: &Path) -> Option<u64> {
    use std::io::Read;

    let mut expiry = [0; 10];
    File::open(path).ok()?.read_exact(&mut expiry).ok()?;
    parse_integer(&expiry)
}

fn key_path(directory: &Path, key: &str) -> PathBuf {
    hashed_path(directory, key)
}

fn lock_path(directory: &Path, name: &str) -> PathBuf {
    hashed_path(&directory.join("locks"), name)
}

fn hashed_path(root: &Path, key: &str) -> PathBuf {
    let hash = hex::encode(Sha1::digest(key.as_bytes()));
    root.join(&hash[..2]).join(&hash[2..4]).join(hash)
}

/// Whether an expiry has passed: at the whole second it names, as in PHP Laravel.
fn is_expired(expiry: u64, now: SystemTime) -> bool {
    expiry < FOREVER && unix_seconds(now) >= expiry
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// The expiry for a TTL from `now`, in whole seconds, as PHP Laravel writes
/// it: the instant it expires, rounded up, so a value is never expired
/// before its TTL.
fn expires_after(now: SystemTime, ttl: Option<Duration>) -> u64 {
    let Some(expires) = ttl
        .and_then(|ttl| now.checked_add(ttl))
        .and_then(|expires| expires.duration_since(UNIX_EPOCH).ok())
    else {
        return FOREVER;
    };

    (expires.as_secs() + u64::from(expires.subsec_nanos() > 0)).min(FOREVER)
}

/// The payload at `path`, or `None` when there's none or it's corrupt.
async fn read_payload(path: &Path) -> Result<Option<Payload>> {
    match tokio::fs::read(path).await {
        Ok(contents) => Ok(Payload::parse(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The payload at `path` when it hasn't expired, removing it when it has.
/// For changes, with the directory locked.
fn live(path: &Path, now: SystemTime) -> std::io::Result<Option<Payload>> {
    let payload = match std::fs::read(path) {
        Ok(contents) => Payload::parse(contents),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match payload {
        Some(payload) if !payload.is_expired(now) => Ok(Some(payload)),
        Some(_) => remove_file(path).map(|_| None),
        None => Ok(None),
    }
}

/// Write to a temporary file beside `path` and rename it into place, so a
/// reader never sees a half-written value.
fn write_file(path: &Path, expiry: u64, value: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::other("cache path has no directory"));
    };
    std::fs::create_dir_all(parent)?;

    static WRITES: AtomicU64 = AtomicU64::new(0);
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or(std::ffi::OsStr::new("value"));
    let temporary = parent.join(format!(
        ".{}.{}.{write}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));

    let mut contents = format!("{expiry:010}").into_bytes();
    contents.extend_from_slice(value);
    let written = std::fs::write(&temporary, contents).and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

fn remove_file(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

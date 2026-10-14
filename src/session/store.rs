//! Where session data is kept, for drivers that keep it server-side.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;

use crate::error::Result;
use crate::http::Request;

/// Keeps session payloads by session ID.
///
/// Laravel Omega has [`FileStore`] and [`MemoryStore`]. A package adds another,
/// such as Redis, by implementing this trait and registering a named factory
/// with [`Drivers::extend`](super::Drivers::extend). Applications can also
/// use [`StartSession::with_store`](super::StartSession::with_store) directly:
///
/// ```
/// use std::time::Duration;
///
/// use laravel::session::{Identity, SessionStore};
///
/// struct RedisStore { /* a connection pool */ }
///
/// impl SessionStore for RedisStore {
///     async fn read(&self, id: &str, lifetime: Duration) -> laravel::Result<Option<String>> {
///         // GET session:{id}...
///         # Ok(None)
///     }
///
///     async fn write(&self, id: &str, payload: String, lifetime: Duration, _identity: &Identity) -> laravel::Result<()> {
///         // SET session:{id} payload EX lifetime: Redis expires it, so there's no garbage to collect...
///         # Ok(())
///     }
///
///     async fn destroy(&self, id: &str) -> laravel::Result<()> {
///         // DEL session:{id}...
///         # Ok(())
///     }
/// }
/// ```
///
/// Payloads are already serialized, and encrypted when `SESSION_ENCRYPT` is on.
/// IDs are 40 ASCII letters and digits, so they're safe in file names and keys.
pub trait SessionStore: Send + Sync + 'static {
    /// The payload of a session that hasn't been idle longer than `lifetime`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read. A missing or expired session
    /// isn't an error: it's `None`.
    fn read(&self, id: &str, lifetime: Duration) -> impl Future<Output = Result<Option<String>>> + Send;

    /// Store a session's payload. Stores that expire data themselves can
    /// use `lifetime`, and stores that keep who a session belongs to can
    /// use `identity`, from the request saving it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        identity: &Identity,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Remove a session, such as after its ID was regenerated.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written. A missing session isn't an error.
    fn destroy(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    /// Remove sessions idle longer than `lifetime`, now and then, as the
    /// session config's lottery decides. Does nothing by default, for
    /// stores that expire data themselves.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be cleaned. The request carries on.
    fn collect_garbage(&self, lifetime: Duration) -> impl Future<Output = Result<()>> + Send {
        let _ = lifetime;
        async { Ok(()) }
    }
}

impl<S: SessionStore> SessionStore for Arc<S> {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        self.as_ref().read(id, lifetime).await
    }

    async fn write(&self, id: &str, payload: String, lifetime: Duration, identity: &Identity) -> Result<()> {
        self.as_ref().write(id, payload, lifetime, identity).await
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.as_ref().destroy(id).await
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.as_ref().collect_garbage(lifetime).await
    }
}

/// Who a session belongs to, as of the request saving it: the client's IP
/// address and user agent. Stores may keep it so users can see where
/// they're signed in, as the `database` driver does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    ip_address: Option<IpAddr>,
    user_agent: Option<String>,
}

/// The longest user agent kept, in characters.
const USER_AGENT_LENGTH: usize = 500;

impl Identity {
    pub(super) fn from_request(request: &Request) -> Self {
        let user_agent = request.headers().get(http::header::USER_AGENT).map(|value| {
            String::from_utf8_lossy(value.as_bytes())
                .chars()
                .take(USER_AGENT_LENGTH)
                .collect()
        });

        Self {
            ip_address: request.ip(),
            user_agent,
        }
    }

    /// The client's IP address, as [`Request::ip`] reports it.
    pub fn ip_address(&self) -> Option<IpAddr> {
        self.ip_address
    }

    /// The client's `User-Agent` header, up to its first 500 characters.
    pub fn user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }
}

/// Keeps each session in a file, named by its ID: the `file` driver.
#[derive(Debug, Clone)]
pub struct FileStore {
    directory: PathBuf,
}

impl FileStore {
    /// Keep sessions in the directory, which is created when needed.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

impl SessionStore for FileStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        let path = self.directory.join(id);

        // A session that was never written, or can't be read, starts fresh...
        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            return Ok(None);
        };
        if metadata
            .modified()
            .map_or(true, |modified| is_expired(modified, lifetime))
        {
            return Ok(None);
        }

        Ok(tokio::fs::read_to_string(path).await.ok())
    }

    async fn write(&self, id: &str, payload: String, _lifetime: Duration, _identity: &Identity) -> Result<()> {
        static WRITES: AtomicU64 = AtomicU64::new(0);

        tokio::fs::create_dir_all(&self.directory).await?;

        // Rename a complete temporary file so concurrent readers never see a partial session...
        // Each write needs its own file so concurrent requests don't overwrite or rename each other's...
        let write = WRITES.fetch_add(1, Ordering::Relaxed);
        let temporary = self.directory.join(format!(".{id}.{}.{write}.tmp", std::process::id()));

        let written = match tokio::fs::write(&temporary, payload).await {
            Ok(()) => tokio::fs::rename(&temporary, self.directory.join(id)).await,
            Err(error) => Err(error),
        };
        if written.is_err() {
            let _ = tokio::fs::remove_file(&temporary).await;
        }

        Ok(written?)
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        match tokio::fs::remove_file(self.directory.join(id)).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.directory).await else {
            return Ok(());
        };

        while let Some(entry) = entries.next_entry().await? {
            // Preserve dotfiles except this store's temporary session files...
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && !name.ends_with(".tmp") {
                continue;
            }

            let expired = entry
                .metadata()
                .await
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .is_some_and(|modified| is_expired(modified, lifetime));

            if expired {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }

        Ok(())
    }
}

fn is_expired(modified: SystemTime, lifetime: Duration) -> bool {
    crate::clock::system_now().duration_since(modified).unwrap_or_default() > lifetime
}

/// Keeps sessions in memory, for tests: the `memory` driver. Clones share
/// the sessions, which are lost when the process exits.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    sessions: Arc<Mutex<HashMap<String, (String, SystemTime)>>>,
}

impl MemoryStore {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, (String, SystemTime)>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SessionStore for MemoryStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        Ok(self
            .sessions()
            .get(id)
            .filter(|(_, written)| !is_expired(*written, lifetime))
            .map(|(payload, _)| payload.clone()))
    }

    async fn write(&self, id: &str, payload: String, _lifetime: Duration, _identity: &Identity) -> Result<()> {
        self.sessions()
            .insert(id.to_owned(), (payload, crate::clock::system_now()));
        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.sessions().remove(id);
        Ok(())
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.sessions()
            .retain(|_, (_, written)| !is_expired(*written, lifetime));
        Ok(())
    }
}

/// A [`SessionStore`] behind a pointer, so the store can be chosen when
/// the application runs. `SessionStore`'s `async fn`s can't be called
/// through `dyn`, so this boxes their futures.
pub(super) trait ErasedStore: Send + Sync {
    fn read<'a>(&'a self, id: &'a str, lifetime: Duration) -> BoxFuture<'a, Result<Option<String>>>;
    fn write<'a>(
        &'a self,
        id: &'a str,
        payload: String,
        lifetime: Duration,
        identity: &'a Identity,
    ) -> BoxFuture<'a, Result<()>>;
    fn destroy<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>>;
    fn collect_garbage(&self, lifetime: Duration) -> BoxFuture<'_, Result<()>>;
}

impl<S: SessionStore> ErasedStore for S {
    fn read<'a>(&'a self, id: &'a str, lifetime: Duration) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(SessionStore::read(self, id, lifetime))
    }

    fn write<'a>(
        &'a self,
        id: &'a str,
        payload: String,
        lifetime: Duration,
        identity: &'a Identity,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(SessionStore::write(self, id, payload, lifetime, identity))
    }

    fn destroy<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(SessionStore::destroy(self, id))
    }

    fn collect_garbage(&self, lifetime: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(SessionStore::collect_garbage(self, lifetime))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{FileStore, Identity, MemoryStore, SessionStore, is_expired};

    const HOUR: Duration = Duration::from_secs(3600);

    #[tokio::test]
    async fn memory_stores_keep_sessions_until_they_expire() {
        let store = MemoryStore::default();
        store
            .write("abc", "payload".to_owned(), HOUR, &Identity::default())
            .await
            .unwrap();

        assert_eq!(store.read("abc", HOUR).await.unwrap().as_deref(), Some("payload"));
        assert_eq!(store.read("abc", Duration::ZERO).await.unwrap(), None);
    }

    #[tokio::test]
    async fn memory_stores_destroy_and_collect_sessions() {
        let store = MemoryStore::default();
        store
            .write("kept", "{}".to_owned(), HOUR, &Identity::default())
            .await
            .unwrap();
        store
            .write("destroyed", "{}".to_owned(), HOUR, &Identity::default())
            .await
            .unwrap();
        store.destroy("destroyed").await.unwrap();

        assert_eq!(store.read("destroyed", HOUR).await.unwrap(), None);
        assert!(store.read("kept", HOUR).await.unwrap().is_some());

        store.collect_garbage(Duration::ZERO).await.unwrap();
        assert!(store.sessions().is_empty());
    }

    #[tokio::test]
    async fn destroying_a_session_that_isnt_stored_is_fine() {
        let directory = std::env::temp_dir().join(format!("laravel-store-missing-{}", std::process::id()));

        FileStore::new(&directory).destroy("never-written").await.unwrap();
    }

    #[test]
    fn sessions_expire_after_their_lifetime() {
        let lifetime = Duration::from_secs(60);
        let now = SystemTime::now();

        assert!(!is_expired(now, lifetime));
        assert!(is_expired(now - Duration::from_secs(61), lifetime));
    }

    #[tokio::test]
    async fn file_stores_round_trip_and_destroy_sessions() {
        let directory = std::env::temp_dir().join(format!("laravel-store-{}", std::process::id()));
        let store = FileStore::new(&directory);

        store
            .write("abc", "payload".to_owned(), HOUR, &Identity::default())
            .await
            .unwrap();
        assert_eq!(store.read("abc", HOUR).await.unwrap().as_deref(), Some("payload"));

        store.destroy("abc").await.unwrap();
        store.destroy("abc").await.unwrap();
        assert_eq!(store.read("abc", HOUR).await.unwrap(), None);

        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn file_stores_handle_concurrent_writes_to_a_session() {
        let directory = std::env::temp_dir().join(format!("laravel-store-concurrent-{}", std::process::id()));
        let store = FileStore::new(&directory);
        let payloads: Vec<String> = (0..8)
            .map(|writer| format!("payload {writer} {}", "x".repeat(4096)))
            .collect();

        for _ in 0..20 {
            let writes = payloads.iter().map(|payload| {
                let store = store.clone();
                let payload = payload.clone();
                tokio::spawn(async move { store.write("abc", payload, HOUR, &Identity::default()).await })
            });

            for write in futures_util::future::join_all(writes).await {
                write.expect("the write doesn't panic").expect("the write succeeds");
            }

            let stored = store.read("abc", HOUR).await.unwrap().expect("a session");
            assert!(payloads.contains(&stored), "a write is stored whole");
        }

        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn garbage_collection_leaves_dotfiles_alone() {
        let directory = std::env::temp_dir().join(format!("laravel-store-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        for file in [".gitignore", "expired", ".expired.1.2.tmp"] {
            std::fs::write(directory.join(file), "").unwrap();
        }

        FileStore::new(&directory)
            .collect_garbage(Duration::ZERO)
            .await
            .unwrap();

        assert!(directory.join(".gitignore").exists());
        assert!(!directory.join("expired").exists());
        assert!(!directory.join(".expired.1.2.tmp").exists());
        let _ = std::fs::remove_dir_all(directory);
    }
}

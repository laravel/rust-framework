//! The `array` store: in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use super::parse_integer;
use super::store::{Hits, NotAnInteger, Overflow, Store};
use crate::clock::system_now;
use crate::error::Result;

/// Keeps values in memory: the `array` store. Clones share the values,
/// which are lost when the process exits, so it's for tests and for
/// caching within one process.
///
/// Expired values are removed as they're read, and swept now and then, so
/// keys that are never read again, such as a rate limiter's per-client
/// counts, don't grow the store for as long as the process runs.
#[derive(Debug, Clone, Default)]
pub struct ArrayStore {
    entries: Arc<Mutex<Entries>>,
}

#[derive(Debug, Default)]
struct Entries {
    values: HashMap<String, Entry<Vec<u8>>>,
    locks: HashMap<String, Entry<String>>,
    /// Operations since expired entries were last swept.
    operations: usize,
}

/// The fewest operations between sweeps, so a small store isn't swept constantly.
const SWEEP_AFTER: usize = 1024;

impl Entries {
    /// Remove expired entries once there have been as many operations as
    /// entries, so sweeping costs a constant amount per operation.
    fn sweep_now_and_then(&mut self) {
        self.operations += 1;
        if self.operations < SWEEP_AFTER.max(self.values.len() + self.locks.len()) {
            return;
        }

        let now = system_now();
        self.values.retain(|_, entry| entry.is_live(now));
        self.locks.retain(|_, entry| entry.is_live(now));
        self.operations = 0;
    }
}

/// A value, or a lock's owner, and when it expires.
#[derive(Debug)]
struct Entry<T> {
    value: T,
    expires: Option<SystemTime>,
}

impl<T> Entry<T> {
    fn new(value: T, ttl: Option<Duration>) -> Self {
        Self {
            value,
            expires: ttl.and_then(expires_after),
        }
    }

    fn is_live(&self, now: SystemTime) -> bool {
        self.expires.is_none_or(|expires| expires > now)
    }
}

/// When a TTL from now ends, or `None` for one too long to hold, which is
/// kept until it's forgotten.
fn expires_after(ttl: Duration) -> Option<SystemTime> {
    system_now().checked_add(ttl)
}

/// The live entry at a key, dropping it when it has expired.
fn live<'a, T>(entries: &'a mut HashMap<String, Entry<T>>, key: &str) -> Option<&'a mut Entry<T>> {
    let now = system_now();
    if entries.get(key).is_some_and(|entry| !entry.is_live(now)) {
        entries.remove(key);
    }
    entries.get_mut(key)
}

impl ArrayStore {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.sweep_now_and_then();
        entries
    }
}

impl Store for ArrayStore {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(live(&mut self.entries().values, key).map(|entry| entry.value.clone()))
    }

    async fn put(&self, key: &str, value: Vec<u8>, ttl: Duration) -> Result<bool> {
        self.entries()
            .values
            .insert(key.to_owned(), Entry::new(value, Some(ttl)));
        Ok(true)
    }

    async fn forever(&self, key: &str, value: Vec<u8>) -> Result<bool> {
        self.entries().values.insert(key.to_owned(), Entry::new(value, None));
        Ok(true)
    }

    async fn add(&self, key: &str, value: Vec<u8>, ttl: Option<Duration>) -> Result<bool> {
        let mut entries = self.entries();
        if live(&mut entries.values, key).is_some() {
            return Ok(false);
        }
        entries.values.insert(key.to_owned(), Entry::new(value, ttl));
        Ok(true)
    }

    async fn increment(&self, key: &str, by: i64) -> Result<i64> {
        let mut entries = self.entries();
        let Some(entry) = live(&mut entries.values, key) else {
            entries
                .values
                .insert(key.to_owned(), Entry::new(by.to_string().into_bytes(), None));
            return Ok(by);
        };

        let value = parse_integer::<i64>(&entry.value)
            .ok_or_else(|| NotAnInteger::new(key))?
            .checked_add(by)
            .ok_or_else(|| Overflow::new(key))?;
        entry.value = value.to_string().into_bytes();
        Ok(value)
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        Ok(live(&mut self.entries().values, key)
            .map(|entry| entry.expires = expires_after(ttl))
            .is_some())
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        Ok(self.entries().values.remove(key).is_some())
    }

    async fn flush(&self) -> Result<bool> {
        self.entries().values.clear();
        Ok(true)
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let mut entries = self.entries();
        if live(&mut entries.locks, name).is_some() {
            return Ok(false);
        }
        entries.locks.insert(name.to_owned(), Entry::new(owner.to_owned(), ttl));
        Ok(true)
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let mut entries = self.entries();
        if live(&mut entries.locks, name).is_none_or(|lock| lock.value != owner) {
            return Ok(false);
        }
        entries.locks.remove(name);
        Ok(true)
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        self.entries().locks.remove(name);
        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let mut entries = self.entries();
        let Some(lock) = live(&mut entries.locks, name).filter(|lock| lock.value == owner) else {
            return Ok(false);
        };
        lock.expires = ttl.and_then(expires_after);
        Ok(true)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        Ok(live(&mut self.entries().locks, name).map(|lock| lock.value.clone()))
    }

    async fn hit(&self, key: &str, window: Duration) -> Result<Hits> {
        let mut entries = self.entries();
        let _ = live(&mut entries.values, key);
        let entry = entries
            .values
            .entry(key.to_owned())
            .or_insert_with(|| Entry::new(b"0".to_vec(), None));

        let count = parse_integer::<u64>(&entry.value)
            .ok_or_else(|| NotAnInteger::new(key))?
            .checked_add(1)
            .ok_or_else(|| Overflow::new(key))?;
        entry.value = count.to_string().into_bytes();
        if entry.expires.is_none() {
            entry.expires = expires_after(window);
        }

        Ok(Hits {
            count,
            resets_in: resets_in(entry.expires),
        })
    }

    async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        let mut entries = self.entries();
        let Some(entry) = live(&mut entries.values, key) else {
            return Ok(None);
        };

        Ok(Some(Hits {
            count: parse_integer(&entry.value).ok_or_else(|| NotAnInteger::new(key))?,
            resets_in: resets_in(entry.expires),
        }))
    }
}

/// How long until an expiry, or [`Duration::MAX`] for none.
fn resets_in(expires: Option<SystemTime>) -> Duration {
    expires.map_or(Duration::MAX, |expires| {
        expires.duration_since(system_now()).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn expired_values_that_are_never_read_are_swept() {
        let store = ArrayStore::default();
        for key in 0..5000 {
            store
                .put(&format!("client:{key}"), b"1".to_vec(), Duration::from_nanos(1))
                .await
                .unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));

        // Enough operations, on other keys, for the store to sweep.
        for _ in 0..SWEEP_AFTER.max(5000) {
            store.get("other").await.unwrap();
        }

        assert!(store.entries.lock().unwrap().values.is_empty());
    }

    #[tokio::test]
    async fn live_values_survive_a_sweep() {
        let store = ArrayStore::default();
        store.forever("kept", b"1".to_vec()).await.unwrap();

        for _ in 0..SWEEP_AFTER * 2 {
            store.get("other").await.unwrap();
        }

        assert_eq!(store.get("kept").await.unwrap(), Some(b"1".to_vec()));
    }
}

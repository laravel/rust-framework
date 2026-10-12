//! The `memory` driver: values in the application's memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use super::store::{Store, add_to_integer};
use crate::error::Result;

/// Keeps values in memory, for as long as the application runs: the `memory` driver.
///
/// Each application has its own, so tests never see each other's values. Clones share the
/// values. Expired values are removed as they're read, and swept now and then as values are
/// written, so memory doesn't grow with keys that are never read again.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    entries: Arc<Mutex<Entries>>,
}

#[derive(Debug, Default)]
struct Entries {
    values: HashMap<String, Entry>,
    writes_since_sweep: usize,
}

#[derive(Debug)]
struct Entry {
    value: String,
    expires_at: Option<SystemTime>,
}

impl Entry {
    fn is_live(&self, now: SystemTime) -> bool {
        self.expires_at.is_none_or(|expires_at| expires_at > now)
    }
}

impl Entries {
    fn live(&mut self, key: &str, now: SystemTime) -> Option<&mut Entry> {
        if self.values.get(key).is_some_and(|entry| !entry.is_live(now)) {
            self.values.remove(key);
        }

        self.values.get_mut(key)
    }

    fn insert(&mut self, key: &str, value: String, ttl: Option<Duration>, now: SystemTime) {
        // A TTL too long to represent never expires...
        let expires_at = ttl.and_then(|ttl| now.checked_add(ttl));
        self.values.insert(key.to_owned(), Entry { value, expires_at });

        // Sweeping once per as many writes as there are values keeps each write's share constant...
        self.writes_since_sweep += 1;
        if self.writes_since_sweep >= self.values.len().max(64) {
            self.values.retain(|_, entry| entry.is_live(now));
            self.writes_since_sweep = 0;
        }
    }
}

impl MemoryStore {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Store for MemoryStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        let now = crate::clock::system_now();

        Ok(self.entries().live(key, now).map(|entry| entry.value.clone()))
    }

    async fn put(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<()> {
        let now = crate::clock::system_now();
        self.entries().insert(key, value, ttl, now);

        Ok(())
    }

    async fn add(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<bool> {
        let now = crate::clock::system_now();
        let mut entries = self.entries();
        if entries.live(key, now).is_some() {
            return Ok(false);
        }

        entries.insert(key, value, ttl, now);

        Ok(true)
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        let now = crate::clock::system_now();
        let mut entries = self.entries();
        let Some(entry) = entries.live(key, now) else {
            return Ok(None);
        };

        let value = add_to_integer(key, &entry.value, by)?;
        entry.value = value.to_string();

        Ok(Some(value))
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let now = crate::clock::system_now();

        Ok(self
            .entries()
            .values
            .remove(key)
            .is_some_and(|entry| entry.is_live(now)))
    }

    async fn flush(&self) -> Result<()> {
        self.entries().values.clear();

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Option<Duration> = Some(Duration::from_secs(60));

    #[tokio::test]
    async fn writes_sweep_expired_values() {
        let store = MemoryStore::default();
        for key in 0..10 {
            store
                .put(&key.to_string(), "1".into(), Some(Duration::from_nanos(1)))
                .await
                .unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));

        for key in 10..80 {
            store.put(&key.to_string(), "1".into(), MINUTE).await.unwrap();
        }

        assert!(store.entries().values.len() < 80, "expired values were swept");
        assert_eq!(store.get("79").await.unwrap().as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn ttls_too_long_to_represent_never_expire() {
        let store = MemoryStore::default();
        store.put("long", "1".into(), Some(Duration::MAX)).await.unwrap();

        assert_eq!(store.entries().values["long"].expires_at, None);
    }

    #[tokio::test]
    async fn forgetting_an_expired_value_reports_nothing_removed() {
        let store = MemoryStore::default();
        store
            .put("gone", "1".into(), Some(Duration::from_nanos(1)))
            .await
            .unwrap();
        std::thread::sleep(Duration::from_millis(1));

        assert!(!store.forget("gone").await.unwrap());
        assert!(store.entries().values.is_empty());
    }
}

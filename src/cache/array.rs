//! The `array` store: in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use super::store::{NotAnInteger, Store};
use crate::clock::system_now;
use crate::error::Result;

/// Keeps values in memory: the `array` store. Clones share the values,
/// which are lost when the process exits, so it's for tests and for
/// caching within one process.
#[derive(Debug, Clone, Default)]
pub struct ArrayStore {
    entries: Arc<Mutex<Entries>>,
}

#[derive(Debug, Default)]
struct Entries {
    values: HashMap<String, Entry>,
    locks: HashMap<String, Entry>,
}

/// A value, or a lock's owner, and when it expires.
#[derive(Debug)]
struct Entry {
    value: String,
    expires: Option<SystemTime>,
}

impl Entry {
    fn new(value: String, ttl: Option<Duration>) -> Self {
        Self {
            value,
            expires: ttl.map(|ttl| system_now() + ttl),
        }
    }

    fn is_live(&self, now: SystemTime) -> bool {
        self.expires.is_none_or(|expires| expires > now)
    }
}

/// The live entry at a key, dropping it when it has expired.
fn live<'a>(entries: &'a mut HashMap<String, Entry>, key: &str) -> Option<&'a mut Entry> {
    let now = system_now();
    if entries.get(key).is_some_and(|entry| !entry.is_live(now)) {
        entries.remove(key);
    }
    entries.get_mut(key)
}

impl ArrayStore {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Store for ArrayStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(live(&mut self.entries().values, key).map(|entry| entry.value.clone()))
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        self.entries()
            .values
            .insert(key.to_owned(), Entry::new(value, Some(ttl)));
        Ok(true)
    }

    async fn forever(&self, key: &str, value: String) -> Result<bool> {
        self.entries().values.insert(key.to_owned(), Entry::new(value, None));
        Ok(true)
    }

    async fn add(&self, key: &str, value: String, ttl: Option<Duration>) -> Result<bool> {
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
            entries.values.insert(key.to_owned(), Entry::new(by.to_string(), None));
            return Ok(by);
        };

        let value = entry
            .value
            .parse::<i64>()
            .map_err(|_| NotAnInteger::new(key))?
            .saturating_add(by);
        entry.value = value.to_string();
        Ok(value)
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        Ok(live(&mut self.entries().values, key)
            .map(|entry| entry.expires = Some(system_now() + ttl))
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
        lock.expires = ttl.map(|ttl| system_now() + ttl);
        Ok(true)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        Ok(live(&mut self.entries().locks, name).map(|lock| lock.value.clone()))
    }
}

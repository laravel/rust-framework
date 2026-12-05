use std::time::Duration;

use jiff::{SignedDuration, Span};
use serde::{Deserialize, Serialize};

use super::job::{__Registration, DEFAULT_UNIQUE_FOR};
use super::payload::Payload;
use crate::cache::Repository;
use crate::time::ExactDuration;
use crate::{Error, Result};

/// A duration returned by a unique job's `unique_for` method.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a valid return type for `unique_for`",
    label = "return a duration such as `1.hours()`, `std::time::Duration`, or `Option<..>`"
)]
pub trait __UniqueFor {
    fn into_unique_for(self) -> Option<ExactDuration>;
}

impl __UniqueFor for Duration {
    fn into_unique_for(self) -> Option<ExactDuration> {
        Some(self.into())
    }
}

impl __UniqueFor for ExactDuration {
    fn into_unique_for(self) -> Option<ExactDuration> {
        Some(self)
    }
}

impl __UniqueFor for Span {
    fn into_unique_for(self) -> Option<ExactDuration> {
        Some(self.into())
    }
}

impl __UniqueFor for SignedDuration {
    fn into_unique_for(self) -> Option<ExactDuration> {
        Some(self.into())
    }
}

impl<T: __UniqueFor> __UniqueFor for Option<T> {
    fn into_unique_for(self) -> Option<ExactDuration> {
        self.and_then(__UniqueFor::into_unique_for)
    }
}

/// A cache store name returned by a unique job's `unique_via` method.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a valid return type for `unique_via`",
    label = "return a store name such as `&str`, `String`, or `Option<&str>`"
)]
pub trait __UniqueVia {
    fn into_unique_via(self) -> Option<String>;
}

impl __UniqueVia for &str {
    fn into_unique_via(self) -> Option<String> {
        Some(self.to_owned())
    }
}

impl __UniqueVia for String {
    fn into_unique_via(self) -> Option<String> {
        Some(self)
    }
}

impl<T: __UniqueVia> __UniqueVia for Option<T> {
    fn into_unique_via(self) -> Option<String> {
        self.and_then(__UniqueVia::into_unique_via)
    }
}

/// Unique lock metadata carried on a job's payload from encoding to execution.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueLock {
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duration: Option<ExactDuration>,
}

pub(super) enum Acquired {
    /// The job isn't unique.
    NotUnique,
    /// Another dispatch with the same unique ID already holds the lock.
    Duplicate,
    /// This dispatch acquired the lock and owns it until released or expired.
    Held(Held),
}

pub(super) struct Held {
    key: String,
    store: Option<String>,
    owner: String,
}

impl Held {
    pub(super) async fn release(self) {
        release_key(&self.key, self.store.as_deref(), &self.owner).await;
    }
}

fn lock_key(job: &str, id: &str) -> String {
    format!("laravel:unique:{job}:{id}")
}

fn store(name: Option<&str>) -> Result<Repository> {
    match name {
        Some(name) => crate::cache::store(name),
        None => crate::cache::manager().default_store(),
    }
}

pub(super) async fn acquire(payload: &mut Payload) -> Result<Acquired> {
    let Some(unique) = payload.unique.as_deref_mut() else {
        return Ok(Acquired::NotUnique);
    };
    let options = __Registration::find(&payload.job)
        .map(|registered| registered.options())
        .unwrap_or_default();
    let ttl = unique
        .duration
        .or(options.unique_for)
        .map_or(DEFAULT_UNIQUE_FOR, Duration::from);
    let key = lock_key(&payload.job, &unique.id);
    let repository = store(unique.store.as_deref())?;
    let lock = repository.lock(&key, ttl);
    if !lock.acquire().await? {
        return Ok(Acquired::Duplicate);
    }

    let owner = lock.owner().to_owned();
    unique.owner = Some(owner.clone());
    // The duration is only needed when acquiring the lock at dispatch time.
    unique.duration = None;

    Ok(Acquired::Held(Held {
        key,
        store: unique.store.clone(),
        owner,
    }))
}

pub(super) async fn release(payload: &Payload) {
    let Some(unique) = payload.unique.as_deref() else {
        return;
    };
    release_lock(&payload.job, unique).await;
}

pub(super) async fn release_lock(job: &str, unique: &UniqueLock) {
    let Some(owner) = unique.owner.as_deref() else {
        return;
    };
    let key = lock_key(job, &unique.id);
    release_key(&key, unique.store.as_deref(), owner).await;
}

async fn release_key(key: &str, store_name: Option<&str>, owner: &str) {
    let released = async {
        let repository = store(store_name)?;
        repository.restore_lock(key, owner).release().await?;
        Ok::<_, Error>(())
    };

    if let Err(error) = released.await {
        cache_failed(&error);
    }
}

fn cache_failed(error: &Error) {
    crate::foundation::telemetry::logging(
        error,
        || tracing::warn!(target: "laravel::queue", %error, "A unique job's lock couldn't be released in the cache"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_key_includes_job_name_and_unique_id() {
        assert_eq!(lock_key("podcasts.process", "42"), "laravel:unique:podcasts.process:42");
        assert_eq!(lock_key("sitemap.rebuild", ""), "laravel:unique:sitemap.rebuild:");
    }

    #[test]
    fn unique_via_converts_string_and_option_types() {
        assert_eq!("redis".into_unique_via(), Some("redis".to_owned()));
        assert_eq!(String::from("locks").into_unique_via(), Some("locks".to_owned()));
        assert_eq!(Some("locks").into_unique_via(), Some("locks".to_owned()));
        assert_eq!(None::<&str>.into_unique_via(), None);
        assert_eq!(None::<String>.into_unique_via(), None);
    }

    #[test]
    fn unique_for_converts_duration_and_option_types() {
        assert_eq!(
            Duration::from_secs(60).into_unique_for(),
            Some(ExactDuration::from(Duration::from_secs(60)))
        );
        assert_eq!(
            Some(Duration::from_secs(30)).into_unique_for(),
            Some(ExactDuration::from(Duration::from_secs(30)))
        );
        assert_eq!(None::<Duration>.into_unique_for(), None);
    }
}

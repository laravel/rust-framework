//! The last application publication of a cache channel.

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use super::frame::Frame;

pub(super) const CACHE_TTL: Duration = Duration::from_mins(30);

#[derive(Debug)]
pub(super) struct Publication {
    frame: Frame,
    expires: Instant,
}

impl Publication {
    pub(super) fn new(frame: &Frame) -> Self {
        Self {
            frame: frame.clone(),
            expires: Instant::now() + CACHE_TTL,
        }
    }

    pub(super) fn frame(&self) -> Option<&Frame> {
        (!self.expired(Instant::now())).then_some(&self.frame)
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        self.expires <= now
    }
}

/// Vacancies can start long after publication. Evict by the original expiry so an expired
/// entry always gives up its slot before a live one.
pub(super) struct VacantCache {
    publications: HashMap<Arc<str>, Publication>,
    expiries: BTreeSet<(Instant, Arc<str>)>,
    capacity: NonZeroUsize,
}

impl VacantCache {
    pub(super) fn new(capacity: NonZeroUsize) -> Self {
        Self {
            publications: HashMap::new(),
            expiries: BTreeSet::new(),
            capacity,
        }
    }

    pub(super) fn frame(&self, name: &str) -> Option<&Frame> {
        self.publications.get(name)?.frame()
    }

    pub(super) fn take(&mut self, name: &str) -> Option<Publication> {
        let (name, publication) = self.publications.remove_entry(name)?;
        self.expiries.remove(&(publication.expires, name));
        Some(publication)
    }

    pub(super) fn insert(&mut self, name: &str, publication: Publication) {
        self.take(name);
        if publication.expired(Instant::now()) {
            return;
        }
        if self.publications.len() == self.capacity.get() {
            if self
                .expiries
                .first()
                .is_some_and(|(oldest, _)| publication.expires < *oldest)
            {
                return;
            }
            self.remove_oldest();
        }
        let name: Arc<str> = name.into();
        self.expiries.insert((publication.expires, Arc::clone(&name)));
        self.publications.insert(name, publication);
    }

    pub(super) fn prune(&mut self, now: Instant) {
        while self.expiries.first().is_some_and(|(expires, _)| *expires <= now) {
            self.remove_oldest();
        }
    }

    fn remove_oldest(&mut self) {
        if let Some((_, name)) = self.expiries.pop_first() {
            self.publications.remove(&name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_late_vacancy_does_not_evict_a_fresher_publication() {
        let mut cache = VacantCache::new(NonZeroUsize::new(2).unwrap());
        let frame = Frame::from_static("event");
        let early = Publication::new(&frame);
        tokio::time::advance(CACHE_TTL / 2).await;
        cache.insert("fresh", Publication::new(&frame));
        cache.insert("just-vacated", early);

        tokio::time::advance(CACHE_TTL / 2).await;
        cache.insert("new", Publication::new(&frame));
        assert!(cache.take("just-vacated").is_none());
        assert_eq!(cache.frame("fresh"), Some(&frame));
        assert_eq!(cache.frame("new"), Some(&frame));
    }
}

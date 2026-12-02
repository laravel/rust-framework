//! The last application publication of a cache channel.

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

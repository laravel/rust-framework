//! Sending records on to Nightwatch, as Nightwatch's agent does: records are buffered
//! for up to ten seconds or six megabytes, then posted, compressed, as
//! `{"records":[..]}`, a few requests at a time.

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use tokio::task::JoinSet;

use super::auth::Auth;
use super::{Answer, CONCURRENT_REQUESTS, REQUEST_TIMEOUT, Settings};

/// Records waiting to be sent, joined as one JSON array's items.
#[derive(Debug, Default)]
pub(super) struct Buffer {
    records: Vec<u8>,
}

impl Buffer {
    /// Add a payload, a JSON array, by its items.
    fn write(&mut self, payload: &[u8]) {
        let items = payload.get(1..payload.len().saturating_sub(1)).unwrap_or_default();
        if !self.records.is_empty() {
            self.records.push(b',');
        }
        self.records.extend_from_slice(items);
    }

    fn len(&self) -> usize {
        self.records.len()
    }

    fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    fn take(&mut self) -> Vec<u8> {
        let mut body = b"{\"records\":[".to_vec();
        body.append(&mut self.records);
        body.extend_from_slice(b"]}");
        body
    }
}

/// Buffers records and posts them to Nightwatch.
pub(super) struct Ingest {
    settings: Arc<Settings>,
    client: reqwest::Client,
    auth: Auth,
    buffer: Buffer,
    /// When the buffer is sent, at the latest.
    pub(super) deadline: Option<tokio::time::Instant>,
    requests: JoinSet<()>,
    /// Payloads dropped: while over the quota, or with too many requests running.
    pub(super) dropped: u64,
}

impl Ingest {
    pub(super) fn new(settings: Arc<Settings>, client: reqwest::Client, auth: Auth) -> Self {
        Self {
            settings,
            client,
            auth,
            buffer: Buffer::default(),
            deadline: None,
            requests: JoinSet::new(),
            dropped: 0,
        }
    }

    /// Buffer a payload from the application, sending the buffer once it's
    /// full.
    pub(super) fn write(&mut self, payload: &[u8]) {
        if self.auth.is_paused() {
            self.dropped += 1;
            return;
        }

        let threshold = self.settings.buffer_threshold;
        if !self.buffer.is_empty() && self.buffer.len() + payload.len().saturating_sub(2) > threshold {
            self.digest();
        }
        self.buffer.write(payload);

        if self.buffer.len() >= threshold {
            self.digest();
        } else if self.deadline.is_none() {
            self.deadline = Some(tokio::time::Instant::now() + self.settings.flush_after);
        }
    }

    pub(super) fn digest(&mut self) {
        self.deadline = None;
        if self.buffer.is_empty() {
            return;
        }
        let body = self.buffer.take();

        // Finished requests make room for more...
        while self.requests.try_join_next().is_some() {}
        if self.requests.len() >= CONCURRENT_REQUESTS {
            self.dropped += 1;
            tracing::error!(
                target: crate::nightwatch::TARGET,
                "Ingest failed [0.000s]: Exceeded concurrent request limit. [{}] requests are processing",
                CONCURRENT_REQUESTS
            );
            return;
        }

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        let compressed = match encoder.write_all(&body).and_then(|()| encoder.finish()) {
            Ok(compressed) => compressed,
            Err(_) => {
                tracing::error!(target: crate::nightwatch::TARGET, "Ingest failed [0.000s]: Unable to compress payload.");
                return;
            }
        };

        let settings = Arc::clone(&self.settings);
        let client = self.client.clone();
        let auth = self.auth.clone();
        self.requests.spawn(async move {
            let details = match auth.details().await {
                Ok(details) => details,
                Err(message) => {
                    tracing::error!(target: crate::nightwatch::TARGET, "Ingest failed [0.000s]: {message}");
                    return;
                }
            };

            let started = Instant::now();
            let sent = client
                .post(&details.ingest_url)
                .timeout(REQUEST_TIMEOUT)
                .header("accept", "application/json")
                .header("authorization", format!("Bearer {}", details.token))
                .header("content-encoding", "gzip")
                .header("content-type", "application/json")
                .header("nightwatch-server", &settings.server)
                .header("user-agent", super::user_agent())
                .body(compressed)
                .send()
                .await;
            let answer = match sent {
                Ok(response) => {
                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();
                    Answer::parse(status, &body).with_success(status.is_success())
                }
                Err(error) => Answer::failed(&error),
            };
            let elapsed = started.elapsed().as_secs_f64();

            if answer.stop {
                auth.over_quota(answer.refresh_in);
                let verb = if answer.succeeded { "attempted" } else { "failed" };
                tracing::error!(target: crate::nightwatch::TARGET, "Ingest {verb} [{elapsed:.3}s]: {}", answer.message);
            } else if answer.succeeded {
                tracing::info!(target: crate::nightwatch::TARGET, "Ingest successful [{elapsed:.3}s]");
            } else {
                tracing::error!(target: crate::nightwatch::TARGET, "Ingest failed [{elapsed:.3}s]: {}", answer.message);
            }
        });
    }

    /// Send what's buffered, then wait for every request, for up to the
    /// given time.
    pub(super) async fn finish(&mut self, within: Duration) {
        self.digest();
        let requests = async { while self.requests.join_next().await.is_some() {} };
        if tokio::time::timeout(within, requests).await.is_err() {
            self.requests.abort_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_joined_into_one_list_of_records() {
        let mut buffer = Buffer::default();
        buffer.write(br#"[{"a":1}]"#);
        buffer.write(br#"[{"b":2},{"c":3}]"#);

        assert_eq!(buffer.take(), br#"{"records":[{"a":1},{"b":2},{"c":3}]}"#);
        assert!(buffer.is_empty());
    }
}

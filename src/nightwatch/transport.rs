//! Sending records to the Nightwatch agent: a TCP connection per payload, framed as
//! `<length>:v1:<token hash>:<JSON array>`, and acknowledged with `2:OK`.
//!
//! Records wait in a bounded queue, which a thread of its own sends in
//! batches, so the application never waits for the agent: when the queue is
//! full, records are dropped and counted.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// The payload version the agent accepts.
pub(super) const VERSION: &str = "v1";

/// How long connecting to the agent may take, and then how long it may take to acknowledge a payload.
pub(super) const TIMEOUT: Duration = Duration::from_millis(500);

/// The most records sent in one payload, and buffered for an execution before they're sent.
pub(super) const BATCH: usize = 500;

/// How many records may wait to be sent before newer ones are dropped.
pub(super) const QUEUE: usize = 10_000;

const ACKNOWLEDGED: &[u8] = b"2:OK";

/// How often failing to reach the agent is logged, at most.
const WARN_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(crate) struct Transport {
    shared: Arc<Shared>,
    /// How many records have been queued, for [`Transport::flush`] to wait for.
    processed: watch::Receiver<u64>,
}

#[derive(Debug)]
struct Shared {
    agent: Agent,
    queue: Mutex<Queue>,
    ready: Condvar,
    capacity: usize,
    /// Records dropped because the queue was full.
    dropped: AtomicU64,
    /// Records the agent didn't acknowledge.
    failed: AtomicU64,
    closed: AtomicBool,
}

#[derive(Debug, Default)]
struct Queue {
    records: VecDeque<String>,
    /// How many records have ever been queued.
    queued: u64,
}

/// Where the agent is, and how to talk to it.
#[derive(Debug, Clone)]
pub(crate) struct Agent {
    address: String,
    token_hash: String,
}

impl Agent {
    pub(crate) fn new(address: &str, token: &str) -> Self {
        Self {
            address: address.to_owned(),
            token_hash: token_hash(token),
        }
    }

    /// Check that the agent is listening, with the same token: a `PING`, as
    /// `nightwatch:status` sends.
    pub(crate) fn ping(&self) -> io::Result<()> {
        self.send(&frame(&self.token_hash, "PING"))
    }

    /// Send a framed payload, and wait for the agent to acknowledge it.
    fn send(&self, payload: &[u8]) -> io::Result<()> {
        let mut stream = self.connect()?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.write_all(payload)?;

        let mut response = Vec::with_capacity(ACKNOWLEDGED.len());
        (&mut stream)
            .take(ACKNOWLEDGED.len() as u64)
            .read_to_end(&mut response)?;

        if response == ACKNOWLEDGED {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "unexpected response from the agent: `{}`",
                String::from_utf8_lossy(&response)
            )))
        }
    }

    fn connect(&self) -> io::Result<TcpStream> {
        let mut last = io::Error::other(format!("`{}` isn't an address", self.address));
        for address in self.address.to_socket_addrs()? {
            match TcpStream::connect_timeout(&address, TIMEOUT) {
                Ok(stream) => return Ok(stream),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

/// The first seven characters of the token's hash, which the agent checks
/// payloads against.
pub(crate) fn token_hash(token: &str) -> String {
    let mut hash = super::record::xxh128(token);
    hash.truncate(7);
    hash
}

pub(crate) fn frame(token_hash: &str, payload: &str) -> Vec<u8> {
    let body = format!("{VERSION}:{token_hash}:{payload}");
    format!("{}:{body}", body.len()).into_bytes()
}

impl Transport {
    /// Start sending to the agent, on a thread of its own, with room for `capacity` records to wait.
    pub(crate) fn start(agent: Agent, capacity: usize) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            agent,
            queue: Mutex::default(),
            ready: Condvar::new(),
            capacity,
            dropped: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        });
        let (processed, receiver) = watch::channel(0);

        let worker = Arc::clone(&shared);
        // Log where the application that started the thread logs, or else to the global logger installed later...
        let logs = tracing::dispatcher::get_default(Clone::clone);
        std::thread::Builder::new()
            .name("nightwatch".to_owned())
            .spawn(move || {
                if logs.is::<tracing::subscriber::NoSubscriber>() {
                    worker.run(&processed);
                } else {
                    tracing::dispatcher::with_default(&logs, || worker.run(&processed));
                }
            })?;

        Ok(Self {
            shared,
            processed: receiver,
        })
    }

    /// Queue records to send. Never waits for the agent: records that don't
    /// fit are dropped, and counted.
    pub(crate) fn send(&self, records: impl IntoIterator<Item = String>) {
        let mut dropped = 0;
        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            for record in records {
                if queue.records.len() < self.shared.capacity {
                    queue.records.push_back(record);
                    queue.queued += 1;
                } else {
                    dropped += 1;
                }
            }
        }
        self.shared.ready.notify_one();

        if dropped > 0 {
            self.shared.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
    }

    /// Wait for the records queued so far to be sent, or to fail, for as long as one payload may take.
    pub(crate) async fn flush(&self) {
        let queued = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).queued;
        let mut processed = self.processed.clone();

        let _ = tokio::time::timeout(2 * TIMEOUT, processed.wait_for(|processed| *processed >= queued)).await;
    }

    /// How many records were dropped because too many were waiting.
    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        self.shared.ready.notify_one();
    }
}

impl Shared {
    /// Send batches as records arrive, until the transport is dropped.
    fn run(&self, processed: &watch::Sender<u64>) {
        let mut warned: Option<Instant> = None;
        let mut warned_dropped = 0;

        loop {
            let batch: Vec<String> = {
                let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                while queue.records.is_empty() && !self.closed.load(Ordering::Relaxed) {
                    queue = self.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
                }
                if self.closed.load(Ordering::Relaxed) {
                    return;
                }
                let count = queue.records.len().min(BATCH);
                queue.records.drain(..count).collect()
            };

            let count = batch.len() as u64;
            let payload = frame(&self.agent.token_hash, &format!("[{}]", batch.join(",")));
            drop(batch);

            let sent = self.agent.send(&payload);
            if sent.is_err() {
                self.failed.fetch_add(count, Ordering::Relaxed);
            }

            // Records are lost when the agent fails or is too slow for the queue: say so, now and then...
            let dropped = self.dropped.load(Ordering::Relaxed);
            if (sent.is_err() || dropped > warned_dropped) && warned.is_none_or(|warned| warned.elapsed() >= WARN_EVERY)
            {
                warned = Some(Instant::now());
                warned_dropped = dropped;
                let failed = self.failed.load(Ordering::Relaxed);
                match sent {
                    Err(error) => tracing::warn!(
                        target: super::TARGET,
                        agent = %self.agent.address,
                        %error,
                        failed,
                        dropped,
                        "records couldn't be sent to the Nightwatch agent: is it running?"
                    ),
                    Ok(()) => tracing::warn!(
                        target: super::TARGET,
                        agent = %self.agent.address,
                        failed,
                        dropped,
                        "records were dropped: the Nightwatch agent isn't keeping up"
                    ),
                }
            }

            processed.send_modify(|processed| *processed += count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_framed_as_the_agent_reads_them() {
        // The frame Nightwatch's agent reads...
        assert_eq!(frame("abcdefg", "abc123"), b"17:v1:abcdefg:abc123");
    }

    #[test]
    fn the_token_hash_is_the_first_seven_characters_of_its_xxh128() {
        // The prefix the agent computes for this token...
        assert_eq!(token_hash("secret-token"), "cb2f681");
    }

    #[test]
    fn records_that_dont_fit_are_dropped_rather_than_waited_for() {
        // An agent that accepts connections and never answers...
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let agent = Agent::new(&listener.local_addr().unwrap().to_string(), "secret-token");
        let transport = Transport::start(agent, 2).unwrap();

        transport.send(["{}".to_owned()]);
        let _connection = listener.accept().unwrap();
        transport.send((0..9).map(|_| "{}".to_owned()));

        assert_eq!(transport.dropped(), 7, "two wait while the first is sent");
    }
}

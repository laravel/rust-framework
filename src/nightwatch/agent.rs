//! `nightwatch:agent`: the Nightwatch agent, built into the application's binary, for servers
//! that only run the application. Like Nightwatch's own agent, it listens for the application's
//! payloads, authenticates with Nightwatch, and sends the records on, compressed and in batches.

mod auth;
mod frame;
mod ingest;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use self::auth::Auth;
use self::frame::Frame;
use self::ingest::Ingest;
use super::transport::token_hash;
use crate::Application;
use crate::console::{Console, clap};

/// Run the agent that sends the application's records to Nightwatch.
#[derive(clap::Parser)]
#[command(name = "nightwatch:agent")]
pub(crate) struct NightwatchAgent {
    /// The address to listen on, instead of `NIGHTWATCH_INGEST_URI`.
    #[arg(long, value_name = "ADDRESS")]
    listen_on: Option<String>,
}

#[crate::console::command]
impl NightwatchAgent {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        let config = &app.config().nightwatch;
        let Some(token) = &config.token else {
            console.error("Set `NIGHTWATCH_TOKEN` to run the Nightwatch agent.");
            return Ok(1);
        };

        let listen_on = self.listen_on.unwrap_or_else(|| config.ingest_uri.clone());
        let listener = TcpListener::bind(&listen_on)
            .await
            .map_err(|error| crate::Error::from(error).context(format!("failed to listen on `{listen_on}`")))?;
        let settings = Settings::new(token.clone(), config.server.clone());

        run(
            settings,
            listener,
            crate::foundation::shutdown_signal(),
            *app.config().server.shutdown_timeout,
        )
        .await;
        Ok(0)
    }
}

/// How long authenticating, and then sending a batch, may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long connecting to Nightwatch may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How many batches may be on their way to Nightwatch at once.
const CONCURRENT_REQUESTS: usize = 5;
/// How many payloads may wait to be buffered.
const QUEUE: usize = 10_000;
/// How long to wait to authenticate again, after many failures since the last success.
const SLOWEST_RETRY: Duration = Duration::from_secs(3600);
/// How long to stop sending when the organization is over its quota, unless Nightwatch says.
const OVER_QUOTA_RETRY: Duration = Duration::from_secs(900);

/// How the agent runs: the settings that tests shorten.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    token: String,
    token_hash: String,
    base_url: String,
    server: String,
    /// How long a connection may take to send its payload.
    read_timeout: Duration,
    /// How long records wait to be sent, at most.
    flush_after: Duration,
    /// How many bytes of records are sent at once, at most.
    buffer_threshold: usize,
    /// Retries until authenticating first succeeds.
    quick_retries: Vec<Duration>,
    /// The retry after authenticating succeeded once.
    slow_retry: Duration,
}

impl Settings {
    fn new(token: String, server: String) -> Self {
        Self {
            token_hash: token_hash(&token),
            token,
            base_url: "https://nightwatch.laravel.com".to_owned(),
            server,
            read_timeout: Duration::from_secs(10),
            flush_after: Duration::from_secs(10),
            buffer_threshold: 6_000_000,
            quick_retries: [2.5, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 240.0]
                .into_iter()
                .chain([300.0; 12])
                .map(Duration::from_secs_f64)
                .collect(),
            slow_retry: Duration::from_secs(300),
        }
    }

    /// How long to wait after a failure to authenticate: quickly at first, then slowly.
    fn retry_after(&self, failures: usize, authenticated: bool) -> Duration {
        if authenticated {
            return if failures < 13 { self.slow_retry } else { SLOWEST_RETRY };
        }

        self.quick_retries
            .get(failures.saturating_sub(1))
            .copied()
            .unwrap_or(SLOWEST_RETRY)
    }
}

fn user_agent() -> String {
    format!("NightwatchAgent/{} (Laravel Rust)", crate::VERSION)
}

/// What Nightwatch answered: its message, and whether to stop ingesting.
#[derive(Debug)]
struct Answer {
    message: String,
    succeeded: bool,
    stop: bool,
    refresh_in: Option<Duration>,
}

impl Answer {
    /// A response, as `{"message": .., "stop": .., "refresh_in": ..}` when
    /// it's JSON: `<status> [<message>]`.
    fn parse(status: reqwest::StatusCode, body: &str) -> Self {
        #[derive(serde::Deserialize)]
        struct Json {
            message: Option<String>,
            stop: Option<bool>,
            refresh_in: Option<f64>,
        }

        let json = serde_json::from_str::<Json>(body).ok();
        let mut message = json
            .as_ref()
            .and_then(|json| json.message.clone())
            .unwrap_or_else(|| body.to_owned());
        if message.len() > 1005 {
            message = format!("{}[...]", super::record::limit(message, 1000));
        }

        Self {
            message: format!("{} [{message}]", status.as_u16()),
            succeeded: false,
            stop: json.as_ref().and_then(|json| json.stop).unwrap_or(false),
            refresh_in: json
                .and_then(|json| json.refresh_in)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()),
        }
    }

    fn failed(error: &reqwest::Error) -> Self {
        Self {
            message: error.to_string(),
            succeeded: false,
            stop: false,
            refresh_in: None,
        }
    }

    fn with_success(mut self, succeeded: bool) -> Self {
        self.succeeded = succeeded;
        self
    }
}

/// What a connection gave the agent.
enum Received {
    Records(Vec<u8>),
    /// A payload of another version: the application was upgraded.
    Version,
}

/// Run the agent until told to stop, then send what's buffered within
/// `grace`.
pub(crate) async fn run(
    settings: Settings,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    grace: Duration,
) {
    let settings = Arc::new(settings);
    crate::tls::install_crypto_provider();
    let client = match reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT).build() {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(target: super::TARGET, "Server error: {error}");
            return;
        }
    };

    let address = listener
        .local_addr()
        .map(|address| address.to_string())
        .unwrap_or_default();
    tracing::info!(
        target: super::TARGET,
        "Nightwatch agent initiated: Listening on [{address}]; Version [{}]",
        crate::VERSION
    );

    let auth = Auth::start(Arc::clone(&settings), client.clone());
    let mut ingest = Ingest::new(Arc::clone(&settings), client, auth);
    let (received, mut payloads) = mpsc::channel::<Received>(QUEUE);
    let dropped = Arc::new(AtomicU64::new(0));

    let accepting = tokio::spawn(accept(listener, Arc::clone(&settings), received, Arc::clone(&dropped)));
    tokio::pin!(shutdown);

    loop {
        let deadline = ingest.deadline;
        tokio::select! {
            () = &mut shutdown => break,
            payload = payloads.recv() => match payload {
                Some(Received::Records(records)) => ingest.write(&records),
                Some(Received::Version) => {
                    tracing::info!(target: super::TARGET, "Incoming payload version has changed");
                    break;
                }
                None => break,
            },
            () = async { tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)).await }, if deadline.is_some() => {
                ingest.digest();
            }
        }
    }

    // Stop accepting, then send what arrived...
    accepting.abort();
    payloads.close();
    while let Some(payload) = payloads.recv().await {
        if let Received::Records(records) = payload {
            ingest.write(&records);
        }
    }
    ingest.finish(grace).await;

    let dropped = dropped.load(Ordering::Relaxed) + ingest.dropped;
    if dropped > 0 {
        tracing::warn!(target: super::TARGET, dropped, "Payloads were dropped");
    }
    tracing::info!(target: super::TARGET, "Shutting down");
}

/// Accept the application's connections, each with one payload.
async fn accept(
    listener: TcpListener,
    settings: Arc<Settings>,
    received: mpsc::Sender<Received>,
    dropped: Arc<AtomicU64>,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let settings = Arc::clone(&settings);
                let received = received.clone();
                let dropped = Arc::clone(&dropped);
                tokio::spawn(async move { connection(stream, &settings, &received, &dropped).await });
            }
            Err(error) => tracing::error!(target: super::TARGET, "Server error: {error}"),
        }
    }
}

/// The most bytes one payload may have, so a stray client can't exhaust
/// the agent's memory: well over what the application sends at once.
const MAX_PAYLOAD: usize = 64 * 1024 * 1024;

/// Read a payload from the application, acknowledge it once it's whole, then check it.
async fn connection(
    mut stream: TcpStream,
    settings: &Settings,
    received: &mpsc::Sender<Received>,
    dropped: &AtomicU64,
) {
    let frame = match tokio::time::timeout(settings.read_timeout, read(&mut stream, &settings.token_hash)).await {
        Ok(Ok(frame)) => frame,
        Ok(Err(error)) => {
            tracing::error!(target: super::TARGET, "Connection error: {error}");
            return;
        }
        Err(_) => {
            tracing::error!(target: super::TARGET, "Connection error: the payload took too long to arrive");
            return;
        }
    };

    let _ = stream.write_all(b"2:OK").await;
    let _ = stream.shutdown().await;

    let Some(payload) = frame.and_then(Frame::into_payload) else {
        return;
    };
    let message = if payload.version != super::transport::VERSION {
        Received::Version
    } else if payload.value == b"PING" {
        return;
    } else {
        Received::Records(payload.value)
    };

    if received.try_send(message).is_err() {
        let dropped = dropped.fetch_add(1, Ordering::Relaxed) + 1;
        // Now and then, rather than for every payload...
        if dropped.is_power_of_two() {
            tracing::error!(
                target: super::TARGET,
                dropped,
                "Connection error: the agent's queue is full, so payloads are dropped"
            );
        }
    }
}

/// Read one whole payload from the connection, or `None` for a payload for another token. That
/// one is dropped once its header arrives, so only the application can make the agent buffer
/// a body or stop for a new version.
async fn read(stream: &mut TcpStream, token_hash: &str) -> Result<Option<Frame>, String> {
    let mut frame = Frame::default();
    let mut buffer = vec![0; 64 * 1024];

    while !frame.is_complete() {
        let read = stream.read(&mut buffer).await.map_err(|error| error.to_string())?;
        if read == 0 {
            return Err(format!(
                "Incomplete payload received. Length: [{}] Received: [{}]",
                frame.length().map_or_else(String::new, |length| length.to_string()),
                frame.received()
            ));
        }
        frame
            .append(&buffer[..read])
            .map_err(|_| "the payload's header is too long".to_owned())?;
        if frame.token_hash().is_some_and(|hash| hash != token_hash) {
            tracing::error!(
                target: super::TARGET,
                "Incoming token hash mismatch! Check your application/agent configuration."
            );
            return Ok(None);
        }
        if frame.received() > MAX_PAYLOAD {
            return Err("the payload is too large".to_owned());
        }
    }

    Ok(Some(frame))
}

//! The agent, between a fake application and a fake Nightwatch.

use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::IntoResponse;
use http::{HeaderMap, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{Settings, run};
use crate::nightwatch::transport::{frame, token_hash};

const TOKEN: &str = "secret-token";

/// A request Nightwatch received: its headers, and its body, uncompressed.
#[derive(Debug, Clone)]
struct Received {
    headers: HeaderMap,
    body: String,
}

#[derive(Default)]
struct Backend {
    url: String,
    auths: Vec<Received>,
    ingests: Vec<Received>,
    /// Answers to give before the default ones.
    auth_answers: VecDeque<(u16, String)>,
    ingest_answers: VecDeque<(u16, String)>,
    refresh_in: u64,
}

/// Nightwatch's authentication and ingest endpoints.
#[derive(Clone)]
struct FakeNightwatch(Arc<Mutex<Backend>>);

impl FakeNightwatch {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = Self(Arc::new(Mutex::new(Backend {
            url,
            refresh_in: 3600,
            ..Backend::default()
        })));

        let router = axum::Router::new()
            .route("/api/agent-auth", axum::routing::post(authenticate))
            .route("/ingest", axum::routing::post(ingest))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        fake
    }

    fn url(&self) -> String {
        self.0.lock().unwrap().url.clone()
    }

    fn auths(&self) -> Vec<Received> {
        self.0.lock().unwrap().auths.clone()
    }

    fn ingests(&self) -> Vec<Received> {
        self.0.lock().unwrap().ingests.clone()
    }

    async fn wait_for(&self, what: &str, count: usize, of: impl Fn(&Self) -> usize) {
        let started = Instant::now();
        while of(self) < count {
            assert!(started.elapsed() < Duration::from_secs(5), "fewer than {count} {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn authenticate(State(fake): State<FakeNightwatch>, headers: HeaderMap, body: String) -> impl IntoResponse {
    let mut backend = fake.0.lock().unwrap();
    backend.auths.push(Received { headers, body });
    let (status, body) = backend.auth_answers.pop_front().unwrap_or_else(|| {
        (
            200,
            serde_json::json!({
                "token": "ingest-token",
                "expires_in": 3600,
                "refresh_in": backend.refresh_in,
                "ingest_url": format!("{}/ingest", backend.url),
            })
            .to_string(),
        )
    });
    (StatusCode::from_u16(status).unwrap(), body)
}

async fn ingest(State(fake): State<FakeNightwatch>, headers: HeaderMap, body: axum::body::Bytes) -> impl IntoResponse {
    let mut uncompressed = String::new();
    flate2::read::GzDecoder::new(&body[..])
        .read_to_string(&mut uncompressed)
        .expect("the body is gzipped");
    let mut backend = fake.0.lock().unwrap();
    backend.ingests.push(Received {
        headers,
        body: uncompressed,
    });
    let (status, body) = backend.ingest_answers.pop_front().unwrap_or((200, "{}".to_owned()));
    (StatusCode::from_u16(status).unwrap(), body)
}

/// A running agent.
struct Agent {
    address: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    running: tokio::task::JoinHandle<()>,
}

impl Agent {
    async fn start(fake: &FakeNightwatch, configure: impl FnOnce(&mut Settings)) -> Self {
        let mut settings = Settings::new(TOKEN.to_owned(), "web-1".to_owned());
        settings.base_url = fake.url();
        settings.flush_after = Duration::from_millis(100);
        settings.quick_retries = vec![Duration::from_millis(50)];
        settings.slow_retry = Duration::from_millis(50);
        configure(&mut settings);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let running = tokio::spawn(run(
            settings,
            listener,
            async {
                let _ = stopped.await;
            },
            Duration::from_secs(5),
        ));

        Self {
            address,
            stop: Some(stop),
            running,
        }
    }

    /// Send a payload as the application does, and return the agent's answer.
    async fn send(&self, payload: &str) -> String {
        self.send_frame(&frame(&token_hash(TOKEN), payload)).await
    }

    async fn send_frame(&self, frame: &[u8]) -> String {
        let mut stream = TcpStream::connect(&self.address).await.unwrap();
        stream.write_all(frame).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }

    /// Stop the agent, as on `SIGTERM`, and wait for it to finish.
    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), self.running)
            .await
            .expect("the agent stops")
            .unwrap();
    }
}

async fn bounded(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(20), test)
        .await
        .expect("the test took too long");
}

#[tokio::test(flavor = "multi_thread")]
async fn records_are_sent_on_compressed_with_the_agents_headers() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| settings.flush_after = Duration::from_millis(300)).await;

        assert_eq!(agent.send(r#"[{"t":"request","n":1}]"#).await, "2:OK");
        assert_eq!(agent.send(r#"[{"t":"log","n":2},{"t":"log","n":3}]"#).await, "2:OK");
        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;

        let auth = &fake.auths()[0];
        assert_eq!(auth.body, "{}");
        assert_eq!(auth.headers["authorization"], "Bearer secret-token");
        assert_eq!(auth.headers["accept"], "application/json");
        assert_eq!(auth.headers["content-type"], "application/json");
        assert_eq!(auth.headers["nightwatch-server"], "web-1");
        assert!(
            auth.headers["user-agent"]
                .to_str()
                .unwrap()
                .starts_with("NightwatchAgent/")
        );

        let ingests = fake.ingests();
        assert_eq!(ingests.len(), 1, "both payloads are sent together");
        assert_eq!(
            ingests[0].body,
            r#"{"records":[{"t":"request","n":1},{"t":"log","n":2},{"t":"log","n":3}]}"#
        );
        let headers = &ingests[0].headers;
        assert_eq!(headers["authorization"], "Bearer ingest-token");
        assert_eq!(headers["content-encoding"], "gzip");
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["accept"], "application/json");
        assert_eq!(headers["nightwatch-server"], "web-1");
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn records_wait_for_the_buffer_to_fill_or_time_to_pass() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| {
            settings.flush_after = Duration::from_millis(500);
            settings.buffer_threshold = 40;
        })
        .await;

        let started = Instant::now();
        agent.send(r#"[{"n":"aaaaaaaaaa"}]"#).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(fake.ingests().is_empty(), "the buffer waits");
        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        assert!(
            started.elapsed() >= Duration::from_millis(450),
            "{:?}",
            started.elapsed()
        );

        // A payload that fills the buffer is sent at once...
        let started = Instant::now();
        agent
            .send(r#"[{"n":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]"#)
            .await;
        fake.wait_for("ingests", 2, |fake| fake.ingests().len()).await;
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "{:?}",
            started.elapsed()
        );
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn authentication_is_retried_then_refreshed() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        {
            let mut backend = fake.0.lock().unwrap();
            backend
                .auth_answers
                .push_back((500, r#"{"message":"Try again"}"#.to_owned()));
            backend.refresh_in = 1;
        }
        let agent = Agent::start(&fake, |_| {}).await;

        // The first attempt fails, the retry succeeds, then Nightwatch's `refresh_in` a second later...
        fake.wait_for("authentications", 3, |fake| fake.auths().len()).await;
        agent.send(r#"[{"n":1}]"#).await;
        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ingesting_stops_over_the_quota_until_authenticating_again() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        fake.0
            .lock()
            .unwrap()
            .ingest_answers
            .push_back((200, r#"{"message":"Over quota","stop":true,"refresh_in":1}"#.to_owned()));
        let agent = Agent::start(&fake, |_| {}).await;

        agent.send(r#"[{"n":1}]"#).await;
        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        // Over the quota: dropped...
        tokio::time::sleep(Duration::from_millis(100)).await;
        agent.send(r#"[{"n":2}]"#).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.ingests().len(), 1);

        // Authenticating again, after Nightwatch's `refresh_in`, resumes...
        fake.wait_for("authentications", 2, |fake| fake.auths().len()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        agent.send(r#"[{"n":3}]"#).await;
        fake.wait_for("ingests", 2, |fake| fake.ingests().len()).await;
        assert_eq!(fake.ingests()[1].body, r#"{"records":[{"n":3}]}"#);
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pings_and_payloads_for_another_token_are_acknowledged_but_not_sent() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |_| {}).await;

        assert_eq!(agent.send("PING").await, "2:OK");
        assert_eq!(
            agent.send_frame(&frame(&token_hash("another"), r#"[{"n":0}]"#)).await,
            "2:OK"
        );
        agent.send(r#"[{"n":1}]"#).await;

        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        assert_eq!(fake.ingests()[0].body, r#"{"records":[{"n":1}]}"#);
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_payload_for_another_token_is_answered_without_reading_its_body() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| settings.read_timeout = Duration::from_secs(30)).await;

        let header = format!("1000000000:v1:{}:", token_hash("another"));
        let answer = tokio::time::timeout(Duration::from_secs(5), agent.send_frame(header.as_bytes())).await;

        assert_eq!(answer.expect("answered before the body arrives"), "2:OK");
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_sends_what_is_buffered() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| settings.flush_after = Duration::from_secs(60)).await;

        agent.send(r#"[{"n":1}]"#).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(fake.ingests().is_empty());
        agent.stop().await;

        assert_eq!(fake.ingests().len(), 1, "sent before the agent stopped");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_payload_of_another_version_stops_the_agent_after_sending_what_is_buffered() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| settings.flush_after = Duration::from_secs(60)).await;

        agent.send(r#"[{"n":1}]"#).await;
        let v2 = format!("v2:{}:[]", token_hash(TOKEN));
        agent.send_frame(format!("{}:{v2}", v2.len()).as_bytes()).await;

        tokio::time::timeout(Duration::from_secs(5), agent.running)
            .await
            .expect("the agent stops")
            .unwrap();
        assert_eq!(fake.ingests().len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_payload_of_another_version_for_another_token_doesnt_stop_the_agent() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |_| {}).await;

        let v2 = format!("v2:{}:[]", token_hash("another"));
        assert_eq!(agent.send_frame(format!("{}:{v2}", v2.len()).as_bytes()).await, "2:OK");
        agent.send(r#"[{"n":1}]"#).await;

        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        assert!(!agent.running.is_finished());
        agent.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_and_malformed_connections_are_dropped() {
    bounded(async {
        let fake = FakeNightwatch::start().await;
        let agent = Agent::start(&fake, |settings| settings.read_timeout = Duration::from_millis(100)).await;

        // A header that never ends, then one that never finishes arriving...
        assert_eq!(agent.send_frame(&[b'1'; 1024]).await, "");
        let mut stream = TcpStream::connect(&agent.address).await.unwrap();
        stream.write_all(b"17:v1").await.unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut answer))
            .await
            .expect("the agent drops the connection")
            .unwrap();
        assert_eq!(answer, "");

        agent.send(r#"[{"n":1}]"#).await;
        fake.wait_for("ingests", 1, |fake| fake.ingests().len()).await;
        agent.stop().await;
    })
    .await;
}

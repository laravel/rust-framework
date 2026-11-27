//! A browser's WebSocket connection, from the upgrade until it closes.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

use super::app::App;
use super::channel::SocketId;
use super::frame::{self, Frame, PusherError};
use super::message::Message;
use super::{Activity, Shared};
use crate::config::reverb::RateLimit;

/// How many messages may wait for a connection before the server closes it as too slow.
const OUTBOX_CAPACITY: usize = 1024;

/// How long one write to a connection may take before the server closes it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest message accepted from a connection whose application key is unknown, which only
/// waits to be told so.
const UNKNOWN_APP_MESSAGE_SIZE: usize = 1024;

/// `GET /app/{key}`: upgrades the request to a WebSocket for the application with that key.
pub(super) async fn upgrade(
    State(shared): State<Arc<Shared>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let app = shared.app_by_key(&key);
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        .map(str::to_owned);
    let size = app
        .as_ref()
        .map_or(UNKNOWN_APP_MESSAGE_SIZE, |app| app.settings.max_message_size);

    upgrade
        .max_message_size(size)
        .max_frame_size(size)
        .on_upgrade(move |socket| async move {
            match app {
                Some(app) => Connection::open(socket, app, origin.as_deref(), &shared).await,
                None => refuse(socket, PusherError::UnknownApplication).await,
            }
        })
}

/// Tells the browser why the server won't serve it, then closes the connection.
async fn refuse(mut socket: WebSocket, error: PusherError) {
    let _ = timeout(WRITE_TIMEOUT, socket.send(WsMessage::Text(error.frame()))).await;
    let _ = timeout(WRITE_TIMEOUT, socket.send(WsMessage::Close(None))).await;
}

struct Connection {
    socket: WebSocket,
    app: Arc<App>,
    id: SocketId,
    liveness: Liveness,
    rate: Option<Window>,
}

/// Why a connection's loop ended.
enum Closing {
    /// The browser closed the connection, or it failed.
    Gone,
    /// The server is closing the connection.
    Server,
}

impl Connection {
    async fn open(socket: WebSocket, app: Arc<App>, origin: Option<&str>, shared: &Shared) {
        let mut shutdown = shared.shutdown.subscribe();
        if !allows(&app.settings.allowed_origins, origin) {
            refuse(socket, PusherError::OriginNotAllowed).await;
            return;
        }

        let (outbox, inbox) = mpsc::channel(OUTBOX_CAPACITY);
        let closer = Arc::new(Notify::new());
        let id = match app.open(outbox, Arc::clone(&closer)) {
            Ok(id) => id,
            Err(error) => {
                refuse(socket, error).await;
                return;
            }
        };
        let mut connection = Self {
            socket,
            liveness: Liveness::new(*app.settings.ping_interval),
            rate: app.settings.rate_limit.clone().map(Window::new),
            app,
            id,
        };

        connection.run(inbox, &closer, &mut shutdown).await;
        connection.app.close(&connection.id);
    }

    async fn run(&mut self, mut inbox: mpsc::Receiver<Frame>, closer: &Notify, shutdown: &mut watch::Receiver<bool>) {
        let closing = loop {
            if *shutdown.borrow_and_update() {
                break Closing::Server;
            }

            tokio::select! {
                Ok(()) = shutdown.changed() => {}
                () = closer.notified() => break Closing::Server,
                Some(frame) = inbox.recv() => {
                    if !self.write(WsMessage::Text(frame)).await {
                        break Closing::Gone;
                    }
                }
                received = self.socket.recv() => match received {
                    Some(Ok(message)) => {
                        if let Some(closing) = self.receive(message) {
                            break closing;
                        }
                    }
                    Some(Err(_)) | None => break Closing::Gone,
                },
                () = sleep_until(self.liveness.deadline) => {
                    if let Some(closing) = self.check_liveness().await {
                        break closing;
                    }
                }
            }
        };

        if let Closing::Server = closing {
            // Send what's already queued, such as an error that explains the close...
            while let Ok(frame) = inbox.try_recv() {
                if !self.write(WsMessage::Text(frame)).await {
                    return;
                }
            }
            self.write(WsMessage::Close(None)).await;
        }
    }

    async fn write(&mut self, message: WsMessage) -> bool {
        matches!(timeout(WRITE_TIMEOUT, self.socket.send(message)).await, Ok(Ok(())))
    }

    /// Handles one message from the browser. Returns why the connection must close, if it must.
    fn receive(&mut self, message: WsMessage) -> Option<Closing> {
        match message {
            WsMessage::Text(text) => self.receive_text(text.as_bytes()),
            WsMessage::Binary(bytes) => self.receive_text(&bytes),
            WsMessage::Ping(_) | WsMessage::Pong(_) => {
                self.liveness.touch(true);
                None
            }
            WsMessage::Close(_) => Some(Closing::Gone),
        }
    }

    fn receive_text(&mut self, text: &[u8]) -> Option<Closing> {
        self.liveness.touch(false);
        if let Some(window) = &mut self.rate
            && !window.allows(Instant::now())
        {
            let terminate = window.limit.terminate;
            self.reply(PusherError::RateLimited.frame());
            return terminate.then_some(Closing::Server);
        }
        if let Err(error) = Message::parse(text).and_then(|message| self.handle(message)) {
            self.app.log.record(|| Activity::Failed {
                socket: self.id.clone(),
                error,
            });
            self.reply(error.frame());
        }

        None
    }

    fn handle(&self, message: Message) -> Result<(), PusherError> {
        match message {
            Message::Ping => self.reply(frame::pong()),
            Message::Pong | Message::Ignored => {}
            Message::ConnectionEstablished => self.reply(frame::connection_established(
                self.id.as_str(),
                self.app.settings.activity_timeout.as_secs(),
            )),
            Message::Subscribe(subscription) => self.app.subscribe(&self.id, subscription)?,
            Message::Unsubscribe { channel } => self.app.unsubscribe(&self.id, &channel),
            Message::ClientEvent(event) => self.app.whisper(&self.id, event)?,
        }

        Ok(())
    }

    /// Queues an answer behind the messages already waiting for this connection.
    fn reply(&self, frame: Frame) {
        self.app.send(&self.id, frame);
    }

    /// Pings a connection that has been silent for the ping interval, and closes one that stays
    /// silent for as long again.
    async fn check_liveness(&mut self) -> Option<Closing> {
        if self.liveness.pinged {
            self.reply(PusherError::PongNotReceived.frame());
            return Some(Closing::Server);
        }

        self.liveness.pinged();
        if self.liveness.control_frames {
            return (!self.write(WsMessage::Ping(Default::default())).await).then_some(Closing::Gone);
        }
        self.reply(frame::ping());

        None
    }
}

/// When the server next checks that a connection is alive.
struct Liveness {
    interval: Duration,
    deadline: Instant,
    pinged: bool,
    /// Whether the browser sends WebSocket pings, so the server pings it the same way.
    control_frames: bool,
}

impl Liveness {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            deadline: Instant::now() + interval,
            pinged: false,
            control_frames: false,
        }
    }

    fn touch(&mut self, control_frame: bool) {
        self.control_frames |= control_frame;
        self.pinged = false;
        self.deadline = Instant::now() + self.interval;
    }

    fn pinged(&mut self) {
        self.pinged = true;
        self.deadline = Instant::now() + self.interval;
    }
}

/// A connection's messages in the current rate limit window.
struct Window {
    limit: RateLimit,
    started: Instant,
    attempts: u32,
}

impl Window {
    fn new(limit: RateLimit) -> Self {
        Self {
            limit,
            started: Instant::now(),
            attempts: 0,
        }
    }

    fn allows(&mut self, now: Instant) -> bool {
        if now >= self.started + *self.limit.decay {
            self.started = now;
            self.attempts = 0;
        }
        if self.attempts >= self.limit.max_attempts {
            return false;
        }
        self.attempts += 1;

        true
    }
}

/// Whether a connection from `origin` may connect. `*` in an allowed origin matches any run of
/// characters in the origin's host.
fn allows(allowed: &[String], origin: Option<&str>) -> bool {
    if allowed.iter().any(|allowed| allowed == "*") {
        return true;
    }
    let Some(host) = origin
        .and_then(|origin| url::Url::parse(origin).ok())
        .and_then(|origin| origin.host_str().map(str::to_owned))
    else {
        return false;
    };

    allowed.iter().any(|pattern| matches_pattern(pattern, &host))
}

fn matches_pattern(pattern: &str, value: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == value,
        Some((prefix, rest)) => {
            let Some(remaining) = value.strip_prefix(prefix) else {
                return false;
            };

            (0..=remaining.len())
                .filter(|start| remaining.is_char_boundary(*start))
                .any(|start| matches_pattern(rest, &remaining[start..]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_match_hosts_with_wildcards() {
        let allowed = ["laravel.test".to_owned(), "*.example.com".to_owned()];

        assert!(allows(&allowed, Some("https://laravel.test")));
        assert!(allows(&allowed, Some("http://app.example.com:5173")));
        assert!(!allows(&allowed, Some("https://example.com")));
        assert!(!allows(&allowed, Some("https://evil.test")));
        assert!(!allows(&allowed, None));
        assert!(allows(&["*".to_owned()], None));
    }

    #[test]
    fn the_rate_limit_window_resets_after_its_decay() {
        let limit = RateLimit {
            max_attempts: 2,
            decay: Duration::from_secs(60).into(),
            terminate: false,
        };
        let mut window = Window::new(limit);
        let start = window.started;

        assert!(window.allows(start));
        assert!(window.allows(start + Duration::from_secs(1)));
        assert!(!window.allows(start + Duration::from_secs(59)));
        assert!(window.allows(start + Duration::from_secs(60)));
    }
}

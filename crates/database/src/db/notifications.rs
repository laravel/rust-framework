//! PostgreSQL `LISTEN` and `NOTIFY`.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::stream::{self, BoxStream};
use futures_util::{Stream, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::time::Instant;

use super::driver::postgres::PgListener;
use super::pools::Pool;

const RECONNECT_WINDOW: Duration = Duration::from_secs(30);
const FIRST_DELAY: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_secs(5);

/// A notification received on a [subscription](super::Connection::subscribe).
///
/// ```no_run
/// # #[derive(serde::Deserialize)] struct OrderShipped { id: u64 }
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db;
/// use laravel::stream::StreamExt;
///
/// let mut notifications = db::default_connection()?.subscribe("orders").await?;
/// while let Some(notification) = notifications.next().await {
///     let order: OrderShipped = notification.json()?;
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
pub struct Notification {
    channel: String,
    payload: String,
    process_id: i32,
}

impl Notification {
    pub(crate) const fn new(channel: String, payload: String, process_id: i32) -> Self {
        Self {
            channel,
            payload,
            process_id,
        }
    }

    /// The channel the notification was sent on.
    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// The payload as it was sent, or an empty string when there was none.
    #[must_use]
    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// Deserialize the payload from JSON, as [`notify`](super::Connection::notify) sends structs and
    /// collections. `notify` sends a string as it is, not as JSON, so read a string with
    /// [`payload`](Self::payload).
    ///
    /// # Errors
    ///
    /// Fails when the payload isn't JSON, or doesn't match `T`.
    pub fn json<T: DeserializeOwned>(&self) -> crate::Result<T> {
        Ok(serde_json::from_str(&self.payload)?)
    }

    /// The process ID of the server backend that sent the notification.
    #[must_use]
    pub const fn process_id(&self) -> i32 {
        self.process_id
    }
}

/// The channels to [subscribe](super::Connection::subscribe) to: one name, or a list of them.
pub trait Channels {
    #[doc(hidden)]
    fn into_names(self) -> Vec<String>;
}

impl Channels for &str {
    fn into_names(self) -> Vec<String> {
        vec![self.to_owned()]
    }
}

impl Channels for String {
    fn into_names(self) -> Vec<String> {
        vec![self]
    }
}

impl<S: AsRef<str>> Channels for &[S] {
    fn into_names(self) -> Vec<String> {
        self.iter().map(|name| name.as_ref().to_owned()).collect()
    }
}

impl<S: AsRef<str>, const N: usize> Channels for [S; N] {
    fn into_names(self) -> Vec<String> {
        self.iter().map(|name| name.as_ref().to_owned()).collect()
    }
}

impl<S: AsRef<str>> Channels for Vec<S> {
    fn into_names(self) -> Vec<String> {
        self.iter().map(|name| name.as_ref().to_owned()).collect()
    }
}

/// The [notifications](Notification) on a subscription's channels, as a [`Stream`]. The
/// subscription has its own connection, and dropping it closes that connection.
///
/// When the connection is lost, the subscription reconnects and listens again. It retries for up to 30
/// seconds, waiting longer between attempts up to 5 seconds, and logs a warning for each attempt.
/// Notifications sent while it's reconnecting are lost. If it can't reconnect in time, the stream
/// ends.
pub struct Notifications(BoxStream<'static, Notification>);

struct Listener {
    pool: Arc<Pool>,
    channels: Vec<String>,
}

impl Notifications {
    pub(super) async fn open(pool: Arc<Pool>, channels: Vec<String>) -> crate::Result<Self> {
        if channels.is_empty() {
            return Err(crate::error::fail("a subscription needs at least one channel"));
        }
        let listener = Listener { pool, channels };
        let connection = listener.connect().await?;

        let stream = stream::unfold((listener, connection), |(listener, mut connection)| async move {
            loop {
                if let Some(notification) = connection.recv().await {
                    return Some((notification, (listener, connection)));
                }
                tracing::warn!("The database subscription's connection was lost, so it's reconnecting");

                connection = listener.reconnect().await?;
            }
        });

        Ok(Self(stream.boxed()))
    }
}

impl Listener {
    async fn connect(&self) -> crate::Result<PgListener> {
        Ok(self.pool.listen(&self.channels).await?)
    }

    async fn reconnect(&self) -> Option<PgListener> {
        let deadline = Instant::now() + RECONNECT_WINDOW;
        let mut delay = FIRST_DELAY;

        loop {
            match self.connect().await {
                Ok(connection) => {
                    tracing::info!("The database subscription reconnected");
                    return Some(connection);
                }
                Err(error) => tracing::warn!(%error, "The database subscription couldn't reconnect"),
            }

            let now = Instant::now();
            if now >= deadline {
                tracing::error!("The database subscription stopped, since it couldn't reconnect within 30 seconds");
                return None;
            }

            tokio::time::sleep(delay.min(deadline - now)).await;
            delay = (delay * 2).min(MAX_DELAY);
        }
    }
}

impl Stream for Notifications {
    type Item = Notification;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Notification>> {
        self.0.poll_next_unpin(cx)
    }
}

impl std::fmt::Debug for Notifications {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifications").finish_non_exhaustive()
    }
}

/// A notification's payload: a string as it is, anything else as JSON.
pub(super) fn payload(value: impl Serialize) -> serde_json::Result<String> {
    Ok(match serde_json::to_value(value)? {
        serde_json::Value::String(text) => text,
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct OrderShipped {
        id: u64,
    }

    #[test]
    fn a_string_payload_is_sent_as_it_is_and_anything_else_as_json() {
        assert_eq!(payload("ready").unwrap(), "ready");
        assert_eq!(payload(42).unwrap(), "42");
        assert_eq!(payload(OrderShipped { id: 7 }).unwrap(), r#"{"id":7}"#);
    }

    #[test]
    fn a_notification_reads_its_payload_as_json() {
        let notification = Notification::new("orders".into(), r#"{"id":7}"#.into(), 12);
        let value: serde_json::Value = notification.json().unwrap();

        assert_eq!(value["id"], 7);
        assert_eq!(notification.channel(), "orders");
        assert_eq!(notification.process_id(), 12);
    }

    #[test]
    fn channels_accept_one_name_or_a_list() {
        assert_eq!("orders".into_names(), ["orders"]);
        assert_eq!(["orders", "refunds"].into_names(), ["orders", "refunds"]);
        assert_eq!(vec![String::from("orders")].into_names(), ["orders"]);
    }
}

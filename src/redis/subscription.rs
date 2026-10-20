use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use ::redis::aio::{PubSub, PubSubStream};
use ::redis::{Client, RedisResult};
use futures_util::stream::{self, BoxStream};
use futures_util::{Stream, StreamExt};
use tokio::time::Instant;

use super::Message;

/// How long a subscription keeps trying to reconnect before it ends...
const RECONNECT_WINDOW: Duration = Duration::from_secs(30);
const FIRST_DELAY: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_secs(5);

/// The [messages](Message) of a subscription, as a [`Stream`]. It has a connection of its own, which dropping it
/// closes.
///
/// When the connection is lost, the subscription reconnects and subscribes again, retrying for up to 30 seconds.
/// Messages published while it's reconnecting are lost. If it can't reconnect in time, the stream ends.
pub struct Subscription(BoxStream<'static, Message>);

/// What a subscription subscribes to, kept so that it can subscribe again after reconnecting...
pub(super) struct Topics {
    pub(super) channels: Vec<Vec<u8>>,
    pub(super) patterns: Vec<Vec<u8>>,
}

struct Listener {
    client: Client,
    connect_timeout: Duration,
    topics: Topics,
}

impl Subscription {
    /// Subscribe, returning the first connection's error, then keep the subscription alive...
    pub(super) async fn open(client: Client, connect_timeout: Duration, topics: Topics) -> crate::Result<Self> {
        let listener = Listener {
            client,
            connect_timeout,
            topics,
        };
        let messages = listener.subscribe().await?;

        let stream = stream::unfold((listener, Some(messages)), |(listener, mut messages)| async move {
            loop {
                if let Some(current) = &mut messages {
                    if let Some(message) = current.next().await {
                        return Some((Message::from(message), (listener, messages)));
                    }
                    tracing::warn!("The Redis subscription's connection was lost, so it's reconnecting");
                }

                messages = Some(listener.resubscribe().await?);
            }
        });

        Ok(Self(stream.boxed()))
    }
}

impl Listener {
    async fn subscribe(&self) -> crate::Result<PubSubStream> {
        let connecting = tokio::time::timeout(self.connect_timeout, self.client.get_async_pubsub());
        let mut pubsub = connecting
            .await
            .map_err(|_| crate::Error::msg(500, "Opening a Redis subscription timed out"))??;
        self.listen(&mut pubsub).await?;

        Ok(pubsub.into_on_message())
    }

    async fn listen(&self, pubsub: &mut PubSub) -> RedisResult<()> {
        if !self.topics.channels.is_empty() {
            pubsub.subscribe(&self.topics.channels).await?;
        }
        if !self.topics.patterns.is_empty() {
            pubsub.psubscribe(&self.topics.patterns).await?;
        }

        Ok(())
    }

    /// Reconnect with backoff, or give up once the window has passed...
    async fn resubscribe(&self) -> Option<PubSubStream> {
        let deadline = Instant::now() + RECONNECT_WINDOW;
        let mut delay = FIRST_DELAY;

        loop {
            match self.subscribe().await {
                Ok(messages) => {
                    tracing::info!("The Redis subscription reconnected");
                    return Some(messages);
                }
                Err(error) => tracing::warn!(%error, "The Redis subscription couldn't reconnect"),
            }

            let now = Instant::now();
            if now >= deadline {
                tracing::error!("The Redis subscription stopped, since it couldn't reconnect within 30 seconds");
                return None;
            }

            tokio::time::sleep(delay.min(deadline - now)).await;
            delay = (delay * 2).min(MAX_DELAY);
        }
    }
}

impl Stream for Subscription {
    type Item = Message;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        self.0.poll_next_unpin(cx)
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}

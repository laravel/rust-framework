use std::future::IntoFuture;
use std::panic::Location;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::fake::{Delivery, Fakes, QueuedSms};
use super::{Message, PhoneNumber, SentSms, Sms};
use crate::Result;
use crate::config::sms::SenderConfig;
use crate::context::Context;
use crate::queue::{Attempt, Job, JobOptions, Placement, delivery};
use crate::time::Moment;

/// A text message's recipient and sender, waiting for a message to send. Start one with
/// [`sms::to`](super::to).
#[must_use = "a text message is sent only by `send` or `queue`"]
#[derive(Debug)]
pub struct PendingSms {
    to: PhoneNumber,
    sender: Option<String>,
}

impl PendingSms {
    pub(super) const fn new(to: PhoneNumber) -> Self {
        Self { to, sender: None }
    }

    /// Send through this named sender, rather than the default one. An undefined name fails the
    /// send.
    ///
    /// ```no_run
    /// use laravel::sms;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// sms::to("+15555550123").sender("alerts").send("The deploy finished.").await?;
    /// # Ok(()) }
    /// ```
    pub fn sender(mut self, name: impl Into<String>) -> Self {
        self.sender = Some(name.into());
        self
    }

    /// Send the message now, and wait for the provider to accept it. Await the result.
    ///
    /// ```no_run
    /// use laravel::sms;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let sent = sms::to("+15555550123").send("Your sign-in code is 913642").await?;
    /// let provider_id = sent.id();
    /// # Ok(()) }
    /// ```
    ///
    /// Awaiting checks the message, then calls the sender, and returns the provider's
    /// [`SentSms`]. The send doesn't wait for a database transaction to commit. Dropping it
    /// unawaited sends nothing.
    ///
    /// # Errors
    ///
    /// Awaiting fails when the number or the message is invalid, the sender isn't defined, or the
    /// provider fails or refuses the message.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn send(self, message: impl Into<Message>) -> PendingSend {
        PendingSend {
            sms: self,
            message: message.into(),
            caller: Location::caller(),
        }
    }

    /// Send the message from a queue worker, which retries it when the provider fails. Await
    /// the result.
    ///
    /// ```no_run
    /// use laravel::sms;
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// sms::to("+15555550123")
    ///     .queue("Your order shipped.")
    ///     .delay(5.minutes())
    ///     .on_queue("sms")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// Awaiting checks the message and dispatches a delivery job holding it, encrypted with the
    /// application key. A worker decrypts it with the current key or a previous key. Like other
    /// jobs, the delivery job waits for the current database transaction to commit. It allows
    /// three attempts, ten seconds and then a minute apart, and every attempt sends the same
    /// idempotency key. If Telnyx rejects the message with a `4xx` status, the job fails without
    /// another attempt, except for `408`, `429`, and a `409` that says a request with the same
    /// idempotency key is still running.
    ///
    /// # Errors
    ///
    /// Awaiting fails when the number or the message is invalid, the sender or queue connection
    /// isn't defined, the application has no key, or the job can't be dispatched.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn queue(self, message: impl Into<Message>) -> PendingQueue {
        PendingQueue {
            sms: self,
            message: message.into(),
            placement: Placement::default(),
            caller: Location::caller(),
        }
    }
}

/// A text message on its way to a sender, sent when awaited. See [`PendingSms::send`].
#[must_use = "a text message is sent only when awaited"]
#[derive(Debug)]
pub struct PendingSend {
    sms: PendingSms,
    message: Message,
    caller: &'static Location<'static>,
}

impl IntoFuture for PendingSend {
    type Output = Result<SentSms>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::sms::send()", self.caller);

            self.sms.render(&context, self.message)?.send(&context).await
        })
    }
}

/// A text message on its way to the queue, dispatched when awaited. See [`PendingSms::queue`].
#[must_use = "a text message is queued only when awaited"]
#[derive(Debug)]
pub struct PendingQueue {
    sms: PendingSms,
    message: Message,
    placement: Placement,
    caller: &'static Location<'static>,
}

impl PendingQueue {
    /// Dispatch the delivery job to this queue connection, rather than `SMS_QUEUE_CONNECTION`.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.placement.connection = Some(connection.into());
        self
    }

    /// Dispatch the delivery job to this queue, rather than `SMS_QUEUE`.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.placement.queue = Some(queue.into());
        self
    }

    /// Wait before sending, for a span such as `5.minutes()` or until a timestamp.
    pub fn delay(mut self, delay: impl Into<Moment>) -> Self {
        self.placement.delay = Some(delay.into());
        self
    }
}

impl IntoFuture for PendingQueue {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::sms::queue()", self.caller);

            self.sms
                .render(&context, self.message)?
                .queue(&context, &self.placement, None)
                .await
        })
    }
}

impl PendingSms {
    /// Check the message for this recipient and sender.
    pub(crate) fn render(self, context: &Context, message: Message) -> Result<Rendered> {
        let config = &context.config().sms;
        let sender = self.sender.unwrap_or_else(|| config.default.clone());
        let sender_from = match config.sender(&sender)? {
            SenderConfig::Telnyx(telnyx) => telnyx.from.as_deref(),
            SenderConfig::Log => None,
            _ => unreachable!("every SMS sender the configuration defines is handled above"),
        };

        Ok(Rendered {
            sms: message.render(&self.to, sender_from.or(config.from.as_deref()))?,
            sender,
        })
    }
}

/// A checked text message and the name of the sender that sends it.
#[derive(Debug)]
pub struct Rendered {
    sender: String,
    pub(crate) sms: Sms,
}

impl Rendered {
    /// Send the message through its sender now, or record it in the active fake.
    pub(crate) async fn send(self, context: &Context) -> Result<SentSms> {
        if let Some(recording) = Fakes::of(context).active() {
            recording.record(self.sender, Delivery::Sent(self.sms));
            return Ok(SentSms::default());
        }
        let sender = context.config().sms.sender(&self.sender)?;

        super::deliver(&self.sender, sender, &self.sms).await
    }

    /// Dispatch a delivery job for the message, shown as `display_name` when it has one, such as
    /// the notification it sends, or record it in the active fake once the current transaction
    /// commits.
    pub(crate) async fn queue(
        self,
        context: &Context,
        placement: &Placement,
        display_name: Option<&'static str>,
    ) -> Result<()> {
        let (connection, queue) = queue_placement(context, placement)?;

        if let Some(recording) = Fakes::of(context).active() {
            let delay = placement.delay.map_or(Duration::ZERO, |delay| delay.remaining());
            let record = move || async move {
                let queued = QueuedSms::new(self.sms, connection, queue, delay);
                recording.record(self.sender, Delivery::Queued(queued));
                Ok(())
            };
            return delivery::record(record).await;
        }

        let job = Deliver {
            sender: self.sender,
            sms: self.sms.encrypt()?,
        };
        delivery::dispatch(job, display_name, connection, queue, placement.delay).await
    }
}

/// The connection and queue, after `SMS_QUEUE_CONNECTION`, `SMS_QUEUE`, and the queue defaults
/// apply.
pub(crate) fn queue_placement(context: &Context, placement: &Placement) -> Result<(String, String)> {
    let config = &context.config().sms;

    placement.resolve(
        context.services(),
        config.queue_connection.as_deref(),
        config.queue.as_deref(),
    )
}

/// The queued job that sends an encrypted text message through a named sender.
#[derive(Serialize, Deserialize)]
struct Deliver {
    sender: String,
    sms: String,
}

crate::queue::__queueable::serde_queueable!(Deliver);

impl Job for Deliver {
    const NAME: &'static str = "laravel.sms.deliver.v1";

    fn options() -> JobOptions {
        delivery::options()
    }

    async fn handle(self, attempt: &Attempt) -> Result<()> {
        let sms = Sms::decrypt(&self.sms)?;
        let config = crate::config();
        let sender = config.sms.sender(&self.sender)?;

        delivery::settle(attempt, super::deliver(&self.sender, sender, &sms).await)
    }
}

inventory::submit! { crate::queue::__Registration::new::<Deliver>() }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;
    use crate::config::sms::Telnyx;
    use crate::crypt::{Cipher, Encrypter};
    use crate::http::client;

    fn app() -> crate::Application {
        crate::Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.sms.add_sender("telnyx", Telnyx::new("KEY_TEST"));
                config.sms.default = "telnyx".into();
                config.sms.from = Some("+15555550100".into());
            })
            .create()
    }

    #[tokio::test]
    async fn queued_messages_are_encrypted_in_the_job_payload() {
        app()
            .scope(async || {
                let queue = crate::queue::fake();

                super::super::to("+15555550123")
                    .queue("Your sign-in code is 913642")
                    .on_queue("sms")
                    .await
                    .unwrap();

                let pushed = queue.pushed::<Deliver>();
                assert_eq!((pushed.len(), pushed[0].queue()), (1, "sms"));
                let job = pushed[0].job();
                assert!(!serde_json::to_string(job).unwrap().contains("913642"));
                let sms = Sms::decrypt(&job.sms).unwrap();
                assert_eq!(
                    (job.sender.as_str(), sms.to().as_str(), sms.text()),
                    ("telnyx", "+15555550123", "Your sign-in code is 913642")
                );
            })
            .await;
    }

    #[tokio::test]
    async fn only_permanent_provider_rejections_skip_retries() {
        app()
            .scope(async || {
                let error = |code: &str| serde_json::json!({ "errors": [{ "code": code, "title": "Conflict" }] });
                for (status, body, permanent) in [
                    (422, error("40002"), true),
                    (401, error("10009"), true),
                    (409, error("40321"), true),
                    (409, error("10036"), false),
                    (429, error("10011"), false),
                    (503, error("10016"), false),
                ] {
                    let _http = client::fake().with("api.telnyx.com/*", client::response().status(status).json(body));

                    let error = super::super::to("+15555550123").send("Hi").await.unwrap_err();

                    assert_eq!(delivery::refused(&error), permanent, "HTTP {status}");
                }

                let _http = client::fake().with("api.telnyx.com/*", client::failed_connection());
                let error = super::super::to("+15555550123").send("Hi").await.unwrap_err();
                assert!(!delivery::refused(&error));
            })
            .await;
    }
}

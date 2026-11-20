//! Send text messages through Telnyx, or into the log.
//!
//! A text message reaches a user who isn't reading their email, as a sign-in code or an urgent
//! alert does. `sms::to` names the recipient, and `send` or `queue` sends a message:
//!
//! ```no_run
//! use laravel::sms;
//! use laravel::time::ToSpan;
//!
//! # async fn example() -> laravel::Result<()> {
//! sms::to("+15555550123").send("Your sign-in code is 913642").await?;
//! sms::to("+15555550123").queue("Your order shipped.").delay(5.minutes()).await?;
//! sms::to("+15555550123").sender("alerts").send("The deploy finished.").await?;
//! # Ok(()) }
//! ```
//!
//! Each send checks the message before it returns, so an invalid number, an empty text, or a
//! `from` value with control characters fails the send. Laravel doesn't count or split the
//! text. Named senders choose the provider. The `SMS_SENDER` variable selects the default, which
//! must exist when the application boots. A missing Telnyx key fails when you send, not at
//! startup.
//!
//! Each send runs in an `sms.send` span with the sender's name, its driver, the message's ID, and
//! the provider's message ID. A successful send logs `SMS sent` at `debug`. Both use the
//! `laravel::sms` target. The [SMS guide] covers configuration, phone numbers, and testing with
//! [`fake`].
//!
//! [SMS guide]: https://github.com/laravel/rust-framework/blob/1.x/docs/sms.md

mod fake;
mod message;
mod pending;
mod telnyx;

use tracing::Instrument;

use crate::Result;
use crate::config::Config;
use crate::config::sms::SenderConfig;
use crate::foundation::telemetry::SMS_TARGET;

pub(crate) use self::fake::Fakes;
pub use self::fake::{QueuedSms, SmsFake, fake};
pub use self::message::{Message, PhoneNumber, SentSms, Sms};
pub use self::pending::{PendingQueue, PendingSend, PendingSms};
pub(crate) use self::pending::{Rendered, queue_placement};

/// Start a text message to this number, then [`send`](PendingSms::send) or
/// [`queue`](PendingSms::queue) it.
///
/// ```no_run
/// use laravel::sms;
///
/// # async fn example() -> laravel::Result<()> {
/// sms::to("+15555550123").send("Your table is ready.").await?;
/// # Ok(()) }
/// ```
pub fn to(number: impl Into<PhoneNumber>) -> PendingSms {
    PendingSms::new(number.into())
}

/// Check that the default sender is defined and the SMS queue connection exists, at startup.
pub(crate) fn validate(config: &Config) -> Result<(), String> {
    let sms = &config.sms;
    if !sms.senders.contains_key(&sms.default) {
        return Err(format!("default SMS sender `{}` isn't defined", sms.default));
    }
    if let Some(connection) = &sms.queue_connection
        && !config.queue.connections.contains_key(connection)
    {
        return Err(format!("SMS queue connection `{connection}` isn't configured"));
    }

    Ok(())
}

/// Send the message through the named sender in an `sms.send` span...
async fn deliver(name: &str, sender: &SenderConfig, sms: &Sms) -> Result<SentSms> {
    let driver = match sender {
        SenderConfig::Telnyx(_) => "telnyx",
        SenderConfig::Log => "log",
        _ => unreachable!("every SMS sender the configuration defines is handled above"),
    };
    let span = tracing::debug_span!(
        target: SMS_TARGET,
        "sms",
        otel.name = "sms.send",
        otel.status_code = tracing::field::Empty,
        sms.sender = name,
        sms.driver = driver,
        sms.message.id = %sms.id(),
        sms.provider.message_id = tracing::field::Empty,
    );
    let sent = match sender {
        SenderConfig::Telnyx(settings) => telnyx::send(settings, sms).instrument(span.clone()).await,
        SenderConfig::Log => Ok(span.in_scope(|| log(sms))),
        _ => unreachable!("every SMS sender the configuration defines is handled above"),
    };

    match &sent {
        Ok(sent) => {
            if let Some(id) = sent.id() {
                span.record("sms.provider.message_id", id);
            }
            tracing::debug!(
                target: SMS_TARGET,
                sender = name,
                id = sms.id(),
                provider_id = sent.id(),
                "SMS sent",
            );
        }
        Err(_) => {
            span.record("otel.status_code", "error");
        }
    }

    sent
}

/// Write the message to the log instead of sending it, with its text only at `debug`...
fn log(sms: &Sms) -> SentSms {
    tracing::info!(target: SMS_TARGET, id = sms.id(), from = sms.from(), to = %sms.to(), "SMS logged");
    tracing::debug!(target: SMS_TARGET, id = sms.id(), text = sms.text(), "SMS logged text");

    SentSms::default()
}

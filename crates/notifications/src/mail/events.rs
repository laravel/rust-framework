//! Events that mailers dispatch as they send email.
//!
//! Listeners run in the sender's context: the request or job that sent the email, or the worker
//! that ran a queued email's delivery job. [`fake`](super::fake) records email without sending it,
//! so it doesn't dispatch these events.
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::mail::events::MessageSent;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<MessageSent>| async move {
//!         tracing::info!(
//!             mailer = %event.mailer,
//!             subject = event.email.subject(),
//!             provider_id = event.sent.id(),
//!             "Sent an email",
//!         );
//!     });
//! });
//! ```

use super::{Email, SentMessage};

/// The event dispatched after a mailer's provider accepts an email.
///
/// A failover mailer dispatches it once, with the name of the failover mailer.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MessageSent {
    /// The name of the mailer that sent the email.
    pub mailer: String,
    /// The email as the provider received it.
    pub email: Email,
    /// What the provider reported, such as its message ID.
    pub sent: SentMessage,
}

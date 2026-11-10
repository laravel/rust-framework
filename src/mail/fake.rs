use std::any::{TypeId, type_name};
use std::fmt;
use std::ops::Deref;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::{Email, MailManager, Mailable};
use crate::context::Context;
use crate::testing::{FakeGuard, FakeStack};
use crate::time::ExactDuration;

/// Record email instead of sending it, for tests.
///
/// ```no_run
/// use laravel::mail::{self, Message};
///
/// # async fn example() -> laravel::Result<()> {
/// let mail = mail::fake();
///
/// mail::to("taylor@laravel.com").send(Message::new().subject("Welcome")).await?;
///
/// mail.assert_sent_where::<Message>(|email| email.has_to("taylor@laravel.com") && email.subject() == "Welcome");
/// # Ok(()) }
/// ```
///
/// The fake records the rendered [`Email`], so views render and fields are checked as they are
/// for real email. `send` and `send_background` count as sent, and `queue` counts as queued. Queued
/// email is recorded when the current database transaction commits, and background email when it
/// would start sending. A faked `send` returns a [`SentMessage`](super::SentMessage) without a
/// provider ID. Dropping the handle restores the enclosing fake. Every request and scope in the
/// application shares the fake. Other applications don't.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn fake() -> MailFake {
    let manager = MailManager::of(&Context::expect("laravel::mail::fake()"));

    MailFake {
        recording: manager.fakes.push(),
    }
}

/// Recorded email, with assertions by mailable type. [`fake()`] returns one.
#[must_use = "bind the mail fake to a name, as in `let mail = mail::fake();`, because dropping it restores sending, and `let _ = ..` drops it straight away"]
pub struct MailFake {
    recording: FakeGuard<Recording>,
}

impl MailFake {
    /// The email sent with `send` or `send_background` from mailables of this type, in order.
    pub fn sent<M: Mailable>(&self) -> Vec<Email> {
        self.records::<M>()
            .filter_map(|delivery| match delivery {
                Delivery::Sent(email) => Some(email),
                Delivery::Queued(_) => None,
            })
            .collect()
    }

    /// The email queued from mailables of this type, in order, with where each went.
    pub fn queued<M: Mailable>(&self) -> Vec<QueuedEmail> {
        self.records::<M>()
            .filter_map(|delivery| match delivery {
                Delivery::Queued(queued) => Some(queued),
                Delivery::Sent(_) => None,
            })
            .collect()
    }

    /// Assert a mailable of this type was sent at least once.
    ///
    /// # Panics
    ///
    /// Panics when none was sent, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent<M: Mailable>(&self) -> &Self {
        self.assert_sent_where::<M>(|_| true)
    }

    /// Assert a sent mailable of this type matches the predicate.
    ///
    /// # Panics
    ///
    /// Panics when no sent email of this type matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent_where<M: Mailable>(&self, predicate: impl Fn(&Email) -> bool) -> &Self {
        assert!(
            self.sent::<M>().iter().any(predicate),
            "no matching `{}` was sent; recorded email: {:?}",
            type_name::<M>(),
            self.recorded(),
        );
        self
    }

    /// Assert a mailable of this type was sent exactly this many times.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent_times<M: Mailable>(&self, expected: usize) -> &Self {
        self.assert_times::<M>("sent", self.sent::<M>().len(), expected)
    }

    /// Assert a mailable of this type was queued at least once.
    ///
    /// # Panics
    ///
    /// Panics when none was queued, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued<M: Mailable>(&self) -> &Self {
        self.assert_queued_where::<M>(|_| true)
    }

    /// Assert a queued mailable of this type matches the predicate. The predicate reads the email
    /// and where it went, as in `|email| email.has_to("taylor@laravel.com") && email.queue() == "mail"`.
    ///
    /// # Panics
    ///
    /// Panics when no queued email of this type matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued_where<M: Mailable>(&self, predicate: impl Fn(&QueuedEmail) -> bool) -> &Self {
        assert!(
            self.queued::<M>().iter().any(predicate),
            "no matching `{}` was queued; recorded email: {:?}",
            type_name::<M>(),
            self.recorded(),
        );
        self
    }

    /// Assert a mailable of this type was queued exactly this many times.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued_times<M: Mailable>(&self, expected: usize) -> &Self {
        self.assert_times::<M>("queued", self.queued::<M>().len(), expected)
    }

    /// Assert no mailable of this type was sent or queued.
    ///
    /// # Panics
    ///
    /// Panics when one was, listing what the fake recorded.
    #[track_caller]
    pub fn assert_not_sent<M: Mailable>(&self) -> &Self {
        self.assert_sent_times::<M>(0).assert_queued_times::<M>(0)
    }

    /// Assert no email was sent or queued.
    ///
    /// # Panics
    ///
    /// Panics when any was, listing what the fake recorded.
    #[track_caller]
    pub fn assert_nothing_sent(&self) -> &Self {
        let recorded = self.recorded();
        assert!(recorded.is_empty(), "unexpected email was recorded: {recorded:?}");
        self
    }

    fn records<M: Mailable>(&self) -> std::vec::IntoIter<Delivery> {
        let matching: Vec<Delivery> = self
            .recording
            .records()
            .iter()
            .filter(|record| record.mailable == TypeId::of::<M>())
            .map(|record| record.delivery.clone())
            .collect();

        matching.into_iter()
    }

    #[track_caller]
    fn assert_times<M: Mailable>(&self, delivery: &str, actual: usize, expected: usize) -> &Self {
        assert_eq!(
            actual,
            expected,
            "unexpected number of `{}` {delivery}; recorded email: {:?}",
            type_name::<M>(),
            self.recorded(),
        );
        self
    }

    fn recorded(&self) -> Vec<String> {
        self.recording
            .records()
            .iter()
            .map(|record| {
                let (delivery, email) = match &record.delivery {
                    Delivery::Sent(email) => ("sent", email),
                    Delivery::Queued(queued) => ("queued", &queued.email),
                };
                let to: Vec<String> = email.to().iter().map(ToString::to_string).collect();
                format!(
                    "{} {delivery} via `{}` to [{}]: {:?}",
                    record.mailable_name,
                    record.mailer,
                    to.join(", "),
                    email.subject(),
                )
            })
            .collect()
    }
}

impl fmt::Debug for MailFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailFake")
            .field("recorded", &self.recorded())
            .finish_non_exhaustive()
    }
}

/// A queued email that [`MailFake`] recorded, with the queue connection, queue, and delay its
/// delivery job would have used. It dereferences to the [`Email`].
#[derive(Debug, Clone)]
pub struct QueuedEmail {
    email: Email,
    connection: String,
    queue: String,
    delay: Duration,
}

impl QueuedEmail {
    pub(super) const fn new(email: Email, connection: String, queue: String, delay: Duration) -> Self {
        Self {
            email,
            connection,
            queue,
            delay,
        }
    }

    /// The queue connection, such as `redis`: `on_connection`, `MAIL_QUEUE_CONNECTION`, or the
    /// default connection.
    #[must_use]
    pub fn connection(&self) -> &str {
        &self.connection
    }

    /// The queue, such as `mail`: `on_queue`, `MAIL_QUEUE`, or the connection's default queue.
    #[must_use]
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// How long the delivery job waits before sending, from when it was queued. Compare it with a
    /// span or a duration, as in `email.delay() == 5.minutes()`.
    #[must_use]
    pub fn delay(&self) -> ExactDuration {
        self.delay.into()
    }
}

impl Deref for QueuedEmail {
    type Target = Email;

    fn deref(&self) -> &Email {
        &self.email
    }
}

#[derive(Debug, Clone)]
pub(super) enum Delivery {
    Sent(Email),
    Queued(QueuedEmail),
}

pub(crate) type Fakes = FakeStack<Recording>;

#[derive(Debug, Default)]
pub(crate) struct Recording(Mutex<Vec<Record>>);

#[derive(Debug)]
struct Record {
    mailable: TypeId,
    mailable_name: &'static str,
    mailer: String,
    delivery: Delivery,
}

/// A mailable's type, which the fake files each email under.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kind {
    id: TypeId,
    name: &'static str,
}

impl Kind {
    pub(crate) fn of<M: Mailable>() -> Self {
        Self {
            id: TypeId::of::<M>(),
            name: type_name::<M>(),
        }
    }
}

impl Recording {
    pub(super) fn record(&self, kind: Kind, mailer: String, delivery: Delivery) {
        let record = Record {
            mailable: kind.id,
            mailable_name: kind.name,
            mailer,
            delivery,
        };
        self.records().push(record);
    }

    fn records(&self) -> MutexGuard<'_, Vec<Record>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

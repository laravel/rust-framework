use std::any::{Any, type_name};
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::{Email, MailManager, Mailable};
use crate::context::Context;
use crate::testing::fake_stack::{FakeGuard, FakeStack};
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
/// mail.assert_sent_where::<Message>(|sent| sent.has_to("taylor@laravel.com") && sent.subject() == "Welcome");
/// # Ok(()) }
/// ```
///
/// The fake records the rendered [`Email`] with the mailable that built it, so views render and
/// fields are checked as they are for real email, and a test can read the mailable's own fields. `send` and `send_background` count as sent, and `queue` counts as queued. Queued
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
    /// The email sent with `send` or `send_background` from mailables of this type, in order,
    /// each with its mailable.
    pub fn sent<M: Mailable>(&self) -> Vec<SentEmail<M>> {
        self.records::<M>()
            .filter_map(|(mailable, email, delivery)| match delivery {
                Delivery::Sent => Some(SentEmail { mailable, email }),
                Delivery::Queued { .. } => None,
            })
            .collect()
    }

    /// The email queued from mailables of this type, in order, each with its mailable and where
    /// it went.
    pub fn queued<M: Mailable>(&self) -> Vec<QueuedEmail<M>> {
        self.records::<M>()
            .filter_map(|(mailable, email, delivery)| match delivery {
                Delivery::Queued {
                    connection,
                    queue,
                    delay,
                } => Some(QueuedEmail {
                    mailable,
                    email,
                    connection,
                    queue,
                    delay,
                }),
                Delivery::Sent => None,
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

    /// Assert a sent mailable of this type matches the predicate. The predicate reads the email,
    /// and the mailable through [`mailable`](SentEmail::mailable), as in
    /// `|sent| sent.mailable().order_id == 42 && sent.has_to("taylor@laravel.com")`.
    ///
    /// # Panics
    ///
    /// Panics when no sent email of this type matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent_where<M: Mailable>(&self, predicate: impl Fn(&SentEmail<M>) -> bool) -> &Self {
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

    /// Assert a queued mailable of this type matches the predicate. The predicate reads the email,
    /// its mailable, and where it went, as in
    /// `|queued| queued.mailable().order_id == 42 && queued.queue() == "mail"`.
    ///
    /// # Panics
    ///
    /// Panics when no queued email of this type matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued_where<M: Mailable>(&self, predicate: impl Fn(&QueuedEmail<M>) -> bool) -> &Self {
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

    fn records<M: Mailable>(&self) -> std::vec::IntoIter<(Arc<M>, Email, Delivery)> {
        let matching: Vec<(Arc<M>, Email, Delivery)> = self
            .recording
            .records()
            .iter()
            .filter_map(|record| {
                let mailable = Arc::clone(&record.mailable.value).downcast::<M>().ok()?;
                Some((mailable, record.email.clone(), record.delivery.clone()))
            })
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
                let delivery = match record.delivery {
                    Delivery::Sent => "sent",
                    Delivery::Queued { .. } => "queued",
                };
                let to: Vec<String> = record.email.to().iter().map(ToString::to_string).collect();
                format!(
                    "{} {delivery} via `{}` to [{}]: {:?}",
                    record.mailable.name,
                    record.mailer,
                    to.join(", "),
                    record.email.subject(),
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

/// A sent email that [`MailFake`] recorded, with the mailable that built it. It dereferences to
/// the [`Email`].
#[derive(Debug)]
pub struct SentEmail<M> {
    mailable: Arc<M>,
    email: Email,
}

impl<M> SentEmail<M> {
    /// The mailable that built the email, as it was when sent.
    #[must_use]
    pub fn mailable(&self) -> &M {
        &self.mailable
    }
}

impl<M> Clone for SentEmail<M> {
    fn clone(&self) -> Self {
        Self {
            mailable: Arc::clone(&self.mailable),
            email: self.email.clone(),
        }
    }
}

impl<M> Deref for SentEmail<M> {
    type Target = Email;

    fn deref(&self) -> &Email {
        &self.email
    }
}

/// A queued email that [`MailFake`] recorded, with the mailable that built it and the queue
/// connection, queue, and delay its delivery job would have used. It dereferences to the
/// [`Email`].
#[derive(Debug)]
pub struct QueuedEmail<M> {
    mailable: Arc<M>,
    email: Email,
    connection: String,
    queue: String,
    delay: Duration,
}

impl<M> QueuedEmail<M> {
    /// The mailable that built the email, as it was when queued.
    #[must_use]
    pub fn mailable(&self) -> &M {
        &self.mailable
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

impl<M> Clone for QueuedEmail<M> {
    fn clone(&self) -> Self {
        Self {
            mailable: Arc::clone(&self.mailable),
            email: self.email.clone(),
            connection: self.connection.clone(),
            queue: self.queue.clone(),
            delay: self.delay,
        }
    }
}

impl<M> Deref for QueuedEmail<M> {
    type Target = Email;

    fn deref(&self) -> &Email {
        &self.email
    }
}

/// How the fake recorded an email: sent, or queued with its delivery job's placement.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum Delivery {
    Sent,
    Queued {
        connection: String,
        queue: String,
        delay: Duration,
    },
}

#[doc(hidden)]
pub type Fakes = FakeStack<Recording>;

#[derive(Debug, Default)]
#[doc(hidden)]
pub struct Recording(Mutex<Vec<Record>>);

#[derive(Debug)]
struct Record {
    mailable: Built,
    mailer: String,
    email: Email,
    delivery: Delivery,
}

/// The mailable that built an email, kept so the fake can hand it to assertions.
#[derive(Clone)]
#[doc(hidden)]
pub struct Built {
    value: Arc<dyn Any + Send + Sync>,
    name: &'static str,
}

impl Built {
    pub(crate) fn new<M: Mailable>(mailable: M) -> Self {
        Self {
            value: Arc::new(mailable),
            name: type_name::<M>(),
        }
    }
}

impl Built {
    /// The mailable's type name.
    pub(crate) const fn name(&self) -> &'static str {
        self.name
    }

    /// The mailable, when it's an `M`.
    pub(crate) fn downcast_ref<M: Mailable>(&self) -> Option<&M> {
        self.value.downcast_ref()
    }
}

impl fmt::Debug for Built {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl Recording {
    pub(super) fn record(&self, mailable: Built, mailer: String, email: Email, delivery: Delivery) {
        let record = Record {
            mailable,
            mailer,
            email,
            delivery,
        };
        self.records().push(record);
    }

    fn records(&self) -> MutexGuard<'_, Vec<Record>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

//! Notify users by email, text message, and package [channels](Channel).
//!
//! A notification is a struct with [`#[notification]`](macro@crate::notification) on the impl
//! holding its `mail`, `sms`, and `#[via(Channel)]` methods. The attribute implements
//! [`Notification`], [`ToMail`], [`ToSms`], and [`ToChannel`] from them. `notifications::to`
//! names the notifiables, and `send` or `queue` delivers the notification to each of them:
//!
//! ```no_run
//! use laravel::mail::{Address, Mailable};
//! use laravel::notification;
//! use laravel::notifications::{self, ReceivesMail, ReceivesSms};
//! use laravel::sms::PhoneNumber;
//!
//! pub struct User { pub name: String, pub email: String, pub phone: Option<String> }
//!
//! impl ReceivesMail for User {
//!     fn mail_address(&self) -> Option<Address> {
//!         Some(Address::new(&self.email).with_name(&self.name))
//!     }
//! }
//!
//! impl ReceivesSms for User {
//!     fn sms_number(&self) -> Option<PhoneNumber> {
//!         self.phone.as_deref().map(PhoneNumber::new)
//!     }
//! }
//!
//! #[derive(Mailable)]
//! #[mail(subject = "Invoice #{invoice_id} is paid")]
//! pub struct InvoicePaidEmail { pub name: String, pub invoice_id: u64 }
//!
//! pub struct InvoicePaid { pub invoice_id: u64 }
//!
//! #[notification]
//! impl InvoicePaid {
//!     fn mail(&self, user: &User) -> laravel::Result<impl Mailable> {
//!         Ok(InvoicePaidEmail { name: user.name.clone(), invoice_id: self.invoice_id })
//!     }
//!
//!     fn sms(&self, _user: &User) -> laravel::Result<String> {
//!         Ok(format!("Invoice #{} is paid.", self.invoice_id))
//!     }
//! }
//!
//! # async fn example(user: User, team: Vec<User>) -> laravel::Result<()> {
//! notifications::to(&user).send(InvoicePaid { invoice_id: 42 }).await?;
//! notifications::to(&team).queue(InvoicePaid { invoice_id: 42 }).await?;
//! # Ok(()) }
//! ```

mod fake;

use std::any::{TypeId, type_name};
use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::panic::Location;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::auth::Authenticated;
use crate::context::Context;
use crate::mail::{Address, Mailable};
use crate::queue::{Attempt, Job, JobOptions, Placement, delivery};
use crate::sms::PhoneNumber;
use crate::time::Moment;

pub(crate) use self::fake::Fakes;
pub use self::fake::{NotificationFake, SentNotification, fake};

/// Something the application tells a notifiable about, such as a paid invoice.
///
/// `Channels` lists the channels each notifiable receives: one channel, such as [`Mail`], or a
/// tuple, such as `(Mail, Sms)`. Each listed channel needs its own trait: [`ToMail`] for `Mail`,
/// [`ToSms`] for `Sms`, and [`ToChannel`] for a package [`Channel`]. The notifiable needs
/// [`ReceivesMail`], [`ReceivesSms`], or [`Receives`] too. If either is missing, the `impl`
/// fails to compile.
///
/// ```
/// use laravel::mail::{Address, Message};
/// use laravel::notifications::{Mail, Notification, ReceivesMail, ToMail};
///
/// # pub struct User { pub email: String }
/// # impl ReceivesMail for User {
/// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
/// # }
/// pub struct Deployed {
///     pub sha: String,
/// }
///
/// impl Notification<User> for Deployed {
///     type Channels = Mail;
/// }
///
/// impl ToMail<User> for Deployed {
///     fn mail(&self, _user: &User) -> laravel::Result<impl laravel::mail::Mailable> {
///         Ok(Message::new().subject("Deployed").text(format!("Deployed {}.", self.sha)))
///     }
/// }
/// ```
///
/// The notifiable type is a parameter, so one notification can have an implementation for users
/// and another for teams.
pub trait Notification<N>: Send + Sized {
    /// The channels each notifiable receives, unless [`channels`](Self::channels) picks others.
    type Channels: Channels<Self, N>;

    /// Pick the channels this notifiable receives. Without this method, every notifiable
    /// receives every channel in [`Channels`](Self::Channels).
    ///
    /// ```
    /// use laravel::mail::{Address, Message};
    /// use laravel::notifications::{Mail, Notification, ReceivesMail, ReceivesSms, Selected, Sms, ToMail, ToSms};
    /// use laravel::sms::{self, PhoneNumber};
    ///
    /// pub struct User { pub email: String, pub phone: String, pub sms_alerts: bool }
    /// # impl ReceivesMail for User {
    /// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
    /// # }
    /// # impl ReceivesSms for User {
    /// #     fn sms_number(&self) -> Option<PhoneNumber> { Some(PhoneNumber::new(&self.phone)) }
    /// # }
    /// pub struct InvoicePaid { pub amount: u64 }
    ///
    /// impl Notification<User> for InvoicePaid {
    ///     type Channels = (Mail, Sms);
    ///
    ///     fn channels(&self, user: &User, channels: &mut Selected<Self, User>) {
    ///         channels.add(Mail);
    ///
    ///         if user.sms_alerts && self.amount >= 10_000 {
    ///             channels.add(Sms);
    ///         }
    ///     }
    /// }
    /// # impl ToMail<User> for InvoicePaid {
    /// #     fn mail(&self, _: &User) -> laravel::Result<impl laravel::mail::Mailable> { Ok(Message::new()) }
    /// # }
    /// # impl ToSms<User> for InvoicePaid {
    /// #     fn sms(&self, _: &User) -> laravel::Result<impl Into<sms::Message>> { Ok("Paid") }
    /// # }
    /// ```
    ///
    /// The method runs once for each notifiable, before any message is built, in the code that
    /// sends the notification. It can't wait or fail, so read preferences from the notifiable
    /// or the notification, and load them before you send.
    fn channels(&self, notifiable: &N, channels: &mut Selected<Self, N>) {
        let _ = notifiable;
        <Self::Channels as sealed::Channels<Self, N>>::add_all(channels);
    }
}

/// The email channel. A notification that lists it implements [`ToMail`], and its notifiables
/// implement [`ReceivesMail`].
#[derive(Debug, Clone, Copy)]
pub struct Mail;

/// The text message channel. A notification that lists it implements [`ToSms`], and its
/// notifiables implement [`ReceivesSms`].
#[derive(Debug, Clone, Copy)]
pub struct Sms;

/// A notification's email for one notifiable.
pub trait ToMail<N> {
    /// The email this notifiable receives. It can be any [`Mailable`], including a derived one.
    /// The send adds the notifiable's [mail address](ReceivesMail::mail_address) to its
    /// recipients.
    ///
    /// # Errors
    ///
    /// Return any error that keeps the email from being built, such as a route that can't be
    /// found. The send fails with it, before any message is sent.
    fn mail(&self, notifiable: &N) -> Result<impl Mailable>;
}

/// A notification's text message for one notifiable.
pub trait ToSms<N> {
    /// The text message this notifiable receives, sent to its
    /// [number](ReceivesSms::sms_number). It can be an [`sms::Message`](crate::sms::Message)
    /// or the text as a `String` or `&str`.
    ///
    /// # Errors
    ///
    /// Return any error that keeps the message from being built. The send fails with it, before
    /// any message is sent.
    fn sms(&self, notifiable: &N) -> Result<impl Into<crate::sms::Message>>;
}

/// A notifiable that receives notification email, such as a user.
///
/// ```
/// use laravel::mail::Address;
/// use laravel::notifications::ReceivesMail;
///
/// pub struct User {
///     pub name: String,
///     pub email: Option<String>,
/// }
///
/// impl ReceivesMail for User {
///     fn mail_address(&self) -> Option<Address> {
///         let email = self.email.as_ref()?;
///
///         Some(Address::new(email).with_name(&self.name))
///     }
/// }
/// ```
pub trait ReceivesMail {
    /// The address that notification email goes to. `None` skips email for this notifiable.
    fn mail_address(&self) -> Option<Address>;
}

/// A notifiable that receives notification text messages, such as a user.
///
/// ```
/// use laravel::notifications::ReceivesSms;
/// use laravel::sms::PhoneNumber;
///
/// pub struct User {
///     pub phone: Option<String>,
/// }
///
/// impl ReceivesSms for User {
///     fn sms_number(&self) -> Option<PhoneNumber> {
///         self.phone.as_deref().map(PhoneNumber::new)
///     }
/// }
/// ```
pub trait ReceivesSms {
    /// The number that notification text messages go to. `None` skips text messages for this
    /// notifiable.
    fn sms_number(&self) -> Option<PhoneNumber>;
}

/// A notification channel that a package adds, such as Slack. Implement it with
/// [`#[notifications::channel]`](macro@channel) on the channel's `impl`, which also registers its
/// queued delivery job.
///
/// The channel sends a [`Message`](Self::Message) to a [`Route`](Self::Route): where one
/// notifiable receives the channel, such as a webhook URL. Notifications build the message with
/// [`ToChannel`], and notifiables give the route with [`Receives`].
pub trait Channel: Copy + Send + Sync + 'static {
    /// The name the queue stores the channel's delivery jobs under, which is the name
    /// `#[notifications::channel(name = "..")]` gives or the type's path. Renaming it orphans
    /// deliveries already queued.
    const NAME: &'static str;

    /// Where one notifiable receives the channel.
    type Route: Serialize + DeserializeOwned + Send + Sync + 'static;

    /// What the channel sends to a route.
    type Message: Serialize + DeserializeOwned + Send + Sync + 'static;

    /// Send the message to the route.
    ///
    /// # Errors
    ///
    /// Returns the error that kept the message from being sent. A queued delivery retries it,
    /// unless an HTTP client error carries a 4xx response other than 408, 409, or 429.
    fn send(route: Self::Route, message: Self::Message) -> impl Future<Output = Result<()>> + Send;
}

/// A notifiable that receives a package [`Channel`], such as a user with a Slack webhook.
///
/// ```
/// # use laravel::notifications::{self, Channel};
/// # #[derive(Clone, Copy)]
/// # pub struct Slack;
/// # #[notifications::channel]
/// # impl Slack {
/// #     async fn send(_webhook: String, _text: String) -> laravel::Result<()> { Ok(()) }
/// # }
/// use laravel::notifications::Receives;
///
/// pub struct User {
///     pub slack_webhook: Option<String>,
/// }
///
/// impl Receives<Slack> for User {
///     fn route(&self) -> Option<String> {
///         self.slack_webhook.clone()
///     }
/// }
/// ```
pub trait Receives<C: Channel> {
    /// Where this notifiable receives the channel. `None` skips the channel for this notifiable.
    fn route(&self) -> Option<C::Route>;
}

/// A notification's message on a package [`Channel`], for one notifiable. In a
/// [`#[notification]`](macro@crate::notification) impl, write it as a method marked
/// `#[via(Channel)]`.
pub trait ToChannel<C: Channel, N> {
    /// The message this notifiable receives, sent to its [route](Receives::route). It can be
    /// anything that converts into the channel's [`Message`](Channel::Message).
    ///
    /// # Errors
    ///
    /// Return any error that keeps the message from being built. The send fails with it, before
    /// any message is sent.
    fn message(&self, notifiable: &N) -> Result<impl Into<C::Message>>;
}

/// Make a package notification [`Channel`] from the impl holding its async `send` function:
/// `#[notifications::channel]` or `#[notifications::channel(name = "slack")]`.
///
/// `send` takes the route and the message, and its argument types become the channel's
/// [`Route`](Channel::Route) and [`Message`](Channel::Message). The attribute registers the
/// channel's delivery job, which allows three attempts, ten seconds and then a minute apart.
///
/// ```
/// use laravel::http::client;
/// use laravel::notifications;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Clone, Copy)]
/// pub struct Slack;
///
/// #[derive(Serialize, Deserialize)]
/// pub struct SlackMessage {
///     pub text: String,
/// }
///
/// impl From<String> for SlackMessage {
///     fn from(text: String) -> Self {
///         Self { text }
///     }
/// }
///
/// #[notifications::channel(name = "slack")]
/// impl Slack {
///     async fn send(webhook: String, message: SlackMessage) -> laravel::Result<()> {
///         client::post(webhook).json(&message).ensure_successful().await?;
///
///         Ok(())
///     }
/// }
/// ```
pub use laravel_omega_macros::notification_channel as channel;

/// The queued job that sends one message on a package channel...
#[doc(hidden)]
#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct __Deliver<C> {
    payload: String,
    #[serde(skip)]
    channel: PhantomData<fn() -> C>,
}

impl<C: Channel> Job for __Deliver<C> {
    const NAME: &'static str = C::NAME;

    fn options() -> JobOptions {
        delivery::options()
    }

    async fn handle(self, attempt: &Attempt) -> Result<()> {
        let (route, message): (C::Route, C::Message) = crate::crypt::decrypt(&self.payload)?;

        delivery::settle(attempt, C::send(route, message).await, rejected)
    }
}

/// Whether a provider refused the message in a way that retrying can't change...
fn rejected(error: &crate::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<crate::http::client::Error>()
            .is_some_and(crate::http::client::Error::is_permanent)
    })
}

/// A channel that delivers notification `T` to notifiable `N`: [`Mail`] when `T` implements
/// [`ToMail<N>`] and `N` implements [`ReceivesMail`], [`Sms`] likewise, and a package
/// [`Channel`] `C` when `T` implements [`ToChannel<C, N>`] and `N` implements [`Receives<C>`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't deliver `{T}` to `{N}`",
    note = "the notification needs a message for this channel, such as `ToMail<{N}>` or `#[via({Self})]`, and `{N}` needs somewhere to receive it, such as `ReceivesMail` or `Receives<{Self}>`"
)]
pub trait Delivers<T, N>: sealed::Channel<T, N> {}

impl<T: ToMail<N>, N: ReceivesMail> Delivers<T, N> for Mail {}

impl<T: ToSms<N>, N: ReceivesSms> Delivers<T, N> for Sms {}

impl<C: Channel, T: ToChannel<C, N>, N: Receives<C>> Delivers<T, N> for C {}

/// The channels a notification lists in [`Notification::Channels`]: one channel, or a tuple of
/// up to four.
pub trait Channels<T, N>: sealed::Channels<T, N> {}

impl<T, N, C: sealed::Channels<T, N>> Channels<T, N> for C {}

/// The channels one notifiable receives, which [`Notification::channels`] picks.
pub struct Selected<T, N> {
    channels: Vec<(TypeId, &'static str, sealed::Prepare<T, N>)>,
    notification: PhantomData<fn(&T, &N)>,
}

impl<T, N> Selected<T, N> {
    const fn new() -> Self {
        Self {
            channels: Vec::new(),
            notification: PhantomData,
        }
    }

    /// Send this channel to the notifiable, as in `channels.add(Sms)`. Adding a channel twice
    /// sends it once.
    pub fn add<C: Delivers<T, N> + Copy>(&mut self, channel: C) -> &mut Self {
        let _ = channel;
        self.push::<C>()
    }

    fn push<C: Delivers<T, N>>(&mut self) -> &mut Self {
        let channel = TypeId::of::<C>();
        if !self.channels.iter().any(|(added, ..)| *added == channel) {
            self.channels.push((channel, C::NAME, C::prepare));
        }
        self
    }
}

impl<T, N> fmt::Debug for Selected<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.channels.iter().map(|(_, name, _)| *name).collect();
        f.debug_tuple("Selected").field(&names).finish()
    }
}

/// A notifiable that notification `T` can reach, for [`NotificationFake::assert_sent_to`]. Every
/// `N` for which `T` implements `Notification<N>` implements it.
pub trait NotifiedBy<T> {
    #[doc(hidden)]
    fn __routes(&self) -> Vec<sealed::Route>;
}

impl<T: Notification<N>, N> NotifiedBy<T> for N {
    fn __routes(&self) -> Vec<sealed::Route> {
        <T::Channels as sealed::Channels<T, N>>::routes(self)
    }
}

/// One or more notifiables: a reference to one, a slice or `Vec` of them, a `Vec` of
/// references, or an [`Authenticated`] user.
///
/// ```no_run
/// use laravel::auth::Authenticated;
/// use laravel::mail::{Address, Message};
/// use laravel::notifications::{self, Mail, Notification, ReceivesMail, ToMail};
///
/// # pub struct User { pub email: String, pub admin: bool }
/// # impl ReceivesMail for User {
/// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
/// # }
/// # struct Deployed;
/// # impl Notification<User> for Deployed { type Channels = Mail; }
/// # impl ToMail<User> for Deployed {
/// #     fn mail(&self, _: &User) -> laravel::Result<impl laravel::mail::Mailable> { Ok(Message::new()) }
/// # }
/// # async fn example(user: Authenticated<User>, team: Vec<User>) -> laravel::Result<()> {
/// notifications::to(&user).send(Deployed).await?;
/// notifications::to(&team).send(Deployed).await?;
/// notifications::to(&team[1..]).send(Deployed).await?;
/// notifications::to(team.iter().filter(|user| user.admin).collect::<Vec<_>>()).send(Deployed).await?;
/// # Ok(()) }
/// ```
pub trait Notifiables<'a, N> {
    /// The notifiables, in order.
    fn into_notifiables(self) -> Vec<&'a N>;
}

impl<'a, N> Notifiables<'a, N> for &'a N {
    fn into_notifiables(self) -> Vec<&'a N> {
        vec![self]
    }
}

impl<'a, N> Notifiables<'a, N> for &'a [N] {
    fn into_notifiables(self) -> Vec<&'a N> {
        self.iter().collect()
    }
}

impl<'a, N> Notifiables<'a, N> for &'a Vec<N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        self.iter().collect()
    }
}

impl<'a, N> Notifiables<'a, N> for Vec<&'a N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        self
    }
}

impl<'a, N> Notifiables<'a, N> for &'a Authenticated<N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        vec![&self.0]
    }
}

/// Start a notification to these notifiables, then `send` or `queue` it.
///
/// ```no_run
/// use laravel::mail::{Address, Message};
/// use laravel::notifications::{self, Mail, Notification, ReceivesMail, ToMail};
///
/// # pub struct User { pub email: String }
/// # impl ReceivesMail for User {
/// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
/// # }
/// # struct Deployed;
/// # impl Notification<User> for Deployed { type Channels = Mail; }
/// # impl ToMail<User> for Deployed {
/// #     fn mail(&self, _: &User) -> laravel::Result<impl laravel::mail::Mailable> { Ok(Message::new()) }
/// # }
/// # async fn example(team: Vec<User>) -> laravel::Result<()> {
/// notifications::to(&team).send(Deployed).await?;
/// # Ok(()) }
/// ```
pub fn to<'a, N: Sync>(notifiables: impl Notifiables<'a, N>) -> PendingNotification<'a, N> {
    PendingNotification {
        notifiables: notifiables.into_notifiables(),
    }
}

/// A notification's notifiables, waiting for a notification to send. Start one with [`to`].
#[must_use = "a notification is sent only by `send` or `queue`"]
pub struct PendingNotification<'a, N> {
    notifiables: Vec<&'a N>,
}

impl<'a, N: Sync> PendingNotification<'a, N> {
    /// Send the notification now, and wait for each provider to accept each message. Await the
    /// result.
    ///
    /// Awaiting picks each notifiable's channels and builds every message before it sends any,
    /// so a message that fails to build sends none. Email goes through the default mailer, and
    /// text messages through the default SMS sender, one after another. The send doesn't wait
    /// for a database transaction to commit. Dropping it unawaited sends nothing.
    #[track_caller]
    pub fn send<T: Notification<N>>(self, notification: T) -> PendingSend<'a, N, T> {
        PendingSend {
            notifiables: self.notifiables,
            notification,
            caller: Location::caller(),
        }
    }

    /// Send the notification from a queue worker, which retries each message when its provider
    /// fails. Await the result.
    ///
    /// ```no_run
    /// use laravel::mail::{Address, Message};
    /// use laravel::notifications::{self, Mail, Notification, ReceivesMail, ToMail};
    /// use laravel::time::ToSpan;
    ///
    /// # pub struct User { pub email: String }
    /// # impl ReceivesMail for User {
    /// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
    /// # }
    /// # struct Deployed;
    /// # impl Notification<User> for Deployed { type Channels = Mail; }
    /// # impl ToMail<User> for Deployed {
    /// #     fn mail(&self, _: &User) -> laravel::Result<impl laravel::mail::Mailable> { Ok(Message::new()) }
    /// # }
    /// # async fn example(team: Vec<User>) -> laravel::Result<()> {
    /// notifications::to(&team)
    ///     .queue(Deployed)
    ///     .delay(5.minutes())
    ///     .on_queue("notifications")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// Awaiting builds every message before it dispatches any, then queues one delivery job for
    /// each notifiable and channel, as [`mail::PendingMail::queue`](crate::mail::PendingMail::queue)
    /// and [`sms::PendingSms::queue`](crate::sms::PendingSms::queue) do. Each job waits for the
    /// current database transaction to commit.
    #[track_caller]
    pub fn queue<T: Notification<N>>(self, notification: T) -> PendingQueue<'a, N, T> {
        PendingQueue {
            notifiables: self.notifiables,
            notification,
            placement: Placement::default(),
            caller: Location::caller(),
        }
    }
}

impl<N> fmt::Debug for PendingNotification<'_, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingNotification")
            .field("notifiables", &self.notifiables.len())
            .finish()
    }
}

/// A notification on its way to its providers, sent when awaited. See
/// [`PendingNotification::send`].
#[must_use = "a notification is sent only when awaited"]
pub struct PendingSend<'a, N, T> {
    notifiables: Vec<&'a N>,
    notification: T,
    caller: &'static Location<'static>,
}

impl<'a, N: Sync, T: Notification<N> + 'a> IntoFuture for PendingSend<'a, N, T> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::notifications::send()", self.caller);
            let deliveries = prepare(&context, &self.notification, &self.notifiables)?;

            if let Some(recording) = Fakes::of(&context).active() {
                recording.record::<T>(with_routes::<N, T>(deliveries), false);
                return Ok(());
            }
            for message in deliveries.into_iter().flat_map(|(_, messages)| messages) {
                message.send(&context).await?;
            }

            Ok(())
        })
    }
}

impl<N, T> fmt::Debug for PendingSend<'_, N, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingSend")
            .field("notifiables", &self.notifiables.len())
            .field("notification", &type_name::<T>())
            .finish()
    }
}

/// A notification on its way to the queue, dispatched when awaited. See
/// [`PendingNotification::queue`].
#[must_use = "a notification is queued only when awaited"]
pub struct PendingQueue<'a, N, T> {
    notifiables: Vec<&'a N>,
    notification: T,
    placement: Placement,
    caller: &'static Location<'static>,
}

impl<N, T> PendingQueue<'_, N, T> {
    /// Dispatch the delivery jobs to this queue connection, rather than `MAIL_QUEUE_CONNECTION`,
    /// `SMS_QUEUE_CONNECTION`, and the default connection for package channels.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.placement.connection = Some(connection.into());
        self
    }

    /// Dispatch the delivery jobs to this queue, rather than `MAIL_QUEUE`, `SMS_QUEUE`, and the
    /// connection's default queue for package channels.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.placement.queue = Some(queue.into());
        self
    }

    /// Wait before sending: a span or duration, or a timestamp to wait until.
    pub fn delay(mut self, delay: impl Into<Moment>) -> Self {
        self.placement.delay = Some(delay.into());
        self
    }
}

impl<'a, N: Sync, T: Notification<N> + 'a> IntoFuture for PendingQueue<'a, N, T> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let context = Context::expect_for("laravel::notifications::queue()", self.caller);
            let deliveries = prepare(&context, &self.notification, &self.notifiables)?;

            if let Some(recording) = Fakes::of(&context).active() {
                for (_, messages) in &deliveries {
                    for message in messages {
                        message.queue_placement(&context, &self.placement)?;
                    }
                }
                let deliveries = with_routes::<N, T>(deliveries);
                let record = move || async move {
                    recording.record::<T>(deliveries, true);
                    Ok(())
                };
                return delivery::record(record).await;
            }
            for message in deliveries.into_iter().flat_map(|(_, messages)| messages) {
                message.queue(&context, &self.placement).await?;
            }

            Ok(())
        })
    }
}

impl<N, T> fmt::Debug for PendingQueue<'_, N, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingQueue")
            .field("notifiables", &self.notifiables.len())
            .field("notification", &type_name::<T>())
            .field("placement", &self.placement)
            .finish()
    }
}

/// Pick each notifiable's channels and build their messages, leaving out notifiables that
/// receive none...
fn prepare<'n, N, T: Notification<N>>(
    context: &Context,
    notification: &T,
    notifiables: &[&'n N],
) -> Result<Vec<(&'n N, Vec<sealed::Prepared>)>> {
    let mut deliveries = Vec::new();
    for notifiable in notifiables {
        let mut selected = Selected::new();
        notification.channels(notifiable, &mut selected);

        let mut messages = Vec::new();
        for (.., prepare) in selected.channels {
            messages.extend(prepare(notification, notifiable, context)?);
        }
        if !messages.is_empty() {
            deliveries.push((*notifiable, messages));
        }
    }

    Ok(deliveries)
}

/// Each notifiable's messages, with where each listed channel reaches the notifiable, for the fake.
fn with_routes<N, T: Notification<N>>(deliveries: Vec<(&N, Vec<sealed::Prepared>)>) -> Vec<sealed::Delivery> {
    deliveries
        .into_iter()
        .map(|(notifiable, messages)| sealed::Delivery {
            routes: <T::Channels as sealed::Channels<T, N>>::routes(notifiable),
            messages,
        })
        .collect()
}

/// What a channel does: `Mail` and `Sms` implement it directly, and package channels through
/// [`Channel`](super::Channel)...
mod sealed {
    use std::any::Any;
    use std::fmt;
    use std::marker::PhantomData;
    use std::sync::Arc;

    use futures_util::future::BoxFuture;

    use super::{Mail, Receives, ReceivesMail, ReceivesSms, Selected, Sms, ToChannel, ToMail, ToSms};
    use crate::Result;
    use crate::context::Context;
    use crate::queue::Placement;
    use crate::time::Moment;

    /// A message one channel built for one notifiable.
    #[derive(Debug)]
    pub enum Prepared {
        Mail(Box<crate::mail::Rendered>),
        Sms(crate::sms::Rendered),
        Channel(Box<dyn Outgoing>),
    }

    impl Prepared {
        pub(crate) async fn send(self, context: &Context) -> Result<()> {
            match self {
                Self::Mail(email) => email.send(context).await.map(drop),
                Self::Sms(sms) => sms.send(context).await.map(drop),
                Self::Channel(message) => message.send().await,
            }
        }

        pub(crate) async fn queue(self, context: &Context, placement: &Placement) -> Result<()> {
            match self {
                Self::Mail(email) => email.queue(context, placement).await,
                Self::Sms(sms) => sms.queue(context, placement).await,
                Self::Channel(message) => {
                    let (connection, queue) = placement.resolve(context.services(), None, None)?;
                    message.queue(connection, queue, placement.delay).await
                }
            }
        }

        /// The connection and queue the message's channel queues it on.
        pub(crate) fn queue_placement(&self, context: &Context, placement: &Placement) -> Result<(String, String)> {
            match self {
                Self::Mail(_) => crate::mail::queue_placement(context, placement),
                Self::Sms(_) => crate::sms::queue_placement(context, placement),
                Self::Channel(_) => placement.resolve(context.services(), None, None),
            }
        }
    }

    /// A package channel's message with its route, which hides the channel's types...
    pub trait Outgoing: fmt::Debug + Send {
        fn channel(&self) -> &'static str;

        fn send(self: Box<Self>) -> BoxFuture<'static, Result<()>>;

        fn queue(
            self: Box<Self>,
            connection: String,
            queue: String,
            delay: Option<Moment>,
        ) -> BoxFuture<'static, Result<()>>;

        /// The message, for the fake, with a summary that lists it in assertion failures.
        fn into_recorded(self: Box<Self>) -> (Arc<dyn Any + Send + Sync>, String);
    }

    struct Message<C: super::Channel> {
        route: C::Route,
        message: C::Message,
    }

    impl<C: super::Channel> fmt::Debug for Message<C> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_tuple("Message").field(&C::NAME).finish_non_exhaustive()
        }
    }

    impl<C: super::Channel> Outgoing for Message<C> {
        fn channel(&self) -> &'static str {
            C::NAME
        }

        fn send(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
            Box::pin(C::send(self.route, self.message))
        }

        fn queue(
            self: Box<Self>,
            connection: String,
            queue: String,
            delay: Option<Moment>,
        ) -> BoxFuture<'static, Result<()>> {
            Box::pin(async move {
                let job = super::__Deliver::<C> {
                    payload: crate::crypt::encrypt((&self.route, &self.message))?,
                    channel: PhantomData,
                };
                super::delivery::dispatch(job, connection, queue, delay).await
            })
        }

        fn into_recorded(self: Box<Self>) -> (Arc<dyn Any + Send + Sync>, String) {
            let summary = format!(
                "{} to {}: {}",
                C::NAME,
                serde_json::to_string(&self.route).unwrap_or_default(),
                serde_json::to_string(&self.message).unwrap_or_default(),
            );

            (Arc::new(self.message), summary)
        }
    }

    pub type Prepare<T, N> = fn(&T, &N, &Context) -> Result<Option<Prepared>>;

    /// Where one channel reaches a notifiable, which the fake uses to tell notifiables apart.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Route {
        Mail(Option<crate::mail::Address>),
        Sms(Option<crate::sms::PhoneNumber>),
        Channel(&'static str, serde_json::Value),
    }

    /// The messages built for one notifiable, with where each listed channel reaches it.
    #[derive(Debug)]
    pub struct Delivery {
        pub routes: Vec<Route>,
        pub messages: Vec<Prepared>,
    }

    pub trait Channel<T, N>: 'static {
        const NAME: &'static str;

        fn route(notifiable: &N) -> Route;

        /// Build the notifiable's message, or `None` when the notifiable can't receive the channel.
        fn prepare(notification: &T, notifiable: &N, context: &Context) -> Result<Option<Prepared>>;
    }

    impl<T: ToMail<N>, N: ReceivesMail> Channel<T, N> for Mail {
        const NAME: &'static str = "mail";

        fn route(notifiable: &N) -> Route {
            Route::Mail(notifiable.mail_address())
        }

        fn prepare(notification: &T, notifiable: &N, context: &Context) -> Result<Option<Prepared>> {
            let Some(address) = notifiable.mail_address() else {
                return Ok(None);
            };
            let mailable = notification.mail(notifiable)?;

            crate::mail::to(address)
                .render(context, mailable)
                .map(|email| Some(Prepared::Mail(Box::new(email))))
        }
    }

    impl<T: ToSms<N>, N: ReceivesSms> Channel<T, N> for Sms {
        const NAME: &'static str = "sms";

        fn route(notifiable: &N) -> Route {
            Route::Sms(notifiable.sms_number())
        }

        fn prepare(notification: &T, notifiable: &N, context: &Context) -> Result<Option<Prepared>> {
            let Some(number) = notifiable.sms_number() else {
                return Ok(None);
            };
            let message = notification.sms(notifiable)?;

            crate::sms::to(number)
                .render(context, message.into())
                .map(|sms| Some(Prepared::Sms(sms)))
        }
    }

    impl<C: super::Channel, T: ToChannel<C, N>, N: Receives<C>> Channel<T, N> for C {
        const NAME: &'static str = C::NAME;

        fn route(notifiable: &N) -> Route {
            let route = serde_json::to_value(<N as Receives<C>>::route(notifiable)).unwrap_or_default();

            Route::Channel(C::NAME, route)
        }

        fn prepare(notification: &T, notifiable: &N, _: &Context) -> Result<Option<Prepared>> {
            let Some(route) = <N as Receives<C>>::route(notifiable) else {
                return Ok(None);
            };
            let message = <T as ToChannel<C, N>>::message(notification, notifiable)?.into();

            Ok(Some(Prepared::Channel(Box::new(Message::<C> { route, message }))))
        }
    }

    pub trait Channels<T, N> {
        fn add_all(selected: &mut Selected<T, N>);

        fn routes(notifiable: &N) -> Vec<Route>;
    }

    impl<T, N> Channels<T, N> for Mail
    where
        Self: super::Delivers<T, N>,
    {
        fn add_all(selected: &mut Selected<T, N>) {
            selected.push::<Self>();
        }

        fn routes(notifiable: &N) -> Vec<Route> {
            vec![<Self as Channel<T, N>>::route(notifiable)]
        }
    }

    impl<T, N> Channels<T, N> for Sms
    where
        Self: super::Delivers<T, N>,
    {
        fn add_all(selected: &mut Selected<T, N>) {
            selected.push::<Self>();
        }

        fn routes(notifiable: &N) -> Vec<Route> {
            vec![<Self as Channel<T, N>>::route(notifiable)]
        }
    }

    impl<C: super::Channel, T, N> Channels<T, N> for C
    where
        Self: super::Delivers<T, N>,
    {
        fn add_all(selected: &mut Selected<T, N>) {
            selected.push::<Self>();
        }

        fn routes(notifiable: &N) -> Vec<Route> {
            vec![<Self as Channel<T, N>>::route(notifiable)]
        }
    }

    macro_rules! tuples {
        ($($channel:ident),+) => {
            impl<T, N, $($channel: super::Delivers<T, N>),+> Channels<T, N> for ($($channel,)+) {
                fn add_all(selected: &mut Selected<T, N>) {
                    $(selected.push::<$channel>();)+
                }

                fn routes(notifiable: &N) -> Vec<Route> {
                    vec![$(<$channel as Channel<T, N>>::route(notifiable)),+]
                }
            }
        };
    }

    tuples!(A);
    tuples!(A, B);
    tuples!(A, B, C);
    tuples!(A, B, C, D);
}

#[cfg(test)]
mod tests {
    use super::rejected;
    use crate::http::client;

    #[tokio::test]
    async fn only_permanent_provider_rejections_skip_retries() {
        crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .create()
            .scope(async || {
                for (status, permanent) in [
                    (400, true),
                    (404, true),
                    (422, true),
                    (409, false),
                    (429, false),
                    (503, false),
                ] {
                    let _http = client::fake().with("hooks.example.com/*", client::response().status(status));

                    let error = client::post("https://hooks.example.com/1")
                        .ensure_successful()
                        .await
                        .unwrap_err();

                    assert_eq!(rejected(&error.into()), permanent, "HTTP {status}");
                }
            })
            .await;
    }
}

# Notifications

- [Introduction](#introduction)
- [Writing notifications](#writing-notifications)
    - [Mail messages](#mail-messages)
    - [SMS messages](#sms-messages)
    - [The traits underneath](#the-traits-underneath)
- [Notifiables](#notifiables)
- [Choosing channels for each notifiable](#choosing-channels)
- [Package channels](#package-channels)
    - [Sending through a package channel](#sending-through-a-package-channel)
    - [Writing a channel](#writing-a-channel)
- [Sending notifications](#sending-notifications)
    - [Queueing notifications](#queueing-notifications)
- [Testing](#testing)
- [Current scope](#current-scope)

<a name="introduction"></a>
## Introduction

A notification tells your users that something happened, such as an invoice that was paid. It can reach each user by email, by text message, or through a [channel that a package adds](#package-channels), such as Slack:

```rust
use laravel::notifications;

notifications::to(&team.members).send(InvoicePaid { invoice }).await?;
```

Each member gets messages of their own, built for them and addressed to them. Email goes through [mail](mail.md) and text messages through [SMS](sms.md), with the same configuration and queues.

<a name="writing-notifications"></a>
## Writing notifications

A notification is a struct with `#[notification]` on the `impl` that holds its messages. A `mail` method sends email, an `sms` method sends a text message, and a notification can have both:

```rust
use laravel::mail::Mailable;
use laravel::notification;

pub struct InvoicePaid {
    pub invoice: Invoice,
}

#[notification]
impl InvoicePaid {
    fn mail(&self, user: &User) -> laravel::Result<impl Mailable> {
        Ok(InvoicePaidEmail { name: user.name.clone(), invoice_id: self.invoice.id })
    }

    fn sms(&self, _user: &User) -> laravel::Result<String> {
        Ok(format!("Invoice #{} is paid. Thanks!", self.invoice.id))
    }
}
```

The type of the second argument, `&User`, is the notifiable the notification goes to. Every method in the `impl` takes the same notifiable. To notify teams too, write a second `#[notification]` impl whose methods take `&Team`.

`mail` and `sms` run once for each notifiable, in the code that sends the notification. URLs, configuration, and [context values](context.md) come from that code. An error from either one fails the send. Neither can be `async`.

<a name="mail-messages"></a>
### Mail messages

`mail` returns the [mailable](mail.md#writing-mailables) that one notifiable receives. It can be a derived mailable, one that [builds its message itself](mail.md#building-the-message-yourself), or a `Message`:

```rust
#[derive(Mailable)]
#[mail(subject = "Invoice #{invoice_id} is paid")]
pub struct InvoicePaidEmail {
    pub name: String,
    pub invoice_id: u64,
}
```

Laravel Omega adds the notifiable's address to the email's recipients, alongside any recipients the mailable sets.

<a name="sms-messages"></a>
### SMS messages

`sms` returns the text as a `String` or a `&str`. To send from another number, return an `sms::Message` instead:

```rust
use laravel::sms;

fn sms(&self, _user: &User) -> laravel::Result<sms::Message> {
    Ok(sms::Message::new("Your invoice is paid.").from("+15555550199"))
}
```

The message goes to the notifiable's number, from `SMS_FROM` unless the message sets `from`.

<a name="the-traits-underneath"></a>
### The traits underneath

`#[notification]` writes three trait impls for you: `Notification<User>`, whose `Channels` lists `Mail`, `Sms`, or both, and `ToMail<User>` and `ToSms<User>` for the methods. You can write them yourself instead, such as in generic code:

```rust
use laravel::notifications::{Mail, Notification, ToMail};

impl Notification<User> for InvoicePaid {
    type Channels = Mail;
}

impl ToMail<User> for InvoicePaid {
    fn mail(&self, user: &User) -> laravel::Result<impl Mailable> { .. }
}
```

A hand-written `ToSms::sms` returns `laravel::Result<impl Into<sms::Message>>`, so it can return the text or an `sms::Message`, as the `#[notification]` method can. If `Channels` lists a channel without its trait, the `impl` fails to compile.

<a name="notifiables"></a>
## Notifiables

A notifiable is a type that receives notifications, such as `User`. Implement `ReceivesMail` and `ReceivesSms` to give its address and number:

```rust
use laravel::mail::Address;
use laravel::notifications::{ReceivesMail, ReceivesSms};
use laravel::sms::PhoneNumber;

impl ReceivesMail for User {
    fn mail_address(&self) -> Option<Address> {
        Some(Address::new(&self.email).with_name(&self.name))
    }
}

impl ReceivesSms for User {
    fn sms_number(&self) -> Option<PhoneNumber> {
        self.phone.as_deref().map(PhoneNumber::new)
    }
}
```

A notifiable needs the trait for each channel its notifications list. Sending an SMS notification to a type without `ReceivesSms` fails to compile.

When `mail_address` or `sms_number` returns `None`, the notifiable doesn't receive that channel, and the send skips it without an error. Use `None` for a user who signed up without a phone number.

<a name="choosing-channels"></a>
## Choosing channels for each notifiable

By default, every notifiable receives every channel the notification has. To decide for each notifiable, add a `channels` method and add the channels it receives:

```rust
use laravel::notifications::{Mail, Selected, Sms};

#[notification]
impl InvoicePaid {
    // `mail` and `sms` as before...

    fn channels(&self, user: &User, channels: &mut Selected<Self, User>) {
        channels.add(Mail);

        if user.sms_alerts && self.invoice.amount >= 10_000 {
            channels.add(Sms);
        }
    }
}
```

`add` accepts only a channel that the notification and the notifiable both support. Laravel Omega then drops channels whose address or number is `None`.

`channels` runs once for each notifiable, before any message is built. It can't wait or fail, so it can't query the database. Load preferences before you send, such as with the users themselves:

```rust
let members = users.with_notification_preferences(team.id).await?;

notifications::to(&members).send(InvoicePaid { invoice }).await?;
```

One query loads every member's preferences, however many members the team has.

<a name="package-channels"></a>
## Package channels

Packages can add notification channels, such as Slack or Discord. As with `Mail` and `Sms`, the compiler checks that the notification builds the channel's message and that the notifiable has somewhere to receive it.

<a name="sending-through-a-package-channel"></a>
### Sending through a package channel

To send through a package channel, mark a method in your `#[notification]` impl with `#[via(..)]` and the channel's type. The method can have any name, and it returns the channel's message or anything that converts into it:

```rust
use slack_notifications::{Slack, SlackMessage};

#[notification]
impl InvoicePaid {
    fn mail(&self, user: &User) -> laravel::Result<impl Mailable> {
        Ok(InvoicePaidEmail { name: user.name.clone(), invoice_id: self.invoice.id })
    }

    #[via(Slack)]
    fn slack(&self, _user: &User) -> laravel::Result<SlackMessage> {
        Ok(SlackMessage::new(format!("Invoice #{} is paid.", self.invoice.id)))
    }
}
```

The notifiable implements `Receives<Slack>`. Its `route` method returns where the notifiable receives the channel, such as a webhook URL. The package decides the route's type:

```rust
use laravel::notifications::Receives;

impl Receives<Slack> for User {
    fn route(&self) -> Option<String> {
        self.slack_webhook_url.clone()
    }
}
```

A notifiable implements `Receives` once for each package channel it receives, so `User` can implement `Receives<Slack>` and `Receives<Discord>` side by side. When `route` returns `None`, the send skips the channel for that notifiable, as it does for an address or a number.

A `channels` method adds package channels like any other, as in `channels.add(Slack)`. Sending and queueing work the same way too. Each queued message gets its own delivery job on the default queue connection and queue, unless you call `on_connection` or `on_queue`.

Outside `#[notification]`, implement `ToChannel<Slack, User>` and list `Slack` in `Notification::Channels`. Its `message` method returns anything that converts into the channel's message:

```rust
use laravel::notifications::ToChannel;

impl ToChannel<Slack, User> for InvoicePaid {
    fn message(&self, _user: &User) -> laravel::Result<impl Into<SlackMessage>> {
        Ok(SlackMessage::new(format!("Invoice #{} is paid.", self.invoice.id)))
    }
}
```

A `#[via]` method becomes this trait's `message` method, so call it through the trait rather than by its own name.

<a name="writing-a-channel"></a>
### Writing a channel

A channel is a unit struct with `#[notifications::channel]` on its `impl`. The `impl` holds an async `send` function that takes a route and a message, and returns once the message is sent:

```rust
use laravel::http::client;
use laravel::notifications;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
pub struct Slack;

#[derive(Serialize, Deserialize)]
pub struct SlackMessage {
    pub text: String,
}

impl SlackMessage {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }
}

#[notifications::channel(name = "slack")]
impl Slack {
    async fn send(webhook_url: String, message: SlackMessage) -> laravel::Result<()> {
        client::post(webhook_url).json(&message).ensure_successful().await?;

        Ok(())
    }
}
```

`send`'s argument types become the channel's route and message types. Here, a notifiable gives a `String` webhook URL, and each notification builds a `SlackMessage`. Both types implement `Serialize` and `Deserialize`, because a queued delivery job stores them, encrypted with the application key.

`send` runs in the application's context, both in the code that sends the notification and in the queue worker. It can read configuration and resolve services, such as a [config section](configuration.md#your-own-config-sections) that holds an API token.

The queue stores the channel's delivery jobs under the channel's name. Give the name with `name = ".."`, or let it default to the type's path. Choose a name that stays the same when you move the type. Renaming the channel orphans its deliveries already in the queue. The application fails to boot when two channels or jobs share a name.

A delivery job allows three attempts, ten seconds and then a minute apart. When `send` fails with an [HTTP client](http-client.md) error whose response is a 4xx other than 408, 409, or 429, the job fails at once, because a retry would get the same response.

<a name="sending-notifications"></a>
## Sending notifications

`notifications::to` takes the notifiables, and `send` sends the notification to each of them:

```rust
use laravel::notifications;

notifications::to(&user).send(InvoicePaid { invoice }).await?;
```

`to` accepts a reference to one notifiable, a slice or `Vec` of them, a `Vec` of references, or an [`Authenticated`](authentication.md#retrieving-the-logged-in-user) user:

```rust
notifications::to(&team.members).send(InvoicePaid { invoice: invoice.clone() }).await?;

let admins: Vec<&User> = team.members.iter().filter(|member| member.admin).collect();
notifications::to(admins).send(InvoicePaid { invoice }).await?;
```

A notification can also borrow its data, as in `InvoicePaid<'a> { invoice: &'a Invoice }`. Sending builds every message before it returns, so the borrow ends when the `await` does.

Awaiting `send` picks each notifiable's channels and builds every message before it sends any. If one message fails to build, the send returns the error and sends nothing. A text message to an invalid number counts as a message that fails to build. Email then goes through the default mailer, and text messages through the default SMS sender, one after another. If a provider rejects a message, the send stops and returns the error. The messages before it are already sent.

<a name="queueing-notifications"></a>
### Queueing notifications

`queue` sends the messages from a [queue worker](queues.md#running-the-worker), which retries each one when its provider fails. Before you await it, you can delay the messages and choose where their jobs go:

```rust
use laravel::time::ToSpan;

notifications::to(&team.members)
    .queue(InvoicePaid { invoice })
    .delay(5.minutes())
    .on_queue("notifications")
    .await?;
```

`queue` builds every message in the code that sends it, then dispatches one delivery job for each notifiable and channel, as [queued mail](mail.md#queueing-mail) and [queued SMS](sms.md#queueing-messages) do. A failed text message retries only that text message, never the email. Without `on_connection` and `on_queue`, email jobs use `MAIL_QUEUE_CONNECTION` and `MAIL_QUEUE`, and text message jobs use `SMS_QUEUE_CONNECTION` and `SMS_QUEUE`. Inside a database transaction, the jobs wait for the commit, and a rollback discards them.

<a name="testing"></a>
## Testing

`notifications::fake()` records notifications instead of sending them:

```rust
use laravel::notifications;

let notifications = notifications::fake();

app.post("/invoices/42/pay").await.assert_ok();

notifications.assert_sent_to::<InvoicePaid>(&taylor);
notifications.assert_sent_to_where::<InvoicePaid>(&james, |sent| sent.sms().is_none());
notifications.assert_not_sent_to::<InvoicePaid>(&guest);
```

The fake recognizes each notifiable by the address, number, and routes it returns for the notification's channels. Two notifiables that return the same ones count as one.

The fake records one `SentNotification` for each notifiable that received at least one channel, and passes it to predicates. `mail()` returns the rendered `Email` and `sms()` the checked `Sms`, so your assertions cover channel choices and templates together. A template error or an invalid number fails the test as it would fail a real send. `message::<Slack>()` returns a package channel's message:

```rust
notifications.assert_sent_to_where::<InvoicePaid>(&taylor, |sent| {
    sent.message::<Slack>().is_some_and(|message| message.text.contains("#42"))
});
```

The fake doesn't call a package channel's `send`.

| Method | Asserts or returns |
| --- | --- |
| `assert_sent::<T>()` | A notification of type `T` was sent or queued at least once |
| `assert_sent_to::<T>(&notifiable)` | A notification of type `T` was sent or queued to this notifiable |
| `assert_sent_to_where::<T>(&notifiable, predicate)` | A notification of type `T` to this notifiable matches the predicate |
| `assert_not_sent_to::<T>(&notifiable)` | No notification of type `T` was sent or queued to this notifiable |
| `assert_sent_where::<T>(predicate)` | A notification of type `T`, for one notifiable, matches the predicate |
| `assert_sent_times::<T>(count)` | Notifications of type `T` reached exactly `count` notifiables |
| `assert_not_sent::<T>()` | No notification of type `T` was sent or queued |
| `assert_nothing_sent()` | No notification was sent or queued |
| `sent::<T>()` | Each `SentNotification` of type `T`, in order |

`SentNotification::queued()` tells queued notifications from sent ones. The fake records queued notifications when the current transaction commits.

While the notification fake is active, notifications don't reach the [mail fake](mail.md#testing) or the [SMS fake](sms.md#testing). Without it, those fakes record each notification's messages like any other email or text message. Keep the handle alive while you exercise the application. Dropping it restores the enclosing fake.

<a name="current-scope"></a>
## Current scope

Notifications send email, text messages, and messages on package channels. There are no database or broadcast channels. Notifications always use the default mailer and the default SMS sender.

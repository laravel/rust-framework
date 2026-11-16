use laravel::Application;
use laravel::auth::Authenticated;
use laravel::config::Env;
use laravel::config::mail::Resend;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::client;
use laravel::mail::{self, Address, Mailable};
use laravel::notification;
use laravel::notification::{
    Mail, Notification, Receives, ReceivesMail, ReceivesSms, Selected, Sms, ToChannel, ToMail, ToSms,
};
use laravel::sms::{self, PhoneNumber};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::support::TempDir;

struct User {
    name: String,
    email: Option<String>,
    phone: Option<String>,
    sms_alerts: bool,
    webhook: Option<String>,
}

impl User {
    fn new(name: &str, email: Option<&str>, phone: Option<&str>) -> Self {
        Self {
            name: name.into(),
            email: email.map(Into::into),
            phone: phone.map(Into::into),
            sms_alerts: true,
            webhook: None,
        }
    }

    fn with_webhook(mut self, webhook: &str) -> Self {
        self.webhook = Some(webhook.into());
        self
    }
}

impl ReceivesMail for User {
    fn mail_address(&self) -> Option<Address> {
        Some(Address::new(self.email.as_ref()?).with_name(&self.name))
    }
}

impl ReceivesSms for User {
    fn sms_number(&self) -> Option<PhoneNumber> {
        self.phone.as_deref().map(PhoneNumber::new)
    }
}

impl Receives<Webhook> for User {
    fn route(&self) -> Option<String> {
        self.webhook.clone()
    }
}

// A channel as a package would write it: posts the message's JSON to the notifiable's URL. It
// shares the built-in mail channel's name, so notifications that pick both must still send both...
#[derive(Clone, Copy)]
struct Webhook;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct WebhookMessage {
    text: String,
}

impl From<String> for WebhookMessage {
    fn from(text: String) -> Self {
        Self { text }
    }
}

#[notification::channel(name = "mail")]
impl Webhook {
    async fn send(url: String, message: WebhookMessage) -> laravel::Result<()> {
        client::post(url).json(&message).ensure_successful().await?;

        Ok(())
    }
}

// Sends the webhook to everyone who has one, and email only to admins, which is decided at runtime...
struct ServerDown {
    host: &'static str,
}

#[notification]
impl ServerDown {
    #[via(Webhook)]
    fn webhook(&self, user: &User) -> laravel::Result<String> {
        Ok(format!("{}, {} is down.", user.name, self.host))
    }

    fn mail(&self, _: &User) -> laravel::Result<impl Mailable> {
        Ok(mail::Message::new()
            .subject(format!("{} is down", self.host))
            .text("Down."))
    }

    fn channels(&self, user: &User, channels: &mut Selected<Self, User>) {
        channels.add(Webhook);

        if user.name == "Taylor" {
            channels.add(Mail);
        }
    }
}

// Implements the traits by hand, which `#[via]` generates...
struct Pinged;

impl Notification<User> for Pinged {
    type Channels = Webhook;
}

impl ToChannel<Webhook, User> for Pinged {
    fn message(&self, _: &User) -> laravel::Result<impl Into<WebhookMessage>> {
        Ok(String::from("Ping"))
    }
}

#[derive(Mailable)]
#[mail(subject = "Invoice #{invoice_id} is paid")]
struct InvoicePaidEmail {
    name: String,
    invoice_id: u64,
}

struct InvoicePaid {
    invoice_id: u64,
    amount: u64,
}

#[notification]
impl InvoicePaid {
    fn mail(&self, user: &User) -> impl Mailable {
        InvoicePaidEmail {
            name: user.name.clone(),
            invoice_id: self.invoice_id,
        }
    }

    fn sms(&self, user: &User) -> String {
        format!("{}, invoice #{} is paid.", user.name, self.invoice_id)
    }

    fn channels(&self, user: &User, channels: &mut Selected<Self, User>) {
        channels.add(Mail);

        if user.sms_alerts && self.amount >= 10_000 {
            channels.add(Sms);
        }
    }
}

// Lists both channels without overriding `channels`, so every user gets both...
struct Deployed;

impl Notification<User> for Deployed {
    type Channels = (Mail, Sms);
}

impl ToMail<User> for Deployed {
    fn mail(&self, _: &User) -> laravel::Result<impl Mailable> {
        Ok(mail::Message::new().subject("Deployed").text("Deployed."))
    }
}

impl ToSms<User> for Deployed {
    fn sms(&self, _: &User) -> laravel::Result<impl Into<sms::Message>> {
        Ok(sms::Message::new("Deployed."))
    }
}

// Renders a view that does not exist for the named user, so only that user's email fails...
struct BrokenFor(&'static str);

impl Notification<User> for BrokenFor {
    type Channels = (Mail, Sms);
}

impl ToMail<User> for BrokenFor {
    fn mail(&self, user: &User) -> laravel::Result<impl Mailable> {
        Ok(if user.name == self.0 {
            mail::Message::new().html(laravel::view::view("mail.missing", laravel::view::data! {}))
        } else {
            mail::Message::new().subject("Hi").text("Hi")
        })
    }
}

impl ToSms<User> for BrokenFor {
    fn sms(&self, _: &User) -> laravel::Result<impl Into<sms::Message>> {
        Ok(sms::Message::new("Hi"))
    }
}

fn app(root: &TempDir) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("SMS_SENDER", "telnyx"),
            ("SMS_FROM", "+15555550100"),
            ("TELNYX_KEY", "KEY_TEST"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.mail.add_mailer("resend", Resend::new("re_test"));
            config.mail.default = "resend".into();
            config.mail.queue = Some("mail".into());
            config.sms.queue = Some("sms".into());
        })
        .create()
}

fn views() -> TempDir {
    TempDir::with_files(
        "notification-views",
        &[(
            "resources/views/mail/invoice-paid-email.html",
            "<p>Thanks, {{ name }}. Invoice #{{ invoice_id }} is paid.</p>",
        )],
    )
}

#[tokio::test]
async fn each_notifiable_receives_the_channels_its_notification_picks() {
    let root = views();
    app(&root)
        .scope(async || {
            let notifications = notification::fake();
            let mut opted_out = User::new("James", Some("james@laravel.com"), Some("+15555550124"));
            opted_out.sms_alerts = false;
            let team = vec![
                User::new("Taylor", Some("taylor@laravel.com"), Some("+1 (555) 555-0123")),
                opted_out,
                User::new("Phone Only", None, Some("+15555550125")),
                User::new("Nobody", None, None),
            ];

            notification::to(&team)
                .send(InvoicePaid {
                    invoice_id: 42,
                    amount: 25_000,
                })
                .await
                .unwrap();
            notification::to(&team[0])
                .send(InvoicePaid {
                    invoice_id: 43,
                    amount: 10,
                })
                .await
                .unwrap();

            let sent: Vec<(Option<String>, Option<String>)> = notifications
                .sent::<InvoicePaid>()
                .iter()
                .map(|sent| {
                    let mail = sent
                        .mail()
                        .map(|email| format!("{} {}", email.to()[0], email.html().unwrap()));
                    let sms = sent.sms().map(|sms| format!("{} {}", sms.to(), sms.text()));
                    (mail, sms)
                })
                .collect();
            assert_eq!(
                sent,
                [
                    (
                        Some("Taylor <taylor@laravel.com> <p>Thanks, Taylor. Invoice #42 is paid.</p>".into()),
                        Some("+15555550123 Taylor, invoice #42 is paid.".into()),
                    ),
                    (
                        Some("James <james@laravel.com> <p>Thanks, James. Invoice #42 is paid.</p>".into()),
                        None,
                    ),
                    (None, Some("+15555550125 Phone Only, invoice #42 is paid.".into())),
                    (
                        Some("Taylor <taylor@laravel.com> <p>Thanks, Taylor. Invoice #43 is paid.</p>".into()),
                        None,
                    ),
                ]
            );
            assert!(notifications.sent::<InvoicePaid>().iter().all(|sent| !sent.queued()));
            notifications
                .assert_sent_to_where::<InvoicePaid>(&team[1], |sent| sent.mail().is_some() && sent.sms().is_none())
                .assert_sent_to_where::<InvoicePaid>(&team[0], |sent| {
                    sent.sms().is_some_and(|sms| sms.text().contains("#42"))
                })
                .assert_not_sent_to::<InvoicePaid>(&team[3]);
            notifications.assert_not_sent::<Deployed>();

            let invoices: Vec<(u64, Option<u64>)> = notifications
                .sent::<InvoicePaid>()
                .iter()
                .map(|sent| {
                    let email = sent.mailable::<InvoicePaidEmail>();
                    (sent.notification().invoice_id, email.map(|email| email.invoice_id))
                })
                .collect();
            assert_eq!(invoices, [(42, Some(42)), (42, Some(42)), (42, None), (43, Some(43))]);
            notifications.assert_sent_to_where::<InvoicePaid>(&team[0], |sent| {
                sent.notification().invoice_id == 43 && sent.sms().is_none()
            });
            assert!(
                notifications.sent::<InvoicePaid>()[0]
                    .mailable::<mail::Message>()
                    .is_none()
            );
        })
        .await;
}

#[tokio::test]
async fn sent_notifications_reach_each_provider_once_per_channel() {
    let root = views();
    app(&root)
        .scope(async || {
            let http = client::fake()
                .with(
                    "api.resend.com/emails",
                    client::response().json(json!({ "id": "re_1" })),
                )
                .with(
                    "api.telnyx.com/v2/messages",
                    client::response().json(json!({ "data": { "id": "msg_1" } })),
                );
            let user = Authenticated(User::new("Taylor", Some("taylor@laravel.com"), Some("+15555550123")));

            notification::to(&user).send(Deployed).await.unwrap();

            let urls: Vec<String> = http.sent().iter().map(|request| request.url().to_string()).collect();
            assert_eq!(
                urls,
                ["https://api.resend.com/emails", "https://api.telnyx.com/v2/messages"]
            );
        })
        .await;
}

#[tokio::test]
async fn queued_notifications_queue_one_job_for_each_notifiable_and_channel() {
    let root = views();
    app(&root)
        .scope(async || {
            let mail = mail::fake();
            let sms = sms::fake();
            let taylor = User::new("Taylor", Some("taylor@laravel.com"), Some("+15555550123"));
            let james = User::new("James", Some("james@laravel.com"), None);

            notification::to(vec![&taylor, &james]).queue(Deployed).await.unwrap();
            notification::to(&taylor)
                .queue(Deployed)
                .on_connection("sync")
                .on_queue("notifications")
                .delay(5.minutes())
                .await
                .unwrap();

            let emails = mail.queued::<mail::Message>();
            assert_eq!(emails.len(), 3);
            assert!(emails[0].has_to("taylor@laravel.com") && !emails[0].has_to("james@laravel.com"));
            assert!(emails[1].has_to("james@laravel.com"));
            assert_eq!((emails[0].connection(), emails[0].queue()), ("database", "mail"));
            assert_eq!((emails[2].connection(), emails[2].queue()), ("sync", "notifications"));
            assert_eq!(emails[2].delay(), 5.minutes());
            let texts = sms.queued();
            assert_eq!(texts.len(), 2);
            assert_eq!((texts[0].to().as_str(), texts[0].queue()), ("+15555550123", "sms"));
            assert_eq!(
                (texts[1].queue(), texts[1].delay()),
                ("notifications", 5.minutes().into())
            );
            mail.assert_sent_times::<mail::Message>(0);
            sms.assert_sent_times(0);
        })
        .await;
}

#[tokio::test]
async fn a_message_that_fails_to_build_sends_and_queues_none() {
    let root = views();
    app(&root)
        .scope(async || {
            let mail = mail::fake();
            let sms = sms::fake();
            let team = [
                User::new("Taylor", Some("taylor@laravel.com"), Some("+15555550123")),
                User::new("James", Some("james@laravel.com"), Some("+15555550124")),
                User::new("Bad Number", None, Some("555-0125")),
            ];

            let sent = notification::to(&team[..2]).send(BrokenFor("James")).await;
            let queued = notification::to(&team[..2]).queue(BrokenFor("James")).await;
            let invalid = notification::to(&team[..]).send(BrokenFor("nobody")).await;

            assert!(sent.unwrap_err().to_string().contains("mail.missing"));
            assert!(queued.unwrap_err().to_string().contains("mail.missing"));
            assert!(invalid.unwrap_err().to_string().contains("must be in E.164 form"));
            mail.assert_nothing_sent();
            sms.assert_nothing_sent();
        })
        .await;
}

#[tokio::test]
async fn the_notification_fake_records_queued_notifications_instead_of_the_mail_fake() {
    let root = views();
    app(&root)
        .scope(async || {
            let mail = mail::fake();
            let notifications = notification::fake();
            let user = User::new("Taylor", Some("taylor@laravel.com"), None);

            notification::to(&user).queue(Deployed).await.unwrap();
            notification::to(&user)
                .queue(InvoicePaid {
                    invoice_id: 44,
                    amount: 10,
                })
                .await
                .unwrap();

            notifications.assert_sent_to_where::<InvoicePaid>(&user, |sent| {
                sent.queued() && sent.notification().invoice_id == 44
            });
            notifications
                .assert_sent_times::<Deployed>(1)
                .assert_sent_where::<Deployed>(|sent| sent.queued() && sent.mail().is_some() && sent.sms().is_none());
            mail.assert_nothing_sent();
            drop(notifications);

            notification::to(&user).queue(Deployed).await.unwrap();
            mail.assert_queued_times::<mail::Message>(1);
        })
        .await;
}

#[tokio::test]
async fn the_notification_fake_rejects_a_queue_connection_that_queueing_rejects() {
    let root = views();
    app(&root)
        .scope(async || {
            let user = User::new("Taylor", Some("taylor@laravel.com"), None);
            let unfaked = notification::to(&user).queue(Deployed).on_connection("missing").await;
            let notifications = notification::fake();

            let faked = notification::to(&user).queue(Deployed).on_connection("missing").await;

            assert!(unfaked.is_err(), "queueing accepted an unknown connection");
            assert_eq!(
                faked.map_err(|error| error.to_string()),
                unfaked.map_err(|error| error.to_string())
            );
            notifications.assert_nothing_sent();
        })
        .await;
}

#[tokio::test]
async fn package_channels_send_to_each_notifiable_route() {
    let root = views();
    app(&root)
        .scope(async || {
            let http = client::fake().with("hooks.example.com/*", client::response()).with(
                "api.resend.com/emails",
                client::response().json(json!({ "id": "re_1" })),
            );
            let team = [
                User::new("Taylor", Some("taylor@laravel.com"), None).with_webhook("https://hooks.example.com/taylor"),
                User::new("James", Some("james@laravel.com"), None).with_webhook("https://hooks.example.com/james"),
                User::new("No Hook", Some("nohook@laravel.com"), None),
            ];

            notification::to(&team[..])
                .send(ServerDown { host: "forge" })
                .await
                .unwrap();
            notification::to(&team[1])
                .queue(Pinged)
                .on_connection("sync")
                .await
                .unwrap();

            let sent: Vec<(String, serde_json::Value)> = http
                .sent()
                .iter()
                .map(|request| (request.url().to_string(), request.json().unwrap_or_default()))
                .collect();
            let hook = |url: &str, text: &str| (format!("https://hooks.example.com/{url}"), json!({ "text": text }));
            assert_eq!(sent.len(), 4, "{sent:?}");
            assert_eq!(sent[0], hook("taylor", "Taylor, forge is down."));
            assert_eq!(sent[1].0, "https://api.resend.com/emails");
            assert_eq!(sent[2], hook("james", "James, forge is down."));
            assert_eq!(sent[3], hook("james", "Ping"));
        })
        .await;
}

#[tokio::test]
async fn package_channel_failures_fail_the_send() {
    let root = views();
    app(&root)
        .scope(async || {
            let _http = client::fake().with("hooks.example.com/*", client::response().status(500));
            let user = User::new("James", None, None).with_webhook("https://hooks.example.com/james");

            let error = notification::to(&user).send(Pinged).await.unwrap_err();

            assert!(error.to_string().contains("500"), "{error}");
        })
        .await;
}

#[tokio::test]
async fn the_notification_fake_records_package_channel_messages_by_route() {
    let root = views();
    app(&root)
        .scope(async || {
            let notifications = notification::fake();
            let taylor =
                User::new("Taylor", Some("taylor@laravel.com"), None).with_webhook("https://hooks.example.com/taylor");
            let other_hook =
                User::new("Taylor", Some("taylor@laravel.com"), None).with_webhook("https://hooks.example.com/other");
            let james = User::new("James", None, None).with_webhook("https://hooks.example.com/james");

            notification::to(vec![&taylor, &james])
                .queue(ServerDown { host: "forge" })
                .await
                .unwrap();

            notifications
                .assert_sent_to_where::<ServerDown>(&taylor, |sent| {
                    sent.queued()
                        && sent.mail().is_some()
                        && sent.message::<Webhook>()
                            == Some(&WebhookMessage {
                                text: "Taylor, forge is down.".into(),
                            })
                })
                .assert_sent_to_where::<ServerDown>(&james, |sent| sent.mail().is_none())
                .assert_not_sent_to::<ServerDown>(&other_hook);
        })
        .await;
}

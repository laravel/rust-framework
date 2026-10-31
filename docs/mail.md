# Mail

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Mailers](#mailers)
    - [SMTP](#smtp)
    - [Resend](#resend)
    - [Amazon SES](#amazon-ses)
    - [Failing over](#failing-over)
- [Writing mailables](#writing-mailables)
    - [Building the message yourself](#building-the-message-yourself)
    - [Message fields](#message-fields)
    - [Mail views](#mail-views)
    - [Mail components](#mail-components)
    - [Plain text versions](#plain-text-versions)
    - [Customizing the layout](#customizing-the-layout)
    - [Customizing the components](#customizing-the-components)
- [Sending mail](#sending-mail)
    - [Recipients](#recipients)
    - [Queueing mail](#queueing-mail)
    - [Sending in the background](#sending-in-the-background)
    - [Choosing a mailer](#choosing-a-mailer)
- [Attachments](#attachments)
    - [Inline images](#inline-images)
- [Transport options](#transport-options)
- [Previewing mail](#previewing-mail)
- [Testing](#testing)
- [Tracing and logging](#tracing-and-logging)
- [Writing a transport](#writing-a-transport)
- [Current scope](#current-scope)

<a name="introduction"></a>
## Introduction

Sending an order confirmation or a password reset link should take a few lines, and with `laravel::mail` it does. It sends email through an SMTP server, Resend, Amazon SES, or a transport of your own. You describe each email as a mailable, a struct that builds a message, and send it to recipients:

```rust
use laravel::mail;

mail::to(&user).send(OrderShipped { order }).await?;
```

An email's body is a [view](views.md).

<a name="configuration"></a>
## Configuration

`config.mail` names the default mailer, the default sender, and the mailers themselves:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `MAIL_MAILER` | `log` |
| `from` | `MAIL_FROM_ADDRESS`, `MAIL_FROM_NAME` | `hello@example.com`, named after `APP_NAME` |
| `queue_connection` | `MAIL_QUEUE_CONNECTION` | The default queue connection |
| `queue` | `MAIL_QUEUE` | The connection's default queue |
| `logo` | `MAIL_LOGO_URL` | None, so the [mail header](#mail-views) shows `APP_NAME` |
| `mailers["smtp"]` | `MAIL_HOST`, `MAIL_PORT`, `MAIL_SCHEME`, `MAIL_USERNAME`, `MAIL_PASSWORD`, `MAIL_EHLO_DOMAIN` | `127.0.0.1` on port `2525`, without authentication |
| `mailers["resend"]` | `RESEND_KEY` | No key |
| `mailers["ses"]` | `AWS_DEFAULT_REGION`, `AWS_ENDPOINT_URL_SESV2`, `SES_CONFIGURATION_SET`, and the AWS credentials | The AWS SDK's region and credentials |

The skeleton defines its mailers in `src/config/mail.rs`, where you can add your own:

```rust
use laravel::config::Env;
use laravel::config::mail::{Mail, MailerConfig, Resend, Ses, Smtp};

pub fn config(env: &Env) -> Mail {
    let mut mail = Mail::from_env(env);

    mail.add_mailer("smtp", Smtp::from_env(env));
    mail.add_mailer("resend", Resend::from_env(env));
    mail.add_mailer("ses", Ses::from_env(env));
    mail.add_mailer("log", MailerConfig::Log);
    mail.add_mailer("failover", MailerConfig::failover(["resend", "ses"]));

    mail
}
```

`add_mailer` replaces any mailer with the same name. Several mailers can use one transport with different settings, such as two Resend mailers with different API keys.

> [!NOTE]
> The default mailer must exist when the application boots, and so must every mailer that a failover mailer names. A missing Resend key fails when you send, not at startup.

<a name="mailers"></a>
### Mailers

| Transport | Sends email |
| --- | --- |
| `smtp` | Through an [SMTP server](#smtp). |
| `resend` | Through [Resend's API](#resend). |
| `ses` | Through [Amazon SES](#amazon-ses). Needs the `ses` feature. |
| `log` | Nowhere. It writes each email to the log. |
| `failover` | Through the first of several other mailers that works. See [Failing over](#failing-over). |

The `log` mailer is the default. It logs the sender, recipients, subject, and email ID at `info`, and the bodies at `debug`.

<a name="smtp"></a>
### SMTP

Set your server's host, port, and credentials, and select the mailer:

```dotenv
MAIL_MAILER=smtp
MAIL_SCHEME=null
MAIL_HOST=127.0.0.1
MAIL_PORT=2525
MAIL_USERNAME="${APP_NAME}"
MAIL_PASSWORD=null
```

`Smtp::new(host, port)` builds the mailer in code, and its `credentials` method sets the user name and password. Port `465` uses TLS. Other ports switch to TLS when the server offers `STARTTLS`.

<a name="resend"></a>
### Resend

Set `RESEND_KEY` to your API key and select the mailer:

```dotenv
MAIL_MAILER=resend
RESEND_KEY=re_123
```

`Resend::new(key)` builds the mailer in code. Its `endpoint` method sends requests to another origin, such as a proxy. Each request has a ten-second timeout.

The `resend` transport uses the [HTTP client](http-client.md), so the [HTTP fake](http-client.md#testing) can stand in for Resend in your tests. Each request sends the email's ID as its `Idempotency-Key`, so a retry after a timeout doesn't send the email twice. When an email has no `text` body, Resend generates one from the HTML.

<a name="amazon-ses"></a>
### Amazon SES

Enable Laravel Omega's `ses` feature in your `Cargo.toml`:

```toml
laravel-omega = { path = "../omega-framework", features = ["ses"] }
```

The `ses` mailer finds its region and credentials as the [`sqs` queue driver](queues.md#amazon-sqs) does. It reads `AWS_DEFAULT_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and `AWS_SESSION_TOKEN`. Without them, it uses the AWS SDK's defaults, such as an instance's role. `SES_CONFIGURATION_SET` sends every email with that configuration set. In code, build the mailer with `Ses::new()` and its `region`, `endpoint`, `credentials`, and `configuration_set` methods.

Attachments, inline images, and custom headers all reach SES, and tags become SES message tags. SES needs an `html` or `text` body, and it sends only the bodies you give it. SES has no idempotency key, so if a request times out after SES accepted the email, a retry can send it twice.

<a name="failing-over"></a>
### Failing over

`MailerConfig::failover(["resend", "ses"])` defines a mailer that tries each mailer in order. When a mailer returns an error, the failover mailer logs a warning with that mailer's name and the error, and tries the next one. It returns the last error if every mailer fails. If a provider accepts an email and then times out, the next mailer sends the same email again, because the idempotency key prevents duplicates only within Resend.

<a name="writing-mailables"></a>
## Writing mailables

A mailable is a struct that describes one kind of email. Derive `Mailable`, and the struct's fields become the data of its view:

```rust
use laravel::mail::Mailable;

#[derive(Mailable)]
#[mail(subject = "Order #{order_id} has shipped")]
pub struct OrderShipped {
    pub order_id: u64,
    pub order: Order,
}
```

The email's view is `mail.order-shipped`, named after the struct in kebab case, so its file is `resources/views/mail/order-shipped.html`. The view reads each field by its name, as in `{{ order.total }}`, so each field's type must implement `Serialize`. The derive renders the view as the HTML body and generates a [plain text body](#plain-text-versions) from it.

`#[mail(..)]` on the struct takes these options:

| Option | Sets | Default |
| --- | --- | --- |
| `view` | The view, such as `view = "mail.shipped"` | `mail.` and the struct's name in kebab case |
| `text` | A view for the text body. Without `view`, the email has no HTML body | Text generated from the view |
| `subject` | The subject. Each `{field}` placeholder shows that field with `Display`, and accepts format specs such as `{total:.2}` | The struct's name as words, such as `Order Shipped` |

A placeholder can name only a field of the struct itself. Write `{order_id}`, not `{order.id}`.

Fields can also add recipients and attachments:

```rust
use laravel::mail::{self, Attachment, Mailable};

#[derive(Mailable)]
pub struct InvoicePaid {
    #[mail(to)]
    pub user: User,
    pub invoice: Invoice,
    #[mail(attach)]
    pub pdf: Attachment,
}

mail::queue(InvoicePaid { user, invoice, pdf }).await?;
```

`#[mail(to)]`, `cc`, `bcc`, and `reply_to` take a field that converts into [recipients](#recipients). The view still receives that field. `#[mail(attach)]` takes an [`Attachment`](#attachments), and the view doesn't receive it. A send adds the recipients it names, as in `mail::to(&user)`, to the recipients from the fields.

A mailable doesn't derive Serde traits, and you don't register it anywhere. Each way of sending builds the email in the code that sends it. A [queued](#queueing-mail) email's job holds the rendered email, not the mailable. Compute values such as URLs in a constructor, which also runs in the code that sends:

```rust
#[derive(Mailable)]
pub struct OrderShipped {
    pub order: Order,
    pub url: String,
}

impl OrderShipped {
    pub fn new(order: Order) -> laravel::Result<Self> {
        let url = laravel::url::route(orders::show, [("order", order.id)])?;

        Ok(Self { order, url })
    }
}
```

<a name="building-the-message-yourself"></a>
### Building the message yourself

For tags, headers, or a message that changes with its data, implement `Mailable` yourself. Its `build` method returns the `Message` to send:

```rust
use laravel::mail::{Mailable, Message};
use laravel::view::{data, view};

pub struct OrderShipped {
    pub order: Order,
}

impl Mailable for OrderShipped {
    fn build(self) -> laravel::Result<Message> {
        let url = laravel::url::route(orders::show, [("order", self.order.id)])?;

        Ok(Message::new()
            .subject(format!("Order #{} has shipped", self.order.id))
            .view(view("mail.order-shipped", data! { order => self.order, url }))
            .tag("category", "shipping"))
    }
}
```

`build` takes `self`, because sending consumes the mailable.

`Message` implements `Mailable` too, so an email that needs no struct of its own can be a message:

```rust
mail::to("ops@example.com")
    .send(Message::new().subject("Deploy finished").text(format!("Deployed {sha}.")))
    .await?;
```

<a name="message-fields"></a>
### Message fields

`Message` is a builder, and none of its methods can fail:

| Method | Sets |
| --- | --- |
| `from` | The sender. It replaces `MAIL_FROM_ADDRESS` for this email. |
| `reply_to` | Addresses that replies go to. It accepts recipients in the same forms as `to`. |
| `to`, `cc`, `bcc` | Recipients, added to the recipients the send names. |
| `subject` | The subject. |
| `html`, `text` | The HTML and plain text bodies. Each accepts a `View`, a `String`, or a `&str`. |
| `attach` | An [attachment](#attachments). |
| `embed` | An [inline image](#inline-images). |
| `header` | A custom header, such as `List-Unsubscribe`. |
| `tag` | A name and a value that the provider stores with the email, for filtering and webhooks. |
| `with` | A [transport option](#transport-options). |

Laravel Omega checks the message when it renders the email, before any transport runs:

- Every address must be valid. A domain such as `bücher.de` reaches the transport in its ASCII form, `xn--bcher-kva.de`.
- The subject, display names, attachment names, and header values can't contain line breaks, so a value from user input can't add a header.
- Header names must be printable ASCII without spaces or colons. Headers that the message sets from its own fields, such as `From`, `To`, `Subject`, and `Message-ID`, are rejected.
- Tag names and values may contain ASCII letters, digits, `_`, and `-`, up to 256 bytes each.
- Each inline image needs a content ID of its own.

A send also fails without at least one recipient. Laravel Omega doesn't require a body, because a [Resend template](#transport-options) can supply one.

<a name="mail-views"></a>
### Mail views

A mail view is an ordinary view in `resources/views`. Extend `laravel::mail.message` to give it Laravel Omega's frame: a header that links to `APP_URL`, and a footer. The header shows the image at `MAIL_LOGO_URL`, or your `APP_NAME` when it isn't set. Mail clients load the logo from its URL, so it must be public. Put the email's body in the `content` block:

```html
<!-- resources/views/mail/order-shipped.html -->
{% extends "laravel::mail.message" %}
{% import "laravel::mail.components" as mail %}

{% block content %}
    <h1>Your order shipped</h1>
    <p>Hi {{ user.name }}, order #{{ order.id }} is on its way.</p>

    {% call mail.panel() %}Arriving {{ order.eta }}{% endcall %}

    {{ mail.button("Track your order", url) }}
{% endblock %}
```

Pass the view to `view`, which sets the HTML body and [generates a plain text body](#plain-text-versions) from the same view:

```rust
Message::new()
    .subject("Your order shipped")
    .view(view("mail.order-shipped", data! { user, order, url }))
```

`html` and `text` set each body on its own instead. A view passed to `text` displays its data as it is, without escaping HTML, so `Q&A` stays `Q&A`. A body given with `text` replaces the generated one, whether you call `text` before or after `view`.

Mail views render without the current request. They don't receive the session, a form's validation errors, or data that `laravel::view::share` added for the request. Data that `with_views` [shares with every view](views.md#sharing-data-with-all-views) still applies.

<a name="mail-components"></a>
### Mail components

`laravel::mail.components` holds [macro components](templates.md#components-with-macros) for the parts most emails share. Import them in each view that uses them, as above:

| Component | Shows |
| --- | --- |
| `mail.button(label, url, color="primary", align="left")` | A link styled as a button: black, or white with a border when `color` is `"secondary"`. `align` also takes `"center"` and `"right"`. The text body shows `label: url` |
| `{% call mail.panel() %}..{% endcall %}` | A box that sets content apart. The text body indents it |
| `{% call mail.table() %}..{% endcall %}` | A wrapper for an HTML `<table>`. The text body shows each row as cells separated by `\|` |
| `{% call mail.subcopy() %}..{% endcall %}` | Fine print below the body. Put it in the `subcopy` block |
| `mail.header(name, url, logo=none)` | The header row that `laravel::mail.message` shows. It shows the `logo` image, or `name` when there's no logo |
| `{% call mail.footer() %}..{% endcall %}` | The footer row that `laravel::mail.message` shows |

`laravel::mail.message` has these blocks:

| Block | Holds | Default |
| --- | --- | --- |
| `content` | The email's body | Empty |
| `subcopy` | Fine print, such as the button's URL | Empty |
| `header` | The header row | `mail.header(app_name, app_url, logo=mail_logo)` |
| `footer` | The footer row | `© {{ app_name }}. All rights reserved.` |
| `head` | Extra tags in `<head>` | Empty |

Every view can read `app_name`, `app_url`, and `mail_logo`, from `APP_NAME`, `APP_URL`, and `MAIL_LOGO_URL`.

The frame is a 560-pixel column of black and gray text on white, in the system font. Its colors come from Tailwind's zinc scale. A `<style>` block in the frame styles the headings, paragraphs, links, lists, and tables in `content`. Some mail clients ignore `<style>` blocks, and Laravel Omega doesn't inline CSS, so the components carry inline styles. On screens narrower than 600 pixels, the column fills the width.

The header shows the logo 32 pixels tall, and the width follows the image's proportions. Export the logo as a PNG that is 64 pixels tall, so it stays sharp on high-density screens. Keep it at most 400 pixels wide, so it fits on a phone. Gmail and Outlook don't show SVG images. Some mail clients block images until the reader allows them, and show the `alt` text, your `APP_NAME`, in their place.

<a name="plain-text-versions"></a>
### Plain text versions

`view` renders the view twice. The first render is the HTML body. In the second render, the template variable `mail_text` is true, and each component gives simpler markup: a button becomes a paragraph with a link, and a panel becomes a quote. Laravel Omega then converts the second render to text:

```text
Acme: https://acme.test

Your order shipped
==================

Hi Taylor, order #42 is on its way.

    Arriving Friday

Track your order: https://acme.test/orders/42/track

© Acme. All rights reserved.
```

The conversion follows these rules:

- A blank line separates paragraphs, headings, and other blocks. `<br>` starts a new line.
- `<h1>` gets a line of `=` under it, and `<h2>` gets a line of `-`.
- A link becomes `text: url`, or just the URL when its text is the URL. A `mailto:` link shows the address.
- `<blockquote>` gets a four-space indent. List items start with `- `, or with numbers in `<ol>`.
- A table marked `role="presentation"` is layout, so each cell becomes a block. Other tables become rows of cells separated by ` | `.
- `<img>` becomes its `alt` text. The text leaves out `<head>`, `<style>`, `<script>`, and comments.
- `<pre>` keeps its whitespace. Elsewhere, whitespace collapses to single spaces.

The second render escapes HTML as the first does, and entities decode once, after the conversion. A customer named `<b>Ann</b>` therefore appears as `<b>Ann</b>` in both bodies, not as bold text or as an empty name. Laravel Omega doesn't wrap lines, because mail clients wrap plain text themselves.

Your own templates can check `mail_text` too, as in `{% if not mail_text %}<img src="..." alt="">{% endif %}`.

<a name="customizing-the-layout"></a>
### Customizing the layout

To give every email the same footer, header, or extra CSS, write your own base view. Extend `laravel::mail.message` and override its blocks:

```html
<!-- resources/views/mail/base.html -->
{% extends "laravel::mail.message" %}
{% import "laravel::mail.components" as mail %}

{% block footer %}
    {% call mail.footer() %}
        Acme Inc. · <a href="{{ url('/settings/email') }}">Email preferences</a>
    {% endcall %}
{% endblock %}

{% block head %}
    <style>.content h1 { font-size: 20px; }</style>
{% endblock %}
```

Then extend your base view instead of `laravel::mail.message`:

```html
<!-- resources/views/mail/order-shipped.html -->
{% extends "mail.base" %}
{% import "laravel::mail.components" as mail %}

{% block content %}
    <h1>Your order shipped</h1>
    {{ mail.button("Track your order", url) }}
{% endblock %}
```

Your base view can override the `header`, `footer`, `subcopy`, and `head` blocks. The [generated text body](#plain-text-versions) uses your blocks too, so the footer above appears in it as `Acme Inc. · Email preferences: https://acme.test/settings/email`.

CSS in the `head` block comes after the frame's `<style>` block, so it can restyle headings, paragraphs, links, lists, and tables. They can't change the components' colors, because the components set their styles inline. To change those, [copy the components](#customizing-the-components).

<a name="customizing-the-components"></a>
### Customizing the components

To change the components or the frame itself, copy its view from the framework's `resources/views/mail/` directory into `resources/views/vendor/laravel/mail/`. Keep the file name, and edit your copy:

| Framework view | Your copy |
| --- | --- |
| `laravel::mail.components` | `resources/views/vendor/laravel/mail/components.html` |
| `laravel::mail.message` | `resources/views/vendor/laravel/mail/message.html` |
| `laravel::mail.layout` | `resources/views/vendor/laravel/mail/layout.html` |

Laravel Omega uses your copy in place of its own view. A copy of `components.html` replaces every component, so keep the ones you don't change. In a component, `{% if mail_text %}` chooses the markup of the text render.

<a name="sending-mail"></a>
## Sending mail

`mail::to` names the recipients. `send` renders the mailable and waits for the provider:

```rust
use laravel::mail;

let sent = mail::to(&user).send(OrderShipped { order }).await?;
```

Sending takes ownership of the mailable. To keep using a value after you send it, pass the mailable a clone:

```rust
mail::to(&user).queue(OrderShipped { order: order.clone() }).await?;

Ok(Redirect::route(orders::show, [("order", order.id)]))
```

`send` returns a `SentMessage`. Its `id` is the provider's message ID, when the provider returns one. `send` doesn't wait for a database transaction to commit. Each way of sending renders the email before it returns. A view that fails to render, an invalid address, or an undefined mailer is the caller's error, and no transport runs. Dropping an unawaited `send` or `queue` sends nothing.

| Method | The caller waits for | Retries | Survives a crash |
| --- | --- | --- | --- |
| `send` | Rendering and the provider | No | No |
| `send_background` | Rendering | No | No |
| `queue` | Rendering and the queue | Yes | Yes |

A mailable that sets its own recipients can skip `to`, with `mail::send`, `mail::send_background`, or `mail::queue`:

```rust
mail::queue(WeeklyReport::for_admins()).await?;
```

<a name="recipients"></a>
### Recipients

`to`, `cc`, and `bcc` accept a `&str`, a `String`, an `(email, name)` pair, an `Address`, or an array, `Vec`, or slice of them. Implement `From<&User> for Address` once, and you can send to your users directly:

```rust
use laravel::mail::Address;

impl From<&User> for Address {
    fn from(user: &User) -> Self {
        Address::new(&user.email).with_name(&user.name)
    }
}

mail::to(&user);
mail::to(("taylor@laravel.com", "Taylor Otwell"));
mail::to(["taylor@laravel.com", "james@laravel.com"]);
mail::to(&team.members).cc(&manager).bcc("audit@example.com");
```

The same conversion covers an [`Authenticated<User>`](authentication.md#retrieving-the-logged-in-user), so a handler can send to the logged-in user:

```rust
use laravel::auth::Authenticated;

async fn resend_welcome(user: Authenticated<User>) -> laravel::Result<&'static str> {
    mail::to(&user).queue(Welcome).await?;

    Ok("We've sent the welcome email again.")
}
```

The recipients a send names are added to any the mailable's message sets.

<a name="queueing-mail"></a>
### Queueing mail

`queue` sends the email from a [queue worker](queues.md#running-the-worker), which retries it when the provider fails. Before you await it, you can delay the email and choose where its job goes:

```rust
use laravel::time::ToSpan;

mail::to(&user)
    .queue(OrderShipped { order })
    .delay(10.minutes())
    .on_connection("redis")
    .on_queue("mail")
    .await?;
```

`queue` renders the email in the code that sends it, so URLs, configuration, and context values come from that code, not from the worker. It then dispatches a delivery job that holds the rendered email, encrypted with the application key, so secrets such as password reset links can go through the queue. A worker decrypts the email with the current key or a previous key.

Like other jobs, the delivery job waits for the current database transaction to commit, and a rollback discards it. The job allows three attempts: ten seconds and then a minute apart. If Resend or SES rejects the email with a `4xx` status other than `408`, `409`, or `429`, or an SMTP server rejects it with a `5xx` reply, the job fails without another attempt. So does an email whose attachments have grown past the size limit since it was queued. `MAIL_QUEUE_CONNECTION` and `MAIL_QUEUE` choose where delivery jobs go, and default to the default queue connection and its default queue.

The email's content is fixed when you queue it, so a delayed email shows the order as it was then. When an email must show data as of sending, dispatch a [job](queues.md) of your own that loads the data and calls `mail::to(..).send(..)` in its `handle`:

```rust
#[job]
impl SendDeliveryUpdate {
    async fn handle(self, orders: Inject<Orders>) -> laravel::Result<()> {
        let order = orders.find(self.order_id).await?;

        mail::to(&order.customer).send(OrderStatus { order }).await?;
        Ok(())
    }
}
```

<a name="sending-in-the-background"></a>
### Sending in the background

`send_background` sends the email without a queue, and without making the caller wait for the provider:

```rust
mail::to(&user).send_background(OrderShipped { order })?;
```

There's no `.await`. The email renders before `send_background` returns. The transport then runs as [managed background work](tasks.md#managed-background-work), with the caller's context, and the application's exception handler reports its errors. Inside a database transaction, the send waits for the commit, and a rollback discards it.

During graceful shutdown, the server and console commands wait for background sends up to their deadline, then cancel the rest. Once shutdown begins, `send_background` returns an error. A background send isn't retried and doesn't survive a crash, so use `queue` for email that must arrive.

<a name="choosing-a-mailer"></a>
### Choosing a mailer

To send through a mailer other than the default, start with `mail::mailer`:

```rust
mail::mailer("ses").to(&user).send(Invoice { invoice }).await?;
```

<a name="attachments"></a>
## Attachments

Attach bytes you already have, an upload, a file on a [storage disk](filesystem.md), a file that ships with the application, or a URL:

```rust
use laravel::mail::Attachment;

let pdf: Vec<u8> = invoices.render_pdf(&invoice)?;
let screenshot = Attachment::from_upload(request.file("screenshot").or_abort(422)?).await?;

Message::new()
    .attach(Attachment::from_bytes(pdf, "Invoice.pdf"))
    .attach(screenshot)
    .attach(Attachment::from_storage_disk("s3", "exports/orders.csv"))
    .attach(Attachment::from_path("resources/terms.pdf"))
    .attach(Attachment::from_url("https://cdn.example.com/brochure.pdf"))
```

`name` and `content_type` set the file name and content type that the recipient sees, as they do on a [download response](filesystem.md#urls-and-http-responses). The name defaults to the last segment of the path or URL. The content type defaults to a guess from the name.

| Constructor | Reads the file | A queued email holds |
| --- | --- | --- |
| `from_bytes(contents, name)` | Already in memory | The bytes |
| `from_upload(&file)` | When you await it | The bytes |
| `from_storage(path)`, `from_storage_disk(disk, path)` | When the email is sent, through the disk | The disk name and path |
| `from_path(path)` | When the email is sent | The path |
| `from_url(url)` | When the email is sent. Resend downloads the file itself | The URL |

`from_bytes` takes anything that converts into `Bytes`, such as a `Vec<u8>` or a `String`.

`from_upload` reads an [uploaded file](requests.md) right away, because the upload's temporary file is deleted when the request finishes. The name is the upload's `client_name`. The content type is the type that the upload's bytes show, then a guess from the name, never the content type that the browser claimed.

`from_storage` takes a path relative to the default disk's root, and `from_storage_disk` takes a disk name and a path on that disk. It works with any disk, including `storage::fake`. A queued email reads the file in the worker, so the file must still exist then, and the worker must be able to reach the disk.

`from_path` resolves a relative path against the application's base path, on the web server and on the worker. Use it for files that ship with the application. A file in a temporary directory might not exist when a worker sends the email, so pass its bytes to `from_bytes`, or write it to a disk and use `from_storage`.

`from_url` needs an HTTPS URL without credentials. Resend downloads the file itself, and other transports download it with the HTTP client while they send. For a private file on a disk, use `from_storage` rather than a temporary URL.

An email's attachments may hold up to 25 MiB of file content together, except URL attachments that the provider downloads. Bytes and uploads count when the email renders, so `send`, `queue`, and `send_background` return the error to the caller. Storage files, local paths, and downloads count when the email is sent. A larger upload fails before Laravel Omega reads it, so validate the upload's size in the request to show the user a validation error.

A queued email's job holds its bytes and uploads, encrypted and Base64-encoded, at about 2.4 times their size. For files larger than a few kilobytes, write the file to a disk and attach it with `from_storage`, so the job holds only its path:

```rust
let path = request.file("contract").or_abort(422)?.store("mail-attachments").disk("s3").await?;

mail::to(&user)
    .queue(ContractReceived {
        contract: Attachment::from_storage_disk("s3", path).name("Contract.pdf"),
    })
    .await?;
```

`store` generates a file name, so set `name` to the name the recipient sees. Before you queue a stored file, check these points:

- The worker must reach the disk. A `local` disk works only when the worker runs on the same server as the web server.
- The file must still exist when the email sends, including retries a minute or more later. Laravel Omega doesn't delete it. Remove old files with a storage lifecycle rule or a [scheduled task](scheduling.md).
- The queue encrypts the job, not the file. A stored file is as private as its disk, so keep sensitive files on a private disk, or keep small ones as bytes.

An SQS message holds at most 1 MiB, so a job with large bytes fails to dispatch unless the connection has [overflow](queues.md#amazon-sqs) enabled.

<a name="inline-images"></a>
### Inline images

`embed` attaches an image under a content ID, and the HTML shows it with `cid:`:

```rust
Message::new()
    .embed("logo", Attachment::from_path("resources/images/logo.png"))
    .view(view("mail.welcome", data! { user }))
```

```html
<img src="cid:logo" alt="Acme">
```

Content IDs use the same characters as tags. An email without an `html` body sends its inline images as ordinary attachments.

<a name="transport-options"></a>
## Transport options

Some features exist in only one provider, such as Resend's hosted templates and topics. `with` adds a typed option that only the matching transport reads:

```rust
use laravel::mail::resend;

Message::new()
    .subject("Welcome to Acme")
    .with(resend::Template::new("welcome").variable("CTA_LINK", url));

Message::new()
    .subject("What's new in October")
    .view(view("mail.changelog", data! { entries }))
    .with(resend::Topic::new("product-updates"));
```

A Resend template supplies the body, so the first message has no `html` or `text`. The `resend` transport rejects an email that sets both a template and a body. The sender is the message's `from` or `MAIL_FROM_ADDRESS`, not the template's. Other transports ignore Resend's options, so a template email fails on SES, which has no body to send.

A package defines options for its own transport by implementing `TransportOption`. The email stores each option as JSON under the type's `NAME`, so options survive the queue:

```rust
use laravel::mail::TransportOption;

#[derive(Serialize, Deserialize)]
pub struct MessageStream(pub String);

impl TransportOption for MessageStream {
    const NAME: &'static str = "postmark.message_stream";
}
```

The transport reads it back with `email.option::<MessageStream>()?`, which returns `None` when the message didn't set it.

<a name="previewing-mail"></a>
## Previewing mail

`mail::render` returns the `Email` that a transport would receive, without sending it. A development route can return its HTML, and a test can check a mailable on its own:

```rust
let email = mail::render(OrderShipped { order })?;

assert_eq!(email.subject(), "Order #42 has shipped");
assert!(email.html().unwrap().contains("Track your order"));
```

An email without recipients renders. The `Email` has read-only accessors for every field.

<a name="testing"></a>
## Testing

`mail::fake()` records email instead of sending it:

```rust
let mail = laravel::mail::fake();

app.post("/orders/42/ship").await.assert_ok();

mail.assert_queued_where::<OrderShipped>(|email| {
    email.has_to("taylor@laravel.com") && email.html().unwrap().contains("TRACK-123")
});
```

The fake records the rendered email, so your assertions cover the views, and a template error fails the test. `send` and `send_background` count as sent, and `queue` counts as queued.

| Method | Asserts or returns |
| --- | --- |
| `assert_sent::<T>()`, `assert_queued::<T>()` | A mailable of type `T` was sent, or queued, at least once |
| `assert_sent_where::<T>(predicate)`, `assert_queued_where::<T>(predicate)` | A sent, or queued, email of type `T` matches the predicate |
| `assert_sent_times::<T>(count)`, `assert_queued_times::<T>(count)` | A mailable of type `T` was sent, or queued, exactly `count` times |
| `assert_not_sent::<T>()` | No mailable of type `T` was sent or queued |
| `assert_nothing_sent()` | No email was sent or queued |
| `sent::<T>()` | Each sent `Email` of type `T`, in order |
| `queued::<T>()` | Each queued email of type `T`, in order, as a `QueuedEmail` |

`Email` has `has_to`, `has_cc`, and `has_bcc` for predicates. They compare addresses without regard to case, and match a domain such as `bücher.de` in either form.

A `QueuedEmail` dereferences to its `Email`, and adds where its delivery job would go: `connection()`, `queue()`, and `delay()`. `delay()` compares equal to a span or a duration, such as `10.minutes()`. The connection and queue are the ones the job would use after `MAIL_QUEUE_CONNECTION`, `MAIL_QUEUE`, and the queue defaults apply. `assert_queued_where` passes a `QueuedEmail` to the predicate:

```rust
use laravel::time::ToSpan;

mail.assert_queued_where::<OrderShipped>(|email| {
    email.has_to("taylor@laravel.com") && email.queue() == "mail" && email.delay() == 10.minutes()
});
```

The fake records queued email when the current transaction commits, and background email when the send would start. Keep the handle alive while you exercise the application. Dropping it restores the enclosing fake. Requests and scopes within one application share the fake. Separate applications don't.

To test a transport against its provider's API, use the [HTTP fake](http-client.md#testing) with the real `send` path.

<a name="tracing-and-logging"></a>
## Tracing and logging

Laravel Omega [traces](tracing.md) mail for every transport:

| Span | Attributes |
| --- | --- |
| `mail.render`, for each `send`, `send_background`, `queue`, and `render` | `mail.mailable`, the mailable's type name, and `mail.message.id` |
| `mail.send`, for each transport call | `mail.mailer`, `mail.transport`, `mail.message.id`, `mail.recipients` as a count, and `mail.provider.message_id` when the provider returns one. An error marks the span as failed |

Spans carry IDs and counts, not addresses, subjects, or bodies. A queued email's delivery job continues the trace of the code that queued it, as every [queued job](tracing.md#traces-across-services) does. A failover mailer adds a `mail.send` span for each mailer it tries.

Each successful send also writes a `debug` line under the `laravel::mail` target, with the mailer, the email's ID, and the provider's message ID. See [Framework log lines](logging.md#framework-log-lines).

<a name="writing-a-transport"></a>
## Writing a transport

A transport implements `laravel::mail::Transport`, which has one async method. This Postmark transport uses Laravel Omega's HTTP client, so the HTTP fake can test it:

```rust
use laravel::http::client;
use laravel::mail::{Email, SentMessage, Transport};
use serde::Deserialize;
use serde_json::json;

pub struct PostmarkTransport {
    token: String,
}

#[derive(Deserialize)]
struct Accepted {
    #[serde(rename = "MessageID")]
    id: String,
}

impl Transport for PostmarkTransport {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        let to: Vec<String> = email.to().iter().map(ToString::to_string).collect();
        let accepted: Accepted = client::post("https://api.postmarkapp.com/email")
            .header("X-Postmark-Server-Token", &self.token)
            .json(json!({
                "From": email.from().to_string(),
                "To": to.join(","),
                "Subject": email.subject(),
                "HtmlBody": email.html(),
                "TextBody": email.text(),
            }))
            .ensure_successful()
            .await?
            .json()?;

        Ok(SentMessage::new(accepted.id))
    }
}
```

The transport receives an `Email` that Laravel Omega has already rendered and checked. Storage and local attachments arrive already read. `attachment.url()` returns a URL attachment's URL, for providers that download files themselves. `attachment.bytes().await` returns the contents of any attachment, and downloads a URL with the HTTP client. It checks the 25 MiB limit for that one attachment, not for the email's attachments together. A transport that sends raw MIME, such as an SMTP transport, calls `email.to_mime().await`, which counts every download toward the email's total. The MIME message has no `Bcc` header, so pass `email.bcc()` to the transport's envelope.

Return the provider's errors from `send`. If the error comes from `ensure_successful`, a `4xx` other than `408`, `409`, or `429` fails a queued email's job without another attempt. The `resend` transport works the same way.

A package registers the driver from its service provider, as [cache drivers](cache.md#custom-drivers) do:

```rust
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

pub struct PostmarkConfig {
    pub token: String,
}

pub struct PostmarkProvider;

impl ServiceProvider for PostmarkProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(PostmarkConfig {
            token: env.get("POSTMARK_TOKEN").unwrap_or_default(),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.mail().extend("postmark", async |app, _definition| {
            let token = app.config().section::<PostmarkConfig>().token.clone();

            Ok(PostmarkTransport { token })
        });
    }
}
```

The application adds the provider, defines a mailer that uses the driver, and selects it:

```rust
mail.add_mailer("postmark", MailerConfig::custom("postmark"));
```

```dotenv
MAIL_MAILER=postmark
```

A driver's factory runs once for each mailer, on that mailer's first send, in a context of its own. If the factory fails or panics, that send fails, and the next send calls the factory again. Driver names are case-insensitive. Later registrations replace earlier ones, including the built-in transports. `Application::configure().with_mail(...)` registers drivers from the application, after every provider's `register`. If a mailer's driver isn't registered, the application doesn't start.

To use one driver differently in several mailers, give each mailer settings of a type the driver defines, and read them with `MailerDefinition::settings`:

```rust
#[derive(Debug)]
pub struct PostmarkSettings {
    pub stream: String,
}

mail.add_mailer("receipts", MailerConfig::custom("postmark").settings(PostmarkSettings { stream: "outbound".into() }));
mail.add_mailer("newsletter", MailerConfig::custom("postmark").settings(PostmarkSettings { stream: "broadcast".into() }));

app.mail().extend("postmark", async |app, definition| {
    let stream = definition.settings::<PostmarkSettings>()?.stream.clone();
    let token = app.config().section::<PostmarkConfig>().token.clone();

    Ok(PostmarkTransport { token, stream })
});
```

<a name="current-scope"></a>
## Current scope

Laravel Omega sends mail through SMTP, Resend, Amazon SES, the log, and transports that packages register. Laravel Omega has no Markdown mail, CSS inlining, mail events, batch sending, or webhooks for bounces and complaints. To notify users by email and text message, see [Notifications](notifications.md).

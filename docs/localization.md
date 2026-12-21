# Localization

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Writing translations](#writing-translations)
- [Translating text](#translating-text)
    - [Replacing placeholders](#replacing-placeholders)
    - [Plurals](#plurals)
    - [Translating in templates](#translating-in-templates)
- [Choosing the language of a request](#choosing-the-language-of-a-request)
- [Translating Laravel's messages](#translating-laravels-messages)
- [Validation messages](#validation-messages)
- [Queued jobs and emails](#queued-jobs-and-emails)
    - [Writing in the recipient's language](#recipient-languages)
    - [Mail subjects](#mail-subjects)
- [Package translations](#package-translations)

<a name="introduction"></a>
## Introduction

If your application has visitors who speak different languages, you'll want it to show its text, validation errors, and emails in each visitor's language. The `laravel::lang` module translates text into the language of the current request.

Each language gets a JSON file in your application's `lang` directory, such as `lang/es.json` for Spanish. The file maps the English text your application shows to its translation:

```json
{
    "Welcome back, :name!": "¡Bienvenido de nuevo, :name!",
    "The :attribute field is required.": "El campo :attribute es obligatorio."
}
```

Then you translate text with `lang::get!`. Since the English text is also the key, text without a translation still reads correctly in English:

```rust
use laravel::lang;

let title = lang::get!("Dashboard");
```

New applications don't have a `lang` directory. Create it when you add your first language.

<a name="configuration"></a>
## Configuration

Your application's default language is `en`. You may change it, and the language Laravel falls back to when a translation is missing, in your `.env` file:

```ini
APP_LOCALE=en
APP_FALLBACK_LOCALE=en
```

<a name="writing-translations"></a>
## Writing translations

Name each file after its language, such as `es.json`, `fr.json`, or `pt_BR.json` for Brazilian Portuguese. Each key is the English text exactly as your application writes it, including its placeholders and punctuation, and each value is its translation:

```json
{
    "Dashboard": "Tablero",
    "Your order has shipped.": "Tu pedido ha sido enviado."
}
```

When the current language has no translation for a text, or an empty one, Laravel looks in the language without its region, so `pt_BR` reads `pt.json`, and then in `APP_FALLBACK_LOCALE`. When no file translates the text, Laravel uses the English text as written.

Laravel loads your translation files when the application starts, so restart the server after editing them. If a file isn't valid, startup fails and prints an error naming the file.

<a name="translating-text"></a>
## Translating text

Pass the English text to `lang::get!` to get it in the current language. This handler flashes a translated status message after saving a profile:

```rust
use laravel::lang;
use laravel::prelude::*;

pub async fn update(session: Session) -> Redirect {
    // Save the profile...

    session.flash("status", lang::get!("Your profile has been saved."));

    Redirect::to("/profile")
}
```

<a name="replacing-placeholders"></a>
### Replacing placeholders

Text may hold placeholders that start with a colon, such as `:name`. Give each one a value after the text, named after the placeholder:

```rust
let greeting = lang::get!("Welcome back, :name!", name = user.name);
```

A placeholder written with a capital letter, such as `:Name`, capitalizes the value's first letter, and an all-caps placeholder, such as `:NAME`, capitalizes the entire value:

```rust
let greeting = lang::get!("Welcome, :Name!", name = "taylor"); // "Welcome, Taylor!"
let shout = lang::get!("Welcome, :NAME!", name = "taylor"); // "Welcome, TAYLOR!"
```

Translations may reorder placeholders wherever the target language needs them:

```json
{
    ":count items in :folder": "En :folder hay :count elementos"
}
```

<a name="plurals"></a>
### Plurals

Text that counts something needs a different wording for one item than for several. Pass the number to `lang::choice!`, followed by the English singular and plural. The number fills in `:count`:

```rust
// "1 comment" or "5 comments"...
let comments = lang::choice!(count, ":count comment", ":count comments");
```

You may pass additional named placeholders after the plural text, as with `lang::get!`:

```rust
let summary = lang::choice!(
    count,
    ":name left :count comment",
    ":name left :count comments",
    name = user.name,
);
```

In your translation files, the plural text is the key, and its value holds each form the language needs:

```json
{
    ":count comments": {
        "=0": "Žádné komentáře",
        "one": ":count komentář",
        "few": ":count komentáře",
        "other": ":count komentářů"
    }
}
```

The forms are named after the [Unicode plural categories](https://www.unicode.org/cldr/charts/latest/supplemental/language_plural_rules.html): `zero`, `one`, `two`, `few`, `many`, and `other`. Czech uses `few` for 2 to 4, for example, while Spanish needs only `one` and `other` for most text. Always include `other`, which Laravel uses for any form you leave out.

To word an exact number differently, add a form such as `=0`. You may also use exact forms in English by adding them to `lang/en.json`:

```json
{
    ":count comments": {
        "=0": "No comments yet",
        "one": ":count comment",
        "other": ":count comments"
    }
}
```

<a name="translating-in-templates"></a>
### Translating in templates

In a [template](templates.md), translate text with `__`, passing placeholder values as named arguments:

```html
<h1>{{ __("Welcome back, :name!", name=user.name) }}</h1>
```

For [plurals](#plurals), use `trans_choice`:

```html
<p>{{ trans_choice(count, ":count comment", ":count comments") }}</p>
```

Like other values in a template, the translated text is escaped, so a user's name can't add HTML to the page.

<a name="choosing-the-language-of-a-request"></a>
## Choosing the language of a request

Each request starts in `APP_LOCALE`. To answer a visitor in another language, call `lang::set_locale` before your handler runs. The language you set applies to the rest of the request, and requests running at the same time each keep their own.

Most applications choose the language from the browser's `Accept-Language` header. `request.preferred_locale()` returns the language the header prefers among the ones your application speaks: `APP_LOCALE` and the languages in your `lang` directory. A browser asking for `es-MX` gets your `es` translations. Create a middleware in `src/http/middleware/localize.rs` that sets it:

```rust
use laravel::http::{Next, Request, Response, middleware};
use laravel::lang;

#[middleware]
pub async fn localize(request: Request, next: Next) -> Response {
    lang::set_locale(request.preferred_locale());

    next.run(request).await
}
```

Then append it to the global middleware in `src/app.rs`, so it runs on every request:

```rust
.with_middleware(|middleware, _| {
    middleware.append(localize);
})
```

If your users pick a language in their settings, set that language instead, such as from a `locale` column on your `users` table. To read the current language, such as for the `lang` attribute of your page's `<html>` tag, call `lang::locale()`:

```rust
let locale = lang::locale();
```

<a name="translating-laravels-messages"></a>
## Translating Laravel's messages

Laravel shows some text of its own, such as validation errors, failed login messages, pagination links, and password reset emails. To translate it, run the `lang:publish` command with the language's code:

```shell
laravel lang:publish es
```

The command adds every message to `lang/es.json` with an empty translation for you to fill in, creating the file if you don't have one. Until you translate a message, it appears in your fallback language or in English.

Run the command again after you upgrade Laravel to add any new messages. It sorts the file alphabetically and never changes the translations you've written.

<a name="validation-messages"></a>
## Validation messages

[Validation](validation.md) messages and field labels are translated through the same JSON files. Add each message you want to translate, keyed by its English template with its placeholders, and add your field labels as their own keys:

```json
{
    "The :attribute field is required.": "El campo :attribute es obligatorio.",
    "The :attribute field must be a valid email address.": "El campo :attribute debe ser un correo electrónico válido.",
    "email address": "correo electrónico"
}
```

With this file, a missing email reads "El campo correo electrónico es obligatorio." Laravel translates the template first and fills in the placeholders after, so `:attribute` holds the translated label. A field without a `label` uses its name in words, such as `last name` for `last_name`, as its key.

Your own messages from `.message(...)` and from custom rules' `field.reject(...)` are translated by their English text as well, so the [custom messages and labels](validation.md#custom-messages-and-labels) you write in English work in every language.

<a name="queued-jobs-and-emails"></a>
## Queued jobs and emails

Emails and notifications are translated into the language of the request that sends them, and a job runs in the language that was current when it was dispatched. This includes the emails Laravel sends, such as [password reset](passwords.md) and [email verification](verification.md) links.

<a name="recipient-languages"></a>
### Writing in the recipient's language

If your users choose a language, attach it to the `Address` that a user converts into. Mail you send to the user is then translated into their language, while the current request remains in the visitor's language:

```rust
use laravel::mail::Address;

impl From<&User> for Address {
    fn from(user: &User) -> Self {
        Address::new(&user.email)
            .with_name(&user.name)
            .with_locale(&user.locale)
    }
}
```

[Notifications](notifications.md) use the language of the address that `mail_address` returns for their emails. For another channel, add `preferred_locale` to the user's implementation of it:

```rust
use laravel::notification::ReceivesSms;
use laravel::sms::PhoneNumber;

impl ReceivesSms for User {
    fn sms_number(&self) -> Option<PhoneNumber> {
        self.phone.as_deref().map(PhoneNumber::new)
    }

    fn preferred_locale(&self) -> Option<String> {
        Some(self.locale.clone())
    }
}
```

When you notify a group, each person gets the message in their own language. One email to several people is in their language only when they all prefer the same one.

To choose the language for one send, call `locale`:

```rust
use laravel::{mail, notification};

mail::to(&user)
    .locale("es")
    .queue(OrderShipped { order_id: order.id })
    .await?;

notification::to(&user)
    .locale("es")
    .queue(InvoicePaid { invoice })
    .await?;
```

Translate a message's text where you build it: in its template, in a mailable's `build` method, or in a notification's methods. Text you translate before you call `queue` or `send` is in the request's language.

<a name="mail-subjects"></a>
### Mail subjects

The subject in a mailable's `#[mail(subject = "...")]` attribute is translated too. Use the subject string exactly as written, including its braced placeholders, as the key in your JSON file:

```json
{
    "Order #{order_id} has shipped": "El pedido #{order_id} ha sido enviado"
}
```

A mailable may also [build its subject in a method](mail.md#writing-mailables), which runs in the email's language, so you can call `lang::get!` and `lang::choice!` there.

<a name="package-translations"></a>
## Package translations

A [package](packages.md) can ship its own translations. Put its JSON files in the package's `lang` directory, and register them in its service provider, embedding them with `embed!` so that a deployed binary includes them:

```rust
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

pub struct InspireServiceProvider;

impl ServiceProvider for InspireServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.translations(laravel::embed!("lang"));
    }
}
```

When your application's own files translate the same text, your translation wins, so you may change a package's wording without editing the package.

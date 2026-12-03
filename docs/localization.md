# Localization

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Writing translations](#writing-translations)
    - [Short keys](#short-keys)
    - [Publishing Laravel's text](#publishing-laravels-text)
- [Translating text](#translating-text)
    - [Replacing placeholders](#replacing-placeholders)
    - [Pluralization](#pluralization)
    - [Translating in templates](#translating-in-templates)
- [Choosing the language of a request](#choosing-the-language-of-a-request)
- [Checking and adding translations](#checking-and-adding-translations)
    - [Translating into another language](#translating-into-another-language)
    - [Adding translations at runtime](#adding-translations-at-runtime)
    - [Handling missing translations](#handling-missing-translations)
- [Validation messages](#validation-messages)
- [Queued jobs and emails](#queued-jobs-and-emails)
    - [Running code in another language](#running-code-in-another-language)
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

A language's text may also be split across several files beside its own, named after the language and then anything you like, such as `lang/es.orders.json` and `lang/es.billing.json`. Laravel reads them all into that language. With one file per feature, developers working on different features in parallel each edit their own file, and their branches don't conflict over a shared `lang/es.json` when they merge:

```text
lang/
    es.json
    es.billing.json
    es.orders.json
```

When two of these files translate the same text, `lang/es.json` wins, and among the others, the file whose name sorts last wins.

When the current language has no translation for a text, Laravel looks in the language without its region, so `pt_BR` reads `pt.json` and `zh_Hant_TW` reads `zh_Hant.json` then `zh.json`, and then in `APP_FALLBACK_LOCALE`. When no file translates the text, Laravel uses the English text as written.

Laravel reads the files when your application starts. A file that isn't a JSON object of strings stops the application from starting, with an error naming the file. In debug mode, Laravel checks the files once per request and reads them again when one changed, so an edit shows on the next request, and a file that an edit breaks logs that error and keeps the earlier translations. Outside debug mode, restart the application after you edit the files.

<a name="short-keys"></a>
### Short keys

A translation may also be found by a short key instead of its English text, as in Laravel Classic. The part of the key before the first dot names a file in the language's directory, such as `lang/es/orders.json`, and the rest is the key in that file, through any nested objects. With this `lang/es/orders.json`:

```json
{
    "shipped": "Tu pedido ha sido enviado.",
    "status": {
        "returned": "Devuelto"
    }
}
```

```rust
lang::get!("orders.shipped");

lang::get!("orders.status.returned");
```

In each language, Laravel looks for the key as text first, then as a short key, before it moves on to the next language. A key that the file holds as written, dots included, wins over the path through nested objects. When no file has the key, `lang::get!` returns the key itself, so `orders.shipped` shows up on the page where a translation is missing. Only short keys read the files in a language's directory, so a key such as `title` in `lang/es/posts.json` never translates the text "title", such as a form field's name.

<a name="publishing-laravels-text"></a>
### Publishing Laravel's text

Laravel translates its own text the same way, such as validation messages, the login error, page links, and the password reset and verification emails. To translate it, run the `lang:publish` command with the language. It adds every text Laravel translates to that language's file, with the English text as the value for you to replace:

```shell
laravel lang:publish es
```

Translations already in the file stay as they are, so you may run the command again after you upgrade Laravel to add its new text. The `--force` option writes the English text over Laravel's text in the file and leaves your application's own text alone. Without a language, the command writes the file of `APP_LOCALE`.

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

A placeholder written with a capital, such as `:Name`, capitalizes the value's first letter, and one in capitals, such as `:NAME`, capitalizes all of it. Translations may move placeholders wherever the language needs them:

```json
{
    "Welcome back, :name!": "¡Bienvenido de nuevo, :name!"
}
```

<a name="pluralization"></a>
### Pluralization

Languages count things differently, so a text may hold several forms, separated by a `|` character. Pass the text and a count to `lang::choice!`, and it returns the form for that count:

```json
{
    "There is one apple|There are many apples": "Hay una manzana|Hay muchas manzanas"
}
```

```rust
let apples = lang::choice!("There is one apple|There are many apples", 10);
```

Since the count is greater than one, this returns "There are many apples", or "Hay muchas manzanas" in Spanish. Each form may also start with the counts it's for, either one count such as `{0}` or a range such as `[1,19]`, where `*` leaves a side open:

```rust
let apples = lang::choice!("{0} There are none|[1,19] There are some|[20,*] There are many", count);
```

The first form whose counts match is used. When none of the forms list their counts, the language's plural rule picks one by its position. English and Spanish use the first form for one and the second for any other count, French uses the first for zero and one, and Russian, Polish, and Arabic use three or more forms:

```json
{
    "file|files": "файл|файла|файлов"
}
```

These are Laravel Classic's rules. Laravel picks the rule of the language whose file translated the text. When the current language has no translation, it uses the rule of `APP_FALLBACK_LOCALE`. When a text has fewer forms than its language's rule needs, the first form is used.

Forms may hold placeholders, which you fill in after the count. The `:count` placeholder holds the count itself unless you give it another value:

```rust
lang::choice!("{1} :value minute ago|[2,*] :value minutes ago", 5, value = 5);

lang::choice!("{0} There are none|{1} There is one|[2,*] There are :count", apples.len());
```

The count may be any integer or float. A collection, such as a `Vec`, counts its items, so you may pass the collection itself:

```rust
lang::choice!("{0} No comments|{1} One comment|[2,*] :count comments", &post.comments);
```

<a name="translating-in-templates"></a>
### Translating in templates

In a [template](templates.md), translate text with `__`, passing placeholder values as named arguments:

```html
<h1>{{ __("Welcome back, :name!", name=user.name) }}</h1>
```

Like other values in a template, the translated text is escaped, so a user's name can't add HTML to the page.

Choose the form of a text for a count with `trans_choice`. The count may be a number or a list:

```html
<p>{{ trans_choice("{0} No comments|{1} One comment|[2,*] :count comments", post.comments) }}</p>
```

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

If your users pick a language in their settings, set that language instead, such as from a `locale` column on your `users` table. To read the current language, such as for the `lang` attribute of your page's `<html>` tag, call `lang::locale()`. To check it, call `lang::is_locale`:

```rust
if lang::is_locale("es") {
    // ...
}
```

`lang::fallback()` returns the fallback language, and `lang::set_fallback` changes it for the rest of the request, command, or job. Unlike the language, a queued job doesn't keep it.

<a name="checking-and-adding-translations"></a>
## Checking and adding translations

`lang::has` tells you whether a text has a translation in the current language or the fallback language, and `lang::has_for_locale` whether it has one in a given language, without the fallback:

```rust
if lang::has("Your order has shipped.") {
    // ...
}

if lang::has_for_locale("es", "Your order has shipped.") {
    // ...
}
```

A translation that repeats the text doesn't count, unless it is in the current language's own file.

<a name="translating-into-another-language"></a>
### Translating into another language

`lang::get_for_locale!` and `lang::choice_for_locale!` translate into the language you give them, without changing the current language:

```rust
let subject = lang::get_for_locale!("es", "Welcome back, :name!", name = user.name);

let apples = lang::choice_for_locale!("es", "There is one apple|There are many apples", 10);
```

<a name="adding-translations-at-runtime"></a>
### Adding translations at runtime

Translations can also come from somewhere other than your files, such as a table where an administrator edits your application's wording. `lang::add_lines` adds translations to a language while your application runs. They replace the files' translations of the same text and apply to every request from then on:

```rust
lang::add_lines("es", [("Dashboard", "Panel")]);
```

<a name="handling-missing-translations"></a>
### Handling missing translations

To log text that has no translation, or to translate it some other way, register a callback in a service provider. It receives the text and the current language when no language translates the text, and returns the line to use, or `None` to keep the text as written. Laravel fills in placeholders after the callback, and text that the callback translates itself doesn't call it again:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    app.handle_missing_translations_using(|text, locale| {
        tracing::warn!(text, locale, "missing translation");

        None
    });
}
```

`lang::has` and `lang::has_for_locale` don't call the callback.

Laravel looks for a translation in the current language, then the language without its region, then the fallback language and its own language without the region. To change that order, register a callback with `app.determine_translation_locales_using`. It receives the languages in that order and returns the ones to look in.

<a name="validation-messages"></a>
## Validation messages

[Validation](validation.md) messages and field labels are translated too, so you translate them the same way as any other text. Add each message you show to your JSON file, keyed by its English template with its placeholders, and add your field labels as their own keys:

```json
{
    "The :attribute field is required.": "El campo :attribute es obligatorio.",
    "The :attribute field must be a valid email address.": "El campo :attribute debe ser un correo electrónico válido.",
    "email address": "correo electrónico"
}
```

With this file, a missing email reads "El campo correo electrónico es obligatorio." Laravel translates the template first and fills in the placeholders after, so `:attribute` holds the translated label. A field without a `label` uses its name in words, such as `last name` for `last_name`, as its key.

Your own messages from `messages(...)` and from custom rules' `field.reject(...)` are translated by their English text as well, so the [custom messages and labels](validation.md#custom-messages-and-labels) you write in English work in every language.

<a name="queued-jobs-and-emails"></a>
## Queued jobs and emails

A job runs in the language that was current when it was dispatched. When a request sets Spanish and queues an email, the email's subject and template are translated into Spanish. This includes the emails Laravel sends, such as [password reset](passwords.md) and [email verification](verification.md) links.

To send an email in a user's own language, give the language to the email. The mailable is built in that language, and the rest of the request keeps its own:

```rust
mail::to(&user).locale(&user.locale).queue(OrderShipped { order_id: order.id }).await?;
```

A [notification](notifications.md) takes a language the same way, or from each notifiable. Implement `locale` on the notification to return the language each notifiable reads, such as a `locale` column on your `users` table:

```rust
impl Notification<User> for InvoicePaid {
    type Channels = Mail;

    fn locale(&self, user: &User) -> Option<String> {
        Some(user.locale.clone())
    }
}

notification::to(&users).send(InvoicePaid { amount }).await?;

notification::to(&users).locale("es").send(InvoicePaid { amount }).await?;
```

A language given with `.locale(..)` wins over the notification's `locale` method.

<a name="running-code-in-another-language"></a>
### Running code in another language

To run other code in another language, pass it to `lang::with_locale`. Within the future, text is translated into that language, and jobs it dispatches run in it. Once the future finishes, the request is back in its own language, and the request's other tasks never see the change:

```rust
let summary = lang::with_locale(&user.locale, async {
    lang::get!("Your order has shipped.")
}).await;
```

Work the future starts runs in its language too: tasks from [`task::spawn`](tasks.md), `task::spawn_blocking`, and `task::background`, the producer of a streamed response, and callbacks that run after a database transaction commits. A task shares the language of the request or future that started it, so `lang::set_locale` in a task changes the language of both. To give a task a language of its own, run its code in `lang::with_locale`.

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

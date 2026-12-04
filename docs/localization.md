# Localization

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Writing translations](#writing-translations)
- [Translating text](#translating-text)
    - [Replacing placeholders](#replacing-placeholders)
    - [Pluralization](#pluralization)
    - [Translating in templates](#translating-in-templates)
    - [Translating in the browser](#translating-in-the-browser)
- [Choosing the language of a request](#choosing-the-language-of-a-request)
- [Validation messages](#validation-messages)
- [Queued jobs and emails](#queued-jobs-and-emails)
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

When the current language has no translation for a text, Laravel looks in the language without its region, so `pt_BR` reads `pt.json`, and then in `APP_FALLBACK_LOCALE`. When no file translates the text, Laravel uses the English text as written.

Laravel reads the files when your application starts, so restart it after you edit them. A file that isn't a JSON object of strings stops the application from starting, with an error naming the file.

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

Text that depends on a count holds its forms separated by `|`. Pass it to `lang::choice!` with the count, and the language's plural rule picks the form:

```rust
let label = lang::choice!("apple|apples", count);
```

English uses the first form for one and the second for every other count, while French also uses the first form for zero. Languages such as Russian and Polish have three forms, which their translations list in order:

```json
{
    "apple|apples": "яблоко|яблока|яблок"
}
```

The rule is the one of the language whose file translated the text. When no file translates it, the English text is shown with English's rule.

A form may start with a condition that picks it for an exact count, such as `{0}`, or for a range, such as `[2,19]`, or `[20,*]` for twenty and up. Conditions are checked before the plural rule:

```rust
let cart = lang::choice!(
    "{0} Your cart is empty|{1} :count item|[2,*] :count items",
    items.len(),
);
```

`:count` is replaced by the count, unless you give it a value of your own. The count may be any integer or float, or a collection such as an array, `Vec` or map, whose length is used, and you may pass other placeholder values after it:

```rust
let owned = lang::choice!(":name has one apple|:name has :count apples", &apples, name = user.name);
```

<a name="translating-in-templates"></a>
### Translating in templates

In a [template](templates.md), translate text with `__`, passing placeholder values as named arguments:

```html
<h1>{{ __("Welcome back, :name!", name=user.name) }}</h1>
```

Use `trans_choice` for text with plural forms. The count may be a number or a list, whose length is used:

```html
<p>{{ trans_choice("{0} Your cart is empty|{1} :count item|[2,*] :count items", cart.items) }}</p>
```

Like other values in a template, the translated text is escaped, so a user's name can't add HTML to the page.

<a name="translating-in-the-browser"></a>
### Translating in the browser

An [Inertia](inertia.md) page can translate its own text in the browser with the same files. `lang::translations` returns every translation a language shows, keyed by English text, including those it falls back to. Share it with every page from your `HandleInertiaRequests` middleware:

```rust
use laravel::http::Request;
use laravel::inertia::{self, Props, props};
use laravel::lang;

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, _request: &Request) -> laravel::Result<Props> {
        Ok(props! {
            "locale" => lang::locale(),
            "translations" => lang::translations(&lang::locale()),
        })
    }
}
```

The page then looks up its text in the `translations` prop, and uses the English text when it's missing. Text with plural forms is shared as written, such as `"pomme|pommes"`, so the page picks the form itself. Each language's translations are merged once and shared after that, but every page response still includes all of them, so keep shared text to what your pages show.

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

If your users pick a language in their settings, set that language instead, such as from a `locale` column on your `users` table. To read the current language, such as for the `lang` attribute of your page's `<html>` tag, call `lang::locale()`.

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

A job runs in the language that was current when it was dispatched. When a request sets Spanish and queues an email, the email's subject and template are translated into Spanish, even though a queue worker builds the email later. This includes the emails Laravel sends, such as [password reset](passwords.md) and [email verification](verification.md) links.

To send an email in a user's own language, set it before you queue the email:

```rust
lang::set_locale(&user.locale);

mail::to(&user).queue(OrderShipped { order_id: order.id }).await?;
```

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

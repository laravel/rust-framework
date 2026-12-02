# Localization

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Writing translations](#writing-translations)
- [Translating text](#translating-text)
    - [Replacing placeholders](#replacing-placeholders)
    - [Using keys with default text](#using-keys-with-default-text)
    - [Translating in templates](#translating-in-templates)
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

<a name="using-keys-with-default-text"></a>
### Using keys with default text

If you'd rather not use the English text as the key, pass a stable key first and the English text after it. Laravel looks for the key in the current language, then in the languages it falls back to, and uses the text when none of them translates it:

```rust
let greeting = lang::get!("auth.welcome", "Welcome back, :name!", name = user.name);
```

A stable key keeps its translations when you reword the text, and your source language needs no file, since the text is already in the code. Placeholders are filled in whichever one is used.

<a name="translating-in-templates"></a>
### Translating in templates

In a [template](templates.md), translate text with `__`, passing placeholder values as named arguments:

```html
<h1>{{ __("Welcome back, :name!", name=user.name) }}</h1>
```

A key with default text works the same way:

```html
<h1>{{ __("auth.welcome", "Welcome back, :name!", name=user.name) }}</h1>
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

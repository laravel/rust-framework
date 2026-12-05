# Localization

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Writing translations](#writing-translations)
- [Translating text](#translating-text)
    - [Replacing placeholders](#replacing-placeholders)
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

<a name="translating-in-templates"></a>
### Translating in templates

In a [template](templates.md), translate text with `__`, passing placeholder values as named arguments:

```html
<h1>{{ __("Welcome back, :name!", name=user.name) }}</h1>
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

Your own messages attached with `.message(...)` and from custom rules' `field.reject(...)` are translated by their English text as well, so the [custom messages and labels](validation.md#custom-messages-and-labels) you write in English work in every language.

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

## Numbers, money, percentages, and dates

Locale-aware formatting uses the current `lang::locale()` without requiring a translation file.
Pass `locale=` to override it for one template expression:

```jinja
{{ invoice.total|number(2) }}
{{ invoice.total|currency("EUR") }}
{{ tax_rate|percent(1) }}
{{ invoice.issued_on|date }}
{{ invoice.issued_on|date(style="short", locale="de") }}
{{ invoice.created_at|date(style="long", tz="Europe/Berlin") }}
```

`number` and `percent` default to two fractional digits, also configurable with `decimals=`.
Percentages use percent units: `12.5` formats as twelve and a half percent. They do not multiply
ratios by 100. Numbers and percentages round half-even. Currency formatting uses the supplied
three-letter code, the currency's standard precision, half-even rounding, and the locale's symbol
placement. It does not convert currencies. Output can include non-breaking Unicode spaces.

`date` defaults to the locale's long date style. `short` and `medium` use ICU's corresponding
patterns, including each locale's year-width convention. UTC remains the default display timezone.
Explicit strftime patterns such as `date("%Y-%m-%d")` retain Jiff's existing behavior, including
English textual names. A strftime pattern cannot be combined with `style=`. Relative date filters
keep their existing behavior.

Localized dates also follow the locale's calendar. For `th`/`th-TH`, the default is Buddhist:
2026-12-05 displays a year of 2569. Use `locale="th-u-ca-gregory"` for localized Gregorian dates.
This can change output when porting a PHP application that used Gregorian dates. Explicit strftime
patterns still use Gregorian years and English textual names: `date("%Y")` gives `2026` even when
localized `date` gives a Buddhist year. Short Thai dates retain the full Buddhist year (`5/12/2569`).

The same implementation is available without the template engine or a database:

```rust
use laravel::format::{DateStyle, Formatter};

let formatter = Formatter::new("de")?; // also works outside the application
let amount = "1234.50".parse()?;
assert_eq!(formatter.number(&amount, 2)?, "1.234,50");
assert_eq!(formatter.parse_number("1.234,50")?, amount);
let date = "2026-10-05".parse()?;
assert_eq!(formatter.date(date, DateStyle::Long)?, "5. Oktober 2026");
```

`Formatter::current()` captures the application's current locale. An existing formatter keeps
its captured locale after `lang::set_locale()`. Invalid locale syntax returns an error; data fallback
uses ICU's locale inheritance, independently of translation fallback. Identifiers with underscores,
such as `pt_BR`, are accepted. Locale data is compiled into the binary; no system ICU or runtime
data downloads are required. Experimental ICU dependencies stay behind the framework's types.

### Reading localized amounts

Use `LocalizedDecimal` for human-facing numeric input, and select the locale before decoding:

```rust
use laravel::validation::LocalizedDecimal;

#[laravel::input]
#[validate(anyone)]
struct Invoice {
    #[validate(required, decimal(2), min_value(0))]
    total: LocalizedDecimal,
}
```

In a German request, `"1.234,50"` becomes the exact decimal `1234.50`. Call `into_inner()` to
obtain `numeric::Decimal`. Numeric validation rules use the decoded decimal; errors and flashed
old input retain the submitted field path and original text. Serialization emits canonical decimal
strings. JSON numbers always use their canonical JSON interpretation, regardless of locale, and
framework request decoding preserves their full decimal precision.

Grouping is optional but must be correctly placed when supplied. For locales grouping with spaces,
ordinary space, non-breaking space, and narrow non-breaking space are accepted. Parsing rejects
currency/percent signs, exponent notation in strings, mixed separators, and trailing text. Existing
`numeric::Decimal` input remains canonical and locale-independent. Precision is limited to 1024
fractional digits for formatting; parsed numbers retain the existing Decimal input limits.

Use `numeric::Decimal` for canonical strings from `<input type="number">`, JavaScript clients,
or integrations that always use a decimal point. Use `LocalizedDecimal` for text entered according
to the selected locale. In German, localized `"1.500"` means `1500`, while canonical `"1.500"`
means the decimal `1.500`; localized `"1.5"` is invalid. JSON strings follow the destination
field's parsing rules; JSON numbers remain canonical regardless of locale.

The localized parser accepts ASCII digits alongside the locale's selected digits, including mixed
input. It treats `-` and `−` as equivalent and ignores only the directional marks U+200E, U+200F,
and U+061C. Decimal and grouping separators still follow the locale: accepting ASCII digits in
`ar_SA` does not make `"1234.5"` valid localized input.

For Thai locales (`th`, `th_TH`, `th-TH`), when ICU selects Latin digits, the parser additionally
accepts Thai digits `๐–๙`, including mixed input: `"๑,๒๓๔.๕๐"` and `"1,๒3๔.5๐"` both produce
`1234.50`. Output remains Latin by default. `th-u-nu-thai` selects Thai output and already accepts
Thai and ASCII input. Other selected systems, such as `th-u-nu-arab`, continue accepting ASCII and
their own digits without this additional Thai-digit acceptance. Separators and grouping remain
strictly locale-specific; this is not acceptance of arbitrary Unicode digits.

### Grouping and nullable columns

`number`, `currency`, and `percent` accept `grouping="auto"` (the default), `"always"`, `"never"`,
or `"min2"`. Auto follows the locale's minimum grouping preference; always groups as soon as the
primary group permits it; never omits grouping; min2 requires at least two digits before the first
group, preserving any larger locale minimum. This controls presentation only, not parsing.

```jinja
{{ amount|number(2, grouping="always") }}
{{ amount|currency("EUR", grouping="never") }}
{{ rate|percent(1, grouping="min2") }}
{{ count|number(decimals=0) }}
```

For tables needing consistent grouping, `grouping="always"` produces `1.234,50` for `1234.50`
in Italian, where auto produces `1234,50`. Rust callers can use
`Formatter::new("it")?.with_grouping(laravel::format::GroupingStrategy::Always)?`.

All three numeric filters render null and undefined values as empty, like `date`. Invalid arguments
still cause an error, even for null input. Their non-null inputs remain canonical numeric values
or strings; these filters do not parse localized strings.

ICU4X data can differ from the ICU4C data used by PHP in currency symbols, directional marks
(such as Arabic percentages), and short/medium date patterns (such as Czech and Latvian).
Byte-for-byte parity with PHP across locales is not guaranteed. `number` and `percent` intentionally
default to two decimal places; use `decimals=0` when porting views that expect whole numbers.

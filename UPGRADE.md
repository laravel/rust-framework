# Upgrade guide

Each section of this guide covers one minor version of Laravel for Rust and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the framework's public API. Cargo treats it as incompatible, so an application that requires `laravel-rust = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-rust` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

- The MiniJinja `date` filter now defaults to the current locale's long date style. Use an explicit
  strftime pattern (`date("%B %-d, %Y")`) to retain the previous English output. UTC and `tz=`
  conversion remain unchanged. Localized numbers, currencies, percentages, and input parsing are
  documented in `docs/localization.md`.

- Numeric template filters (`number`, `currency`, `percent`) render null or undefined values
  as empty. Invalid options still fail. `number` and `percent` default to two decimal places;
  use `decimals=0` to match whole-number defaults when porting Laravel/PHP views.
- Numeric filters accept `grouping="auto|always|never|min2"`. Auto preserves locale preferences;
  use `grouping="always"` for consistent table grouping, including four-digit Italian amounts.
  Grouping options affect output only. ICU4X currency symbols, directional marks, and date
  patterns may differ from PHP's ICU4C data.
- Use `numeric::Decimal` for canonical strings from number inputs or JavaScript, and
  `LocalizedDecimal` for localized text. Under German, localized `"1.500"` means `1500`
  and `"1.5"` is invalid. JSON numbers remain canonical independently of locale.

- Thai locales (`th`, `th_TH`, `th-TH`) using Latin digits now also accept Thai digits in
  `Formatter::parse_number` and `LocalizedDecimal`, including mixed Thai/ASCII input. Output,
  separators and strict grouping are unchanged. Other selected systems retain their existing
  acceptance rules; `th-u-nu-thai` continues to accept Thai and ASCII input.
- Localized Thai dates use the Buddhist calendar by default (2026 becomes 2569), unlike PHP
  code configured for Gregorian dates. Use `locale="th-u-ca-gregory"` for localized Gregorian
  output. Explicit strftime patterns retain Gregorian years and English textual names; short
  localized Thai dates retain the full Buddhist year.

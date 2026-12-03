//! Translations of the text your application shows, into the language of each request.
//!
//! Each language has a JSON file in the `lang` directory, such as `lang/es.json`, that maps
//! English text to its translation. [`get!`] translates text into the current language, which
//! `APP_LOCALE` sets and [`set_locale`] changes for one request, command, or job.
//!
//! ```no_run
//! use laravel::lang;
//!
//! lang::set_locale("es");
//!
//! let title = lang::get!("Dashboard");
//! let apples = lang::choice!("There is one apple|There are many apples", 10);
//! ```
//!
//! See [Localization](https://github.com/laravel/rust-framework/blob/0.x/docs/localization.md).

pub(crate) mod commands;

pub(crate) use laravel_core::lang::*;
pub use laravel_core::lang::{
    Count, add_lines, choice, choice_for_locale, fallback, get, get_for_locale, has, has_for_locale, is_locale, locale,
    set_fallback, set_locale, with_locale,
};

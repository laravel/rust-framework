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
//! let apples = lang::choice!("apple|apples", 3);
//! ```
//!
//! See [Localization](https://github.com/laravel/rust-framework/blob/0.x/docs/localization.md).

pub(crate) use laravel_core::lang::*;
pub use laravel_core::lang::{Count, Lines, choice, get, locale, set_locale, translations};

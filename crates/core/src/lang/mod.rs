//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::Path;

use crate::context::{Context, Internals};
use crate::embed::{Embedded, EmbeddedInternals};
use crate::str::Str;

/// Translates `text` into the current language, filling in its placeholders.
///
/// The text is the English wording, which is also the key of its translation in the language's
/// JSON file, such as `lang/es.json`. Name each placeholder's value after the placeholder, without
/// its colon. When the current language has no translation, the text is used as written.
///
/// ```no_run
/// use laravel::lang;
///
/// let name = "Taylor";
///
/// let title = lang::get!("Dashboard");
/// let greeting = lang::get!("Welcome back, :name!", name = name);
/// ```
///
/// A placeholder written with a capital, such as `:Name`, capitalizes the value's first letter,
/// and one in capitals, such as `:NAME`, capitalizes all of it.
///
/// # Panics
///
/// Panics outside the application.
#[macro_export]
#[doc(hidden)]
macro_rules! __lang_get {
    ($text:expr $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::lang::__get(
            $text,
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),*],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_get as get;

#[doc(hidden)]
#[track_caller]
#[must_use]
pub fn __get(text: &str, replacements: &[(&str, String)]) -> String {
    replace(&find(&Context::expect("lang::get!"), text), replacements)
}

/// Returns the current language, such as `en`: the one [`set_locale`] chose, or `APP_LOCALE`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn locale() -> String {
    let context = Context::expect("lang::locale");
    let chosen = context.values().locale.clone();

    chosen.unwrap_or_else(|| context.config().app.locale.clone())
}

/// Sets the language of the current request, command, or job, such as `es` or `pt_BR`.
///
/// Jobs and workflows started afterwards run in this language too, so their emails and
/// notifications are translated like the request that started them.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn set_locale(locale: impl Into<String>) {
    let locale = locale.into();

    Context::expect("lang::set_locale").change_values(|values| values.locale = Some(locale));
}

/// The application language that best matches `preferred`, a list of language tags such as
/// `es-mx` with the most preferred first, or the default language when none matches.
#[doc(hidden)]
#[must_use]
pub fn negotiate(context: &Context, preferred: &[String]) -> String {
    let default = &context.config().app.locale;
    let translations = context.part::<Translations>();
    let locales = || std::iter::once(default).chain(translations.locales.values().map(|locale| &locale.name));

    preferred
        .iter()
        .find_map(|tag| {
            if tag == "*" {
                return Some(default);
            }

            locales()
                .find(|locale| normalize(locale) == normalize(tag))
                .or_else(|| locales().find(|locale| normalize(language(locale)) == normalize(language(tag))))
        })
        .unwrap_or(default)
        .clone()
}

/// Translates `text` without filling in its placeholders. Outside the application, the text is
/// returned as written.
#[doc(hidden)]
#[must_use]
pub fn translate(text: &str) -> Cow<'_, str> {
    Context::with_current(|context| find(context, text)).unwrap_or(Cow::Borrowed(text))
}

/// Looks for a translation in the current locale, its language without the region (`pt` for
/// `pt_BR`), and then the same for the fallback locale.
fn find<'a>(context: &Context, text: &'a str) -> Cow<'a, str> {
    let translations = context.part::<Translations>();
    if translations.locales.is_empty() {
        return Cow::Borrowed(text);
    }

    let app = &context.config().app;
    let values = context.values();
    let locale = values.locale.as_deref().unwrap_or(&app.locale);
    let fallback = &app.fallback_locale;

    [locale, language(locale), fallback, language(fallback)]
        .into_iter()
        .find_map(|locale| translations.find(locale, text))
        .map_or(Cow::Borrowed(text), |translated| Cow::Owned(translated.to_owned()))
}

/// The locale without its region, such as `pt` for `pt_BR`.
fn language(locale: &str) -> &str {
    locale.split(['_', '-']).next().unwrap_or(locale)
}

/// The spelling that locales are compared by, so `pt-br` matches `pt_BR`.
fn normalize(locale: &str) -> String {
    locale.replace('-', "_").to_lowercase()
}

/// Fills in `:name` placeholders. `:Name` capitalizes the value's first letter, `:NAME` all of it,
/// and placeholders without a value stay as written.
#[doc(hidden)]
#[must_use]
pub fn replace(template: &str, replacements: &[(&str, String)]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];

        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (placeholder, after) = rest.split_at(end);
        if let Some(value) = replacement(placeholder, replacements) {
            output.push_str(&value);
        } else {
            output.push(':');
            output.push_str(placeholder);
        }
        rest = after;
    }
    output.push_str(rest);

    output
}

fn replacement<'a>(placeholder: &str, replacements: &'a [(&str, String)]) -> Option<Cow<'a, str>> {
    if let Some((_, value)) = replacements.iter().find(|(name, _)| *name == placeholder) {
        return Some(Cow::Borrowed(value));
    }

    replacements.iter().find_map(|(name, value)| {
        if placeholder == name.upper_first() {
            Some(Cow::Owned(value.upper_first()))
        } else if placeholder == name.to_uppercase() {
            Some(Cow::Owned(value.to_uppercase()))
        } else {
            None
        }
    })
}

/// Every language's translations, from the application's `lang` directory and its packages.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Translations {
    /// Each locale's translations, by its [normalized](normalize) name.
    locales: BTreeMap<String, Locale>,
}

#[derive(Debug)]
struct Locale {
    /// The locale as its file spells it, such as `pt_BR`.
    name: String,
    /// The locale's translations, by their English text.
    lines: HashMap<String, String>,
}

impl Translations {
    /// Reads the JSON files of the packages' embedded directories, in order, then of `directory`.
    /// A later file's translation of a text replaces an earlier one's.
    ///
    /// # Errors
    ///
    /// Returns an error naming a file that can't be read or isn't a JSON object of strings.
    pub fn load(directory: &Path, packages: &[Embedded], debug: bool) -> Result<Self, String> {
        let mut translations = Self::default();

        for package in packages {
            for (file, _) in package.files() {
                if let Some(locale) = locale_of(file)
                    && let Some(json) = package.read(file, debug)
                {
                    translations.add(locale, &json, &package.path(file))?;
                }
            }
        }

        let unreadable = |path: &Path, error| format!("`{}` can't be read: {error}", path.display());
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Ok(translations);
            }
            Err(error) => return Err(unreadable(directory, error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(directory, error))?;
            if let Some(locale) = entry.file_name().to_str().and_then(locale_of) {
                let path = entry.path();
                let json = std::fs::read(&path).map_err(|error| unreadable(&path, error))?;
                translations.add(locale, &json, &path)?;
            }
        }

        Ok(translations)
    }

    fn add(&mut self, locale: &str, json: &[u8], path: &Path) -> Result<(), String> {
        let lines: HashMap<String, String> = serde_json::from_slice(json)
            .map_err(|error| format!("`{}` isn't a JSON object of strings: {error}", path.display()))?;

        self.locales
            .entry(normalize(locale))
            .or_insert_with(|| Locale {
                name: locale.to_owned(),
                lines: HashMap::new(),
            })
            .lines
            .extend(lines);

        Ok(())
    }

    fn find(&self, locale: &str, text: &str) -> Option<&str> {
        self.locales
            .get(&normalize(locale))?
            .lines
            .get(text)
            .map(String::as_str)
    }
}

/// The locale that a file of a `lang` directory translates into, such as `es` for `es.json`.
fn locale_of(file: &str) -> Option<&str> {
    file.strip_suffix(".json")
        .filter(|_| !file.starts_with('.') && !file.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_fills_placeholders_and_their_capitalized_forms() {
        let replacements = [("name", "taylor".to_owned())];

        assert_eq!(
            replace(":Name, :name, :NAME: :missing :name_full", &replacements),
            "Taylor, taylor, TAYLOR: :missing :name_full"
        );
        assert_eq!(
            replace("At 10:30, a ratio of 2:", &replacements),
            "At 10:30, a ratio of 2:"
        );
    }
}

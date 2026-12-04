//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::context::{Context, Internals};
use crate::embed::{Embedded, EmbeddedInternals};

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
    ($text:expr $(,)?) => {
        $crate::lang::__translate(::std::panic::Location::caller(), $text, &[])
    };
    ($text:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::lang::__translate(
            ::std::panic::Location::caller(),
            $text,
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),+],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_get as get;

#[doc(hidden)]
pub fn __translate(
    caller: &'static std::panic::Location<'static>,
    text: impl AsRef<str>,
    replacements: &[(&str, String)],
) -> String {
    let context = Context::expect_for("lang::get!", caller);

    replace(find(&context, text.as_ref()), replacements)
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

    chosen(&context).map_or_else(|| context.config().app.locale.clone(), |locale| locale.to_string())
}

/// Sets the language of the current request, command, or job, such as `es` or `pt_BR`.
///
/// Jobs queued afterwards run in this language too, so their emails and notifications are
/// translated like the request that queued them.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn set_locale(locale: impl Into<String>) {
    choose(&Context::expect("lang::set_locale"), locale.into());
}

/// Sets the language of `context`, as a queued job does with the language it was queued in.
#[doc(hidden)]
pub fn choose(context: &Context, locale: String) {
    *context.local::<Chosen>().lock() = Some(locale.into());
}

/// The language [`set_locale`] chose for this context, if it chose one.
#[doc(hidden)]
#[must_use]
pub fn chosen(context: &Context) -> Option<Arc<str>> {
    context.local::<Chosen>().lock().clone()
}

/// The languages the application has translation files for, and its default language.
#[doc(hidden)]
#[must_use]
pub fn locales(context: &Context) -> Vec<String> {
    let default = &context.config().app.locale;
    let mut others: Vec<String> = context
        .part::<Translations>()
        .locales()
        .filter(|locale| !same_locale(locale, default))
        .map(str::to_owned)
        .collect();
    others.sort();

    std::iter::once(default.clone()).chain(others).collect()
}

/// The application language that best matches `preferred`, a list of language tags such as
/// `es-mx` with the most preferred first, or the default language when none matches.
#[doc(hidden)]
#[must_use]
pub fn negotiate(context: &Context, preferred: &[String]) -> String {
    let mut locales = locales(context);
    let found = preferred.iter().find_map(|tag| {
        if tag == "*" {
            return Some(0);
        }
        locales.iter().position(|locale| same_locale(locale, tag)).or_else(|| {
            locales
                .iter()
                .position(|locale| same_locale(language(locale), language(tag)))
        })
    });

    locales.swap_remove(found.unwrap_or(0))
}

/// Translates `text` without filling in placeholders, as validation does before it fills in a
/// message's own placeholders. Outside the application, the text is returned as written.
#[doc(hidden)]
#[must_use]
pub fn translate(text: &str) -> Cow<'_, str> {
    Context::current()
        .and_then(|context| {
            let found = find(&context, text);
            (!std::ptr::eq(found, text)).then(|| found.to_owned())
        })
        .map_or(Cow::Borrowed(text), Cow::Owned)
}

/// The translation of `text` in the current language's candidates, or `text` itself. The
/// translation is borrowed from the loaded files, so a lookup allocates nothing.
fn find<'a>(context: &'a Context, text: &'a str) -> &'a str {
    let translations = context.part::<Translations>();
    if translations.is_empty() {
        return text;
    }
    let config = &context.config().app;
    let chosen = context.local::<Chosen>();
    let chosen = chosen.lock();
    let locale = chosen.as_deref().unwrap_or(&config.locale);

    candidates(locale, &config.fallback_locale)
        .find_map(|locale| translations.find(locale, text))
        .unwrap_or(text)
}

/// The languages to look in, in order: the locale, its language without the region (`pt` for
/// `pt_BR`), and the same for the fallback locale.
fn candidates<'a>(locale: &'a str, fallback: &'a str) -> impl Iterator<Item = &'a str> {
    let all = [locale, language(locale), fallback, language(fallback)];

    (0..all.len()).filter_map(move |index| {
        let candidate = all[index];
        (!all[..index].iter().any(|earlier| same_locale(earlier, candidate))).then_some(candidate)
    })
}

fn language(locale: &str) -> &str {
    locale.split(['_', '-']).next().unwrap_or(locale)
}

/// Whether two locales name the same language, ignoring ASCII case and `-` versus `_`.
fn same_locale(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .all(|(left, right)| fold(left) == fold(right))
}

fn fold(byte: u8) -> u8 {
    if byte == b'-' { b'_' } else { byte.to_ascii_lowercase() }
}

/// Fills in `:name` placeholders. `:Name` capitalizes the value's first letter, `:NAME` all of it,
/// and placeholders without a value stay as written.
#[doc(hidden)]
#[must_use]
pub fn replace(template: &str, replacements: &[(&str, String)]) -> String {
    if replacements.is_empty() {
        return template.to_owned();
    }
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let placeholder = &rest[..end];
        match value(placeholder, replacements) {
            Some(value) => output.push_str(&value),
            None => {
                output.push(':');
                output.push_str(placeholder);
            }
        }
        rest = &rest[end..];
    }
    output.push_str(rest);

    output
}

fn value<'a>(placeholder: &str, replacements: &'a [(&str, String)]) -> Option<Cow<'a, str>> {
    if placeholder.is_empty() {
        return None;
    }
    if let Some((_, value)) = replacements.iter().find(|(name, _)| *name == placeholder) {
        return Some(Cow::Borrowed(value));
    }
    replacements.iter().find_map(|(name, value)| {
        if is_capitalized(placeholder, name) {
            Some(Cow::Owned(capitalize(value)))
        } else if is_uppercased(placeholder, name) {
            Some(Cow::Owned(value.to_uppercase()))
        } else {
            None
        }
    })
}

/// Whether `placeholder` is `name` with its first letter capitalized, as in `:Name`.
fn is_capitalized(placeholder: &str, name: &str) -> bool {
    if !name.is_ascii() {
        return placeholder == capitalize(name);
    }
    let (Some(first), Some(name_first)) = (placeholder.bytes().next(), name.bytes().next()) else {
        return false;
    };

    placeholder.len() == name.len() && first == name_first.to_ascii_uppercase() && placeholder[1..] == name[1..]
}

/// Whether `placeholder` is `name` in capitals, as in `:NAME`.
fn is_uppercased(placeholder: &str, name: &str) -> bool {
    if !name.is_ascii() {
        return placeholder == name.to_uppercase();
    }

    placeholder.len() == name.len()
        && placeholder
            .bytes()
            .zip(name.bytes())
            .all(|(placeholder, name)| placeholder == name.to_ascii_uppercase())
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

#[derive(Default)]
struct Chosen(Mutex<Option<Arc<str>>>);

impl Chosen {
    fn lock(&self) -> MutexGuard<'_, Option<Arc<str>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Every language's translations, from the application's `lang` directory and its packages.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Translations {
    /// Each locale's name and its translations by English text. An application has a handful of
    /// locales, so comparing names in place is cheaper than hashing a normalized copy.
    locales: Vec<(String, HashMap<String, String>)>,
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
            for (path, _) in package.files() {
                if let Some(locale) = json_locale(path)
                    && let Some(bytes) = package.read(path, debug)
                {
                    translations.add(locale, &bytes, &package.path(path))?;
                }
            }
        }

        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(translations),
            Err(error) => return Err(format!("`{}` can't be read: {error}", directory.display())),
        };
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .collect();
        paths.sort();
        for path in paths {
            let Some(locale) = path.file_name().and_then(|name| name.to_str()).and_then(json_locale) else {
                continue;
            };
            let bytes = std::fs::read(&path).map_err(|error| format!("`{}` can't be read: {error}", path.display()))?;
            translations.add(locale, &bytes, &path)?;
        }

        Ok(translations)
    }

    fn add(&mut self, locale: &str, bytes: &[u8], path: &Path) -> Result<(), String> {
        let lines: HashMap<String, String> = serde_json::from_slice(bytes)
            .map_err(|error| format!("`{}` isn't a JSON object of strings: {error}", path.display()))?;
        match self.locales.iter_mut().find(|(name, _)| same_locale(name, locale)) {
            Some((_, existing)) => existing.extend(lines),
            None => self.locales.push((locale.to_owned(), lines)),
        }

        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.locales.is_empty()
    }

    fn locales(&self) -> impl Iterator<Item = &str> {
        self.locales.iter().map(|(locale, _)| locale.as_str())
    }

    fn find(&self, locale: &str, text: &str) -> Option<&str> {
        self.locales
            .iter()
            .find(|(name, _)| same_locale(name, locale))
            .and_then(|(_, lines)| lines.get(text))
            .map(String::as_str)
    }
}

/// The locale a top-level JSON file holds, such as `es` for `es.json`.
fn json_locale(path: &str) -> Option<&str> {
    path.strip_suffix(".json")
        .filter(|locale| !locale.is_empty() && !locale.starts_with('.') && !locale.contains(['/', '\\']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replaced(template: &str, replacements: &[(&str, &str)]) -> String {
        let replacements: Vec<(&str, String)> = replacements
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect();

        replace(template, &replacements)
    }

    #[test]
    fn replace_fills_placeholders_and_their_capitalized_forms() {
        assert_eq!(
            replaced(":Name, :name, :NAME: :missing", &[("name", "taylor")]),
            "Taylor, taylor, TAYLOR: :missing"
        );
        assert_eq!(
            replaced("At 10:30, :name_full", &[("name", "x")]),
            "At 10:30, :name_full"
        );
        assert_eq!(replaced("Ratio 2:", &[("name", "x")]), "Ratio 2:");
    }

    #[test]
    fn candidates_drop_regions_and_repeats() {
        assert_eq!(candidates("pt_BR", "en").collect::<Vec<_>>(), ["pt_BR", "pt", "en"]);
        assert_eq!(candidates("en", "en").collect::<Vec<_>>(), ["en"]);
        assert_eq!(candidates("pt-br", "pt_BR").collect::<Vec<_>>(), ["pt-br", "pt"]);
    }

    #[test]
    fn same_locale_ignores_case_and_separators() {
        assert!(same_locale("pt_BR", "pt-br"));
        assert!(same_locale("FR-ca", "fr_CA"));
        assert!(!same_locale("pt", "pt_BR"));
        assert!(!same_locale("es", "en"));
    }

    #[test]
    fn capitalized_placeholders_match_their_names() {
        assert!(is_capitalized("Name", "name"));
        assert!(!is_capitalized("name", "name"));
        assert!(!is_capitalized("NAme", "name"));
        assert!(is_uppercased("NAME", "name"));
        assert!(is_uppercased("NAME_2", "name_2"));
        assert!(!is_uppercased("NAMe", "name"));
        assert!(!is_capitalized("Nam", "name"));
        assert_eq!(replaced(":Été :ÉTÉ", &[("été", "ok")]), ":Été :ÉTÉ");
    }

    #[test]
    fn json_locale_reads_top_level_json_files() {
        assert_eq!(json_locale("es.json"), Some("es"));
        assert_eq!(json_locale("pt_BR.json"), Some("pt_BR"));
        assert_eq!(json_locale("es/validation.json"), None);
        assert_eq!(json_locale(".json"), None);
        assert_eq!(json_locale("es.php"), None);
    }
}

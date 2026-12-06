//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::{Serialize, Serializer};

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

    replace(&find(&context, text.as_ref()), replacements)
}

/// Every translation `locale` shows, keyed by English text, to share with pages that translate in
/// the browser. A text the locale's own file doesn't translate comes from the files Laravel would
/// fall back to, in the same order as [`get!`].
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel::inertia::{self, Props, props};
/// use laravel::lang;
///
/// pub struct HandleInertiaRequests;
///
/// impl inertia::Middleware for HandleInertiaRequests {
///     async fn share(&self, _request: &Request) -> laravel::Result<Props> {
///         Ok(props! {
///             "locale" => lang::locale(),
///             "translations" => lang::translations(&lang::locale()),
///         })
///     }
/// }
/// ```
///
/// Each locale's translations are merged the first time they're asked for and shared after
/// that, so a call clones an `Arc` rather than merging again. They're sorted by English text,
/// so every server sends them in the same order. Text with plural forms is shared as written,
/// such as `"pomme|pommes"`, for the page to pick its form.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn translations(locale: &str) -> Lines {
    let context = Context::expect("lang::translations");
    let translations = context.part::<Translations>();

    translations.shared(locale, &context.config().app.fallback_locale)
}

/// A locale's translations by English text, as [`translations`] returns them. It serializes as a
/// JSON object and derefs to a `BTreeMap`.
#[derive(Clone, Debug, Default)]
pub struct Lines {
    texts: Arc<BTreeMap<String, String>>,
    sources: Arc<BTreeMap<String, String>>,
}

impl Lines {
    /// The language each translation comes from, by English text, as its file spells it, such as
    /// `fr`. It differs from the locale asked for when a text is translated by a fallback file.
    ///
    /// A page that picks plural forms must use the rule of the language that translated the text,
    /// as the server does, so share this beside the translations when a fallback can differ from
    /// the locale: `"translation_locales" => lang::translations(&locale).sources()`.
    #[must_use]
    pub fn sources(&self) -> &BTreeMap<String, String> {
        &self.sources
    }
}

impl std::ops::Deref for Lines {
    type Target = BTreeMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.texts
    }
}

impl Serialize for Lines {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.texts.serialize(serializer)
    }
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
    *context
        .local::<Chosen>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(locale.into());
}

/// The language [`set_locale`] chose for this context, if it chose one.
#[doc(hidden)]
#[must_use]
pub fn chosen(context: &Context) -> Option<Arc<str>> {
    context
        .local::<Chosen>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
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
    Context::current().map_or(Cow::Borrowed(text), |context| match find(&context, text) {
        Cow::Owned(translated) => Cow::Owned(translated),
        Cow::Borrowed(_) => Cow::Borrowed(text),
    })
}

fn find<'a>(context: &Context, text: &'a str) -> Cow<'a, str> {
    let translations = context.part::<Translations>();
    if translations.is_empty() {
        return Cow::Borrowed(text);
    }
    let config = &context.config().app;
    let chosen = chosen(context);
    let locale = chosen.as_deref().unwrap_or(&config.locale);

    candidates(locale, &config.fallback_locale)
        .find_map(|locale| translations.find(locale, text))
        .map_or(Cow::Borrowed(text), |translated| Cow::Owned(translated.to_owned()))
}

/// The languages to look in, in order: the locale, its language without the region (`pt` for
/// `pt_BR`), and the same for the fallback locale.
fn candidates<'a>(locale: &'a str, fallback: &'a str) -> impl Iterator<Item = &'a str> {
    let mut seen: Vec<&str> = Vec::with_capacity(4);
    [locale, language(locale), fallback, language(fallback)]
        .into_iter()
        .filter(move |candidate| {
            let new = !seen.iter().any(|earlier| same_locale(earlier, candidate));
            seen.push(candidate);
            new
        })
}

fn language(locale: &str) -> &str {
    locale.split(['_', '-']).next().unwrap_or(locale)
}

/// Whether two locales name the same language, ignoring case and `-` versus `_`.
fn same_locale(left: &str, right: &str) -> bool {
    normalize(left) == normalize(right)
}

fn normalize(locale: &str) -> String {
    locale.replace('-', "_").to_lowercase()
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
        if placeholder == capitalize(name) {
            Some(Cow::Owned(capitalize(value)))
        } else if placeholder == name.to_uppercase() {
            Some(Cow::Owned(value.to_uppercase()))
        } else {
            None
        }
    })
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

#[derive(Default)]
struct Chosen(Mutex<Option<Arc<str>>>);

/// Every language's translations, from the application's `lang` directory and its packages.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Translations {
    /// Translations by normalized locale, then by English text.
    locales: HashMap<String, Locale>,
}

#[derive(Debug)]
struct Locale {
    name: String,
    lines: HashMap<String, String>,
    shared: OnceLock<Lines>,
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
        self.locales
            .entry(normalize(locale))
            .or_insert_with(|| Locale {
                name: locale.to_owned(),
                lines: HashMap::new(),
                shared: OnceLock::new(),
            })
            .lines
            .extend(lines);

        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.locales.is_empty()
    }

    fn locales(&self) -> impl Iterator<Item = &str> {
        self.locales.values().map(|locale| locale.name.as_str())
    }

    fn find(&self, locale: &str, text: &str) -> Option<&str> {
        self.locale(locale)
            .and_then(|locale| locale.lines.get(text))
            .map(String::as_str)
    }

    fn locale(&self, name: &str) -> Option<&Locale> {
        self.locales.get(&normalize(name))
    }

    /// The lines `locale` shows: those of its first candidate with a file, merged over the
    /// candidates after it. A later candidate of `locale` is a later candidate of that file's
    /// locale too, so each file's merged lines serve every locale that reaches it first.
    fn shared(&self, locale: &str, fallback: &str) -> Lines {
        let Some(first) = candidates(locale, fallback).find_map(|candidate| self.locale(candidate)) else {
            return Lines::default();
        };

        first
            .shared
            .get_or_init(|| {
                let chain: Vec<&Locale> = candidates(&first.name, fallback)
                    .filter_map(|candidate| self.locale(candidate))
                    .collect();
                let mut texts = BTreeMap::new();
                let mut sources = BTreeMap::new();
                for locale in chain.iter().rev() {
                    for (text, line) in &locale.lines {
                        texts.insert(text.clone(), line.clone());
                        sources.insert(text.clone(), locale.name.clone());
                    }
                }

                Lines {
                    texts: Arc::new(texts),
                    sources: Arc::new(sources),
                }
            })
            .clone()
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
    fn shared_lines_remember_the_language_that_translated_each_text() {
        let mut translations = Translations::default();
        let path = Path::new("lang");
        translations
            .add("en", br#"{"note|notes": "note|notes"}"#, path)
            .unwrap();
        translations
            .add("fr", br#"{"note|notes": "note|notes", "Hi": "Salut"}"#, path)
            .unwrap();

        let english = translations.shared("en", "fr");
        assert_eq!(english.sources().get("note|notes").map(String::as_str), Some("en"));
        assert_eq!(english.sources().get("Hi").map(String::as_str), Some("fr"));
        assert_eq!(
            serde_json::to_string(&english).unwrap(),
            r#"{"Hi":"Salut","note|notes":"note|notes"}"#
        );

        let french = translations.shared("fr", "en");
        assert_eq!(french.sources().get("note|notes").map(String::as_str), Some("fr"));
    }

    #[test]
    fn candidates_drop_regions_and_repeats() {
        assert_eq!(candidates("pt_BR", "en").collect::<Vec<_>>(), ["pt_BR", "pt", "en"]);
        assert_eq!(candidates("en", "en").collect::<Vec<_>>(), ["en"]);
        assert_eq!(candidates("pt-br", "pt_BR").collect::<Vec<_>>(), ["pt-br", "pt"]);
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

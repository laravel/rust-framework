//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use crate::context::{Context, Internals};
use crate::embed::{Embedded, EmbeddedInternals};

mod plural;

pub use plural::Count;

/// The language application text is written in, whose plural rule applies when no file
/// translates a text.
const SOURCE_LOCALE: &str = "en";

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

/// Translates `text` into the current language and picks its form for `count`.
///
/// The forms are separated by `|`, such as `"apple|apples"`, and the language's plural rule picks
/// one by its position using the absolute count: English and Spanish use the first form for one, and French for zero and
/// one, while Russian and Polish have three forms. A form may start with a condition that picks
/// it for an exact count, `{0}`, or a range, `[2,19]` or `[20,*]`, before the rule applies.
/// `:count` is replaced by the count unless you give it another value.
///
/// ```no_run
/// use laravel::lang;
///
/// let items = vec!["mug", "shirt"];
///
/// let apples = lang::choice!("apple|apples", 3);
/// let cart = lang::choice!("{0} Your cart is empty|{1} :count item|[2,*] :count items", items.len());
/// let owned = lang::choice!(":name has one apple|:name has :count apples", &items, name = "Taylor");
/// ```
///
/// The count may be an integer or float, or a collection such as an array, slice, `Vec` or map,
/// whose length is the count. Counts use double precision, so integers beyond 2⁵³ may be rounded.
///
/// # Panics
///
/// Panics outside the application.
#[macro_export]
#[doc(hidden)]
macro_rules! __lang_choice {
    ($text:expr, $count:expr $(,)?) => {
        $crate::lang::__choose(::std::panic::Location::caller(), $text, &$count, &[])
    };
    ($text:expr, $count:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::lang::__choose(
            ::std::panic::Location::caller(),
            $text,
            &$count,
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),+],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_choice as choice;

#[doc(hidden)]
pub fn __translate(
    caller: &'static std::panic::Location<'static>,
    text: impl AsRef<str>,
    replacements: &[(&str, String)],
) -> String {
    let context = Context::expect_for("lang::get!", caller);

    replace(&find(&context, text.as_ref()), replacements)
}

#[doc(hidden)]
pub fn __choose<C: Count + ?Sized>(
    caller: &'static std::panic::Location<'static>,
    text: impl AsRef<str>,
    count: &C,
    replacements: &[(&str, String)],
) -> String {
    let text = text.as_ref();
    let count = count.count();

    let context = Context::expect_for("lang::choice!", caller);

    choose_in(&context, text, count, replacements)
}

/// Translates `text`, picks its form for `count`, and fills in its placeholders, as templates'
/// `trans_choice` does. Outside the application, the text's forms follow English's rule.
#[doc(hidden)]
#[must_use]
pub fn translate_choice(text: &str, count: f64, replacements: &[(&str, String)]) -> String {
    Context::current().map_or_else(
        || fill(plural::choose(text, count, SOURCE_LOCALE), replacements, Some(count)),
        |context| choose_in(&context, text, count, replacements),
    )
}

/// Picks the form of `text`'s translation by the plural rule of the language that translated
/// it, or English's when the text is shown as written.
fn choose_in(context: &Context, text: &str, count: f64, replacements: &[(&str, String)]) -> String {
    let (locale, line) = find_line(context, text).unwrap_or((SOURCE_LOCALE, text));

    fill(plural::choose(line, count, locale), replacements, Some(count))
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
    find_line(context, text).map_or(Cow::Borrowed(text), |(_, line)| Cow::Owned(line.to_owned()))
}

fn find_line<'a>(context: &'a Context, text: &str) -> Option<(&'a str, &'a str)> {
    let translations = context.part::<Translations>();
    if translations.is_empty() {
        return None;
    }
    let config = &context.config().app;
    let chosen = chosen(context);
    let locale = chosen.as_deref().unwrap_or(&config.locale);

    candidates(locale, &config.fallback_locale).find_map(|locale| translations.find(locale, text))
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
    fill(template, replacements, None)
}

fn fill(template: &str, replacements: &[(&str, String)], count: Option<f64>) -> String {
    if replacements.is_empty() && count.is_none() {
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
        match value(placeholder, replacements).or_else(|| counted(placeholder, count)) {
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

/// The count for a `:count` placeholder in any of its capitalizations.
fn counted(placeholder: &str, count: Option<f64>) -> Option<Cow<'static, str>> {
    let count = count?;
    ["count", "Count", "COUNT"]
        .contains(&placeholder)
        .then(|| Cow::Owned(count_text(count)))
}

/// Writes a count the way people read it: `3` for a whole number, `1.5` otherwise.
#[expect(clippy::cast_possible_truncation, reason = "a whole number below 2^53 fits in i64")]
fn count_text(count: f64) -> String {
    if count.fract() == 0.0 && count.abs() < 9_007_199_254_740_992.0 {
        (count as i64).to_string()
    } else {
        count.to_string()
    }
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
    locales: HashMap<String, (String, HashMap<String, String>)>,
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
            .or_insert_with(|| (locale.to_owned(), HashMap::new()))
            .1
            .extend(lines);

        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.locales.is_empty()
    }

    fn locales(&self) -> impl Iterator<Item = &str> {
        self.locales.values().map(|(locale, _)| locale.as_str())
    }

    fn find(&self, locale: &str, text: &str) -> Option<(&str, &str)> {
        self.locales
            .get(&normalize(locale))
            .and_then(|(name, lines)| lines.get(text).map(|line| (name.as_str(), line.as_str())))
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
    fn json_locale_reads_top_level_json_files() {
        assert_eq!(json_locale("es.json"), Some("es"));
        assert_eq!(json_locale("pt_BR.json"), Some("pt_BR"));
        assert_eq!(json_locale("es/validation.json"), None);
        assert_eq!(json_locale(".json"), None);
        assert_eq!(json_locale("es.php"), None);
    }
}

//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use serde::{Serialize, Serializer};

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
/// one by its position: English and Spanish use the first form for one, and French for zero and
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
/// The count may be any integer or float, or a collection such as an array, slice, `Vec` or map,
/// whose length is the count.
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

    replace(find(&context, text.as_ref()), replacements)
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
    let (line, locale) = find_line(context, text);

    fill(
        plural::choose(line, count, locale.unwrap_or(SOURCE_LOCALE)),
        replacements,
        Some(count),
    )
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
pub struct Lines(Arc<BTreeMap<String, String>>);

impl std::ops::Deref for Lines {
    type Target = BTreeMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Serialize for Lines {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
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
    find_line(context, text).0
}

/// The translation of `text` with the locale of the file it came from, or `text` and `None`.
fn find_line<'a>(context: &'a Context, text: &'a str) -> (&'a str, Option<&'a str>) {
    let translations = context.part::<Translations>();
    if translations.is_empty() {
        return (text, None);
    }
    let config = &context.config().app;
    let chosen = context.local::<Chosen>();
    let chosen = chosen.lock();
    let locale = chosen.as_deref().unwrap_or(&config.locale);

    candidates(locale, &config.fallback_locale)
        .find_map(|locale| translations.find(locale, text))
        .map_or((text, None), |(locale, line)| (line, Some(locale)))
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
    fill(template, replacements, None)
}

/// Fills in placeholders, with `:count` from `count` when `replacements` doesn't name it.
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
        if is_capitalized(placeholder, name) {
            Some(Cow::Owned(capitalize(value)))
        } else if is_uppercased(placeholder, name) {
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
    locales: Vec<Locale>,
}

#[derive(Debug)]
struct Locale {
    name: String,
    lines: HashMap<String, String>,
    /// The lines with the ones of the locales it falls back to, built when first shared.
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
        match self
            .locales
            .iter_mut()
            .find(|existing| same_locale(&existing.name, locale))
        {
            Some(existing) => existing.lines.extend(lines),
            None => self.locales.push(Locale {
                name: locale.to_owned(),
                lines,
                shared: OnceLock::new(),
            }),
        }

        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.locales.is_empty()
    }

    fn locales(&self) -> impl Iterator<Item = &str> {
        self.locales.iter().map(|locale| locale.name.as_str())
    }

    /// The translation of `text` in `locale`, with the locale's name as its file spells it.
    fn find(&self, locale: &str, text: &str) -> Option<(&str, &str)> {
        let locale = self.locale(locale)?;

        locale.lines.get(text).map(|line| (locale.name.as_str(), line.as_str()))
    }

    fn locale(&self, name: &str) -> Option<&Locale> {
        self.locales.iter().find(|locale| same_locale(&locale.name, name))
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
                let mut merged = BTreeMap::new();
                for locale in chain.iter().rev() {
                    merged.extend(locale.lines.iter().map(|(text, line)| (text.clone(), line.clone())));
                }

                Lines(Arc::new(merged))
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

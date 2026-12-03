//! `laravel::lang`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::SystemTime;

use serde_json::{Map, Value};

use crate::context::{Context, Internals};
use crate::embed::{Embedded, EmbeddedInternals};

mod plural;

pub use self::plural::Count;
#[doc(hidden)]
pub use self::plural::{Number, plural_index, select};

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

/// Translates `text` into `locale` instead of the current language, as [`get!`] does otherwise.
///
/// ```no_run
/// use laravel::lang;
///
/// let greeting = lang::get_for_locale!("es", "Welcome back, :name!", name = "Taylor");
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[macro_export]
#[doc(hidden)]
macro_rules! __lang_get_for_locale {
    ($locale:expr, $text:expr $(,)?) => {
        $crate::lang::__translate_for(::std::panic::Location::caller(), &$locale, $text, &[])
    };
    ($locale:expr, $text:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::lang::__translate_for(
            ::std::panic::Location::caller(),
            &$locale,
            $text,
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),+],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_get_for_locale as get_for_locale;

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
pub fn __translate_for(
    caller: &'static std::panic::Location<'static>,
    locale: &dyn AsRef<str>,
    text: impl AsRef<str>,
    replacements: &[(&str, String)],
) -> String {
    let context = Context::expect_for("lang::get_for_locale!", caller);
    let text = text.as_ref();
    let line = line(&context, text, locale.as_ref()).unwrap_or_else(|| text.to_owned());

    replace(&line, replacements)
}

/// Translates `text` into the current language, choosing its form for `count`.
///
/// The text holds its forms separated by `|`, such as `"There is one apple|There are many
/// apples"`, and so does its translation. A form may start with the counts it's for: `{0}` for
/// exactly zero, or `[1,19]` and `[20,*]` for a range. Otherwise the language's plural rule picks
/// the form, such as the first for one and the second for any other count in English. The
/// `:count` placeholder holds the count, and other placeholders are filled in as with [`get!`].
///
/// ```no_run
/// use laravel::lang;
///
/// let apples = lang::choice!("{0} There are none|{1} There is one|[2,*] There are :count", 10);
/// let ago = lang::choice!("{1} :value minute ago|[2,*] :value minutes ago", 5, value = 5);
/// ```
///
/// The count may be any integer or float, or a collection such as a `Vec`, which counts its items.
///
/// # Panics
///
/// Panics outside the application.
#[macro_export]
#[doc(hidden)]
macro_rules! __lang_choice {
    ($text:expr, $count:expr $(,)?) => {
        $crate::lang::__choice(
            ::std::panic::Location::caller(),
            ::std::option::Option::None,
            $text,
            $crate::lang::Count::__number(&$count),
            &[],
        )
    };
    ($text:expr, $count:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::lang::__choice(
            ::std::panic::Location::caller(),
            ::std::option::Option::None,
            $text,
            $crate::lang::Count::__number(&$count),
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),+],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_choice as choice;

/// Translates `text` into `locale` and chooses its form for `count`, as [`choice!`] does in the
/// current language.
///
/// ```no_run
/// use laravel::lang;
///
/// let apples = lang::choice_for_locale!("es", "There is one apple|There are many apples", 10);
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[macro_export]
#[doc(hidden)]
macro_rules! __lang_choice_for_locale {
    ($locale:expr, $text:expr, $count:expr $(,)?) => {
        $crate::lang::__choice(
            ::std::panic::Location::caller(),
            ::std::option::Option::Some(&$locale),
            $text,
            $crate::lang::Count::__number(&$count),
            &[],
        )
    };
    ($locale:expr, $text:expr, $count:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::lang::__choice(
            ::std::panic::Location::caller(),
            ::std::option::Option::Some(&$locale),
            $text,
            $crate::lang::Count::__number(&$count),
            &[$((::std::stringify!($name), ::std::string::ToString::to_string(&$value))),+],
        )
    };
}

#[doc(inline)]
pub use crate::__lang_choice_for_locale as choice_for_locale;

#[doc(hidden)]
pub fn __choice(
    caller: &'static std::panic::Location<'static>,
    locale: Option<&dyn AsRef<str>>,
    text: impl AsRef<str>,
    count: Number,
    replacements: &[(&str, String)],
) -> String {
    let context = Context::expect_for("lang::choice!", caller);
    let locale = locale.map_or_else(|| current(&context), |locale| locale.as_ref().to_owned());
    let (line, locale) = line_for_choice(&context, text.as_ref(), &locale);

    choose_and_replace(&line, &locale, count, replacements)
}

/// Translates `text` and chooses its form for `count`, as [`choice!`] does. Outside the
/// application, the text's own forms are chosen with English rules.
#[doc(hidden)]
#[must_use]
pub fn pluralize(text: &str, count: Number, replacements: &[(&str, String)]) -> String {
    let (line, locale) = Context::current().map_or_else(
        || (text.to_owned(), "en".to_owned()),
        |context| line_for_choice(&context, text, &current(&context)),
    );

    choose_and_replace(&line, &locale, count, replacements)
}

/// Chooses the form of `line` for `count` and fills in its placeholders, with the count for
/// `:count` unless a replacement names it.
fn choose_and_replace(line: &str, locale: &str, count: Number, replacements: &[(&str, String)]) -> String {
    let mut replacements = replacements.to_vec();
    if !replacements.iter().any(|(name, _)| *name == "count") {
        replacements.push(("count", count.to_string()));
    }

    replace(&select(line, count, locale), &replacements)
}

/// The translation of `text` and the locale whose plural rule chooses its form: the locale whose
/// file translates it, or the fallback locale when `locale` has no translation, as in Laravel
/// Classic.
fn line_for_choice(context: &Context, text: &str, locale: &str) -> (String, String) {
    refresh(context);
    match lookup(context, text, locale, true, |locale, line| {
        (line.to_owned(), locale.to_owned())
    }) {
        Some(found) => found,
        None => (
            missing(context, text, locale).unwrap_or_else(|| text.to_owned()),
            fallback_of(context),
        ),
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
    current(&Context::expect("lang::locale"))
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
    let context = Context::expect("lang::set_locale");
    let locale = locale.into();
    if let Ok(scoped) = SCOPED.try_with(Arc::clone) {
        *scoped.lock().unwrap_or_else(PoisonError::into_inner) = locale.into();
        return;
    }

    choose(&context, locale);
}

tokio::task_local! {
    /// The language [`with_locale`] runs a future in. [`set_locale`] changes it within the future.
    static SCOPED: Scoped;
}

/// The language of a [`with_locale`] future.
#[doc(hidden)]
pub type Scoped = Arc<Mutex<Arc<str>>>;

/// Runs `future` in `locale`, then returns to the current language, as Laravel Classic's
/// `App::withLocale` does. Other futures of the request, such as its other tasks, keep their
/// language.
///
/// ```no_run
/// use laravel::lang;
///
/// # async fn example() {
/// let subject = lang::with_locale("es", async { lang::get!("Your order has shipped.") }).await;
/// # }
/// ```
pub async fn with_locale<F: Future>(locale: impl Into<String>, future: F) -> F::Output {
    SCOPED.scope(Arc::new(Mutex::new(locale.into().into())), future).await
}

/// Runs `function` in `locale`, or in the current language when there is none, as code that
/// builds a message for a recipient does.
#[doc(hidden)]
pub fn with_locale_sync<R>(locale: Option<String>, function: impl FnOnce() -> R) -> R {
    match locale {
        Some(locale) => SCOPED.sync_scope(Arc::new(Mutex::new(locale.into())), function),
        None => function(),
    }
}

/// The [`with_locale`] language the caller runs in, which a spawned task keeps.
#[doc(hidden)]
#[must_use]
pub fn scoped() -> Option<Scoped> {
    SCOPED.try_with(Arc::clone).ok()
}

/// Runs `future` in the [`with_locale`] language of the code that creates it, wherever it is
/// polled. Every place that starts a task in the caller's context wraps the task with it.
#[doc(hidden)]
pub fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    in_scope(scoped(), future)
}

/// Runs `future` in the [`with_locale`] language of the task that spawned it.
#[doc(hidden)]
pub async fn in_scope<F: Future>(scoped: Option<Scoped>, future: F) -> F::Output {
    match scoped {
        Some(scoped) => SCOPED.scope(scoped, future).await,
        None => future.await,
    }
}

/// Runs `function` in the [`with_locale`] language of the task that started it.
#[doc(hidden)]
pub fn in_scope_sync<R>(scoped: Option<Scoped>, function: impl FnOnce() -> R) -> R {
    match scoped {
        Some(scoped) => SCOPED.sync_scope(scoped, function),
        None => function(),
    }
}

/// Returns the language used when the current language has no translation for a text: the one
/// [`set_fallback`] chose, or `APP_FALLBACK_LOCALE`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn fallback() -> String {
    fallback_of(&Context::expect("lang::fallback"))
}

/// Sets the fallback language of the current request, command, or job. Unlike the language, a
/// job doesn't keep the fallback language of the code that queued it, as in Laravel Classic.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn set_fallback(locale: impl Into<String>) {
    *Context::expect("lang::set_fallback")
        .local::<ChosenFallback>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(locale.into().into());
}

/// Whether the current language is `locale`, ignoring case and `-` versus `_`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn is_locale(locale: &str) -> bool {
    same_locale(&current(&Context::expect("lang::is_locale")), locale)
}

/// Whether `text` has a translation in the current language or the fallback language.
///
/// A translation that only repeats the text doesn't count, unless the current language's own
/// file has it, as in Laravel Classic.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn has(text: &str) -> bool {
    let context = Context::expect("lang::has");
    let locale = current(&context);

    exists(&context, text, &locale, true)
}

/// Whether `text` has a translation in `locale`, without looking in the fallback language.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn has_for_locale(locale: &str, text: &str) -> bool {
    exists(&Context::expect("lang::has_for_locale"), text, locale, false)
}

/// Adds translations to `locale` while the application runs, such as ones an administrator
/// edits. They replace the files' translations of the same text.
///
/// ```no_run
/// use laravel::lang;
///
/// lang::add_lines("es", [("Dashboard", "Panel")]);
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn add_lines<K: Into<String>, V: Into<String>>(locale: &str, lines: impl IntoIterator<Item = (K, V)>) {
    Context::expect("lang::add_lines")
        .part::<Translations>()
        .extend(locale, lines.into_iter().map(|(text, line)| (text.into(), line.into())));
}

fn exists(context: &Context, text: &str, locale: &str, fallback: bool) -> bool {
    refresh(context);
    if context.part::<Translations>().files().find(locale, text).is_some() {
        return true;
    }

    lookup(context, text, locale, fallback, |_, line| line != text).unwrap_or(false)
}

/// The current language: the one [`set_locale`] chose, or `APP_LOCALE`.
fn current(context: &Context) -> String {
    chosen(context).map_or_else(|| context.config().app.locale.clone(), |locale| locale.to_string())
}

fn fallback_of(context: &Context) -> String {
    chosen_fallback(context).map_or_else(
        || context.config().app.fallback_locale.clone(),
        |locale| locale.to_string(),
    )
}

/// The fallback language [`set_fallback`] chose for this context, if it chose one.
fn chosen_fallback(context: &Context) -> Option<Arc<str>> {
    context
        .local::<ChosenFallback>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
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
    if let Ok(scoped) = SCOPED.try_with(|scoped| scoped.lock().unwrap_or_else(PoisonError::into_inner).clone()) {
        return Some(scoped);
    }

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
    refresh(context);
    let default = &context.config().app.locale;
    let mut others: Vec<String> = context
        .part::<Translations>()
        .locales()
        .into_iter()
        .filter(|locale| !same_locale(locale, default))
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

/// The translation of `key` in the current or fallback language, without the missing
/// translation handler, as validation reads the `validation.values` short keys.
#[doc(hidden)]
#[must_use]
pub fn find_line(key: &str) -> Option<String> {
    let context = Context::current()?;
    refresh(&context);
    let chosen = chosen(&context);
    let locale = chosen.as_deref().unwrap_or(&context.config().app.locale);

    lookup(&context, key, locale, true, |_, line| line.to_owned())
}

fn find<'a>(context: &Context, text: &'a str) -> Cow<'a, str> {
    let chosen = chosen(context);
    let locale = chosen.as_deref().unwrap_or(&context.config().app.locale);

    line(context, text, locale).map_or(Cow::Borrowed(text), Cow::Owned)
}

/// The translation of `text` in `locale` or the fallback language, or else the one the missing
/// translation handler gives.
fn line(context: &Context, text: &str, locale: &str) -> Option<String> {
    refresh(context);

    lookup(context, text, locale, true, |_, line| line.to_owned()).or_else(|| missing(context, text, locale))
}

/// Calls `found` with the first translation of `text` among `locale`'s candidates, and with
/// `fallback` the fallback language's, and the locale it was found in. It borrows the lines, so
/// only `found` copies what it keeps.
fn lookup<R>(
    context: &Context,
    text: &str,
    locale: &str,
    fallback: bool,
    found: impl FnOnce(&str, &str) -> R,
) -> Option<R> {
    let translations = context.part::<Translations>();
    let chosen = fallback.then(|| chosen_fallback(context)).flatten();
    let fallback_locale = match &chosen {
        Some(chosen) => &**chosen,
        None if fallback => context.config().app.fallback_locale.as_str(),
        None => locale,
    };
    // The callback runs before the files are locked, so it may translate text itself.
    let determined = translations
        .handlers
        .locales
        .as_ref()
        .filter(|_| fallback)
        .map(|determine| determine(candidates(locale, fallback_locale).map(str::to_owned).collect()));

    let files = translations.files();
    if files.locales.is_empty() && files.groups.is_empty() {
        return None;
    }
    // An empty text translation stops the lookup and shows the text, while an empty short key is
    // an empty line, as in Laravel Classic.
    let line = |locale: &str| match files.find(locale, text) {
        Some("") => Some(text),
        Some(line) => Some(line),
        None => files.short(locale, text),
    };
    let (locale, line) = match &determined {
        Some(locales) => locales
            .iter()
            .find_map(|locale| Some((locale.as_str(), line(locale)?)))?,
        None => candidates(locale, fallback_locale).find_map(|locale| Some((locale, line(locale)?)))?,
    };

    Some(found(locale, line))
}

thread_local! {
    /// Whether the missing translation handler is running, so text it translates doesn't call it
    /// again.
    static HANDLING_MISSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The line the missing translation handler gives for `text`, if one is registered.
fn missing(context: &Context, text: &str, locale: &str) -> Option<String> {
    let handler = context.part::<Translations>().handlers.missing.clone()?;
    if HANDLING_MISSING.get() {
        return None;
    }
    HANDLING_MISSING.set(true);
    let line = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(text, locale)));
    HANDLING_MISSING.set(false);

    line.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The languages to look in, in order: the locale, the locale without each of its trailing parts
/// (`zh_Hant` then `zh` for `zh_Hant_TW`), and the same for the fallback locale.
fn candidates<'a>(locale: &'a str, fallback: &'a str) -> impl Iterator<Item = &'a str> {
    let mut seen: Vec<&str> = Vec::with_capacity(6);
    parents(locale).chain(parents(fallback)).filter(move |candidate| {
        let new = !seen.iter().any(|earlier| same_locale(earlier, candidate));
        seen.push(candidate);
        new
    })
}

/// The locale, then the locale without each of its trailing parts.
fn parents(locale: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(locale), |locale| {
        locale.rfind(['_', '-']).map(|end| &locale[..end])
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
    // A one-letter name capitalizes the same both ways, and Classic gives it the uppercase value.
    replacements.iter().find_map(|(name, value)| {
        if placeholder == name.to_uppercase() {
            Some(Cow::Owned(value.to_uppercase()))
        } else if placeholder == capitalize(name) {
            Some(Cow::Owned(capitalize(value)))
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

#[derive(Default)]
struct ChosenFallback(Mutex<Option<Arc<str>>>);

/// Whether this request, command, or job already checked the files for edits in debug mode.
#[derive(Default)]
struct Refreshed(AtomicBool);

/// In debug mode, reads the files again if one changed, once per request, command, or job, so a
/// page that translates many texts checks the files once.
fn refresh(context: &Context) {
    let translations = context.part::<Translations>();
    if translations.source.debug && !context.local::<Refreshed>().0.swap(true, Ordering::Relaxed) {
        translations.refresh();
    }
}

type MissingHandler = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;
type LocalesHandler = Arc<dyn Fn(Vec<String>) -> Vec<String> + Send + Sync>;

/// The callbacks a service provider registers to change how text is translated.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct Handlers {
    missing: Option<MissingHandler>,
    locales: Option<LocalesHandler>,
}

impl Handlers {
    /// Gives the line for a text that no language translates, from the text and the locale.
    pub fn missing(&mut self, handler: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.missing = Some(Arc::new(handler));
    }

    /// Orders the locales a text is looked up in, from the default order.
    pub fn locales(&mut self, handler: impl Fn(Vec<String>) -> Vec<String> + Send + Sync + 'static) {
        self.locales = Some(Arc::new(handler));
    }
}

impl fmt::Debug for Handlers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Handlers")
            .field("missing", &self.missing.is_some())
            .field("locales", &self.locales.is_some())
            .finish()
    }
}

/// Every language's translations, from the application's `lang` directory and its packages.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Translations {
    files: RwLock<Files>,
    /// The lines [`add_lines`] added, which a reload keeps: the locale and line of each normalized
    /// locale and text, so adding a line again replaces it.
    added: Mutex<HashMap<(String, String), (String, String)>>,
    source: Source,
    handlers: Handlers,
}

/// What the files hold.
#[derive(Debug, Default)]
struct Files {
    /// Translations by normalized locale, then by English text.
    locales: HashMap<String, (String, HashMap<String, String>)>,
    /// The files in each language's directory by normalized locale, then by file name, for short
    /// keys such as `orders.shipped`.
    groups: HashMap<String, HashMap<String, Map<String, Value>>>,
    /// The locales of the application's own files, which it answers requests in.
    application: Vec<String>,
    /// The files' sizes and times, which tell a reload in debug mode that a file changed.
    stamps: Vec<(PathBuf, Option<SystemTime>, u64)>,
}

/// Where the files are, to read them again in debug mode.
#[derive(Debug, Default)]
struct Source {
    directory: PathBuf,
    packages: Vec<Embedded>,
    debug: bool,
}

impl Translations {
    /// Reads the JSON files of the packages' embedded directories, in order, then of `directory`.
    /// A later file's translation of a text replaces an earlier one's. In debug mode, the files
    /// are read again when one changes, so edits show without a restart.
    ///
    /// # Errors
    ///
    /// Returns an error naming a file that can't be read or isn't a JSON object of strings.
    pub fn load(directory: &Path, packages: &[Embedded], debug: bool) -> Result<Self, String> {
        let source = Source {
            directory: directory.to_owned(),
            packages: packages.to_vec(),
            debug,
        };

        Ok(Self {
            files: RwLock::new(source.read()?),
            added: Mutex::default(),
            source,
            handlers: Handlers::default(),
        })
    }

    /// Uses the callbacks a service provider registered.
    #[must_use]
    pub fn with_handlers(mut self, handlers: Handlers) -> Self {
        self.handlers = handlers;
        self
    }

    fn extend(&self, locale: &str, lines: impl IntoIterator<Item = (String, String)>) {
        let lines: Vec<(String, String)> = lines.into_iter().collect();
        // Like `refresh`, take the files' lock before `added`, so the two never wait on each other.
        let mut files = self.files.write().unwrap_or_else(PoisonError::into_inner);
        self.added.lock().unwrap_or_else(PoisonError::into_inner).extend(
            lines
                .iter()
                .map(|(text, line)| ((normalize(locale), text.clone()), (locale.to_owned(), line.clone()))),
        );
        files.extend(locale, lines);
    }

    /// In debug mode, reads the files again when one was added, removed, or changed since they
    /// were read. A file that can't be read keeps the earlier translations and logs an error.
    fn refresh(&self) {
        if !self.source.debug {
            return;
        }
        let stamps = self.source.stamps();
        if self.files.read().unwrap_or_else(PoisonError::into_inner).stamps == stamps {
            return;
        }

        let mut files = self.files.write().unwrap_or_else(PoisonError::into_inner);
        // Another lookup may have read the files while this one waited for the lock.
        if files.stamps == stamps {
            return;
        }
        match self.source.read() {
            Ok(mut read) => {
                for ((_, text), (locale, line)) in self.added.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                    read.extend(locale, [(text.clone(), line.clone())]);
                }
                *files = read;
            }
            Err(error) => {
                tracing::error!("the application's translations are invalid: {error}");
                files.stamps = stamps;
            }
        }
    }

    fn files(&self) -> std::sync::RwLockReadGuard<'_, Files> {
        self.files.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The locales of the application's own files. A package's files translate its text into
    /// more languages, but the application doesn't speak them.
    fn locales(&self) -> Vec<String> {
        self.files
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .application
            .clone()
    }
}

impl Files {
    /// Adds a file's translations: a text file's, such as `es.json` or `es.orders.json`, or else a
    /// short key file's, such as `es/orders.json`, which may nest objects and which only short keys
    /// such as `orders.status.shipped` read.
    fn add(&mut self, locale: &str, bytes: &[u8], path: &Path, group: Option<&str>) -> Result<(), String> {
        let Some(group) = group else {
            let lines: HashMap<String, String> = serde_json::from_slice(bytes)
                .map_err(|error| format!("`{}` isn't a JSON object of strings: {error}", path.display()))?;
            self.extend(locale, lines);

            return Ok(());
        };

        let invalid = |error: &dyn fmt::Display| {
            format!(
                "`{}` isn't a JSON object of strings and objects of strings: {error}",
                path.display()
            )
        };
        let lines: Map<String, Value> = serde_json::from_slice(bytes).map_err(|error| invalid(&error))?;
        if let Some(key) = nested_non_string(&lines) {
            return Err(invalid(&format!("`{key}` isn't a string or an object")));
        }
        merge(
            self.groups
                .entry(normalize(locale))
                .or_default()
                .entry(group.to_owned())
                .or_default(),
            lines,
        );

        Ok(())
    }

    /// The line of a short key such as `orders.shipped` in `locale`: the `shipped` string of the
    /// `orders.json` file in the language's directory. Like Laravel Classic's `Arr::get`, a key
    /// that the file holds as written, dots and all, wins over the path through nested objects.
    fn short(&self, locale: &str, key: &str) -> Option<&str> {
        let (group, item) = key.split_once('.')?;
        let lines = self.groups.get(&normalize(locale))?.get(group)?;
        if let Some(Value::String(line)) = lines.get(item) {
            return Some(line);
        }
        let mut segments = item.split('.');
        let mut value = lines.get(segments.next()?)?;
        for segment in segments {
            value = value.as_object()?.get(segment)?;
        }

        value.as_str()
    }

    fn find(&self, locale: &str, text: &str) -> Option<&str> {
        self.locales
            .get(&normalize(locale))
            .and_then(|(_, lines)| lines.get(text))
            .map(String::as_str)
    }

    fn extend(&mut self, locale: &str, lines: impl IntoIterator<Item = (String, String)>) {
        self.locales
            .entry(normalize(locale))
            .or_insert_with(|| (locale.to_owned(), HashMap::new()))
            .1
            .extend(lines);
    }
}

impl Source {
    fn read(&self) -> Result<Files, String> {
        let mut files = Files {
            stamps: self.stamps(),
            ..Files::default()
        };
        for package in &self.packages {
            let mut paths: Vec<&str> = package.files().map(|(path, _)| path).collect();
            paths.sort_by_key(|path| read_order(path));
            for path in paths {
                if let Some(locale) = json_locale(path)
                    && let Some(bytes) = package.read(path, self.debug)
                {
                    files.add(locale, &bytes, &package.path(path), group_name(path))?;
                }
            }
        }

        for path in self.application_files()? {
            let Some(relative) = path.strip_prefix(&self.directory).ok().and_then(Path::to_str) else {
                continue;
            };
            let relative = relative.replace('\\', "/");
            let Some(locale) = json_locale(&relative) else {
                continue;
            };
            let bytes = std::fs::read(&path).map_err(|error| format!("`{}` can't be read: {error}", path.display()))?;
            files.add(locale, &bytes, &path, group_name(&relative))?;
            if !files.application.iter().any(|known| same_locale(known, locale)) {
                files.application.push(locale.to_owned());
            }
        }

        Ok(files)
    }

    /// The JSON files in the application's `lang` directory, in the order they're read: the short
    /// key files in each language's directory, such as `lang/es/orders.json`, then the text files,
    /// with each language's own file, such as `lang/es.json`, after its others, such as
    /// `lang/es.orders.json`, so that it wins when both translate a text.
    fn application_files(&self) -> Result<Vec<PathBuf>, String> {
        let paths = entries(&self.directory)?;
        let mut files = Vec::new();
        for directory in paths.iter().filter(|path| path.is_dir()) {
            files.extend(entries(directory)?.into_iter().filter(|path| path.is_file()));
        }
        let mut text: Vec<PathBuf> = paths.into_iter().filter(|path| path.is_file()).collect();
        text.sort_by_key(|path| read_order(&path.file_name().unwrap_or_default().to_string_lossy()));
        files.extend(text);

        Ok(files)
    }

    /// The size and modification time of each file that [`read`](Self::read) reads from disk.
    fn stamps(&self) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
        if !self.debug {
            return Vec::new();
        }
        let packages = self
            .packages
            .iter()
            .filter(|package| package.on_disk(true))
            .flat_map(|package| package.files().map(|(path, _)| package.path(path)));

        self.application_files()
            .unwrap_or_default()
            .into_iter()
            .chain(packages)
            .map(|path| {
                let metadata = std::fs::metadata(&path).ok();
                let modified = metadata.as_ref().and_then(|metadata| metadata.modified().ok());
                let size = metadata.map_or(0, |metadata| metadata.len());

                (path, modified, size)
            })
            .collect()
    }
}

/// The order files are read in, where a later file wins: short key files, then text files, with
/// a language's own file, such as `es.json`, after its others, such as `es.orders.json`.
fn read_order(path: &str) -> (bool, bool, String) {
    let own = path
        .strip_suffix(".json")
        .is_some_and(|name| !name.contains(['.', '/']));

    (!path.contains('/'), own, path.to_owned())
}

/// The file name of a file in a language's directory, such as `orders` for `es/orders.json`.
fn group_name(path: &str) -> Option<&str> {
    path.split_once('/')?.1.strip_suffix(".json")
}

/// The first key, as a path, whose value is neither a string nor an object of them.
fn nested_non_string(lines: &Map<String, Value>) -> Option<String> {
    lines.iter().find_map(|(key, value)| match value {
        Value::String(_) => None,
        Value::Object(nested) => nested_non_string(nested).map(|path| format!("{key}.{path}")),
        _ => Some(key.clone()),
    })
}

/// Merges `lines` into `into`, nested objects and all, with `lines` winning.
fn merge(into: &mut Map<String, Value>, lines: Map<String, Value>) {
    for (key, value) in lines {
        match (into.get_mut(&key), value) {
            (Some(Value::Object(existing)), Value::Object(nested)) => merge(existing, nested),
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

/// The entries of a directory, sorted, or none when it doesn't exist.
fn entries(directory: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(error) => return Err(format!("`{}` can't be read: {error}", directory.display())),
    };
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|entry| entry.path()).collect();
    paths.sort();

    Ok(paths)
}

/// The locale a JSON file holds: `es` for the text files `es.json` and `es.orders.json`, and for
/// the short key files in `es/`, such as `es/orders.json`.
fn json_locale(path: &str) -> Option<&str> {
    let valid = |name: &str| !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\']);
    let path = path.strip_suffix(".json")?;
    match path.split_once('/') {
        None => {
            let locale = path
                .split_once('.')
                .map_or(path, |(locale, name)| if valid(name) { locale } else { "" });
            Some(locale).filter(|locale| valid(locale))
        }
        Some((locale, file)) => Some(locale).filter(|locale| valid(locale) && valid(file) && !file.contains('.')),
    }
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
    fn adding_the_same_line_again_keeps_one() {
        let translations = Translations::default();
        translations.extend("es", [("Dashboard".to_owned(), "Tablero".to_owned())]);
        translations.extend("ES", [("Dashboard".to_owned(), "Panel".to_owned())]);

        assert_eq!(translations.added.lock().unwrap().len(), 1);
        assert_eq!(translations.files().find("es", "Dashboard"), Some("Panel"));
    }

    #[test]
    fn a_one_letter_placeholder_in_capitals_is_the_uppercase_value() {
        assert_eq!(replaced(":A, :a", &[("a", "xy")]), "XY, xy");
    }

    #[test]
    fn candidates_drop_regions_and_repeats() {
        assert_eq!(candidates("pt_BR", "en").collect::<Vec<_>>(), ["pt_BR", "pt", "en"]);
        assert_eq!(candidates("en", "en").collect::<Vec<_>>(), ["en"]);
        assert_eq!(candidates("pt-br", "pt_BR").collect::<Vec<_>>(), ["pt-br", "pt"]);
        assert_eq!(
            candidates("zh_Hant_TW", "en").collect::<Vec<_>>(),
            ["zh_Hant_TW", "zh_Hant", "zh", "en"]
        );
    }

    #[test]
    fn json_locale_reads_top_level_json_files() {
        assert_eq!(json_locale("es.json"), Some("es"));
        assert_eq!(json_locale("pt_BR.json"), Some("pt_BR"));
        assert_eq!(json_locale("es/orders.json"), Some("es"));
        assert_eq!(json_locale("es.orders.json"), Some("es"));
        assert_eq!(json_locale("pt_BR.orders.json"), Some("pt_BR"));
        assert_eq!(json_locale("es..json"), None);
        assert_eq!(json_locale("es/orders/shipping.json"), None);
        assert_eq!(json_locale("es/.json"), None);
        assert_eq!(json_locale(".json"), None);
        assert_eq!(json_locale("es.php"), None);
    }
}

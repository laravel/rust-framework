//! Views keep your HTML in templates under `resources/views`, apart from the handlers that
//! gather the data a page displays.
//!
//! This module provides [`view`] and the [`View`] it returns, the [`data!`] macro, sharing with
//! [`share`] and [`ViewConfig::share`], Vite tags, and the [`Engine`] trait for other template
//! languages. See the [views guide](https://github.com/laravel/rust-framework/blob/main/docs/views.md)
//! and the [templates guide](https://github.com/laravel/rust-framework/blob/main/docs/templates.md).
//!
//! Render a view with [`view`], by its name and the data it displays. Names use dots for
//! directories: `users.index` is `resources/views/users/index.html`.
//!
//! ```no_run
//! use laravel::view::{View, data, view};
//!
//! async fn index() -> View {
//!     let users = vec!["Taylor", "Abigail"];
//!
//!     view("users.index", data! { users })
//! }
//! ```
//!
//! The [`Engine`] for a view's extension renders the view's file. The built-in engine is
//! [`MiniJinja`], for `.html` files in Jinja's syntax, behind the `minijinja` feature:
//!
//! ```html
//! {% extends "layouts.app" %}
//!
//! {% block content %}
//!   <ul>
//!     {% for user in users %}
//!       <li>{{ user }}</li>
//!     {% endfor %}
//!   </ul>
//! {% endblock %}
//! ```
//!
//! Packages add engines for other kinds of templates, and views of their own, through
//! [`ViewConfig`].

pub(crate) mod attributes;
mod config;
mod engine;
mod finder;
#[cfg(feature = "minijinja")]
mod jinja;

use std::borrow::Cow;
use std::fmt;
use std::panic::Location;
use std::sync::Arc;

use crate::http::{IntoResponse, Response};
#[cfg(feature = "minijinja")]
pub use minijinja;
use serde::Serialize;
use serde_json::{Map, Value};

pub use self::attributes::{AttributeValue, Attributes};
pub use self::config::ViewConfig;
pub(crate) use self::config::{ViewServiceProvider, Views};
pub(crate) use self::engine::Format;
pub use self::engine::{DataLayers, Engine, Template, TemplateError};
pub use self::finder::{ViewError, ViewFile, ViewFinder, ViewSource};
#[cfg(feature = "minijinja")]
pub use self::jinja::MiniJinja;
use crate::config::Config;
use crate::context::Context;
use crate::error::Result;
use crate::http::response_headers::PendingHeaders;
use crate::session::Session;

/// A view to render with some data, returned from a handler or rendered with
/// [`View::render`].
///
/// The data is anything `Serialize` that serializes to a map, such as a struct, or the data
/// [`data!`] builds. Use `()` for none:
///
/// ```no_run
/// use laravel::view::{View, view};
///
/// async fn about() -> View {
///     view("about", ())
/// }
/// ```
///
/// # View names
///
/// A name uses dots for directories, without an extension: `users.index` is
/// `resources/views/users/index.html`, or the file with another engine's extension. Templates
/// refer to each other the same way, as in `{% extends "layouts.app" %}`. A package's views are
/// named with their namespace, as in `billing::invoice`.
///
/// The view isn't looked up until it renders, so a missing view fails then, not here.
#[track_caller]
pub fn view(name: impl Into<String>, data: impl IntoViewData) -> View {
    View {
        name: name.into(),
        data: data.into_view_data(),
        markup: Vec::new(),
        block: None,
        headers: PendingHeaders::default(),
        location: Location::caller(),
    }
}

/// Whether a view with this name exists, in the application's views or a package's.
///
/// # Panics
///
/// Panics outside of the application.
#[must_use]
#[track_caller]
pub fn exists(name: &str) -> bool {
    Context::expect("laravel::view::exists()")
        .views()
        .finder
        .find(name)
        .is_ok()
}

/// A view to render with some data, made by [`view`]. It renders when it's sent as a response,
/// or when you call [`render`](View::render).
///
/// As a response, it's `200 OK` with `text/html`. When it fails to render, the response is the
/// error page instead.
#[must_use = "a view does nothing unless it's returned or rendered"]
#[derive(Debug, Clone)]
pub struct View {
    name: String,
    data: ViewData,
    markup: Vec<(String, Html)>,
    block: Option<String>,
    headers: PendingHeaders,
    location: &'static Location<'static>,
}

impl View {
    crate::http::response_headers::header_methods!(headers);

    /// Give the view markup to display without escaping, such as HTML rendered from trusted
    /// Markdown. The markup replaces any data with the same name.
    ///
    /// ```no_run
    /// # use laravel::view::{Html, View, data, view};
    /// # fn render_markdown(_: &str) -> Html { Html::raw("") }
    /// async fn show() -> View {
    ///     let body = render_markdown("# Hello");
    ///
    ///     view("posts.show", data! { title => "Hello" }).with_html("body", body)
    /// }
    /// ```
    pub fn with_html(mut self, name: impl Into<String>, markup: Html) -> Self {
        let name = name.into();
        self.markup.retain(|(existing, _)| *existing != name);
        self.markup.push((name, markup));
        self
    }

    /// Render only the `{% block %}` named `block`, rather than the whole page, such as to
    /// replace part of a page from a JavaScript request.
    ///
    /// ```no_run
    /// # use laravel::view::{View, data, view};
    /// async fn search(partial: bool) -> View {
    ///     let results = vec!["Taylor"];
    ///     let page = view("users.index", data! { results });
    ///
    ///     if partial { page.fragment("results") } else { page }
    /// }
    /// ```
    pub fn fragment(mut self, block: impl Into<String>) -> Self {
        self.block = Some(block.into());
        self
    }

    /// Render only one block when a condition holds:
    /// `view(..).fragment_if(partial, "results")`.
    pub fn fragment_if(self, condition: bool, block: impl Into<String>) -> Self {
        if condition { self.fragment(block) } else { self }
    }

    /// Give the view a form's field messages as `errors`, in place of the ones the session
    /// flashed. Every view has an `errors` map, empty unless there are messages, so templates
    /// can always check a field's messages.
    ///
    /// Messages for a named [form](crate::validation::InvalidInput::for_form) go in
    /// `form_errors` instead, under the form's name, which templates read with
    /// `error("email", form="login")`.
    ///
    /// ```no_run
    /// # use laravel::http::StatusCode;
    /// # use laravel::validation::InvalidInput;
    /// # use laravel::view::{View, data, view};
    /// # fn check(_: &str) -> Result<(), InvalidInput> { Ok(()) }
    /// async fn store(email: String) -> (StatusCode, View) {
    ///     match check(&email) {
    ///         Ok(()) => (StatusCode::OK, view("signup.done", ())),
    ///         Err(errors) => (
    ///             StatusCode::UNPROCESSABLE_ENTITY,
    ///             view("signup.form", data! { email }).with_errors(errors).fragment("form"),
    ///         ),
    ///     }
    /// }
    /// ```
    pub fn with_errors(mut self, errors: impl std::borrow::Borrow<crate::validation::InvalidInput>) -> Self {
        let errors = errors.borrow();
        if errors.form() == "default" {
            self.data.insert("errors", errors.errors());
        }
        self.data
            .insert("form_errors", serde_json::json!({ errors.form(): errors.errors() }));
        self
    }

    /// The view's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The view's own data, without the data shared with every view.
    #[must_use]
    pub const fn data(&self) -> &ViewData {
        &self.data
    }

    /// Render the view to HTML, with the shared data and the session's form errors.
    ///
    /// # Errors
    ///
    /// Fails with a `500` when the view can't be found, its data can't be serialized or isn't a
    /// map, or its engine fails to render it.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, such as in a plain unit test.
    #[track_caller]
    pub fn render(&self) -> Result<Html> {
        let context = Context::expect("laravel::view()");
        let found = context
            .views()
            .find(&self.name)
            .map_err(|error| crate::Error::from(error).at(self.location))?;

        self.render_page(&context, found)
    }

    /// Render the view as the current request asked for it: the view's Markdown template, its
    /// `.md` file, when the request asked for Markdown and the view has one, and otherwise the
    /// view as [`render`](Self::render) does.
    #[track_caller]
    fn render_negotiated(&self) -> Result<Page> {
        let context = Context::expect("laravel::view()");
        let views = context.views();
        let markdown = || views.find_markdown(&self.name);

        // A view with only a Markdown template is a Markdown page...
        let found = match views.find(&self.name) {
            Ok(found) => found,
            Err(error @ ViewError::NotFound { .. }) => match markdown() {
                Some(markdown) => return Ok(Page::Markdown(self.render_page(&context, markdown)?, Vary::No)),
                None => return Err(crate::Error::from(error).at(self.location)),
            },
            Err(error) => return Err(crate::Error::from(error).at(self.location)),
        };

        // A fragment is a block of the HTML, which the Markdown doesn't have...
        if self.block.is_some() {
            return Ok(Page::Html(self.render_page(&context, found)?, Vary::No));
        }

        match markdown() {
            Some(markdown) if context.wants_markdown() => {
                Ok(Page::Markdown(self.render_page(&context, markdown)?, Vary::Accept))
            }
            markdown => Ok(Page::Html(
                self.render_page(&context, found)?,
                if markdown.is_some() { Vary::Accept } else { Vary::No },
            )),
        }
    }

    /// Render the view's Markdown template, its `.md` file, or `None` when it has none.
    #[track_caller]
    #[cfg(feature = "inertia")]
    pub(crate) fn render_markdown(&self) -> Option<Result<Html>> {
        let context = Context::expect("laravel::view()");
        let found = context.views().find_markdown(&self.name)?;

        Some(self.render_page(&context, found))
    }

    /// Render a found file with the request's shared data and the session's form errors. A
    /// Markdown file renders as plain text, without escaping.
    #[track_caller]
    fn render_page(&self, context: &Context, found: (Arc<ViewFile>, &dyn Engine)) -> Result<Html> {
        let session = context.session();
        let shared = context.view_data();
        let format = if found.0.extension == MARKDOWN {
            Format::PlainText
        } else {
            Format::Html
        };

        // Point every failure at the `view()` call that made the view, not at the framework...
        request_data(&shared, session.as_ref())
            .and_then(|request| self.render_found(context, found, format, &request, session.as_ref()))
            .map_err(|error| error.at(self.location))
    }

    /// Render the view for an email, without the current request's shared data, session and form errors.
    #[track_caller]
    pub(crate) fn render_for_mail(&self, format: Format) -> Result<Html> {
        let context = Context::expect("laravel::view()");

        context
            .views()
            .find(&self.name)
            .map_err(crate::Error::from)
            .and_then(|found| self.render_found(&context, found, format, &Map::new(), None))
            .map_err(|error| error.at(self.location))
    }

    fn render_found(
        &self,
        context: &Context,
        (file, engine): (Arc<ViewFile>, &dyn Engine),
        format: Format,
        request: &Map<String, Value>,
        session: Option<&Session>,
    ) -> Result<Html> {
        let views = context.views();
        let data = self.data.values()?;

        let started = std::time::Instant::now();
        let html = engine.render(&Template {
            name: &self.name,
            file: &file,
            shared: &views.shared,
            request,
            data,
            markup: &self.markup,
            block: self.block.as_deref(),
            format,
            finder: &views.finder,
            session,
            config: context.config(),
            #[cfg(feature = "minijinja")]
            minijinja: &views.minijinja,
        })?;
        tracing::debug!(
            target: "laravel::view",
            view = %self.name,
            duration_ms = crate::foundation::logging::duration_ms(started.elapsed()),
            "View rendered",
        );

        Ok(html)
    }
}

/// The data shared with the request's views, with the form errors the session flashed unless a view
/// was given its own.
fn request_data<'a>(shared: &'a ViewData, session: Option<&Session>) -> Result<Cow<'a, Map<String, Value>>> {
    let mut request = Cow::Borrowed(shared.values()?);

    if !request.contains_key("form_errors")
        && let Some(forms) = session.and_then(|session| session.get::<Value>("errors"))
    {
        let request = request.to_mut();
        if !request.contains_key("errors")
            && let Some(errors) = forms.get("default")
        {
            request.insert("errors".to_owned(), errors.clone());
        }
        request.insert("form_errors".to_owned(), forms);
    }

    Ok(request)
}

/// Renders the view, or the error that kept the view from rendering. The
/// view's name and data stay on the response for tests'
/// [`assert_view_is`](crate::testing::TestResponse::assert_view_is).
impl IntoResponse for View {
    fn into_response(self) -> Response {
        let mut response = match self.render_negotiated() {
            Ok(page) => page.finish(&self.headers),
            Err(error) => error.into_response(),
        };
        response.extensions_mut().insert(RenderedView {
            name: self.name,
            data: Arc::new(self.data),
            fragment: self.block,
        });
        response
    }
}

/// The extension of a view's Markdown template, which answers requests for Markdown.
pub(crate) const MARKDOWN: &str = "md";

/// A rendered view, as HTML or as Markdown.
enum Page {
    Html(Html, Vary),
    Markdown(Html, Vary),
}

/// Whether a view's response depends on the `Accept` header: it does when the view has both HTML
/// and Markdown, so caches must keep one response per format.
#[derive(PartialEq)]
enum Vary {
    Accept,
    No,
}

impl Page {
    /// The response, with the view's own headers. A Markdown page's `Content-Type` and the
    /// `Vary: Accept` of a negotiated page come last, so a view's headers can't serve its
    /// unescaped Markdown as HTML or let a cache give it to browsers.
    fn finish(self, headers: &PendingHeaders) -> Response {
        let (body, markdown, vary) = match self {
            Self::Html(html, vary) => (html.into_response(), false, vary),
            Self::Markdown(markdown, vary) => (markdown.into_string().into_response(), true, vary),
        };
        let mut response = headers.finish(body);
        if response.status().is_server_error() {
            return response;
        }

        let response_headers = response.headers_mut();
        if markdown {
            response_headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/markdown; charset=utf-8"),
            );
        }
        if vary == Vary::Accept {
            response_headers.append(http::header::VARY, http::HeaderValue::from_static("accept"));
        }
        response
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedView {
    pub(crate) name: String,
    pub(crate) data: Arc<ViewData>,
    pub(crate) fragment: Option<String>,
}

/// A view's data: a map of names to values, each serialized to JSON as it's added.
/// Rendering the view reports any value that couldn't be serialized.
///
/// Build it with [`data!`], or from any `Serialize` value that serializes to a map, such as a
/// struct.
#[derive(Debug, Clone, Default)]
pub struct ViewData {
    values: Map<String, Value>,
    error: Option<Arc<str>>,
}

impl ViewData {
    /// Empty data.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a value under a name, replacing any value with the name.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Serialize) {
        self.insert_serialized(name.into(), serde_json::to_value(value));
    }

    pub(crate) fn insert_serialized(&mut self, name: String, value: serde_json::Result<Value>) {
        match value {
            Ok(value) => {
                self.values.insert(name, value);
            }
            Err(error) => {
                self.error
                    .get_or_insert_with(|| format!("the view data `{name}` can't be serialized: {error}").into());
            }
        }
    }

    /// The value under `name`, serialized, or `None` when there's none or it failed to
    /// serialize.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// The names and values, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.values.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Whether there's no data.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn values(&self) -> Result<&Map<String, Value>> {
        self.error
            .as_ref()
            .map_or_else(|| Ok(&self.values), |error| Err(crate::abort_with(500, &**error)))
    }
}

/// Data nests, as in `data! { orders => [data! { total => 5 }] }`. A
/// value that couldn't be serialized fails the serialization.
impl Serialize for ViewData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.error.as_ref().map_or_else(
            || self.values.serialize(serializer),
            |error| Err(serde::ser::Error::custom(error)),
        )
    }
}

/// Conversion into a view's [`ViewData`], for [`view`]'s data argument.
///
/// Every `Serialize` type implements it. A value that doesn't serialize to a map, such as a
/// number, fails when the view renders.
pub trait IntoViewData {
    /// Convert into view data.
    fn into_view_data(self) -> ViewData;
}

impl<T: Serialize> IntoViewData for T {
    fn into_view_data(self) -> ViewData {
        match serde_json::to_value(self) {
            Ok(Value::Object(values)) => ViewData { values, error: None },
            Ok(Value::Null) => ViewData::new(),
            Ok(other) => ViewData {
                values: Map::new(),
                error: Some(format!("a view's data must be a struct or a map, not `{other}`").into()),
            },
            Err(error) => {
                let error = error.to_string();
                let error = if error.starts_with("the view data `") {
                    error
                } else {
                    format!("the view's data can't be serialized: {error}")
                };
                ViewData {
                    values: Map::new(),
                    error: Some(error.into()),
                }
            }
        }
    }
}

/// Build a view's [`ViewData`] from the variables it names, from `name => value` pairs, or from
/// `"name" => value` pairs for names that aren't identifiers.
///
/// ```
/// use laravel::view::data;
///
/// let users = vec!["Taylor"];
/// let data = data! { users, title => "Users", "page-title" => "All users" };
///
/// assert_eq!(data.get("title").unwrap(), "Users");
/// assert_eq!(data.get("page-title").unwrap(), "All users");
/// ```
///
/// Rendering the view reports a value that can't be serialized, such as a map whose keys aren't
/// strings.
#[macro_export]
#[doc(hidden)]
macro_rules! __view_data {
    (@insert $data:ident;) => {};
    (@insert $data:ident; $name:ident => $value:expr $(, $($rest:tt)*)?) => {
        $data.insert($crate::view::__private::name(::std::stringify!($name)), &$value);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    (@insert $data:ident; $name:literal => $value:expr $(, $($rest:tt)*)?) => {
        $data.insert($name, &$value);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    (@insert $data:ident; $name:ident $(, $($rest:tt)*)?) => {
        $data.insert($crate::view::__private::name(::std::stringify!($name)), &$name);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    () => {
        $crate::view::ViewData::new()
    };
    ($($tokens:tt)*) => {{
        let mut data = $crate::view::ViewData::new();
        $crate::__view_data!(@insert data; $($tokens)*);
        data
    }};
}

#[doc(inline)]
pub use crate::__view_data as data;

#[doc(hidden)]
pub mod __private {
    /// A name from an identifier, without the `r#` of a raw one.
    #[must_use]
    pub fn name(identifier: &str) -> &str {
        identifier.strip_prefix("r#").unwrap_or(identifier)
    }
}

/// Share a value with every view rendered for the current request, such as the signed-in user
/// from a middleware. A view's own data takes precedence when names match.
///
/// To share a value with every view of every request, use [`ViewConfig::share`]. Rendering a
/// view reports a value that can't be serialized.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn share(name: &str, value: impl Serialize) {
    Context::expect("laravel::view::share()").share_with_views(name, value);
}

/// The `<script>` and `<link>` tags for Vite entry points, such as
/// `vite(["resources/js/app.ts"])`. In templates, the helper is `vite(..)`.
///
/// The tags load from the dev server while `npm run dev` runs it, and otherwise from the
/// manifest that `npm run build` writes.
///
/// While the dev server runs in debug mode, the page also reloads once the application restarts
/// with new code. Before reloading, it dispatches a cancelable `laravel:restarted` event on the
/// `document`, so a page can refresh its data its own way instead.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn vite<I, S>(entries: I) -> Html
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let context = Context::expect("laravel::view::vite()");
    let assets = assets(context.config());

    let mut tags = assets.tags(entries);
    if context.config().app.debug && assets.is_running_hot() {
        tags.push_str(&crate::foundation::reload::script());
    }

    Html::raw(tags)
}

/// React Fast Refresh's preamble, which a React app needs before its asset tags while Vite's
/// dev server runs. It's empty otherwise. In templates, the helper is `vite_react_refresh()`.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn vite_react_refresh() -> Html {
    let context = Context::expect("laravel::view::vite_react_refresh()");
    Html::raw(assets(context.config()).react_refresh())
}

/// A value as a JavaScript expression that's safe in a `<script>` and in any attribute, quoted
/// either way, such as Alpine's `x-data`. In templates, the `js` filter does the same.
///
/// ```
/// # fn main() -> laravel::Result<()> {
/// let data = laravel::view::js(["Taylor", "<b>"])?;
///
/// assert_eq!(data.as_str(), r#"JSON.parse(`[\u0022Taylor\u0022,\u0022\u003Cb\u003E\u0022]`)"#);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails with a `500` when the value can't be serialized as JSON.
pub fn js(value: impl Serialize) -> Result<Html> {
    let json = serde_json::to_string(&value)?;

    // Template literals work in quoted attributes and scripts, where HTML entities are not decoded...
    let mut script = String::with_capacity(json.len() + 16);
    script.push_str("JSON.parse(`");
    for character in json.chars() {
        match character {
            '\\' => script.push_str("\\\\"),
            '"' => script.push_str("\\u0022"),
            '\'' => script.push_str("\\u0027"),
            '`' => script.push_str("\\u0060"),
            '$' => script.push_str("\\u0024"),
            '<' => script.push_str("\\u003C"),
            '>' => script.push_str("\\u003E"),
            '&' => script.push_str("\\u0026"),
            '\u{2028}' => script.push_str("\\u2028"),
            '\u{2029}' => script.push_str("\\u2029"),
            _ => script.push(character),
        }
    }
    script.push_str("`)");

    Ok(Html::raw(script))
}

pub(crate) fn assets(config: &Config) -> ::vite::Vite {
    ::vite::Vite::with_public_dir(config.app.public_path("")).watch(config.app.debug)
}

/// HTML markup, sent as `text/html`: a rendered [`View`], or markup of your own from
/// [`Html::raw`].
///
/// In a view's data, it's a string, so a template escapes it unless it's marked safe, as with
/// `MiniJinja`'s `|safe`. To pass it unescaped, use [`View::with_html`].
#[must_use = "rendered markup does nothing unless it's sent or used"]
#[derive(Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Html(String);

impl Html {
    /// Markup to send as it is, without escaping. Use it only for markup you trust, since other
    /// markup could inject scripts into the page.
    pub fn raw(markup: impl Into<String>) -> Self {
        Self(markup.into())
    }

    /// The markup.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The markup, as a `String`.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Html").field(&self.0).finish()
    }
}

impl From<Html> for String {
    fn from(html: Html) -> Self {
        html.0
    }
}

impl IntoResponse for Html {
    fn into_response(self) -> Response {
        axum::response::Html(self.0).into_response()
    }
}

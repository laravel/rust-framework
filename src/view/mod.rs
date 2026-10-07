//! Views: the HTML templates in `resources/views`.
//!
//! Render one with [`view`], by its name and the data it displays. Names
//! use dots for directories, as in PHP Laravel: `users.index` is
//! `resources/views/users/index.html`.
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
//! Each view's file is rendered by the [`Engine`] for its extension. Laravel Omega
//! has one built in, [`MiniJinja`], for `.html` files in Jinja's syntax:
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
//! Packages add engines for other kinds of templates, and views of their
//! own, through [`ViewConfig`].

mod attributes;
mod config;
mod engine;
mod finder;
#[cfg(feature = "minijinja")]
mod jinja;

use crate::http::response_headers::PendingHeaders;
use std::fmt;
use std::sync::Arc;

use axum::response::{IntoResponse, Response};
#[cfg(feature = "minijinja")]
pub use minijinja;
use serde::Serialize;
use serde_json::{Map, Value};

pub use self::attributes::{AttributeValue, Attributes};
pub use self::config::ViewConfig;
pub(crate) use self::config::Views;
pub use self::engine::{DataLayers, Engine, Template, TemplateError};
pub use self::finder::{ViewError, ViewFile, ViewFinder, ViewSource};
#[cfg(feature = "minijinja")]
pub use self::jinja::MiniJinja;
use crate::config::Config;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::htmx::Oob;

/// A view to render with some data: PHP Laravel's `view(..)`.
///
/// The data is anything `Serialize` that serializes to a map, such as a
/// struct, or the data [`data!`] builds. Use `()` for none:
///
/// ```no_run
/// use laravel::view::{View, view};
///
/// async fn about() -> View {
///     view("about", ())
/// }
/// ```
///
/// # View Names
///
/// A name uses dots for directories, without an extension: `users.index`
/// is `resources/views/users/index.html`, or the file with another engine's
/// extension. Templates refer to each other the same way, as in
/// `{% extends "layouts.app" %}`. A package's views are named with their
/// namespace, as in `billing::invoice`.
pub fn view(name: impl Into<String>, data: impl IntoViewData) -> View {
    View {
        name: name.into(),
        data: data.into_view_data(),
        markup: Vec::new(),
        oob: Vec::new(),
        block: None,
        headers: PendingHeaders::default(),
    }
}

/// Whether a view exists, like PHP Laravel's `View::exists`.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn exists(name: &str) -> bool {
    Context::expect("laravel::view::exists()")
        .views()
        .finder
        .find(name)
        .is_ok()
}

/// A view to render with some data, made by [`view`]. It renders when it's
/// sent as a response, or with [`render`](View::render).
#[must_use = "a view does nothing unless it's returned or rendered"]
#[derive(Debug, Clone)]
pub struct View {
    name: String,
    data: ViewData,
    /// Markup to display as it is, by name, taking the place of data with
    /// the same names.
    markup: Vec<(String, Html)>,
    /// Content swapped in out of band by htmx, by its `hx-swap-oob` value.
    oob: Vec<(String, Oob)>,
    block: Option<String>,
    /// Headers to send with the view, from `with_header`.
    headers: PendingHeaders,
}

impl View {
    crate::http::response_headers::header_methods!();

    /// Give the view markup to display as it is, without escaping, like a
    /// PHP Laravel `HtmlString`: such as HTML rendered from Markdown you trust.
    /// It takes the place of any data with the same name.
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

    /// Render only one `{% block %}` of the view, such as the part of a
    /// page that htmx swaps in, rather than the whole page.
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

    /// Render only one block when a condition holds, such as when htmx
    /// swaps the response into the block's element:
    /// `view(..).fragment_if(htmx.is_targeting("results"), "results")`.
    pub fn fragment_if(self, condition: bool, block: impl Into<String>) -> Self {
        if condition { self.fragment(block) } else { self }
    }

    /// Give the view a form's errors, as `errors`: each field's messages,
    /// as PHP Laravel shares them. Every view has an `errors`, empty unless it's
    /// given one, so templates can always check a field's.
    ///
    /// ```no_run
    /// # use laravel::http::StatusCode;
    /// # use laravel::validation::InvalidInput;
    /// # use laravel::view::{View, data, view};
    /// # fn check(_: &str) -> Result<(), InvalidInput> { Ok(()) }
    /// async fn store(email: String) -> (StatusCode, View) {
    ///     match check(&email) {
    ///         Ok(()) => (StatusCode::OK, view("signup.done", ())),
    ///         // htmx swaps a `422` in, so the form shows its errors.
    ///         Err(errors) => (
    ///             StatusCode::UNPROCESSABLE_ENTITY,
    ///             view("signup.form", data! { email }).with_errors(&errors).fragment("form"),
    ///         ),
    ///     }
    /// }
    /// ```
    pub fn with_errors(mut self, errors: &crate::validation::InvalidInput) -> Self {
        self.data.insert("errors", errors.errors());
        self
    }

    /// Add content for htmx to swap in out of band, beside the view: a view,
    /// such as another fragment, or markup. The target is a CSS selector,
    /// whose element's contents are replaced, or one of htmx's swap styles
    /// and a selector, such as `beforeend:#list`:
    ///
    /// ```no_run
    /// # use laravel::view::{View, data, view};
    /// async fn store() -> View {
    ///     let (task, count) = ("Write docs", 3);
    ///
    ///     view("tasks.index", data! { task }).fragment("row")
    ///         .with_oob("#task-count", view("tasks.index", data! { count }).fragment("count"))
    /// }
    /// ```
    ///
    /// Each is wrapped in a `<div>`, removed as it swaps. For `outerHTML`,
    /// [`htmx::config`](crate::htmx::config) removes the wrapper so the content
    /// itself replaces the target. Table rows can't be wrapped in a `<div>`:
    /// give those an `hx-swap-oob` of their own, in a `<template>`, as htmx's
    /// documentation explains.
    pub fn with_oob(mut self, target: impl Into<String>, content: impl Into<Oob>) -> Self {
        self.oob.push((crate::htmx::oob::swap(target.into()), content.into()));
        self
    }

    /// The view's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The view's own data, without what's shared with every view.
    pub fn data(&self) -> &ViewData {
        &self.data
    }

    /// Render the view.
    ///
    /// # Errors
    ///
    /// Fails with a server error when the view can't be found, its data
    /// can't be serialized or isn't a map, or its engine fails to render it.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, such as in a plain unit test.
    #[track_caller]
    pub fn render(&self) -> Result<Html> {
        let context = Context::expect("laravel::view()");
        let views = context.views();

        let data = self.data.values()?;
        let request = context.view_data();
        let mut request = request.values()?.clone();
        if let Some(errors) = context
            .session()
            .and_then(|session| session.get::<serde_json::Value>("errors"))
        {
            request.entry("errors".to_owned()).or_insert(errors);
        }

        if views.finder.extensions().next().is_none() {
            return Err(ViewError::NoEngines {
                name: self.name.clone(),
            }
            .into());
        }
        let file = views.finder.find(&self.name)?;
        // The finder only looks for the extensions engines registered.
        let engine = views
            .engine(&file.extension)
            .expect("every extension the finder knows has an engine");

        let html = engine.render(&Template {
            name: &self.name,
            file: &file,
            extension: &file.extension,
            shared: &views.shared,
            request: &request,
            data,
            markup: &self.markup,
            block: self.block.as_deref(),
            finder: &views.finder,
            config: context.config(),
            #[cfg(feature = "minijinja")]
            minijinja: &views.minijinja,
        })?;

        if self.oob.is_empty() {
            return Ok(html);
        }
        let mut markup = html.into_string();
        for (swap, content) in &self.oob {
            content.render_onto(swap, &mut markup)?;
        }
        Ok(Html::raw(markup))
    }
}

/// Renders the view, or the error that kept it from rendering. The view's
/// name and data stay on the response, for tests'
/// [`assert_view_is`](crate::testing::TestResponse::assert_view_is).
impl IntoResponse for View {
    fn into_response(self) -> Response {
        let mut response = match self.render() {
            Ok(html) => self.headers.finish(html.into_response()),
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

/// The view a response rendered, for tests.
#[derive(Debug, Clone)]
pub(crate) struct RenderedView {
    pub(crate) name: String,
    pub(crate) data: Arc<ViewData>,
    pub(crate) fragment: Option<String>,
}

/// A view's data: a map of names to values, serialized as they're added.
/// A value that can't be serialized is reported when the view renders.
///
/// Build it with [`data!`], or from any `Serialize` value that
/// serializes to a map, such as a struct.
#[derive(Debug, Clone, Default)]
pub struct ViewData {
    values: Map<String, Value>,
    /// The first value that couldn't be serialized, or data that wasn't a
    /// map.
    error: Option<Arc<str>>,
}

impl ViewData {
    /// No data.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a value under a name, replacing any value with the name.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Serialize) {
        self.insert_serialized(name.into(), serde_json::to_value(value));
    }

    /// Add a value serialized already, or record why it couldn't be.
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

    /// A value, by its name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// The names and values.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.values.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Whether there's no data.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The values, or why they can't be rendered.
    pub(crate) fn values(&self) -> Result<&Map<String, Value>> {
        match &self.error {
            Some(error) => Err(Error::msg(500, &**error)),
            None => Ok(&self.values),
        }
    }
}

/// Data nests, as in `data! { orders => [data! { total => 5 }] }`; a
/// value that couldn't be serialized fails the serialization.
impl Serialize for ViewData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match &self.error {
            Some(error) => Err(serde::ser::Error::custom(error)),
            None => self.values.serialize(serializer),
        }
    }
}

/// Conversion into a view's [`ViewData`]: implemented for every `Serialize`
/// value that serializes to a map, such as a struct or the data
/// [`data!`] builds.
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
                // The data `data!` builds already says which value failed.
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

/// Build a view's data: from the variables it names, `name => value` pairs,
/// or `"name" => value` pairs, as with Inertia's `props!`.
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
/// A value that can't be serialized, such as a map whose keys aren't
/// strings, is reported when the view renders.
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
    ($($tokens:tt)*) => {{
        #[allow(unused_mut)]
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
    pub fn name(identifier: &str) -> &str {
        identifier.strip_prefix("r#").unwrap_or(identifier)
    }
}

/// Share a value with every view rendered for the current request.
/// A view's own data takes precedence when names match.
///
/// To share a value with every view of every request, use
/// [`ViewConfig::share`]. A value that can't be serialized is reported when
/// a view renders.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn share(name: &str, value: impl Serialize) {
    Context::expect("laravel::view::share()").share_with_views(name, value);
}

/// The tags for Vite entry points: from the dev server while it runs
/// (`npm run dev`), and from the build
/// manifest otherwise (`npm run build`). In templates, it's `vite(..)`.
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
    Html::raw(assets(context.config()).tags(entries))
}

/// React Fast Refresh's preamble, needed before a React app's asset tags
/// while Vite's dev server runs, and empty
/// otherwise. In templates, it's `vite_react_refresh()`.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn vite_react_refresh() -> Html {
    let context = Context::expect("laravel::view::vite_react_refresh()");
    Html::raw(assets(context.config()).react_refresh())
}

/// A value as a JavaScript expression, safe in a
/// `<script>`, and in any attribute, quoted either way, such as Alpine's
/// `x-data`. In templates, it's the `js` filter.
///
/// ```
/// let data = laravel::view::js(&["Taylor", "<b>"]).unwrap();
///
/// assert_eq!(data.as_str(), r#"JSON.parse(`[\u0022Taylor\u0022,\u0022\u003Cb\u003E\u0022]`)"#);
/// ```
///
/// # Errors
///
/// Fails with a server error when the value can't be serialized.
pub fn js(value: &impl Serialize) -> Result<Html> {
    let json = serde_json::to_string(value)?;

    // A template literal works in both quoted attributes and scripts, where
    // entities aren't decoded. Escape characters that could end either.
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

/// The application's Vite assets: in `public`, checked for changes only in
/// debug mode, since in production they only change with a deploy.
pub(crate) fn assets(config: &Config) -> ::vite::Vite {
    ::vite::Vite::with_public_dir(config.app.public_path("")).watch(config.app.debug)
}

/// HTML markup, sent as `text/html`: a rendered [`View`], or markup of your
/// own with [`Html::raw`].
///
/// In a view's data, it's a string, so a template escapes it unless it's
/// marked safe, as with MiniJinja's `|safe`.
#[must_use = "rendered markup does nothing unless it's sent or used"]
#[derive(Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Html(String);

impl Html {
    /// Markup to send as it is, without escaping. Only use it for markup
    /// you trust: anything else could inject scripts into the page.
    pub fn raw(markup: impl Into<String>) -> Self {
        Self(markup.into())
    }

    /// The markup.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The markup, as a `String`.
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

crate::http::response_headers::pending_headers!(View);

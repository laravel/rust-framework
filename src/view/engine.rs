use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::{Html, ViewFile, ViewFinder};
use crate::config::Config;
use crate::error::Result;
use crate::session::Session;

/// Renders the templates with one file extension, such as `MiniJinja`'s
/// `.html`.
///
/// Register an engine for its extension, through a service provider's registrar
/// or with `with_views`, and views with that extension render through the engine:
///
/// ```
/// use laravel::view::{Engine, Html, Template, ViewConfig};
/// # fn markdown_to_html(markdown: &str) -> String { markdown.to_owned() }
///
/// /// Renders Markdown views, such as `resources/views/about.md`.
/// struct Markdown;
///
/// impl Engine for Markdown {
///     fn render(&self, template: &Template<'_>) -> laravel::Result<Html> {
///         let markdown = template.source()?;
///         Ok(Html::raw(markdown_to_html(&markdown)))
///     }
/// }
///
/// fn views(views: &mut ViewConfig) {
///     views.engine("md", Markdown);
/// }
/// ```
///
/// Engines read templates with [`Template::source`] and
/// [`ViewFile::contents`], never from their path, because a package's views
/// are embedded in the binary.
///
/// The framework builds an engine once per registration. An engine may serve
/// several applications, such as in tests, so it should key anything it caches
/// by the application's [`ViewFinder`]. In debug mode, which [`Template::debug`]
/// reports, edited templates should show on the next render, without a restart.
///
/// Errors in a template should be [`TemplateError`]s, so the debug page
/// shows the file and line. Engines should offer templates Laravel Omega's
/// helpers, in their own syntax: [`vite`](super::vite), [`js`](super::js),
/// [`url::to`](crate::url::to),
/// [`url::vendor_asset`](crate::url::vendor_asset),
/// [`session::csrf_token`](crate::session::csrf_token),
/// [`csrf_field`](crate::session::csrf_field), and the session's values,
/// from [`Template::session`].
pub trait Engine: Send + Sync + 'static {
    /// Render the template, or only its [block](Template::block) when one is
    /// requested. An engine without blocks should fail when a block is requested.
    ///
    /// # Errors
    ///
    /// Fails with a server error when the template can't be read, isn't valid,
    /// or fails to render.
    fn render(&self, template: &Template<'_>) -> Result<Html>;
}

impl<E: Engine + ?Sized> Engine for Arc<E> {
    fn render(&self, template: &Template<'_>) -> Result<Html> {
        (**self).render(template)
    }
}

/// A view for an [`Engine`] to render: its file, its data, and the
/// application's views.
pub struct Template<'a> {
    pub(super) name: &'a str,
    pub(super) file: &'a ViewFile,
    pub(super) shared: &'a Arc<Map<String, Value>>,
    pub(super) request: &'a Map<String, Value>,
    pub(super) data: &'a Map<String, Value>,
    pub(super) markup: &'a [(String, Html)],
    pub(super) block: Option<&'a str>,
    pub(super) finder: &'a Arc<ViewFinder>,
    pub(super) session: Option<&'a Session>,
    pub(super) config: &'a Config,
    #[cfg(feature = "minijinja")]
    pub(super) minijinja: &'a super::jinja::Configures,
}

impl Template<'_> {
    /// The view's name, as it was given, such as `users.index`.
    #[must_use]
    pub const fn name(&self) -> &str {
        self.name
    }

    /// The template's file, or where it was embedded from, for messages.
    /// Read the template with [`source`](Self::source).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    /// The template's source: read from its file, or from the binary when
    /// it's embedded, as a package's views are.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read, or isn't UTF-8.
    pub fn source(&self) -> Result<Cow<'static, str>> {
        Ok(self.file.contents()?)
    }

    /// The extension the file was found by, which chose this engine.
    #[must_use]
    pub fn extension(&self) -> &str {
        &self.file.extension
    }

    /// The view's data, merged over the data shared with every view. The map
    /// is a copy, built for engines that take one map. Engines that can
    /// layer maps should use [`data_layers`](Self::data_layers) instead.
    ///
    /// The map also holds [markup](Self::markup) as strings. An engine that
    /// escapes values must display those strings as they are.
    #[must_use]
    pub fn data(&self) -> Map<String, Value> {
        let mut data = (**self.shared).clone();
        for layer in [self.request, self.data] {
            data.extend(layer.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
        for (name, markup) in self.markup {
            data.insert(name.clone(), Value::String(markup.as_str().to_owned()));
        }
        data
    }

    /// Markup to display as it is, without escaping, by name, as given with
    /// [`View::with_html`](super::View::with_html). Markup replaces data
    /// with the same names.
    #[must_use]
    pub const fn markup(&self) -> &[(String, Html)] {
        self.markup
    }

    /// The view's data in its three layers, plus its markup. Each layer
    /// replaces the ones before it where names collide. The application's
    /// layer is the same map on every render, so an engine may convert it
    /// once and keep the result.
    #[must_use]
    pub const fn data_layers(&self) -> DataLayers<'_> {
        DataLayers {
            shared: self.shared,
            request: self.request,
            view: self.data,
            markup: self.markup,
        }
    }

    /// The one block to render instead of the whole template, as with
    /// [`View::fragment`](super::View::fragment).
    #[must_use]
    pub const fn block(&self) -> Option<&str> {
        self.block
    }

    /// The finder for the templates this one refers to, such as its layout.
    #[must_use]
    pub const fn finder(&self) -> &Arc<ViewFinder> {
        self.finder
    }

    /// The request's session, for templates' helpers such as `session(..)`.
    /// It is `None` outside routes that start a session, such as those in the
    /// `web` group.
    #[must_use]
    pub const fn session(&self) -> Option<&Session> {
        self.session
    }

    /// Whether the application is in debug mode. In debug mode, engines should
    /// read templates again on every render.
    #[must_use]
    pub const fn debug(&self) -> bool {
        self.config.app.debug
    }

    /// The application's configuration.
    #[must_use]
    pub const fn config(&self) -> &Config {
        self.config
    }
}

/// The template, without its data, session and configuration, which may
/// hold secrets.
impl fmt::Debug for Template<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Template")
            .field("name", &self.name)
            .field("file", &self.file)
            .field("block", &self.block)
            .finish_non_exhaustive()
    }
}

/// A view's data in layers, as [`Template::data_layers`] returns it.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DataLayers<'a> {
    /// The data the application shares with every view.
    pub shared: &'a Arc<Map<String, Value>>,
    /// The data shared with the views of this request.
    pub request: &'a Map<String, Value>,
    /// The view's own data.
    pub view: &'a Map<String, Value>,
    /// Markup to display as it is, which replaces data with the same names in every layer above.
    pub markup: &'a [(String, Html)],
}

/// An error in a template, at a file and line. Engines report these errors
/// so the debug page can show the template's source around the line.
#[derive(Debug)]
pub struct TemplateError {
    message: String,
    path: PathBuf,
    line: Option<usize>,
    contents: Option<Cow<'static, str>>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl TemplateError {
    /// An error in the template at the path.
    pub fn new(message: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            message: message.into(),
            path: path.into(),
            line: None,
            contents: None,
            source: None,
        }
    }

    /// The error's line, counting from one.
    #[must_use]
    pub const fn line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }

    /// The template's source, as [`Template::source`] or
    /// [`ViewFile::contents`] read it, for the debug page to show around the
    /// line. Without the source, the page reads the template's path, which may
    /// not exist on disk for an embedded view.
    #[must_use]
    pub fn contents(mut self, contents: impl Into<Cow<'static, str>>) -> Self {
        self.contents = Some(contents.into());
        self
    }

    /// The error that caused this one.
    #[must_use]
    pub fn caused_by(mut self, source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// The message, without the location.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The template's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The line, if it's known.
    #[must_use]
    pub const fn line_number(&self) -> Option<usize> {
        self.line
    }

    pub(crate) fn file_contents(&self) -> Option<&str> {
        self.contents.as_deref()
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}", self.message, self.path.display())?;
        if let Some(line) = self.line {
            write!(f, ":{line}")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for TemplateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

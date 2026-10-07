//! The built-in engine: [MiniJinja](https://docs.rs/minijinja), for views
//! written in Jinja's syntax.

mod attributes;
mod dates;
mod routes;

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, Weak};

use minijinja::value::{Rest, ValueKind, merge_maps};
use minijinja::{AutoEscape, Environment, ErrorKind, UndefinedBehavior, Value};

use super::{Engine, Html, Template, TemplateError, ViewFinder};
use crate::context::Context;
use crate::error::Result;
use crate::html::escape_into;

/// The functions templates have. View data with one of their names hides
/// it, as Jinja scopes them, which an error then explains.
const HELPERS: &[&str] = &[
    "attributes",
    "vite",
    "vite_react_refresh",
    "url",
    "route",
    "vendor_asset",
    "csrf_token",
    "csrf_field",
    "session",
    "old",
];

pub(crate) type Configure = Arc<dyn Fn(&mut Environment<'static>) + Send + Sync>;

/// The application's and its packages' configuration of the engine, from
/// [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
#[derive(Clone, Default)]
pub(crate) struct Configures(pub(crate) Arc<[Configure]>);

impl fmt::Debug for Configures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} configure callbacks", self.0.len())
    }
}

/// Renders views in Jinja's syntax with MiniJinja: Laravel Omega's default engine,
/// for `.html` files.
///
/// Templates find each other with view names, as in
/// `{% extends "layouts.app" %}`, and have Laravel Omega's helpers: the functions
/// `vite(..)`, `vite_react_refresh()`, `url(..)`, `route(..)`, `vendor_asset(..)`, `csrf_token()`,
/// `csrf_field()`, `session(name)`, `old(name)` and `attributes(..)`, and the filter `js`.
/// Strings are escaped as PHP Laravel's `e()` escapes them, `None` prints
/// nothing, and printing or looping over data a view wasn't given is an
/// error.
///
/// Add filters and functions of your own with [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
/// [`configure`](Self::configure) configures an engine of its own, such as
/// one registered for another extension.
pub struct MiniJinja {
    configure: Vec<Configure>,
    /// Environments by application and extension, kept outside of debug
    /// mode: an engine may serve several applications.
    ///
    /// One per application and extension, so usually a single entry: a
    /// list scanned under a read lock, which concurrent renders share, and
    /// which needs no key built on every render.
    ///
    /// An application is known by a weak reference to its finder, which
    /// keeps the finder's address from being reused by another while the
    /// entry exists, and lets the entry go once the application is dropped.
    environments: RwLock<Vec<Cached>>,
}

type Cached = (Weak<ViewFinder>, String, Arc<Prepared>);

/// An environment, with the data the application shares with every view
/// already converted.
struct Prepared {
    environment: Environment<'static>,
    shared: Value,
}

impl MiniJinja {
    /// The engine, with Laravel Omega's helpers.
    pub fn new() -> Self {
        Self {
            configure: Vec::new(),
            environments: RwLock::default(),
        }
    }

    /// Adjust each environment the engine builds, such as to add filters,
    /// functions and globals.
    #[must_use]
    pub fn configure(mut self, configure: impl Fn(&mut Environment<'static>) + Send + Sync + 'static) -> Self {
        self.configure.push(Arc::new(configure));
        self
    }

    fn prepared(&self, template: &Template<'_>) -> Arc<Prepared> {
        let prepare = || {
            Arc::new(Prepared {
                environment: self.environment(template),
                shared: Value::from_serialize(&**template.data_layers().shared),
            })
        };

        // A fresh environment reads templates again, so edits show up
        // without a restart.
        if template.debug() {
            return prepare();
        }

        let finder = template.finder();
        let extension = template.extension();
        let find = |environments: &[Cached]| {
            environments
                .iter()
                .find(|(app, kind, _)| std::ptr::eq(app.as_ptr(), Arc::as_ptr(finder)) && kind == extension)
                .map(|(_, _, prepared)| Arc::clone(prepared))
        };

        if let Some(prepared) = find(&self.environments.read().unwrap_or_else(PoisonError::into_inner)) {
            return prepared;
        }

        // The first render: build it outside the lock, since `configure`
        // callbacks and shared data run the application's code, which may
        // render views too. Concurrent first renders may each build one;
        // the first to finish is kept.
        let prepared = prepare();

        let mut environments = self.environments.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(prepared) = find(&environments) {
            return prepared;
        }
        environments.retain(|(app, _, _)| app.strong_count() > 0);
        environments.push((Arc::downgrade(finder), extension.to_owned(), Arc::clone(&prepared)));
        prepared
    }

    fn environment(&self, template: &Template<'_>) -> Environment<'static> {
        let mut environment = Environment::new();
        environment.set_debug(template.debug());

        // Weak, so the cached environment doesn't keep its application's
        // finder alive.
        let finder = Arc::downgrade(template.finder());
        let extension = template.extension().to_owned();
        environment.set_loader(move |name| load(&finder, &extension, name));

        // Every template is HTML, whatever its name says, and strings are
        // escaped as PHP Laravel's `e()` does: MiniJinja's own escaping also
        // turns every `/` into `&#x2f;`, which is valid but mangles each URL
        // in the page's source.
        environment.set_auto_escape_callback(|_| AutoEscape::Html);
        environment.set_formatter(|output, state, value| {
            if value.is_none() {
                // As Blade prints `null`: nothing, rather than "None".
                return Ok(());
            }
            if let Some(attributes) = value.downcast_object_ref::<attributes::TemplateAttributes>() {
                // Its values are escaped already, each as it should be.
                return Ok(output.write_str(&attributes.markup())?);
            }
            if value.kind() == ValueKind::Bool {
                return Ok(output.write_str(if value.is_true() { "true" } else { "false" })?);
            }
            if state.auto_escape() != AutoEscape::Html || value.is_safe() {
                return minijinja::escape_formatter(output, state, value);
            }
            match value.as_str() {
                Some(text) => {
                    let mut escaped = String::with_capacity(text.len());
                    escape_into(text, &mut escaped);
                    Ok(output.write_str(&escaped)?)
                }
                None => minijinja::escape_formatter(output, state, value),
            }
        });

        // Printing or looping over a misspelled variable is an error, rather
        // than nothing; checking one with `if` is still fine.
        environment.set_undefined_behavior(UndefinedBehavior::SemiStrict);

        environment.add_filter("date", dates::date);
        environment.add_filter("ago", dates::ago);
        environment.add_filter("escape", escape_filter);
        environment.add_filter("e", escape_filter);
        environment.add_filter("js", |value: Value| -> Result<Value, minijinja::Error> {
            super::js(&value)
                .map(|script| Value::from_safe_string(script.into_string()))
                .map_err(|error| helper_error(&error))
        });

        environment.add_function("vite", |entries: Rest<Value>| -> Result<Value, minijinja::Error> {
            let mut paths = Vec::new();
            for entry in entries.iter() {
                match entry.as_str() {
                    Some(path) => paths.push(path.to_owned()),
                    None => {
                        for path in entry.try_iter()? {
                            paths.push(path.to_string());
                        }
                    }
                }
            }
            Ok(Value::from_safe_string(super::vite(paths).into_string()))
        });
        environment.add_function("vite_react_refresh", || {
            Value::from_safe_string(super::vite_react_refresh().into_string())
        });
        environment.add_function("url", |path: &str| crate::url::to(path));
        environment.add_function("route", routes::route);
        environment.add_function("attributes", attributes::attributes);
        environment.add_function("vendor_asset", |namespace: &str, path: &str| {
            crate::url::vendor_asset(namespace, path)
        });
        environment.add_function("csrf_token", || {
            crate::session::csrf_token().map_err(|error| helper_error(&error))
        });
        environment.add_function("csrf_field", || {
            crate::session::csrf_field()
                .map(|field| Value::from_safe_string(field.into_string()))
                .map_err(|error| helper_error(&error))
        });
        environment.add_function("session", |name: &str| -> Result<Value, minijinja::Error> {
            let session = Context::current()
                .and_then(|context| context.session())
                .ok_or_else(|| {
                    minijinja::Error::new(
                        ErrorKind::InvalidOperation,
                        "`session()` needs a session: use it in routes of the `web` group, which start one",
                    )
                })?;
            Ok(session
                .get::<serde_json::Value>(name)
                .map_or_else(|| Value::from(()), |value| Value::from_serialize(&value)))
        });

        environment.add_function("old", |name: &str, default: Option<Value>| {
            Context::current()
                .and_then(|context| context.session())
                .and_then(|session| crate::http::request::old(&session, name))
                .map(|value| Value::from_serialize(&value))
                .unwrap_or_else(|| default.unwrap_or_else(|| Value::from(())))
        });

        // The engine's own, then the application's and its packages', from
        // `ViewConfig::minijinja`, which have the last word.
        for configure in self.configure.iter().chain(template.minijinja.0.iter()) {
            configure(&mut environment);
        }

        environment
    }
}

impl Default for MiniJinja {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine for MiniJinja {
    fn render(&self, template: &Template<'_>) -> Result<Html> {
        let layers = template.data_layers();
        let hidden: Vec<&str> = HELPERS
            .iter()
            .copied()
            .filter(|name| {
                [&**layers.shared, layers.request, layers.view]
                    .iter()
                    .any(|layer| layer.contains_key(*name))
                    || layers.markup.iter().any(|(markup, _)| markup == name)
            })
            .collect();

        let prepared = self.prepared(template);
        // Later maps take the place of earlier ones with the same names:
        // the application's data, the request's, the view's, its markup.
        let markup: std::collections::BTreeMap<&str, Value> = layers
            .markup
            .iter()
            .map(|(name, markup)| (name.as_str(), Value::from_safe_string(markup.as_str().to_owned())))
            .collect();
        let context = merge_maps([
            prepared.shared.clone(),
            Value::from_serialize(layers.request),
            Value::from_serialize(layers.view),
            Value::from(markup),
        ]);

        let failed = |error: minijinja::Error| template_error(&error, template, &hidden);
        let compiled = prepared.environment.get_template(template.name()).map_err(failed)?;
        let markup = match template.block() {
            // Evaluating the template, with its output discarded, runs its
            // `extends` and top-level `set`s without rendering its blocks:
            // the deprecated `eval_to_state` is the only way left to do it.
            #[allow(deprecated)]
            Some(block) => compiled
                .eval_to_state(&context)
                .and_then(|mut state| state.render_block(block))
                .map_err(failed)?,
            None => compiled.render(&context).map_err(failed)?,
        };
        Ok(Html::raw(markup))
    }
}

impl fmt::Debug for MiniJinja {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MiniJinja")
            .field("configure", &self.configure.len())
            .finish_non_exhaustive()
    }
}

/// Load a template by its view name, with the engine's extension.
fn load(finder: &Weak<ViewFinder>, extension: &str, name: &str) -> Result<Option<String>, minijinja::Error> {
    let finder = finder
        .upgrade()
        .ok_or_else(|| minijinja::Error::new(ErrorKind::InvalidOperation, "the application's views are gone"))?;
    let file = finder
        .find_with(name, &[extension])
        .map_err(|error| minijinja::Error::new(ErrorKind::TemplateNotFound, error.to_string()))?;

    file.contents()
        .map(|source| Some(source.into_owned()))
        .map_err(|error| {
            minijinja::Error::new(
                ErrorKind::InvalidOperation,
                format!("the view `{name}` can't be read from {}", file.path.display()),
            )
            .with_source(error)
        })
}

/// Escape a value, as Laravel Omega's formatter does: for `|e` and `|escape`.
fn escape_filter(value: &Value) -> Result<Value, minijinja::Error> {
    if value.is_safe() {
        return Ok(value.clone());
    }
    if let Some(attributes) = value.downcast_object_ref::<attributes::TemplateAttributes>() {
        return Ok(Value::from_safe_string(attributes.markup()));
    }
    if value.is_undefined() {
        return Err(minijinja::Error::from(ErrorKind::UndefinedError));
    }
    let text = if value.is_none() {
        String::new()
    } else {
        value.to_string()
    };
    let mut escaped = String::with_capacity(text.len());
    escape_into(&text, &mut escaped);
    Ok(Value::from_safe_string(escaped))
}

/// A MiniJinja error, at the file and line of the template it's in.
///
/// Calling a helper that view data hides fails as calling a string does,
/// which doesn't say why: then the message names the data.
fn template_error(error: &minijinja::Error, template: &Template<'_>, hidden: &[&str]) -> crate::Error {
    let not_callable = error.kind() == ErrorKind::InvalidOperation
        && error.detail().is_some_and(|detail| detail.ends_with("is not callable"));

    let message = match (error.detail(), hidden) {
        (_, [name]) if not_callable => {
            format!("`{name}` is view data here, which hides the `{name}()` helper: rename the data")
        }
        (_, [_, ..]) if not_callable => {
            let names: Vec<String> = hidden.iter().map(|name| format!("`{name}`")).collect();
            format!(
                "{} are view data here, which hide the helpers with those names: rename the data",
                names.join(", ")
            )
        }
        (Some(detail), _) => format!("{}: {detail}", error.kind()),
        (None, _) => error.kind().to_string(),
    };

    // The error may be in another template, such as the layout.
    let path = error
        .name()
        .filter(|name| *name != template.name())
        .and_then(|name| template.finder().find_with(name, &[template.extension()]).ok())
        .map_or_else(|| template.path().to_owned(), |file| file.path);

    let mut located = TemplateError::new(message, path);
    if let Some(line) = error.line() {
        located = located.line(line);
    }
    located.into()
}

/// An error of one of Laravel Omega's helpers, for MiniJinja to report with the
/// template's name and line.
fn helper_error(error: &crate::Error) -> minijinja::Error {
    minijinja::Error::new(ErrorKind::InvalidOperation, error.to_string())
}

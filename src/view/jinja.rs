//! The built-in engine: [MiniJinja](https://docs.rs/minijinja), for views
//! written in Jinja's syntax.

mod attributes;
mod dates;
mod routes;

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, Weak};

use minijinja::value::{Rest, ValueKind, merge_maps};
use minijinja::{AutoEscape, Environment, ErrorKind, Output, State, UndefinedBehavior, Value};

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

pub type Configure = Arc<dyn Fn(&mut Environment<'static>) + Send + Sync>;

/// The application's and its packages' configuration of the engine, from
/// [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
#[derive(Clone, Default)]
pub struct Configures(pub(crate) Arc<[Configure]>);

impl fmt::Debug for Configures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} configure callbacks", self.0.len())
    }
}

/// Renders views in Jinja's syntax with `MiniJinja`: Laravel Omega's default
/// engine, for `.html` files.
///
/// Templates find each other with view names, as in
/// `{% extends "layouts.app" %}`, and have Laravel Omega's helpers: the
/// functions `vite(..)`, `vite_react_refresh()`, `url(..)`, `route(..)`,
/// `vendor_asset(..)`, `csrf_token()`, `csrf_field()`, `session(name)`,
/// `old(name)` and `attributes(..)`, and the filter `js`. Strings escape
/// HTML special characters without escaping slashes, `None` prints nothing,
/// and printing or looping over data a view wasn't given is an error.
///
/// Add filters and functions of your own with
/// [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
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
    #[must_use]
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
                shared: json_map(template.data_layers().shared),
            })
        };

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

        // Build outside the lock because configuration callbacks may render views again...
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

        // A weak reference prevents the cached environment from keeping its application's finder alive...
        let finder = Arc::downgrade(template.finder());
        let extension = template.extension().to_owned();
        environment.set_loader(move |name| load(&finder, &extension, name));

        // Treat every template as HTML and preserve slashes so URLs remain readable in the page source...
        environment.set_auto_escape_callback(|_| AutoEscape::Html);
        environment.set_formatter(format);

        environment.set_undefined_behavior(UndefinedBehavior::SemiStrict);

        environment.add_filter("date", dates::date);
        environment.add_filter("for_humans", dates::for_humans);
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
                .map_or_else(|| Value::from(()), |value| json_value(&value)))
        });

        environment.add_function("error", error);
        environment.add_function("old", |name: &str, default: Option<Value>| {
            Context::current()
                .and_then(|context| context.session())
                .and_then(|session| session.old(name))
                .map_or_else(
                    || default.unwrap_or_else(|| Value::from(())),
                    |value| json_value(&value),
                )
        });

        // ViewConfig callbacks run after the engine's callbacks and have the last word...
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
        let prepared = self.prepared(template);

        let markup: std::collections::BTreeMap<&str, Value> = layers
            .markup
            .iter()
            .map(|(name, markup)| (name.as_str(), Value::from_safe_string(markup.as_str().to_owned())))
            .collect();
        let context = merge_maps([
            prepared.shared.clone(),
            json_map(layers.request),
            json_map(layers.view),
            Value::from(markup),
        ]);

        let failed = |error: minijinja::Error| template_error(error, template);
        let compiled = prepared.environment.get_template(template.name()).map_err(failed)?;
        let markup = match template.block() {
            // eval_to_state runs extends and top-level assignments without rendering blocks...
            // This deprecated API remains necessary to render a fragment with the initialized template state...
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

fn json_map(map: &serde_json::Map<String, serde_json::Value>) -> Value {
    map.iter()
        .map(|(name, value)| (name.clone(), json_value(value)))
        .collect()
}

fn json_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(value) => Value::from(*value),
        serde_json::Value::String(value) => Value::from(value.clone()),
        serde_json::Value::Array(values) => values.iter().map(json_value).collect(),
        serde_json::Value::Object(map) => json_map(map),
        // Convert numbers directly instead of exposing their private serialization representation...
        serde_json::Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Value::from(value)
            } else if let Some(value) = number.as_u64() {
                Value::from(value)
            } else if let Some(value) = number.as_f64().filter(|value| value.is_finite()) {
                Value::from(value)
            } else {
                Value::from(number.to_string())
            }
        }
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

/// Display a value: `none` as nothing, booleans as `true` and `false`,
/// attributes as their markup, and strings escaped for HTML.
/// `{{ error("email") }}`: the field's first message from `errors`, or
/// nothing. Fields are named with dots, as in `old(..)`.
fn error(state: &State<'_, '_>, field: &str) -> Value {
    state
        .lookup("errors")
        .and_then(|errors| errors.get_item(&Value::from(field)).ok())
        .filter(|messages| messages.kind() == ValueKind::Seq)
        .and_then(|messages| messages.get_item(&Value::from(0)).ok())
        .filter(|message| !message.is_undefined())
        .unwrap_or_else(|| Value::from(()))
}

fn format(output: &mut Output<'_>, state: &State<'_, '_>, value: &Value) -> Result<(), minijinja::Error> {
    if value.is_none() {
        return Ok(());
    }
    if let Some(attributes) = value.downcast_object_ref::<attributes::TemplateAttributes>() {
        // Attribute values already carry their individual escaping policies...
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

/// A `MiniJinja` error, at the file and line of the template it's in, caused
/// by whatever caused it, such as a template that isn't UTF-8.
fn template_error(error: minijinja::Error, template: &Template<'_>) -> crate::Error {
    let message = match hidden_helpers(&error, template).as_slice() {
        [] => match error.detail() {
            Some(detail) => format!("{}: {detail}", error.kind()),
            None => error.kind().to_string(),
        },
        [name] => format!("`{name}` is view data here, which hides the `{name}()` helper: rename the data"),
        names => {
            let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
            format!(
                "{} are view data here, which hide the helpers with those names: rename the data",
                names.join(", ")
            )
        }
    };

    // The error may belong to another template, such as the layout...
    let (path, contents) = match error
        .name()
        .filter(|name| *name != template.name())
        .and_then(|name| template.finder().find_with(name, &[template.extension()]).ok())
    {
        Some(file) => {
            let contents = file.contents().ok();
            (file.path, contents)
        }
        None => (template.path().to_owned(), template.source().ok()),
    };

    let mut located = TemplateError::new(message, path);
    if let Some(line) = error.line() {
        located = located.line(line);
    }
    if let Some(contents) = contents {
        located = located.contents(contents);
    }
    // The MiniJinja error repeats the message, so it's kept only for the cause it carries...
    if std::error::Error::source(&error).is_some() {
        located = located.caused_by(error);
    }
    located.into()
}

/// The helpers that view data hides, when the error could be calling one:
/// that fails as calling a string does, which doesn't say why.
fn hidden_helpers(error: &minijinja::Error, template: &Template<'_>) -> Vec<&'static str> {
    let not_callable = error.kind() == ErrorKind::InvalidOperation
        && error.detail().is_some_and(|detail| detail.ends_with("is not callable"));
    if !not_callable {
        return Vec::new();
    }

    let layers = template.data_layers();
    HELPERS
        .iter()
        .copied()
        .filter(|name| {
            [&**layers.shared, layers.request, layers.view]
                .iter()
                .any(|layer| layer.contains_key(*name))
                || layers.markup.iter().any(|(markup, _)| markup == name)
        })
        .collect()
}

/// An error of one of Laravel Omega's helpers, for `MiniJinja` to report
/// with the template's name and line.
fn helper_error(error: &crate::Error) -> minijinja::Error {
    minijinja::Error::new(ErrorKind::InvalidOperation, error.to_string())
}

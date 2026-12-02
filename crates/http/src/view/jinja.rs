mod attributes;
mod dates;
mod routes;

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, Weak};

use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Rest, ValueKind, merge_maps};
use minijinja::{AutoEscape, Environment, ErrorKind, Output, State, UndefinedBehavior, Value};

use super::{DataLayers, Engine, Format, Html, Template, TemplateError, ViewFinder};
use crate::error::Result;
use crate::html::escape;
use crate::session::Session;

pub(crate) type Configure = Arc<dyn Fn(&mut Environment<'static>) + Send + Sync>;

/// Renders views in Jinja's syntax with `MiniJinja`. It is the default engine, for `.html`
/// files.
///
/// Templates find each other with view names, as in `{% extends "layouts.app" %}`, and have
/// the framework's helpers: the functions `vite(..)`, `vite_react_refresh()`, `url(..)`,
/// `route(..)`, `vendor_asset(..)`, `head()`, `csrf_token()`, `csrf_field()`, `session(name)`,
/// `old(name)`, `error(name)`, `feature(name)`, and `attributes(..)`, the filters `js`, `date`,
/// `for_humans`, and `compact_for_humans`, and the globals `app_name` and `app_url`. Strings escape HTML special
/// characters without escaping slashes, `None` prints nothing, and printing or looping over
/// data a view wasn't given is an error.
///
/// `date` and `for_humans` read a timestamp such as `2026-10-05T14:30:00Z`, a date and time
/// without a zone, a date such as `2026-10-05`, or a Unix timestamp. They read a value without
/// an offset as UTC, or in the timezone given as `date(tz=..)`. `for_humans` describes a date
/// without a time in days, so today's date is `today`. A missing date displays nothing.
/// `compact_for_humans` takes the same values as `for_humans` and abbreviates the unit.
///
/// Add filters and functions of your own with
/// [`ViewConfig::minijinja`](super::ViewConfig::minijinja).
///
/// The engine needs the `minijinja` feature, which is on by default. An application that
/// renders no views of its own may turn off the default features and keep the ones it uses,
/// such as `inertia`.
pub struct MiniJinja {
    environments: RwLock<Vec<Cached>>,
}

type Cached = (Weak<ViewFinder>, String, Format, Arc<Prepared>);

struct Prepared {
    environment: Environment<'static>,
    shared: Value,
}

impl MiniJinja {
    /// Creates the engine with the framework's helpers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            environments: RwLock::default(),
        }
    }

    fn prepared(&self, template: &Template<'_>) -> Arc<Prepared> {
        let prepare = || {
            Arc::new(Prepared {
                environment: self.environment(template),
                shared: Value::from_object(LazyJson::root(template.data_arcs().shared)),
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
                .find(|(app, kind, format, _)| {
                    std::ptr::eq(app.as_ptr(), Arc::as_ptr(finder)) && kind == extension && *format == template.format()
                })
                .map(|(_, _, _, prepared)| Arc::clone(prepared))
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
        let gone: Vec<Cached> = environments
            .extract_if(.., |(app, _, _, _)| app.strong_count() == 0)
            .collect();
        environments.push((
            Arc::downgrade(finder),
            extension.to_owned(),
            template.format(),
            Arc::clone(&prepared),
        ));
        drop(environments);
        // Drop the environments of finished applications after the lock, since they hold application filters...
        drop(gone);

        prepared
    }

    fn environment(&self, template: &Template<'_>) -> Environment<'static> {
        let mut environment = Environment::new();
        environment.set_debug(template.debug());

        let finder = Arc::downgrade(template.finder());
        let extension = template.extension().to_owned();
        environment.set_loader(move |name| load(&finder, &extension, name));

        let escape = if template.is_plain_text() {
            AutoEscape::None
        } else {
            AutoEscape::Html
        };
        environment.set_auto_escape_callback(move |_| escape);
        environment.set_formatter(format);

        environment.set_undefined_behavior(UndefinedBehavior::SemiStrict);

        environment.add_global("app_name", template.config().app.name.clone());
        environment.add_global("app_url", template.config().app.url.clone());
        environment.add_global("mail_logo", Value::from(template.config().mail.logo.clone()));
        environment.add_global("mail_text", template.format() == Format::TextVersion);

        environment.add_filter("date", dates::date);
        environment.add_filter("for_humans", |value: &Value| dates::for_humans(value, false));
        environment.add_filter("compact_for_humans", |value: &Value| dates::for_humans(value, true));
        environment.add_filter("escape", escape_filter);
        environment.add_filter("e", escape_filter);
        environment.add_filter("js", |value: Value| -> Result<Value, minijinja::Error> {
            super::js(&value)
                .map(|script| Value::from_safe_string(script.into_string()))
                .map_err(|error| helper_error(&error))
        });

        environment.add_function("vite", |entries: Rest<Value>| -> Result<Value, minijinja::Error> {
            Ok(Value::from_safe_string(super::vite(strings(&entries)?).into_string()))
        });
        environment.add_function("vite_react_refresh", || {
            Value::from_safe_string(super::vite_react_refresh().into_string())
        });
        environment.add_function("csp_nonce", || super::csp_nonce().unwrap_or_default());
        environment.add_function("head", |state: &State| {
            if state.lookup("inertia_head").is_some() {
                return Err(minijinja::Error::new(
                    ErrorKind::InvalidOperation,
                    "`head()` can't be used in an Inertia root view, because `{{ inertia_head }}` already renders the head",
                ));
            }

            crate::head::render()
                .map(|head| Value::from_safe_string(head.into_string()))
                .map_err(|error| helper_error(&error))
        });
        environment.add_function("url", |path: &str| crate::url::to(path));
        environment.add_function("route", routes::route);
        environment.add_function("attributes", attributes::attributes);
        environment.add_function("vendor_asset", |namespace: &str, path: &str| {
            crate::url::vendor_asset(namespace, path)
        });
        environment.add_function("csrf_token", |state: &State| {
            needed_session(state, "csrf_token").map(|session| session.token())
        });
        environment.add_function("csrf_field", |state: &State| {
            needed_session(state, "csrf_field")
                .map(|session| Value::from_safe_string(crate::session::token_field(&session.token()).into_string()))
        });
        environment.add_function(
            "session",
            |state: &State, name: &str| -> Result<Value, minijinja::Error> {
                Ok(needed_session(state, "session")?
                    .get::<serde_json::Value>(name)
                    .map_or_else(|| Value::from(()), |value| json_value(&value)))
            },
        );

        environment.add_function("error", error);
        environment.add_function("old", |state: &State, name: &str, default: Option<Value>| {
            let value = old_input(state, name)
                .or_else(|| session(state).and_then(|session| session.old::<serde_json::Value>(name)));
            value.map_or_else(
                || default.unwrap_or_else(|| Value::from(())),
                |value| json_value(&value),
            )
        });

        for configure in template.minijinja {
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
        let arcs = template.data_arcs();
        let prepared = self.prepared(template);

        let markup: std::collections::BTreeMap<&str, Value> = layers
            .markup
            .iter()
            .map(|(name, markup)| (name.as_str(), Value::from_safe_string(markup.as_str().to_owned())))
            .collect();
        let session = template
            .session()
            .map(|session| Value::from_iter([(SESSION, Value::from_object(TemplateSession(session.clone())))]));
        let old = template
            .old_input()
            .map(|input| Value::from_iter([(OLD_INPUT, Value::from_object(TemplateOldInput(input.clone())))]));
        let context = merge_maps([
            session.unwrap_or_default(),
            old.unwrap_or_default(),
            prepared.shared.clone(),
            Value::from_object(LazyJson::root(arcs.request)),
            Value::from_object(LazyJson::root(arcs.view)),
            error_context(&layers),
            Value::from(markup),
        ]);

        let failed = |error: minijinja::Error| template_error(error, template, &prepared.environment);
        let compiled = prepared.environment.get_template(template.name()).map_err(failed)?;
        let markup = match template.block() {
            #[expect(
                deprecated,
                reason = "`eval_to_state` is the only way to render one block with the template's extends and assignments"
            )]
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
        f.debug_struct("MiniJinja").finish_non_exhaustive()
    }
}

/// The context key of the session the template was rendered with, which no template variable can name.
const SESSION: &str = "laravel::session";
/// The context key of old input attached directly to a view, which no template variable can name.
const OLD_INPUT: &str = "laravel::old_input";

#[derive(Debug)]
struct TemplateSession(Session);

impl Object for TemplateSession {}

#[derive(Debug)]
struct TemplateOldInput(serde_json::Map<String, serde_json::Value>);

impl Object for TemplateOldInput {}

/// A form's validation errors, keyed by field path. Missing fields yield an empty list so
/// templates can loop over `errors.email` or `form_errors.login.email` without guarding each step,
/// while `{% if errors %}` and `|items` reflect only the fields that failed.
#[derive(Debug)]
struct ErrorBag(serde_json::Map<String, serde_json::Value>);

impl Object for ErrorBag {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.0.is_empty()
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        Some(self.0.len())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.0.keys().cloned().map(Value::from).collect())
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let key = key.as_str()?;
        Some(
            self.0
                .get(key)
                .map(json_value)
                .unwrap_or_else(|| Value::from(Vec::<Value>::new())),
        )
    }
}

/// Validation errors grouped by form name. Missing forms yield an empty [`ErrorBag`] so templates
/// can read `form_errors.login` and `form_errors.login.email` on pages with no errors.
#[derive(Debug)]
struct FormErrors(serde_json::Map<String, serde_json::Value>);

impl Object for FormErrors {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.0.is_empty()
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        Some(self.0.len())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.0.keys().cloned().map(Value::from).collect())
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let key = key.as_str()?;
        let bag = match self.0.get(key) {
            Some(serde_json::Value::Object(map)) => ErrorBag(map.clone()),
            Some(other) => return Some(json_value(other)),
            None => ErrorBag(serde_json::Map::new()),
        };
        Some(Value::from_object(bag))
    }
}

/// A JSON map or sequence the template reads lazily: a key is converted into a template
/// value only when the template reads it, so a list page pays for the fields it prints and
/// not for the fields it passes.
///
/// The object holds the layer's whole map and the path to the value it stands for, so
/// reading a nested value never copies the JSON it skips over.
#[derive(Debug)]
struct LazyJson {
    root: Arc<serde_json::Map<String, serde_json::Value>>,
    path: Vec<Segment>,
}

/// One step down a JSON tree: a map's key or a sequence's index.
#[derive(Debug, Clone)]
enum Segment {
    Key(String),
    Index(usize),
}

/// The JSON value a [`LazyJson`] stands for, borrowed from its layer's map.
enum Node<'a> {
    Map(&'a serde_json::Map<String, serde_json::Value>),
    Seq(&'a [serde_json::Value]),
    Leaf,
}

fn classify(value: &serde_json::Value) -> Node<'_> {
    match value {
        serde_json::Value::Object(map) => Node::Map(map),
        serde_json::Value::Array(values) => Node::Seq(values),
        _ => Node::Leaf,
    }
}

impl LazyJson {
    /// A lazy object for a whole data layer.
    fn root(map: Arc<serde_json::Map<String, serde_json::Value>>) -> Self {
        Self {
            root: map,
            path: Vec::new(),
        }
    }

    /// The value this object stands for, or `None` when its path no longer resolves.
    fn resolve(&self) -> Option<Node<'_>> {
        let mut node = Node::Map(self.root.as_ref());
        for segment in &self.path {
            node = match (node, segment) {
                (Node::Map(map), Segment::Key(key)) => classify(map.get(key)?),
                (Node::Seq(values), Segment::Index(index)) => classify(values.get(*index)?),
                _ => return None,
            };
        }
        Some(node)
    }

    /// A lazy object for one step down from this one.
    fn child(&self, segment: Segment) -> Self {
        let mut path = self.path.clone();
        path.push(segment);
        Self {
            root: Arc::clone(&self.root),
            path,
        }
    }

    /// The template value for a child of this object: a map or sequence stays lazy, and
    /// anything else converts with [`json_value`].
    fn convert(&self, segment: Segment, value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Object(_) | serde_json::Value::Array(_) => Value::from_object(self.child(segment)),
            value => json_value(value),
        }
    }
}

impl Object for LazyJson {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        match self.resolve() {
            Some(Node::Map(_)) => ObjectRepr::Map,
            Some(Node::Seq(_)) => ObjectRepr::Seq,
            // A lazy object always stands for a map or a sequence; anything else is
            // unreachable, and reads as a plain value.
            _ => ObjectRepr::Plain,
        }
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match self.resolve()? {
            Node::Map(map) => {
                let key = key.as_str()?;
                let value = map.get(key)?;
                Some(self.convert(Segment::Key(key.to_owned()), value))
            }
            Node::Seq(values) => {
                let index = key.as_usize()?;
                let value = values.get(index)?;
                Some(self.convert(Segment::Index(index), value))
            }
            Node::Leaf => None,
        }
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        match self.resolve()? {
            Node::Map(map) => {
                let value = map.get(key)?;
                Some(self.convert(Segment::Key(key.to_owned()), value))
            }
            // Sequences take their index from the string the same way `get_value` does,
            // so `values.0` reads like `values[0]`.
            _ => self.get_value(&Value::from(key)),
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        match self.resolve() {
            Some(Node::Map(map)) => Enumerator::Values(map.keys().cloned().map(Value::from).collect()),
            Some(Node::Seq(values)) => Enumerator::Seq(values.len()),
            _ => Enumerator::Empty,
        }
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        match self.resolve() {
            Some(Node::Map(map)) => Some(map.len()),
            Some(Node::Seq(values)) => Some(values.len()),
            _ => None,
        }
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.enumerator_len().is_some_and(|len| len > 0)
    }
}

fn error_context(layers: &DataLayers<'_>) -> Value {
    let find = |name: &str| {
        layers
            .view
            .get(name)
            .or_else(|| layers.request.get(name))
            .or_else(|| layers.shared.get(name))
    };

    let mut entries = Vec::with_capacity(2);
    match find("errors") {
        Some(serde_json::Value::Object(map)) => {
            entries.push(("errors", Value::from_object(ErrorBag(map.clone()))));
        }
        None => {
            entries.push(("errors", Value::from_object(ErrorBag(serde_json::Map::new()))));
        }
        Some(_) => {}
    }
    match find("form_errors") {
        Some(serde_json::Value::Object(map)) => {
            entries.push(("form_errors", Value::from_object(FormErrors(map.clone()))));
        }
        None => {
            entries.push(("form_errors", Value::from_object(FormErrors(serde_json::Map::new()))));
        }
        Some(_) => {}
    }

    Value::from_iter(entries)
}

/// The old input attached directly to the view with `View::with_input`.
fn old_input(state: &State<'_, '_>, name: &str) -> Option<serde_json::Value> {
    let lookup = state.lookup(OLD_INPUT)?;
    let input = lookup.downcast_object_ref::<TemplateOldInput>()?;
    crate::http::input::get(&input.0, name).cloned()
}

/// The session that the template was rendered with, never the current request's session. An
/// email rendered during a request has no session.
fn session(state: &State<'_, '_>) -> Option<Session> {
    state
        .lookup(SESSION)?
        .downcast_object_ref::<TemplateSession>()
        .map(|session| session.0.clone())
}

fn needed_session(state: &State<'_, '_>, helper: &str) -> Result<Session, minijinja::Error> {
    session(state).ok_or_else(|| {
        minijinja::Error::new(
            ErrorKind::InvalidOperation,
            format!("`{helper}()` needs a session: use it in routes of the `web` group, which start one"),
        )
    })
}

/// A helper's arguments as one list of strings. Each argument is a string or a list of strings.
fn strings(args: &[Value]) -> Result<Vec<String>, minijinja::Error> {
    let mut strings = Vec::new();
    for arg in args {
        match arg.as_str() {
            Some(string) => strings.push(string.to_owned()),
            None => {
                for string in arg.try_iter()? {
                    strings.push(string.to_string());
                }
            }
        }
    }
    Ok(strings)
}

/// Converts a JSON value into a template value.
///
/// `Value::from_serialize` can't do this, because `serde_json` serializes a number as a map when
/// its `arbitrary_precision` feature is on, as it is here.
pub fn json_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(value) => Value::from(*value),
        serde_json::Value::String(value) => Value::from(value.clone()),
        serde_json::Value::Array(values) => values.iter().map(json_value).collect(),
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(name, value)| (name.clone(), json_value(value)))
            .collect(),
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

/// `{{ error("email") }}` returns the field's first message from `errors`, or
/// nothing. Fields are named with dots, as in `old(..)`. `error("email", form="login")`
/// reads the `login` form's errors instead.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
fn error(state: &State<'_, '_>, field: &str, options: Kwargs) -> Result<Value, minijinja::Error> {
    let form: Option<&str> = options.get("form")?;
    options.assert_all_used()?;

    let errors = match form {
        None => state.lookup("errors"),
        Some(form) => state
            .lookup("form_errors")
            .and_then(|forms| forms.get_item(&Value::from(form)).ok()),
    };
    Ok(errors
        .and_then(|errors| errors.get_item(&Value::from(field)).ok())
        .filter(|messages| messages.kind() == ValueKind::Seq)
        .and_then(|messages| messages.get_item(&Value::from(0)).ok())
        .filter(|message| !message.is_undefined())
        .unwrap_or_else(|| Value::from(())))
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
        Some(text) => Ok(output.write_str(&escape(text))?),
        None => minijinja::escape_formatter(output, state, value),
    }
}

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
    Ok(Value::from_safe_string(escape(&text)))
}

fn template_error(error: minijinja::Error, template: &Template<'_>, environment: &Environment<'_>) -> crate::Error {
    let message = match hidden_helpers(&error, template, environment).as_slice() {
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
    // The MiniJinja error repeats the message, so keep it only when it carries a cause...
    if std::error::Error::source(&error).is_some() {
        located = located.caused_by(error);
    }
    located.into()
}

fn hidden_helpers<'e>(
    error: &minijinja::Error,
    template: &Template<'_>,
    environment: &'e Environment<'_>,
) -> Vec<&'e str> {
    let not_callable = error.kind() == ErrorKind::InvalidOperation
        && error.detail().is_some_and(|detail| detail.ends_with("is not callable"));
    if !not_callable {
        return Vec::new();
    }

    let layers = template.data_layers();
    let mut hidden: Vec<&str> = environment
        .globals()
        .filter(|(_, value)| value.kind() == ValueKind::Plain)
        .map(|(name, _)| name)
        .filter(|name| {
            [layers.shared, layers.request, layers.view]
                .iter()
                .any(|layer| layer.contains_key(*name))
                || layers.markup.iter().any(|(markup, _)| markup == name)
        })
        .collect();
    hidden.sort_unstable();
    hidden
}

fn helper_error(error: &crate::Error) -> minijinja::Error {
    minijinja::Error::new(ErrorKind::InvalidOperation, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lazy(value: serde_json::Value) -> Value {
        let serde_json::Value::Object(map) = value else {
            panic!("a lazy object needs a JSON map");
        };
        Value::from_object(LazyJson::root(Arc::new(map)))
    }

    #[test]
    fn lazy_maps_read_one_key_without_converting_the_rest() {
        let value = lazy(serde_json::json!({
            "name": "Taylor",
            "address": {"city": "London", "postcode": "E1 1AA"},
            "tags": ["a", "b"],
        }));

        assert_eq!(value.kind(), ValueKind::Map);
        assert_eq!(value.len(), Some(3));
        assert!(value.is_true());
        assert_eq!(value.get_attr("name").unwrap().as_str(), Some("Taylor"));
        assert!(value.get_attr("missing").unwrap().is_undefined());

        let address = value.get_attr("address").unwrap();
        assert_eq!(address.kind(), ValueKind::Map);
        assert_eq!(address.get_attr("city").unwrap().as_str(), Some("London"));

        let tags = value.get_attr("tags").unwrap();
        assert_eq!(tags.kind(), ValueKind::Seq);
        assert_eq!(tags.len(), Some(2));
        assert_eq!(tags.get_item_by_index(1).unwrap().as_str(), Some("b"));
    }

    #[test]
    fn lazy_maps_compare_equal_by_content_and_serialize() {
        let value = lazy(serde_json::json!({"name": "Taylor", "age": 30}));
        let same = Value::from_iter([("age", Value::from(30)), ("name", Value::from("Taylor"))]);

        assert_eq!(value, same);
        assert_eq!(value.to_string(), "{\"name\": \"Taylor\", \"age\": 30}");
    }

    #[test]
    fn empty_lazy_maps_are_falsy() {
        let value = lazy(serde_json::json!({}));

        assert!(!value.is_true());
        assert_eq!(value.len(), Some(0));
    }
}

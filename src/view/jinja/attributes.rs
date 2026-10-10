//! `attributes(..)`: [`Attributes`] in templates, for components.

use std::fmt;
use std::sync::Arc;

use minijinja::value::{Kwargs, Object, ObjectRepr, Value, ValueKind, from_args};
use minijinja::{Error, ErrorKind, State};

use crate::view::{AttributeValue, Attributes, Html};

/// The `attributes(..)` function: a map of attributes, displayed as HTML,
/// with Blade's methods. Given attributes already, it gives them back, so
/// components can pass theirs on to others.
pub(super) fn attributes(given: Option<Value>) -> Result<Value, Error> {
    match given {
        Some(given) if given.downcast_object_ref::<TemplateAttributes>().is_some() => Ok(given),
        Some(given) if !given.is_undefined() && !given.is_none() => {
            let mut attributes = Attributes::new();
            insert_map(&mut attributes, &given)?;
            Ok(Value::from_object(TemplateAttributes(attributes)))
        }
        _ => Ok(Value::from_object(TemplateAttributes(Attributes::new()))),
    }
}

/// Attributes, in a template.
#[derive(Debug)]
pub(super) struct TemplateAttributes(Attributes);

impl TemplateAttributes {
    /// The attributes' markup, for Laravel Omega's formatter, which displays it as
    /// it is.
    pub(super) fn markup(&self) -> String {
        self.0.to_string()
    }
}

impl Object for TemplateAttributes {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.0.is_empty()
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }

    fn call_method(self: &Arc<Self>, _: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        let attributes = match method {
            "merge" => {
                let (map, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
                let mut defaults = Attributes::new();
                if let Some(map) = map {
                    insert_map(&mut defaults, &map)?;
                }
                for name in kwargs.args() {
                    insert(&mut defaults, name, &kwargs.get::<Value>(name)?)?;
                }
                self.0.merge(defaults)
            }
            "only" | "except" => {
                let names = names(args)?;
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                if method == "only" {
                    self.0.only(&names)
                } else {
                    self.0.except(&names)
                }
            }
            "has" => {
                let (name,): (&str,) = from_args(args)?;
                return Ok(Value::from(self.0.has(name)));
            }
            "get" => {
                let (name,): (&str,) = from_args(args)?;
                return Ok(match self.0.get(name) {
                    Some(AttributeValue::Text(text)) => Value::from(text.as_str()),
                    Some(AttributeValue::Html(html)) => Value::from_safe_string(html.as_str().to_owned()),
                    Some(AttributeValue::Flag(flag)) => Value::from(*flag),
                    None => Value::from(()),
                });
            }
            _ => return Err(Error::from(ErrorKind::UnknownMethod)),
        };
        Ok(Value::from_object(TemplateAttributes(attributes)))
    }
}

/// The names given to `only` and `except`: each an argument, or a list.
fn names(args: &[Value]) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for arg in args {
        match arg.as_str() {
            Some(name) => names.push(name.to_owned()),
            None => {
                for name in arg.try_iter()? {
                    names.push(name.to_string());
                }
            }
        }
    }
    Ok(names)
}

fn insert_map(attributes: &mut Attributes, map: &Value) -> Result<(), Error> {
    if map.kind() != ValueKind::Map {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("attributes are a map of names and values, not {}", map.kind()),
        ));
    }
    for name in map.try_iter()? {
        let value = map.get_item(&name)?;
        insert(attributes, &name.to_string(), &value)?;
    }
    Ok(())
}

/// An attribute from a template's value: escaped unless it's safe, left out
/// when it's `false`, `none` or undefined, and, for `class`, a list of
/// classes and maps of classes to conditions, like Blade's `@class`.
fn insert(attributes: &mut Attributes, name: &str, value: &Value) -> Result<(), Error> {
    let value = match value.kind() {
        ValueKind::Undefined | ValueKind::None => AttributeValue::Flag(false),
        ValueKind::Bool => AttributeValue::Flag(value.is_true()),
        ValueKind::String if value.is_safe() => AttributeValue::Html(Html::raw(value.to_string())),
        ValueKind::Seq | ValueKind::Map if name == "class" => AttributeValue::Text(classes(value)?.join(" ")),
        ValueKind::String | ValueKind::Number => AttributeValue::Text(value.to_string()),
        _ => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!(
                    "the attribute `{name}` is a {}: only `class` may be a list or map",
                    value.kind()
                ),
            ));
        }
    };
    attributes
        .insert(name, value)
        .map_err(|error| Error::new(ErrorKind::InvalidOperation, error.to_string()))
}

/// Classes, from a string, a list, or a map of classes to conditions.
fn classes(value: &Value) -> Result<Vec<String>, Error> {
    let mut classes = Vec::new();
    match value.kind() {
        ValueKind::Map => {
            for class in value.try_iter()? {
                if value.get_item(&class)?.is_true() {
                    classes.push(class.to_string());
                }
            }
        }
        ValueKind::Seq => {
            for item in value.try_iter()? {
                classes.extend(classes_of(&item)?);
            }
        }
        _ => classes.extend(classes_of(value)?),
    }
    Ok(classes)
}

fn classes_of(item: &Value) -> Result<Vec<String>, Error> {
    match item.kind() {
        ValueKind::Map => classes(item),
        // Missing classes are omitted, as in ["btn", extra]...
        ValueKind::Undefined | ValueKind::None => Ok(Vec::new()),
        ValueKind::Bool if !item.is_true() => Ok(Vec::new()),
        ValueKind::String | ValueKind::Number => Ok(vec![item.to_string()]),
        kind => Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("a class is a string, or a map of classes to conditions, not a {kind}"),
        )),
    }
}

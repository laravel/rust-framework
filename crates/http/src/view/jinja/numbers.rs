use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind};

use crate::format::{Formatter, GroupingStrategy};
use crate::numeric::Decimal;

pub(super) fn error(error: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::InvalidOperation, error.to_string())
}

pub(super) fn formatter(kwargs: &Kwargs) -> Result<Formatter, Error> {
    match kwargs.get::<Option<&str>>("locale")? {
        Some(locale) => Formatter::new(locale),
        None => Formatter::current(),
    }
    .map_err(error)
}

fn numeric_formatter(kwargs: &Kwargs) -> Result<Formatter, Error> {
    let formatter = formatter(kwargs)?;
    if !kwargs.has("grouping") {
        return Ok(formatter);
    }
    let value = kwargs.get::<Value>("grouping")?;
    let strategy = match value.as_str() {
        Some("auto") => GroupingStrategy::Auto,
        Some("always") => GroupingStrategy::Always,
        Some("never") => GroupingStrategy::Never,
        Some("min2") => GroupingStrategy::Min2,
        _ => return Err(error("grouping must be auto, always, never, or min2")),
    };
    formatter.with_grouping(strategy).map_err(error)
}

fn decimal(value: &Value) -> Result<Decimal, Error> {
    if value.as_str().is_some() || value.kind() == minijinja::value::ValueKind::Number {
        value.to_string().parse().map_err(error)
    } else {
        Err(error("expected a number or canonical decimal string"))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn number(value: &Value, decimals: Option<u16>, kwargs: Kwargs) -> Result<Value, Error> {
    let formatter = numeric_formatter(&kwargs)?;
    let decimals = precision(decimals, &kwargs)?;
    kwargs.assert_all_used()?;
    if value.is_none() || value.is_undefined() {
        return Ok(Value::from(()));
    }
    formatter
        .number(&decimal(value)?, decimals)
        .map(Value::from)
        .map_err(error)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn percent(value: &Value, decimals: Option<u16>, kwargs: Kwargs) -> Result<Value, Error> {
    let formatter = numeric_formatter(&kwargs)?;
    let decimals = precision(decimals, &kwargs)?;
    kwargs.assert_all_used()?;
    if value.is_none() || value.is_undefined() {
        return Ok(Value::from(()));
    }
    formatter
        .percent(&decimal(value)?, decimals)
        .map(Value::from)
        .map_err(error)
}

fn precision(positional: Option<u16>, kwargs: &Kwargs) -> Result<u16, Error> {
    let named = kwargs.get::<Option<u16>>("decimals")?;
    if positional.is_some() && named.is_some() {
        return Err(error("decimals was supplied twice"));
    }
    let decimals = positional.or(named).unwrap_or(2);
    if decimals > 1024 {
        return Err(error(crate::format::FormatError::Precision));
    }
    Ok(decimals)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn currency(value: &Value, code: &str, kwargs: Kwargs) -> Result<Value, Error> {
    let formatter = numeric_formatter(&kwargs)?;
    kwargs.assert_all_used()?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(error(crate::format::FormatError::Currency(code.to_owned())));
    }
    if value.is_none() || value.is_undefined() {
        return Ok(Value::from(()));
    }
    formatter
        .currency(&decimal(value)?, code)
        .map(Value::from)
        .map_err(error)
}

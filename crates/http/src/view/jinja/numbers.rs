use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind};

use crate::format::Formatter;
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
pub(super) fn number(value: &Value, decimals: Option<u16>, kwargs: Kwargs) -> Result<String, Error> {
    let formatter = formatter(&kwargs)?;
    let decimals = precision(decimals, &kwargs)?;
    kwargs.assert_all_used()?;
    formatter.number(&decimal(value)?, decimals).map_err(error)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn percent(value: &Value, decimals: Option<u16>, kwargs: Kwargs) -> Result<String, Error> {
    let formatter = formatter(&kwargs)?;
    let decimals = precision(decimals, &kwargs)?;
    kwargs.assert_all_used()?;
    formatter.percent(&decimal(value)?, decimals).map_err(error)
}

fn precision(positional: Option<u16>, kwargs: &Kwargs) -> Result<u16, Error> {
    let named = kwargs.get::<Option<u16>>("decimals")?;
    if positional.is_some() && named.is_some() {
        return Err(error("decimals was supplied twice"));
    }
    Ok(positional.or(named).unwrap_or(2))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn currency(value: &Value, code: &str, kwargs: Kwargs) -> Result<String, Error> {
    let formatter = formatter(&kwargs)?;
    kwargs.assert_all_used()?;
    formatter.currency(&decimal(value)?, code).map_err(error)
}

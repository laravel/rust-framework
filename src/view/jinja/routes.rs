//! The `route(..)` function: links to routes by their handlers' paths.

use minijinja::value::{Kwargs, Rest, ValueKind};
use minijinja::{Error, ErrorKind, Value};

use crate::routing::url::Params;

/// The URL of the route whose handler's path ends with `name`, as in
/// `route("posts::show", post)`. Positional arguments fill the route's
/// parameters in order, and keyword arguments by name, or the query string.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes functions their arguments by value"
)]
pub(super) fn route(name: &str, parameters: Rest<Value>, named: Kwargs) -> Result<String, Error> {
    let mut params = Params {
        positional: parameters.iter().map(param).collect::<Result<_, _>>()?,
        named: Vec::new(),
    };
    for key in named.args() {
        params.named.push((key.to_owned(), param(&named.get::<Value>(key)?)?));
    }

    crate::routing::url::route_named(name, params)
        .map_err(|error| Error::new(ErrorKind::InvalidOperation, error.to_string()))
}

/// A parameter's value: a string or number as it is, or a map's `id`, such
/// as a post's.
fn param(value: &Value) -> Result<String, Error> {
    match value.kind() {
        ValueKind::String | ValueKind::Number => Ok(value.to_string()),
        ValueKind::Map => match value.get_attr("id")? {
            id if matches!(id.kind(), ValueKind::String | ValueKind::Number) => Ok(id.to_string()),
            _ => Err(Error::new(
                ErrorKind::InvalidOperation,
                "a route parameter given a map uses its `id`, which this one doesn't have: \
                 pass the value itself, such as `post.slug`",
            )),
        },
        kind => Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("a route parameter must be a string, a number or a map with an `id`, not {kind}"),
        )),
    }
}

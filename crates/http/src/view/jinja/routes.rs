use minijinja::value::{Kwargs, Rest, ValueKind};
use minijinja::{Error, ErrorKind, Value};

use crate::url::{Params, RouteParam};

/// The URL of the route whose handler's path ends with `name`, as in
/// `route("posts::show", post)`. Positional arguments fill the route's
/// parameters in order. Keyword arguments fill parameters by name, or else
/// the query string.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes functions their arguments by value"
)]
pub(super) fn route(name: &str, parameters: Rest<Value>, named: Kwargs) -> Result<String, Error> {
    let mut params = Params::new();
    for value in parameters.iter() {
        params.push(param(value)?);
    }
    for key in named.args() {
        params.push_named(key, param(&named.get::<Value>(key)?)?);
    }

    crate::url::route_named(name, params).map_err(|error| Error::new(ErrorKind::InvalidOperation, error.to_string()))
}

fn param(value: &Value) -> Result<TemplateParam, Error> {
    match value.kind() {
        ValueKind::String | ValueKind::Number | ValueKind::Map => Ok(TemplateParam(value.clone())),
        kind => Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("a route parameter must be a string, a number or a map with an `id`, not {kind}"),
        )),
    }
}

/// A route parameter from a template: a string, a number, or a map such as a post. A map fills a
/// placeholder with its `id`, or with the field that the placeholder names, as `{post:slug}` does.
struct TemplateParam(Value);

impl RouteParam for TemplateParam {
    fn to_route_param(&self) -> String {
        self.__to_route_field(None).unwrap_or_default()
    }

    fn __to_route_field(&self, field: Option<&str>) -> Result<String, String> {
        if self.0.kind() != ValueKind::Map {
            return Ok(self.0.to_string());
        }
        match self.0.get_attr(field.unwrap_or("id")) {
            Ok(value) if matches!(value.kind(), ValueKind::String | ValueKind::Number) => Ok(value.to_string()),
            _ => Err(match field {
                None => "a route parameter given a map uses its `id`, which this one doesn't have: \
                         pass the value itself, such as `post.slug`"
                    .to_owned(),
                Some(field) => format!("the map has no `{field}` for `{{..:{field}}}` to fill the placeholder with"),
            }),
        }
    }
}

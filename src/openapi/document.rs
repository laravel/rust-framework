use std::any::TypeId;
use std::collections::{BTreeMap, HashMap, HashSet};

use http::Method;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

use super::__private::Described;
use super::operation::{Components, Operation};
use crate::config::Config;
use crate::context::Context;
use crate::routing::RouteTable;

/// The current application's OpenAPI document.
#[track_caller]
pub(crate) fn document() -> Value {
    let context = Context::expect("the OpenAPI document");
    build(context.routes(), context.config())
}

/// The OpenAPI document of the API routes.
pub(super) fn build(routes: &RouteTable, config: &Config) -> Value {
    let described: HashMap<TypeId, fn(&mut Operation<'_>)> = inventory::iter::<Described>
        .into_iter()
        .map(|described| ((described.handler)(), described.describe))
        .collect();
    let mut components = Components {
        schemas: SchemaSettings::draft2020_12()
            .with(|settings| {
                settings.definitions_path = "/components/schemas".into();
                settings.meta_schema = None;
            })
            .into_generator(),
        responses: BTreeMap::new(),
    };
    let mut paths = Map::new();
    let mut ids = HashSet::new();

    for route in routes.api() {
        let (tag, id) = names(route.handler.name);
        // The document lists the path without optional parameters first, and wildcards as plain parameters...
        for path in route.paths.iter().rev().map(|path| path.replace("{*", "{")) {
            for method in route.methods.iter().filter(|method| **method != Method::HEAD) {
                let mut operation = Operation::new(method.clone(), &path, &mut components);
                if let Some(describe) = described.get(&route.handler.type_id()) {
                    describe(&mut operation);
                }

                let method = method.as_str().to_ascii_lowercase();
                let id = id.as_ref().map(|id| unique(id, &method, &mut ids));
                let item = paths.entry(path.clone()).or_insert_with(|| json!({}));
                item[method] = operation.into_value(tag, id);
            }
        }
    }

    let mut schemas: Vec<(String, Value)> = components.schemas.take_definitions(true).into_iter().collect();
    schemas.sort_by(|(a, _), (b, _)| a.cmp(b));

    json!({
        "openapi": "3.1.0",
        "info": { "title": config.app.name, "version": "1.0.0" },
        "servers": [{ "url": config.app.url }],
        "paths": paths,
        "components": {
            "schemas": Map::from_iter(schemas),
            "responses": components.responses,
        },
    })
}

/// The tag and operation ID of a handler, from its path after the `handlers` module: the handler
/// `app::http::handlers::users::store` is the operation `users.store`, tagged `users`. A closure
/// has neither.
fn names(handler: &str) -> (Option<&str>, Option<String>) {
    if handler.contains('{') {
        return (None, None);
    }
    let segments: Vec<&str> = handler.split("::").collect();
    let start = segments
        .iter()
        .rposition(|segment| *segment == "handlers")
        .map_or(1, |index| index + 1);
    let Some(segments) = segments.get(start..).filter(|segments| !segments.is_empty()) else {
        return (None, None);
    };
    let tag = (segments.len() > 1).then(|| segments[segments.len() - 2]);

    (tag, Some(segments.join(".")))
}

/// The ID, or for a handler of more than one operation, the ID with the method and a count.
fn unique(id: &str, method: &str, ids: &mut HashSet<String>) -> String {
    let unique = std::iter::once(id.to_owned())
        .chain((1..).map(|count| match count {
            1 => format!("{id}.{method}"),
            _ => format!("{id}.{method}{count}"),
        }))
        .find(|candidate| !ids.contains(candidate))
        .expect("the counts never run out");

    ids.insert(unique.clone());
    unique
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::handlers_module("app::http::handlers::users::store", Some("users"), Some("users.store"))]
    #[case::nested_module(
        "app::http::handlers::photos::comments::index",
        Some("comments"),
        Some("photos.comments.index")
    )]
    #[case::no_handlers_module("app::api::status", Some("api"), Some("api.status"))]
    #[case::crate_root("app::home", None, Some("home"))]
    #[case::closure("app::routes::api::{{closure}}", None, None)]
    fn handlers_name_operations(#[case] handler: &str, #[case] tag: Option<&str>, #[case] id: Option<&str>) {
        assert_eq!(names(handler), (tag, id.map(str::to_owned)));
    }
}

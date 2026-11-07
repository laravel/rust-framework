use std::collections::BTreeMap;

use http::{Method, StatusCode};
use schemars::JsonSchema;
use schemars::generate::SchemaGenerator;
use serde_json::{Map, Value, json};

use super::referenced;
use crate::http::{Created, Json, NoContent};
use crate::routing::Params;
use crate::validation::{Valid, ValidRequest, ValidatesRequest};

/// An extractor that describes what an operation accepts.
pub trait OperationInput {
    /// Describe the operation's input.
    fn describe(operation: &mut Operation<'_>);
}

/// A response that describes what an operation responds with.
pub trait OperationOutput {
    /// Describe the operation's responses.
    fn describe(operation: &mut Operation<'_>);
}

/// The schemas and error responses that the document's operations share.
pub(super) struct Components {
    pub(super) schemas: SchemaGenerator,
    pub(super) responses: BTreeMap<&'static str, Value>,
}

/// One method on one path of the document.
pub struct Operation<'a> {
    method: Method,
    path: &'a str,
    summary: Option<String>,
    description: Option<String>,
    parameters: Vec<Value>,
    body: Option<Value>,
    responses: BTreeMap<String, Value>,
    components: &'a mut Components,
}

impl<'a> Operation<'a> {
    /// An operation with a string parameter for each of the path's parameters.
    pub(super) fn new(method: Method, path: &'a str, components: &'a mut Components) -> Self {
        let mut operation = Self {
            method,
            path,
            summary: None,
            description: None,
            parameters: Vec::new(),
            body: None,
            responses: BTreeMap::new(),
            components,
        };
        let names: Vec<&str> = operation.path_parameter_names().collect();
        for name in names {
            operation.path_parameter(name, json!({ "type": "string" }));
        }

        operation
    }

    /// Set the summary from a doc comment's first paragraph, and the description from the rest.
    #[doc(hidden)]
    pub fn summarize(&mut self, documentation: Option<&str>) {
        let Some(documentation) = documentation else {
            return;
        };
        let (summary, description) = documentation.split_once("\n\n").unwrap_or((documentation, ""));

        self.summary = Some(summary.split_whitespace().collect::<Vec<_>>().join(" "));
        self.description = Some(description.trim().to_owned()).filter(|description| !description.is_empty());
    }

    fn schema<T: JsonSchema>(&mut self) -> Value {
        self.components.schemas.subschema_for::<T>().to_value()
    }

    /// A schema with its reference resolved, to read its properties.
    fn resolve(&self, schema: Value) -> Value {
        referenced(&schema)
            .and_then(|name| self.components.schemas.definitions().get(name))
            .cloned()
            .unwrap_or(schema)
    }

    fn validated<T: JsonSchema + ValidatesRequest>(&mut self) {
        let mut schema = self.schema::<T>();
        T::declared_rules().constrain(&mut schema, self.components.schemas.definitions_mut());

        if matches!(
            self.method,
            Method::GET | Method::HEAD | Method::DELETE | Method::OPTIONS
        ) {
            self.query(schema);
        } else {
            self.body = Some(schema);
        }
        self.error(StatusCode::UNPROCESSABLE_ENTITY);
    }

    /// A query parameter for each of the schema's properties.
    fn query(&mut self, schema: Value) {
        let schema = self.resolve(schema);
        let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
            return;
        };
        let required = |name: &str| {
            schema
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|required| required.iter().any(|field| field == name))
        };

        for (name, field) in properties {
            self.parameters.push(json!({
                "name": name,
                "in": "query",
                "required": required(name),
                "schema": field,
            }));
        }
    }

    /// The path parameters' types, as [`Params`] parses them: a struct's fields by name, a tuple's
    /// elements in order, or a single value.
    fn path_parameters<T: JsonSchema>(&mut self) {
        let schema = self.schema::<T>();
        let schema = self.resolve(schema);
        let names: Vec<&str> = self.path_parameter_names().collect();

        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for name in names {
                if let Some(field) = properties.get(name) {
                    self.path_parameter(name, field.clone());
                }
            }
        } else if let Some(items) = schema.get("prefixItems").and_then(Value::as_array) {
            for (name, item) in names.into_iter().zip(items) {
                self.path_parameter(name, item.clone());
            }
        } else if let [name] = names.as_slice() {
            self.path_parameter(name, schema);
        }
    }

    fn path_parameter_names(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.path
            .split('/')
            .filter_map(|segment| segment.split_once('{')?.1.strip_suffix('}'))
    }

    /// Describe a path parameter, replacing its earlier description. A path parameter is always
    /// present, so an optional type's `null` is dropped.
    fn path_parameter(&mut self, name: &str, mut schema: Value) {
        if let Some(types) = schema.get_mut("type").and_then(Value::as_array_mut) {
            types.retain(|kind| kind != "null");
            if let [kind] = types.as_slice() {
                schema["type"] = kind.clone();
            }
        }
        let parameter = json!({ "name": name, "in": "path", "required": true, "schema": schema });

        match self.parameters.iter_mut().find(|existing| existing["name"] == name) {
            Some(existing) => *existing = parameter,
            None => self.parameters.push(parameter),
        }
    }

    fn response(&mut self, status: StatusCode, content: Option<(&str, Value)>) {
        let mut response = json!({ "description": status.canonical_reason().unwrap_or("Response") });
        if let Some((media_type, schema)) = content {
            response["content"] = json!({ media_type: { "schema": schema } });
        }

        self.responses.insert(status.as_str().to_owned(), response);
    }

    /// An error response in the framework's JSON shape, shared through the document's components.
    fn error(&mut self, status: StatusCode) {
        let (name, schema) = if status == StatusCode::UNPROCESSABLE_ENTITY {
            (
                "ValidationError",
                json!({
                    "type": "object",
                    "required": ["message", "errors"],
                    "properties": {
                        "message": { "type": "string" },
                        "errors": {
                            "type": "object",
                            "description": "The messages for each invalid field, by its dotted path.",
                            "additionalProperties": { "type": "array", "items": { "type": "string" } },
                        },
                    },
                }),
            )
        } else {
            (
                "ServerError",
                json!({
                    "type": "object",
                    "required": ["message"],
                    "properties": { "message": { "type": "string" } },
                }),
            )
        };

        self.components.responses.entry(name).or_insert_with(|| {
            json!({
                "description": status.canonical_reason(),
                "content": { "application/json": { "schema": schema } },
            })
        });
        self.responses.insert(
            status.as_str().to_owned(),
            json!({ "$ref": format!("#/components/responses/{name}") }),
        );
    }

    /// The operation as the document lists it, with a `200` when nothing describes a success.
    pub(super) fn into_value(mut self, tag: Option<&str>, id: Option<String>) -> Value {
        if !self.responses.keys().any(|status| status.starts_with(['1', '2', '3'])) {
            self.response(StatusCode::OK, None);
        }

        let mut operation = Map::new();
        if let Some(tag) = tag {
            operation.insert("tags".to_owned(), json!([tag]));
        }
        if let Some(summary) = self.summary {
            operation.insert("summary".to_owned(), Value::String(summary));
        }
        if let Some(description) = self.description {
            operation.insert("description".to_owned(), Value::String(description));
        }
        if let Some(id) = id {
            operation.insert("operationId".to_owned(), Value::String(id));
        }
        if !self.parameters.is_empty() {
            operation.insert("parameters".to_owned(), Value::Array(self.parameters));
        }
        if let Some(schema) = self.body {
            operation.insert(
                "requestBody".to_owned(),
                json!({ "required": true, "content": { "application/json": { "schema": schema } } }),
            );
        }
        operation.insert("responses".to_owned(), json!(self.responses));

        Value::Object(operation)
    }
}

impl std::fmt::Debug for Operation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Operation")
            .field("method", &self.method)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl<T: JsonSchema + ValidatesRequest> OperationInput for Valid<T> {
    fn describe(operation: &mut Operation<'_>) {
        operation.validated::<T>();
    }
}

impl<T: JsonSchema + ValidatesRequest> OperationInput for ValidRequest<T> {
    fn describe(operation: &mut Operation<'_>) {
        operation.validated::<T>();
    }
}

impl<T: JsonSchema> OperationInput for Json<T> {
    fn describe(operation: &mut Operation<'_>) {
        operation.body = Some(operation.schema::<T>());
    }
}

impl<T: JsonSchema> OperationInput for Params<T> {
    fn describe(operation: &mut Operation<'_>) {
        operation.path_parameters::<T>();
    }
}

impl<T: JsonSchema> OperationOutput for Json<T> {
    fn describe(operation: &mut Operation<'_>) {
        let schema = operation.schema::<T>();
        operation.response(StatusCode::OK, Some(("application/json", schema)));
    }
}

impl<T: JsonSchema> OperationOutput for Created<T> {
    fn describe(operation: &mut Operation<'_>) {
        let schema = operation.schema::<T>();
        operation.response(StatusCode::CREATED, Some(("application/json", schema)));
    }
}

impl OperationOutput for NoContent {
    fn describe(operation: &mut Operation<'_>) {
        operation.response(StatusCode::NO_CONTENT, None);
    }
}

impl OperationOutput for () {
    fn describe(operation: &mut Operation<'_>) {
        operation.response(StatusCode::OK, None);
    }
}

impl OperationOutput for String {
    fn describe(operation: &mut Operation<'_>) {
        operation.response(StatusCode::OK, Some(("text/plain", json!({ "type": "string" }))));
    }
}

impl OperationOutput for &'static str {
    fn describe(operation: &mut Operation<'_>) {
        String::describe(operation);
    }
}

impl OperationOutput for crate::view::Html {
    fn describe(operation: &mut Operation<'_>) {
        operation.response(StatusCode::OK, Some(("text/html", json!({ "type": "string" }))));
    }
}

impl OperationOutput for crate::view::View {
    fn describe(operation: &mut Operation<'_>) {
        crate::view::Html::describe(operation);
    }
}

impl OperationOutput for crate::Error {
    fn describe(operation: &mut Operation<'_>) {
        operation.error(StatusCode::INTERNAL_SERVER_ERROR);
    }
}

impl<T: OperationOutput, E: OperationOutput> OperationOutput for Result<T, E> {
    fn describe(operation: &mut Operation<'_>) {
        T::describe(operation);
        E::describe(operation);
    }
}

impl JsonSchema for crate::hash::Password {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Password".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "string", "format": "password" })
    }
}

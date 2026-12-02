//! MCP tools, prompts, and resources backed directly by `rmcp::model`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use http::request::Parts;
use rmcp::handler::server::common::{schema_for_empty_input, schema_for_input};
use rmcp::model::{
    Annotations, CallToolResult, JsonObject, PromptArgument, PromptMessage, ResourceContents, Role, ToolAnnotations,
};
use rmcp::schemars::JsonSchema;
use serde_json::{Map, Value, json};

use super::app::{AppMeta, Visibility};
use super::extract::{Completes, Extracts};
use super::request::Completion;
use super::response::{__Read, IntoContents, IntoMessages, IntoToolResult, into_meta};
use super::server::{Icon, resolve_icons};
use crate::Result;
use crate::url::RouteParams;

pub(crate) type When = Arc<dyn Fn(Parts) -> BoxFuture<'static, Result<bool>> + Send + Sync>;
pub(crate) type ToolHandler = Arc<dyn Fn(Parts, Value) -> BoxFuture<'static, Result<CallToolResult>> + Send + Sync>;
pub(crate) type PromptHandler =
    Arc<dyn Fn(Parts, Value) -> BoxFuture<'static, Result<Vec<PromptMessage>>> + Send + Sync>;
pub(crate) type ResourceHandler =
    Arc<dyn Fn(Parts, __Read, Vec<(String, String)>) -> BoxFuture<'static, Result<Vec<ResourceContents>>> + Send + Sync>;
pub(crate) type Completer = Arc<dyn Fn(Parts, String) -> BoxFuture<'static, Result<Completion>> + Send + Sync>;

/// A compiled `#[mcp::tool]` or `#[mcp::prompt]` that knows its name at compile time.
pub trait Named: Copy + Send + Sync + 'static {
    const NAME: &'static str;
}

/// A compiled `#[mcp::tool]` handle.
pub trait ToolDefinition: Named {
    fn into_tool(self) -> Tool;
}

/// A compiled `#[mcp::prompt]` handle.
pub trait PromptDefinition: Named {
    fn into_prompt(self) -> Prompt;
}

/// A compiled `#[mcp::resource]` or `#[mcp::app]` handle.
pub trait ResourceDefinition: Copy + Send + Sync + 'static {
    const URI: &'static str;
    fn into_resource(self) -> Resource;
}

/// A compiled `#[mcp::app]` handle.
pub trait AppDefinition: ResourceDefinition {}

#[doc(hidden)]
#[must_use]
pub fn __empty_schema() -> Arc<JsonObject> {
    schema_for_empty_input()
}

#[doc(hidden)]
#[must_use]
pub fn __input_schema<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    schema_for_input::<T>().unwrap_or_else(|error| panic!("invalid MCP input schema: {error}"))
}

fn when_fn<T, F: Extracts<T, bool>>(condition: F) -> When {
    Arc::new(move |parts| condition.__call(parts))
}

fn completer_fn<T, F: Completes<T>>(complete: F) -> Completer {
    Arc::new(move |parts, value| complete.__call(parts, value))
}

#[track_caller]
fn json_object(value: Value, what: &str) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map),
        other => panic!("a tool's {what} schema must be a JSON object, not `{other}`"),
    }
}

/// A tool, built either by `#[mcp::tool]` or at runtime via [`Tool::new`].
#[derive(Clone)]
pub struct Tool {
    pub(crate) spec: rmcp::model::Tool,
    pub(crate) when: Option<When>,
    pub(crate) handler: Option<ToolHandler>,
    pub(crate) renders: Option<&'static str>,
    pub(crate) visibility: Vec<Visibility>,
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl Tool {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            spec: rmcp::model::Tool::new_with_raw(name.into(), None, schema_for_empty_input()),
            when: None,
            handler: None,
            renders: None,
            visibility: Vec::new(),
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    fn annotations(&mut self) -> &mut ToolAnnotations {
        self.spec.annotations.get_or_insert_with(ToolAnnotations::new)
    }

    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        let title = title.into();
        self.annotations().title = Some(title.clone());
        self.spec.title = Some(title);
        self
    }

    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.spec.description = Some(description.into().into());
        self
    }

    /// Sets the tool's JSON Schema `inputSchema` from a JSON object value.
    ///
    /// # Panics
    ///
    /// Panics if `schema` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn input(mut self, schema: Value) -> Self {
        self.spec.input_schema = json_object(schema, "input");
        self
    }

    /// Sets the tool's `outputSchema` from a JSON object value.
    ///
    /// # Panics
    ///
    /// Panics if `schema` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn output(mut self, schema: Value) -> Self {
        self.spec.output_schema = Some(json_object(schema, "output"));
        self
    }

    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.annotations().read_only_hint = Some(true);
        self
    }

    #[must_use]
    pub fn destructive(mut self, destructive: bool) -> Self {
        self.annotations().destructive_hint = Some(destructive);
        self
    }

    #[must_use]
    pub fn idempotent(mut self) -> Self {
        self.annotations().idempotent_hint = Some(true);
        self
    }

    #[must_use]
    pub fn open_world(mut self, open_world: bool) -> Self {
        self.annotations().open_world_hint = Some(open_world);
        self
    }

    /// Sets `_meta` on the tool definition.
    ///
    /// # Panics
    ///
    /// Panics when `meta` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn meta(mut self, meta: Value) -> Self {
        self.spec.meta = Some(into_meta(meta));
        self
    }

    #[must_use]
    pub fn when<T, F: Extracts<T, bool>>(mut self, condition: F) -> Self {
        self.when = Some(when_fn(condition));
        self
    }

    #[must_use]
    pub fn icon(mut self, icon: Icon) -> Self {
        self.spec.icons.get_or_insert_with(Vec::new).push(icon.0);
        self
    }

    /// Links this tool to an `#[mcp::app]`.
    #[must_use]
    pub fn renders<A: AppDefinition>(mut self, _app: A) -> Self {
        self.renders = Some(A::URI);
        self
    }

    #[must_use]
    pub fn visible_to(mut self, visibility: impl IntoIterator<Item = Visibility>) -> Self {
        self.visibility = visibility.into_iter().collect();
        self
    }

    /// Sets the handler for a dynamically constructed tool.
    #[must_use]
    pub fn handle<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: IntoToolResult,
    {
        let handler = Arc::new(handler);
        self.handler = Some(Arc::new(move |_, input| {
            let fut = handler(input);
            Box::pin(async move { fut.await.__into_tool_result() })
        }));
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __input_schema(mut self, schema: Arc<JsonObject>) -> Self {
        self.spec.input_schema = schema;
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __output_schema(mut self, schema: Option<Arc<JsonObject>>) -> Self {
        self.spec.output_schema = schema;
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __handle(
        mut self,
        handler: impl Fn(Parts, Value) -> BoxFuture<'static, Result<CallToolResult>> + Send + Sync + 'static,
    ) -> Self {
        self.handler = Some(Arc::new(handler));
        self
    }

    pub(crate) fn to_rmcp(&self) -> rmcp::model::Tool {
        let mut tool = self.spec.clone();
        resolve_icons(&mut tool.icons);
        if let Some(uri) = self.renders {
            let visibility: Vec<&str> = if self.visibility.is_empty() {
                vec![Visibility::Model.as_str(), Visibility::App.as_str()]
            } else {
                self.visibility.iter().map(Visibility::as_str).collect()
            };
            tool.meta.get_or_insert_default().insert(
                "ui".into(),
                json!({ "resourceUri": uri, "visibility": visibility }),
            );
        }
        tool
    }
}

/// A prompt, built either by `#[mcp::prompt]` or at runtime via [`Prompt::new`].
#[derive(Clone)]
pub struct Prompt {
    pub(crate) spec: rmcp::model::Prompt,
    pub(crate) schema: Option<Arc<JsonObject>>,
    pub(crate) when: Option<When>,
    pub(crate) handler: Option<PromptHandler>,
    pub(crate) completions: HashMap<String, Completer>,
}

impl fmt::Debug for Prompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prompt")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl Prompt {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            spec: rmcp::model::Prompt::new(name.into(), None::<String>, None),
            schema: None,
            when: None,
            handler: None,
            completions: HashMap::new(),
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.spec.title = Some(title.into());
        self
    }

    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.spec.description = Some(description.into());
        self
    }

    #[must_use]
    pub fn argument(mut self, name: &str, description: &str, required: bool) -> Self {
        let mut arg = PromptArgument::new(name).with_required(required);
        if !description.is_empty() {
            arg = arg.with_description(description);
        }
        self.spec.arguments.get_or_insert_with(Vec::new).push(arg);
        self
    }

    /// Sets `_meta` on the prompt definition.
    ///
    /// # Panics
    ///
    /// Panics when `meta` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn meta(mut self, meta: Value) -> Self {
        self.spec.meta = Some(into_meta(meta));
        self
    }

    #[must_use]
    pub fn when<T, F: Extracts<T, bool>>(mut self, condition: F) -> Self {
        self.when = Some(when_fn(condition));
        self
    }

    #[must_use]
    pub fn complete<T, F: Completes<T>>(mut self, argument: &str, function: F) -> Self {
        self.completions.insert(argument.to_owned(), completer_fn(function));
        self
    }

    #[must_use]
    pub fn icon(mut self, icon: Icon) -> Self {
        self.spec.icons.get_or_insert_with(Vec::new).push(icon.0);
        self
    }

    #[must_use]
    pub fn handle<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Map<String, Value>) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: IntoMessages,
    {
        let handler = Arc::new(handler);
        self.handler = Some(Arc::new(move |_, arguments| {
            let map = match arguments {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            let fut = handler(map);
            Box::pin(async move { fut.await.__into_messages() })
        }));
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __schema_arguments(mut self, schema: Arc<JsonObject>) -> Self {
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let args: Vec<PromptArgument> = schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, prop)| {
                let mut arg = PromptArgument::new(name.clone()).with_required(required.contains(&name.as_str()));
                if let Some(desc) = prop.get("description").and_then(Value::as_str) {
                    arg = arg.with_description(desc);
                }
                arg
            })
            .collect();
        self.spec.arguments = (!args.is_empty()).then_some(args);
        self.schema = Some(schema);
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __handle(
        mut self,
        handler: impl Fn(Parts, Value) -> BoxFuture<'static, Result<Vec<PromptMessage>>> + Send + Sync + 'static,
    ) -> Self {
        self.handler = Some(Arc::new(handler));
        self
    }

    pub(crate) fn has_schema_choices(&self) -> bool {
        self.schema.as_ref().is_some_and(|schema| {
            schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|props| props.values().any(|p| !choices_in(schema, p).is_empty()))
        })
    }

    pub(crate) fn schema_choices(&self, argument: &str) -> Vec<String> {
        let Some(schema) = &self.schema else {
            return Vec::new();
        };
        schema
            .get("properties")
            .and_then(|p| p.get(argument))
            .map(|prop| choices_in(schema, prop))
            .unwrap_or_default()
    }

    pub(crate) fn to_rmcp(&self) -> rmcp::model::Prompt {
        let mut prompt = self.spec.clone();
        resolve_icons(&mut prompt.icons);
        prompt
    }
}

/// A resource or URI template, built either by `#[mcp::resource]`/`#[mcp::app]` or [`Resource::new`].
#[derive(Clone)]
pub struct Resource {
    pub(crate) spec: rmcp::model::Resource,
    pub(crate) when: Option<When>,
    pub(crate) handler: Option<ResourceHandler>,
    pub(crate) completions: HashMap<String, Completer>,
    pub(crate) app: Option<AppMeta>,
}

impl fmt::Debug for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resource")
            .field("uri", &self.spec.uri)
            .finish_non_exhaustive()
    }
}

impl Resource {
    pub fn new(uri: impl Into<String>) -> Self {
        let uri = uri.into();
        let name = uri
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .find(|s| !s.is_empty())
            .unwrap_or(&uri)
            .to_owned();
        Self {
            spec: rmcp::model::Resource::new(uri, name),
            when: None,
            handler: None,
            completions: HashMap::new(),
            app: None,
        }
    }

    #[must_use]
    pub fn uri(&self) -> &str {
        &self.spec.uri
    }

    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.spec.name = name.into();
        self
    }

    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.spec.title = Some(title.into());
        self
    }

    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.spec.description = Some(description.into());
        self
    }

    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.spec.mime_type = Some(mime_type.into());
        self
    }

    #[must_use]
    pub fn audience(mut self, audience: impl IntoIterator<Item = Role>) -> Self {
        self.spec.annotations.get_or_insert_with(Annotations::default).audience =
            Some(audience.into_iter().collect());
        self
    }

    /// Sets the resource's priority from `0.0` to `1.0`.
    ///
    /// # Panics
    ///
    /// Panics when `priority` is outside `0.0..=1.0`.
    #[must_use]
    #[track_caller]
    pub fn priority(mut self, priority: f32) -> Self {
        assert!(
            (0.0..=1.0).contains(&priority),
            "a resource's priority is from 0.0 to 1.0, not {priority}"
        );
        self.spec.annotations.get_or_insert_with(Annotations::default).priority = Some(priority);
        self
    }

    #[must_use]
    pub fn last_modified(mut self, timestamp: impl Into<String>) -> Self {
        self.spec
            .annotations
            .get_or_insert_with(Annotations::default)
            .last_modified = Some(timestamp.into());
        self
    }

    /// Sets `_meta` on the resource definition.
    ///
    /// # Panics
    ///
    /// Panics when `meta` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn meta(mut self, meta: Value) -> Self {
        self.spec.meta = Some(into_meta(meta));
        self
    }

    #[must_use]
    pub fn when<T, F: Extracts<T, bool>>(mut self, condition: F) -> Self {
        self.when = Some(when_fn(condition));
        self
    }

    #[must_use]
    pub fn complete<T, F: Completes<T>>(mut self, variable: &str, function: F) -> Self {
        self.completions.insert(variable.to_owned(), completer_fn(function));
        self
    }

    #[must_use]
    pub fn icon(mut self, icon: Icon) -> Self {
        self.spec.icons.get_or_insert_with(Vec::new).push(icon.0);
        self
    }

    #[must_use]
    pub fn app(mut self, meta: AppMeta) -> Self {
        self.spec.mime_type = Some(super::app::MIME_TYPE.to_owned());
        self.app = Some(meta);
        self
    }

    #[must_use]
    pub fn handle<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: IntoContents,
    {
        let handler = Arc::new(handler);
        self.handler = Some(Arc::new(move |_, read: __Read, _| {
            let fut = handler(read.uri.clone());
            Box::pin(async move { fut.await.__into_contents(&read) })
        }));
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __handle(
        mut self,
        handler: impl Fn(Parts, __Read, Vec<(String, String)>) -> BoxFuture<'static, Result<Vec<ResourceContents>>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.handler = Some(Arc::new(handler));
        self
    }

    pub(crate) fn is_template(&self) -> bool {
        self.spec.uri.contains('{')
    }

    pub(crate) fn full_meta(&self) -> Option<rmcp::model::MetaObject> {
        let mut meta = self.spec.meta.clone().unwrap_or_default();
        if let Some(app) = &self.app {
            meta.insert("ui".into(), app.to_value());
        }
        (!meta.is_empty()).then_some(meta)
    }

    pub(crate) fn to_rmcp(&self) -> rmcp::model::Resource {
        let mut res = self.spec.clone();
        resolve_icons(&mut res.icons);
        res.meta = self.full_meta();
        res
    }

    pub(crate) fn as_rmcp_resource_at(&self, uri: String) -> rmcp::model::Resource {
        let mut res = self.to_rmcp();
        res.uri = uri;
        res
    }

    pub(crate) fn to_rmcp_template(&self) -> rmcp::model::ResourceTemplate {
        let res = self.to_rmcp();
        let mut tpl = rmcp::model::ResourceTemplate::new(res.uri, res.name);
        tpl.title = res.title;
        tpl.description = res.description;
        tpl.mime_type = res.mime_type;
        tpl.annotations = res.annotations;
        tpl.meta = res.meta;
        tpl.icons = res.icons;
        tpl
    }

    pub(crate) fn matches(&self, uri: &str) -> Option<Vec<(String, String)>> {
        if !self.is_template() {
            return (self.spec.uri == uri).then(Vec::new);
        }
        let segments = uri_segments(&self.spec.uri);
        let mut rest = uri;
        let mut captures = Vec::new();
        for (index, segment) in segments.iter().enumerate() {
            match segment {
                Segment::Literal(lit) => rest = rest.strip_prefix(lit)?,
                Segment::Variable(name) => {
                    let end = match segments.get(index + 1) {
                        Some(Segment::Literal(next)) => rest.find(next)?,
                        _ => rest.len(),
                    };
                    let value = &rest[..end];
                    if value.is_empty() || value.contains('/') {
                        return None;
                    }
                    let decoded = percent_encoding::percent_decode_str(value)
                        .decode_utf8_lossy()
                        .into_owned();
                    captures.push(((*name).to_owned(), decoded));
                    rest = &rest[end..];
                }
            }
        }
        rest.is_empty().then_some(captures)
    }

    pub(crate) fn expand(&self, params: impl RouteParams) -> std::result::Result<String, String> {
        expand_template(&self.spec.uri, params)
    }
}

#[doc(hidden)]
/// Expands a URI template with `params`.
///
/// # Errors
///
/// Fails when a template variable is missing from `params`.
pub fn expand_template(template: &str, params: impl RouteParams) -> std::result::Result<String, String> {
    let mut params = params.into_params();
    let mut uri = String::new();
    for segment in uri_segments(template) {
        match segment {
            Segment::Literal(lit) => uri.push_str(lit),
            Segment::Variable(name) => {
                let value = params
                    .__take(name)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("no value for the `{name}` variable of `{template}`"))?;
                uri.push_str(&crate::routing::url::encode_segment(&value));
            }
        }
    }
    Ok(uri)
}

enum Segment<'a> {
    Literal(&'a str),
    Variable(&'a str),
}

fn uri_segments(template: &str) -> Vec<Segment<'_>> {
    let mut segments = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        if start > 0 {
            segments.push(Segment::Literal(&rest[..start]));
        }
        segments.push(Segment::Variable(&rest[start + 1..start + len]));
        rest = &rest[start + len + 1..];
    }
    if !rest.is_empty() {
        segments.push(Segment::Literal(rest));
    }
    segments
}

/// Extracts string enum choices from a JSON Schema property, resolving `#/$defs/<Name>` references.
fn choices_in(root: &JsonObject, node: &Value) -> Vec<String> {
    if let Some(reference) = node.get("$ref").and_then(Value::as_str)
        && let Some(name) = reference.strip_prefix("#/$defs/")
        && let Some(target) = root.get("$defs").and_then(|defs| defs.get(name))
    {
        return choices_in(root, target);
    }
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        return values.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    }
    if let Some(value) = node.get("const").and_then(Value::as_str) {
        return vec![value.to_owned()];
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(variants) = node.get(key).and_then(Value::as_array) {
            let values: Vec<String> = variants.iter().flat_map(|v| choices_in(root, v)).collect();
            if !values.is_empty() {
                return values;
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_matching_and_expansion() {
        let resource = Resource::new("weather://users/{user}/radar/{image}.png");
        assert_eq!(
            resource.matches("weather://users/7/radar/a%20b.png"),
            Some(vec![("user".into(), "7".into()), ("image".into(), "a b".into())])
        );
        assert_eq!(resource.matches("weather://users//radar/x.png"), None);
        assert_eq!(resource.matches("weather://users/7/8/radar/x.png"), None);
        assert_eq!(resource.matches("weather://users/7/radar/x.jpg"), None);

        let cities = Resource::new("weather://cities/{city}/{day}");
        assert_eq!(
            cities.expand([("day", "mon"), ("city", "new york")]).unwrap(),
            "weather://cities/new%20york/mon"
        );
        assert!(cities.expand("paris").unwrap_err().contains("`day`"));
    }
}

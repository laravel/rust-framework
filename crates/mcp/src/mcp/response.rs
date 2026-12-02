//! Tool, prompt, and resource return types, backed directly by `rmcp::model`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::handler::server::common::schema_for_output;
use rmcp::model::{
    CallToolResult, ContentBlock, EmbeddedResource, JsonObject, MetaObject, PromptMessage, ResourceContents, Role,
};
use rmcp::schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

use super::primitives::ResourceDefinition;
use crate::Result;
use crate::http::Json;
use crate::url::RouteParams;
use crate::view::{Html, View};

pub(crate) fn into_meta(value: Value) -> MetaObject {
    match value {
        Value::Object(map) => MetaObject::from(map),
        other => panic!("metadata must be a JSON object, not `{other}`"),
    }
}

/// One piece of MCP content (text, image, audio, resource link, or embedded resource).
#[derive(Debug, Clone)]
pub struct Response {
    block: ContentBlock,
    structured: Option<Value>,
    result_meta: Option<MetaObject>,
    error: bool,
}

impl Response {
    fn new(block: ContentBlock) -> Self {
        Self {
            block,
            structured: None,
            result_meta: None,
            error: false,
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self::new(ContentBlock::text(text))
    }

    /// A tool result that reports a failure to the model (`isError: true`).
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            error: true,
            ..Self::text(message)
        }
    }

    /// An image, base64-encoded for MCP.
    pub fn image(data: impl AsRef<[u8]>, mime_type: impl Into<String>) -> Self {
        Self::new(ContentBlock::image(BASE64.encode(data.as_ref()), mime_type))
    }

    /// Audio, base64-encoded for MCP.
    pub fn audio(data: impl AsRef<[u8]>, mime_type: impl Into<String>) -> Self {
        Self::new(ContentBlock::audio(BASE64.encode(data.as_ref()), mime_type))
    }

    /// Reads an image or audio file from a storage disk, using the disk's MIME metadata or extension.
    ///
    /// # Errors
    ///
    /// Fails when the disk isn't configured, the file can't be read, or the file isn't image/audio.
    pub async fn from_storage(disk: &str, path: &str) -> Result<Self> {
        let disk = crate::storage::disk(disk)?;
        let bytes = disk.get(path).await?;
        let mime = match disk.mime_type(path).await? {
            Some(mime) => mime,
            None => mime_guess::from_path(path).first_or_octet_stream().to_string(),
        };
        if mime.starts_with("image/") {
            Ok(Self::image(bytes, mime))
        } else if mime.starts_with("audio/") {
            Ok(Self::audio(bytes, mime))
        } else {
            Err(crate::error::fail(format!(
                "`{path}` is `{mime}`, but MCP content from storage must be an image or audio"
            )))
        }
    }

    /// A link to a declared `#[mcp::resource]`, expanding its URI template with `params`.
    ///
    /// # Panics
    ///
    /// Panics when `params` does not fill the resource's URI template.
    #[track_caller]
    pub fn resource_link<R: ResourceDefinition>(resource: R, params: impl RouteParams) -> Self {
        let resource = resource.into_resource();
        let uri = resource.expand(params).unwrap_or_else(|error| panic!("{error}"));
        Self::new(ContentBlock::resource_link(resource.as_rmcp_resource_at(uri)))
    }

    /// A link to an arbitrary resource URI.
    pub fn link(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(ContentBlock::resource_link(rmcp::model::Resource::new(uri, name)))
    }

    /// A resource's text, embedded directly in the content block.
    pub fn embedded(uri: impl Into<String>, mime_type: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(ContentBlock::Resource(EmbeddedResource::new(
            ResourceContents::text(text, uri).with_mime_type(mime_type),
        )))
    }

    /// Sets `_meta` on this content item.
    ///
    /// # Panics
    ///
    /// Panics when `meta` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn meta(mut self, meta: Value) -> Self {
        let meta = Some(into_meta(meta));
        match &mut self.block {
            ContentBlock::Text(c) => c.meta = meta,
            ContentBlock::Image(c) => c.meta = meta,
            ContentBlock::Audio(c) => c.meta = meta,
            ContentBlock::Resource(c) => c.meta = meta,
            ContentBlock::ResourceLink(c) => c.meta = meta,
            _ => {}
        }
        self
    }

    /// Sets `_meta` on the enclosing tool result.
    ///
    /// # Panics
    ///
    /// Panics when `meta` is not a JSON object.
    #[must_use]
    #[track_caller]
    pub fn result_meta(mut self, meta: Value) -> Self {
        self.result_meta = Some(into_meta(meta));
        self
    }

    /// Attaches structured JSON content alongside this content item.
    ///
    /// # Panics
    ///
    /// Panics when `value` cannot serialize to JSON.
    #[must_use]
    #[track_caller]
    pub fn structured(mut self, value: impl Serialize) -> Self {
        self.structured = Some(serde_json::to_value(value).expect("structured content serializes to JSON"));
        self
    }

    fn into_resource_contents(self, read: &__Read) -> Result<ResourceContents> {
        if self.error {
            let msg = self.block.as_text().map(|t| t.text.clone()).unwrap_or_default();
            return Err(crate::abort_with(500, msg));
        }
        let (mut contents, meta) = match self.block {
            ContentBlock::Text(c) => (
                ResourceContents::text(c.text, &read.uri)
                    .with_mime_type(read.mime_type.as_deref().unwrap_or("text/plain")),
                c.meta,
            ),
            ContentBlock::Image(c) => (
                ResourceContents::blob(c.data, &read.uri).with_mime_type(c.mime_type),
                c.meta,
            ),
            ContentBlock::Audio(c) => (
                ResourceContents::blob(c.data, &read.uri).with_mime_type(c.mime_type),
                c.meta,
            ),
            _ => {
                return Err(crate::error::fail(
                    "a resource link or embedded resource can't be the contents of a resource",
                ));
            }
        };
        if let Some(meta) = meta {
            contents = contents.with_meta(meta);
        }
        if let Some(meta) = &read.meta {
            contents = contents.with_meta(meta.clone());
        }
        Ok(contents)
    }
}

impl From<&str> for Response {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl From<String> for Response {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

/// A tool result with structured JSON content and an automatic `outputSchema` from `T: JsonSchema`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Structured<T>(pub T);

/// Binary resource contents, sent base64-encoded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blob(pub Vec<u8>);

impl Blob {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }
}

/// Any value a tool may return: `String`, `&'static str`, [`Response`], `Vec<Response>`,
/// [`Structured<T>`], `()`, or `laravel::Result<T>`.
pub trait IntoToolResult {
    #[doc(hidden)]
    fn __into_tool_result(self) -> Result<CallToolResult>;

    #[doc(hidden)]
    fn __output_schema() -> Option<Arc<JsonObject>> {
        None
    }
}

impl IntoToolResult for () {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        Ok(CallToolResult::success(Vec::new()))
    }
}

impl IntoToolResult for String {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        Ok(CallToolResult::success(vec![ContentBlock::text(self)]))
    }
}

impl IntoToolResult for &'static str {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        Ok(CallToolResult::success(vec![ContentBlock::text(self)]))
    }
}

impl IntoToolResult for Response {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        vec![self].__into_tool_result()
    }
}

impl IntoToolResult for Vec<Response> {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        let mut content = Vec::with_capacity(self.len());
        let mut structured = None;
        let mut meta: Option<MetaObject> = None;
        let mut error = false;
        for response in self {
            content.push(response.block);
            error |= response.error;
            if let Some(s) = response.structured {
                structured = Some(s);
            }
            if let Some(m) = response.result_meta {
                meta.get_or_insert_with(MetaObject::new).extend(m);
            }
        }
        let mut result = if error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        };
        result.structured_content = structured;
        result.meta = meta;
        Ok(result)
    }
}

impl<T: Serialize + JsonSchema + 'static> IntoToolResult for Structured<T> {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        Ok(CallToolResult::structured(serde_json::to_value(&self.0)?))
    }

    fn __output_schema() -> Option<Arc<JsonObject>> {
        Some(schema_for_output::<T>())
    }
}

impl<T: IntoToolResult> IntoToolResult for Result<T> {
    fn __into_tool_result(self) -> Result<CallToolResult> {
        self?.__into_tool_result()
    }

    fn __output_schema() -> Option<Arc<JsonObject>> {
        T::__output_schema()
    }
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct __Read {
    pub(crate) uri: String,
    pub(crate) mime_type: Option<String>,
    pub(crate) head: Option<Html>,
    pub(crate) meta: Option<MetaObject>,
}

/// Any value a resource or app may return.
pub trait IntoContents {
    #[doc(hidden)]
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>>;
}

fn text_contents(read: &__Read, text: impl Into<String>, default_mime: &str) -> Vec<ResourceContents> {
    let mut rc = ResourceContents::text(text, &read.uri)
        .with_mime_type(read.mime_type.as_deref().unwrap_or(default_mime));
    if let Some(meta) = &read.meta {
        rc = rc.with_meta(meta.clone());
    }
    vec![rc]
}

impl IntoContents for String {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        Ok(text_contents(read, self, "text/plain"))
    }
}

impl IntoContents for &'static str {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        Ok(text_contents(read, self, "text/plain"))
    }
}

impl<T: Serialize> IntoContents for Json<T> {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        Ok(text_contents(
            read,
            serde_json::to_string_pretty(&self.0)?,
            "application/json",
        ))
    }
}

impl IntoContents for Blob {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        let mut rc = ResourceContents::blob(BASE64.encode(self.0), &read.uri)
            .with_mime_type(read.mime_type.as_deref().unwrap_or("application/octet-stream"));
        if let Some(meta) = &read.meta {
            rc = rc.with_meta(meta.clone());
        }
        Ok(vec![rc])
    }
}

impl IntoContents for Response {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        Ok(vec![self.into_resource_contents(read)?])
    }
}

impl IntoContents for Vec<Response> {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        self.into_iter()
            .map(|r| r.into_resource_contents(read))
            .collect()
    }
}

impl IntoContents for Html {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        Ok(text_contents(read, self.as_str(), "text/html"))
    }
}

impl IntoContents for View {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        let view = match &read.head {
            Some(head) => self.with_html("mcp_head", head.clone()),
            None => self,
        };
        view.render()?.__into_contents(read)
    }
}

impl<T: IntoContents> IntoContents for Result<T> {
    fn __into_contents(self, read: &__Read) -> Result<Vec<ResourceContents>> {
        self?.__into_contents(read)
    }
}

/// The ordered messages returned by a prompt, wrapping `rmcp::model::PromptMessage`.
#[derive(Debug, Clone, Default)]
pub struct Messages(Vec<PromptMessage>);

impl Messages {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn user(mut self, content: impl Into<Response>) -> Self {
        self.0.push(PromptMessage::new(Role::User, content.into().block));
        self
    }

    #[must_use]
    pub fn assistant(mut self, content: impl Into<Response>) -> Self {
        self.0
            .push(PromptMessage::new(Role::Assistant, content.into().block));
        self
    }
}

/// Any value a prompt may return: [`Messages`], `String`, `&'static str`, or `laravel::Result<T>`.
pub trait IntoMessages {
    #[doc(hidden)]
    fn __into_messages(self) -> Result<Vec<PromptMessage>>;
}

impl IntoMessages for Messages {
    fn __into_messages(self) -> Result<Vec<PromptMessage>> {
        Ok(self.0)
    }
}

impl IntoMessages for String {
    fn __into_messages(self) -> Result<Vec<PromptMessage>> {
        Ok(vec![PromptMessage::new_text(Role::User, self)])
    }
}

impl IntoMessages for &'static str {
    fn __into_messages(self) -> Result<Vec<PromptMessage>> {
        Ok(vec![PromptMessage::new_text(Role::User, self)])
    }
}

impl<T: IntoMessages> IntoMessages for Result<T> {
    fn __into_messages(self) -> Result<Vec<PromptMessage>> {
        self?.__into_messages()
    }
}

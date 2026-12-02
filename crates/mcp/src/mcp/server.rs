//! MCP servers, direct `rmcp::ServerHandler` implementation, Streamable HTTP & stdio transports.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::response::IntoResponse;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::future::BoxFuture;
use http::request::Parts;
use http::{HeaderValue, Method, StatusCode, header};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientJsonRpcMessage,
    CompleteRequestParams, CompleteResult, ContentBlock, CustomRequest, CustomResult, ErrorCode, ErrorData,
    GetExtensions as _, GetPromptRequestParams, GetPromptResponse, GetPromptResult, GetSkillRequestParams,
    GetSkillResult, IconTheme, Implementation, InitializeResult, JsonObject, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceDirectoryRequestParams, ReadResourceDirectoryResult, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Reference, ServerCapabilities, ServerConfig, ServerJsonRpcMessage,
};
use rmcp::service::{RequestContext, RoleServer, serve_directly};
use rmcp::transport::OneshotTransport;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};

use super::app;
use super::extract::{Extracts, allowed};
use super::primitives::{Prompt, Resource, Tool, When};
use super::request::{Call, Completion};
use super::response::__Read;
use super::skills::Skills;
use crate::config::Config;
use crate::context::{Context, Internals as _};
use crate::http::{Middleware, Next, Request as HttpRequest, Response as HttpResponse};
use crate::routing::{Route, Router};
use crate::str::Str as _;
use crate::validation::InvalidInput;
use crate::{Error, Result};

pub use super::skills::SkillEntry;

type Provider<T> = Arc<dyn Fn(Parts) -> BoxFuture<'static, Result<Vec<T>>> + Send + Sync>;
type CustomMethod = Arc<dyn Fn(Parts, Value) -> BoxFuture<'static, Result<Value>> + Send + Sync>;

/// An icon for a server, tool, prompt, or resource. Relative paths resolve under `public/`.
#[derive(Debug, Clone, PartialEq)]
pub struct Icon(pub(crate) rmcp::model::Icon);

impl Icon {
    pub fn new(src: impl Into<String>) -> Self {
        Self(rmcp::model::Icon::new(src))
    }

    #[must_use]
    pub fn mime_type(self, mime_type: impl Into<String>) -> Self {
        Self(self.0.with_mime_type(mime_type))
    }

    #[must_use]
    pub fn sizes<S: Into<String>>(self, sizes: impl IntoIterator<Item = S>) -> Self {
        Self(self.0.with_sizes(sizes.into_iter().map(Into::into).collect()))
    }

    #[must_use]
    pub fn light(self) -> Self {
        Self(self.0.with_theme(IconTheme::Light))
    }

    #[must_use]
    pub fn dark(self) -> Self {
        Self(self.0.with_theme(IconTheme::Dark))
    }
}

pub(crate) fn resolve_icons(icons: &mut Option<Vec<rmcp::model::Icon>>) {
    if Context::current().is_none() {
        return;
    }
    if let Some(icons) = icons {
        for icon in icons {
            if !icon.src.contains("://") && !icon.src.starts_with("data:") {
                icon.src = crate::url::to(&icon.src);
            }
        }
    }
}

/// Implemented by `#[mcp::server]` functions.
pub trait McpServer: Copy + Send + Sync + 'static {
    const MODULE: &'static str;
    const VERSION: &'static str;
    const INSTRUCTIONS: &'static str;

    fn configure(server: &mut Server, config: &Config);
}

#[derive(Clone, Copy)]
pub(crate) struct ServerSpec {
    pub(crate) id: &'static str,
    module: &'static str,
    version: &'static str,
    instructions: &'static str,
    configure: fn(&mut Server, &Config),
}

impl ServerSpec {
    pub(crate) fn of<S: McpServer>() -> Self {
        Self {
            id: std::any::type_name::<S>(),
            module: S::MODULE,
            version: S::VERSION,
            instructions: S::INSTRUCTIONS,
            configure: S::configure,
        }
    }

    pub(crate) fn build(self, config: &Config) -> std::result::Result<Built, Vec<String>> {
        let mut server = Server {
            id: self.id,
            name: self.module.rsplit("::").next().unwrap_or(self.module).headline(),
            title: None,
            version: self.version.to_owned(),
            instructions: (!self.instructions.trim().is_empty()).then(|| self.instructions.trim().to_owned()),
            per_page: 15,
            cache: HashMap::new(),
            icons: Vec::new(),
            tools: Vec::new(),
            prompts: Vec::new(),
            resources: Vec::new(),
            tool_providers: Vec::new(),
            prompt_providers: Vec::new(),
            resource_providers: Vec::new(),
            skills: Vec::new(),
            methods: HashMap::new(),
        };
        (self.configure)(&mut server, config);
        server.finish(config)
    }
}

/// Configures one MCP server inside its `#[mcp::server]` function.
pub struct Server {
    id: &'static str,
    pub(crate) name: String,
    title: Option<String>,
    version: String,
    instructions: Option<String>,
    per_page: usize,
    cache: HashMap<String, (u64, CacheScope)>,
    icons: Vec<rmcp::model::Icon>,
    pub(crate) tools: Vec<Tool>,
    pub(crate) prompts: Vec<Prompt>,
    pub(crate) resources: Vec<Resource>,
    tool_providers: Vec<Provider<Tool>>,
    prompt_providers: Vec<Provider<Prompt>>,
    resource_providers: Vec<Provider<Resource>>,
    skills: Vec<SkillEntry>,
    methods: HashMap<String, CustomMethod>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.name)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Server {
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = name.into();
        self
    }

    pub fn title(&mut self, title: impl Into<String>) -> &mut Self {
        self.title = Some(title.into());
        self
    }

    pub fn version(&mut self, version: impl Into<String>) -> &mut Self {
        self.version = version.into();
        self
    }

    pub fn instructions(&mut self, instructions: impl Into<String>) -> &mut Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Sets the list pagination size. Defaults to 15.
    ///
    /// # Panics
    ///
    /// Panics when `per_page` is `0`.
    #[track_caller]
    pub fn per_page(&mut self, per_page: usize) -> &mut Self {
        assert!(per_page > 0, "a page holds at least one item");
        self.per_page = per_page;
        self
    }

    /// Configures client cache hints for a list/read method (such as `tools/list`).
    ///
    /// # Panics
    ///
    /// Panics when `ttl` contains calendar units whose length varies.
    #[track_caller]
    pub fn cache(&mut self, method: &str, ttl: jiff::Span, scope: CacheScope) -> &mut Self {
        let ttl = std::time::Duration::try_from(ttl).expect("a cache lifetime has no calendar units");
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        self.cache.insert(method.to_owned(), (ms, scope));
        self
    }

    pub fn icon(&mut self, icon: Icon) -> &mut Self {
        self.icons.push(icon.0);
        self
    }

    /// Registers a tool (`#[mcp::tool]` or [`Tool::new`]).
    pub fn tool(&mut self, tool: impl Into<Tool>) -> &mut Self {
        self.tools.push(tool.into());
        self
    }

    /// Registers a prompt (`#[mcp::prompt]` or [`Prompt::new`]).
    pub fn prompt(&mut self, prompt: impl Into<Prompt>) -> &mut Self {
        self.prompts.push(prompt.into());
        self
    }

    /// Registers a resource or app (`#[mcp::resource]`, `#[mcp::app]`, or [`Resource::new`]).
    pub fn resource(&mut self, resource: impl Into<Resource>) -> &mut Self {
        self.resources.push(resource.into());
        self
    }

    /// Alias for [`resource`](Self::resource) for registering an `#[mcp::app]`.
    pub fn app(&mut self, app: impl Into<Resource>) -> &mut Self {
        self.resource(app)
    }

    /// Registers a per-request dynamic tool provider.
    pub fn tools_from<T, F: Extracts<T, Vec<Tool>>>(&mut self, provider: F) -> &mut Self {
        self.tool_providers.push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Registers a per-request dynamic prompt provider.
    pub fn prompts_from<T, F: Extracts<T, Vec<Prompt>>>(&mut self, provider: F) -> &mut Self {
        self.prompt_providers
            .push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Registers a per-request dynamic resource provider.
    pub fn resources_from<T, F: Extracts<T, Vec<Resource>>>(&mut self, provider: F) -> &mut Self {
        self.resource_providers
            .push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Serves all skills below `directory` (relative to `resources/`).
    #[expect(clippy::missing_panics_doc, reason = "entry is pushed immediately before last_mut")]
    pub fn skills(&mut self, directory: impl Into<PathBuf>) -> &mut SkillEntry {
        self.skills.push(SkillEntry::new(directory.into(), false));
        self.skills.last_mut().expect("just pushed")
    }

    /// Serves the single skill in `directory` (relative to `resources/`).
    #[expect(clippy::missing_panics_doc, reason = "entry is pushed immediately before last_mut")]
    pub fn skill(&mut self, directory: impl Into<PathBuf>) -> &mut SkillEntry {
        self.skills.push(SkillEntry::new(directory.into(), true));
        self.skills.last_mut().expect("just pushed")
    }

    /// Registers a custom JSON-RPC method handler.
    pub fn method<F, Fut, O>(&mut self, method: &str, handler: F) -> &mut Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = O> + Send + 'static,
        O: super::IntoOutcome<Value>,
    {
        let handler = Arc::new(handler);
        self.methods.insert(
            method.to_owned(),
            Arc::new(move |_, params| {
                let fut = handler(params);
                Box::pin(async move { fut.await.__into_outcome() })
            }),
        );
        self
    }

    fn finish(self, config: &Config) -> std::result::Result<Built, Vec<String>> {
        let mut problems = Vec::new();
        check_duplicates(self.tools.iter().map(Tool::name), "tool", self.id, &mut problems);
        check_duplicates(self.prompts.iter().map(Prompt::name), "prompt", self.id, &mut problems);
        check_duplicates(
            self.resources.iter().map(Resource::uri),
            "resource URI",
            self.id,
            &mut problems,
        );
        for tool in &self.tools {
            if tool.name().is_empty() {
                problems.push(format!("the server `{}` has a tool with an empty name", self.id));
            }
            if tool.handler.is_none() {
                problems.push(format!("the tool `{}` on `{}` has no handler", tool.name(), self.id));
            }
            if tool.spec.input_schema.get("type") != Some(&json!("object")) {
                problems.push(format!("the input of the tool `{}` isn't a JSON object", tool.name()));
            }
            if let Some(uri) = tool.renders
                && !self.resources.iter().any(|r| r.uri() == uri && r.app.is_some())
            {
                problems.push(format!(
                    "the tool `{}` renders `{uri}`, which isn't registered on `{}`",
                    tool.name(),
                    self.id
                ));
            }
        }
        for prompt in &self.prompts {
            if prompt.name().is_empty() {
                problems.push(format!("the server `{}` has a prompt with an empty name", self.id));
            }
            if prompt.handler.is_none() {
                problems.push(format!(
                    "the prompt `{}` on `{}` has no handler",
                    prompt.name(),
                    self.id
                ));
            }
        }
        for resource in &self.resources {
            if resource.handler.is_none() {
                problems.push(format!(
                    "the resource `{}` on `{}` has no handler",
                    resource.uri(),
                    self.id
                ));
            }
            if resource.app.is_some() && !resource.uri().starts_with("ui://") {
                problems.push(format!("the app `{}` must have a `ui://` URI", resource.uri()));
            }
            if !resource.uri().contains("://") {
                problems.push(format!("the resource URI `{}` has no scheme", resource.uri()));
            }
        }
        let skills = match Skills::load(&self.skills, &config.app.resource_path(""), config.app.debug) {
            Ok(skills) => skills,
            Err(skill_problems) => {
                problems.extend(skill_problems);
                Skills::default()
            }
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(Built {
            server: self,
            skills,
            debug: config.app.debug,
        })
    }
}

fn check_duplicates<'a>(names: impl Iterator<Item = &'a str>, kind: &str, server: &str, problems: &mut Vec<String>) {
    let mut counts = BTreeMap::new();
    for name in names {
        *counts.entry(name).or_insert(0_usize) += 1;
    }
    for (name, count) in counts {
        if count > 1 {
            problems.push(format!("the server `{server}` has {count} of the {kind} `{name}`"));
        }
    }
}

trait Gated: Clone {
    fn when(&self) -> Option<&When>;
}
impl Gated for Tool {
    fn when(&self) -> Option<&When> {
        self.when.as_ref()
    }
}
impl Gated for Prompt {
    fn when(&self) -> Option<&When> {
        self.when.as_ref()
    }
}
impl Gated for Resource {
    fn when(&self) -> Option<&When> {
        self.when.as_ref()
    }
}

async fn collect_visible<T: Gated>(listed: &[T], providers: &[Provider<T>], parts: &Parts) -> Result<Vec<T>> {
    let mut out = Vec::with_capacity(listed.len());
    for item in listed {
        if allowed(item.when(), parts).await? {
            out.push(item.clone());
        }
    }
    for provider in providers {
        for item in provider(parts.clone()).await? {
            if allowed(item.when(), parts).await? {
                out.push(item);
            }
        }
    }
    Ok(out)
}

async fn find_visible<T: Gated>(
    listed: &[T],
    providers: &[Provider<T>],
    parts: &Parts,
    matches: impl Fn(&T) -> bool,
) -> Result<Option<T>> {
    for item in listed.iter().filter(|item| matches(item)) {
        if allowed(item.when(), parts).await? {
            return Ok(Some(item.clone()));
        }
    }
    for provider in providers {
        for item in provider(parts.clone()).await? {
            if matches(&item) && allowed(item.when(), parts).await? {
                return Ok(Some(item));
            }
        }
    }
    Ok(None)
}

pub(crate) struct Built {
    pub(crate) server: Server,
    pub(crate) skills: Skills,
    debug: bool,
}

impl Built {
    fn supports_completions(&self) -> bool {
        let s = &self.server;
        !s.prompt_providers.is_empty()
            || !s.resource_providers.is_empty()
            || s.prompts
                .iter()
                .any(|p| !p.completions.is_empty() || p.has_schema_choices())
            || s.resources.iter().any(|r| !r.completions.is_empty())
    }

    fn info(&self) -> ServerConfig {
        let s = &self.server;
        let mut caps = ServerCapabilities::default();
        if !s.tools.is_empty() || !s.tool_providers.is_empty() {
            caps.tools = Some(Default::default());
        }
        if !s.prompts.is_empty() || !s.prompt_providers.is_empty() {
            caps.prompts = Some(Default::default());
        }
        if !s.resources.is_empty() || !s.resource_providers.is_empty() || !self.skills.is_empty() {
            caps.resources = Some(Default::default());
        }
        if self.supports_completions() {
            caps.completions = Some(JsonObject::new());
        }
        let mut extensions = BTreeMap::new();
        if s.resources.iter().any(|r| r.app.is_some()) {
            extensions.insert(app::EXTENSION.to_owned(), JsonObject::new());
        }
        if !self.skills.is_empty() {
            let mut settings = JsonObject::new();
            settings.insert("directoryRead".into(), json!(true));
            extensions.insert(rmcp::model::SKILLS_EXTENSION_ID.to_owned(), settings);
        }
        if !extensions.is_empty() {
            caps.extensions = Some(extensions);
        }
        let mut implementation = Implementation::new(s.name.clone(), s.version.clone());
        implementation.title.clone_from(&s.title);
        if !s.icons.is_empty() {
            let mut icons = Some(s.icons.clone());
            resolve_icons(&mut icons);
            implementation.icons = icons;
        }
        let mut info = InitializeResult::new(caps);
        info.server_info = implementation;
        info.instructions.clone_from(&s.instructions);
        info
    }

    fn classify_error(&self, error: Error, internal_fallback: &str) -> (bool, String) {
        if let Some(invalid) = error.downcast_ref::<InvalidInput>() {
            let msg = invalid
                .errors()
                .values()
                .flatten()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            return (true, msg);
        }
        if matches!(
            error.status(),
            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return (true, error.to_string());
        }
        let message = if self.debug {
            error.to_string()
        } else {
            internal_fallback.to_owned()
        };
        crate::report(error);
        (false, message)
    }

    fn internal(&self, error: Error) -> ErrorData {
        let (_, msg) = self.classify_error(error, "Something went wrong while processing the request.");
        ErrorData::internal_error(msg, None)
    }

    fn protocol_error(&self, error: Error) -> ErrorData {
        match self.classify_error(error, "Something went wrong while processing the request.") {
            (true, msg) => ErrorData::invalid_params(msg, None),
            (false, msg) => ErrorData::internal_error(msg, None),
        }
    }

    fn tool_error(&self, error: Error) -> CallToolResult {
        let (_, msg) = self.classify_error(error, "An internal server error occurred.");
        CallToolResult::error(vec![ContentBlock::text(msg)])
    }

    fn paginate<T>(
        &self,
        items: Vec<T>,
        params: Option<PaginatedRequestParams>,
    ) -> std::result::Result<(Vec<T>, Option<String>), ErrorData> {
        let offset = match params.and_then(|p| p.cursor) {
            Some(cursor) => decode_cursor(&cursor).ok_or_else(|| ErrorData::invalid_params("Invalid cursor.", None))?,
            None => 0,
        };
        let total = items.len();
        let per_page = self.server.per_page;
        let page: Vec<T> = items.into_iter().skip(offset).take(per_page).collect();
        let next = (offset + per_page < total).then(|| encode_cursor(offset + per_page));
        Ok((page, next))
    }

    fn cache_for(&self, method: &str) -> Option<(u64, CacheScope)> {
        self.server.cache.get(method).copied()
    }
}

fn encode_cursor(offset: usize) -> String {
    BASE64.encode(json!({ "offset": offset }).to_string())
}

fn decode_cursor(cursor: &str) -> Option<usize> {
    let bytes = BASE64.decode(cursor).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    usize::try_from(value.get("offset")?.as_u64()?).ok()
}

/// Application context carried across `rmcp` request tasks in `Parts` extensions.
#[derive(Clone)]
struct Scope(Context);

/// Direct `rmcp::ServerHandler` bridging typed `rmcp::model` requests to Laravel's `Built` server.
#[derive(Clone)]
pub(crate) struct Handler {
    built: Arc<Built>,
    context: Option<Context>,
}

impl Handler {
    pub(crate) fn new(built: Arc<Built>, context: Option<Context>) -> Self {
        Self { built, context }
    }

    async fn run<T, F, Fut>(&self, context: RequestContext<RoleServer>, work: F) -> std::result::Result<T, ErrorData>
    where
        F: FnOnce(Arc<Built>, Parts) -> Fut,
        Fut: Future<Output = std::result::Result<T, ErrorData>>,
    {
        let mut parts = context
            .extensions
            .get::<Parts>()
            .cloned()
            .unwrap_or_else(|| http::Request::new(()).into_parts().0);
        let scope = parts
            .extensions
            .get::<Scope>()
            .map(|s| s.0.clone())
            .or_else(|| self.context.clone())
            .ok_or_else(|| ErrorData::internal_error("The MCP request ran outside the application.", None))?;

        if parts.extensions.get::<crate::container::Services>().is_none() {
            parts.extensions.insert(scope.services().clone());
        }
        if parts.extensions.get::<Arc<Config>>().is_none() {
            parts.extensions.insert(Arc::clone(scope.config()));
        }
        if parts.extensions.get::<crate::crypt::Encrypter>().is_none()
            && let Ok(encrypter) = scope.encrypter()
        {
            parts.extensions.insert(encrypter.clone());
        }
        if parts.extensions.get::<crate::auth::AuthCache>().is_none() {
            parts.extensions.insert(crate::auth::AuthCache::default());
        }

        parts.extensions.insert(Call {
            capabilities: context.client_capabilities(),
            meta: context.meta,
            uri: None,
            peer: context.peer,
        });

        let fut = work(Arc::clone(&self.built), parts);
        let ct = context.ct;
        scope
            .scope(async move {
                tokio::select! {
                    result = fut => result,
                    () = ct.cancelled() => Err(ErrorData::internal_error("The request was cancelled.", None)),
                }
            })
            .await
    }
}

macro_rules! paginated_list {
    ($built:expr, $items:expr, $request:expr, $method:literal, $Result:ident) => {{
        let (page, next) = $built.paginate($items, $request)?;
        let mut result = $Result::with_all_items(page);
        result.next_cursor = next;
        if let Some((ttl, scope)) = $built.cache_for($method) {
            result = result.with_ttl_ms(ttl).with_cache_scope(scope);
        }
        Ok(result)
    }};
}

impl rmcp::ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        self.built.info()
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.built
            .server
            .tools
            .iter()
            .find(|t| t.name() == name)
            .map(Tool::to_rmcp)
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let tools = collect_visible(&built.server.tools, &built.server.tool_providers, &parts)
                .await
                .map_err(|e| built.internal(e))?;
            let mut names: Vec<&str> = tools.iter().map(Tool::name).collect();
            names.sort_unstable();
            if let Some(pair) = names.windows(2).find(|p| p[0] == p[1]) {
                return Err(built.internal(crate::error::fail(format!("two tools are named `{}`", pair[0]))));
            }
            paginated_list!(
                built,
                tools.iter().map(Tool::to_rmcp).collect(),
                request,
                "tools/list",
                ListToolsResult
            )
        })
        .await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        self.run(context, |built, parts| async move {
            let name = request.name.as_ref();
            let args = Value::Object(request.arguments.unwrap_or_default());
            let tool = find_visible(&built.server.tools, &built.server.tool_providers, &parts, |t| {
                t.name() == name
            })
            .await
            .map_err(|e| built.internal(e))?
            .ok_or_else(|| ErrorData::invalid_params(format!("Tool [{name}] not found."), None))?;
            let handler = tool
                .handler
                .ok_or_else(|| ErrorData::internal_error(format!("The tool [{name}] has no handler."), None))?;
            let result = match handler(parts, args).await {
                Ok(result) => result,
                Err(error) => built.tool_error(error),
            };
            Ok(result.into())
        })
        .await
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let prompts = collect_visible(&built.server.prompts, &built.server.prompt_providers, &parts)
                .await
                .map_err(|e| built.internal(e))?;
            paginated_list!(
                built,
                prompts.iter().map(Prompt::to_rmcp).collect(),
                request,
                "prompts/list",
                ListPromptsResult
            )
        })
        .await
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, ErrorData> {
        self.run(context, |built, parts| async move {
            let name = &request.name;
            let args = Value::Object(request.arguments.unwrap_or_default());
            let prompt = find_visible(&built.server.prompts, &built.server.prompt_providers, &parts, |p| {
                p.name() == name
            })
            .await
            .map_err(|e| built.internal(e))?
            .ok_or_else(|| ErrorData::invalid_params(format!("Prompt [{name}] not found."), None))?;
            let handler = prompt
                .handler
                .ok_or_else(|| ErrorData::internal_error(format!("The prompt [{name}] has no handler."), None))?;
            let messages = handler(parts, args).await.map_err(|e| built.protocol_error(e))?;
            let mut result = GetPromptResult::new(messages);
            if let Some(desc) = prompt.spec.description {
                result = result.with_description(desc);
            }
            Ok(result.into())
        })
        .await
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let resources = collect_visible(&built.server.resources, &built.server.resource_providers, &parts)
                .await
                .map_err(|e| built.internal(e))?;
            let mut listed: Vec<_> = resources
                .iter()
                .filter(|r| !r.is_template())
                .map(Resource::to_rmcp)
                .collect();
            listed.extend(built.skills.resources(&parts).await.map_err(|e| built.internal(e))?);
            paginated_list!(built, listed, request, "resources/list", ListResourcesResult)
        })
        .await
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let resources = collect_visible(&built.server.resources, &built.server.resource_providers, &parts)
                .await
                .map_err(|e| built.internal(e))?;
            let templates: Vec<_> = resources
                .iter()
                .filter(|r| r.is_template())
                .map(Resource::to_rmcp_template)
                .collect();
            paginated_list!(
                built,
                templates,
                request,
                "resources/templates/list",
                ListResourceTemplatesResult
            )
        })
        .await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, ErrorData> {
        self.run(context, |built, mut parts| async move {
            let uri = request.uri;
            let missing =
                || ErrorData::resource_not_found(format!("Resource [{uri}] not found."), Some(json!({ "uri": uri })));
            // Collect once so dynamic resource providers never execute twice.
            let resources = collect_visible(&built.server.resources, &built.server.resource_providers, &parts)
                .await
                .map_err(|e| built.internal(e))?;
            let matched = resources
                .iter()
                .find(|r| !r.is_template() && r.uri() == uri)
                .map(|r| (r, Vec::new()))
                .or_else(|| {
                    resources
                        .iter()
                        .filter(|r| r.is_template())
                        .find_map(|r| r.matches(&uri).map(|captures| (r, captures)))
                });
            let Some((resource, captures)) = matched else {
                if let Some(result) = built.skills.read(&parts, &uri).await.map_err(|e| built.internal(e))? {
                    return Ok(result.into());
                }
                return Err(missing());
            };
            let handler = resource.handler.clone().ok_or_else(missing)?;
            let read = __Read {
                uri: uri.clone(),
                mime_type: resource.spec.mime_type.clone(),
                head: resource.app.as_ref().map(app::AppMeta::head),
                meta: resource.full_meta(),
            };
            if let Some(call) = parts.extensions.get_mut::<Call>() {
                call.uri = Some(uri.clone());
            }
            let contents = handler(parts, read, captures).await.map_err(|error| {
                if error.status() == StatusCode::NOT_FOUND {
                    missing()
                } else {
                    built.protocol_error(error)
                }
            })?;
            let mut result = ReadResourceResult::new(contents);
            if let Some((ttl, scope)) = built.cache_for("resources/read") {
                result = result.with_ttl_ms(ttl).with_cache_scope(scope);
            }
            Ok(result.into())
        })
        .await
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CompleteResult, ErrorData> {
        self.run(context, |built, parts| async move {
            if !built.supports_completions() {
                return Err(ErrorData::new(
                    ErrorCode::METHOD_NOT_FOUND,
                    "Method not found: completion/complete",
                    None,
                ));
            }
            let arg = &request.argument.name;
            let value = request.argument.value;
            let completion = match request.r#ref {
                Reference::Prompt(prompt_ref) => {
                    let prompt = find_visible(&built.server.prompts, &built.server.prompt_providers, &parts, |p| {
                        p.name() == prompt_ref.name
                    })
                    .await
                    .map_err(|e| built.internal(e))?
                    .ok_or_else(|| {
                        ErrorData::invalid_params(format!("Prompt [{}] not found.", prompt_ref.name), None)
                    })?;
                    match prompt.completions.get(arg) {
                        Some(complete) => complete(parts, value).await.map_err(|e| built.protocol_error(e))?,
                        None => Completion::matching(prompt.schema_choices(arg), &value),
                    }
                }
                Reference::Resource(resource_ref) => {
                    let resource =
                        find_visible(&built.server.resources, &built.server.resource_providers, &parts, |r| {
                            r.uri() == resource_ref.uri
                        })
                        .await
                        .map_err(|e| built.internal(e))?
                        .ok_or_else(|| {
                            ErrorData::invalid_params(format!("Resource [{}] not found.", resource_ref.uri), None)
                        })?;
                    match resource.completions.get(arg) {
                        Some(complete) => complete(parts, value).await.map_err(|e| built.protocol_error(e))?,
                        None => Completion::empty(),
                    }
                }
                _ => {
                    return Err(ErrorData::invalid_params(
                        "A completion needs a `ref/prompt` or `ref/resource`.",
                        None,
                    ));
                }
            };
            Ok(CompleteResult::new(completion.into_info()))
        })
        .await
    }

    async fn list_skills(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListSkillsResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let skills = built.skills.list(&parts).await.map_err(|e| built.internal(e))?;
            paginated_list!(built, skills, request, "skills/list", ListSkillsResult)
        })
        .await
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetSkillResult, ErrorData> {
        self.run(context, |built, parts| async move {
            built
                .skills
                .get(&parts, &request.uri)
                .await
                .map_err(|e| built.internal(e))?
                .ok_or_else(|| ErrorData::invalid_params(format!("unknown skill {}", request.uri), None))
        })
        .await
    }

    async fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceDirectoryResult, ErrorData> {
        self.run(context, |built, parts| async move {
            built
                .skills
                .directory(&parts, &request.uri)
                .await
                .map_err(|e| built.internal(e))?
                .ok_or_else(|| ErrorData::invalid_params(format!("not a directory: {}", request.uri), None))
        })
        .await
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CustomResult, ErrorData> {
        self.run(context, |built, parts| async move {
            let method = built.server.methods.get(&request.method).cloned().ok_or_else(|| {
                ErrorData::new(
                    ErrorCode::METHOD_NOT_FOUND,
                    format!("Method not found: {}", request.method),
                    None,
                )
            })?;
            let value = method(parts, request.params.unwrap_or_else(|| json!({})))
                .await
                .map_err(|e| built.protocol_error(e))?;
            Ok(CustomResult::new(value))
        })
        .await
    }
}

/// Registered MCP servers for one application; built once at boot into immutable `OnceLock` state.
#[derive(Default)]
pub(crate) struct Registry {
    entries: Mutex<Vec<Entry>>,
    built: OnceLock<HashMap<&'static str, Arc<Built>>>,
}

#[derive(Clone)]
struct Entry {
    handle: String,
    spec: ServerSpec,
    web: bool,
}

impl Registry {
    pub(crate) fn of(routing: &mut crate::routing::Routing) -> Arc<Self> {
        if let Some(registry) = routing.__parts.get::<Arc<Self>>() {
            return Arc::clone(registry);
        }
        let registry = Arc::<Self>::default();
        routing.__parts.insert(Arc::clone(&registry));
        registry
    }

    pub(crate) fn current(helper: &str) -> Arc<Self> {
        Arc::clone(Context::expect(helper).part::<Arc<Self>>())
    }

    fn record(&self, handle: String, spec: ServerSpec, web: bool) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Entry { handle, spec, web });
    }

    fn build_all(&self, config: &Config) -> std::result::Result<(), String> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut map = HashMap::new();
        let mut problems = Vec::new();
        for entry in entries {
            if map.contains_key(entry.spec.id) {
                continue;
            }
            match entry.spec.build(config) {
                Ok(built) => {
                    map.insert(entry.spec.id, Arc::new(built));
                }
                Err(errs) => problems.extend(errs),
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        let _ = self.built.set(map);
        Ok(())
    }

    pub(crate) fn get(&self, spec: ServerSpec, config: &Config) -> std::result::Result<Arc<Built>, String> {
        if let Some(built) = self.built.get().and_then(|map| map.get(spec.id)) {
            return Ok(Arc::clone(built));
        }
        spec.build(config).map(Arc::new).map_err(|p| p.join("\n"))
    }

    pub(crate) fn servers(&self) -> Vec<(String, ServerSpec, bool)> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|e| (e.handle.clone(), e.spec, e.web))
            .collect()
    }
}

#[doc(hidden)]
pub fn __registry(routing: &mut crate::routing::Routing) {
    Registry::of(routing);
}

/// Validates and builds all MCP servers registered on `app` during application boot.
///
/// # Errors
///
/// Returns validation problems when any registered MCP server is misconfigured.
#[doc(hidden)]
pub fn __check(app: &crate::context::App) -> std::result::Result<(), String> {
    app.part::<Arc<Registry>>().build_all(&app.config)
}

/// Registers web (Streamable HTTP) and local (stdio) MCP servers in `src/routes/mcp.rs`.
pub struct Servers<'a> {
    router: &'a mut Router,
    registry: &'a Arc<Registry>,
}

impl fmt::Debug for Servers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Servers").finish_non_exhaustive()
    }
}

impl Servers<'_> {
    /// Exposes `server` over Streamable HTTP (`POST`, `GET`, `DELETE`) at `path`.
    pub fn web<S: McpServer>(&mut self, path: &str, _server: S) -> &mut Route {
        let spec = ServerSpec::of::<S>();
        self.registry.record(path.to_owned(), spec, true);
        self.router
            .on(
                &[Method::POST, Method::GET, Method::DELETE],
                path,
                Endpoint::new(spec, Arc::clone(self.registry)),
            )
            .middleware(WwwAuthenticate)
    }

    /// Exposes `server` over stdio via `laravel mcp:start <name>`.
    pub fn local<S: McpServer>(&mut self, name: &str, _server: S) -> &mut Self {
        self.registry.record(name.to_owned(), ServerSpec::of::<S>(), false);
        self
    }
}

/// Adds MCP server registration to [`Routing`](crate::routing::Routing).
pub trait McpRoutes {
    fn mcp(&mut self, routes: impl FnOnce(&mut Servers<'_>) + 'static) -> &mut Self;
}

impl McpRoutes for crate::routing::Routing {
    fn mcp(&mut self, routes: impl FnOnce(&mut Servers<'_>) + 'static) -> &mut Self {
        let registry = Registry::of(self);
        self.routes(move |router| {
            routes(&mut Servers {
                router,
                registry: &registry,
            });
        })
    }
}

type HttpService = StreamableHttpService<Handler, NeverSessionManager>;

#[derive(Clone)]
struct Endpoint {
    spec: ServerSpec,
    registry: Arc<Registry>,
    service: Arc<OnceLock<std::result::Result<HttpService, String>>>,
}

impl Endpoint {
    fn new(spec: ServerSpec, registry: Arc<Registry>) -> Self {
        Self {
            spec,
            registry,
            service: Arc::new(OnceLock::new()),
        }
    }

    async fn serve(self, mut request: axum::extract::Request) -> axum::response::Response {
        let context = Context::expect("an MCP endpoint");
        let service = self.service.get_or_init(|| {
            let config = crate::config();
            let built = self.registry.get(self.spec, &config)?;
            Ok(StreamableHttpService::new(
                move || Ok(Handler::new(Arc::clone(&built), None)),
                Arc::new(NeverSessionManager::default()),
                http_config(&config),
            ))
        });
        let service = match service {
            Ok(service) => service,
            Err(problems) => {
                return crate::error::fail(format!("the MCP server `{}` is invalid:\n{problems}", self.spec.id))
                    .into_response();
            }
        };
        request.extensions_mut().insert(Scope(context));
        service.handle(request).await.map(axum::body::Body::new).into_response()
    }
}

fn http_config(config: &Config) -> StreamableHttpServerConfig {
    let http = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let url = url::Url::parse(&config.app.url).ok();
    let mcp = &config.mcp;

    let http = if mcp.allowed_hosts.iter().any(|h| h == "*") {
        http.disable_allowed_hosts()
    } else {
        let mut hosts = vec!["localhost".to_owned(), "127.0.0.1".to_owned(), "::1".to_owned()];
        hosts.extend(url.as_ref().and_then(url::Url::host_str).map(str::to_owned));
        hosts.extend(mcp.allowed_hosts.iter().cloned());
        http.with_allowed_hosts(hosts)
    };

    if mcp.allowed_origins.iter().any(|o| o == "*") {
        return http.disable_allowed_origins();
    }
    let mut origins = vec![
        "http://localhost:*".to_owned(),
        "https://localhost:*".to_owned(),
        "http://127.0.0.1:*".to_owned(),
        "https://127.0.0.1:*".to_owned(),
        "http://[::1]:*".to_owned(),
        "https://[::1]:*".to_owned(),
    ];
    if let Some(url) = &url {
        origins.push(normalize_origin(url.as_str()));
    }
    origins.extend(mcp.allowed_origins.iter().map(|origin| normalize_origin(origin)));
    http.with_allowed_origins(origins)
}

fn normalize_origin(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("null") || trimmed.ends_with(":*") {
        return trimmed.to_owned();
    }
    let Ok(url) = url::Url::parse(trimmed) else {
        return trimmed.to_owned();
    };
    let origin = url.origin().ascii_serialization();
    match url.port() {
        Some(_) => origin,
        None => match url.port_or_known_default() {
            Some(port) => format!("{origin}:{port}"),
            None => origin,
        },
    }
}

impl crate::routing::Handler<(Endpoint,)> for Endpoint {
    fn into_method_router(self, filter: axum::routing::MethodFilter) -> axum::routing::MethodRouter {
        axum::routing::on(filter, self)
    }
}

impl axum::handler::Handler<(Endpoint,), ()> for Endpoint {
    type Future = BoxFuture<'static, axum::response::Response>;

    fn call(self, request: axum::extract::Request, (): ()) -> Self::Future {
        Box::pin(self.serve(request))
    }
}

/// Adds `WWW-Authenticate: Bearer realm="mcp"` to `401` responses.
struct WwwAuthenticate;

impl Middleware for WwwAuthenticate {
    async fn handle(&self, request: HttpRequest, next: Next) -> Result<HttpResponse> {
        let mut response = next.run(request).await.into_http();
        if response.status() == StatusCode::UNAUTHORIZED && !response.headers().contains_key(header::WWW_AUTHENTICATE) {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"mcp\""),
            );
        }
        Ok(HttpResponse::new(response))
    }
}

pub(crate) async fn serve_stdio(spec: ServerSpec) -> Result<()> {
    use rmcp::ServiceExt as _;

    let built = Registry::current("mcp:start")
        .get(spec, &crate::config())
        .map_err(crate::error::fail)?;
    let service = Handler::new(built, Context::current())
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| crate::error::fail(format!("the MCP server couldn't start: {error}")))?;
    service
        .waiting()
        .await
        .map_err(|error| crate::error::fail(format!("the MCP server stopped: {error}")))?;
    Ok(())
}

/// Executes one MCP JSON-RPC request in memory through `rmcp`'s real `ServerHandler` + `OneshotTransport`.
///
/// # Panics
///
/// Panics if the server fails validation or the test message cannot be encoded as JSON-RPC.
#[doc(hidden)]
pub async fn __test_call<S: McpServer>(
    method: &str,
    params: Value,
    capabilities: Value,
    parts: Parts,
) -> (std::result::Result<Value, (i32, String)>, Vec<Value>) {
    let built = Registry::current("__test_call")
        .get(ServerSpec::of::<S>(), &crate::config())
        .unwrap_or_else(|problems| {
            panic!(
                "the MCP server `{}` is invalid:\n{problems}",
                std::any::type_name::<S>()
            )
        });

    let mut params = match params {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    let parsed_caps: ClientCapabilities = serde_json::from_value(capabilities).unwrap_or_default();
    params.insert(
        "_meta".into(),
        json!({
            "progressToken": "test",
            "io.modelcontextprotocol/protocolVersion": ProtocolVersion::V_2026_07_28.to_string(),
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1.0.0" },
            "io.modelcontextprotocol/clientCapabilities": parsed_caps,
        }),
    );

    let raw = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": Value::Object(params) });
    let mut message: ClientJsonRpcMessage =
        serde_json::from_value(raw).unwrap_or_else(|error| panic!("invalid test MCP request `{method}`: {error}"));
    if let ClientJsonRpcMessage::Request(ref mut req) = message {
        req.request.extensions_mut().insert(parts);
    }

    let (transport, mut receiver) = OneshotTransport::<RoleServer>::new(message);
    let running = serve_directly(Handler::new(built, Context::current()), transport, None);

    let mut notifications = Vec::new();
    let mut outcome = Err((-32603, "no response received from MCP server".to_owned()));
    while let Some(msg) = receiver.recv().await {
        match msg {
            ServerJsonRpcMessage::Notification(n) => {
                if let Ok(value) = serde_json::to_value(&n) {
                    notifications.push(value);
                }
            }
            ServerJsonRpcMessage::Response(resp) => {
                outcome = Ok(serde_json::to_value(&resp.result).unwrap_or(Value::Null));
                break;
            }
            ServerJsonRpcMessage::Error(err) => {
                outcome = Err((err.error.code.0, err.error.message.into_owned()));
                break;
            }
            _ => {}
        }
    }
    let _ = running.waiting().await;
    (outcome, notifications)
}

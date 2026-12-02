//! Defining a server, exposing it over HTTP or stdio, and answering its MCP requests.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use axum::response::IntoResponse;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::future::BoxFuture;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams, CompleteResult, CustomNotification,
    CustomRequest, CustomResult, ErrorCode, ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
    GetSkillRequestParams, GetSkillResult, Implementation, InitializeResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult, ListToolsResult, PaginatedRequestParams,
    ProgressNotificationParam, ReadResourceDirectoryRequestParams, ReadResourceDirectoryResult,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::extract::{Extracts, allowed};
use super::primitives::{Prompt, Resource, Tool, When};
use super::registry::{self, Discovered};
use super::request::{Call, Completion};
use super::response::__Read;
use super::skills::{self, Skills};
use super::{Function, Shared, app, module_of, path_of};
use crate::config::Config;
use crate::context::{Context, Internals as _};
use crate::http::{Middleware, Next, Request as HttpRequest, Response as HttpResponse};
use crate::routing::{Route, Router};
use crate::validation::InvalidInput;
use crate::{Error, Result};

pub use super::skills::SkillEntry;

/// Sends one JSON-RPC notification, `{ "method": .., "params": .. }`, to the client.
#[doc(hidden)]
pub type __Notifier = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

type Provider<T> = Arc<dyn Fn(Parts) -> BoxFuture<'static, Result<Vec<T>>> + Send + Sync>;
type Method = Arc<dyn Fn(Parts, Value) -> BoxFuture<'static, Result<Value>> + Send + Sync>;

/// Who may cache a result: any client, or only the client of the user who asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheScope {
    /// Any client or intermediary.
    Public,
    /// Only the requesting user's client.
    Private,
}

impl CacheScope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

/// An icon for a server, tool, prompt, or resource. A path without a scheme is a file in
/// `public`, linked with [`url::to`](crate::url::to).
///
/// ```
/// use laravel::mcp::Icon;
///
/// let icon = Icon::new("mcp/server.png").mime_type("image/png").sizes(["48x48"]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    src: String,
    mime_type: Option<String>,
    sizes: Vec<String>,
    theme: Option<&'static str>,
}

impl Icon {
    /// An icon at `src`: a URL, a `data:` URI, or a path in `public`.
    pub fn new(src: impl Into<String>) -> Self {
        Self {
            src: src.into(),
            mime_type: None,
            sizes: Vec::new(),
            theme: None,
        }
    }

    /// The image's MIME type, such as `image/png`.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// The sizes the image suits, such as `48x48`, or `any` for a vector image.
    #[must_use]
    pub fn sizes<S: Into<String>>(mut self, sizes: impl IntoIterator<Item = S>) -> Self {
        self.sizes = sizes.into_iter().map(Into::into).collect();
        self
    }

    /// Shows the icon on light backgrounds only.
    #[must_use]
    pub fn light(mut self) -> Self {
        self.theme = Some("light");
        self
    }

    /// Shows the icon on dark backgrounds only.
    #[must_use]
    pub fn dark(mut self) -> Self {
        self.theme = Some("dark");
        self
    }

    pub(crate) fn to_json(&self) -> Value {
        let src = if self.src.contains("://") || self.src.starts_with("data:") || Context::current().is_none() {
            self.src.clone()
        } else {
            crate::url::to(&self.src)
        };
        let mut icon = json!({ "src": src });
        if let Some(mime_type) = &self.mime_type {
            icon["mimeType"] = json!(mime_type);
        }
        if !self.sizes.is_empty() {
            icon["sizes"] = json!(self.sizes);
        }
        if let Some(theme) = self.theme {
            icon["theme"] = json!(theme);
        }

        icon
    }
}

/// Something [`Server::tool`] adds: an `#[mcp::tool]` function or a [`Tool`].
pub trait IntoTool<M> {
    #[doc(hidden)]
    fn __into_tool(self) -> std::result::Result<Tool, String>;
}

/// Something [`Server::prompt`] adds: an `#[mcp::prompt]` function or a [`Prompt`].
pub trait IntoPrompt<M> {
    #[doc(hidden)]
    fn __into_prompt(self) -> std::result::Result<Prompt, String>;
}

/// Something [`Server::resource`] adds: an `#[mcp::resource]` or `#[mcp::app]` function, or a
/// [`Resource`].
pub trait IntoResource<M> {
    #[doc(hidden)]
    fn __into_resource(self) -> std::result::Result<Resource, String>;
}

#[doc(hidden)]
#[derive(Debug)]
pub enum __Value {}

impl IntoTool<__Value> for Tool {
    fn __into_tool(self) -> std::result::Result<Tool, String> {
        Ok(self)
    }
}

impl<F: Function<()>> IntoTool<()> for F {
    fn __into_tool(self) -> std::result::Result<Tool, String> {
        let path = path_of(&self);
        registry::tool(path).ok_or_else(|| format!("`{path}` isn't an `#[mcp::tool]` function"))
    }
}

impl IntoPrompt<__Value> for Prompt {
    fn __into_prompt(self) -> std::result::Result<Prompt, String> {
        Ok(self)
    }
}

impl<F: Function<()>> IntoPrompt<()> for F {
    fn __into_prompt(self) -> std::result::Result<Prompt, String> {
        let path = path_of(&self);
        registry::prompt(path).ok_or_else(|| format!("`{path}` isn't an `#[mcp::prompt]` function"))
    }
}

impl IntoResource<__Value> for Resource {
    fn __into_resource(self) -> std::result::Result<Resource, String> {
        Ok(self)
    }
}

impl<F: Function<()>> IntoResource<()> for F {
    fn __into_resource(self) -> std::result::Result<Resource, String> {
        let path = path_of(&self);
        registry::resource(path)
            .ok_or_else(|| format!("`{path}` isn't an `#[mcp::resource]` or `#[mcp::app]` function"))
    }
}

/// One MCP server, as its `#[mcp::server]` function configures it.
///
/// The server owns every `#[mcp::tool]`, `#[mcp::prompt]`, `#[mcp::resource]`, and `#[mcp::app]`
/// in its module and the modules below it. Its function's doc comment is its instructions.
///
/// ```no_run
/// use laravel::mcp::{self, Server};
///
/// /// This server provides weather information and forecasts.
/// #[mcp::server]
/// pub fn server(server: &mut Server) {
///     server.name("Weather Server").version("1.0.0");
/// }
/// ```
pub struct Server {
    path: &'static str,
    name: String,
    title: Option<String>,
    version: String,
    instructions: Option<String>,
    per_page: usize,
    cache: HashMap<String, (u64, CacheScope)>,
    icons: Vec<Icon>,
    tools: Vec<Tool>,
    prompts: Vec<Prompt>,
    resources: Vec<Resource>,
    tool_providers: Vec<Provider<Tool>>,
    prompt_providers: Vec<Provider<Prompt>>,
    resource_providers: Vec<Provider<Resource>>,
    skills: Vec<SkillEntry>,
    methods: HashMap<String, Method>,
    problems: Vec<String>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("path", &self.path)
            .field("name", &self.name)
            .field("version", &self.version)
            .field("tools", &self.tools)
            .field("prompts", &self.prompts)
            .field("resources", &self.resources)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// The server's name, sent to clients. It defaults to its module's name in words, such as
    /// "Weather" for `app::mcp::weather`.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = name.into();
        self
    }

    /// A title for people to read.
    pub fn title(&mut self, title: impl Into<String>) -> &mut Self {
        self.title = Some(title.into());
        self
    }

    /// The server's version. It defaults to the crate's version.
    pub fn version(&mut self, version: impl Into<String>) -> &mut Self {
        self.version = version.into();
        self
    }

    /// Instructions for the model, in place of the server function's doc comment.
    pub fn instructions(&mut self, instructions: impl Into<String>) -> &mut Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// How many tools, prompts, or resources one page of a list holds. The default is 15.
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

    /// Lets clients cache the results of `method`, such as `tools/list`, for `ttl`.
    ///
    /// # Panics
    ///
    /// Panics when `ttl` has calendar units, such as months, whose length varies.
    #[track_caller]
    pub fn cache(&mut self, method: &str, ttl: jiff::Span, scope: CacheScope) -> &mut Self {
        let ttl = std::time::Duration::try_from(ttl).expect("a cache lifetime has no calendar units");
        let ttl = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        self.cache.insert(method.to_owned(), (ttl, scope));
        self
    }

    pub fn icon(&mut self, icon: Icon) -> &mut Self {
        self.icons.push(icon);
        self
    }

    /// Adds a tool: an `#[mcp::tool]` function from another module, or a [`Tool`] built at
    /// runtime.
    pub fn tool<M>(&mut self, tool: impl IntoTool<M>) -> &mut Self {
        match tool.__into_tool() {
            Ok(tool) => self.tools.push(tool),
            Err(problem) => self.problems.push(problem),
        }
        self
    }

    /// Adds a prompt: an `#[mcp::prompt]` function from another module, or a [`Prompt`].
    pub fn prompt<M>(&mut self, prompt: impl IntoPrompt<M>) -> &mut Self {
        match prompt.__into_prompt() {
            Ok(prompt) => self.prompts.push(prompt),
            Err(problem) => self.problems.push(problem),
        }
        self
    }

    /// Adds a resource: an `#[mcp::resource]` or `#[mcp::app]` function from another module, or
    /// a [`Resource`].
    pub fn resource<M>(&mut self, resource: impl IntoResource<M>) -> &mut Self {
        match resource.__into_resource() {
            Ok(resource) => self.resources.push(resource),
            Err(problem) => self.problems.push(problem),
        }
        self
    }

    /// Removes a tool, prompt, resource, or app that discovery found, such as a debugging tool
    /// in production.
    pub fn without<F: Function<M>, M>(&mut self, function: F) -> &mut Self {
        let path = Some(path_of(&function));
        self.tools.retain(|tool| tool.path != path);
        self.prompts.retain(|prompt| prompt.path != path);
        self.resources.retain(|resource| resource.path != path);
        self
    }

    /// Adds the tools that `provider` returns for each request. The provider is an async
    /// function whose arguments are extractors, and it runs on every `tools/list` and
    /// `tools/call`.
    pub fn tools_from<T, F: Extracts<T, Vec<Tool>>>(&mut self, provider: F) -> &mut Self {
        self.tool_providers.push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Adds the prompts that `provider` returns for each request.
    pub fn prompts_from<T, F: Extracts<T, Vec<Prompt>>>(&mut self, provider: F) -> &mut Self {
        self.prompt_providers
            .push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Adds the resources that `provider` returns for each request.
    pub fn resources_from<T, F: Extracts<T, Vec<Resource>>>(&mut self, provider: F) -> &mut Self {
        self.resource_providers
            .push(Arc::new(move |parts| provider.__call(parts)));
        self
    }

    /// Serves every skill below `directory`, relative to `resources/`. A skill is a directory
    /// with a `SKILL.md`, and its URI is its path below `directory`, as in
    /// `skill://release-checklist/SKILL.md`.
    pub fn skills(&mut self, directory: impl Into<PathBuf>) -> &mut SkillEntry {
        self.skills.push(SkillEntry::new(directory.into(), false));
        let index = self.skills.len() - 1;
        &mut self.skills[index]
    }

    /// Serves the one skill in `directory`, relative to `resources/`.
    pub fn skill(&mut self, directory: impl Into<PathBuf>) -> &mut SkillEntry {
        self.skills.push(SkillEntry::new(directory.into(), true));
        let index = self.skills.len() - 1;
        &mut self.skills[index]
    }

    /// Answers the custom JSON-RPC method `method` with `handler`, which takes the request's
    /// params as JSON and returns the result as JSON.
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
                let future = handler(params);
                Box::pin(async move { future.await.__into_outcome() })
            }),
        );
        self
    }

    fn new(registration: &registry::__ServerRegistration) -> Self {
        let path = (registration.path)();
        let module = module_of(path);
        let name = module.rsplit("::").next().unwrap_or(module);
        let mut server = Self {
            path,
            name: words(name),
            title: None,
            version: registration.version.to_owned(),
            instructions: Some(registration.instructions.trim().to_owned()).filter(|text| !text.is_empty()),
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
            problems: Vec::new(),
        };
        for primitive in registry::owned_by(module) {
            match primitive {
                Discovered::Tool(tool) => server.tools.push(tool.clone()),
                Discovered::Prompt(prompt) => server.prompts.push(prompt.clone()),
                Discovered::Resource(resource) => server.resources.push(resource.clone()),
            }
        }

        server
    }

    /// Runs the server function at `path` and checks the server it configures.
    pub(crate) fn build(path: &str, config: &Config) -> std::result::Result<Built, Vec<String>> {
        let registration =
            registry::server(path).ok_or_else(|| vec![format!("`{path}` isn't an `#[mcp::server]` function")])?;
        let mut server = Self::new(registration);
        (registration.configure)(&mut server, config);
        server.check(config)
    }

    fn check(self, config: &Config) -> std::result::Result<Built, Vec<String>> {
        let mut problems = self.problems;
        let name = self.path;
        duplicates(
            self.tools.iter().map(|tool| tool.name.as_str()),
            "tool",
            name,
            &mut problems,
        );
        duplicates(
            self.prompts.iter().map(|prompt| prompt.name.as_str()),
            "prompt",
            name,
            &mut problems,
        );
        duplicates(
            self.resources.iter().map(|resource| resource.uri.as_str()),
            "resource URI",
            name,
            &mut problems,
        );
        for tool in &self.tools {
            if tool.input.get("type") != Some(&json!("object")) {
                problems.push(format!("the input of the tool `{}` isn't a JSON object", tool.name));
            }
            if let Some(app) = tool.renders
                && !self
                    .resources
                    .iter()
                    .any(|resource| resource.path == Some(app) && resource.app.is_some())
            {
                problems.push(format!(
                    "the tool `{}` renders `{app}`, which isn't an `#[mcp::app]` of the server `{name}`",
                    tool.name
                ));
            }
        }
        for resource in &self.resources {
            if resource.app.is_some() && !resource.uri.starts_with("ui://") {
                problems.push(format!("the app `{}` must have a `ui://` URI", resource.uri));
            }
            if !resource.uri.contains("://") {
                problems.push(format!("the resource URI `{}` has no scheme", resource.uri));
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
            path: self.path,
            name: self.name,
            title: self.title,
            version: self.version,
            instructions: self.instructions,
            per_page: self.per_page,
            cache: self.cache,
            icons: self.icons,
            tools: self.tools,
            prompts: self.prompts,
            resources: self.resources,
            tool_providers: self.tool_providers,
            prompt_providers: self.prompt_providers,
            resource_providers: self.resource_providers,
            skills,
            methods: self.methods,
            debug: config.app.debug,
        })
    }
}

fn duplicates<'a>(names: impl Iterator<Item = &'a str>, kind: &str, server: &str, problems: &mut Vec<String>) {
    let mut seen = BTreeMap::new();
    for name in names {
        *seen.entry(name).or_insert(0) += 1;
    }
    for (name, count) in seen {
        if count > 1 {
            problems.push(format!("the server `{server}` has {count} of the {kind} `{name}`"));
        }
    }
}

/// `release_notes` as "Release Notes".
fn words(name: &str) -> String {
    name.split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut characters = word.chars();
            characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) struct Built {
    pub(crate) path: &'static str,
    pub(crate) name: String,
    title: Option<String>,
    version: String,
    instructions: Option<String>,
    per_page: usize,
    cache: HashMap<String, (u64, CacheScope)>,
    icons: Vec<Icon>,
    pub(crate) tools: Vec<Tool>,
    pub(crate) prompts: Vec<Prompt>,
    pub(crate) resources: Vec<Resource>,
    tool_providers: Vec<Provider<Tool>>,
    prompt_providers: Vec<Provider<Prompt>>,
    resource_providers: Vec<Provider<Resource>>,
    pub(crate) skills: Skills,
    methods: HashMap<String, Method>,
    debug: bool,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct __Failure {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl fmt::Display for __Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

const INVALID_PARAMS: i32 = -32602;
const METHOD_NOT_FOUND: i32 = -32601;
const INTERNAL_ERROR: i32 = -32603;

fn failure(code: i32, message: impl Into<String>) -> __Failure {
    __Failure {
        code,
        message: message.into(),
        data: None,
    }
}

/// The error of a URI or template variable that names nothing.
pub(crate) fn not_found(what: &str) -> Error {
    crate::abort_with(404, format!("`{what}` was not found."))
}

fn invalid_input(error: &Error) -> Option<&InvalidInput> {
    error.downcast_ref::<InvalidInput>()
}

fn validation_message(invalid: &InvalidInput) -> String {
    invalid
        .errors()
        .values()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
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

/// The first primitive that `matches` and that the request may use, running only the conditions
/// of the primitives that match.
async fn find<T: Gated>(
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

impl Built {
    fn capabilities(&self) -> Value {
        let mut capabilities = json!({
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
            "resources": { "listChanged": false },
        });
        let completes = self.prompts.iter().any(|prompt| {
            !prompt.completions.is_empty()
                || prompt.input.as_ref().is_some_and(|input| {
                    super::schema::properties(input).any(|(_, property)| !super::schema::choices(property).is_empty())
                })
        }) || self.resources.iter().any(|resource| !resource.completions.is_empty());
        if completes {
            capabilities["completions"] = json!({});
        }
        let mut extensions = Map::new();
        if self.resources.iter().any(|resource| resource.app.is_some()) {
            extensions.insert(app::EXTENSION.into(), json!({}));
        }
        if !self.skills.is_empty() {
            extensions.insert(rmcp::model::SKILLS_EXTENSION_ID.into(), skills::extension());
        }
        if !extensions.is_empty() {
            capabilities["extensions"] = Value::Object(extensions);
        }

        capabilities
    }

    fn info(&self) -> ServerConfig {
        let capabilities: ServerCapabilities =
            serde_json::from_value(self.capabilities()).expect("the server's capabilities are valid");
        let mut info = InitializeResult::new(capabilities);
        let mut implementation = Implementation::new(self.name.clone(), self.version.clone());
        implementation.title.clone_from(&self.title);
        if !self.icons.is_empty() {
            implementation.icons = serde_json::from_value(self.icons.iter().map(Icon::to_json).collect()).ok();
        }
        info.server_info = implementation;
        info.instructions.clone_from(&self.instructions);
        info
    }

    async fn tools(&self, parts: &Parts) -> Result<Vec<Tool>> {
        let mut tools = Vec::new();
        for tool in &self.tools {
            if allowed(tool.when.as_ref(), parts).await? {
                tools.push(tool.clone());
            }
        }
        for provider in &self.tool_providers {
            for tool in provider(parts.clone()).await? {
                if allowed(tool.when.as_ref(), parts).await? {
                    tools.push(tool);
                }
            }
        }
        let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        names.sort_unstable();
        if let Some(pair) = names.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(crate::error::fail(format!("two tools are named `{}`", pair[0])));
        }

        Ok(tools)
    }

    async fn prompts(&self, parts: &Parts) -> Result<Vec<Prompt>> {
        let mut prompts = Vec::new();
        for prompt in &self.prompts {
            if allowed(prompt.when.as_ref(), parts).await? {
                prompts.push(prompt.clone());
            }
        }
        for provider in &self.prompt_providers {
            for prompt in provider(parts.clone()).await? {
                if allowed(prompt.when.as_ref(), parts).await? {
                    prompts.push(prompt);
                }
            }
        }

        Ok(prompts)
    }

    async fn resources(&self, parts: &Parts) -> Result<Vec<Resource>> {
        let mut resources = Vec::new();
        for resource in &self.resources {
            if allowed(resource.when.as_ref(), parts).await? {
                resources.push(resource.clone());
            }
        }
        for provider in &self.resource_providers {
            for resource in provider(parts.clone()).await? {
                if allowed(resource.when.as_ref(), parts).await? {
                    resources.push(resource);
                }
            }
        }

        Ok(resources)
    }

    fn app_uri(&self, path: Option<&str>) -> Option<&str> {
        let path = path?;
        self.resources
            .iter()
            .find(|resource| resource.path == Some(path))
            .map(|resource| resource.uri.as_str())
    }

    /// The error a handler's failure becomes, reporting what the client won't see.
    fn internal(&self, error: Error) -> __Failure {
        let message = if self.debug {
            error.to_string()
        } else {
            "Something went wrong while processing the request.".to_owned()
        };
        crate::report(error);
        failure(INTERNAL_ERROR, message)
    }

    fn failed(&self, error: Error) -> __Failure {
        if let Some(invalid) = invalid_input(&error) {
            return failure(INVALID_PARAMS, validation_message(invalid));
        }
        if error.status() == StatusCode::NOT_FOUND || error.status() == StatusCode::UNPROCESSABLE_ENTITY {
            return failure(INVALID_PARAMS, error.to_string());
        }
        if matches!(error.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return failure(INVALID_PARAMS, error.to_string());
        }

        self.internal(error)
    }

    fn page<T>(&self, items: Vec<T>, params: &Value, key: &str, method: &str) -> std::result::Result<Value, __Failure>
    where
        T: Into<Value>,
    {
        let offset = match params.get("cursor").and_then(Value::as_str) {
            Some(cursor) => decode_cursor(cursor).ok_or_else(|| failure(INVALID_PARAMS, "Invalid cursor."))?,
            None => 0,
        };
        let total = items.len();
        let page: Vec<Value> = items
            .into_iter()
            .skip(offset)
            .take(self.per_page)
            .map(Into::into)
            .collect();
        let mut result = json!({ key: page });
        if offset + self.per_page < total {
            result["nextCursor"] = json!(encode_cursor(offset + self.per_page));
        }
        self.cache_hint(&mut result, method);

        Ok(result)
    }

    fn cache_hint(&self, result: &mut Value, method: &str) {
        if let Some((ttl, scope)) = self.cache.get(method) {
            result["ttlMs"] = json!(ttl);
            result["cacheScope"] = json!(scope.as_str());
        }
    }

    pub(crate) async fn dispatch(
        &self,
        method: &str,
        params: Value,
        parts: Parts,
    ) -> std::result::Result<Value, __Failure> {
        match method {
            "tools/list" => {
                let tools = self.tools(&parts).await.map_err(|error| self.internal(error))?;
                let tools: Vec<Value> = tools
                    .iter()
                    .map(|tool| tool.to_json(self.app_uri(tool.renders)))
                    .collect();
                self.page(tools, &params, "tools", method)
            }
            "tools/call" => self.call_tool(&params, parts).await,
            "prompts/list" => {
                let prompts = self.prompts(&parts).await.map_err(|error| self.internal(error))?;
                self.page(
                    prompts.iter().map(Prompt::to_json).collect::<Vec<_>>(),
                    &params,
                    "prompts",
                    method,
                )
            }
            "prompts/get" => self.get_prompt(&params, parts).await,
            "resources/list" => {
                let resources = self.resources(&parts).await.map_err(|error| self.internal(error))?;
                let mut listed: Vec<Value> = resources
                    .iter()
                    .filter(|resource| !resource.is_template())
                    .map(Resource::to_json)
                    .collect();
                listed.extend(
                    self.skills
                        .resources(&parts)
                        .await
                        .map_err(|error| self.internal(error))?,
                );
                self.page(listed, &params, "resources", method)
            }
            "resources/templates/list" => {
                let resources = self.resources(&parts).await.map_err(|error| self.internal(error))?;
                let templates: Vec<Value> = resources
                    .iter()
                    .filter(|resource| resource.is_template())
                    .map(Resource::to_json)
                    .collect();
                self.page(templates, &params, "resourceTemplates", method)
            }
            "resources/read" => self.read_resource(&params, parts).await,
            "completion/complete" => self.complete(&params, parts).await,
            "skills/list" if !self.skills.is_empty() => {
                let skills = self.skills.list(&parts).await.map_err(|error| self.internal(error))?;
                let mut result = json!({ "skills": skills });
                self.cache_hint(&mut result, method);
                Ok(result)
            }
            "skills/get" if !self.skills.is_empty() => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default();
                self.skills
                    .get(&parts, uri)
                    .await
                    .map_err(|error| self.internal(error))?
                    .ok_or_else(|| failure(INVALID_PARAMS, format!("unknown skill {uri}")))
            }
            "resources/directory/read" if !self.skills.is_empty() => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default();
                self.skills
                    .directory(&parts, uri)
                    .await
                    .map_err(|error| self.internal(error))?
                    .ok_or_else(|| failure(INVALID_PARAMS, format!("not a directory: {uri}")))
            }
            method => match self.methods.get(method) {
                Some(handler) => handler(parts, params).await.map_err(|error| self.failed(error)),
                None => Err(failure(METHOD_NOT_FOUND, format!("Method not found: {method}"))),
            },
        }
    }

    async fn call_tool(&self, params: &Value, parts: Parts) -> std::result::Result<Value, __Failure> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let tool = find(&self.tools, &self.tool_providers, &parts, |tool| tool.name == name)
            .await
            .map_err(|error| self.internal(error))?;
        let Some(tool) = tool else {
            return Err(failure(INVALID_PARAMS, format!("Tool [{name}] not found.")));
        };
        let handler = tool
            .handler
            .clone()
            .ok_or_else(|| failure(INTERNAL_ERROR, format!("The tool [{name}] has no handler.")))?;
        let result = match handler(parts, arguments).await {
            Ok(result) => result,
            Err(error) => self.tool_error(error),
        };

        Ok(result.to_json())
    }

    /// A failed tool's result, which the model reads.
    fn tool_error(&self, error: Error) -> super::__ToolResult {
        if let Some(invalid) = invalid_input(&error) {
            return super::__ToolResult::text(validation_message(invalid), true);
        }
        let status = error.status();
        if matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
        ) {
            return super::__ToolResult::text(error.to_string(), true);
        }
        let message = if self.debug {
            error.to_string()
        } else {
            "An internal server error occurred.".to_owned()
        };
        crate::report(error);

        super::__ToolResult::text(message, true)
    }

    async fn get_prompt(&self, params: &Value, parts: Parts) -> std::result::Result<Value, __Failure> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let prompt = find(&self.prompts, &self.prompt_providers, &parts, |prompt| {
            prompt.name == name
        })
        .await
        .map_err(|error| self.internal(error))?;
        let Some(prompt) = prompt else {
            return Err(failure(INVALID_PARAMS, format!("Prompt [{name}] not found.")));
        };
        let handler = prompt
            .handler
            .clone()
            .ok_or_else(|| failure(INTERNAL_ERROR, format!("The prompt [{name}] has no handler.")))?;
        let messages = handler(parts, arguments).await.map_err(|error| self.failed(error))?;
        let mut result = json!({ "messages": messages });
        if let Some(description) = &prompt.description {
            result["description"] = json!(description);
        }

        Ok(result)
    }

    async fn read_resource(&self, params: &Value, parts: Parts) -> std::result::Result<Value, __Failure> {
        let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default().to_owned();
        let missing = || __Failure {
            code: INVALID_PARAMS,
            message: format!("Resource [{uri}] not found."),
            data: Some(json!({ "uri": uri })),
        };
        // A static URI wins over a template that also matches it...
        let mut found = find(&self.resources, &self.resource_providers, &parts, |resource| {
            !resource.is_template() && resource.uri == uri
        })
        .await
        .map_err(|error| self.internal(error))?;
        if found.is_none() {
            found = find(&self.resources, &self.resource_providers, &parts, |resource| {
                resource.is_template() && resource.matches(&uri).is_some()
            })
            .await
            .map_err(|error| self.internal(error))?;
        }
        let found = found.and_then(|resource| resource.matches(&uri).map(|captures| (resource, captures)));
        let Some((resource, captures)) = found else {
            if let Some(result) = self
                .skills
                .read(&parts, &uri)
                .await
                .map_err(|error| self.internal(error))?
            {
                return Ok(result);
            }
            return Err(missing());
        };
        let handler = resource.handler.clone().ok_or_else(missing)?;
        let read = __Read {
            uri: uri.clone(),
            mime_type: resource.mime_type.clone(),
            head: resource.app.as_ref().map(app::AppMeta::head),
            meta: resource.full_meta(),
        };
        let mut parts = parts;
        if let Some(call) = parts.extensions.get_mut::<Call>() {
            call.uri = Some(uri.clone());
        }
        let contents = handler(parts, read, captures).await.map_err(|error| {
            if error.status() == StatusCode::NOT_FOUND {
                missing()
            } else {
                self.failed(error)
            }
        })?;
        let mut result = json!({ "contents": contents });
        self.cache_hint(&mut result, "resources/read");

        Ok(result)
    }

    async fn complete(&self, params: &Value, parts: Parts) -> std::result::Result<Value, __Failure> {
        if !self
            .capabilities()
            .get("completions")
            .is_some_and(|value| !value.is_null())
        {
            return Err(failure(METHOD_NOT_FOUND, "Method not found: completion/complete"));
        }
        let reference = params.get("ref").cloned().unwrap_or_default();
        let argument = params["argument"]["name"].as_str().unwrap_or_default();
        let value = params["argument"]["value"].as_str().unwrap_or_default().to_owned();
        let completion = match reference["type"].as_str() {
            Some("ref/prompt") => {
                let name = reference["name"].as_str().unwrap_or_default();
                let prompt = find(&self.prompts, &self.prompt_providers, &parts, |prompt| {
                    prompt.name == name
                })
                .await
                .map_err(|error| self.internal(error))?;
                match prompt {
                    Some(prompt) => match prompt.completions.get(argument) {
                        Some(complete) => complete(parts, value).await,
                        None => Ok(prompt
                            .input
                            .as_ref()
                            .and_then(|input| input["properties"].get(argument))
                            .map(super::schema::choices)
                            .map_or_else(Completion::empty, |choices| Completion::matching(choices, &value))),
                    },
                    None => return Err(failure(INVALID_PARAMS, format!("Prompt [{name}] not found."))),
                }
            }
            Some("ref/resource") => {
                let uri = reference["uri"].as_str().unwrap_or_default();
                let resource = find(&self.resources, &self.resource_providers, &parts, |resource| {
                    resource.uri == uri
                })
                .await
                .map_err(|error| self.internal(error))?;
                match resource {
                    Some(resource) => match resource.completions.get(argument) {
                        Some(complete) => complete(parts, value).await,
                        None => Ok(Completion::empty()),
                    },
                    None => return Err(failure(INVALID_PARAMS, format!("Resource [{uri}] not found."))),
                }
            }
            _ => {
                return Err(failure(
                    INVALID_PARAMS,
                    "A completion needs a `ref/prompt` or `ref/resource`.",
                ));
            }
        };

        Ok(completion
            .unwrap_or_else(|error| {
                crate::report(error);
                Completion::empty()
            })
            .to_json())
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

/// The application context that answers a request, carried through rmcp's tasks.
#[derive(Clone)]
struct Scope(Context);

#[derive(Clone)]
pub(crate) struct Handler {
    shared: Shared,
    /// The context of a stdio server, whose requests carry none.
    context: Option<Context>,
}

impl Handler {
    pub(crate) fn new(shared: Shared, context: Option<Context>) -> Self {
        Self { shared, context }
    }

    async fn run<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl serde::Serialize,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<T, ErrorData> {
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let params = if params.is_null() { json!({}) } else { params };
        let mut parts = context
            .extensions
            .get::<Parts>()
            .cloned()
            .unwrap_or_else(|| http::Request::new(()).into_parts().0);
        let scope = parts
            .extensions
            .get::<Scope>()
            .map(|scope| scope.0.clone())
            .or_else(|| self.context.clone());
        let peer = context.peer.clone();
        let notifier: __Notifier = Arc::new(move |notification: Value| {
            let peer = peer.clone();
            Box::pin(async move {
                let method = notification["method"].as_str().unwrap_or_default().to_owned();
                let params = notification.get("params").cloned();
                let sent = if method == "notifications/progress" {
                    match params.and_then(|params| serde_json::from_value::<ProgressNotificationParam>(params).ok()) {
                        Some(progress) => peer.notify_progress(progress).await,
                        None => Ok(()),
                    }
                } else {
                    peer.send_notification(CustomNotification::new(method, params).into())
                        .await
                };
                if let Err(error) = sent {
                    crate::foundation::telemetry::logging(&error, || {
                        tracing::debug!(%error, "an MCP notification wasn't sent");
                    });
                }
            })
        });
        parts.extensions.insert(Call {
            meta: serde_json::to_value(&context.meta).unwrap_or(Value::Null),
            uri: None,
            notifier: Some(notifier),
        });
        let shared = Arc::clone(&self.shared);
        let method = method.to_owned();
        let dispatch = async move { shared.dispatch(&method, params, parts).await };
        let cancelled = context.ct.clone();
        let answer = async move {
            tokio::select! {
                answer = dispatch => answer,
                () = cancelled.cancelled() => Err(failure(INTERNAL_ERROR, "The request was cancelled.")),
            }
        };
        let answer = match scope {
            Some(scope) => scope.scope(answer).await,
            None => Err(failure(INTERNAL_ERROR, "The MCP request ran outside the application.")),
        };
        let mut value =
            answer.map_err(|failure| ErrorData::new(ErrorCode(failure.code), failure.message, failure.data))?;
        // rmcp removes `resultType` again for clients of older protocol versions...
        if let Value::Object(result) = &mut value {
            result.entry("resultType").or_insert_with(|| json!("complete"));
        }

        serde_json::from_value(value).map_err(|error| ErrorData::internal_error(error.to_string(), None))
    }
}

impl rmcp::ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        self.shared.info()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        self.run("tools/list", request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        self.run::<CallToolResult>("tools/call", request, context)
            .await
            .map(Into::into)
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, ErrorData> {
        self.run("prompts/list", request, context).await
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, ErrorData> {
        self.run::<GetPromptResult>("prompts/get", request, context)
            .await
            .map(Into::into)
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, ErrorData> {
        self.run("resources/list", request, context).await
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, ErrorData> {
        self.run("resources/templates/list", request, context).await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, ErrorData> {
        self.run::<ReadResourceResult>("resources/read", request, context)
            .await
            .map(Into::into)
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CompleteResult, ErrorData> {
        self.run("completion/complete", request, context).await
    }

    async fn list_skills(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListSkillsResult, ErrorData> {
        self.run("skills/list", request, context).await
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetSkillResult, ErrorData> {
        self.run("skills/get", request, context).await
    }

    async fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceDirectoryResult, ErrorData> {
        self.run("resources/directory/read", request, context).await
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CustomResult, ErrorData> {
        let method = request.method.clone();
        let value: Value = self.run(&method, request.params, context).await?;
        Ok(CustomResult::new(value))
    }
}

/// The servers that one application's `src/routes/mcp.rs` registered, by path and by name, and
/// each server built once, for its endpoints, console commands, tests, and the checks at boot.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) web: Mutex<BTreeMap<String, &'static str>>,
    pub(crate) local: Mutex<BTreeMap<String, &'static str>>,
    built: Mutex<HashMap<&'static str, Shared>>,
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

    /// The server at `path`, built the first time it's asked for.
    pub(crate) fn built(&self, path: &'static str, config: &Config) -> std::result::Result<Shared, String> {
        let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(server) = built.get(path) {
            return Ok(Arc::clone(server));
        }
        let server: Shared = Arc::new(Server::build(path, config).map_err(|problems| problems.join("\n"))?);
        built.insert(path, Arc::clone(&server));

        Ok(server)
    }

    /// Each `web` path and `local` name, with the server function it serves and whether it's a
    /// web server.
    pub(crate) fn servers(&self) -> Vec<(String, &'static str, bool)> {
        let web = self.web.lock().unwrap_or_else(PoisonError::into_inner);
        let local = self.local.lock().unwrap_or_else(PoisonError::into_inner);
        web.iter()
            .map(|(path, server)| (path.clone(), *server, true))
            .chain(local.iter().map(|(name, server)| (name.clone(), *server, false)))
            .collect()
    }
}

/// Gives the application an MCP registry, whether or not its routes register servers.
#[doc(hidden)]
pub fn __registry(routing: &mut crate::routing::Routing) {
    Registry::of(routing);
}

/// The servers of `src/routes/mcp.rs`: `web` serves one over HTTP, and `local` over stdio with
/// `mcp:start`.
///
/// ```no_run
/// use laravel::mcp::Servers;
/// # mod weather { #[laravel::mcp::server] pub fn server(server: &mut laravel::mcp::Server) {} }
///
/// pub fn routes(servers: &mut Servers) {
///     servers.web("/mcp/weather", weather::server);
///     servers.local("weather", weather::server);
/// }
/// ```
pub struct Servers<'a> {
    router: &'a mut Router,
    registry: &'a Arc<Registry>,
}

impl fmt::Debug for Servers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Servers").finish_non_exhaustive()
    }
}

impl<'a> Servers<'a> {
    pub(crate) fn new(router: &'a mut Router, registry: &'a Arc<Registry>) -> Self {
        Self { router, registry }
    }

    /// Serves `server` over Streamable HTTP at `path`, as a `POST` route without a middleware
    /// group. Add authentication to the route it returns.
    pub fn web<F: Function<M>, M>(&mut self, path: &str, server: F) -> &mut Route {
        let server = path_of(&server);
        self.registry
            .web
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned(), server);
        self.router
            .post(path, Endpoint::new(server, Arc::clone(self.registry)))
            .middleware(WwwAuthenticate)
    }

    /// Serves `server` over stdio when `laravel mcp:start <name>` runs, for clients that start
    /// the application themselves.
    pub fn local<F: Function<M>, M>(&mut self, name: &str, server: F) -> &mut Self {
        self.registry
            .local
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), path_of(&server));
        self
    }
}

/// Adds MCP servers to the application's routes.
pub trait McpRoutes {
    /// Registers the servers of `src/routes/mcp.rs`.
    fn mcp(&mut self, routes: impl FnOnce(&mut Servers<'_>) + 'static) -> &mut Self;
}

impl McpRoutes for crate::routing::Routing {
    fn mcp(&mut self, routes: impl FnOnce(&mut Servers<'_>) + 'static) -> &mut Self {
        let registry = Registry::of(self);
        self.routes(move |router| routes(&mut Servers::new(router, &registry)))
    }
}

type Service = StreamableHttpService<Handler, NeverSessionManager>;

#[derive(Clone)]
struct Endpoint {
    server: &'static str,
    registry: Arc<Registry>,
    service: Arc<tokio::sync::OnceCell<std::result::Result<Service, String>>>,
}

impl Endpoint {
    fn new(server: &'static str, registry: Arc<Registry>) -> Self {
        Self {
            server,
            registry,
            service: Arc::default(),
        }
    }

    async fn serve(self, mut request: axum::extract::Request) -> axum::response::Response {
        let context = Context::expect("an MCP endpoint");
        let server = self.server;
        let registry = &self.registry;
        let service = self
            .service
            .get_or_init(|| async move {
                let config = crate::config();
                let shared = registry.built(server, &config)?;
                Ok(StreamableHttpService::new(
                    move || Ok(Handler::new(Arc::clone(&shared), None)),
                    Arc::new(NeverSessionManager::default()),
                    http_config(&config),
                ))
            })
            .await;
        let service = match service {
            Ok(service) => service,
            Err(problems) => {
                return crate::error::fail(format!("the MCP server `{server}` is invalid:\n{problems}"))
                    .into_response();
            }
        };
        request.extensions_mut().insert(Scope(context));

        service.handle(request).await.map(axum::body::Body::new).into_response()
    }
}

/// The transport's settings: one JSON answer per request, without sessions, from the allowed
/// hosts and origins.
fn http_config(config: &Config) -> StreamableHttpServerConfig {
    let http = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let url = url::Url::parse(&config.app.url).ok();
    let mcp = &config.mcp;

    let http = if mcp.allowed_hosts.iter().any(|host| host == "*") {
        http.disable_allowed_hosts()
    } else {
        let mut hosts = vec!["localhost".to_owned(), "127.0.0.1".to_owned(), "::1".to_owned()];
        hosts.extend(url.as_ref().and_then(url::Url::host_str).map(str::to_owned));
        hosts.extend(mcp.allowed_hosts.iter().cloned());
        http.with_allowed_hosts(hosts)
    };

    // An empty list allows every origin...
    if mcp.allowed_origins.iter().any(|origin| origin == "*") {
        return http.disable_allowed_origins();
    }
    let mut origins = vec![
        "http://localhost:*".to_owned(),
        "https://localhost:*".to_owned(),
        "http://127.0.0.1:*".to_owned(),
        "http://[::1]:*".to_owned(),
    ];
    if let Some(url) = &url {
        let origin = url.origin().ascii_serialization();
        origins.push(match url.port() {
            Some(_) => origin,
            None => format!("{origin}:{}", url.port_or_known_default().unwrap_or(443)),
        });
    }
    origins.extend(mcp.allowed_origins.iter().cloned());

    http.with_allowed_origins(origins)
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

/// Adds `WWW-Authenticate: Bearer realm="mcp"` to a `401`, so a client knows to send a token.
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

/// Checks every server that `app` registered, and that every discovered primitive belongs to a
/// server. The servers it builds serve the application's requests.
#[doc(hidden)]
pub fn __check(app: &crate::context::App) -> std::result::Result<(), String> {
    let registry = app.part::<Arc<Registry>>();
    let mut servers: Vec<&'static str> = registry.servers().into_iter().map(|(_, server, _)| server).collect();
    servers.sort_unstable();
    servers.dedup();

    let mut problems = Vec::new();
    let mut used = Vec::new();
    for server in servers {
        match registry.built(server, &app.config) {
            Ok(built) => {
                used.extend(built.tools.iter().filter_map(|tool| tool.path));
                used.extend(built.prompts.iter().filter_map(|prompt| prompt.path));
                used.extend(built.resources.iter().filter_map(|resource| resource.path));
            }
            Err(server_problems) => problems.push(server_problems),
        }
    }
    for primitive in registry::orphans() {
        if !used.contains(&primitive.path()) {
            problems.push(format!(
                "`{}` belongs to no MCP server: add `#[mcp::server]` to a function in its module or a module above it, or add it to a server with `server.tool(..)`",
                primitive.path()
            ));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// A server that tests call in memory, without HTTP.
#[doc(hidden)]
#[derive(Clone)]
pub struct __TestServer {
    shared: Shared,
}

impl fmt::Debug for __TestServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("__TestServer").field("path", &self.shared.path).finish()
    }
}

impl __TestServer {
    /// The current application's server whose function is at `path`, built once per application.
    ///
    /// # Errors
    ///
    /// Fails with the server's problems.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub fn of(path: &'static str) -> std::result::Result<Self, String> {
        let shared = Registry::current("__TestServer::of").built(path, &crate::config())?;

        Ok(Self { shared })
    }

    pub fn path_of<F: Function<M>, M>(function: F) -> &'static str {
        path_of(&function)
    }

    #[must_use]
    pub fn tool_name(&self, path: &str) -> Option<String> {
        self.shared
            .tools
            .iter()
            .find(|tool| tool.path == Some(path))
            .map(|tool| tool.name.clone())
            .or_else(|| registry::tool(path).map(|tool| tool.name))
    }

    #[must_use]
    pub fn prompt_name(&self, path: &str) -> Option<String> {
        self.shared
            .prompts
            .iter()
            .find(|prompt| prompt.path == Some(path))
            .map(|prompt| prompt.name.clone())
            .or_else(|| registry::prompt(path).map(|prompt| prompt.name))
    }

    /// The URI of the resource whose function is at `path`, with `params` filling its template.
    ///
    /// # Errors
    ///
    /// Fails when no resource has that function, or `params` doesn't fill its template.
    pub fn resource_uri(
        &self,
        path: &str,
        params: impl crate::url::RouteParams,
    ) -> std::result::Result<String, String> {
        let resource = self
            .shared
            .resources
            .iter()
            .find(|resource| resource.path == Some(path))
            .cloned()
            .or_else(|| registry::resource(path))
            .ok_or_else(|| format!("`{path}` isn't an `#[mcp::resource]` or `#[mcp::app]` function"))?;

        resource.expand(params)
    }

    /// Answers one request, as the client with the request `parts` sent it. Returns the result and
    /// the notifications the handler sent.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        meta: Value,
        mut parts: Parts,
    ) -> (std::result::Result<Value, __Failure>, Vec<Value>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let notifications = Arc::clone(&sent);
        let notifier: __Notifier = Arc::new(move |notification| {
            notifications
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(notification);
            Box::pin(async {})
        });
        parts.extensions.insert(Call {
            meta,
            uri: None,
            notifier: Some(notifier),
        });
        let result = self.shared.dispatch(method, params, parts).await;
        let sent = std::mem::take(&mut *sent.lock().unwrap_or_else(PoisonError::into_inner));

        (result, sent)
    }
}

pub(crate) async fn serve_stdio(path: &'static str) -> Result<()> {
    use rmcp::ServiceExt as _;

    let built = Registry::current("mcp:start")
        .built(path, &crate::config())
        .map_err(crate::error::fail)?;
    let handler = Handler::new(built, Context::current());
    let service = handler
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| crate::error::fail(format!("the MCP server couldn't start: {error}")))?;
    service
        .waiting()
        .await
        .map_err(|error| crate::error::fail(format!("the MCP server stopped: {error}")))?;

    Ok(())
}

pub(crate) fn summary(
    registry: &Registry,
    path: &'static str,
    config: &Config,
) -> std::result::Result<Summary, String> {
    let built = registry.built(path, config)?;
    Ok(Summary {
        name: built.name.clone(),
        tools: built.tools.iter().map(|tool| tool.name.clone()).collect(),
        prompts: built.prompts.iter().map(|prompt| prompt.name.clone()).collect(),
        resources: built
            .resources
            .iter()
            .filter(|resource| resource.app.is_none())
            .map(|resource| resource.uri.clone())
            .collect(),
        apps: built
            .resources
            .iter()
            .filter(|resource| resource.app.is_some())
            .map(|resource| resource.uri.clone())
            .collect(),
        skills: built.skills.names().into_iter().map(|(name, _)| name).collect(),
        dynamic: !built.tool_providers.is_empty()
            || !built.prompt_providers.is_empty()
            || !built.resource_providers.is_empty(),
    })
}

pub(crate) struct Summary {
    pub(crate) name: String,
    pub(crate) tools: Vec<String>,
    pub(crate) prompts: Vec<String>,
    pub(crate) resources: Vec<String>,
    pub(crate) apps: Vec<String>,
    pub(crate) skills: Vec<String>,
    pub(crate) dynamic: bool,
}

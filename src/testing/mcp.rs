//! In-memory testing of MCP servers through `rmcp`'s real `ServerHandler` and `OneshotTransport`.

use std::marker::PhantomData;
use std::panic::Location;

use serde::Serialize;
use serde_json::{Value, json};

use super::json::{Match, difference, pretty};
use crate::Application;
use crate::mcp::{
    AppDefinition, McpServer, Named, PromptDefinition, ResourceDefinition, ToolDefinition, __expand_uri, __test_call,
};
use crate::url::RouteParams;

/// Calls an application's MCP servers in memory during tests.
pub trait InteractsWithMcp {
    /// Returns a test client bound to `server`.
    fn mcp<S: McpServer>(&self, server: S) -> TestMcp<S>;
}

impl InteractsWithMcp for Application {
    fn mcp<S: McpServer>(&self, _server: S) -> TestMcp<S> {
        TestMcp {
            app: self.clone(),
            headers: http::HeaderMap::new(),
            extensions: http::Extensions::new(),
            capabilities: json!({}),
            _server: PhantomData,
        }
    }
}

/// An in-memory test client for one MCP server, driving `rmcp`'s `ServerHandler` directly.
#[derive(Debug, Clone)]
pub struct TestMcp<S> {
    app: Application,
    headers: http::HeaderMap,
    extensions: http::Extensions,
    capabilities: Value,
    _server: PhantomData<S>,
}

impl<S: McpServer> TestMcp<S> {
    /// Signs `user` in for subsequent MCP calls.
    #[must_use]
    pub fn acting_as<U: crate::auth::Authenticatable>(mut self, user: &U) -> Self {
        crate::auth::RequestUser::insert(&mut self.extensions, user.clone());
        self
    }

    /// Adds a request header for subsequent MCP calls.
    ///
    /// # Panics
    ///
    /// Panics when `name` or `value` is not a valid HTTP header.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let name = http::header::HeaderName::from_bytes(name.as_bytes()).expect("valid header name");
        let value = http::header::HeaderValue::from_str(value).expect("valid header value");
        self.headers.insert(name, value);
        self
    }

    /// Declares client capabilities for subsequent MCP calls.
    #[must_use]
    pub fn with_client_capabilities(mut self, capabilities: Value) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Sends `tools/call` for a compiled `#[mcp::tool]`.
    #[track_caller]
    #[expect(clippy::needless_pass_by_value, reason = "ergonomic `json!({..})` call sites")]
    pub fn tool<T: ToolDefinition>(&self, _tool: T, arguments: Value) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("tools/call", json!({ "name": T::NAME, "arguments": arguments }))
    }

    /// Sends `tools/call` by tool name (for example, a dynamic tool).
    #[track_caller]
    #[expect(clippy::needless_pass_by_value, reason = "ergonomic `json!({..})` call sites")]
    pub fn tool_named(&self, name: &str, arguments: Value) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("tools/call", json!({ "name": name, "arguments": arguments }))
    }

    /// Sends `prompts/get` for a compiled `#[mcp::prompt]`.
    #[track_caller]
    #[expect(clippy::needless_pass_by_value, reason = "ergonomic `json!({..})` call sites")]
    pub fn prompt<P: PromptDefinition>(
        &self,
        _prompt: P,
        arguments: Value,
    ) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("prompts/get", json!({ "name": P::NAME, "arguments": arguments }))
    }

    /// Sends `prompts/get` by prompt name (for example, a dynamic prompt).
    #[track_caller]
    #[expect(clippy::needless_pass_by_value, reason = "ergonomic `json!({..})` call sites")]
    pub fn prompt_named(&self, name: &str, arguments: Value) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("prompts/get", json!({ "name": name, "arguments": arguments }))
    }

    /// Sends `resources/read` for a compiled `#[mcp::resource]` or `#[mcp::app]`.
    ///
    /// # Panics
    ///
    /// Panics when `params` does not fill the resource's URI template.
    #[track_caller]
    pub fn resource<'a, R: ResourceDefinition>(
        &'a self,
        _resource: R,
        params: impl RouteParams + 'a,
    ) -> impl Future<Output = TestMcpResponse> + 'a {
        let location = Location::caller();
        let uri = __expand_uri(R::URI, params).unwrap_or_else(|error| panic!("{error}\n\nat {location}"));
        async move { self.send("resources/read", json!({ "uri": uri }), location).await }
    }

    /// Sends `resources/read` for an explicit URI.
    #[track_caller]
    pub fn read(&self, uri: &str) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("resources/read", json!({ "uri": uri }))
    }

    /// Sends `completion/complete` for an argument of a compiled `#[mcp::prompt]`.
    #[track_caller]
    pub fn completion<P: PromptDefinition>(
        &self,
        _prompt: P,
        argument: &str,
        value: &str,
    ) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call(
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": P::NAME },
                "argument": { "name": argument, "value": value },
            }),
        )
    }

    /// Lists all visible tools across all pages.
    #[track_caller]
    pub fn tools(&self) -> impl Future<Output = TestMcpResponse> + '_ {
        let location = Location::caller();
        async move { self.list_all("tools/list", "tools", location).await }
    }

    /// Lists all visible prompts across all pages.
    #[track_caller]
    pub fn prompts(&self) -> impl Future<Output = TestMcpResponse> + '_ {
        let location = Location::caller();
        async move { self.list_all("prompts/list", "prompts", location).await }
    }

    /// Lists all visible resources across all pages.
    #[track_caller]
    pub fn resources(&self) -> impl Future<Output = TestMcpResponse> + '_ {
        let location = Location::caller();
        async move { self.list_all("resources/list", "resources", location).await }
    }

    /// Lists all visible skills across all pages.
    #[track_caller]
    pub fn skills(&self) -> impl Future<Output = TestMcpResponse> + '_ {
        let location = Location::caller();
        async move { self.list_all("skills/list", "skills", location).await }
    }

    /// Reads the `SKILL.md` of the skill at `path`.
    #[track_caller]
    pub fn skill(&self, path: &str) -> impl Future<Output = TestMcpResponse> + '_ {
        self.call("resources/read", json!({ "uri": format!("skill://{path}/SKILL.md") }))
    }

    /// Sends any JSON-RPC method request to the server.
    #[track_caller]
    pub fn call(&self, method: &str, params: Value) -> impl Future<Output = TestMcpResponse> + '_ {
        let location = Location::caller();
        let method = method.to_owned();
        async move { self.send(&method, params, location).await }
    }

    async fn list_all(
        &self,
        method: &str,
        key: &str,
        location: &'static Location<'static>,
    ) -> TestMcpResponse {
        let mut cursor: Option<String> = None;
        let mut items = Vec::new();
        loop {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let mut resp = self.send(method, params, location).await;
            let Ok(value) = &resp.result else {
                return resp;
            };
            if let Some(page) = value.get(key).and_then(Value::as_array) {
                items.extend(page.iter().cloned());
            }
            cursor = value.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
            if cursor.is_none() {
                if let Ok(Value::Object(ref mut map)) = resp.result {
                    map.insert(key.into(), Value::Array(items));
                    map.remove("nextCursor");
                }
                return resp;
            }
        }
    }

    async fn send(&self, method: &str, params: Value, location: &'static Location<'static>) -> TestMcpResponse {
        if let Err(error) = self.app.boot().await {
            panic!("the application failed to boot: {error}\n\nat {location}");
        }
        let (mut parts, ()) = http::Request::new(()).into_parts();
        parts.headers.extend(self.headers.clone());
        parts.extensions.extend(self.extensions.clone());
        let capabilities = self.capabilities.clone();
        let method_owned = method.to_owned();
        let (result, notifications) = self
            .app
            .scope(async move || __test_call::<S>(&method_owned, params, capabilities, parts).await)
            .await;
        TestMcpResponse {
            method: method.to_owned(),
            result,
            notifications,
            location,
        }
    }
}

/// The response and captured notifications from one MCP test call.
#[derive(Debug)]
pub struct TestMcpResponse {
    method: String,
    result: Result<Value, (i32, String)>,
    notifications: Vec<Value>,
    location: &'static Location<'static>,
}

impl TestMcpResponse {
    /// The JSON result, or `None` when the server returned a JSON-RPC error.
    #[must_use]
    pub fn result(&self) -> Option<&Value> {
        self.result.as_ref().ok()
    }

    /// The JSON-RPC notifications emitted during the call.
    #[must_use]
    pub fn notifications(&self) -> &[Value] {
        &self.notifications
    }

    #[track_caller]
    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!("{message}\n\nat {}", self.location);
    }

    #[track_caller]
    fn value(&self) -> &Value {
        match &self.result {
            Ok(value) => value,
            Err((code, msg)) => self.fail(format_args!("`{}` failed with {msg} ({code})", self.method)),
        }
    }

    fn texts(&self) -> Vec<String> {
        let Ok(value) = &self.result else {
            return Vec::new();
        };
        let mut texts = Vec::new();
        for block in value["content"].as_array().into_iter().flatten() {
            texts.extend(block["text"].as_str().map(str::to_owned));
            texts.extend(block["resource"]["text"].as_str().map(str::to_owned));
        }
        for contents in value["contents"].as_array().into_iter().flatten() {
            texts.extend(contents["text"].as_str().map(str::to_owned));
        }
        for message in value["messages"].as_array().into_iter().flatten() {
            texts.extend(message["content"]["text"].as_str().map(str::to_owned));
            texts.extend(message["content"]["resource"]["text"].as_str().map(str::to_owned));
        }
        texts
    }

    fn is_error(&self) -> bool {
        self.result
            .as_ref()
            .map_or(true, |value| value["isError"] == json!(true))
    }

    fn describe(&self) -> String {
        match &self.result {
            Ok(value) => pretty(value),
            Err((code, msg)) => format!("error {msg} ({code})"),
        }
    }

    /// Asserts that the request succeeded and is not a tool error.
    ///
    /// # Panics
    ///
    /// Panics when the response is an error.
    #[track_caller]
    pub fn assert_ok(&self) -> &Self {
        if self.is_error() {
            self.fail(format_args!(
                "expected `{}` to succeed, but it failed: {}",
                self.method,
                self.describe()
            ));
        }
        self
    }

    /// Asserts that the request failed with either a JSON-RPC error or a tool `isError` result.
    ///
    /// # Panics
    ///
    /// Panics when the response succeeded.
    #[track_caller]
    pub fn assert_error(&self) -> &Self {
        if !self.is_error() {
            self.fail(format_args!(
                "expected `{}` to fail, but it succeeded:\n{}",
                self.method,
                self.describe()
            ));
        }
        self
    }

    /// Asserts that any text block in the result contains `text`.
    ///
    /// # Panics
    ///
    /// Panics when `text` is absent.
    #[track_caller]
    pub fn assert_see(&self, text: &str) -> &Self {
        if !self.texts().iter().any(|candidate| candidate.contains(text)) {
            self.fail(format_args!(
                "expected the result to contain `{text}`, but got:\n{}",
                self.describe()
            ));
        }
        self
    }

    /// Asserts that no text block in the result contains `text`.
    ///
    /// # Panics
    ///
    /// Panics when `text` is present.
    #[track_caller]
    pub fn assert_dont_see(&self, text: &str) -> &Self {
        if self.texts().iter().any(|candidate| candidate.contains(text)) {
            self.fail(format_args!(
                "expected the result not to contain `{text}`, but got:\n{}",
                self.describe()
            ));
        }
        self
    }

    /// Asserts that the call failed with messages mentioning every field in `fields`.
    ///
    /// # Panics
    ///
    /// Panics when the call succeeded or any field is missing from the error message.
    #[track_caller]
    pub fn assert_has_errors<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> &Self {
        self.assert_error();
        let message = match &self.result {
            Ok(_) => self.texts().join("\n"),
            Err((_, msg)) => msg.clone(),
        };
        for field in fields {
            let words = field.replace('_', " ");
            if !message.contains(field) && !message.contains(&words) {
                self.fail(format_args!("expected errors to name `{field}`, got:\n{message}"));
            }
        }
        self
    }

    /// Asserts that the server returned JSON-RPC error `code`.
    ///
    /// # Panics
    ///
    /// Panics when the error code does not match.
    #[track_caller]
    pub fn assert_error_code(&self, code: i32) -> &Self {
        match &self.result {
            Err((actual, _)) if *actual == code => self,
            _ => self.fail(format_args!("expected error code {code}, got {}", self.describe())),
        }
    }

    /// Asserts that `structuredContent` contains `expected`.
    ///
    /// # Panics
    ///
    /// Panics when `structuredContent` does not match.
    #[track_caller]
    pub fn assert_structured_json(&self, expected: impl Serialize) -> &Self {
        let expected = serde_json::to_value(expected).expect("expected JSON serializes");
        let actual = &self.value()["structuredContent"];
        if let Some(problem) = difference(actual, &expected, "", Match::Contains) {
            self.fail(format_args!(
                "expected structured content to contain:\n{}\n\nbut {problem}, in:\n{}",
                pretty(&expected),
                pretty(actual),
            ));
        }
        self
    }

    /// Asserts that a notification with `method` was sent.
    ///
    /// # Panics
    ///
    /// Panics when no matching notification was recorded.
    #[track_caller]
    pub fn assert_sent_notification(&self, method: &str) -> &Self {
        if !self.notifications.iter().any(|n| n["method"] == method) {
            self.fail(format_args!(
                "expected a `{method}` notification, but sent:\n{}",
                pretty(&self.notifications)
            ));
        }
        self
    }

    /// Asserts that a `notifications/progress` notification matching `(progress, total, message)` was sent.
    ///
    /// # Panics
    ///
    /// Panics when no matching progress notification was recorded.
    #[track_caller]
    pub fn assert_sent_progress(&self, progress: usize, total: usize, message: &str) -> &Self {
        #[expect(clippy::cast_precision_loss, reason = "MCP progress counters are f64")]
        let (expected_p, expected_t) = (progress as f64, total as f64);
        let sent = self.notifications.iter().any(|n| {
            let p = &n["params"];
            n["method"] == "notifications/progress"
                && p["progress"].as_f64() == Some(expected_p)
                && p["total"].as_f64() == Some(expected_t)
                && p["message"] == message
        });
        if !sent {
            self.fail(format_args!(
                "expected progress {progress}/{total} \"{message}\", but sent:\n{}",
                pretty(&self.notifications)
            ));
        }
        self
    }

    fn listed(&self) -> Vec<String> {
        let value = self.value();
        ["tools", "prompts", "resources", "skills"]
            .iter()
            .flat_map(|key| value[*key].as_array().into_iter().flatten())
            .flat_map(|item| {
                [
                    item["name"].as_str(),
                    item["frontmatter"]["name"].as_str(),
                    item["uri"].as_str(),
                ]
                .into_iter()
                .flatten()
                .map(str::to_owned)
            })
            .collect()
    }

    /// Asserts that a list contains the compiled tool or prompt `item`.
    ///
    /// # Panics
    ///
    /// Panics when `item` is not listed.
    #[track_caller]
    pub fn assert_registered<P: Named>(&self, _item: P) -> &Self {
        self.assert_listed(P::NAME)
    }

    /// Asserts that a list does not contain the compiled tool or prompt `item`.
    ///
    /// # Panics
    ///
    /// Panics when `item` is listed.
    #[track_caller]
    pub fn assert_not_registered<P: Named>(&self, _item: P) -> &Self {
        if self.listed().iter().any(|name| name == P::NAME) {
            self.fail(format_args!("expected `{}` not to be listed, but it is", P::NAME));
        }
        self
    }

    /// Asserts that a list contains an entry with this name or URI.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not listed.
    #[track_caller]
    pub fn assert_listed(&self, name: &str) -> &Self {
        let listed = self.listed();
        if !listed.iter().any(|item| item == name) {
            self.fail(format_args!("expected `{name}` to be listed, got {listed:?}"));
        }
        self
    }

    /// Asserts that a tools list links `tool` to `app`.
    ///
    /// # Panics
    ///
    /// Panics when the tool does not declare `_meta.ui.resourceUri` equal to `A::URI`.
    #[track_caller]
    pub fn assert_renders<T: ToolDefinition, A: AppDefinition>(&self, _tool: T, _app: A) -> &Self {
        let linked = self.value()["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|t| t["name"] == T::NAME))
            .map(|t| t["_meta"]["ui"]["resourceUri"].clone());
        if linked != Some(json!(A::URI)) {
            self.fail(format_args!(
                "expected `{}` to render `{}`, got {linked:?}",
                T::NAME,
                A::URI
            ));
        }
        self
    }

    /// Asserts that a completion returned `values` in order.
    ///
    /// # Panics
    ///
    /// Panics when the returned values differ.
    #[track_caller]
    pub fn assert_completions<'a>(&self, values: impl IntoIterator<Item = &'a str>) -> &Self {
        let expected: Vec<&str> = values.into_iter().collect();
        let actual = &self.value()["completion"]["values"];
        if actual != &json!(expected) {
            self.fail(format_args!("expected completions {expected:?}, got {actual}"));
        }
        self
    }
}

//! End-to-end tests for MCP servers built directly on `rmcp`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::auth::{Authenticatable, RequestGuard};
use laravel::http::{Json, Request as HttpRequest};
use laravel::testing::prelude::*;

#[derive(Debug, Clone)]
struct User {
    id: i64,
    subscribed: bool,
}

impl Authenticatable for User {
    type Id = i64;
    fn auth_id(&self) -> i64 {
        self.id
    }
    fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> {
        None
    }
    fn remember_token(&self) -> Option<&str> {
        None
    }
}

#[derive(Debug, Clone, Default)]
struct ApiTokens;

impl RequestGuard for ApiTokens {
    type User = User;
    async fn user(&self, request: &HttpRequest) -> laravel::Result<Option<Self::User>> {
        if request.bearer_token() == Some("secret-token") {
            Ok(Some(User {
                id: 1,
                subscribed: true,
            }))
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug, Clone)]
struct CurrentTenant(String);

impl<S: Send + Sync> laravel::axum::extract::FromRequestParts<S> for CurrentTenant {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut http::request::Parts, _: &S) -> laravel::Result<Self> {
        let name = parts
            .headers
            .get("x-tenant")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("acme")
            .to_owned();
        Ok(Self(name))
    }
}

#[derive(Debug, Clone, Default)]
struct ResourceProviderCalls(Arc<AtomicUsize>);

#[derive(Debug, Clone)]
struct Station {
    code: String,
    name: String,
}

impl laravel::routing::RouteModel for Station {
    const PARAMETER: &'static str = "station";
    type Key = String;

    async fn find(key: Self::Key) -> laravel::Result<Option<Self>> {
        match key.as_str() {
            "jfk" => Ok(Some(Self {
                code: "jfk".to_owned(),
                name: "Kennedy".to_owned(),
            })),
            _ => Ok(None),
        }
    }

    async fn __find_in_route<'a>(
        param: &'a laravel::routing::__Parameter,
        _parents: &'a [laravel::routing::__Parameter],
    ) -> laravel::Result<Option<Self>> {
        if param.field.as_deref() == Some("code") {
            Self::find(param.value.to_ascii_lowercase()).await
        } else {
            Self::find(param.value.clone()).await
        }
    }
}

mod weather {
    use super::*;
    use laravel::mcp::schemars::JsonSchema;
    use laravel::mcp::{
        self, Blob, CacheScope, Completion, Icon, Messages, Progress, Prompt, Resource, Server, Structured, Tool,
    };
    use serde_json::Value;

    /// This server provides weather information.
    #[mcp::server]
    pub fn server(server: &mut Server) {
        server
            .version("1.0.0")
            .per_page(3)
            .cache("tools/list", 30.seconds(), CacheScope::Public)
            .icon(Icon::new("mcp/server.png").mime_type("image/png"))
            .tool(current_weather)
            .tool(import)
            .tool(import_batch)
            .tool(secret)
            .tool(beta_forecast)
            .tool(link_city)
            .tool(show_dashboard)
            .tool(inspect)
            .tool(usage)
            .tool(rich_response)
            .tool(fail_soft)
            .tool(storage_chart)
            .tool(
                Tool::new("forecast-eu")
                    .description("Forecast for Europe.")
                    .handle(|_: Value| async { "Rain in Europe." }),
            )
            .prompt(describe)
            .prompts_from(dynamic_prompts)
            .resource(city)
            .resource(station_info)
            .resource(guidelines)
            .resource(icon_blob)
            .app(dashboard)
            .app(forecast)
            .resources_from(dynamic_resources)
            .method("custom/ping", |params: Value| async move {
                serde_json::json!({ "pong": true, "echo": params["msg"] })
            });
        server.skill("skills/release-checklist");
    }

    #[derive(Debug, Default, Clone, Copy, serde::Serialize, serde::Deserialize, Enum, JsonSchema)]
    #[schemars(crate = "laravel::mcp::schemars")]
    #[serde(rename_all = "lowercase")]
    pub enum Units {
        #[default]
        Celsius,
        Fahrenheit,
    }

    #[derive(serde::Serialize, JsonSchema)]
    #[schemars(crate = "laravel::mcp::schemars")]
    pub struct Reading {
        pub location: String,
        pub temperature: f64,
    }

    #[mcp::input]
    pub struct BatchImport {
        /// The files to import.
        #[validate(required)]
        pub files: Vec<String>,
    }

    /// Fetches the current weather for a location.
    #[mcp::tool(read_only)]
    pub async fn current_weather(
        /// The location to get the weather for.
        #[validate(max_length(10))]
        location: String,
        units: Option<Units>,
    ) -> laravel::Result<Structured<Reading>> {
        let temperature = match units.unwrap_or_default() {
            Units::Celsius => 22.0,
            Units::Fahrenheit => 72.0,
        };
        Ok(Structured(Reading { location, temperature }))
    }

    /// Imports files with progress updates.
    #[mcp::tool]
    pub async fn import(files: Vec<String>, progress: Progress) -> laravel::Result<String> {
        for (index, file) in files.iter().enumerate() {
            progress
                .report(index + 1, files.len(), format!("Importing {file}..."))
                .await?;
        }
        progress
            .notify("import/finished", serde_json::json!({ "count": files.len() }))
            .await?;
        Ok("Imported.".to_owned())
    }

    /// Imports a validated batch struct.
    #[mcp::tool(destructive, idempotent)]
    pub async fn import_batch(Valid(input): Valid<BatchImport>) -> String {
        format!("Batch of {}", input.files.len())
    }

    /// Only for admins.
    #[mcp::tool(when = never)]
    pub async fn secret() -> &'static str {
        "secret"
    }

    async fn never() -> bool {
        false
    }

    /// Beta forecast for the beta tenant.
    #[mcp::tool(when = is_beta)]
    pub async fn beta_forecast(location: String) -> String {
        format!("Beta forecast for {location}")
    }

    async fn is_beta(tenant: CurrentTenant) -> bool {
        tenant.0 == "beta"
    }

    /// Returns text, image, audio, embedded resource, metadata, and structured output.
    #[mcp::tool]
    pub async fn rich_response() -> Vec<mcp::Response> {
        vec![
            mcp::Response::text("Summary")
                .meta(serde_json::json!({ "source": "sensor" }))
                .result_meta(serde_json::json!({ "trace": "t-1" }))
                .structured(serde_json::json!({ "ok": true })),
            mcp::Response::image([0x89, 0x50, 0x4E, 0x47], "image/png"),
            mcp::Response::audio([1, 2, 3], "audio/wav"),
            mcp::Response::embedded("weather://note", "text/plain", "Clear skies"),
        ]
    }

    /// Returns a soft tool error.
    #[mcp::tool]
    pub async fn fail_soft() -> mcp::Response {
        mcp::Response::error("Weather radar offline.")
    }

    /// Loads an image from storage.
    #[mcp::tool]
    pub async fn storage_chart() -> laravel::Result<mcp::Response> {
        let disk = laravel::storage::disk("local")?;
        disk.put("charts/radar.png", &[0x89u8, 0x50, 0x4E, 0x47]).await?;
        mcp::Response::from_storage("local", "charts/radar.png").await
    }

    /// Inspects MCP request metadata and client capabilities.
    #[mcp::tool]
    pub async fn inspect(request: mcp::Request) -> String {
        format!("sampling={}", request.client_supports("sampling.tools"))
    }

    /// Uses a custom extractor marked with `#[extract]`.
    #[mcp::tool]
    pub async fn usage(#[extract] tenant: CurrentTenant, month: u8) -> String {
        format!("{}:{month}", tenant.0)
    }

    /// Explains the weather in a tone.
    #[mcp::prompt]
    pub async fn describe(
        /// The tone to use.
        tone: String,
        #[complete(languages)] language: Option<String>,
        units: Option<Units>,
    ) -> Messages {
        let _ = (language, units);
        Messages::new()
            .assistant(format!("Use a {tone} tone."))
            .user("What's the weather?")
    }

    async fn languages(value: String) -> Completion {
        Completion::matching(["french", "german", "finnish"], &value)
    }

    async fn dynamic_prompts() -> Vec<Prompt> {
        vec![
            Prompt::new("briefing")
                .description("Morning briefing.")
                .argument("region", "Target region.", true)
                .complete("region", |value: String| async move {
                    Completion::matching(["north", "nordic", "south"], &value)
                })
                .handle(|args: serde_json::Map<String, Value>| async move {
                    let region = args.get("region").and_then(Value::as_str).unwrap_or("all");
                    Messages::new().user(format!("Briefing for {region}."))
                }),
        ]
    }

    /// One city.
    #[mcp::resource("weather://cities/{city}")]
    pub async fn city(city: String, request: mcp::Request) -> Json<Value> {
        Json(serde_json::json!({ "city": city, "uri": request.uri() }))
    }

    /// A station bound by `RouteModel` with a custom field.
    #[mcp::resource("weather://stations/{station:code}")]
    pub async fn station_info(station: Station) -> String {
        format!("{}: {}", station.code, station.name)
    }

    /// The house rules.
    #[mcp::resource("weather://guidelines", mime_type = "text/markdown", audience = [User], priority = 0.9)]
    pub async fn guidelines() -> &'static str {
        "# Be accurate"
    }

    /// A binary icon blob.
    #[mcp::resource("weather://icon.bin", mime_type = "application/octet-stream")]
    pub async fn icon_blob() -> Blob {
        Blob::new(vec![1, 2, 3])
    }

    async fn dynamic_resources(calls: Inject<ResourceProviderCalls>) -> Vec<Resource> {
        calls.0.fetch_add(1, Ordering::SeqCst);
        vec![
            Resource::new("weather://alerts/{region}")
                .description("Live alerts.")
                .handle(|uri: String| async move { format!("Alert for {uri}") }),
        ]
    }

    /// Links a city.
    #[mcp::tool]
    pub async fn link_city(name: String) -> mcp::Response {
        mcp::Response::resource_link(city, name)
    }

    /// The dashboard.
    #[mcp::app("ui://weather/dashboard", libraries = [Tailwind])]
    pub async fn dashboard() -> laravel::view::Html {
        laravel::view::Html::raw("<button>Refresh</button>")
    }

    /// A page rendered from a view.
    #[mcp::app("ui://weather/forecast", libraries = [Alpine])]
    pub async fn forecast() -> laravel::view::View {
        laravel::view("mcp.forecast", laravel::view::data! { title => "Forecast" })
    }

    /// Shows the dashboard.
    #[mcp::tool(renders = dashboard, visible_to = [App])]
    pub async fn show_dashboard() -> &'static str {
        "Loaded."
    }
}

mod premium {
    use super::*;
    use laravel::auth::{Auth, Authenticated};
    use laravel::mcp::{self, Server, Tool};
    use serde_json::Value;

    /// Premium weather tools gated by authentication.
    #[mcp::server]
    pub fn server(server: &mut Server) {
        server
            .name("Premium Weather")
            .tool(historical_weather)
            .tools_from(user_reports);
    }

    /// Historical weather for subscribed users.
    #[mcp::tool(when = subscribed)]
    pub async fn historical_weather(location: String) -> String {
        format!("History for {location}")
    }

    async fn subscribed(auth: Auth<User>) -> laravel::Result<bool> {
        Ok(auth.user().await?.is_some_and(|u| u.subscribed))
    }

    async fn user_reports(Authenticated(user): Authenticated<User>) -> Vec<Tool> {
        vec![
            Tool::new(format!("report-{}", user.id))
                .description("Personal weather report.")
                .handle(move |_: Value| async move { format!("Report for user {}", user.id) }),
        ]
    }
}

mod broken {
    use laravel::mcp::{self, Server, Tool};
    use serde_json::Value;

    #[mcp::app("ui://broken/missing")]
    pub async fn unregistered_app() -> &'static str {
        "<p>missing</p>"
    }

    #[mcp::tool(renders = unregistered_app)]
    pub async fn broken_render() -> &'static str {
        "ok"
    }

    #[mcp::server]
    pub fn duplicate_tool(server: &mut Server) {
        server
            .tool(Tool::new("dup").handle(|_: Value| async { "a" }))
            .tool(Tool::new("dup").handle(|_: Value| async { "b" }));
    }

    #[mcp::server]
    pub fn missing_app(server: &mut Server) {
        server.tool(broken_render);
    }

    #[mcp::server]
    pub fn missing_skill(server: &mut Server) {
        server.skill("skills/does-not-exist");
    }

    #[mcp::server]
    pub fn missing_handler(server: &mut Server) {
        server.tool(Tool::new("unfinished"));
    }

    #[mcp::server]
    pub fn empty_name(server: &mut Server) {
        server.tool(Tool::new("").handle(|_: Value| async { "x" }));
    }
}

/// A standalone tool not attached to any server, proving multi-app binaries stay isolated.
#[laravel::mcp::tool]
pub async fn shared_standalone_tool() -> &'static str {
    "standalone"
}

fn base_path() -> &'static std::path::Path {
    static BASE: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| {
        let base = tempfile::tempdir().unwrap();
        let skill = base.path().join("resources/skills/release-checklist");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: release-checklist\ndescription: Prepare a release.\n---\n\n# Release Checklist\n",
        )
        .unwrap();
        let views = base.path().join("resources/views/mcp");
        std::fs::create_dir_all(&views).unwrap();
        std::fs::write(
            views.join("forecast.html"),
            r#"{% extends "laravel::mcp.app" %}{% block body %}<p id="forecast">Sunny</p>{% endblock %}"#,
        )
        .unwrap();
        base
    });
    BASE.path()
}

fn create() -> Application {
    Application::configure()
        .for_testing(base_path())
        .with_services(|services| {
            services.instance(ApiTokens);
            services.instance(ResourceProviderCalls::default());
        })
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/weather", weather::server);
                servers
                    .web("/mcp/protected", premium::server)
                    .middleware(laravel::auth::Authenticate::via::<ApiTokens>());
                servers.local("weather", weather::server);
            });
        })
        .create()
}

#[laravel::test(app = create)]
async fn tools_validate_plain_and_struct_inputs(app: Application) {
    let server = app.mcp(weather::server);
    server
        .tool(
            weather::current_weather,
            json!({ "location": "NYC", "units": "fahrenheit" }),
        )
        .await
        .assert_ok()
        .assert_structured_json(json!({ "location": "NYC", "temperature": 72.0 }));
    server
        .tool(weather::current_weather, json!({}))
        .await
        .assert_has_errors(["location"]);
    server
        .tool(weather::current_weather, json!({ "location": "Much too long a name" }))
        .await
        .assert_has_errors(["location"]);

    server
        .tool(weather::import_batch, json!({ "files": ["a.csv", "b.csv"] }))
        .await
        .assert_ok()
        .assert_see("Batch of 2");
    server
        .tool(weather::import_batch, json!({}))
        .await
        .assert_has_errors(["files"]);

    server
        .tool(weather::usage, json!({ "month": 7 }))
        .await
        .assert_ok()
        .assert_see("acme:7");
}

#[laravel::test(app = create)]
async fn tools_return_rich_content_errors_and_storage_assets(app: Application) {
    let server = app.mcp(weather::server);

    let rich = server.tool(weather::rich_response, json!({})).await;
    rich.assert_ok()
        .assert_see("Summary")
        .assert_structured_json(json!({ "ok": true }));
    let result = rich.result().unwrap();
    assert_eq!(result["_meta"]["trace"], "t-1");
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 4);
    assert_eq!(content[0]["_meta"]["source"], "sensor");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    assert_eq!(content[2]["type"], "audio");
    assert_eq!(content[2]["mimeType"], "audio/wav");
    assert_eq!(content[3]["type"], "resource");
    assert_eq!(content[3]["resource"]["uri"], "weather://note");

    server
        .tool(weather::fail_soft, json!({}))
        .await
        .assert_error()
        .assert_see("Weather radar offline.");

    let chart = server.tool(weather::storage_chart, json!({})).await;
    chart.assert_ok();
    assert_eq!(chart.result().unwrap()["content"][0]["type"], "image");
    assert_eq!(chart.result().unwrap()["content"][0]["mimeType"], "image/png");
}

#[laravel::test(app = create)]
async fn tools_list_paginates_caches_and_gates_conditionally(app: Application) {
    let server = app.mcp(weather::server);

    // Explicit first page respects `per_page(3)` and cache hints.
    let first_page = server.call("tools/list", json!({})).await;
    first_page.assert_ok();
    let result = first_page.result().unwrap();
    assert_eq!(result["tools"].as_array().unwrap().len(), 3);
    assert!(result["nextCursor"].as_str().is_some());
    assert_eq!(result["ttlMs"], 30_000);
    assert_eq!(result["cacheScope"], "public");

    // `server.tools()` aggregates all pages so tools past page 1 are found.
    let tools = server.tools().await;
    tools
        .assert_registered(weather::current_weather)
        .assert_not_registered(weather::secret)
        .assert_not_registered(weather::beta_forecast)
        .assert_listed("forecast-eu")
        .assert_renders(weather::show_dashboard, weather::dashboard);

    let listed = tools.result().unwrap()["tools"].as_array().unwrap();
    let current = listed.iter().find(|t| t["name"] == "current-weather").unwrap();
    assert_eq!(current["description"], "Fetches the current weather for a location.");
    assert_eq!(current["annotations"]["readOnlyHint"], true);
    assert_eq!(current["inputSchema"]["required"], json!(["location"]));
    assert!(current["outputSchema"]["properties"]["temperature"].is_object());

    // Header-based conditional tool unlocks for beta tenant.
    app.mcp(weather::server)
        .header("x-tenant", "beta")
        .tools()
        .await
        .assert_registered(weather::beta_forecast);

    // Auth-gated conditional and dynamic tools on `premium::server`.
    let free = User {
        id: 2,
        subscribed: false,
    };
    let subscribed = User {
        id: 7,
        subscribed: true,
    };
    app.mcp(premium::server)
        .acting_as(&free)
        .tools()
        .await
        .assert_not_registered(premium::historical_weather)
        .assert_listed("report-2");
    app.mcp(premium::server)
        .acting_as(&subscribed)
        .tools()
        .await
        .assert_registered(premium::historical_weather)
        .assert_listed("report-7");
    app.mcp(premium::server)
        .acting_as(&subscribed)
        .tool_named("report-7", json!({}))
        .await
        .assert_ok()
        .assert_see("Report for user 7");

    server.tool_named("secret", json!({})).await.assert_error_code(-32602);
    server
        .tool_named("forecast-eu", json!({}))
        .await
        .assert_ok()
        .assert_see("Rain in Europe.");
}

#[laravel::test(app = create)]
async fn progress_notifications_and_capabilities_work(app: Application) {
    app.mcp(weather::server)
        .tool(weather::import, json!({ "files": ["a", "b"] }))
        .await
        .assert_ok()
        .assert_sent_progress(1, 2, "Importing a...")
        .assert_sent_progress(2, 2, "Importing b...")
        .assert_sent_notification("import/finished");

    app.mcp(weather::server)
        .with_client_capabilities(json!({ "sampling": { "tools": {} } }))
        .tool(weather::inspect, json!({}))
        .await
        .assert_ok()
        .assert_see("sampling=true");
}

#[laravel::test(app = create)]
async fn prompts_resources_templates_and_completions_work(app: Application) {
    let server = app.mcp(weather::server);

    server
        .prompt(weather::describe, json!({ "tone": "casual" }))
        .await
        .assert_ok()
        .assert_see("Use a casual tone.");
    server
        .prompt(weather::describe, json!({}))
        .await
        .assert_error_code(-32602);

    // Dynamic prompt + dynamic completion.
    server.prompts().await.assert_listed("briefing");
    server
        .prompt_named("briefing", json!({ "region": "nordic" }))
        .await
        .assert_ok()
        .assert_see("Briefing for nordic.");
    server
        .call(
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": "briefing" },
                "argument": { "name": "region", "value": "nor" }
            }),
        )
        .await
        .assert_ok()
        .assert_completions(["north", "nordic"]);

    server
        .completion(weather::describe, "language", "f")
        .await
        .assert_completions(["french", "finnish"]);
    server
        .completion(weather::describe, "units", "fa")
        .await
        .assert_completions(["fahrenheit"]);

    server
        .resource(weather::city, "paris")
        .await
        .assert_ok()
        .assert_see("paris")
        .assert_see("weather://cities/paris");
    server
        .resource(weather::station_info, "JFK")
        .await
        .assert_ok()
        .assert_see("jfk: Kennedy");
    server
        .read("weather://stations/unknown")
        .await
        .assert_error_code(-32602);
    server.read("weather://guidelines").await.assert_see("# Be accurate");
    server.read("weather://nothing").await.assert_error_code(-32602);

    let link = server.tool(weather::link_city, json!({ "name": "rome" })).await;
    assert_eq!(link.result().unwrap()["content"][0]["uri"], "weather://cities/rome");

    let templates = server.call("resources/templates/list", json!({})).await;
    let uris: Vec<&str> = templates.result().unwrap()["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["uriTemplate"].as_str())
        .collect();
    assert!(uris.contains(&"weather://cities/{city}"), "{uris:?}");
    assert!(uris.contains(&"weather://stations/{station}"), "{uris:?}");

    // Dynamic resource provider runs exactly once on a template read.
    let calls = app.resolve::<ResourceProviderCalls>().await;
    let before = calls.0.load(Ordering::SeqCst);
    server
        .read("weather://alerts/eu")
        .await
        .assert_ok()
        .assert_see("Alert for weather://alerts/eu");
    assert_eq!(calls.0.load(Ordering::SeqCst) - before, 1);
}

#[laravel::test(app = create)]
async fn apps_skills_and_custom_methods_work(app: Application) {
    let server = app.mcp(weather::server);

    let page = server.resource(weather::dashboard, ()).await;
    page.assert_see("Refresh");
    let contents = &page.result().unwrap()["contents"][0];
    assert_eq!(contents["mimeType"], "text/html;profile=mcp-app");
    assert_eq!(
        contents["_meta"]["ui"]["csp"]["resourceDomains"],
        json!(["https://cdn.tailwindcss.com"])
    );

    let page = server.resource(weather::forecast, ()).await;
    page.assert_ok()
        .assert_see("<p id=\"forecast\">Sunny</p>")
        .assert_see("<title>Forecast</title>")
        .assert_see("createMcpApp")
        .assert_see("alpinejs@3");

    server.skills().await.assert_listed("release-checklist");
    server
        .skill("release-checklist")
        .await
        .assert_see("# Release Checklist");

    // Custom JSON-RPC methods must not be mutated with `resultType`.
    let custom = server.call("custom/ping", json!({ "msg": "hi" })).await;
    custom.assert_ok();
    assert_eq!(custom.result().unwrap(), &json!({ "pong": true, "echo": "hi" }));
}

#[laravel::test(app = create)]
async fn http_transport_auth_and_commands_work(app: Application) {
    let response = app
        .post("/mcp/weather")
        .json(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
        }))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .await;
    response.assert_ok();
    let body = response.text();
    assert!(body.contains("\"name\":\"Weather\""), "{body}");
    assert!(body.contains("This server provides weather information."), "{body}");

    let response = app
        .post("/mcp/weather")
        .json(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "current-weather", "arguments": { "location": "Oslo" } }
        }))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .await;
    response.assert_ok();
    let message: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
    assert_eq!(message["result"]["structuredContent"]["location"], "Oslo");

    // GET and DELETE reach rmcp's StreamableHttpService rather than 404.
    let get = app.get("/mcp/weather").await;
    assert_ne!(get.status(), 404);
    let delete = app.delete("/mcp/weather").await;
    assert_ne!(delete.status(), 404);

    // Protected server returns 401 with Bearer challenge when unauthenticated.
    let unauthorized = app
        .post("/mcp/protected")
        .json(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} }))
        .header("accept", "application/json, text/event-stream")
        .await;
    unauthorized.assert_unauthorized();
    unauthorized.assert_header("www-authenticate", "Bearer realm=\"mcp\"");

    // Protected server authenticates Bearer tokens and runs `Auth<User>` / `Authenticated<User>`.
    let authorized = app
        .post("/mcp/protected")
        .json(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {} }))
        .header("authorization", "Bearer secret-token")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .await;
    authorized.assert_ok();
    let body = authorized.text();
    assert!(body.contains("historical-weather"), "{body}");
    assert!(body.contains("report-1"), "{body}");

    // Tool-only server advertises only `tools`, omitting `prompts` and `resources`.
    let init = app
        .post("/mcp/protected")
        .json(json!({
            "jsonrpc": "2.0", "id": 5, "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
        }))
        .header("authorization", "Bearer secret-token")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .await;
    init.assert_ok();
    let init_json: serde_json::Value = serde_json::from_str(&init.text()).unwrap();
    assert!(init_json["result"]["capabilities"]["tools"].is_object());
    assert!(init_json["result"]["capabilities"].get("prompts").is_none());
    assert!(init_json["result"]["capabilities"].get("resources").is_none());

    // `mcp:list` renders the registered servers and primitives.
    let list = app.command("mcp:list").await;
    list.assert_successful();
    assert!(
        list.output().contains("Weather (POST /mcp/weather)"),
        "{}",
        list.output()
    );
    assert!(
        list.output().contains("Premium Weather (POST /mcp/protected)"),
        "{}",
        list.output()
    );
    assert!(list.output().contains("current-weather"), "{}", list.output());
}

#[test]
fn startup_catches_invalid_servers() {
    let err = Application::configure()
        .for_testing(base_path())
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/dup", broken::duplicate_tool);
            });
        })
        .try_create()
        .unwrap_err()
        .to_string();
    assert!(err.contains("2 of the tool `dup`"), "{err}");

    let err = Application::configure()
        .for_testing(base_path())
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/app", broken::missing_app);
            });
        })
        .try_create()
        .unwrap_err()
        .to_string();
    assert!(err.contains("ui://broken/missing"), "{err}");

    let err = Application::configure()
        .for_testing(base_path())
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/skill", broken::missing_skill);
            });
        })
        .try_create()
        .unwrap_err()
        .to_string();
    assert!(err.contains("does-not-exist"), "{err}");

    let err = Application::configure()
        .for_testing(base_path())
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/handler", broken::missing_handler);
            });
        })
        .try_create()
        .unwrap_err()
        .to_string();
    assert!(err.contains("has no handler"), "{err}");

    let err = Application::configure()
        .for_testing(base_path())
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/empty", broken::empty_name);
            });
        })
        .try_create()
        .unwrap_err()
        .to_string();
    assert!(err.contains("empty name"), "{err}");
}

#[tokio::test]
async fn allowed_origins_normalizes_portless_origins() {
    let app = Application::configure()
        .for_testing(base_path())
        .with_config(|config, _| {
            config.mcp.allowed_origins.push("https://claude.ai".to_owned());
        })
        .with_routing(|routing, _| {
            routing.mcp(|servers| {
                servers.web("/mcp/weather", weather::server);
            });
        })
        .create();
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
    });
    app.post("/mcp/weather")
        .json(init.clone())
        .header("origin", "https://claude.ai")
        .header("accept", "application/json, text/event-stream")
        .await
        .assert_ok();
    app.post("/mcp/weather")
        .json(init.clone())
        .header("origin", "https://claude.ai:8443")
        .header("accept", "application/json, text/event-stream")
        .await
        .assert_forbidden();
    app.post("/mcp/weather")
        .json(init)
        .header("origin", "https://evil.example.com")
        .header("accept", "application/json, text/event-stream")
        .await
        .assert_forbidden();
}

#[tokio::test]
async fn unrelated_applications_boot_cleanly_with_standalone_mcp_primitives() {
    let other = Application::configure().for_testing(base_path()).create();
    other
        .boot()
        .await
        .expect("standalone MCP primitives must not block unrelated apps");
}

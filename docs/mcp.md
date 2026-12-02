# MCP

Laravel serves [Model Context Protocol](https://modelcontextprotocol.io) servers over Streamable HTTP and stdio, built directly on the official Rust SDK, `rmcp`.

## Installation

Enable the `mcp` feature:

```toml
laravel-rust = { version = "0.1", features = ["mcp"] }
```

## Defining servers

Define a server with `#[mcp::server]` and register its tools, prompts, resources, apps, and skills explicitly on `&mut Server`. Doc comments become the descriptions models read.

```rust
use laravel::mcp::{self, CacheScope, Icon, Server};
use laravel::time::ToSpan;

/// This server provides weather information and forecasts.
#[mcp::server]
pub fn server(server: &mut Server) {
    server
        .name("Weather Server")
        .version("1.0.0")
        .per_page(15)
        .cache("tools/list", 30.seconds(), CacheScope::Public)
        .icon(Icon::new("mcp/server.png"))
        .tool(current_weather)
        .prompt(describe_weather)
        .resource(guidelines)
        .resource(city)
        .app(dashboard)
        .method("custom/ping", ping);
}
```

The server function may also take `&Config`. Its name defaults to its module's name in words, and its version defaults to the crate's version.

## Registering servers

Expose servers in `src/routes/mcp.rs`:

```rust
use laravel::auth::Authenticate;
use laravel::mcp::Servers;

use crate::mcp::weather;

pub fn routes(servers: &mut Servers) {
    servers
        .web("/mcp/weather", weather::server)
        .middleware(Authenticate::via::<ApiTokens>());
    servers.local("weather", weather::server); // laravel mcp:start weather
}
```

```rust
// src/app.rs
.with_routing(|routing, _| {
    routing.web(routes::web::routes).mcp(routes::mcp::routes);
})
```

`servers.web` mounts `rmcp`'s stateless `StreamableHttpService` (returning JSON and upgrading to SSE when progress/notifications are emitted). Configure additional allowed browser origins or hosts with `MCP_ALLOWED_ORIGINS` and `MCP_ALLOWED_HOSTS` (comma-separated, or `*`; outside `local`/`testing`, also add custom hosts to `middleware.trust_hosts(..)`).

## Tools, prompts, resources, apps, and skills

- **`#[mcp::tool]`**: plain parameters become JSON Schema input (validated with `#[validate(..)]`), or accept a single `Valid<T>` of an `#[mcp::input]` struct. Recognizes `Inject<T>`, `Section<T>`, `Auth<U>`, `Authenticated<U>`, `Progress`, and `mcp::Request` (plus `Option<...>` of them); mark custom extractors with `#[extract]`. Return `String`, `&'static str`, `Structured<T>`, `mcp::Response`, `Vec<mcp::Response>`, or `laravel::Result<T>`.
- **Conditional & dynamic primitives**: gate with `when = condition` or supply per-request items via `server.tools_from(..)`, `prompts_from(..)`, and `resources_from(..)`.
- **`#[mcp::prompt]`**: returns `Messages` or text; supports `#[complete(fn)]` and automatic completion for enum arguments.
- **`#[mcp::resource("scheme://.../{var}")]`**: matches URI templates (including `{model:field}` `RouteModel` bindings) and returns `String`, `Json<T>`, `Blob`, or `mcp::Response`.
- **`#[mcp::app("ui://...")]`**: returns `View` (extending `laravel::mcp.app`) or `Html`, linked from tools via `#[mcp::tool(renders = dashboard, visible_to = [App])]`.
- **Skills**: register directories relative to `resources/` via `server.skills("skills/weather")` or `server.skill("skills/release-checklist").when(condition)`.

## Commands & testing

```shell
laravel mcp:list
laravel mcp:start weather
laravel mcp:inspector weather
```

Tests drive `rmcp`'s `ServerHandler` in memory via `OneshotTransport`:

```rust
#[laravel::test]
async fn reports_the_weather(app: Application) {
    let server = app.mcp(weather::server).acting_as(&user);

    server
        .tool(weather::current_weather, json!({ "location": "NYC" }))
        .await
        .assert_ok()
        .assert_structured_json(json!({ "location": "NYC", "temperature": 22.0 }));
}
```

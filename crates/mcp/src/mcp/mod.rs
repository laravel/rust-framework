//! Model Context Protocol servers, built on `rmcp`.

mod app;
mod commands;
mod extract;
mod primitives;
mod request;
mod response;
mod server;
mod skills;

pub use laravel_rust_mcp_macros::{app, input, prompt, resource, server, tool};
pub use rmcp::model::{CacheScope, Role};
pub use rmcp::schemars;

pub use self::app::{AppMeta, Library, Permission, Visibility};
#[doc(hidden)]
pub use self::commands::register as __register_commands;
#[doc(hidden)]
pub use self::extract::{__Bind, __BindModel, __BindValue, __extract, __input, __valid};
pub use self::extract::{Completes, Extracts, IntoOutcome};
#[doc(hidden)]
pub use self::primitives::{__empty_schema, __input_schema, expand_template as __expand_uri};
pub use self::primitives::{
    AppDefinition, Named, Prompt, PromptDefinition, Resource, ResourceDefinition, Tool, ToolDefinition,
};
pub use self::request::{Completion, Progress, Request};
#[doc(hidden)]
pub use self::response::__Read;
pub use self::response::{Blob, IntoContents, IntoMessages, IntoToolResult, Messages, Response, Structured};
#[doc(hidden)]
pub use self::server::{__check, __registry, __test_call};
pub use self::server::{Icon, McpRoutes, McpServer, Server, Servers, SkillEntry};

//! Model Context Protocol servers, built on `rmcp`.
//!
//! Define a server with `#[mcp::server]` and register its tools, prompts, resources, apps, and
//! skills on [`Server`]. Expose servers in `src/routes/mcp.rs` through [`McpRoutes::mcp`].
//!
//! This module requires the `mcp` feature.

#[doc(inline)]
pub use laravel_mcp::mcp::*;

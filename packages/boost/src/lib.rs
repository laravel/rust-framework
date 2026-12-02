//! Local AI development context and diagnostics for Laravel for Rust applications.
//!
//! Register [`BoostServiceProvider`] in an application's provider list. The provider adds
//! `boost:install` and `boost:update` console commands and a native local MCP server named
//! `boost`. Boost refuses to expose diagnostics
//! outside the `local` and `testing` environments.

mod commands;
mod diagnostics;
mod install;
mod logs;
mod server;

pub use diagnostics::Diagnostics;
pub use server::server as boost_server;

use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::mcp::McpRoutes as _;

/// Registers Laravel Boost's development-only console commands.
#[derive(Debug)]
pub struct BoostServiceProvider;

impl ServiceProvider for BoostServiceProvider {
    fn register(&self, app: &mut Registrar) {
        commands::register(app.commands());
        app.routing().mcp(|servers| {
            servers.local("boost", server::server);
        });
    }
}

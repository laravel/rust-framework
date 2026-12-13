//! The `console` configuration section.

use super::Section;

/// Which of the framework's commands may run.
///
/// ```
/// use laravel::Application;
///
/// Application::configure().with_config(|config, _| {
///     config.console.prohibit_destructive_commands = config.app.env.is_production();
/// });
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
#[non_exhaustive]
pub struct Console {
    /// Whether to stop `migrate:fresh` and `migrate:rollback` from running, even with `--force`. No
    /// environment variable sets it.
    pub prohibit_destructive_commands: bool,
}

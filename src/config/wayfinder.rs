//! The `wayfinder` configuration section.

use super::Env;

/// Route actions for the frontend, from `wayfinder:generate`.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `generate_on_serve` | `WAYFINDER_GENERATE_ON_SERVE` | `false` |
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wayfinder {
    /// Whether `serve` writes the route actions to `resources/js` when it
    /// starts in debug mode, so they match the routes being served. The
    /// skeleton turns it on.
    pub generate_on_serve: bool,
}

impl Wayfinder {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            generate_on_serve: env
                .get("WAYFINDER_GENERATE_ON_SERVE")
                .unwrap_or(Self::default().generate_on_serve),
        }
    }
}

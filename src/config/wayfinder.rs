//! The `wayfinder` configuration section.

use super::Env;

/// Route actions and page types for the frontend, from `wayfinder:generate`.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `generate` | `WAYFINDER_GENERATE` | `false` |
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wayfinder {
    /// Whether Wayfinder keeps `resources/js` up to date in debug mode:
    /// `serve` writes the route actions as it starts, and rendering a page
    /// learns the types of its props. The skeleton turns it on.
    pub generate: bool,
}

impl Wayfinder {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            generate: env.get("WAYFINDER_GENERATE").unwrap_or(Self::default().generate),
        }
    }
}

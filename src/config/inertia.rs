//! The `inertia` configuration section.

use super::Env;

/// Inertia.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `ssr` | `INERTIA_SSR` | `false` |
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inertia {
    /// Whether pages are server-side rendered: through Vite while its dev
    /// server runs, otherwise through `bootstrap/ssr/app.js`.
    pub ssr: bool,
}

impl Inertia {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            ssr: env.get("INERTIA_SSR").unwrap_or_else(|| Self::default().ssr),
        }
    }
}

//! The `inertia` configuration section.

use super::Section;

/// Inertia, read from the environment by [`Inertia::from_env`].
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Inertia {
    /// Whether pages are server-side rendered: through Vite while its dev
    /// server runs, otherwise through `bootstrap/ssr/app.js`.
    #[env("INERTIA_SSR", default = false)]
    pub ssr: bool,
}

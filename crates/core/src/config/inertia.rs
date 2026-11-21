//! The `inertia` configuration section.

use super::Section;

/// Inertia, read from the environment by [`Inertia::from_env`]. Needs the `inertia` feature.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Inertia {
    /// Whether pages are server-side rendered, through Vite while its dev
    /// server runs, or else through `bootstrap/ssr/app.js`.
    #[env("INERTIA_SSR", default = false)]
    pub ssr: bool,
}

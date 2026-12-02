//! The `inertia` configuration section.

use super::Section;

/// Inertia server-side rendering.
///
/// [`Inertia::from_env`] reads the section from the environment. Needs the `inertia` feature.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Inertia {
    /// Whether pages are rendered on the server. While the Vite dev server runs, Vite renders
    /// them. Otherwise, `bootstrap/ssr/app.js` renders them.
    #[env("INERTIA_SSR", default = false)]
    pub ssr: bool,
    /// The URL of the production SSR server, such as when another application on the same
    /// machine already listens on the default port.
    #[env("INERTIA_SSR_URL", default = "http://127.0.0.1:13714")]
    pub ssr_url: String,
}

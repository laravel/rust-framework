//! The `inertia` configuration section.

use std::str::FromStr;

use super::{Section, UnknownValue};
use crate::time::ExactDuration;

/// Inertia server-side rendering and DevTools.
///
/// [`Inertia::from_env`] reads the section from the environment. Needs the `inertia` feature.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Inertia {
    /// Whether pages are rendered on the server. While the Vite dev server runs, Vite renders
    /// them. Otherwise, `bootstrap/ssr/app.js` renders them, with the
    /// [`ssr_engine`](Self::ssr_engine).
    #[env("INERTIA_SSR", default = false)]
    pub ssr: bool,
    /// What runs `bootstrap/ssr/app.js`. The default is the Node SSR server.
    #[env("INERTIA_SSR_ENGINE", default = SsrEngine::Http)]
    pub ssr_engine: SsrEngine,
    /// How many pages the `v8` engine renders at once, each in its own V8 isolate. `0` starts one
    /// isolate per CPU.
    #[env("INERTIA_SSR_WORKERS", default = 1)]
    pub ssr_workers: usize,
    /// How long the `v8` engine may take to render a page, counting the wait for a free isolate.
    /// A page that takes longer renders on the client.
    #[env("INERTIA_SSR_TIMEOUT", seconds, default = 5)]
    pub ssr_timeout: ExactDuration,
    /// How much memory each isolate of the `v8` engine may use for JavaScript, in megabytes. A
    /// render that needs more is stopped and renders on the client, and its isolate is replaced.
    #[env("INERTIA_SSR_HEAP_LIMIT", default = 128)]
    pub ssr_heap_limit: usize,
    /// Whether to record Inertia requests for DevTools in the local environment on loopback.
    #[env("INERTIA_DEVTOOLS_ENABLED", default = false)]
    pub devtools: bool,
}

/// What renders pages on the server while the Vite dev server isn't running.
///
/// ```
/// use laravel::config::inertia::SsrEngine;
///
/// assert_eq!("HTTP".parse::<SsrEngine>()?, SsrEngine::Http);
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SsrEngine {
    /// Sends each page to the Node SSR server that `node bootstrap/ssr/app.js` starts.
    #[default]
    Http,
    /// Renders each page with V8 inside the application, so no Node process runs. Needs the
    /// `inertia-v8` feature. Without it, `v8` isn't a valid value, and the application refuses to
    /// start.
    #[cfg(feature = "inertia-v8")]
    V8,
}

impl FromStr for SsrEngine {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "http" => Ok(Self::Http),
            #[cfg(feature = "inertia-v8")]
            "v8" => Ok(Self::V8),
            _ => Err(UnknownValue::new(value, ENGINES)),
        }
    }
}

#[cfg(feature = "inertia-v8")]
const ENGINES: &str = "http, v8";
#[cfg(not(feature = "inertia-v8"))]
const ENGINES: &str = "http (v8 needs the `inertia-v8` feature)";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;
    use crate::time::ToSpan;

    #[test]
    fn the_engine_settings_have_defaults() {
        let env = Env::default();
        let inertia = Inertia::from_env(&env);

        assert_eq!(inertia.ssr_engine, SsrEngine::Http);
        assert_eq!(inertia.ssr_workers, 1);
        assert_eq!(inertia.ssr_timeout, 5.seconds());
        assert_eq!(inertia.ssr_heap_limit, 128);
        assert!(env.validate().is_ok());
    }

    #[test]
    fn the_engine_settings_are_read_from_the_environment() {
        let env = Env::from_iter([
            ("INERTIA_SSR_ENGINE", "HTTP"),
            ("INERTIA_SSR_WORKERS", "2"),
            ("INERTIA_SSR_TIMEOUT", "1"),
            ("INERTIA_SSR_HEAP_LIMIT", "64"),
        ]);
        let inertia = Inertia::from_env(&env);

        assert_eq!(inertia.ssr_engine, SsrEngine::Http);
        assert_eq!(inertia.ssr_workers, 2);
        assert_eq!(inertia.ssr_timeout, 1.seconds());
        assert_eq!(inertia.ssr_heap_limit, 64);
        assert!(env.validate().is_ok());
    }

    #[cfg(feature = "inertia-v8")]
    #[test]
    fn v8_is_an_engine_with_the_feature() {
        let env = Env::from_iter([("INERTIA_SSR_ENGINE", "v8")]);

        assert_eq!(Inertia::from_env(&env).ssr_engine, SsrEngine::V8);
        assert!(env.validate().is_ok());
    }

    #[cfg(not(feature = "inertia-v8"))]
    #[test]
    fn v8_stops_the_application_without_the_feature() {
        let env = Env::from_iter([("INERTIA_SSR_ENGINE", "v8")]);

        assert_eq!(Inertia::from_env(&env).ssr_engine, SsrEngine::Http);
        let error = env.validate().unwrap_err().to_string();
        assert!(
            error.contains("`v8` isn't one of: http (v8 needs the `inertia-v8` feature)"),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_engine_stops_the_application() {
        let env = Env::from_iter([("INERTIA_SSR_ENGINE", "deno")]);

        Inertia::from_env(&env);

        let error = env.validate().unwrap_err().to_string();
        assert!(error.contains("INERTIA_SSR_ENGINE"), "{error}");
        assert!(error.contains("`deno` isn't one of: http"), "{error}");
    }
}

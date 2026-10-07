//! The `browser` configuration section, for browser tests.

use std::time::Duration;

/// Browser tests: the browser that runs them, and how long their steps wait.
///
/// It isn't read from the environment, as tests don't read the shell or
/// `.env`: set it in the test factory, or one of its own for a test that
/// needs another browser.
///
/// ```
/// use laravel::config::browser::Engine;
/// use laravel::foundation::ApplicationBuilder;
///
/// # fn configure() -> ApplicationBuilder { laravel::Application::configure() }
/// pub fn in_firefox() -> laravel::Application {
///     configure()
///         .with_config(|config, _| config.browser.engine = Engine::Firefox)
///         .create()
/// }
/// ```
///
/// | Field | Default |
/// | --- | --- |
/// | `engine` | Chromium |
/// | `headed` | `false`: the browser runs without a window |
/// | `timeout` | 5 seconds |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browser {
    /// The browser engine.
    pub engine: Engine,
    /// Show the browser's window, to watch a test run.
    pub headed: bool,
    /// How long a step waits for the page, such as for an element to appear.
    pub timeout: Duration,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            engine: Engine::default(),
            headed: false,
            timeout: Duration::from_secs(5),
        }
    }
}

/// A browser engine Playwright runs. Each must be installed, such as with
/// `npx playwright install firefox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    /// Chromium, as in Chrome and Edge.
    #[default]
    Chromium,
    /// Firefox.
    Firefox,
    /// WebKit, as in Safari.
    Webkit,
}

impl Engine {
    /// The engine's name, as Playwright knows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
            Self::Webkit => "webkit",
        }
    }
}

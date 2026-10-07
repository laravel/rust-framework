//! The `browser` configuration section, for browser tests.

use std::time::Duration;

/// Browser tests: the browser that runs them, and how long their steps wait.
///
/// | Field | Default |
/// | --- | --- |
/// | `engine` | Chromium |
/// | `headed` | `false`: the browser runs without a window |
/// | `timeout` | 5 seconds |
/// | `trace` | [`Trace::RetainOnFailure`] |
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browser {
    /// The browser engine.
    pub engine: Engine,
    /// Whether the browser shows its window, to watch a test run.
    pub headed: bool,
    /// How long a step waits for the page, such as for an element to appear.
    pub timeout: Duration,
    /// When to keep a Playwright trace of each browser window: a recording
    /// of every step, with snapshots of the page, network and console, to
    /// open with `npx playwright show-trace`.
    pub trace: Trace,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            engine: Engine::default(),
            headed: false,
            timeout: Duration::from_secs(5),
            trace: Trace::default(),
        }
    }
}

/// When browser tests keep traces, in `target/browser-tests/<test>/`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Trace {
    /// Don't record traces, which makes tests a little faster.
    Off,
    /// Keep traces of every test.
    On,
    /// Keep traces of failed tests.
    #[default]
    RetainOnFailure,
}

/// A browser engine Playwright runs. Each must be installed, such as with
/// `npx playwright install firefox`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Engine {
    /// Chromium, as in Chrome and Edge.
    #[default]
    Chromium,
    /// Firefox.
    Firefox,
    /// WebKit, as in Safari.
    WebKit,
}

impl Engine {
    /// The engine's name, as Playwright knows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
            Self::WebKit => "webkit",
        }
    }
}

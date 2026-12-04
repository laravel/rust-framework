//! Inertia server-side rendering with V8 inside the application, so no Node process runs.
//!
//! Each worker thread owns a V8 isolate that runs `bootstrap/ssr/app.js`, the bundle that
//! `node bootstrap/ssr/app.js` runs with the `http` engine, and renders one page at a time with
//! the render function the bundle exports. While the Vite dev server runs, Vite renders pages, as
//! it does with the `http` engine.

use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use ::inertia::ssr::{Gateway, HttpGateway, Rendered};
use ::inertia::{Page, Request};

use crate::config::Config;
use crate::foundation::telemetry::{self, Summary};

mod isolate;
mod pool;

use self::isolate::{Isolate, Level, Log};
use self::pool::{Engine, Failure, Pool};

/// The isolates of one application. They start with the first page they render, and stop when
/// the application drops.
#[derive(Default)]
pub(super) struct Renderer {
    pool: OnceLock<Pool>,
    /// Outside debug mode, whether the hot file and the bundle exist is checked once, as the
    /// `http` engine checks it...
    vite: OnceLock<bool>,
    bundle: OnceLock<bool>,
}

impl Renderer {
    /// A gateway that renders pages with these isolates.
    pub(super) fn gateway(self: &Arc<Self>, settings: &Config) -> V8Gateway {
        let hot_file = settings.app.public_path("hot");

        V8Gateway {
            renderer: Arc::clone(self),
            vite: HttpGateway::new().hot_file(&hot_file).watch(settings.app.debug),
            hot_file,
            bundle: settings.app.base_path.join("bootstrap/ssr/app.js"),
            watch: settings.app.debug,
            workers: settings.inertia.ssr_workers,
            timeout: settings.inertia.ssr_timeout.into(),
            heap_limit: settings.inertia.ssr_heap_limit.saturating_mul(1024 * 1024),
        }
    }

    fn pool(&self, gateway: &V8Gateway) -> &Pool {
        self.pool.get_or_init(|| {
            let workers = match gateway.workers {
                0 => thread::available_parallelism().map_or(1, NonZero::get),
                workers => workers,
            };
            let bundle = gateway.bundle.clone();
            let heap_limit = gateway.heap_limit;

            Pool::start(
                workers,
                gateway.timeout,
                gateway.watch.then(|| bundle.clone()),
                Box::new(move || Ok(Box::new(Isolate::load(&bundle, heap_limit)?) as Box<dyn Engine>)),
            )
        })
    }
}

/// Renders pages with the application's isolates.
pub(super) struct V8Gateway {
    renderer: Arc<Renderer>,
    vite: HttpGateway,
    hot_file: PathBuf,
    bundle: PathBuf,
    watch: bool,
    workers: usize,
    timeout: Duration,
    heap_limit: usize,
}

impl V8Gateway {
    fn exists(&self, checked: &OnceLock<bool>, path: &Path) -> bool {
        if self.watch {
            path.exists()
        } else {
            *checked.get_or_init(|| path.exists())
        }
    }
}

impl Gateway for V8Gateway {
    async fn dispatch(&self, page: &Page, request: &Request) -> Option<Rendered> {
        if self.exists(&self.renderer.vite, &self.hot_file) {
            return self.vite.dispatch(page, request).await;
        }
        if !self.exists(&self.renderer.bundle, &self.bundle) {
            return None;
        }

        let json = serde_json::to_string(page).ok()?;
        let render = self.renderer.pool(self).render(json).await;
        for line in &render.logs {
            log(&page.component, line);
        }

        match render.result {
            Ok(rendered) => rendered,
            // The worker logged why the bundle doesn't load...
            Err(Failure::Unloaded) => None,
            Err(Failure::Failed(error)) => {
                // The error can quote the page's props, so a span exports only that the render failed...
                let summary = Summary::new("_OTHER", "Inertia SSR failed");
                telemetry::logging_text(error.clone(), summary, || {
                    tracing::error!(component = %page.component, %error, "Inertia SSR failed; rendering on the client");
                });
                None
            }
        }
    }
}

/// Logs a line that the bundle wrote to the console while it rendered the page. The line can
/// quote the page's props, so a span exports only that the bundle logged.
fn log(component: &str, line: &Log) {
    let message = &line.message;
    let summary = Summary::new("_OTHER", "the Inertia SSR bundle logged");

    telemetry::logging_text(message.clone(), summary, || match line.level {
        Level::Debug => tracing::debug!(component, "{message}"),
        Level::Info => tracing::info!(component, "{message}"),
        Level::Warn => tracing::warn!(component, "{message}"),
        Level::Error => tracing::error!(component, "{message}"),
    });
}

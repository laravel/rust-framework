//! Work that repeats while the server runs.

use std::fmt;
use std::panic::{AssertUnwindSafe, Location};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use jiff::ZonedArithmetic;
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::Result;
use crate::container::{self, BoxedCall, Callback, CallbackResult, Requirement};
use crate::context::{Context, Shared};
use crate::exceptions::panic;

/// The ticks the application runs while it serves: callbacks that repeat
/// at an interval in each server process, such as flushing counters
/// buffered in memory or refreshing feature flags.
///
/// Define ticks with [`ApplicationBuilder::with_ticks`](crate::foundation::ApplicationBuilder::with_ticks)
/// or [`Registrar::ticks`](crate::container::Registrar::ticks). Only `serve`
/// runs them: console commands and tests don't, and a test runs one with
/// [`Application::tick`](crate::Application::tick).
///
/// ```
/// use laravel::container::Inject;
/// use laravel::time::ToSpan;
/// # pub struct ViewCounts;
/// # impl ViewCounts { async fn flush(&self) -> laravel::Result<()> { Ok(()) } }
///
/// async fn flush_view_counts(counts: Inject<ViewCounts>) -> laravel::Result<()> {
///     counts.flush().await
/// }
///
/// laravel::Application::configure().with_ticks(|ticks, _| {
///     ticks.every(10.seconds(), flush_view_counts).name("flush-view-counts").run_on_shutdown();
/// });
/// ```
#[derive(Default)]
pub struct Ticks {
    ticks: Vec<Tick>,
}

/// A callback that repeats at an interval while the application serves,
/// added with [`Ticks::every`].
pub struct Tick {
    name: Option<String>,
    description: String,
    interval: Duration,
    jitter: Duration,
    immediately: bool,
    run_on_shutdown: bool,
    dependencies: Vec<Requirement>,
    call: BoxedCall,
}

impl Ticks {
    /// Run a callback every `interval`, such as `10.seconds()` with
    /// [`ToSpan`](crate::time::ToSpan) in scope, counted from when the
    /// previous tick finishes, so ticks never overlap.
    ///
    /// The callback is an async function or closure that returns `()` or
    /// `laravel::Result<()>`, and may take `Inject<T>` services, which are
    /// resolved on each tick. Errors and panics are reported, and the next
    /// tick runs as usual.
    #[track_caller]
    pub fn every<H, Args>(&mut self, interval: impl Into<ZonedArithmetic>, callback: H) -> &mut Tick
    where
        H: Callback<Args>,
        H::Output: CallbackResult,
    {
        self.push(Tick {
            name: None,
            description: container::describe::<H>(Location::caller()),
            interval: crate::clock::exact_duration(interval),
            jitter: Duration::ZERO,
            immediately: false,
            run_on_shutdown: false,
            dependencies: H::dependencies(),
            call: container::boxed(callback),
        })
    }

    fn push(&mut self, tick: Tick) -> &mut Tick {
        self.ticks.push(tick);
        self.ticks.last_mut().expect("the tick was just added")
    }

    /// Check the ticks' options, before the application starts.
    pub(crate) fn validate(&self) -> Result<(), String> {
        for (index, tick) in self.ticks.iter().enumerate() {
            tick.validate()
                .map_err(|error| format!("Tick `{}`: {error}", tick.label()))?;

            if let Some(name) = &tick.name
                && self.ticks[..index]
                    .iter()
                    .any(|other| other.name.as_ref() == Some(name))
            {
                return Err(format!("Two ticks are named `{name}`: give each a name of its own"));
            }
        }
        Ok(())
    }

    fn named(&self, name: &str) -> Option<&Tick> {
        self.ticks.iter().find(|tick| tick.name.as_deref() == Some(name))
    }
}

impl Tick {
    /// Name the tick, for its log lines and for [`Application::tick`](crate::Application::tick).
    /// Unnamed, a function is known by its path and a closure by where it's added.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = Some(name.into());
        self
    }

    /// Run the first tick as soon as the server starts, rather than one interval later.
    /// The server takes requests without waiting for it.
    pub const fn immediately(&mut self) -> &mut Self {
        self.immediately = true;
        self
    }

    /// Wait up to this much longer or shorter than the interval, at random,
    /// before each tick, so servers started together don't all tick at once.
    /// It must be shorter than the interval.
    pub fn jitter(&mut self, jitter: impl Into<ZonedArithmetic>) -> &mut Self {
        self.jitter = crate::clock::exact_duration(jitter);
        self
    }

    /// Run the tick once more when the server stops, after the requests in
    /// progress and their background work finish, so what they buffered isn't
    /// lost. The server's shutdown timeout bounds it.
    pub const fn run_on_shutdown(&mut self) -> &mut Self {
        self.run_on_shutdown = true;
        self
    }

    fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.description)
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.as_deref() == Some("") {
            return Err("its name must not be empty".to_owned());
        }
        if self.interval.is_zero() {
            return Err("its interval must be longer than zero".to_owned());
        }
        if self.jitter >= self.interval {
            return Err(format!(
                "its jitter of {:?} must be shorter than its interval of {:?}",
                self.jitter, self.interval
            ));
        }
        Ok(())
    }

    /// How long to wait for the next tick: the interval, give or take up to the jitter.
    fn wait(&self) -> Duration {
        let jitter = u64::try_from(self.jitter.as_millis()).unwrap_or(u64::MAX);
        if jitter == 0 {
            return self.interval;
        }

        let offset = getrandom::u64().unwrap_or_default() % (2 * jitter + 1);
        self.interval
            .saturating_add(Duration::from_millis(offset))
            .saturating_sub(self.jitter)
    }

    /// Run the callback once, in a context of its own, and return its result.
    async fn run(&self, app: &Arc<Shared>) -> Result<()> {
        Context::new(Arc::clone(app), None)
            .scope(self.invoke())
            .instrument(self.span())
            .await
    }

    /// Run the callback once, in a context of its own, and report its failure there.
    async fn run_and_report(&self, app: &Arc<Shared>) {
        let context = Context::new(Arc::clone(app), None);

        context
            .clone()
            .scope(async {
                if let Err(error) = self.invoke().await {
                    context.report(error);
                }
            })
            .instrument(self.span())
            .await;
    }

    /// Call the callback, with a panic as an error.
    async fn invoke(&self) -> Result<()> {
        AssertUnwindSafe((self.call)())
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| Err(panic::into_error(&*panic)))
    }

    fn span(&self) -> tracing::Span {
        tracing::info_span!(target: crate::foundation::logging::TICK_TARGET, "tick", tick = self.label())
    }
}

impl fmt::Debug for Ticks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(&self.ticks).finish()
    }
}

impl fmt::Debug for Tick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tick")
            .field("name", &self.label())
            .field("interval", &self.interval)
            .field("jitter", &self.jitter)
            .field("immediately", &self.immediately)
            .field("run_on_shutdown", &self.run_on_shutdown)
            .finish_non_exhaustive()
    }
}

/// Check that every service the ticks inject is registered, as the application is created.
pub(crate) fn check_dependencies(app: &Shared) -> Result<(), String> {
    let ticks = app
        .services
        .built::<Ticks>()
        .expect("the application registers its ticks");

    for tick in &ticks.ticks {
        for requirement in &tick.dependencies {
            if !app.services.is_registered(requirement.type_id) {
                let needed_by = format!(", which the tick `{}` needs", tick.label());
                return Err(container::unregistered(requirement.name, &needed_by).to_string());
            }
        }
    }
    Ok(())
}

/// The application's ticks, running while it serves. Dropping it stops them.
pub(crate) struct Running {
    ticks: Arc<Ticks>,
    loops: Vec<JoinHandle<()>>,
}

/// Start repeating the application's ticks.
pub(crate) fn start(app: &Arc<Shared>) -> Running {
    let ticks = app
        .services
        .built::<Ticks>()
        .expect("the application registers its ticks");
    let loops = (0..ticks.ticks.len())
        .map(|index| tokio::spawn(repeat(Arc::clone(&ticks), index, Arc::clone(app))))
        .collect();

    Running { ticks, loops }
}

impl Running {
    /// Run the ticks that run on shutdown, once the server's requests, their background
    /// work and the ticks in progress have finished.
    pub(crate) async fn finish(self, app: &Arc<Shared>) {
        let last = self.ticks.ticks.iter().filter(|tick| tick.run_on_shutdown);
        futures_util::future::join_all(last.map(|tick| tick.run_and_report(app))).await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        for repeating in &self.loops {
            repeating.abort();
        }
    }
}

/// Run a tick at its interval until the server begins to stop.
async fn repeat(ticks: Arc<Ticks>, index: usize, app: Arc<Shared>) {
    let tick = &ticks.ticks[index];
    let stopping = app.shutdown.begun();
    tokio::pin!(stopping);

    let mut wait = if tick.immediately { Duration::ZERO } else { tick.wait() };
    loop {
        tokio::select! {
            biased;
            () = &mut stopping => return,
            () = tokio::time::sleep(wait) => {}
        }

        // Admitted as background work, so shutdown waits for a tick in progress...
        let Some(_work) = app.shutdown.background() else {
            return;
        };
        tokio::select! {
            biased;
            () = app.shutdown.cutting_off() => return,
            () = tick.run_and_report(&app) => {}
        }

        wait = tick.wait();
    }
}

/// Run the tick named `name` once.
pub(crate) async fn run_named(app: &Arc<Shared>, name: &str) -> Option<Result<()>> {
    let ticks = app
        .services
        .built::<Ticks>()
        .expect("the application registers its ticks");
    let tick = ticks.named(name)?;

    Some(tick.run(app).await)
}

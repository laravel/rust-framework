//! Threads that each own an isolate with the bundle loaded, and take pages from a shared queue.
//!
//! An isolate can't move between threads, so each worker loads its own. A worker whose thread
//! ends while the pool still takes pages, such as after a panic, is replaced. An isolate that
//! may not render again, because a render reached the heap limit or was stopped, is replaced by
//! its worker.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ::inertia::ssr::Rendered;
use tokio::sync::oneshot;

use super::isolate::{Level, Log};
use crate::foundation::telemetry::{self, Summary};

/// The stack of each worker. Frameworks render nested components recursively, and V8 needs room
/// below the JavaScript stack for its own frames...
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// How long a worker without an isolate waits before it loads the bundle again.
const RETRY: Duration = Duration::from_secs(1);

/// Renders a page with the bundle, on the thread that loaded it.
pub(super) trait Engine {
    /// Renders the page object, given as JSON, into the JSON of its `{ head, body }`.
    fn render(&mut self, page: &str) -> Result<String, String>;

    /// Stops the running render, from another thread.
    fn interrupt(&self) -> Interrupt;

    /// Clears a stop that came after the render it was meant for had ended.
    fn resume(&mut self);

    /// Whether the engine may render again.
    fn is_usable(&self) -> bool;

    /// Takes the console lines written since the last call.
    fn logs(&mut self) -> Vec<Log>;
}

pub(super) type Interrupt = Arc<dyn Fn() + Send + Sync>;

type Load = dyn Fn() -> Result<Box<dyn Engine>, String> + Send + Sync;

pub(super) struct Pool {
    jobs: mpsc::Sender<Job>,
    crew: Arc<Crew>,
    timeout: Duration,
}

struct Crew {
    queue: Mutex<mpsc::Receiver<Job>>,
    load: Box<Load>,
    /// The bundle to load again when it changes, in debug mode.
    watch: Option<PathBuf>,
    stopped: AtomicBool,
    running: AtomicUsize,
    replaced: AtomicUsize,
}

struct Job {
    page: String,
    ticket: Arc<Ticket>,
    reply: oneshot::Sender<Render>,
}

/// What a render produced, and the lines the bundle logged meanwhile.
#[derive(Debug)]
pub(super) struct Render {
    pub(super) result: Result<Option<Rendered>, Failure>,
    pub(super) logs: Vec<Log>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    /// No isolate has the bundle loaded. The worker that tried logged why.
    Unloaded,
    /// The render failed, or took too long.
    Failed(String),
}

impl Render {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            result: Err(Failure::Failed(error.into())),
            logs: Vec::new(),
        }
    }
}

impl Pool {
    /// Starts `workers` threads that each load an engine with `load`, without waiting for them,
    /// so the first pages wait in the queue while the bundle loads.
    pub(super) fn start(workers: usize, timeout: Duration, watch: Option<PathBuf>, load: Box<Load>) -> Self {
        let (jobs, queue) = mpsc::channel();
        let crew = Arc::new(Crew {
            queue: Mutex::new(queue),
            load,
            watch,
            stopped: AtomicBool::new(false),
            running: AtomicUsize::new(0),
            replaced: AtomicUsize::new(0),
        });

        for _ in 0..workers.max(1) {
            spawn(&crew);
        }

        Self { jobs, crew, timeout }
    }

    /// Renders a page object, given as JSON. The wait in the queue counts towards the timeout,
    /// and the render stops when the caller stops waiting.
    pub(super) async fn render(&self, page: String) -> Render {
        let ticket = Arc::new(Ticket::default());
        let _abandon = Abandon(Arc::clone(&ticket));
        let (reply, response) = oneshot::channel();

        if self.jobs.send(Job { page, ticket, reply }).is_err() {
            return Render::failed("the SSR workers have stopped");
        }

        match tokio::time::timeout(self.timeout, response).await {
            Ok(Ok(render)) => render,
            Ok(Err(_)) => Render::failed("the SSR worker stopped while rendering"),
            Err(_) => Render::failed(format!("the render took longer than {:?}", self.timeout)),
        }
    }

    #[cfg(test)]
    fn running(&self) -> usize {
        self.crew.running.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn replaced(&self) -> usize {
        self.crew.replaced.load(Ordering::SeqCst)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // Workers that end from now on aren't replaced. Each ends once the queue closes, as the
        // pool's sender drops...
        self.crew.stopped.store(true, Ordering::SeqCst);
    }
}

fn spawn(crew: &Arc<Crew>) {
    let crew = Arc::clone(crew);
    let spawned = thread::Builder::new()
        .name("inertia-ssr".to_owned())
        .stack_size(STACK_SIZE)
        .spawn(move || {
            let _lifeline = Lifeline::new(Arc::clone(&crew));

            Worker::new(crew).run();
        });

    if let Err(error) = spawned {
        telemetry::logging(&error, || {
            tracing::error!(%error, "can't start an Inertia SSR worker");
        });
    }
}

/// Counts a running worker, and starts another when its thread ends while the pool still takes
/// pages. It drops while a panic unwinds the thread too.
struct Lifeline {
    crew: Arc<Crew>,
}

impl Lifeline {
    fn new(crew: Arc<Crew>) -> Self {
        crew.running.fetch_add(1, Ordering::SeqCst);

        Self { crew }
    }
}

impl Drop for Lifeline {
    fn drop(&mut self) {
        self.crew.running.fetch_sub(1, Ordering::SeqCst);
        if self.crew.stopped.load(Ordering::SeqCst) {
            return;
        }

        tracing::error!("an Inertia SSR worker stopped; starting another");
        self.crew.replaced.fetch_add(1, Ordering::SeqCst);
        spawn(&self.crew);
    }
}

struct Worker {
    crew: Arc<Crew>,
    engine: Option<Box<dyn Engine>>,
    loaded: Option<SystemTime>,
    retry_at: Instant,
}

impl Worker {
    fn new(crew: Arc<Crew>) -> Self {
        Self {
            crew,
            engine: None,
            loaded: None,
            retry_at: Instant::now(),
        }
    }

    fn run(&mut self) {
        self.refresh();

        loop {
            // The worker that holds the lock waits for the next page, and the others wait for the lock...
            let job = self.crew.queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
            let Ok(job) = job else {
                return;
            };

            self.refresh();
            if let Some(render) = self.render(&job) {
                let _ = job.reply.send(render);
            }
            self.refresh();
        }
    }

    /// `None` when the caller stopped waiting before the render started.
    fn render(&mut self, job: &Job) -> Option<Render> {
        let Some(engine) = self.engine.as_mut() else {
            return Some(Render {
                result: Err(Failure::Unloaded),
                logs: Vec::new(),
            });
        };

        engine.resume();
        if !job.ticket.start(engine.interrupt()) {
            return None;
        }
        let result = engine.render(&job.page);
        job.ticket.finish();

        Some(Render {
            result: result.and_then(|json| parse(&json)).map_err(Failure::Failed),
            logs: engine.logs(),
        })
    }

    /// Replaces an engine that may not render again, loads one that's missing (at most once per
    /// [`RETRY`]) and, in debug mode, loads the bundle again when it changes.
    fn refresh(&mut self) {
        if self.engine.as_ref().is_some_and(|engine| !engine.is_usable()) {
            self.engine = None;
            self.retry_at = Instant::now();
        }

        let missing = self.engine.is_none() && Instant::now() >= self.retry_at;
        let changed = self
            .crew
            .watch
            .as_deref()
            .is_some_and(|bundle| self.engine.is_some() && modified(bundle) != self.loaded);

        if missing || changed {
            self.load();
        }
    }

    /// Loads the bundle into a new engine. The engine there is drops first, because V8 isolates
    /// on one thread must drop in the reverse order of their creation.
    fn load(&mut self) {
        self.engine = None;
        self.loaded = self.crew.watch.as_deref().and_then(modified);

        match (self.crew.load)() {
            Ok(mut engine) => {
                // Inertia's server announces itself as the bundle loads, which says nothing here...
                for log in engine.logs() {
                    if matches!(log.level, Level::Warn | Level::Error) {
                        let summary = Summary::new("_OTHER", "the Inertia SSR bundle logged");
                        telemetry::logging_text(log.message.clone(), summary, || {
                            tracing::warn!(message = %log.message, "the Inertia SSR bundle logged while loading");
                        });
                    }
                }
                self.engine = Some(engine);
            }
            Err(error) => {
                self.retry_at = Instant::now() + RETRY;
                let summary = Summary::new("_OTHER", "the Inertia SSR bundle can't load");
                telemetry::logging_text(error.clone(), summary, || {
                    tracing::error!(%error, "the Inertia SSR bundle can't load; rendering on the client");
                });
            }
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok()
}

/// Reads a render's JSON, as the HTTP gateway reads the SSR server's response. A bundle that
/// renders nothing renders the page on the client.
fn parse(json: &str) -> Result<Option<Rendered>, String> {
    #[derive(serde::Deserialize)]
    struct Response {
        #[serde(default)]
        head: Vec<String>,
        #[serde(default)]
        body: String,
    }

    serde_json::from_str::<Option<Response>>(json)
        .map(|response| response.map(|Response { head, body }| Rendered { head, body }))
        .map_err(|error| format!("the render returned invalid JSON: {error}"))
}

/// Where a page stands, so its caller can stop the render when it stops waiting.
#[derive(Default)]
struct Ticket(Mutex<Stage>);

#[derive(Default)]
enum Stage {
    #[default]
    Queued,
    Rendering(Interrupt),
    Done,
}

impl Ticket {
    /// Marks the page as rendering, unless its caller has stopped waiting.
    fn start(&self, interrupt: Interrupt) -> bool {
        let mut stage = self.lock();
        if matches!(*stage, Stage::Done) {
            return false;
        }

        *stage = Stage::Rendering(interrupt);
        true
    }

    fn finish(&self) {
        *self.lock() = Stage::Done;
    }

    /// Stops the render if it runs, and keeps it from starting if it waits. The worker can't move
    /// on to another page while this holds the lock, so the interrupt never stops the wrong one...
    fn abandon(&self) {
        let mut stage = self.lock();
        if let Stage::Rendering(interrupt) = &*stage {
            interrupt();
        }

        *stage = Stage::Done;
    }

    fn lock(&self) -> MutexGuard<'_, Stage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Abandons the page when its caller stops waiting: on timeout, or when the request goes away.
struct Abandon(Arc<Ticket>);

impl Drop for Abandon {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Echoes the page as its body, panics on `panic`, and spins on `endless` until interrupted.
    struct Echo {
        stopped: Arc<AtomicBool>,
    }

    impl Engine for Echo {
        fn render(&mut self, page: &str) -> Result<String, String> {
            match page {
                "panic" => panic!("the engine broke"),
                "endless" => {
                    while !self.stopped.load(Ordering::SeqCst) {
                        thread::yield_now();
                    }
                    Err("stopped".to_owned())
                }
                "nothing" => Ok("null".to_owned()),
                page => Ok(serde_json::json!({ "head": [], "body": page }).to_string()),
            }
        }

        fn interrupt(&self) -> Interrupt {
            let stopped = Arc::clone(&self.stopped);

            Arc::new(move || stopped.store(true, Ordering::SeqCst))
        }

        fn resume(&mut self) {
            self.stopped.store(false, Ordering::SeqCst);
        }

        fn is_usable(&self) -> bool {
            true
        }

        fn logs(&mut self) -> Vec<Log> {
            Vec::new()
        }
    }

    fn pool(workers: usize, timeout: Duration) -> Pool {
        Pool::start(
            workers,
            timeout,
            None,
            Box::new(|| -> Result<Box<dyn Engine>, String> {
                Ok(Box::new(Echo {
                    stopped: Arc::default(),
                }))
            }),
        )
    }

    async fn body(pool: &Pool, page: &str) -> String {
        pool.render(page.to_owned()).await.result.unwrap().unwrap().body
    }

    /// Waits until the pool has replaced this many workers and runs at full size again.
    async fn until_replaced(pool: &Pool, replaced: usize, workers: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);

        while pool.replaced() < replaced || pool.running() != workers {
            assert!(
                Instant::now() < deadline,
                "{} replaced, {} running",
                pool.replaced(),
                pool.running()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_worker_that_panics_is_replaced() {
        let pool = pool(2, Duration::from_secs(5));

        let failed = pool.render("panic".to_owned()).await;
        until_replaced(&pool, 1, 2).await;

        assert_eq!(
            failed.result,
            Err(Failure::Failed("the SSR worker stopped while rendering".to_owned()))
        );
        for index in 0..8 {
            assert_eq!(body(&pool, &format!("page {index}")).await, format!("page {index}"));
        }
        assert_eq!(pool.running(), 2);
        assert_eq!(pool.replaced(), 1);
    }

    #[tokio::test]
    async fn replacements_are_replaced_too() {
        let pool = pool(2, Duration::from_secs(5));

        for _ in 0..5 {
            assert!(pool.render("panic".to_owned()).await.result.is_err());
        }
        until_replaced(&pool, 5, 2).await;

        assert_eq!(body(&pool, "after").await, "after");
        assert_eq!(pool.running(), 2);
    }

    #[tokio::test]
    async fn a_render_stops_when_its_caller_stops_waiting() {
        let pool = pool(1, Duration::from_millis(50));

        let stopped = pool.render("endless".to_owned()).await;

        assert_eq!(
            stopped.result,
            Err(Failure::Failed("the render took longer than 50ms".to_owned()))
        );
        assert_eq!(body(&pool, "after").await, "after");
    }

    #[tokio::test]
    async fn a_bundle_that_renders_nothing_renders_on_the_client() {
        let pool = pool(1, Duration::from_secs(5));

        assert_eq!(pool.render("nothing".to_owned()).await.result, Ok(None));
    }

    #[tokio::test]
    async fn pages_render_on_the_client_while_the_bundle_fails_to_load() {
        let pool = Pool::start(
            1,
            Duration::from_secs(5),
            None,
            Box::new(|| -> Result<Box<dyn Engine>, String> { Err("broken bundle".to_owned()) }),
        );

        assert_eq!(pool.render("page".to_owned()).await.result, Err(Failure::Unloaded));
    }

    #[tokio::test]
    async fn dropping_the_pool_stops_its_workers_for_good() {
        let pool = pool(3, Duration::from_secs(5));
        assert_eq!(body(&pool, "page").await, "page");
        let crew = Arc::clone(&pool.crew);

        drop(pool);
        let deadline = Instant::now() + Duration::from_secs(5);
        while crew.running.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < deadline, "the workers still run");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(crew.running.load(Ordering::SeqCst), 0);
        assert_eq!(crew.replaced.load(Ordering::SeqCst), 0);
    }
}

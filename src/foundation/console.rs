use std::ffi::OsString;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use super::{Application, LoggingError};
use crate::config::dotenv;
use crate::console::Console;
use crate::console::markup::clean;
use crate::context::{App, Context};
use crate::exceptions::panic;
use futures_util::{FutureExt, future::FusedFuture};

impl Application {
    /// Run the console command given on the command line, serving the
    /// application by default. Besides the commands that the application and
    /// its providers register, the framework's own commands are built in, such
    /// as `serve`, `route:list`, and `key:generate`. `list` shows them all.
    ///
    /// Commands run in the app's own binary, so they see its routes:
    /// `cargo run -- route:list`.
    ///
    /// It starts its own async runtime, so call it from a synchronous `main`,
    /// outside any runtime. Inside a runtime, `run` fails with exit status `1`.
    /// Use [`serve`](Self::serve) there instead.
    ///
    /// It loads `.env` into the process's environment first, for libraries
    /// that read it directly, so call it from `main` before starting threads
    /// of your own.
    ///
    /// It also installs the application's [logger](Self::init_logging). When
    /// a log channel can't be written, such as a `daily` channel whose
    /// directory isn't writable, `run` stops with exit status `1` rather than
    /// run without logs. If a `tracing` subscriber was installed before `run`, `run` keeps it.
    ///
    /// Once a command finishes, admitted [background work](crate::task::background)
    /// gets up to the `server` section's `shutdown_timeout` to finish before
    /// the process exits. `run` cuts the work off at that deadline, or on Ctrl+C
    /// or `SIGTERM`. The command's exit code is kept either way. The process
    /// exits without waiting for blocking work still running a second after that.
    #[must_use]
    pub fn run(self) -> ExitCode {
        let mut arguments = std::env::args_os();
        let program = arguments.next().unwrap_or_else(|| OsString::from("app"));

        self.run_with(program, arguments.collect())
    }

    fn run_with(self, program: OsString, arguments: Vec<OsString>) -> ExitCode {
        // Fail before exporting `.env`, which is only safe before any runtime thread starts...
        if tokio::runtime::Handle::try_current().is_ok() {
            Console::terminal().error(
                "`Application::run` starts its own async runtime, so call it from a synchronous `fn main`; \
                 inside a runtime, use `Application::serve`",
            );
            return ExitCode::FAILURE;
        }

        // Export `.env` for external libraries before the runtime and logging threads can read it...
        // SAFETY: the check above returned inside a runtime; the runtime and logging threads start later...
        unsafe { dotenv::export(&self.dotenv) };

        let _logs = match self.init_logging() {
            Ok(logs) => Some(logs),
            Err(LoggingError::AlreadyInstalled) => None,
            Err(error) => {
                let error: &(dyn std::error::Error + 'static) = &error;
                Console::terminal().error(chain(std::iter::successors(Some(error), |cause| cause.source())));
                return ExitCode::FAILURE;
            }
        };

        let runtime = match tokio::runtime::Runtime::new() {
            Ok(runtime) => runtime,
            Err(error) => {
                Console::terminal().error(format!("failed to start the async runtime: {error}"));
                return ExitCode::FAILURE;
            }
        };

        let mut console = Console::terminal();
        let code = runtime.block_on(self.run_and_finish(program, arguments, &mut console, shutdown_signal()));

        // Blocking work can't be cancelled, so stop waiting for it once its deadline has passed...
        runtime.shutdown_timeout(CLOSING);

        ExitCode::from(code)
    }

    async fn run_and_finish(
        &self,
        program: OsString,
        arguments: Vec<OsString>,
        console: &mut Console,
        interrupted: impl Future<Output = ()>,
    ) -> u8 {
        let code = self.run_command(program, arguments, console).await;
        finish(&self.shared, interrupted).await;
        code
    }

    pub(crate) async fn run_command(
        &self,
        program: OsString,
        mut arguments: Vec<OsString>,
        console: &mut Console,
    ) -> u8 {
        let started = std::time::Instant::now();
        let context = Context::new(Arc::clone(&self.shared), None);
        context
            .clone()
            .scope(async {
                let result = panic::catch(async {
                    self.boot().await?;
                    default_to_serve(&mut arguments);
                    let code = self.shared.commands.run(self, program, arguments, console).await?;
                    console.ensure_written()?;
                    Ok(code)
                })
                .await;

                let span = context.command_span().entered();
                let code = match result {
                    Ok(code) => code,
                    Err(error) => self.command_failed(&error, console),
                };
                span.record("process.exit.code", i64::from(code));
                if code != 0 {
                    span.record("otel.status_code", "error");
                }
                tracing::debug!(
                    target: super::logging::COMMAND_TARGET,
                    exit_code = code,
                    duration_ms = crate::foundation::logging::duration_ms(started.elapsed()),
                    "Command finished",
                );

                code
            })
            .await
    }

    fn command_failed(&self, error: &crate::Error, console: &mut Console) -> u8 {
        if matches!(
            error.downcast_ref::<crate::console::PromptError>(),
            Some(crate::console::PromptError::Cancelled)
        ) {
            return 130;
        }

        // A console reader that stopped reading, such as `head`, isn't a failure. 141 is SIGPIPE's status...
        if crate::console::OutputClosed::is(error) {
            return 141;
        }

        self.shared.exceptions.report_for_console(error);
        console.error(chain(error.chain()));
        1
    }

    /// Boot the application, then serve it until Ctrl+C or `SIGTERM` tells it
    /// to stop. Process managers and containers send `SIGTERM`.
    ///
    /// Stopping is graceful. The server stops accepting connections, and
    /// requests in progress get up to the `server` section's
    /// `shutdown_timeout` to finish, so a deploy doesn't cut them off.
    /// The server cuts off requests still running after that with a `503`,
    /// even if the runtime goes on running other work.
    ///
    /// # Errors
    ///
    /// Fails when the application fails to boot, or when the address can't be bound.
    pub async fn serve(self, address: impl tokio::net::ToSocketAddrs) -> std::io::Result<()> {
        self.serve_with_output(address, &mut Console::terminal()).await
    }

    pub(super) async fn serve_with_output(
        self,
        address: impl tokio::net::ToSocketAddrs,
        console: &mut Console,
    ) -> std::io::Result<()> {
        let shared = Arc::clone(&self.shared);
        let result = async {
            self.check_auth_pages().map_err(std::io::Error::other)?;
            self.boot()
                .await
                .map_err(|error| std::io::Error::other(error.for_boot("the application failed to boot")))?;

            let listener = tokio::net::TcpListener::bind(address).await?;
            self.serve_on(listener, console, shutdown_signal()).await
        }
        .await;
        finish(&shared, shutdown_signal()).await;
        result
    }

    async fn serve_on(
        self,
        listener: tokio::net::TcpListener,
        console: &mut Console,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let address = listener.local_addr()?;
        let grace = self.config().server.shutdown_timeout;
        let delay = self.config().server.shutdown_delay;
        let shared = Arc::clone(&self.shared);
        let ticks = crate::task::ticks::start(&self.shared);

        console.info(format!("Server running at `http://{address}`. Press Ctrl+C to stop."));

        let (stopping, stopped) = tokio::sync::oneshot::channel();
        let server = axum::serve(
            listener,
            self.router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            shutdown.await;
            shared.shutdown.drain();
            tokio::time::sleep(*delay).await;
            shared.shutdown.begin();
            let _ = stopping.send(());
        });

        let deadline = async {
            if stopped.await.is_ok() {
                console.info(format!("Stopping. Waiting up to {grace:?} for requests in progress."));
                tokio::time::sleep(*grace).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        let mut server = std::pin::pin!(server.into_future().fuse());
        tokio::select! {
            result = async {
                let result = server.as_mut().await;
                if result.is_err() { self.shared.shutdown.cut_off(); }
                // Background work and ticks in progress may buffer what the shutdown ticks flush...
                self.shared.shutdown.background_finished().await;
                ticks.finish(&self.shared).await;
                close_database(&self.shared).await;
                result
            } => result,
            () = deadline => {
                console.warn(format!("Stopped with work still in progress after {grace:?}."));

                // Connections outlive the server future, so cut off requests before allowing connections to close...
                self.shared.shutdown.cut_off();
                let database = close_database(&self.shared);
                let _ = tokio::time::timeout(CLOSING, async {
                    let connections = async {
                        if !server.is_terminated() { let _ = server.await; }
                    };
                    let _ = tokio::join!(connections, self.shared.shutdown.background_finished(), database);
                }).await;
                Ok(())
            }
        }
    }
}

fn close_database(shared: &App) -> impl Future<Output = ()> + Send + use<> {
    #[cfg(feature = "database")]
    let closing = shared
        .services
        .built::<crate::db::DatabaseManager>()
        .map(|manager| manager.shutdown());
    #[cfg(not(feature = "database"))]
    let _ = shared;
    async move {
        #[cfg(feature = "database")]
        if let Some(closing) = closing {
            closing.await;
        }
    }
}

async fn finish(shared: &App, interrupted: impl Future<Output = ()>) {
    if shared.shutdown.is_stopping() {
        return;
    }
    shared.shutdown.begin();

    let grace = *shared.config.server.shutdown_timeout;
    let mut deadline = tokio::time::Instant::now() + grace;
    let finished = tokio::select! {
        biased;
        () = shared.shutdown.background_finished() => true,
        () = tokio::time::sleep_until(deadline) => {
            tracing::warn!(target: super::logging::COMMAND_TARGET, "Cutting off background work still in progress after {grace:?}");
            false
        }
        () = interrupted => {
            tracing::warn!(target: super::logging::COMMAND_TARGET, "Interrupted: cutting off background work still in progress");
            false
        }
    };

    // Cut-off work ends at its next poll, so let it release connections before the pools close...
    if !finished {
        shared.shutdown.cut_off();
        deadline = tokio::time::Instant::now() + CLOSING;
        let _ = tokio::time::timeout_at(deadline, shared.shutdown.background_finished()).await;
    }

    if tokio::time::timeout_at(deadline, close_database(shared)).await.is_err() {
        tracing::warn!(target: "laravel::db", "Database shutdown deadline expired with connections still checked out");
    }
}

fn default_to_serve(arguments: &mut Vec<OsString>) {
    let input = arguments
        .iter()
        .position(|argument| !crate::console::is_global_option(argument));
    if input.is_none_or(|index| {
        arguments[index]
            .to_str()
            .is_some_and(|argument| argument.starts_with('-') && !matches!(argument, "-h" | "--help"))
    }) {
        arguments.insert(input.unwrap_or(arguments.len()), OsString::from("serve"));
    }
}

const CLOSING: std::time::Duration = std::time::Duration::from_secs(1);

/// Wait for Ctrl+C, or for `SIGTERM` on platforms with signals.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    let interrupt = async {
        if let Ok(interrupt) = crate::console::signals::Listener::new(crate::console::Signal::Interrupt) {
            let _ = interrupt.receive().await;
        }
    };

    #[cfg(not(unix))]
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match crate::console::signals::Listener::new(crate::console::Signal::Terminate) {
            Ok(terminate) => {
                let _ = terminate.receive().await;
            }
            Err(_) => std::future::pending().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

/// The error and its causes, joined with `: `. A cause that ends the message already, as a
/// wrapper that repeats its source's text does, is printed once.
fn chain<'a>(causes: impl Iterator<Item = &'a (dyn std::error::Error + 'static)>) -> String {
    let mut message = String::new();
    for cause in causes {
        let cause = cause.to_string();
        if message.ends_with(&cause) {
            continue;
        }
        if !message.is_empty() {
            message.push_str(": ");
        }
        message.push_str(&cause);
    }
    clean(&message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::logging::LogChannel;
    use crate::event::{self, Event};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tokio::sync::Notify;

    use crate::console::clap;
    use crate::container::Inject;
    use futures_util::future::BoxFuture;

    struct Work(std::sync::Mutex<Option<BoxFuture<'static, crate::Result<()>>>>);

    #[derive(clap::Parser)]
    #[command(name = "work")]
    struct WorkCommand;

    #[crate::console::command]
    impl WorkCommand {
        async fn handle(self, work: Inject<Work>) -> crate::Result<()> {
            let work = work.0.lock().unwrap().take().expect("each test starts its work once");
            crate::task::background(work)?;
            Ok(())
        }
    }

    fn working(
        work: impl Future<Output = crate::Result<()>> + Send + 'static,
    ) -> crate::foundation::ApplicationBuilder {
        let work = Work(std::sync::Mutex::new(Some(Box::pin(work))));
        Application::configure()
            .replace_env(crate::config::Env::default())
            .with_services(|services| {
                services.instance(work);
            })
            .with_commands(|commands, _| {
                commands.add::<WorkCommand>();
            })
    }

    async fn run_and_finish(
        app: &Application,
        command: &str,
        interrupted: impl Future<Output = ()> + Send + 'static,
    ) -> (u8, Duration) {
        let app = app.clone();
        let command = OsString::from(command);
        let started = Instant::now();
        let mut run = tokio::spawn(async move {
            app.run_and_finish("app".into(), vec![command], &mut Console::captured(), interrupted)
                .await
        });
        let result = tokio::time::timeout(Duration::from_secs(5), &mut run).await;
        if result.is_err() {
            run.abort();
        }
        let code = result
            .expect("finishing a command is bounded")
            .expect("finishing did not panic");
        (code, started.elapsed())
    }

    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_waits_for_its_background_work_before_finishing() {
        let finished = Arc::new(AtomicUsize::new(0));
        let app = working({
            let finished = Arc::clone(&finished);
            async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(crate::config().app.name, "Laravel");
                finished.store(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .create();

        let (code, _) = run_and_finish(&app, "work", std::future::pending()).await;

        assert_eq!(code, 0);
        assert_eq!(finished.load(Ordering::SeqCst), 1);
        let error = app
            .scope(async || crate::task::background(async { Ok(()) }))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("shutting down"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn background_failures_are_reported_without_changing_the_exit_code() {
        let reported = Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = working(async {
            tokio::task::yield_now().await;
            Err(anyhow::anyhow!("metrics are down").into())
        })
        .with_exceptions({
            let reported = Arc::clone(&reported);
            move |exceptions, _| {
                exceptions.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
            }
        })
        .create();

        let (code, _) = run_and_finish(&app, "work", std::future::pending()).await;

        assert_eq!(code, 0);
        assert_eq!(*reported.lock().unwrap(), ["metrics are down"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hung_background_work_is_cut_off_at_the_deadline_or_when_interrupted() {
        for interrupt in [false, true] {
            let dropped = Arc::new(AtomicUsize::new(0));
            let payload = Dropped(Arc::clone(&dropped));
            let app = working(async move {
                let _payload = payload;
                std::future::pending::<crate::Result<()>>().await
            })
            .with_config(move |config, _| {
                config.server.shutdown_timeout = if interrupt {
                    Duration::from_secs(60).into()
                } else {
                    Duration::from_millis(200).into()
                };
            })
            .create();
            let interrupted = async move {
                if interrupt {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            let (code, elapsed) = run_and_finish(&app, "work", interrupted).await;

            assert_eq!(code, 0);
            assert_eq!(dropped.load(Ordering::SeqCst), 1, "cut-off work is dropped");
            assert!(
                elapsed >= Duration::from_millis(100),
                "waits until cut off: {elapsed:?}"
            );
            assert!(elapsed < Duration::from_secs(2), "cuts off promptly: {elapsed:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn commands_without_background_work_finish_immediately() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .with_config(|config, _| config.server.shutdown_timeout = Duration::from_secs(60).into())
            .with_routing(|routing, _| {
                routing.web(|route| {
                    route.get("/", || async { "Home" });
                });
            })
            .create();

        let (code, elapsed) = run_and_finish(&app, "route:list", std::future::pending()).await;

        assert_eq!(code, 0);
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    }

    #[test]
    fn output_nobody_reads_ends_the_command_quietly() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .create();
        let mut console = Console::captured();
        let closed = std::io::Error::new(std::io::ErrorKind::BrokenPipe, crate::console::OutputClosed);

        assert_eq!(app.command_failed(&crate::Error::from(closed), &mut console), 141);
        assert_eq!(console.into_output(), (String::new(), String::new()));
    }

    #[tokio::test]
    async fn commands_end_quietly_once_nothing_reads_their_output() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .create();

        let code = app
            .run_command(
                "app".into(),
                vec!["route:list".into(), "--json".into()],
                &mut Console::with_closed_stdout(),
            )
            .await;

        assert_eq!(code, 141);
    }

    #[test]
    fn failures_after_stdout_closes_still_print_their_message() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .create();
        let mut console = Console::with_closed_stdout();
        console.line("a row nobody reads");

        let failure = crate::Error::from(std::io::Error::other("The import failed."));
        assert_eq!(app.command_failed(&failure, &mut console), 1);
        assert_eq!(console.into_output().1, "The import failed.\n");
    }

    #[test]
    fn other_broken_pipes_are_failures() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .create();
        let mut console = Console::captured();
        let child = std::io::Error::from(std::io::ErrorKind::BrokenPipe);

        assert_eq!(app.command_failed(&crate::Error::from(child), &mut console), 1);
        assert!(console.into_output().1.to_lowercase().contains("broken pipe"));
    }

    #[test]
    fn a_builder_whose_application_cant_start_exits_with_a_failure() {
        let code = Application::configure()
            .replace_env(crate::config::Env::from_iter([("APP_DEBUG", "maybe")]))
            .run();

        assert_eq!(code, ExitCode::FAILURE);
    }

    #[test]
    fn the_process_stops_when_its_log_files_cant_be_written() {
        let file = std::env::temp_dir().join(format!("laravel-unwritable-logs-{}", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .with_config({
                let file = file.clone();
                move |config, _| {
                    config.app.base_path = file;
                    config.logging.channels = vec![LogChannel::stderr(), LogChannel::daily()];
                }
            })
            .create();

        let code = app.run_with("app".into(), vec!["route:list".into()]);

        let _ = std::fs::remove_file(file);
        assert_eq!(code, ExitCode::FAILURE);
    }

    #[derive(clap::Parser)]
    #[command(name = "block")]
    struct BlockCommand;

    #[crate::console::command]
    impl BlockCommand {
        async fn handle(self) {
            drop(tokio::task::spawn_blocking(|| {
                loop {
                    std::thread::park();
                }
            }));
        }
    }

    #[test]
    fn the_process_exits_without_waiting_for_blocking_work_that_never_returns() {
        if std::env::var_os("OMEGA_TEST_BLOCKING_EXIT").is_some() {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(30));
                std::process::exit(101);
            });
            let app = Application::configure()
                .replace_env(crate::config::Env::default())
                .with_config(|config, _| config.logging.channels = Vec::new())
                .with_commands(|commands, _| {
                    commands.add::<BlockCommand>();
                })
                .create();
            assert_eq!(app.run_with("app".into(), vec!["block".into()]), ExitCode::SUCCESS);
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "foundation::console::tests::the_process_exits_without_waiting_for_blocking_work_that_never_returns",
            ])
            .env("OMEGA_TEST_BLOCKING_EXIT", "1")
            .output()
            .unwrap();

        assert!(output.status.success(), "{output:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nested_and_test_commands_leave_background_work_running() {
        let release = Arc::new(Notify::new());
        let finished = Arc::new(AtomicUsize::new(0));
        let app = working({
            let release = Arc::clone(&release);
            let finished = Arc::clone(&finished);
            async move {
                release.notified().await;
                finished.store(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .create();

        let code = tokio::time::timeout(
            Duration::from_secs(5),
            app.run_command("app".into(), vec!["work".into()], &mut Console::captured()),
        )
        .await
        .expect("nested commands do not wait for background work");

        assert_eq!(code, 0);
        assert_eq!(finished.load(Ordering::SeqCst), 0);
        assert!(!app.shared.shutdown.is_stopping());
        release.notify_one();
    }

    #[cfg(feature = "database-sqlite")]
    #[tokio::test]
    async fn server_drains_database_work_before_closing_pools_and_bounds_external_leases() -> crate::Result<()> {
        use crate::config::database::ConnectionConfig;
        use crate::db::{DatabaseManager, sqlx::Sqlite};

        for held_lease in [false, true] {
            let app = Application::configure()
                .replace_env(crate::config::Env::default())
                .with_config(|config, _| {
                    config.server.shutdown_timeout = Duration::from_millis(200).into();
                    config
                        .database
                        .connections
                        .insert("sqlite".into(), ConnectionConfig::new("sqlite::memory:"));
                    config.database.default = "sqlite".into();
                })
                .create();
            let manager = app.resolve::<DatabaseManager>().await;
            let connection = manager.default_connection()?.typed::<Sqlite>()?;
            let pool = connection.pool().await?;
            let lease = if held_lease { Some(pool.acquire().await?) } else { None };
            let entered = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let finished = Arc::new(AtomicUsize::new(0));
            app.scope({
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                let finished = Arc::clone(&finished);
                async move || {
                    crate::task::background(async move {
                        let mut tx = connection.begin().await?;
                        entered.notify_one();
                        release.notified().await;
                        assert_eq!(tx.query("SELECT 42").scalar::<i64>().await?, Some(42));
                        tx.commit().await?;
                        assert_eq!(connection.query("SELECT 17").scalar::<i64>().await?, Some(17));
                        finished.store(1, Ordering::SeqCst);
                        Ok(())
                    })
                }
            })
            .await?;
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let observer = app.clone();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let mut server = tokio::spawn(async move {
                app.serve_on(listener, &mut Console::captured(), async {
                    let _ = stopped.await;
                })
                .await
            });
            stop.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), observer.shared.shutdown.begun())
                .await
                .unwrap();
            assert!(
                !pool.is_closed(),
                "in-flight work may still acquire database connections"
            );
            release.notify_one();
            let result = tokio::time::timeout(Duration::from_secs(4), &mut server).await;
            if result.is_err() {
                server.abort();
            }
            result
                .expect("held native leases cannot hang server shutdown")
                .unwrap()?;
            assert_eq!(finished.load(Ordering::SeqCst), 1);
            assert!(pool.is_closed());
            drop(lease);
            tokio::time::timeout(Duration::from_secs(5), manager.shutdown())
                .await
                .unwrap();
            assert_eq!(pool.size(), 0);
        }
        Ok(())
    }

    #[cfg(feature = "database-sqlite")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_closes_database_pools_after_its_background_work() -> crate::Result<()> {
        use crate::config::database::ConnectionConfig;
        use crate::db::{DatabaseManager, sqlx::Sqlite};

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let finished = Arc::new(AtomicUsize::new(0));
        let app = working({
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let finished = Arc::clone(&finished);
            async move {
                let connection = crate::resolve::<DatabaseManager>()
                    .await?
                    .default_connection()?
                    .typed::<Sqlite>()?;
                let mut tx = connection.begin().await?;
                entered.notify_one();
                release.notified().await;
                assert_eq!(tx.query("SELECT 42").scalar::<i64>().await?, Some(42));
                tx.commit().await?;
                assert_eq!(connection.query("SELECT 17").scalar::<i64>().await?, Some(17));
                finished.store(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .with_config(|config, _| {
            config
                .database
                .connections
                .insert("sqlite".into(), ConnectionConfig::new("sqlite::memory:"));
            config.database.default = "sqlite".into();
        })
        .create();
        let pool = app
            .resolve::<DatabaseManager>()
            .await
            .default_connection()?
            .typed::<Sqlite>()?
            .pool()
            .await?;

        let finishing = run_and_finish(&app, "work", std::future::pending());
        let ((code, _), ()) = tokio::join!(finishing, async {
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), app.shared.shutdown.begun())
                .await
                .unwrap();
            assert!(
                !pool.is_closed(),
                "background work may still acquire database connections"
            );
            release.notify_one();
        });

        assert_eq!(code, 0);
        assert_eq!(finished.load(Ordering::SeqCst), 1);
        assert!(pool.is_closed());
        Ok(())
    }

    #[tokio::test]
    async fn an_idle_server_waits_for_background_work_then_enforces_its_deadline() {
        for (complete, event) in [(true, true), (false, true), (true, false), (false, false)] {
            struct Payload(Arc<AtomicUsize>);
            impl Drop for Payload {
                fn drop(&mut self) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            let entered = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let dropped = Arc::new(AtomicUsize::new(0));
            let app = Application::configure()
                .replace_env(crate::config::Env::default())
                .with_config(|config, _| {
                    config.server.shutdown_timeout = Duration::from_millis(200).into();
                })
                .with_events({
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    move |events, _| {
                        events.listen(move |event: Event<Payload>| {
                            let entered = Arc::clone(&entered);
                            let release = Arc::clone(&release);
                            async move {
                                entered.notify_one();
                                release.notified().await;
                                drop(event);
                            }
                        });
                    }
                })
                .create();
            app.scope(async || {
                let payload = Payload(Arc::clone(&dropped));
                if event {
                    event::dispatch_background(payload).unwrap();
                } else {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    crate::task::background(async move {
                        entered.notify_one();
                        release.notified().await;
                        drop(payload);
                        Ok(())
                    })
                    .unwrap();
                }
            })
            .await;
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let observer = app.clone();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let mut server = tokio::spawn(async move {
                app.serve_on(listener, &mut Console::captured(), async {
                    let _ = stopped.await;
                })
                .await
            });
            stop.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), observer.shared.shutdown.begun())
                .await
                .unwrap();
            let error = observer
                .scope(async || crate::task::background(async { Ok(()) }))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("shutting down"));
            assert!(!server.is_finished(), "background work holds the idle server open");
            if complete {
                release.notify_one();
            }
            let result = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
            if result.is_err() {
                server.abort();
            }
            result
                .expect("shutdown is bounded")
                .expect("server did not panic")
                .unwrap();
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
        }
    }

    fn serving(
        app: Application,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            app.serve_on(listener, &mut Console::captured(), async {
                let _ = stopped.await;
            })
            .await
        });
        (stop, server)
    }

    async fn stopped(server: tokio::task::JoinHandle<std::io::Result<()>>) -> std::io::Result<()> {
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("shutdown is bounded")
            .expect("server did not panic")
    }

    #[tokio::test]
    async fn serving_repeats_ticks_through_failures_then_runs_shutdown_ticks_once() {
        use crate::time::ToSpan;

        struct Ticked(AtomicUsize);
        let reported = Arc::new(AtomicUsize::new(0));
        let flushed = Arc::new(AtomicUsize::new(0));
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .with_services(|services| {
                services.instance(Ticked(AtomicUsize::new(0)));
            })
            .with_exceptions({
                let reported = Arc::clone(&reported);
                move |exceptions, _| {
                    exceptions.report_all(move |error| {
                        assert!(error.to_string().contains("tick error"));
                        assert_eq!(
                            crate::context::get::<String>("job").as_deref(),
                            Some("count"),
                            "reported in the tick's context"
                        );
                        reported.fetch_add(1, Ordering::SeqCst);
                    });
                }
            })
            .with_ticks({
                let flushed = Arc::clone(&flushed);
                move |ticks, _| {
                    ticks
                        .every(20.milliseconds(), |ticked: Inject<Ticked>| async move {
                            crate::context::add("job", "count");
                            ticked.0.fetch_add(1, Ordering::SeqCst);
                            Err::<(), _>(crate::abort_with(500, "tick error"))
                        })
                        .immediately();
                    ticks
                        .every(1.hour(), move || {
                            let flushed = Arc::clone(&flushed);
                            async move {
                                flushed.fetch_add(1, Ordering::SeqCst);
                            }
                        })
                        .run_on_shutdown();
                }
            })
            .create();
        let ticked = app.resolve::<Ticked>().await;
        let (stop, server) = serving(app);

        tokio::time::timeout(Duration::from_secs(5), async {
            while reported.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("failing ticks keep repeating");
        assert_eq!(flushed.load(Ordering::SeqCst), 0);
        stop.send(()).unwrap();
        stopped(server).await.unwrap();
        assert_eq!(flushed.load(Ordering::SeqCst), 1);

        let total = ticked.0.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(ticked.0.load(Ordering::SeqCst), total, "ticks stop with the server");
    }

    #[tokio::test]
    async fn shutdown_ticks_flush_what_background_work_from_requests_buffered() {
        use crate::time::ToSpan;

        struct Buffer(AtomicUsize);
        let flushed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .with_services(|services| {
                services.instance(Buffer(AtomicUsize::new(0)));
            })
            .with_ticks({
                let flushed = Arc::clone(&flushed);
                move |ticks, _| {
                    ticks
                        .every(1.hour(), move |buffer: Inject<Buffer>| {
                            let flushed = Arc::clone(&flushed);
                            async move { flushed.lock().unwrap().push(buffer.0.swap(0, Ordering::SeqCst)) }
                        })
                        .run_on_shutdown();
                }
            })
            .create();
        let buffer = app.resolve::<Buffer>().await;
        app.scope(async || {
            crate::task::background(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                crate::resolve::<Buffer>().await?.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        })
        .await;
        let (stop, server) = serving(app);

        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.send(()).unwrap();
        stopped(server).await.unwrap();
        assert_eq!(
            *flushed.lock().unwrap(),
            [1],
            "the shutdown tick flushed the background work's count"
        );
        assert_eq!(buffer.0.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_tick_in_progress_within_its_deadline() {
        use crate::time::ToSpan;

        for complete in [true, false] {
            let entered = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let app = Application::configure()
                .replace_env(crate::config::Env::default())
                .with_config(|config, _| {
                    config.server.shutdown_timeout = Duration::from_millis(200).into();
                })
                .with_ticks({
                    let (entered, release, events) = (Arc::clone(&entered), Arc::clone(&release), Arc::clone(&events));
                    move |ticks, _| {
                        let held = Arc::clone(&events);
                        ticks
                            .every(1.hour(), move || {
                                let (entered, release, events) =
                                    (Arc::clone(&entered), Arc::clone(&release), Arc::clone(&held));
                                async move {
                                    entered.notify_one();
                                    release.notified().await;
                                    events.lock().unwrap().push("held");
                                }
                            })
                            .immediately();
                        ticks
                            .every(1.hour(), move || {
                                let events = Arc::clone(&events);
                                async move { events.lock().unwrap().push("final") }
                            })
                            .run_on_shutdown();
                    }
                })
                .create();
            let (stop, mut server) = serving(app);
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();

            stop.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!server.is_finished(), "a tick in progress holds the server open");
            if complete {
                release.notify_one();
            }
            let result = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
            if result.is_err() {
                server.abort();
            }
            result.expect("shutdown is bounded").unwrap().unwrap();
            let expected: &[&str] = if complete { &["held", "final"] } else { &[] };
            assert_eq!(*events.lock().unwrap(), expected);
        }
    }

    async fn probe(address: SocketAddr) -> std::io::Result<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut stream = tokio::net::TcpStream::connect(address).await?;
        stream
            .write_all(b"GET /ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response.lines().next().unwrap_or_default().to_owned())
    }

    #[tokio::test]
    async fn ready_answers_unavailable_while_the_server_keeps_accepting_requests_before_stopping() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .with_config(|config, _| config.server.shutdown_delay = Duration::from_millis(200).into())
            .with_routing(|routing, _| {
                routing.ready("/ready");
            })
            .create();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let observer = app.clone();
        let (stop, stopped_signal) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            app.serve_on(listener, &mut Console::captured(), async {
                let _ = stopped_signal.await;
            })
            .await
        });
        assert_eq!(probe(address).await.unwrap(), "HTTP/1.1 200 OK");

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !observer.shared.shutdown.is_draining() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        assert_eq!(probe(address).await.unwrap(), "HTTP/1.1 503 Service Unavailable");
        stopped(server).await.unwrap();
        assert!(
            probe(address).await.is_err(),
            "the server stops accepting connections after the delay"
        );
    }
}

use std::future::IntoFuture;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::console::{Command, Console, Signal, clap};
use laravel::container::Inject;
use laravel::testing::MakesConsoleRequests;

#[derive(Default)]
struct Worker {
    stopping: AtomicBool,
    received: AtomicUsize,
    signal_received: tokio::sync::Notify,
    completed: AtomicUsize,
    cleaned: AtomicBool,
    events: Mutex<Vec<String>>,
}

#[derive(clap::Parser)]
#[command(name = "work")]
struct Work {
    #[arg(long)]
    panic_callback: bool,
    #[arg(long, default_value_t = 0)]
    wait_for_signals: usize,
}

#[laravel::console::command]
impl Work {
    async fn handle(self, worker: Inject<Worker>, console: &mut Console) -> laravel::Result<()> {
        laravel::context::add("task", "work");
        let stop = worker.clone();
        let mut calls = 0;
        let panic_callback = self.panic_callback;
        self.trap([Signal::Interrupt, Signal::Interrupt], move |signal| {
            assert_eq!(signal, Signal::Interrupt);
            assert_eq!(laravel::context::get::<String>("task").unwrap(), "work");
            assert!(laravel::console::commands().find_subcommand("work").is_some());
            calls += 1;
            stop.received.fetch_add(1, Ordering::Relaxed);
            stop.events
                .lock()
                .unwrap()
                .push(format!("{}:{calls}", laravel::config().app.name));
            assert!(!panic_callback, "signal callback failed");
            stop.stopping.store(true, Ordering::Relaxed);
            stop.signal_received.notify_one();
        })?;
        let observer = worker.clone();
        self.trap(Signal::Interrupt, move |_| {
            observer.events.lock().unwrap().push("observer".into())
        })?;

        let mut progress = console.progress(3, "Working...")?;
        for _ in 0..3 {
            if worker.stopping.load(Ordering::Relaxed) {
                break;
            }
            tokio::task::yield_now().await;
            worker.completed.fetch_add(1, Ordering::Relaxed);
            progress.advance(1);
        }
        while worker.received.load(Ordering::Relaxed) < self.wait_for_signals {
            worker.signal_received.notified().await;
        }
        worker.cleaned.store(true, Ordering::Relaxed);
        progress.finish("Stopped cleanly.")?;
        Ok(())
    }
}

fn application(name: &str) -> Application {
    let name = name.to_owned();
    Application::configure()
        .with_env(Env::default())
        .with_config(move |config, _| config.app.name = name)
        .with_services(|services| {
            services.instance(Worker::default());
        })
        .with_commands(|commands, _| {
            commands.add::<Work>();
        })
        .create()
}

#[tokio::test]
async fn callbacks_run_in_context_and_finish_the_current_item_before_cleanup() {
    let app = application("First");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.command("work").sends_signal(Signal::Interrupt),
    )
    .await
    .unwrap();
    let _ = result
        .assert_successful()
        .assert_error_output_contains("Stopped cleanly.");
    let worker = app.resolve::<Worker>().await;
    assert_eq!(worker.completed.load(Ordering::Relaxed), 1);
    assert!(worker.cleaned.load(Ordering::Relaxed));
    assert_eq!(*worker.events.lock().unwrap(), ["First:1", "observer"]);
}

#[tokio::test]
async fn repeated_signals_call_mutable_callbacks_in_registration_order() {
    let app = application("Repeated");
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        app.command("work --wait-for-signals=2")
            .sends_signal(Signal::Interrupt)
            .sends_signal(Signal::Interrupt),
    )
    .await
    .unwrap()
    .assert_successful();
    assert_eq!(
        *app.resolve::<Worker>().await.events.lock().unwrap(),
        ["Repeated:1", "observer", "Repeated:2", "observer"]
    );
}

#[tokio::test]
async fn concurrent_invocations_receive_only_their_own_scripted_signals() {
    let first = application("First");
    let second = application("Second");
    let (first_result, second_result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            first.command("work").sends_signal(Signal::Interrupt).into_future(),
            second.command("work").into_future(),
        )
    })
    .await
    .unwrap();
    let _ = first_result.assert_successful();
    let _ = second_result.assert_successful();
    assert_eq!(first.resolve::<Worker>().await.completed.load(Ordering::Relaxed), 1);
    assert_eq!(second.resolve::<Worker>().await.completed.load(Ordering::Relaxed), 3);
    assert!(second.resolve::<Worker>().await.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn callback_panics_are_reported_as_command_failures() {
    let reports = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reports);
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Worker::default());
        })
        .with_commands(|commands, _| {
            commands.add::<Work>();
        })
        .with_exceptions(move |exceptions, _| {
            exceptions.report_all(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
            });
        })
        .create();
    let _ = app
        .command("work --panic-callback")
        .sends_signal(Signal::Interrupt)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("signal callback failed");
    assert_eq!(reports.load(Ordering::Relaxed), 1);
    assert!(!app.resolve::<Worker>().await.cleaned.load(Ordering::Relaxed));
}

#[derive(Default)]
struct Lifetime {
    dropped: Arc<AtomicUsize>,
    registered: tokio::sync::Notify,
    context: Mutex<Option<laravel::context::Context>>,
}

struct Capture(Arc<AtomicUsize>);

impl Drop for Capture {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(clap::Parser)]
#[command(name = "lifetime")]
struct CheckLifetime {
    ending: String,
}

#[laravel::console::command]
impl CheckLifetime {
    async fn handle(self, lifetime: Inject<Lifetime>) -> laravel::Result<()> {
        let capture = Capture(Arc::clone(&lifetime.dropped));
        let context = laravel::context::Context::current().unwrap();
        *lifetime.context.lock().unwrap() = Some(context.clone());
        self.trap(Signal::Interrupt, move |_| {
            let _ = (&capture, &context);
        })?;
        if self.ending == "error" {
            return Err(std::io::Error::other("handler failed").into());
        }
        if self.ending == "panic" {
            panic!("handler panicked");
        }
        if self.ending == "wait" {
            lifetime.registered.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

fn lifetime_application() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Lifetime::default());
        })
        .with_commands(|commands, _| {
            commands.add::<CheckLifetime>();
        })
        .create()
}

#[tokio::test]
async fn callbacks_and_captured_contexts_are_released_on_success_error_and_panic() {
    for ending in ["ok", "error", "panic"] {
        let app = lifetime_application();
        let expected = u8::from(ending != "ok");
        let _ = app.command_args(["lifetime", ending]).await.assert_exit_code(expected);
        let lifetime = app.resolve::<Lifetime>().await;
        assert_eq!(lifetime.dropped.load(Ordering::Relaxed), 1);
        let context = lifetime.context.lock().unwrap().take().unwrap();
        context
            .scope(async {
                let error = CheckLifetime { ending: "ok".into() }
                    .trap(Signal::Interrupt, |_| {})
                    .unwrap_err();
                assert!(error.to_string().contains("finished"));
            })
            .await;
    }
}

#[tokio::test]
async fn cancelling_the_command_future_releases_its_callbacks() {
    let app = lifetime_application();
    let lifetime = app.resolve::<Lifetime>().await;
    let task = tokio::spawn(app.command("lifetime wait").into_future());
    tokio::time::timeout(Duration::from_secs(5), lifetime.registered.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(lifetime.dropped.load(Ordering::Relaxed), 1);
    lifetime.context.lock().unwrap().take();
}

#[derive(clap::Parser)]
#[command(name = "nested")]
struct Nested;

#[laravel::console::command]
impl Nested {
    async fn handle(self, app: &Application, worker: Inject<Worker>) -> laravel::Result<()> {
        self.trap(Signal::Interrupt, move |_| {
            worker.events.lock().unwrap().push("parent".into())
        })?;
        let _ = app
            .command("work")
            .sends_signal(Signal::Interrupt)
            .await
            .assert_successful();
        Ok(())
    }
}

#[tokio::test]
async fn nested_commands_own_their_signal_registrations() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Worker::default());
        })
        .with_commands(|commands, _| {
            commands.add::<Work>().add::<Nested>();
        })
        .create();
    let _ = tokio::time::timeout(Duration::from_secs(5), app.command("nested"))
        .await
        .unwrap()
        .assert_successful();
    assert!(
        !app.resolve::<Worker>()
            .await
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "parent")
    );
}

#[cfg(unix)]
#[derive(clap::Parser)]
#[command(name = "unix-signals")]
struct UnixSignals {
    #[arg(long)]
    invalid: Option<i32>,
}

#[cfg(unix)]
#[laravel::console::command]
impl UnixSignals {
    async fn handle(self, worker: Inject<Worker>) -> laravel::Result<()> {
        if let Some(number) = self.invalid {
            self.trap(Signal::Unix(number), |_| {})?;
            return Ok(());
        }
        let observed = worker.clone();
        self.trap([Signal::Hangup, Signal::Terminate], move |signal| {
            observed.events.lock().unwrap().push(format!("{signal:?}"));
            if signal == Signal::Terminate {
                observed.stopping.store(true, Ordering::Relaxed);
            }
        })?;
        while !worker.stopping.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn unix_application() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Worker::default());
        })
        .with_commands(|commands, _| {
            commands.add::<UnixSignals>();
        })
        .create()
}

#[cfg(unix)]
#[tokio::test]
async fn multiple_unix_signals_and_raw_numbers_reach_the_same_callback() {
    let app = unix_application();
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        app.command("unix-signals")
            .sends_signal(Signal::Hangup)
            .sends_signal(Signal::Unix(signal_hook::consts::SIGTERM)),
    )
    .await
    .unwrap()
    .assert_successful();
    assert_eq!(
        *app.resolve::<Worker>().await.events.lock().unwrap(),
        ["Hangup", "Terminate"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unsupported_and_forbidden_signals_are_errors_even_in_captured_tests() {
    let app = unix_application();
    for number in [
        -1,
        0,
        i32::MAX,
        signal_hook::consts::SIGKILL,
        signal_hook::consts::SIGSTOP,
        signal_hook::consts::SIGSEGV,
    ] {
        let _ = app
            .command_args(["unix-signals", &format!("--invalid={number}")])
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("Cannot trap signal");
    }
}

#[derive(clap::Parser)]
#[command(name = "reentrant")]
struct Reentrant;

#[laravel::console::command]
impl Reentrant {
    async fn handle(self, worker: Inject<Worker>) -> laravel::Result<()> {
        let observed = worker.clone();
        let mut registered = false;
        self.trap(Signal::Interrupt, move |_| {
            observed.events.lock().unwrap().push("outer".into());
            if !registered {
                registered = true;
                let inner = observed.clone();
                Reentrant
                    .trap(Signal::Interrupt, move |_| {
                        inner.events.lock().unwrap().push("inner".into());
                        inner.stopping.store(true, Ordering::Relaxed);
                    })
                    .unwrap();
            }
        })?;
        while !worker.stopping.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    }
}

#[tokio::test]
async fn callbacks_can_register_additional_traps_without_reentrancy_locks() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Worker::default());
        })
        .with_commands(|commands, _| {
            commands.add::<Reentrant>();
        })
        .create();
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        app.command("reentrant")
            .sends_signal(Signal::Interrupt)
            .sends_signal(Signal::Interrupt),
    )
    .await
    .unwrap()
    .assert_successful();
    assert_eq!(
        *app.resolve::<Worker>().await.events.lock().unwrap(),
        ["outer", "outer", "inner"]
    );
}

#[derive(clap::Parser)]
#[command(name = "invalid-trap")]
struct InvalidTrap;

#[laravel::console::command]
impl InvalidTrap {
    async fn handle(self) -> laravel::Result<()> {
        self.trap([], |_| {})?;
        Ok(())
    }
}

#[tokio::test]
async fn empty_traps_are_registration_errors() {
    let _ = Application::configure()
        .with_env(Env::default())
        .with_commands(|commands, _| {
            commands.add::<InvalidTrap>();
        })
        .create()
        .command("invalid-trap")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("at least one signal");
}

#[test]
#[should_panic(expected = "Command::trap()")]
fn traps_require_a_command_invocation() {
    Reentrant.trap(Signal::Interrupt, |_| {}).unwrap();
}

#[tokio::test]
#[should_panic(expected = "Command::trap()")]
async fn application_scopes_do_not_allow_command_traps() {
    application("Scope")
        .scope(async {
            Reentrant.trap(Signal::Interrupt, |_| {}).unwrap();
        })
        .await;
}

#[tokio::test]
#[should_panic(expected = "did not trap these scripted signals")]
async fn unused_signals_fail_tests_even_when_the_command_succeeds() {
    let _ = application("Unused")
        .command("list")
        .sends_signal(Signal::Interrupt)
        .await
        .assert_successful();
}

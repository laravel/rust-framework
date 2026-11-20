use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::mpsc;

use super::Console;

/// An operating-system signal a command can trap.
///
/// `Interrupt` is Ctrl+C on Unix and Windows. Other named signals are Unix-only.
///
/// ```
/// use laravel::console::Signal;
/// let signal = Signal::Interrupt;
/// # assert_eq!(signal, Signal::Interrupt);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Signal {
    /// Ctrl+C, which is `SIGINT` on Unix.
    Interrupt,
    /// A termination request, `SIGTERM`, commonly sent by process managers.
    #[cfg(unix)]
    Terminate,
    /// A terminal hangup, `SIGHUP`, also commonly used to request a reload.
    #[cfg(unix)]
    Hangup,
    /// A quit request, `SIGQUIT`.
    #[cfg(unix)]
    Quit,
    /// The first application-defined signal, `SIGUSR1`.
    #[cfg(unix)]
    User1,
    /// The second application-defined signal, `SIGUSR2`.
    #[cfg(unix)]
    User2,
    /// Another Unix signal number. Unsupported or uncatchable signals fail registration.
    /// Numbers matching a named signal are delivered as that named variant.
    #[cfg(unix)]
    Unix(i32),
}

impl Signal {
    #[cfg(unix)]
    #[doc(hidden)]
    pub const fn number(self) -> i32 {
        use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2};
        match self {
            Self::Interrupt => SIGINT,
            Self::Terminate => SIGTERM,
            Self::Hangup => SIGHUP,
            Self::Quit => SIGQUIT,
            Self::User1 => SIGUSR1,
            Self::User2 => SIGUSR2,
            Self::Unix(number) => number,
        }
    }

    const fn canonical(self) -> Self {
        #[cfg(unix)]
        {
            use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2};
            match self.number() {
                SIGINT => Self::Interrupt,
                SIGTERM => Self::Terminate,
                SIGHUP => Self::Hangup,
                SIGQUIT => Self::Quit,
                SIGUSR1 => Self::User1,
                SIGUSR2 => Self::User2,
                number => Self::Unix(number),
            }
        }
        #[cfg(not(unix))]
        self
    }

    fn validate(self) -> io::Result<()> {
        #[cfg(unix)]
        {
            let number = self.number();
            if signal_hook::consts::FORBIDDEN.contains(&number) || signal_hook::low_level::signal_name(number).is_none()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("can't trap signal {number}"),
                ));
            }
        }
        Ok(())
    }
}

/// One or more signals accepted by [`Console::trap`].
///
/// Pass a signal, an array, a vector or a slice directly to `trap`.
///
/// ```
/// use laravel::console::{Signal, Signals};
/// let signals: Signals = [Signal::Interrupt].into();
/// # let _ = signals;
/// ```
#[derive(Debug)]
pub struct Signals(Vec<Signal>);

impl From<Signal> for Signals {
    fn from(signal: Signal) -> Self {
        Self(vec![signal])
    }
}

impl<const N: usize> From<[Signal; N]> for Signals {
    fn from(signals: [Signal; N]) -> Self {
        Self(signals.into())
    }
}

impl From<Vec<Signal>> for Signals {
    fn from(signals: Vec<Signal>) -> Self {
        Self(signals)
    }
}

impl From<&[Signal]> for Signals {
    fn from(signals: &[Signal]) -> Self {
        Self(signals.into())
    }
}

impl<const N: usize> From<&[Signal; N]> for Signals {
    fn from(signals: &[Signal; N]) -> Self {
        Self(signals.to_vec())
    }
}

type Callback = Box<dyn FnMut(Signal) + Send>;

struct Registration {
    signals: Vec<Signal>,
    listeners: Vec<Listener>,
    callback: Callback,
}

/// Send a console's registrations to its command's signal scope.
#[derive(Debug)]
pub(crate) struct Callbacks(mpsc::UnboundedSender<Registration>);

impl Default for Callbacks {
    /// A console's callbacks before its command runs, which no scope receives.
    fn default() -> Self {
        Self(mpsc::unbounded_channel().0)
    }
}

impl Callbacks {
    fn register(
        &self,
        captured: bool,
        signals: Signals,
        callback: impl FnMut(Signal) + Send + 'static,
    ) -> io::Result<()> {
        let mut unique = HashSet::new();
        let signals: Vec<_> = signals
            .0
            .into_iter()
            .map(Signal::canonical)
            .filter(|signal| unique.insert(*signal))
            .collect();
        if signals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a trap requires at least one signal",
            ));
        }

        for signal in &signals {
            signal.validate()?;
        }

        let listeners = if captured {
            Vec::new()
        } else {
            signals.iter().copied().map(Listener::new).collect::<io::Result<_>>()?
        };

        self.0
            .send(Registration {
                signals,
                listeners,
                callback: Box::new(callback),
            })
            .map_err(|_| finished())
    }
}

fn finished() -> io::Error {
    io::Error::other("can't register a trap after the command has finished")
}

type Received = io::Result<(Signal, Listener)>;

#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct ScriptedSignals(Arc<Mutex<VecDeque<Signal>>>);

impl ScriptedSignals {
    #[doc(hidden)]
    pub fn expect(&self, signals: Vec<Signal>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = signals.into_iter().map(Signal::canonical).collect();
    }

    #[doc(hidden)]
    pub fn unmet(&self) -> Option<String> {
        let remaining = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();

        (!remaining.is_empty()).then(|| format!("the command didn't trap these scripted signals: {remaining:?}"))
    }

    fn queued(&self) -> Vec<Signal> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .collect()
    }

    fn pop(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
    }
}

pub(crate) struct SignalScope {
    receiver: mpsc::UnboundedReceiver<Registration>,
    callbacks: Vec<Registration>,
    listening: HashSet<Signal>,
    listeners: FuturesUnordered<BoxFuture<'static, Received>>,
    scripted: ScriptedSignals,
}

impl SignalScope {
    /// Start receiving the console's registrations, replacing those of any earlier command.
    pub(crate) fn new(console: &mut Console) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        console.traps = Callbacks(sender);
        Self {
            receiver,
            callbacks: Vec::new(),
            listening: HashSet::new(),
            listeners: FuturesUnordered::new(),
            scripted: console.signals.clone(),
        }
    }

    pub(crate) async fn run<F: Future>(mut self, future: F) -> crate::Result<F::Output> {
        tokio::select! {
            biased;
            output = future => Ok(output),
            error = self.dispatch() => Err(error.into()),
        }
    }

    async fn dispatch(&mut self) -> io::Error {
        loop {
            while let Ok(registration) = self.receiver.try_recv() {
                self.add(registration);
            }

            if let Some((&signal, later)) = self.scripted.queued().split_first() {
                if self.traps(signal) {
                    self.scripted.pop();
                    self.call(signal);
                    tokio::task::yield_now().await;
                    continue;
                }
                // Scripted signals arrive in order, so the trapped one would wait forever...
                if let Some(trapped) = later.iter().find(|later| self.traps(**later)) {
                    return io::Error::other(format!(
                        "the command doesn't trap the scripted signal {signal:?}, which is sent before {trapped:?}"
                    ));
                }
            }

            tokio::select! {
                registration = self.receiver.recv() => {
                    let Some(registration) = registration else {
                        return io::Error::other("the command's signal registration channel closed");
                    };
                    self.add(registration);
                }
                received = self.listeners.next(), if !self.listeners.is_empty() => {
                    match received.expect("a listener is present") {
                        Ok((signal, listener)) => {
                            self.call(signal);
                            self.listeners.push(Box::pin(listener.receive()));
                        }
                        Err(error) => return error,
                    }
                }
            }
        }
    }

    fn add(&mut self, mut registration: Registration) {
        for listener in registration.listeners.drain(..) {
            if self.listening.insert(listener.signal) {
                self.listeners.push(Box::pin(listener.receive()));
            }
        }
        self.callbacks.push(registration);
    }

    fn traps(&self, signal: Signal) -> bool {
        self.callbacks
            .iter()
            .any(|registration| registration.signals.contains(&signal))
    }

    fn call(&mut self, signal: Signal) {
        for registration in &mut self.callbacks {
            if registration.signals.contains(&signal) {
                (registration.callback)(signal);
            }
        }
    }
}

/// A Tokio receiver whose lifetime also controls the untrapped signal fallback.
pub(crate) struct Listener {
    signal: Signal,
    #[cfg(unix)]
    receiver: tokio::signal::unix::Signal,
    #[cfg(unix)]
    _lease: unix::Lease,
    #[cfg(windows)]
    receiver: tokio::signal::windows::CtrlC,
}

impl Listener {
    pub(crate) fn new(signal: Signal) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let lease = unix::Lease::acquire(signal.number())?;
            let receiver = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(signal.number()))?;
            Ok(Self {
                signal,
                receiver,
                _lease: lease,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                signal,
                receiver: tokio::signal::windows::ctrl_c()?,
            })
        }
        #[cfg(not(any(unix, windows)))]
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "signal traps aren't supported on this platform",
        ))
    }

    pub(crate) async fn receive(mut self) -> Received {
        #[cfg(any(unix, windows))]
        if self.receiver.recv().await.is_none() {
            return Err(io::Error::other("the operating-system signal listener closed"));
        }
        #[cfg(not(any(unix, windows)))]
        std::future::pending::<()>().await;
        Ok((self.signal, self))
    }
}

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    struct Entry {
        subscribers: usize,
        default: Arc<AtomicBool>,
    }

    fn entries() -> &'static Mutex<HashMap<i32, Entry>> {
        static ENTRIES: OnceLock<Mutex<HashMap<i32, Entry>>> = OnceLock::new();
        ENTRIES.get_or_init(Mutex::default)
    }

    pub(super) struct Lease(i32);

    impl Lease {
        pub(super) fn acquire(number: i32) -> io::Result<Self> {
            let mut entries = entries().lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = entries.get_mut(&number) {
                entry.subscribers += 1;
                entry.default.store(false, Ordering::SeqCst);
            } else {
                let default = Arc::new(AtomicBool::new(false));
                // Tokio retains OS handlers, so restore untrapped signals between commands and runtimes...
                signal_hook::flag::register_conditional_default(number, Arc::clone(&default))?;
                entries.insert(
                    number,
                    Entry {
                        subscribers: 1,
                        default,
                    },
                );
            }
            Ok(Self(number))
        }
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            let mut entries = entries().lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = entries.get_mut(&self.0) {
                entry.subscribers -= 1;
                entry.default.store(entry.subscribers == 0, Ordering::SeqCst);
            }
        }
    }
}

impl Console {
    /// Register a synchronous callback for one or more signals during this command.
    ///
    /// Callbacks run on the command's task, in its application context, whenever it yields, so a
    /// slow callback delays the command. Have it request a stop, and finish the work in the
    /// command. Multiple traps are
    /// additive, and each matching callback receives the signal in registration order. A trapped
    /// signal doesn't stop the command or change its exit status, and the operating system may
    /// coalesce repeated signals. A callback that panics fails the command like a panic in the
    /// command itself. Registrations end when the command returns, fails, panics or is cancelled.
    ///
    /// A prompt still cancels on Ctrl+C when a trap handles [`Signal::Interrupt`], so register
    /// traps after your prompts. Tests deliver only the signals that
    /// [`TestCommand::sends_signal`](crate::testing::TestCommand::sends_signal) supplies.
    ///
    /// ```no_run
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicBool, Ordering};
    /// use laravel::console::{Console, Signal, command};
    ///
    /// /// Process pending jobs until stopped.
    /// #[command("work")]
    /// async fn work(console: &mut Console) -> laravel::Result<()> {
    ///     let stopping = Arc::new(AtomicBool::new(false));
    ///     let stop = Arc::clone(&stopping);
    ///     console.trap([Signal::Interrupt, Signal::Terminate], move |_| stop.store(true, Ordering::Relaxed))?;
    ///
    ///     while !stopping.load(Ordering::Relaxed) {
    ///         tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ///     }
    ///
    ///     Ok(())
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an empty signal selection, an unsupported or uncatchable signal, or an OS
    /// registration failure.
    pub fn trap(
        &self,
        signals: impl Into<Signals>,
        callback: impl FnMut(Signal) + Send + 'static,
    ) -> std::io::Result<()> {
        self.traps.register(self.is_captured(), signals.into(), callback)
    }

    /// Return a future that completes on Ctrl+C or, on Unix, `SIGTERM`.
    ///
    /// The future doesn't borrow the console, so create it before you start a spinner or progress
    /// bar, and use it around async work after your prompts. In tests, which install no signal
    /// handlers, it never completes. To run a callback on a signal instead, use
    /// [`trap`](Self::trap).
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<u8> {
    /// let shutdown = console.shutdown();
    /// let spinner = console.spinner("Working...")?;
    /// tokio::select! {
    ///     () = shutdown => {
    ///         spinner.cancel("Cancelled.")?;
    ///         return Ok(130);
    ///     }
    ///     () = async { /* Work here. */ } => spinner.finish("Done.")?,
    /// }
    /// # Ok(0) }
    /// ```
    pub fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        let captured = self.is_captured();
        async move {
            if captured {
                std::future::pending::<()>().await;
            } else {
                shutdown_signal().await;
            }
        }
    }
}

#[doc(hidden)]
pub fn trap_stop(console: &Console) -> std::io::Result<tokio::sync::watch::Receiver<bool>> {
    let mut signals = vec![Signal::Interrupt];
    #[cfg(unix)]
    signals.push(Signal::Terminate);

    let (stop, stopping) = tokio::sync::watch::channel(false);
    console.trap(signals, move |_| {
        stop.send_replace(true);
    })?;
    Ok(stopping)
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command as Process, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::Application;
    use crate::config::Env;
    use crate::console::{Console, clap};
    use crate::container::Inject;

    #[derive(Default)]
    struct Events {
        seen: Mutex<Vec<Signal>>,
        ready: tokio::sync::Notify,
    }

    #[derive(clap::Parser)]
    #[command(name = "signals")]
    struct SignalCommand {
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        fail: bool,
    }

    #[crate::console::command]
    impl SignalCommand {
        async fn handle(self, events: Inject<Events>, console: &mut Console) -> crate::Result<()> {
            let observed = events.clone();
            console.trap(
                [Signal::Hangup, Signal::Unix(signal_hook::consts::SIGUSR1)],
                move |signal| {
                    assert_eq!(crate::config().app.name, "Signal child");
                    assert!(crate::console::commands().find_subcommand("signals").is_some());
                    observed.seen.lock().unwrap().push(signal);
                    observed.ready.notify_one();
                },
            )?;
            if self.fail {
                return Err(io::Error::other("command failed").into());
            }
            if self.wait {
                events.ready.notify_one();
                std::future::pending::<()>().await;
            }
            signal_hook::low_level::raise(signal_hook::consts::SIGHUP)?;
            signal_hook::low_level::raise(signal_hook::consts::SIGUSR1)?;
            while events.seen.lock().unwrap().len() < 2 {
                events.ready.notified().await;
            }
            Ok(())
        }
    }

    fn app() -> Application {
        Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| config.app.name = "Signal child".into())
            .with_services(|services| {
                services.instance(Events::default());
            })
            .with_commands(|commands, _| {
                commands.add::<SignalCommand>();
            })
            .create()
    }

    // Real signals are confined to child processes, never the test runner...
    #[test]
    fn os_signal_child() {
        let Ok(case) = std::env::var("OMEGA_SIGNAL_CHILD") else {
            return;
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let app = app();
            if case == "cancelled" {
                let events = app.resolve::<Events>().await;
                let task = tokio::spawn(async move {
                    app.run_command(
                        "child".into(),
                        vec!["signals".into(), "--wait".into()],
                        &mut Console::terminal(),
                    )
                    .await
                });
                events.ready.notified().await;
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                let existing = if case == "shared" {
                    Some(Listener::new(Signal::User1).unwrap())
                } else {
                    None
                };
                let mut arguments = vec![OsString::from("signals")];
                if case == "failed" {
                    arguments.push("--fail".into());
                }
                let code = app
                    .run_command("child".into(), arguments, &mut Console::terminal())
                    .await;
                assert_eq!(code, u8::from(case == "failed"));
                if case != "failed" {
                    let events = app.resolve::<Events>().await;
                    let seen = events.seen.lock().unwrap();
                    assert!(seen.contains(&Signal::Hangup));
                    assert!(seen.contains(&Signal::User1));
                }
                if case == "shared" {
                    signal_hook::low_level::raise(signal_hook::consts::SIGUSR1).unwrap();
                    let (signal, _listener) = existing.unwrap().receive().await.unwrap();
                    assert_eq!(signal, Signal::User1);
                }
            }
        });
        drop(runtime);
        if case != "handled" && case != "shared" {
            signal_hook::low_level::raise(signal_hook::consts::SIGUSR1).unwrap();
            panic!("An untrapped signal must retain its default action");
        }
    }

    #[test]
    fn real_signals_dispatch_and_untrapped_signals_keep_their_default_action() {
        for case in ["handled", "shared", "finished", "failed", "cancelled"] {
            let mut child = Process::new(std::env::current_exe().unwrap())
                .args(["--exact", "console::signals::tests::os_signal_child", "--nocapture"])
                .env("OMEGA_SIGNAL_CHILD", case)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    let output = child.wait_with_output().unwrap();
                    panic!("Signal child {case} timed out: {output:?}");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            if case == "handled" || case == "shared" {
                assert!(output.status.success(), "{case}: {output:?}");
            } else {
                assert_eq!(
                    output.status.signal(),
                    Some(signal_hook::consts::SIGUSR1),
                    "{case}: {output:?}"
                );
            }
        }
    }
}

/// Wait for Ctrl+C, or for `SIGTERM` on platforms with signals.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    let interrupt = async {
        if let Ok(interrupt) = Listener::new(Signal::Interrupt) {
            let _ = interrupt.receive().await;
        }
    };

    #[cfg(not(unix))]
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match Listener::new(Signal::Terminate) {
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

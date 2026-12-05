//! Reloading the server on Unix without refusing or dropping a connection.
//!
//! Process managers, such as Supervisor and systemd, track the server by the ID of the process they
//! started, so that process serves until the first reload and stays alive after it. On `SIGUSR2`,
//! it starts the binary again, as the process was started, and passes the new server its listening
//! socket and one end of a control connection. The new server boots, writes a byte to the control
//! connection, and starts accepting connections. The first process then writes a byte back to the
//! previous server, which hands over: it stops accepting, closes each connection after its next
//! response, and then stops as it does on `SIGTERM`. If the new server exits, or doesn't start in
//! time, the previous one keeps serving.
//!
//! The kernel keeps one queue of connections for the socket, so a connection waits there until one
//! of the servers accepts it, and none is refused while they change places. The first process holds
//! the socket for the next reload, stops the current server by closing its control connection when
//! the process manager stops the first process, and exits once every server it started has exited.
//! A server whose control connection closes without a byte stops, so none outlives the first
//! process.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsFd as _, AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::ExitStatus;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::future::{BoxFuture, FusedFuture as _, FutureExt as _};
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::time::Instant;

use super::Application;
use super::connections::Stop;
use crate::console::Console;
use crate::console::ConsoleInternals as _;
use crate::console::signals::{Listener, Signal};

/// Where the server writes its process ID, in the `storage` directory, for `reload` to signal.
pub(super) const PID_FILE: &str = "logs/server.pid";

/// The variable that passes a new server its parent's process ID, the listening socket, and the
/// control connection.
const HANDOFF: &str = "LARAVEL_SERVER_HANDOFF";

/// How long a new server may take to boot before the reload fails.
const STARTING: Duration = Duration::from_secs(60);

/// The environment the process started with, before `run` exported `.env` into it.
static ENVIRONMENT: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// Remember the environment before `run` exports `.env`, so a new server reads `.env` again instead
/// of inheriting the values this process read. Also keep the descriptors a reloading server passed
/// from the programs that this process starts while it boots.
pub(super) fn prepare() {
    let _ = ENVIRONMENT.set(std::env::vars_os().filter(|(key, _)| key != HANDOFF).collect());

    if let Some((listener, control)) = handed_off() {
        let _ = close_on_exec(listener, true);
        let _ = close_on_exec(control, true);
    }
}

/// Serve the application on `listener` until Ctrl+C or `SIGTERM`, reloading it on `SIGUSR2`.
pub(super) async fn serve(app: Application, listener: TcpListener, console: &mut Console) -> io::Result<()> {
    let reloader = Reloader::new(&app, &listener)?;
    let (stop, stopping) = tokio::sync::oneshot::channel();
    let serving = app.serve_on(listener, console, async { stopping.await.unwrap_or(Stop::Now) });

    reloader.run(serving, stop).await
}

/// The listening socket and control connection that a reloading server passed to this process.
pub(super) struct Handoff {
    listener: TcpListener,
    control: UnixStream,
}

impl Handoff {
    /// Take the listening socket and control connection that a reloading server passed to this
    /// process, if it's a new server that hasn't taken them yet.
    pub(super) fn take() -> io::Result<Option<Self>> {
        static TAKEN: AtomicBool = AtomicBool::new(false);

        let Some((listener, control)) = handed_off() else {
            return Ok(None);
        };
        if TAKEN.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }

        // SAFETY: the parent passed these descriptors to this process, which takes them once...
        let (listener, control) = unsafe { (OwnedFd::from_raw_fd(listener), OwnedFd::from_raw_fd(control)) };
        close_on_exec(listener.as_raw_fd(), true)?;
        close_on_exec(control.as_raw_fd(), true)?;
        let listener = std::net::TcpListener::from(listener);
        listener.set_nonblocking(true)?;
        let control = std::os::unix::net::UnixStream::from(control);
        control.set_nonblocking(true)?;

        Ok(Some(Self {
            listener: TcpListener::from_std(listener)?,
            control: UnixStream::from_std(control)?,
        }))
    }

    /// Tell the reloading server that this one has booted, and return the listener and a future
    /// that completes when the reloading server stops this one, or exits.
    pub(super) async fn serve(mut self) -> io::Result<(TcpListener, impl Future<Output = Stop> + Send + 'static)> {
        // The first process reloads, so this one ignores the `SIGUSR2` that its group may receive...
        let reload = Listener::new(Signal::User2)?;
        self.control.write_all(b"1").await?;

        let mut control = self.control;
        let stopped = async move {
            let _reload = reload;
            // A byte means a new server has taken over, while the connection closing without one means stop...
            match control.read(&mut [0; 1]).await {
                Ok(1) => Stop::Handover,
                _ => Stop::Now,
            }
        };

        Ok((self.listener, stopped))
    }
}

/// The first process, which serves until a reload and starts the servers that replace it.
struct Reloader {
    socket: OwnedFd,
    program: OsString,
    arguments: Vec<OsString>,
    directory: Option<PathBuf>,
    signals: Signals,
    output: Console,
    _pid_file: Option<PidFile>,
}

impl Reloader {
    fn new(app: &Application, listener: &TcpListener) -> io::Result<Self> {
        // The path the process started from, rather than `current_exe`, names the binary a deploy put there...
        let mut arguments = std::env::args_os();
        let program = match arguments.next() {
            Some(program) => program,
            None => std::env::current_exe()?.into_os_string(),
        };

        let mut output = Console::terminal();
        let path = app.config().app.storage_path(PID_FILE);
        // A server that can't write the file still reloads on `SIGUSR2`...
        let pid_file = PidFile::create(&path).unwrap_or_else(|error| {
            output.warn(format!(
                "`reload` can't find this server, because writing `{}` failed: {error}",
                path.display()
            ));
            None
        });

        Ok(Self {
            socket: listener.as_fd().try_clone_to_owned()?,
            program,
            arguments: arguments.collect(),
            directory: working_directory(),
            signals: Signals::trap()?,
            output,
            _pid_file: pid_file,
        })
    }

    async fn run(
        mut self,
        serving: impl Future<Output = io::Result<()>>,
        stop: tokio::sync::oneshot::Sender<Stop>,
    ) -> io::Result<()> {
        let mut serving = pin!(serving.fuse());
        let mut stop = Some(stop);
        let mut current: Option<Server> = None;
        let mut starting: Option<Starting> = None;
        let mut again = false;
        let mut stopping = FuturesUnordered::new();
        let mut result = Ok(());

        loop {
            tokio::select! {
                served = &mut serving, if !serving.is_terminated() => {
                    result = served;
                    // This process stopped serving without handing over, so the server has stopped...
                    if current.is_none() {
                        break;
                    }
                }
                signal = self.signals.next() => match signal? {
                    Signal::User2 if starting.is_some() => {
                        again = true;
                        self.output.info("A reload is in progress. Another will follow it.");
                    }
                    Signal::User2 => starting = self.start(),
                    _ => break,
                },
                started = ready(&mut starting) => {
                    let Some(next) = starting.take() else { continue };
                    match started {
                        Ok(()) => {
                            self.output.success(format!("Reloaded. Process {} is serving.", next.id));
                            match current.replace(next.into_server()) {
                                Some(previous) => stopping.push(previous.stop(Stop::Handover)),
                                None => {
                                    if let Some(stop) = stop.take() {
                                        let _ = stop.send(Stop::Handover);
                                    }
                                }
                            }
                        }
                        Err(reason) => self.output.error(format!(
                            "The reload failed: process {} {reason}. The previous server keeps serving.",
                            next.id
                        )),
                    }
                    if std::mem::take(&mut again) {
                        starting = self.start();
                    }
                }
                status = exited(&mut current) => {
                    let id = current.take().map_or(0, |server| server.id);
                    // A server stops cleanly when its group gets `SIGTERM`, as under systemd, so this process stops with it...
                    if !status.as_ref().is_ok_and(ExitStatus::success) {
                        result = Err(io::Error::other(format!(
                            "the server, process {id}, stopped unexpectedly: {}",
                            describe(status)
                        )));
                    }
                    break;
                }
                () = stopping.select_next_some(), if !stopping.is_empty() => {}
            }
        }

        // Signals act as they did before the server started, so a second Ctrl+C stops it at once...
        drop(self.signals);
        if let Some(stop) = stop.take() {
            let _ = stop.send(Stop::Now);
        }
        if let Some(server) = current.take() {
            stopping.push(server.stop(Stop::Now));
        }
        if let Some(next) = starting.take() {
            stopping.push(next.stop());
        }
        let served = async {
            if !serving.is_terminated() {
                result = serving.await;
            }
        };
        tokio::join!(served, async { while stopping.next().await.is_some() {} });

        result
    }

    /// Start the binary again with the listening socket, or report why it couldn't start.
    fn start(&mut self) -> Option<Starting> {
        match self.spawn() {
            Ok(starting) => {
                self.output
                    .info(format!("Reloading. Starting process {}.", starting.id));
                Some(starting)
            }
            Err(error) => {
                self.output.error(format!(
                    "The reload failed: `{}` couldn't start: {error}. The previous server keeps serving.",
                    Path::new(&self.program).display()
                ));
                None
            }
        }
    }

    fn spawn(&self) -> io::Result<Starting> {
        let (control, theirs) = std::os::unix::net::UnixStream::pair()?;
        let (socket, passed) = (self.socket.as_raw_fd(), theirs.as_raw_fd());

        let mut command = Command::new(&self.program);
        command.args(&self.arguments);
        if let Some(directory) = &self.directory {
            command.current_dir(directory);
        }
        if let Some(environment) = ENVIRONMENT.get() {
            command
                .env_clear()
                .envs(environment.iter().map(|(key, value)| (key, value)));
        }
        command.env(HANDOFF, format!("{} {socket} {passed}", std::process::id()));
        // SAFETY: the closure runs between `fork` and `exec`, and only calls `fcntl`, which is async-signal-safe...
        unsafe {
            command.pre_exec(move || {
                close_on_exec(socket, false)?;
                close_on_exec(passed, false)
            });
        }
        let process = command.spawn()?;
        drop(theirs);
        control.set_nonblocking(true)?;

        Ok(Starting {
            id: process.id().unwrap_or_default(),
            process,
            control: UnixStream::from_std(control)?,
            deadline: Instant::now() + STARTING,
        })
    }
}

/// A new server that hasn't said it has booted yet.
struct Starting {
    id: u32,
    process: Child,
    control: UnixStream,
    deadline: Instant,
}

impl Starting {
    /// Wait until the server says it has booted, or return how it failed.
    async fn ready(&mut self) -> Result<(), String> {
        let mut byte = [0; 1];
        tokio::select! {
            read = self.control.read(&mut byte) => match read {
                Ok(1) => Ok(()),
                // The server closed the connection without booting, so it's exiting...
                _ => Err(describe(self.process.wait().await)),
            },
            status = self.process.wait() => Err(describe(status)),
            () = tokio::time::sleep_until(self.deadline) => {
                let _ = self.process.kill().await;
                Err(format!("didn't start within {}s", STARTING.as_secs()))
            }
        }
    }

    fn into_server(self) -> Server {
        Server {
            id: self.id,
            process: self.process,
            control: self.control,
        }
    }

    /// Stop the server, which exits if it's still booting.
    fn stop(mut self) -> BoxFuture<'static, ()> {
        if let Ok(id) = i32::try_from(self.id) {
            // SAFETY: `kill` takes plain integers, and the ID is our unreaped child's...
            unsafe { libc::kill(id, libc::SIGTERM) };
        }
        async move {
            let _ = self.process.wait().await;
        }
        .boxed()
    }
}

/// A server that this process started, which serves until it's replaced or stopped.
struct Server {
    id: u32,
    process: Child,
    control: UnixStream,
}

impl Server {
    /// Stop the server, or have it hand over to the server that replaces it.
    fn stop(self, stop: Stop) -> BoxFuture<'static, ()> {
        let Self {
            mut process, control, ..
        } = self;
        if let Stop::Handover = stop {
            let _ = control.try_write(b"1");
        }
        // Closing the connection stops the server without a signal, which the process manager may also send it...
        drop(control);
        async move {
            let _ = process.wait().await;
        }
        .boxed()
    }
}

async fn ready(starting: &mut Option<Starting>) -> Result<(), String> {
    match starting {
        Some(starting) => starting.ready().await,
        None => std::future::pending().await,
    }
}

async fn exited(current: &mut Option<Server>) -> io::Result<ExitStatus> {
    match current {
        Some(server) => server.process.wait().await,
        None => std::future::pending().await,
    }
}

fn describe(status: io::Result<ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt as _;

    match status {
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("exited with status {code}"),
            (None, Some(signal)) => format!("was stopped by signal {signal}"),
            (None, None) => "exited".to_owned(),
        },
        Err(error) => format!("couldn't be waited for: {error}"),
    }
}

/// The signals that the first process handles while it serves.
struct Signals(FuturesUnordered<BoxFuture<'static, io::Result<(Signal, Listener)>>>);

impl Signals {
    fn trap() -> io::Result<Self> {
        let listeners = FuturesUnordered::new();
        for signal in [Signal::User2, Signal::Terminate, Signal::Interrupt] {
            listeners.push(Listener::new(signal)?.receive().boxed());
        }

        Ok(Self(listeners))
    }

    async fn next(&mut self) -> io::Result<Signal> {
        let (signal, listener) = self.0.select_next_some().await?;
        self.0.push(listener.receive().boxed());
        Ok(signal)
    }
}

/// The working directory by the path that started the process, from `PWD`, when that path still
/// names it.
///
/// A deploy that switches a symlink to a new release leaves this process in the previous release,
/// because the operating system resolves the working directory once. Starting a new server from
/// the path follows the symlink to the release it points to now.
fn working_directory() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;

    let path = PathBuf::from(std::env::var_os("PWD")?);
    let (named, current) = (std::fs::metadata(&path).ok()?, std::fs::metadata(".").ok()?);
    (path.is_absolute() && named.dev() == current.dev() && named.ino() == current.ino()).then_some(path)
}

/// The parent's descriptors in [`HANDOFF`], when this process's parent passed them.
fn handed_off() -> Option<(RawFd, RawFd)> {
    let value = std::env::var(HANDOFF).ok()?;
    let mut numbers = value.split(' ').map(str::parse::<i32>);
    let (Some(Ok(parent)), Some(Ok(listener)), Some(Ok(control)), None) =
        (numbers.next(), numbers.next(), numbers.next(), numbers.next())
    else {
        return None;
    };

    // The programs a new server starts inherit the variable, but their parent is the new server...
    (u32::try_from(parent).ok() == Some(std::os::unix::process::parent_id())).then_some((listener, control))
}

fn close_on_exec(descriptor: RawFd, close: bool) -> io::Result<()> {
    // SAFETY: `fcntl` only reads and sets the descriptor's flags...
    unsafe {
        let flags = libc::fcntl(descriptor, libc::F_GETFD);
        let flags = if close {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        if flags == -1 || libc::fcntl(descriptor, libc::F_SETFD, flags) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The file that names the running server's process, which `reload` signals.
///
/// The server holds a lock on the file while it runs, so a file that a stopped or crashed server
/// left behind names no process, even once the operating system reuses its ID.
pub(super) struct PidFile {
    path: PathBuf,
    _file: File,
}

impl PidFile {
    /// Write this process's ID to the file at `path`, unless the directory is missing or another
    /// running server holds the file.
    pub(super) fn create(path: &Path) -> io::Result<Option<Self>> {
        if !path.parent().is_some_and(Path::is_dir) {
            return Ok(None);
        }

        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;

        Ok(Some(Self {
            path: path.to_owned(),
            _file: file,
        }))
    }

    /// The ID of the running server that holds the file at `path`, if one holds it.
    pub(super) fn read(path: &Path) -> io::Result<Option<u32>> {
        let mut file = match File::open(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            file => file?,
        };
        match file.try_lock_shared() {
            Ok(()) => return Ok(None),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }

        let mut contents = String::new();
        file.read_to_string(&mut contents)?;
        Ok(contents.trim().parse().ok())
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Ask the server with this process ID to reload.
pub(super) fn signal(id: u32) -> io::Result<()> {
    let id = i32::try_from(id).map_err(io::Error::other)?;
    // SAFETY: `kill` takes plain integers...
    if unsafe { libc::kill(id, libc::SIGUSR2) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pid_file_names_the_running_server_until_it_stops() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server.pid");
        assert_eq!(PidFile::read(&path).unwrap(), None);

        let pid_file = PidFile::create(&path).unwrap().expect("the file should be written");
        assert_eq!(PidFile::read(&path).unwrap(), Some(std::process::id()));
        // A second server from the same directory leaves the file to the first...
        assert!(PidFile::create(&path).unwrap().is_none());
        assert_eq!(PidFile::read(&path).unwrap(), Some(std::process::id()));

        drop(pid_file);
        assert!(!path.exists());
    }

    #[test]
    fn a_pid_file_that_a_crashed_server_left_names_no_server() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server.pid");
        std::fs::write(&path, format!("{}\n", std::process::id())).unwrap();

        assert_eq!(PidFile::read(&path).unwrap(), None);
    }

    #[test]
    fn a_missing_directory_skips_the_pid_file() {
        let directory = tempfile::tempdir().unwrap();

        assert!(
            PidFile::create(&directory.path().join("logs/server.pid"))
                .unwrap()
                .is_none()
        );
        assert!(!directory.path().join("logs").exists());
    }
}

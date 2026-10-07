//! The connection to the Node helper that drives Playwright.
//!
//! One helper serves every test in the binary. Its connection runs on threads
//! of its own rather than on a Tokio runtime, since each test has its own
//! runtime, and page methods wait for replies without `.await`.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::Value;

pub(super) const HELPER: &str = include_str!("helper.mjs");

/// How many lines of the helper's own error output a failure shows.
const STDERR_LINES: usize = 20;

/// Why the helper couldn't do what it was asked.
#[derive(Debug, Clone)]
pub(super) enum Failure {
    /// Node, Playwright or a browser isn't installed: browser tests skip.
    Unavailable(String),
    /// Anything else, such as an element that never appeared.
    Failed(String),
}

impl Failure {
    /// The value of the helper's reply, or why it failed.
    pub(super) fn from_reply(mut reply: Value) -> Result<Value, Self> {
        let Some(error) = reply.get_mut("error").map(Value::take) else {
            return Ok(reply.get_mut("value").map(Value::take).unwrap_or(Value::Null));
        };
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error")
            .to_owned();
        if error.get("unavailable").and_then(Value::as_bool).unwrap_or(false) {
            Err(Self::Unavailable(message))
        } else {
            Err(Self::Failed(message))
        }
    }

    /// Why Node.js couldn't be started.
    pub(super) fn node(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::Unavailable(
                "Node.js isn't installed: browser tests run Playwright with it, as Vite does.".to_owned(),
            ),
            _ => Self::Failed(format!("Node.js couldn't be started for browser tests: {error}")),
        }
    }

    pub(super) fn message(&self) -> &str {
        match self {
            Self::Unavailable(message) | Self::Failed(message) => message,
        }
    }
}

type Reply = Result<Value, Failure>;

pub(super) struct Driver {
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<Pending>>,
    next: AtomicU64,
    stderr: Arc<Mutex<VecDeque<String>>>,
    // Kept so the helper isn't a zombie once it exits.
    _child: Mutex<Child>,
}

impl std::fmt::Debug for Driver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Driver").finish_non_exhaustive()
    }
}

/// Requests waiting for their replies, or why no more will come.
#[derive(Default)]
struct Pending {
    waiting: HashMap<u64, mpsc::Sender<Reply>>,
    exited: bool,
}

/// The process's driver, started on first use.
pub(super) fn driver() -> Result<&'static Driver, Failure> {
    static DRIVER: OnceLock<Result<Driver, Failure>> = OnceLock::new();
    DRIVER.get_or_init(Driver::start).as_ref().map_err(Clone::clone)
}

impl Driver {
    fn start() -> Result<Self, Failure> {
        let mut child = Command::new("node")
            .args(["--input-type=module", "--eval", HELPER])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Failure::node(&error))?;

        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("the helper's streams are piped");
        };

        let pending = Arc::new(Mutex::new(Pending::default()));
        let lines = Arc::new(Mutex::new(VecDeque::new()));

        std::thread::Builder::new()
            .name("laravel-browser-stdout".to_owned())
            .spawn({
                let pending = Arc::clone(&pending);
                move || read_replies(BufReader::new(stdout), &pending)
            })
            .map_err(|error| Failure::Failed(format!("The browser helper's reader couldn't start: {error}")))?;

        std::thread::Builder::new()
            .name("laravel-browser-stderr".to_owned())
            .spawn({
                let lines = Arc::clone(&lines);
                move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let mut lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
                        if lines.len() == STDERR_LINES {
                            lines.pop_front();
                        }
                        lines.push_back(line);
                    }
                }
            })
            .map_err(|error| Failure::Failed(format!("The browser helper's reader couldn't start: {error}")))?;

        Ok(Self {
            stdin: Mutex::new(stdin),
            pending,
            next: AtomicU64::new(1),
            stderr: lines,
            _child: Mutex::new(child),
        })
    }

    /// Ask the helper to do something, and wait for it to finish, for up to
    /// `timeout`.
    pub(super) fn call(&self, op: &str, mut arguments: Value, timeout: Duration) -> Reply {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        arguments["id"] = id.into();
        arguments["op"] = op.into();
        let mut line = serde_json::to_vec(&arguments).expect("browser requests serialize");
        line.push(b'\n');

        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.exited {
                return Err(self.exited());
            }
            pending.waiting.insert(id, sender);
        }

        let written = {
            let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
            stdin.write_all(&line).and_then(|()| stdin.flush())
        };
        if written.is_err() {
            self.forget(id);
            return Err(self.exited());
        }

        // Waiting blocks the thread, which on a runtime's worker would hold up
        // other tasks, such as the server answering the browser.
        let reply = blocking(|| receiver.recv_timeout(timeout));
        match reply {
            Ok(reply) => reply,
            Err(RecvTimeoutError::Timeout) => {
                self.forget(id);
                Err(Failure::Failed(format!(
                    "The browser didn't respond within {timeout:?}."
                )))
            }
            Err(RecvTimeoutError::Disconnected) => Err(self.exited()),
        }
    }

    fn forget(&self, id: u64) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .waiting
            .remove(&id);
    }

    fn exited(&self) -> Failure {
        let stderr = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let mut message = "The browser helper exited unexpectedly.".to_owned();
        if !stderr.is_empty() {
            message.push_str(" Its last output:");
            for line in stderr.iter() {
                message.push_str("\n    ");
                message.push_str(line);
            }
        }
        Failure::Failed(message)
    }
}

fn read_replies(stdout: impl BufRead, pending: &Mutex<Pending>) {
    for line in stdout.lines().map_while(Result::ok) {
        let Ok(reply) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = reply.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let result = Failure::from_reply(reply);

        let sender = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .waiting
            .remove(&id);
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    }

    // Dropping the senders wakes every waiting request with the news.
    let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
    pending.exited = true;
    pending.waiting.clear();
}

/// Run blocking work from a test: on a runtime's worker thread, other tasks
/// move to another worker meanwhile.
pub(super) fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

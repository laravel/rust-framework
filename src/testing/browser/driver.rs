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

const HELPER: &str = include_str!("helper.mjs");

/// How many lines of the helper's own error output a failure shows.
const STDERR_LINES: usize = 20;

/// How long a failure waits for the rest of a crashed helper's error output.
const STDERR_DRAIN: Duration = Duration::from_secs(1);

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
    // The helper lives as long as the test binary: it exits when stdin closes.
    _child: Child,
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

/// A command running the helper. With `serve` and its arguments, it runs the
/// browser server nextest's processes share.
pub(super) fn helper() -> Command {
    let mut command = Command::new("node");
    command.args(["--input-type=module", "--eval", HELPER]);
    command
}

/// The process's driver, started on first use.
pub(super) fn driver() -> Result<&'static Driver, Failure> {
    static DRIVER: OnceLock<Result<Driver, Failure>> = OnceLock::new();
    DRIVER.get_or_init(Driver::start).as_ref().map_err(Clone::clone)
}

impl Driver {
    fn start() -> Result<Self, Failure> {
        let mut child = helper()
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
        // Dropped once the helper's error output ends.
        let (stderr_open, stderr_closed) = mpsc::channel::<()>();

        std::thread::Builder::new()
            .name("laravel-browser-stdout".to_owned())
            .spawn({
                let pending = Arc::clone(&pending);
                move || read_replies(BufReader::new(stdout), &pending, &stderr_closed)
            })
            .map_err(|error| Failure::Failed(format!("The browser helper's reader couldn't start: {error}")))?;

        std::thread::Builder::new()
            .name("laravel-browser-stderr".to_owned())
            .spawn({
                let lines = Arc::clone(&lines);
                move || {
                    let _open = stderr_open;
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
            _child: child,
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

/// Route the helper's replies to their requests. When its output ends, the
/// helper has exited: wait, briefly, for the rest of its error output, which
/// explains why, then wake every waiting request with the news.
fn read_replies(stdout: impl BufRead, pending: &Mutex<Pending>, stderr_closed: &mpsc::Receiver<()>) {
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

    let _ = stderr_closed.recv_timeout(STDERR_DRAIN);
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn replies_reach_their_requests_and_an_exit_reaches_the_rest() {
        let pending = Mutex::new(Pending::default());
        let (answered, answer) = mpsc::channel();
        let (waiting, exit) = mpsc::channel();
        {
            let mut pending = pending.lock().unwrap();
            pending.waiting.insert(1, answered);
            pending.waiting.insert(2, waiting);
        }
        let (_, stderr_closed) = mpsc::channel();

        let stdout = "not json\n{\"value\":\"no id\"}\n{\"id\":1,\"value\":\"done\"}\n";
        read_replies(Cursor::new(stdout), &pending, &stderr_closed);

        assert_eq!(answer.recv().unwrap().unwrap(), Value::from("done"));
        assert!(exit.recv().is_err(), "the exit drops the sender");
        assert!(pending.lock().unwrap().exited);
    }

    #[test]
    fn an_exit_waits_for_the_helpers_last_error_output() {
        let pending = Mutex::new(Pending::default());
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        let (stderr_open, stderr_closed) = mpsc::channel::<()>();
        let reader = std::thread::spawn({
            let lines = Arc::clone(&lines);
            move || {
                let _open = stderr_open;
                std::thread::sleep(Duration::from_millis(100));
                lines.lock().unwrap().push_back("Error: the helper crashed".to_owned());
            }
        });

        read_replies(Cursor::new(""), &pending, &stderr_closed);

        assert_eq!(lines.lock().unwrap().len(), 1, "read once the error output ended");
        reader.join().unwrap();
    }
}

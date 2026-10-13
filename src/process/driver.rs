//! Drive a running process: write its input, read its output, enforce its
//! timeouts and deliver its signals, until it exits.

use std::future::pending;
use std::time::Duration;

use anyhow::Context as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::{FakeResult, Invocation, OnOutput, Output, OutputKind, ProcessResult, ProcessTimedOut};
use crate::Result;

#[cfg(unix)]
pub(super) use crate::console::Signal;
/// Signals are Unix-only...
#[cfg(not(unix))]
pub(super) type Signal = std::convert::Infallible;

/// How long a process may run, in total and without output.
pub(super) struct Limits {
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
}

impl Limits {
    pub(super) fn of(invocation: &Invocation) -> Self {
        Self {
            timeout: invocation.timeout,
            idle_timeout: invocation.idle_timeout,
        }
    }
}

/// Run the process to completion, or until it times out.
pub(super) async fn drive(
    mut child: Child,
    input: Option<Vec<u8>>,
    mut sink: Sink,
    limits: Limits,
    mut signals: Option<mpsc::UnboundedReceiver<Signal>>,
    command: String,
) -> Result<ProcessResult> {
    let started = Instant::now();
    // A limit too far away to represent is no limit...
    let deadline = limits.timeout.and_then(|timeout| started.checked_add(timeout));
    let mut idle_deadline = limits.idle_timeout.and_then(|timeout| started.checked_add(timeout));
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut stdout_buffer = vec![0; 8192];
    let mut stderr_buffer = vec![0; 8192];

    let stdin = child.stdin.take();
    let write_input = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // A process may exit without reading all its input, which isn't an error...
            let _ = stdin.write_all(&input).await;
        }
    };
    tokio::pin!(write_input);
    let mut writing = true;
    let mut status = None;

    while status.is_none() || stdout.is_some() || stderr.is_some() {
        tokio::select! {
            read = read(&mut stdout, &mut stdout_buffer), if stdout.is_some() => {
                let read = read.with_context(|| format!("Failed to read the output of `{command}`"))?;
                if read == 0 {
                    stdout = None;
                    sink.finish(OutputKind::Stdout);
                } else {
                    sink.push(OutputKind::Stdout, &stdout_buffer[..read]);
                    idle_deadline = limits.idle_timeout.and_then(|timeout| Instant::now().checked_add(timeout));
                }
            }
            read = read(&mut stderr, &mut stderr_buffer), if stderr.is_some() => {
                let read = read.with_context(|| format!("Failed to read the error output of `{command}`"))?;
                if read == 0 {
                    stderr = None;
                    sink.finish(OutputKind::Stderr);
                } else {
                    sink.push(OutputKind::Stderr, &stderr_buffer[..read]);
                    idle_deadline = limits.idle_timeout.and_then(|timeout| Instant::now().checked_add(timeout));
                }
            }
            () = &mut write_input, if writing => writing = false,
            exited = child.wait(), if status.is_none() => {
                status = Some(exited.with_context(|| format!("Failed to wait for `{command}`"))?);
            }
            signal = receive(&mut signals), if signals.is_some() => match signal {
                Some(signal) => send(&child, signal),
                None => signals = None,
            },
            () = sleep_until(deadline.unwrap_or(started)), if deadline.is_some() => {
                let timeout = limits.timeout.unwrap_or_default();
                return Err(kill(child, sink, command, timeout, false).await.into());
            }
            () = sleep_until(idle_deadline.unwrap_or(started)), if idle_deadline.is_some() => {
                let timeout = limits.idle_timeout.unwrap_or_default();
                return Err(kill(child, sink, command, timeout, true).await.into());
            }
        }
    }

    let exit_code = status.and_then(|status| status.code());
    tracing::debug!(command, exit_code, elapsed = ?started.elapsed(), "Process finished");

    Ok(sink.into_result(command, exit_code))
}

/// Kill a process that ran too long, keeping what it wrote.
async fn kill(mut child: Child, mut sink: Sink, command: String, timeout: Duration, idle: bool) -> ProcessTimedOut {
    // Killing fails only when the process has already exited, which is fine...
    let _ = child.start_kill();
    let _ = child.wait().await;
    sink.finish(OutputKind::Stdout);
    sink.finish(OutputKind::Stderr);

    ProcessTimedOut {
        result: Box::new(sink.into_result(command, None)),
        timeout,
        idle,
    }
}

async fn read(pipe: &mut Option<impl AsyncRead + Unpin>, buffer: &mut [u8]) -> std::io::Result<usize> {
    match pipe {
        Some(pipe) => pipe.read(buffer).await,
        None => pending().await,
    }
}

async fn receive(signals: &mut Option<mpsc::UnboundedReceiver<Signal>>) -> Option<Signal> {
    match signals {
        Some(signals) => signals.recv().await,
        None => pending().await,
    }
}

/// Send a signal, unless the process has been reaped, when its ID may belong to another...
#[cfg(unix)]
fn send(child: &Child, signal: Signal) {
    if let Some(id) = child.id().and_then(|id| i32::try_from(id).ok()) {
        // SAFETY: `kill` takes plain integers, and the ID is our unreaped child's...
        unsafe {
            libc::kill(id, signal.number());
        }
    }
}

#[cfg(not(unix))]
fn send(_: &Child, signal: Signal) {
    match signal {}
}

/// Where a process's output goes: its result, a callback and a stream of lines.
pub(super) struct Sink {
    quietly: bool,
    on_output: Option<OnOutput>,
    lines: Option<mpsc::UnboundedSender<Output>>,
    output: Vec<u8>,
    error_output: Vec<u8>,
    /// The start of a line not yet ended, for each stream...
    partial: [Vec<u8>; 2],
}

impl Sink {
    pub(super) fn new(
        quietly: bool,
        on_output: Option<OnOutput>,
        lines: Option<mpsc::UnboundedSender<Output>>,
    ) -> Self {
        Self {
            quietly,
            on_output,
            lines,
            output: Vec::new(),
            error_output: Vec::new(),
            partial: [Vec::new(), Vec::new()],
        }
    }

    /// Keep bytes the process wrote, and pass on each line they complete.
    fn push(&mut self, kind: OutputKind, bytes: &[u8]) {
        if !self.quietly {
            match kind {
                OutputKind::Stdout => self.output.extend_from_slice(bytes),
                OutputKind::Stderr => self.error_output.extend_from_slice(bytes),
            }
        }
        if self.on_output.is_none() && self.lines.is_none() {
            return;
        }

        let partial = &mut self.partial[kind as usize];
        partial.extend_from_slice(bytes);
        let Some(end) = partial.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        let complete: Vec<u8> = partial.drain(..=end).collect();
        for line in complete[..end].split(|byte| *byte == b'\n') {
            self.emit(kind, line);
        }
    }

    /// Pass on the last line of a stream that has ended without a line ending.
    fn finish(&mut self, kind: OutputKind) {
        let line = std::mem::take(&mut self.partial[kind as usize]);
        if !line.is_empty() {
            self.emit(kind, &line);
        }
    }

    fn emit(&mut self, kind: OutputKind, line: &[u8]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let output = Output {
            kind,
            line: String::from_utf8_lossy(line).into_owned(),
        };

        if let Some(on_output) = &mut self.on_output {
            on_output(&output);
        }
        if let Some(lines) = &self.lines
            && lines.send(output).is_err()
        {
            // No one can read the lines any more, so stop queueing them...
            self.lines = None;
        }
    }

    /// The result of a faked process, its output passed on as a real process's would be.
    pub(super) fn replay(mut self, command: &str, faked: &FakeResult) -> ProcessResult {
        self.push(OutputKind::Stdout, &faked.output);
        self.finish(OutputKind::Stdout);
        self.push(OutputKind::Stderr, &faked.error_output);
        self.finish(OutputKind::Stderr);

        self.into_result(command.to_owned(), Some(faked.exit_code))
    }

    fn into_result(self, command: String, exit_code: Option<i32>) -> ProcessResult {
        ProcessResult {
            command,
            exit_code,
            output: self.output,
            error_output: self.error_output,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn collecting() -> (Sink, Arc<Mutex<Vec<Output>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&lines);
        let sink = Sink::new(
            false,
            Some(Box::new(move |output: &Output| {
                collected.lock().unwrap().push(output.clone())
            })),
            None,
        );

        (sink, lines)
    }

    fn line(kind: OutputKind, line: &str) -> Output {
        Output {
            kind,
            line: line.into(),
        }
    }

    #[test]
    fn lines_are_split_across_reads_and_streams() {
        let (mut sink, lines) = collecting();

        sink.push(OutputKind::Stdout, b"first li");
        sink.push(OutputKind::Stderr, b"warning\r\n");
        sink.push(OutputKind::Stdout, b"ne\nsecond\n\nlast");
        sink.finish(OutputKind::Stdout);
        sink.finish(OutputKind::Stderr);

        assert_eq!(
            *lines.lock().unwrap(),
            [
                line(OutputKind::Stderr, "warning"),
                line(OutputKind::Stdout, "first line"),
                line(OutputKind::Stdout, "second"),
                line(OutputKind::Stdout, ""),
                line(OutputKind::Stdout, "last"),
            ]
        );
        let result = sink.into_result("example".into(), Some(0));
        assert_eq!(result.output(), "first line\nsecond\n\nlast");
        assert_eq!(result.error_output(), "warning\r\n");
    }

    #[test]
    fn quiet_sinks_pass_on_lines_without_keeping_them() {
        let (mut sink, lines) = collecting();
        sink.quietly = true;

        sink.push(OutputKind::Stdout, b"one\ntwo\n");

        assert_eq!(lines.lock().unwrap().len(), 2);
        assert!(sink.into_result("example".into(), Some(0)).output().is_empty());
    }
}

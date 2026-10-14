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

/// What a [`RunningProcess`](super::RunningProcess) asks of its driver.
pub(super) enum Control {
    /// Send the process a signal.
    #[cfg_attr(not(unix), allow(dead_code, reason = "signals are Unix-only"))]
    Signal(Signal),
    /// Kill the process, and finish reading what it wrote.
    Kill,
}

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

/// How long to keep reading after a process exits, for output still in its pipes...
const DRAIN: Duration = Duration::from_millis(100);

/// Run the process until it exits, or until it times out.
pub(super) async fn drive(
    mut child: Child,
    input: Option<Vec<u8>>,
    mut sink: Sink,
    limits: Limits,
    mut controls: Option<mpsc::UnboundedReceiver<Control>>,
    command: String,
    program: String,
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

    while status.is_none() {
        tokio::select! {
            read = read(&mut stdout, &mut stdout_buffer), if stdout.is_some() => {
                let read = read.with_context(|| format!("Failed to read the output of `{command}`"))?;
                if received(&mut sink, OutputKind::Stdout, &mut stdout, &stdout_buffer[..read]) {
                    idle_deadline = limits.idle_timeout.and_then(|timeout| Instant::now().checked_add(timeout));
                }
            }
            read = read(&mut stderr, &mut stderr_buffer), if stderr.is_some() => {
                let read = read.with_context(|| format!("Failed to read the error output of `{command}`"))?;
                if received(&mut sink, OutputKind::Stderr, &mut stderr, &stderr_buffer[..read]) {
                    idle_deadline = limits.idle_timeout.and_then(|timeout| Instant::now().checked_add(timeout));
                }
            }
            () = &mut write_input, if writing => writing = false,
            exited = child.wait() => {
                status = Some(exited.with_context(|| format!("Failed to wait for `{command}`"))?);
            }
            control = receive(&mut controls), if controls.is_some() => match control {
                Some(Control::Signal(signal)) => send(&child, signal),
                // Killing fails only when the process has already exited...
                Some(Control::Kill) => drop(child.start_kill()),
                None => controls = None,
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

    // Read what the process left in its pipes, without waiting for programs it
    // left in the background, which may hold them open...
    let drained = Instant::now() + DRAIN;
    while (stdout.is_some() || stderr.is_some()) && Instant::now() < drained {
        tokio::select! {
            // Read first, so output already waiting is read before giving up...
            biased;
            read = read(&mut stdout, &mut stdout_buffer), if stdout.is_some() => {
                let read = read.with_context(|| format!("Failed to read the output of `{command}`"))?;
                received(&mut sink, OutputKind::Stdout, &mut stdout, &stdout_buffer[..read]);
            }
            read = read(&mut stderr, &mut stderr_buffer), if stderr.is_some() => {
                let read = read.with_context(|| format!("Failed to read the error output of `{command}`"))?;
                received(&mut sink, OutputKind::Stderr, &mut stderr, &stderr_buffer[..read]);
            }
            () = sleep_until(drained) => {}
        }
    }
    sink.finish(OutputKind::Stdout);
    sink.finish(OutputKind::Stderr);

    // Arguments may hold secrets, so only the program is logged...
    let exit_code = status.and_then(|status| status.code());
    tracing::debug!(program, exit_code, elapsed = ?started.elapsed(), "Process finished");

    Ok(sink.into_result(command, exit_code))
}

/// Pass on what a read returned, closing the pipe at its end. Returns whether there was output.
fn received<T>(sink: &mut Sink, kind: OutputKind, pipe: &mut Option<T>, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        *pipe = None;
        sink.finish(kind);
        return false;
    }

    sink.push(kind, bytes);
    true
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

async fn receive(controls: &mut Option<mpsc::UnboundedReceiver<Control>>) -> Option<Control> {
    match controls {
        Some(controls) => controls.recv().await,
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

/// Where a process's output goes: its result, a callback and a stream of chunks.
pub(super) struct Sink {
    quietly: bool,
    on_output: Option<OnOutput>,
    chunks: Option<mpsc::UnboundedSender<Output>>,
    output: Vec<u8>,
    error_output: Vec<u8>,
    /// The start of a UTF-8 character a read cut off, for each stream...
    pending: [Vec<u8>; 2],
}

impl Sink {
    pub(super) fn new(
        quietly: bool,
        on_output: Option<OnOutput>,
        chunks: Option<mpsc::UnboundedSender<Output>>,
    ) -> Self {
        Self {
            quietly,
            on_output,
            chunks,
            output: Vec::new(),
            error_output: Vec::new(),
            pending: [Vec::new(), Vec::new()],
        }
    }

    /// Keep bytes the process wrote, and pass them on as a chunk.
    fn push(&mut self, kind: OutputKind, bytes: &[u8]) {
        if !self.quietly {
            match kind {
                OutputKind::Stdout => self.output.extend_from_slice(bytes),
                OutputKind::Stderr => self.error_output.extend_from_slice(bytes),
            }
        }
        if self.on_output.is_none() && self.chunks.is_none() {
            return;
        }

        let pending = &mut self.pending[kind as usize];
        pending.extend_from_slice(bytes);
        let complete = pending.len() - incomplete_character(pending);
        if complete > 0 {
            let chunk: Vec<u8> = pending.drain(..complete).collect();
            self.emit(Output::new(kind, chunk));
        }
    }

    /// Pass on what's left of a stream that has ended.
    fn finish(&mut self, kind: OutputKind) {
        let rest = std::mem::take(&mut self.pending[kind as usize]);
        if !rest.is_empty() {
            self.emit(Output::new(kind, rest));
        }
    }

    fn emit(&mut self, output: Output) {
        if let Some(on_output) = &mut self.on_output {
            on_output(&output);
        }
        if let Some(chunks) = &self.chunks
            && chunks.send(output).is_err()
        {
            // No one can read the chunks any more, so stop queueing them...
            self.chunks = None;
        }
    }

    /// The result of a faked process, its output passed on one line per chunk.
    pub(super) fn replay(mut self, process: &Invocation, faked: &FakeResult) -> Result<ProcessResult> {
        for (kind, output) in [
            (OutputKind::Stdout, &faked.output),
            (OutputKind::Stderr, &faked.error_output),
        ] {
            for line in output.split_inclusive(|byte| *byte == b'\n') {
                self.push(kind, line);
            }
            self.finish(kind);
        }

        if !faked.times_out() {
            return Ok(self.into_result(process.command.clone(), Some(faked.exit_code)));
        }
        let idle = process.timeout.is_none() && process.idle_timeout.is_some();

        Err(ProcessTimedOut {
            result: Box::new(self.into_result(process.command.clone(), None)),
            timeout: process.timeout.or(process.idle_timeout).unwrap_or_default(),
            idle,
        }
        .into())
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

/// How many bytes at the end start a UTF-8 character that the next read completes.
fn incomplete_character(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0b1100_0000 != 0b1000_0000 {
            let width = match byte {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 1,
            };
            return if width > back { back } else { 0 };
        }
    }

    0
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn collecting() -> (Sink, Arc<Mutex<Vec<Output>>>) {
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&chunks);
        let sink = Sink::new(
            false,
            Some(Box::new(move |output: &Output| {
                collected.lock().unwrap().push(output.clone())
            })),
            None,
        );

        (sink, chunks)
    }

    fn invocation() -> Invocation {
        Invocation {
            command: "example".into(),
            program: "example".into(),
            arguments: Vec::new(),
            path: ".".into(),
            timeout: Some(Duration::from_secs(60)),
            idle_timeout: None,
            env: std::collections::BTreeMap::new(),
            inherit_env: true,
            input: None,
        }
    }

    fn chunk(kind: OutputKind, text: &str) -> Output {
        Output::new(kind, text)
    }

    #[test]
    fn chunks_are_passed_on_as_they_were_read() {
        let (mut sink, chunks) = collecting();

        sink.push(OutputKind::Stdout, b"first li");
        sink.push(OutputKind::Stderr, b"warning\r\n");
        sink.push(OutputKind::Stdout, b"ne\nsecond\n\rprogress");
        sink.finish(OutputKind::Stdout);
        sink.finish(OutputKind::Stderr);

        assert_eq!(
            *chunks.lock().unwrap(),
            [
                chunk(OutputKind::Stdout, "first li"),
                chunk(OutputKind::Stderr, "warning\r\n"),
                chunk(OutputKind::Stdout, "ne\nsecond\n\rprogress"),
            ]
        );
        let result = sink.into_result("example".into(), Some(0));
        assert_eq!(result.output(), "first line\nsecond\n\rprogress");
    }

    #[test]
    fn chunks_never_split_a_character() {
        let (mut sink, chunks) = collecting();
        let text = "café ✓ 🎉".as_bytes();

        for byte in text {
            sink.push(OutputKind::Stdout, &[*byte]);
        }
        sink.push(OutputKind::Stderr, &[0xE2, 0x9C]);
        sink.finish(OutputKind::Stdout);
        sink.finish(OutputKind::Stderr);

        let chunks = chunks.lock().unwrap();
        let stdout: String = chunks
            .iter()
            .filter(|output| output.kind() == OutputKind::Stdout)
            .map(|output| {
                assert!(std::str::from_utf8(output.bytes()).is_ok());
                output.text().into_owned()
            })
            .collect();
        assert_eq!(stdout, "café ✓ 🎉");
        assert_eq!(chunks.last().unwrap().bytes(), [0xE2, 0x9C]);
    }

    #[test]
    fn fakes_replay_one_line_per_chunk() {
        let (sink, chunks) = collecting();
        let faked = super::super::result().output("one\ntwo\nthree").error_output("oops\n");

        let result = sink.replay(&invocation(), &faked).unwrap();

        assert_eq!(
            *chunks.lock().unwrap(),
            [
                chunk(OutputKind::Stdout, "one\n"),
                chunk(OutputKind::Stdout, "two\n"),
                chunk(OutputKind::Stdout, "three"),
                chunk(OutputKind::Stderr, "oops\n"),
            ]
        );
        assert_eq!(result.output(), "one\ntwo\nthree");
    }

    #[test]
    fn quiet_sinks_pass_on_chunks_without_keeping_them() {
        let (mut sink, chunks) = collecting();
        sink.quietly = true;

        sink.push(OutputKind::Stdout, b"one\ntwo\n");

        assert_eq!(chunks.lock().unwrap().len(), 1);
        assert!(sink.into_result("example".into(), Some(0)).output().is_empty());
    }
}

//! An execution: a request or console command, with the records made while it ran. The
//! records wait until it ends, when they're sent if it was sampled and dropped if it wasn't,
//! so a failure late in an execution that wasn't sampled can still bring in its whole story.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime};

use http::{HeaderMap, StatusCode};

use super::Nightwatch;
use super::record::{self, Counts};

#[derive(Debug)]
pub(crate) struct Execution {
    pub(super) nightwatch: Arc<Nightwatch>,
    pub(super) kind: Kind,
    /// The trace and execution ID: they're the same for requests and
    /// commands.
    pub(super) id: String,
    pub(super) started_at: SystemTime,
    pub(super) started: Instant,
    state: Mutex<State>,
}

#[derive(Debug)]
pub(super) enum Kind {
    Request(RequestFacts),
    Command,
}

/// What's known about a request when it arrives.
#[derive(Debug)]
pub(super) struct RequestFacts {
    pub(super) method: String,
    pub(super) url: String,
    pub(super) ip: String,
    pub(super) headers: HeaderMap,
    pub(super) request_size: u64,
}

/// How far an execution has got, as Nightwatch names its stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Bootstrap,
    BeforeMiddleware,
    Action,
    AfterMiddleware,
    Sending,
    End,
}

impl Stage {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::BeforeMiddleware => "before_middleware",
            Self::Action => "action",
            Self::AfterMiddleware => "after_middleware",
            Self::Sending => "sending",
            Self::End => "end",
        }
    }
}

/// What changes as the execution runs.
#[derive(Debug)]
pub(super) struct State {
    pub(super) sampled: bool,
    pub(super) stage: Stage,
    /// Records waiting for the execution to end.
    records: VecDeque<String>,
    pub(super) finished: bool,
    pub(super) progress: Progress,
}

/// What the execution's own record says about it.
#[derive(Debug, Default)]
pub(super) struct Progress {
    pub(super) counts: Counts,
    /// The message of the last unhandled failure.
    pub(super) exception_preview: String,
    pub(super) execution_preview: String,
    pub(super) route: Option<Route>,
    pub(super) command: Option<CommandFacts>,
    /// When the handler, or the command, started and finished.
    pub(super) action_started: Option<Instant>,
    pub(super) action_finished: Option<Instant>,
    /// When the handler's response reached the kernel, and its status.
    pub(super) responded: Option<(Instant, StatusCode)>,
}

#[derive(Debug, Default)]
pub(super) struct Route {
    pub(super) methods: Vec<String>,
    pub(super) domain: String,
    pub(super) path: String,
    pub(super) action: String,
}

#[derive(Debug)]
pub(super) struct CommandFacts {
    pub(super) name: String,
    pub(super) class: &'static str,
    pub(super) command: String,
}

impl Execution {
    pub(super) fn new(nightwatch: Arc<Nightwatch>, kind: Kind, id: String, preview: String, sampled: bool) -> Self {
        let stage = match kind {
            Kind::Request(_) => Stage::BeforeMiddleware,
            Kind::Command => Stage::Bootstrap,
        };

        Self {
            nightwatch,
            kind,
            id,
            started_at: SystemTime::now(),
            started: Instant::now(),
            state: Mutex::new(State {
                sampled,
                stage,
                records: VecDeque::new(),
                finished: false,
                progress: Progress {
                    execution_preview: preview,
                    ..Progress::default()
                },
            }),
        }
    }

    pub(super) fn source(&self) -> &'static str {
        match self.kind {
            Kind::Request(_) => "request",
            Kind::Command => "command",
        }
    }

    /// The execution's state. Held only to read or publish: records are
    /// serialized before it's taken, and sent after it's released.
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep a record until the execution ends. A record made after it
    /// ended, such as by work it left running, is sent as it's made.
    pub(super) fn write(&self, record: String) {
        let send = {
            let mut state = self.state();
            if state.finished {
                state.sampled.then(|| vec![record])
            } else {
                state.records.push_back(record);
                state.overflow(super::transport::BATCH)
            }
        };

        if let Some(records) = send {
            self.nightwatch.transport.send(records);
        }
    }

    /// Send a record now, rather than when the execution ends, if it's
    /// sampled. Otherwise it waits with the others, in case a later failure
    /// samples the execution.
    pub(super) fn write_now(&self, record: String) {
        let sampled = self.state().sampled;
        if sampled {
            self.nightwatch.transport.send([record]);
        } else {
            self.write(record);
        }
    }

    /// End the execution with its own record: send everything if it's
    /// sampled, or drop it. The record is made once the state is released.
    /// Returns whether anything was sent.
    pub(super) fn finish(&self, record: impl FnOnce(&Progress) -> Option<String>) -> bool {
        let (progress, mut records) = {
            let mut state = self.state();
            if state.finished {
                return false;
            }
            state.finished = true;
            state.stage = Stage::End;
            if !state.sampled {
                state.records.clear();
                return false;
            }
            (std::mem::take(&mut state.progress), std::mem::take(&mut state.records))
        };

        records.extend(record(&progress));
        self.nightwatch.transport.send(records);
        true
    }

    pub(super) fn discard(&self) {
        self.state().sampled = false;
        self.finish(|_| None);
    }

    /// Sample the execution again, as one with a failure, unless it's
    /// sampled already, or has ended.
    pub(super) fn sample_failure(&self) {
        let mut state = self.state();
        if !state.sampled && !state.finished {
            state.sampled = super::sample(self.nightwatch.sampling.exceptions);
        }
    }

    /// Whether records made now may be reported: it's running, so a failure
    /// may still sample it, or it's sampled.
    pub(super) fn reporting(&self) -> bool {
        let state = self.state();
        state.sampled || !state.finished
    }

    /// When the execution started, as Nightwatch's timestamps are.
    pub(super) fn timestamp(&self) -> f64 {
        record::timestamp(self.started_at)
    }
}

impl State {
    /// Records to send now that too many are waiting: all of them, if the execution is
    /// sampled. One that isn't keeps only the latest, in case a failure samples it after all.
    fn overflow(&mut self, limit: usize) -> Option<Vec<String>> {
        if self.records.len() < limit {
            return None;
        }
        if self.sampled {
            return Some(self.records.drain(..).collect());
        }
        while self.records.len() > limit {
            self.records.pop_front();
        }
        None
    }
}

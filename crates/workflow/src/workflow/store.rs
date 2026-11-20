//! Where workflow runs are kept: the [`Store`] trait, and the values a store saves and hands out.
//!
//! The framework replays a run, retries its steps, encodes its values and dispatches its jobs. A
//! store only keeps runs. It saves inputs, outputs and resume values as the JSON text it receives.
//!
//! Each token has a list of the values resumes gave it, numbered from 1 in the order they
//! arrived. A run reads the list by number: a wait reads value 1, and an inbox reads values 1, 2,
//! 3 and on. Reading doesn't remove a value, so several runs may read one token, and a run that
//! crashed after reading a value reads it again.
//!
//! A store must make three operations atomic. Everything else is a plain write:
//!
//! - Of two [`claim`](Store::claim) calls for one run, only one gets the lease.
//! - Two [`resume`](Store::resume) calls for one token give their values different numbers.
//! - A [`wait`](Store::wait) and a [`resume`](Store::resume) for one token can't miss each
//!   other: either the `resume` returns the run that waits, or the `wait` returns the value.
//!
//! Register a store by name with [`Drivers::extend`](super::Drivers::extend).

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::Timestamp;

use super::{RunId, Status};
use crate::Result;

#[cfg(feature = "database")]
pub(super) mod database;
pub(super) mod lazy;
pub(super) mod memory;

/// A run to save, which [`Store::create`] receives.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NewRun {
    /// The run's ID.
    pub id: RunId,
    /// The workflow's registered name.
    pub workflow: String,
    /// The workflow struct, as JSON.
    pub input: String,
    /// The context values the run was started with, as JSON, which every advance restores.
    pub context: String,
    /// The queue connection the run's jobs use.
    pub connection: String,
    /// The queue the run's jobs join.
    pub queue: String,
    /// When the run was started.
    pub created_at: Timestamp,
    /// When the run may first advance.
    pub wake_at: Timestamp,
    /// The labels the run was started with, which [`Filter::attributes`] selects by.
    pub attributes: BTreeMap<String, String>,
    /// A key that no other unfinished run may hold, from
    /// [`PendingStart::unique`](super::PendingStart::unique).
    pub unique: Option<String>,
    /// Whether the run's data is deleted when it finishes, from
    /// [`PendingStart::purge_when_finished`](super::PendingStart::purge_when_finished).
    pub purge: bool,
}

impl NewRun {
    /// A run that starts now, with no attributes, as a test starts one.
    #[doc(hidden)]
    #[must_use]
    pub fn __starting(
        id: RunId,
        workflow: String,
        input: String,
        context: String,
        (connection, queue): (String, String),
        now: Timestamp,
    ) -> Self {
        Self {
            id,
            workflow,
            input,
            context,
            connection,
            queue,
            created_at: now,
            wake_at: now,
            attributes: BTreeMap::new(),
            unique: None,
            purge: false,
        }
    }
}

/// A run as a store keeps it, without its [entries](Entry).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunRecord {
    /// The run's ID.
    pub id: RunId,
    /// The workflow's registered name.
    pub workflow: String,
    /// The workflow struct, as JSON.
    pub input: String,
    /// The context values the run was started with, as JSON.
    pub context: String,
    /// The queue connection the run's jobs use.
    pub connection: String,
    /// The queue the run's jobs join.
    pub queue: String,
    /// How far the run has come.
    pub status: Status,
    /// What the workflow returned, as JSON, once the run has completed.
    pub output: Option<String>,
    /// The error the run failed with, or the reason it was cancelled with.
    pub error: Option<String>,
    /// When the run next has something to do, or `None` when only a
    /// [`resume`](Store::resume) moves it on.
    pub wake_at: Option<Timestamp>,
    /// When the run was started.
    pub created_at: Timestamp,
    /// When the run completed, failed or was cancelled.
    pub finished_at: Option<Timestamp>,
    /// The run's labels.
    pub attributes: BTreeMap<String, String>,
    /// Whether the run's data is deleted when it finishes. Once it has finished, its input,
    /// context, output and error are gone, and so are its entries' outputs and errors.
    pub purge: bool,
}

impl RunRecord {
    /// A pending run, as [`Store::create`] first saves it.
    #[must_use]
    pub fn new(run: NewRun) -> Self {
        Self {
            id: run.id,
            workflow: run.workflow,
            input: run.input,
            context: run.context,
            connection: run.connection,
            queue: run.queue,
            status: Status::Pending,
            output: None,
            error: None,
            wake_at: Some(run.wake_at),
            created_at: run.created_at,
            finished_at: None,
            attributes: run.attributes,
            purge: run.purge,
        }
    }

    /// Applies how an advance ended, as [`Store::release`] saves it. A run that finishes with
    /// [`purge`](Self::purge) set loses its data.
    pub fn end(&mut self, outcome: Outcome, now: Timestamp) {
        match outcome {
            Outcome::Waiting { wake_at } => {
                self.status = Status::Waiting;
                self.wake_at = wake_at;
            }
            Outcome::Completed { output } => {
                self.status = Status::Completed;
                self.output = Some(output);
                self.wake_at = None;
                self.finished_at = Some(now);
            }
            Outcome::Failed { error } => {
                self.status = Status::Failed;
                self.error = Some(error);
                self.wake_at = None;
                self.finished_at = Some(now);
            }
        }
        if self.purge && self.status.has_ended() {
            self.forget_data();
        }
    }

    /// Makes the run [`Status::Cancelled`] at `now`, with the reason, as [`Store::cancel`] saves
    /// it. A run with [`purge`](Self::purge) set loses its data, but keeps the reason.
    pub fn cancel(&mut self, reason: Option<String>, now: Timestamp) {
        self.status = Status::Cancelled;
        self.wake_at = None;
        self.finished_at = Some(now);
        if self.purge {
            self.forget_data();
        }
        self.error = reason;
    }

    /// Deletes the run's input, context, output and error.
    fn forget_data(&mut self) {
        self.input = PURGED_INPUT.to_owned();
        self.context = PURGED_CONTEXT.to_owned();
        self.output = None;
        self.error = None;
    }
}

/// What a purged run's input reads as.
const PURGED_INPUT: &str = "null";

/// What a purged run's context reads as.
const PURGED_CONTEXT: &str = "{}";

/// What a journal entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Kind {
    /// A step: `run.step(..)`.
    Step,
    /// A sleep: `run.sleep(..)` or `run.sleep_until(..)`.
    Sleep,
    /// A wait for a token: `run.wait_for(..)` or `run.wait()`.
    Wait,
    /// One value of an inbox: `inbox.next()`. Its name is the token and the value's number, as
    /// in `expenses.7.votes #2`.
    Inbox,
}

impl Kind {
    /// The kind's name, as a store may save it: `step`, `sleep`, `wait` or `inbox`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Sleep => "sleep",
            Self::Wait => "wait",
            Self::Inbox => "inbox",
        }
    }

    /// The kind with this name, as [`as_str`](Self::as_str) returns it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "step" => Some(Self::Step),
            "sleep" => Some(Self::Sleep),
            "wait" => Some(Self::Wait),
            "inbox" => Some(Self::Inbox),
            _ => None,
        }
    }
}

/// How far a journal entry has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryStatus {
    /// A step that is running or will be tried again, a sleep that hasn't ended, or a wait that
    /// nothing has resumed.
    Pending,
    /// A step that returned, a sleep that ended, or a wait that was resumed or timed out.
    Completed,
    /// A step that is out of tries.
    Failed,
}

impl EntryStatus {
    /// The status's name, as a store may save it: `pending`, `completed` or `failed`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// The status with this name, as [`as_str`](Self::as_str) returns it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pending" => Some(Self::Pending),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One line of a run's journal: a step, a sleep, a wait or an inbox value, and how far it has
/// come. A run's entries are told apart by their kind and name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Entry {
    /// Whether the entry is a step, a sleep, a wait or an inbox value.
    pub kind: Kind,
    /// The step's or sleep's name, the wait's token, or the inbox's token and the value's number.
    pub name: String,
    /// How far the entry has come.
    pub status: EntryStatus,
    /// How many times the step has been tried.
    pub tries: u32,
    /// What the step returned or the wait was resumed with, as JSON. A wait that timed out has
    /// none.
    pub output: Option<String>,
    /// The error of the step's last failed try.
    pub error: Option<String>,
    /// When the sleep ends, the wait times out, or the step is tried again.
    pub wake_at: Option<Timestamp>,
    /// When the run first reached the entry.
    pub started_at: Timestamp,
    /// When the entry completed or failed.
    pub finished_at: Option<Timestamp>,
}

/// What [`Store::claim`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Claim {
    /// The caller holds the run's lease. The run's status is now [`Status::Running`].
    Claimed(Box<RunRecord>, Vec<Entry>),
    /// Another caller holds the run's lease.
    Held,
    /// The run has completed, failed or been cancelled, or doesn't exist.
    Ended,
}

/// How an advance of a run ended, which [`Store::release`] saves.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// The run sleeps, waits for a token, or waits to try a step again.
    Waiting {
        /// When the run next has something to do, or `None` when only a
        /// [`resume`](Store::resume) moves it on.
        wake_at: Option<Timestamp>,
    },
    /// The workflow returned.
    Completed {
        /// What it returned, as JSON.
        output: String,
    },
    /// The workflow failed.
    Failed {
        /// The error it failed with.
        error: String,
    },
}

/// Which runs [`Store::list`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Filter {
    /// Only runs with this status.
    pub status: Option<Status>,
    /// Only runs of the workflow with this registered name.
    pub workflow: Option<String>,
    /// Only runs with every one of these attributes.
    pub attributes: BTreeMap<String, String>,
    /// At most this many runs.
    pub limit: usize,
}

impl Filter {
    /// Whether a run matches the filter's status, workflow and attributes.
    #[must_use]
    pub fn matches(&self, run: &RunRecord) -> bool {
        self.status.is_none_or(|status| run.status == status)
            && self.workflow.as_ref().is_none_or(|workflow| run.workflow == *workflow)
            && self
                .attributes
                .iter()
                .all(|(name, value)| run.attributes.get(name) == Some(value))
    }
}

/// Keeps workflow runs: their input, their journal, and the values they wait for.
///
/// The [module](self) describes what a store must guarantee. A store reads the time for its
/// leases from its own clock, so a test that moves the application's clock doesn't end a lease.
///
/// ```
/// use std::collections::BTreeMap;
/// use std::time::Duration;
///
/// use laravel::time::Timestamp;
/// use laravel::workflow::RunId;
/// use laravel::workflow::store::{Claim, Entry, Filter, NewRun, Outcome, RunRecord, Store};
///
/// pub struct DynamoStore {
///     pub table: String,
/// }
///
/// impl Store for DynamoStore {
///     async fn create(&self, run: NewRun) -> laravel::Result<Option<RunId>> {
///         // Save `RunRecord::new(run)`, unless an unfinished run holds `run.unique`...
///         # let _ = run;
///         Ok(None)
///     }
///
///     async fn claim(&self, id: RunId, lease: Duration) -> laravel::Result<Claim> {
///         // Take the run's lease if no one holds it, and return the run with its entries...
///         # let _ = (id, lease);
///         Ok(Claim::Ended)
///     }
///
///     async fn record(&self, id: RunId, entry: Entry) -> laravel::Result<bool> {
///         // Save the entry, in place of the run's entry of the same kind and name...
///         # let _ = (id, entry);
///         Ok(true)
///     }
///
///     async fn wait(&self, id: RunId, token: &str, number: u32) -> laravel::Result<Option<String>> {
///         // Note that the run waits for the token's value with this number, and return it if it has arrived...
///         # let _ = (id, token, number);
///         Ok(None)
///     }
///
///     async fn stop_waiting(&self, id: RunId, token: &str) -> laravel::Result<()> {
///         # let _ = (id, token);
///         Ok(())
///     }
///
///     async fn resume(&self, token: &str, value: String) -> laravel::Result<Vec<RunId>> {
///         // Add the value to the token's list, and return the runs that wait for it...
///         # let _ = (token, value);
///         Ok(Vec::new())
///     }
///
///     async fn waiting(&self, token: &str) -> laravel::Result<Vec<RunId>> {
///         # let _ = token;
///         Ok(Vec::new())
///     }
///
///     async fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> laravel::Result<()> {
///         # let _ = (id, attributes);
///         Ok(())
///     }
///
///     async fn renew(&self, id: RunId, lease: Duration) -> laravel::Result<bool> {
///         // Extend the lease...
///         # let _ = (id, lease);
///         Ok(true)
///     }
///
///     async fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> laravel::Result<bool> {
///         // Save how the advance ended, and give up the lease...
///         # let _ = (id, outcome, now);
///         Ok(true)
///     }
///
///     async fn find(&self, id: RunId) -> laravel::Result<Option<RunRecord>> {
///         # let _ = id;
///         Ok(None)
///     }
///
///     async fn entries(&self, id: RunId) -> laravel::Result<Vec<Entry>> {
///         # let _ = id;
///         Ok(Vec::new())
///     }
///
///     async fn list(&self, filter: Filter) -> laravel::Result<Vec<RunRecord>> {
///         # let _ = filter;
///         Ok(Vec::new())
///     }
///
///     async fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> laravel::Result<bool> {
///         # let _ = (id, reason, now);
///         Ok(false)
///     }
///
///     async fn retry(&self, id: RunId, now: Timestamp) -> laravel::Result<bool> {
///         # let _ = (id, now);
///         Ok(false)
///     }
///
///     async fn overdue(&self, now: Timestamp) -> laravel::Result<Vec<RunRecord>> {
///         # let _ = now;
///         Ok(Vec::new())
///     }
///
///     async fn prune(&self, before: Timestamp) -> laravel::Result<u64> {
///         # let _ = before;
///         Ok(0)
///     }
///
///     async fn prune_resumes(&self, before: Timestamp) -> laravel::Result<u64> {
///         # let _ = before;
///         Ok(0)
///     }
/// }
/// ```
pub trait Store: Send + Sync + 'static {
    /// Saves a new run as [`Status::Pending`]. [`RunRecord::new`] builds the record to save.
    ///
    /// When [`unique`](NewRun::unique) is set and an unfinished run already holds that key, saves
    /// nothing and returns that run's ID. Of two calls with one key, only one may save its run.
    /// A run holds its key until it completes, fails or is cancelled.
    fn create(&self, run: NewRun) -> impl Future<Output = Result<Option<RunId>>> + Send;

    /// Takes the run's lease for `lease`, makes the run [`Status::Running`], and returns it with
    /// its entries. A lease that has run out counts as given up.
    ///
    /// Of two calls for one run, only one may get [`Claim::Claimed`].
    fn claim(&self, id: RunId, lease: Duration) -> impl Future<Output = Result<Claim>> + Send;

    /// Saves an entry, in place of the run's entry of the same kind and name.
    ///
    /// Returns `false` when the run isn't [`Status::Running`], such as after a
    /// [`cancel`](Self::cancel). The run then stops before its next step.
    fn record(&self, id: RunId, entry: Entry) -> impl Future<Output = Result<bool>> + Send;

    /// Notes that the run waits for the token's value numbered `number`, counting from 1 in the
    /// order the values arrived, and returns that value when it has arrived. A run that gets its
    /// value no longer waits for the token.
    ///
    /// A run waits for one value of a token at a time: a later `wait` for the same token
    /// replaces the number it waits for.
    fn wait(&self, id: RunId, token: &str, number: u32) -> impl Future<Output = Result<Option<String>>> + Send;

    /// Notes that the run no longer waits for `token`, because its wait timed out.
    fn stop_waiting(&self, id: RunId, token: &str) -> impl Future<Output = Result<()>> + Send;

    /// Adds `value` to the end of the token's list, numbered one past the last, and returns the
    /// runs that wait for a number up to it. The store keeps the value while a run that has
    /// waited for the token remembers it, and otherwise until
    /// [`prune_resumes`](Self::prune_resumes) deletes it.
    ///
    /// A `resume` and a [`wait`](Self::wait) for one token can't miss each other.
    fn resume(&self, token: &str, value: String) -> impl Future<Output = Result<Vec<RunId>>> + Send;

    /// The runs that wait for a value of `token` now.
    fn waiting(&self, token: &str) -> impl Future<Output = Result<Vec<RunId>>> + Send;

    /// Replaces the run's attributes.
    fn set_attributes(
        &self,
        id: RunId,
        attributes: BTreeMap<String, String>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Extends the run's lease to `lease` from now, while an advance is still running.
    ///
    /// Returns `false` when the run isn't [`Status::Running`].
    fn renew(&self, id: RunId, lease: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// Saves how an advance ended at `now` and gives up the lease. [`RunRecord::end`] applies the
    /// outcome.
    ///
    /// A run that ends no longer waits, and gives up its [`unique`](NewRun::unique) key. A failed
    /// run remembers the tokens it waited for, so a [`retry`](Self::retry) reads on where it
    /// stopped. A completed run forgets them: the store deletes the values of each token no other
    /// run remembers, so a later run that waits for the token starts from value 1.
    ///
    /// A run with [`purge`](RunRecord::purge) set that completes or fails loses its data, as
    /// [`RunRecord::end`] applies it, and its entries lose their outputs and errors. It forgets
    /// its tokens even when it failed, since it can't be retried.
    ///
    /// Returns `false`, and saves nothing, when the run isn't [`Status::Running`].
    fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> impl Future<Output = Result<bool>> + Send;

    /// The run with this ID.
    fn find(&self, id: RunId) -> impl Future<Output = Result<Option<RunRecord>>> + Send;

    /// The run's entries, in the order the run first reached them.
    fn entries(&self, id: RunId) -> impl Future<Output = Result<Vec<Entry>>> + Send;

    /// The runs a filter selects, newest first.
    fn list(&self, filter: Filter) -> impl Future<Output = Result<Vec<RunRecord>>> + Send;

    /// Makes a run [`Status::Cancelled`] with the reason, finished at `now`, as
    /// [`RunRecord::cancel`] applies it, and gives up its [`unique`](NewRun::unique) key. It
    /// forgets the tokens it waited for, and loses its data with [`purge`](RunRecord::purge) set,
    /// as [`release`](Self::release) does for a completed run. Returns `false` when the run has
    /// already completed, failed or been cancelled, or doesn't exist.
    fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> impl Future<Output = Result<bool>> + Send;

    /// Makes a failed run [`Status::Pending`] again, due at `now`, without its error and without
    /// its failed entries. Returns `false` when the run hasn't failed, or lost its data.
    fn retry(&self, id: RunId, now: Timestamp) -> impl Future<Output = Result<bool>> + Send;

    /// The runs that should have advanced by `now` and haven't: pending and waiting runs whose
    /// `wake_at` has passed, waiting runs whose [`wait`](Self::wait) a [`resume`](Self::resume)
    /// has answered, and running runs whose lease has run out.
    fn overdue(&self, now: Timestamp) -> impl Future<Output = Result<Vec<RunRecord>>> + Send;

    /// Deletes the runs that finished before `before`, with their entries, and forgets the tokens
    /// they waited for. Returns how many runs it deleted.
    fn prune(&self, before: Timestamp) -> impl Future<Output = Result<u64>> + Send;

    /// Deletes the values that arrived before `before` for tokens no run remembers. Returns how
    /// many it deleted.
    fn prune_resumes(&self, before: Timestamp) -> impl Future<Output = Result<u64>> + Send;
}

#[doc(hidden)]
pub trait ErasedStore: Send + Sync + 'static {
    fn create(&self, run: NewRun) -> BoxFuture<'_, Result<Option<RunId>>>;
    fn claim(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<Claim>>;
    fn record(&self, id: RunId, entry: Entry) -> BoxFuture<'_, Result<bool>>;
    fn wait<'a>(&'a self, id: RunId, token: &'a str, number: u32) -> BoxFuture<'a, Result<Option<String>>>;
    fn stop_waiting<'a>(&'a self, id: RunId, token: &'a str) -> BoxFuture<'a, Result<()>>;
    fn resume<'a>(&'a self, token: &'a str, value: String) -> BoxFuture<'a, Result<Vec<RunId>>>;
    fn waiting<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Vec<RunId>>>;
    fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> BoxFuture<'_, Result<()>>;
    fn renew(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<bool>>;
    fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn find(&self, id: RunId) -> BoxFuture<'_, Result<Option<RunRecord>>>;
    fn entries(&self, id: RunId) -> BoxFuture<'_, Result<Vec<Entry>>>;
    fn list(&self, filter: Filter) -> BoxFuture<'_, Result<Vec<RunRecord>>>;
    fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn retry(&self, id: RunId, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn overdue(&self, now: Timestamp) -> BoxFuture<'_, Result<Vec<RunRecord>>>;
    fn prune(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>>;
    fn prune_resumes(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>>;
}

impl<S: Store> ErasedStore for S {
    fn create(&self, run: NewRun) -> BoxFuture<'_, Result<Option<RunId>>> {
        Box::pin(Store::create(self, run))
    }

    fn claim(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<Claim>> {
        Box::pin(Store::claim(self, id, lease))
    }

    fn record(&self, id: RunId, entry: Entry) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::record(self, id, entry))
    }

    fn wait<'a>(&'a self, id: RunId, token: &'a str, number: u32) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Store::wait(self, id, token, number))
    }

    fn stop_waiting<'a>(&'a self, id: RunId, token: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Store::stop_waiting(self, id, token))
    }

    fn resume<'a>(&'a self, token: &'a str, value: String) -> BoxFuture<'a, Result<Vec<RunId>>> {
        Box::pin(Store::resume(self, token, value))
    }

    fn waiting<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Vec<RunId>>> {
        Box::pin(Store::waiting(self, token))
    }

    fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::set_attributes(self, id, attributes))
    }

    fn renew(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::renew(self, id, lease))
    }

    fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::release(self, id, outcome, now))
    }

    fn find(&self, id: RunId) -> BoxFuture<'_, Result<Option<RunRecord>>> {
        Box::pin(Store::find(self, id))
    }

    fn entries(&self, id: RunId) -> BoxFuture<'_, Result<Vec<Entry>>> {
        Box::pin(Store::entries(self, id))
    }

    fn list(&self, filter: Filter) -> BoxFuture<'_, Result<Vec<RunRecord>>> {
        Box::pin(Store::list(self, filter))
    }

    fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::cancel(self, id, reason, now))
    }

    fn retry(&self, id: RunId, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::retry(self, id, now))
    }

    fn overdue(&self, now: Timestamp) -> BoxFuture<'_, Result<Vec<RunRecord>>> {
        Box::pin(Store::overdue(self, now))
    }

    fn prune(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>> {
        Box::pin(Store::prune(self, before))
    }

    fn prune_resumes(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>> {
        Box::pin(Store::prune_resumes(self, before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::RunId;

    fn new_run(id: RunId, now: Timestamp) -> NewRun {
        NewRun {
            id,
            workflow: "orders.checkout".into(),
            input: "{\"order_id\":1}".into(),
            context: "{}".into(),
            connection: "sync".into(),
            queue: "default".into(),
            created_at: now,
            wake_at: now,
            attributes: BTreeMap::from([("tenant".into(), "acme".into())]),
            unique: None,
            purge: false,
        }
    }

    /// What every store must do: hand a run's lease to one claimer at a time, keep a resume
    /// that arrives before its wait, give a resume to the run that waits, and number a token's
    /// values in order.
    pub(crate) async fn contract(store: &dyn ErasedStore) {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let id = RunId::generate();
        assert_eq!(store.create(new_run(id, now)).await.unwrap(), None);

        let Claim::Claimed(run, entries) = store.claim(id, Duration::from_secs(60)).await.unwrap() else {
            panic!("the first claim takes the lease");
        };
        assert_eq!(
            (run.status, run.input.as_str(), entries.len()),
            (Status::Running, "{\"order_id\":1}", 0)
        );
        assert_eq!(store.claim(id, Duration::from_secs(60)).await.unwrap(), Claim::Held);
        assert_eq!(run.attributes["tenant"], "acme");

        let entry = Entry {
            kind: Kind::Step,
            name: "charge card".into(),
            status: EntryStatus::Pending,
            tries: 1,
            output: None,
            error: Some("declined".into()),
            wake_at: Some(now),
            started_at: now,
            finished_at: None,
        };
        assert!(store.record(id, entry.clone()).await.unwrap());
        let completed = Entry {
            status: EntryStatus::Completed,
            tries: 2,
            output: Some("\"re_1\"".into()),
            error: None,
            finished_at: Some(now),
            ..entry
        };
        assert!(store.record(id, completed.clone()).await.unwrap());
        assert_eq!(
            store.entries(id).await.unwrap(),
            [completed],
            "an entry replaces its namesake"
        );

        // A resume before the wait is kept; a wait before the resume is given the value...
        assert!(store.resume("early", "1".into()).await.unwrap().is_empty());
        assert_eq!(store.wait(id, "early", 1).await.unwrap().as_deref(), Some("1"));
        assert_eq!(store.wait(id, "late", 1).await.unwrap(), None);
        assert_eq!(store.waiting("late").await.unwrap(), [id]);
        assert!(
            store.waiting("early").await.unwrap().is_empty(),
            "a run that took its value doesn't wait"
        );
        assert_eq!(store.resume("late", "2".into()).await.unwrap(), [id]);
        assert_eq!(store.wait(id, "late", 1).await.unwrap().as_deref(), Some("2"));

        // An inbox reads on by number, and a value that arrives while the run doesn't wait is kept...
        assert!(store.resume("late", "3".into()).await.unwrap().is_empty());
        assert_eq!(store.wait(id, "late", 2).await.unwrap().as_deref(), Some("3"));
        assert_eq!(store.wait(id, "late", 3).await.unwrap(), None);
        assert_eq!(store.resume("late", "4".into()).await.unwrap(), [id]);
        assert_eq!(store.wait(id, "timeout", 1).await.unwrap(), None);
        store.stop_waiting(id, "timeout").await.unwrap();
        assert!(store.resume("timeout", "5".into()).await.unwrap().is_empty());

        assert!(
            store
                .release(id, Outcome::Waiting { wake_at: None }, now)
                .await
                .unwrap()
        );
        assert!(
            !store
                .release(id, Outcome::Waiting { wake_at: None }, now)
                .await
                .unwrap()
        );
        let overdue: Vec<RunId> = store.overdue(now).await.unwrap().iter().map(|run| run.id).collect();
        assert_eq!(overdue, [id], "a value the run waits for and hasn't read is due");

        // Reading the value ends the wait, so the run is no longer due...
        assert!(matches!(
            store.claim(id, Duration::ZERO).await.unwrap(),
            Claim::Claimed(..)
        ));
        assert_eq!(store.wait(id, "late", 3).await.unwrap().as_deref(), Some("4"));
        assert!(
            store
                .release(id, Outcome::Waiting { wake_at: None }, now)
                .await
                .unwrap()
        );
        assert!(store.overdue(now).await.unwrap().is_empty(), "taken values aren't due");
        assert!(matches!(
            store.claim(id, Duration::ZERO).await.unwrap(),
            Claim::Claimed(..)
        ));
        let failed = Outcome::Failed {
            error: "the step `charge card` failed".into(),
        };
        assert!(store.release(id, failed, now).await.unwrap());
        assert_eq!(store.claim(id, Duration::from_secs(60)).await.unwrap(), Claim::Ended);

        let labels = BTreeMap::from([("tenant".into(), "acme".into()), ("phase".into(), "billing".into())]);
        store.set_attributes(id, labels).await.unwrap();
        let mut filter = Filter {
            status: Some(Status::Failed),
            workflow: None,
            attributes: BTreeMap::from([("phase".into(), "billing".into())]),
            limit: 10,
        };
        let listed = store.list(filter.clone()).await.unwrap();
        assert_eq!(listed.iter().map(|run| run.id).collect::<Vec<_>>(), [id]);
        assert_eq!(listed[0].attributes.len(), 2);
        filter.attributes.insert("tenant".into(), "other".into());
        assert!(
            store.list(filter).await.unwrap().is_empty(),
            "every attribute must match"
        );
        assert!(store.retry(id, now).await.unwrap());
        assert_eq!(store.find(id).await.unwrap().unwrap().status, Status::Pending);
        assert_eq!(store.overdue(now).await.unwrap().len(), 1);
        assert_eq!(
            store.wait(id, "late", 1).await.unwrap().as_deref(),
            Some("2"),
            "a retried run reads its values again"
        );
        assert!(store.cancel(id, Some("closed".into()), now).await.unwrap());
        assert!(!store.cancel(id, None, now).await.unwrap());
        let cancelled = store.find(id).await.unwrap().unwrap();
        assert_eq!(
            (cancelled.status, cancelled.error.as_deref()),
            (Status::Cancelled, Some("closed"))
        );
        assert_eq!(
            store.prune(now).await.unwrap(),
            0,
            "a run that finished at `now` isn't before it"
        );
        assert!(store.resume("unclaimed", "3".into()).await.unwrap().is_empty());
        assert_eq!(store.prune(now + jiff::SignedDuration::from_secs(1)).await.unwrap(), 1);
        assert_eq!(store.find(id).await.unwrap(), None);
        assert_eq!(store.prune_resumes(Timestamp::UNIX_EPOCH).await.unwrap(), 0);
        let later = Timestamp::now() + jiff::SignedDuration::from_secs(1);
        assert_eq!(
            store.prune_resumes(later).await.unwrap(),
            1,
            "a cancelled run's values are gone, and prune keeps the others until asked"
        );

        // An unfinished run holds its unique key, and a finished one gives it up...
        let (first, second, third) = (RunId::generate(), RunId::generate(), RunId::generate());
        let unique = |id| NewRun {
            unique: Some("orders.42".into()),
            ..new_run(id, now)
        };
        assert_eq!(store.create(unique(first)).await.unwrap(), None);
        assert_eq!(store.create(unique(second)).await.unwrap(), Some(first));
        assert_eq!(store.find(second).await.unwrap(), None);
        assert!(store.cancel(first, None, now).await.unwrap());
        assert_eq!(store.create(unique(third)).await.unwrap(), None);

        // A purged run loses its data when it finishes, and can't be retried...
        let purged = RunId::generate();
        let run = NewRun {
            purge: true,
            ..new_run(purged, now)
        };
        store.create(run).await.unwrap();
        assert!(matches!(
            store.claim(purged, Duration::ZERO).await.unwrap(),
            Claim::Claimed(..)
        ));
        let step = Entry {
            kind: Kind::Step,
            name: "read bank details".into(),
            status: EntryStatus::Completed,
            tries: 1,
            output: Some("\"DE89\"".into()),
            error: None,
            wake_at: None,
            started_at: now,
            finished_at: Some(now),
        };
        assert!(store.record(purged, step).await.unwrap());
        let failed = Outcome::Failed { error: "secret".into() };
        assert!(store.release(purged, failed, now).await.unwrap());
        let record = store.find(purged).await.unwrap().unwrap();
        assert_eq!(
            (
                record.status,
                record.input.as_str(),
                record.error,
                record.attributes.len()
            ),
            (Status::Failed, PURGED_INPUT, None, 1)
        );
        let entries = store.entries(purged).await.unwrap();
        assert_eq!(
            (entries[0].name.as_str(), entries[0].output.as_deref()),
            ("read bank details", None)
        );
        assert!(!store.retry(purged, now).await.unwrap());
    }

    #[tokio::test]
    async fn the_memory_store_keeps_the_contract() {
        contract(&memory::MemoryStore::default()).await;
    }

    #[cfg(feature = "database-sqlite")]
    #[tokio::test]
    async fn the_database_store_keeps_the_contract() {
        let directory = std::env::temp_dir().join(format!("laravel-workflow-store-{}", RunId::generate()));
        std::fs::create_dir_all(&directory).unwrap();
        let url = format!("sqlite://{}?mode=rwc", directory.join("store.sqlite").display());
        let app = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_config(move |config, _| {
                config.database.default = "primary".into();
                config
                    .database
                    .connections
                    .insert("primary".into(), crate::config::database::ConnectionConfig::new(url));
            })
            .create();

        app.scope(async || {
            let connection = crate::db::default_connection().unwrap();
            for sql in [
                "CREATE TABLE workflow_runs (id VARCHAR(36) PRIMARY KEY, workflow VARCHAR(255) NOT NULL, \
                 input TEXT NOT NULL, context TEXT NOT NULL, connection VARCHAR(255) NOT NULL, \
                 queue VARCHAR(255) NOT NULL, status VARCHAR(16) NOT NULL, output TEXT, error TEXT, \
                 wake_at BIGINT, leased_until BIGINT, created_at BIGINT NOT NULL, finished_at BIGINT, \
                 unique_key VARCHAR(255) UNIQUE, purge_data BOOLEAN NOT NULL DEFAULT FALSE)",
                "CREATE TABLE workflow_steps (id INTEGER PRIMARY KEY AUTOINCREMENT, run_id VARCHAR(36) NOT NULL, \
                 kind VARCHAR(8) NOT NULL, name VARCHAR(255) NOT NULL, status VARCHAR(16) NOT NULL, \
                 tries INTEGER NOT NULL, output TEXT, error TEXT, wake_at BIGINT, started_at BIGINT NOT NULL, \
                 finished_at BIGINT, UNIQUE (run_id, kind, name))",
                "CREATE TABLE workflow_waits (token VARCHAR(255) NOT NULL, run_id VARCHAR(36) NOT NULL, \
                 number INTEGER, resumed_at BIGINT, PRIMARY KEY (token, run_id))",
                "CREATE TABLE workflow_resumes (token VARCHAR(255) NOT NULL, number BIGINT NOT NULL, \
                 value TEXT NOT NULL, created_at BIGINT NOT NULL, PRIMARY KEY (token, number))",
                "CREATE TABLE workflow_attributes (run_id VARCHAR(36) NOT NULL, name VARCHAR(255) NOT NULL, \
                 value VARCHAR(255) NOT NULL, PRIMARY KEY (run_id, name))",
            ] {
                connection
                    .query(crate::db::sqlx::AssertSqlSafe(sql))
                    .statement()
                    .await
                    .unwrap();
            }
            let database = crate::context::Context::expect("a test")
                .services()
                .built::<crate::db::DatabaseManager>()
                .unwrap();
            let store = database::DatabaseStore::new(database, &crate::config::workflow::DatabaseStore::new()).unwrap();

            contract(&store).await;
        })
        .await;
        std::fs::remove_dir_all(directory).unwrap();
    }
}

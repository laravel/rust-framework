use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::{Timestamp, ZonedDateTimeArithmetic};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::Instrument;

use super::ErasedStore;
use super::store::{Entry, EntryStatus, Kind};
use super::{RunId, Token};
use crate::exceptions::panic;
use crate::time::Moment;
use crate::{Error, Result};

/// How many times a step runs before it fails for good, unless it sets [`Step::tries`].
const TRIES: u32 = 3;

/// How long a step waits before each retry, unless it sets [`Step::backoff`]. The last repeats.
const BACKOFF: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(60)];

/// How many times a run may read one inbox. Every read replays on every advance.
const INBOX_READS: u32 = 1000;

/// One advance of a workflow run, which `handle` receives. Every durable operation is a method
/// on the run: [`step`](Self::step), [`sleep`](Self::sleep), [`sleep_until`](Self::sleep_until),
/// [`wait_for`](Self::wait_for), [`wait`](Self::wait), [`inbox_for`](Self::inbox_for) and
/// [`inbox`](Self::inbox).
///
/// Each advance calls `handle` from the top. An operation the run already recorded returns its
/// recorded result at once, and the first one that isn't recorded does its work. When the run
/// must wait, for a sleep, a token or a step's retry, it suspends: the advance ends, and a later
/// one continues.
pub struct Run {
    id: RunId,
    started_at: Timestamp,
    store: Arc<dyn ErasedStore>,
    workflow: &'static str,
    replacements: HashMap<String, String>,
    state: Mutex<State>,
    attributes: Mutex<BTreeMap<String, String>>,
}

#[derive(Default)]
pub(super) struct State {
    journal: HashMap<(Kind, String), Entry>,
    /// The operations this advance has reached, to catch a name used twice.
    reached: HashSet<(Kind, String)>,
    /// How many unnamed sleeps this advance has reached, which numbers them.
    sleeps: u32,
    /// How many waits and inboxes without a token this advance has made, which numbers their
    /// tokens.
    waits: u32,
    /// How many operations are doing work or talking to the store.
    active: usize,
    /// How many unnamed sleeps are suspended, to catch one that overlaps another operation.
    unnamed_sleeping: usize,
    /// Whether an operation suspended the run.
    suspended: bool,
    /// The earliest time an operation that suspended the run has something to do.
    wake_at: Option<Timestamp>,
    /// The last operation that returned, which an error names.
    passed: Option<String>,
    pub(super) ending: Option<Ending>,
}

/// Why an advance must end however `handle` goes on.
#[derive(Debug)]
pub(super) enum Ending {
    /// The run broke a rule the runtime checks, or its journal doesn't decode: it fails.
    Broken(Error),
    /// The store couldn't be read or written: the advance fails, and the queue retries it.
    Store(Error),
    /// The run was cancelled while it was advancing.
    Cancelled,
}

impl Run {
    pub(super) fn new(
        id: RunId,
        workflow: &'static str,
        started_at: Timestamp,
        store: Arc<dyn ErasedStore>,
        entries: Vec<Entry>,
        attributes: BTreeMap<String, String>,
        replacements: HashMap<String, String>,
    ) -> Self {
        let journal = entries
            .into_iter()
            .map(|entry| ((entry.kind, entry.name.clone()), entry))
            .collect();

        Self {
            id,
            started_at,
            store,
            workflow,
            replacements,
            state: Mutex::new(State {
                journal,
                ..State::default()
            }),
            attributes: Mutex::new(attributes),
        }
    }

    /// The run's labels, from [`PendingStart::attribute`](super::PendingStart::attribute) and
    /// [`set_attribute`](Self::set_attribute).
    #[must_use]
    pub fn attributes(&self) -> BTreeMap<String, String> {
        self.attributes.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Labels the run, such as with the phase it has reached, so `workflow:list --attribute`
    /// finds it and `workflow:show` shows it. The last value set for a name wins.
    ///
    /// The run saves its attributes when the advance ends, as it suspends, completes or fails. A
    /// replay sets each attribute again in the same order, so it ends with the same values and
    /// writes nothing.
    ///
    /// ```no_run
    /// # use laravel::workflow::Run;
    /// # fn example(run: &Run) {
    /// run.set_attribute("phase", "shipping");
    /// # }
    /// ```
    pub fn set_attribute(&self, name: impl Into<String>, value: impl Into<String>) {
        self.attributes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.into(), value.into());
    }

    /// The run's ID, which [`start`](super::Workflow::start) returned. It is the same in every
    /// advance, so it makes a stable idempotency key with a step's name.
    #[must_use]
    pub const fn id(&self) -> RunId {
        self.id
    }

    /// When the run was started. It is the same in every advance.
    #[must_use]
    pub const fn started_at(&self) -> Timestamp {
        self.started_at
    }

    /// A step: work that runs once, whose result the run records under `name`.
    ///
    /// The work is any future that returns a `laravel::Result<T>`, where `T` serializes, such as
    /// an async method call or an async block. Pass it without `.await`: the run awaits it only
    /// when the journal has no result for the step, and otherwise returns the recorded result.
    ///
    /// A step that fails runs again, up to three tries, with a backoff of 10 seconds and then a
    /// minute, or at the time it gives with [`retry_after`]. A step that returns [`fatal`] or is
    /// out of tries fails with a [`StepFailed`]. A step that panics counts as a failed try.
    ///
    /// ```no_run
    /// # use laravel::workflow::Run;
    /// # async fn charge() -> laravel::Result<String> { Ok(String::new()) }
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(run: &Run) -> laravel::Result<()> {
    /// let receipt = run
    ///     .step("charge card", charge())
    ///     .tries(5)
    ///     .backoff([10.seconds(), 1.minutes()])
    ///     .timeout(30.seconds())
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn step<W>(&self, name: impl Into<String>, work: W) -> Step<'_, W> {
        Step {
            run: self,
            name: name.into(),
            work,
            tries: TRIES,
            backoff: BACKOFF.to_vec(),
            timeout: None,
        }
    }

    /// Suspends the run for `span`, such as `3.days()`. No worker holds the run while it sleeps.
    ///
    /// Sleeps are numbered in the order the run reaches them. A sleep that overlaps another
    /// operation, as inside `task::try_join!`, needs a name: `run.sleep(1.hours()).named("cooling off")`.
    pub fn sleep(&self, span: impl Into<ZonedDateTimeArithmetic>) -> Sleep<'_> {
        Sleep {
            run: self,
            until: Until::After(crate::clock::exact_duration(span)),
            name: None,
        }
    }

    /// Suspends the run until a time, as a [`Timestamp`] or a [`ZonedDateTime`](crate::time::ZonedDateTime).
    pub fn sleep_until(&self, time: impl Into<Timestamp>) -> Sleep<'_> {
        Sleep {
            run: self,
            until: Until::At(time.into()),
            name: None,
        }
    }

    /// Suspends the run until [`workflow::resume`](super::resume) gives `token` a value, and
    /// returns the value. A token identifies the wait, so a run waits for each token once.
    ///
    /// The token is a string, or a [`Token<T>`](super::Token) that names the value's type for
    /// the code that resumes it. [`Wait::timeout`] stops waiting after a while and returns `None`
    /// then.
    pub fn wait_for<T>(&self, token: impl Into<Token<T>>) -> Wait<'_, T> {
        let token = token.into();

        Wait {
            run: self,
            kind: Kind::Wait,
            name: token.as_str().to_owned(),
            token,
            number: 1,
            value: PhantomData,
        }
    }

    /// A wait for a token the run makes, so a [resume URL](Wait::resume_url) needs no token of
    /// your own. Build the URL from the wait, send it in a step, then await the wait:
    ///
    /// ```no_run
    /// # use laravel::workflow::Run;
    /// # #[derive(serde::Serialize, serde::Deserialize)] enum Decision { Approved, Rejected }
    /// # async fn email(approve: String, reject: String) -> laravel::Result<()> { Ok(()) }
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(run: &Run) -> laravel::Result<()> {
    /// let decision = run.wait::<Decision>();
    /// let approve = decision.resume_url(Decision::Approved)?.to_string();
    /// let reject = decision.resume_url(Decision::Rejected)?.to_string();
    ///
    /// run.step("email the manager", email(approve, reject)).await?;
    ///
    /// let decision = decision.timeout(3.days()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The token is the run's ID and a number, such as `0193b1a2-….1`, so every advance makes the
    /// same one. Waits and [inboxes](Self::inbox) without a token are numbered together in the
    /// order the run makes them, so adding one before another changes the other's token, and a URL
    /// a run in flight already sent stops reaching it. Use [`wait_for`](Self::wait_for) with a
    /// token of your own when that matters. Making a wait while another operation is running, as
    /// inside `task::try_join!`, fails the run, since the order could change on a replay.
    pub fn wait<T>(&self) -> Wait<'_, T> {
        self.wait_for(self.generate_token("a wait", "wait_for"))
    }

    /// An inbox for `token`: a wait that takes many values. Each [`next`](Inbox::next) suspends
    /// the run until a value arrives, and returns the values in the order they arrived, so a run
    /// can loop over approvals, replies or webhook deliveries:
    ///
    /// ```no_run
    /// # use std::collections::HashSet;
    /// # use laravel::workflow::Run;
    /// # #[derive(serde::Serialize, serde::Deserialize)] struct Vote { approver_id: i64, approve: bool }
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(run: &Run, expense_id: i64) -> laravel::Result<bool> {
    /// let mut votes = run.inbox_for::<Vote>(format!("expenses.{expense_id}.votes"));
    /// let mut approvers = HashSet::new();
    ///
    /// while let Some(vote) = votes.next().timeout(5.days()).await? {
    ///     if !vote.approve {
    ///         return Ok(false);
    ///     }
    ///     approvers.insert(vote.approver_id);
    ///     if approvers.len() == 2 {
    ///         return Ok(true);
    ///     }
    /// }
    ///
    /// Ok(false)
    /// # }
    /// ```
    ///
    /// [`workflow::resume`](super::resume) adds a value to the token's inbox. The inbox sees the
    /// values that arrived before the run reached it, and every run that reads a token reads all
    /// of its values. A run reads one inbox at most 1,000 times.
    pub fn inbox_for<T>(&self, token: impl Into<Token<T>>) -> Inbox<'_, T> {
        Inbox {
            run: self,
            token: token.into(),
            reads: 0,
            received: 0,
            value: PhantomData,
        }
    }

    /// An inbox for a token the run makes, as [`wait`](Self::wait) makes one for a single value.
    /// Build the inbox's [resume URLs](Inbox::resume_url) before its first read, and send them in
    /// a step.
    pub fn inbox<T>(&self) -> Inbox<'_, T> {
        self.inbox_for(self.generate_token("an inbox", "inbox_for"))
    }

    /// The next generated token. Fails the run when another operation is running, since the
    /// order could change on a replay.
    fn generate_token<T>(&self, what: &str, method: &str) -> Token<T> {
        let mut state = self.state();
        if state.active > 0 || state.suspended {
            let error = crate::error::fail(format!(
                "the workflow `{}` makes {what} without a token while another operation is running: \
                     give it a token, as in `run.{method}::<T>(\"..\")`",
                self.workflow
            ));
            state.ending.get_or_insert(Ending::Broken(error));
        }
        state.waits += 1;

        Token::new(format!("{}.{}", self.id, state.waits))
    }

    /// Resolve the workflow's services, which the generated `handle` awaits before the user's.
    #[doc(hidden)]
    pub async fn __prepare<T>(&self, resolve: impl Future<Output = Result<T>>) -> Result<T> {
        let _active = self.activate();

        resolve.await
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark an operation as busy until the guard drops, so the executor waits for it.
    fn activate(&self) -> Active<'_> {
        self.state().active += 1;

        Active(self)
    }

    /// Check the operation's name and return what the journal holds for it. Fails the run when
    /// the name was already used, or an unnamed sleep overlaps another operation.
    fn reach(&self, kind: Kind, name: &str, unnamed_sleep: bool) -> Result<Option<Entry>> {
        let mut state = self.state();
        if let Some(Ending::Broken(error)) = &state.ending {
            return Err(error.clone());
        }
        let overlaps = if unnamed_sleep {
            state.active > 0 || state.suspended
        } else {
            state.unnamed_sleeping > 0
        };
        if overlaps {
            let error = crate::error::fail(format!(
                "the workflow `{}` has a sleep that overlaps another operation: name it, as in \
                     `run.sleep(..).named(\"..\")`",
                self.workflow
            ));
            return Err(state.break_with(error));
        }
        if !state.reached.insert((kind, name.to_owned())) {
            let what = match kind {
                Kind::Step => format!("the step `{name}` runs twice: give each step its own name"),
                Kind::Sleep => format!("the sleep `{name}` is reached twice: give each sleep its own name"),
                Kind::Wait => format!("the token `{name}` is waited for twice: give each wait its own token"),
                Kind::Inbox => format!("the inbox read `{name}` is reached twice: read each token's inbox once"),
            };
            let error = crate::error::fail(format!("the workflow `{}` {what}", self.workflow));
            return Err(state.break_with(error));
        }

        Ok(state.journal.get(&(kind, name.to_owned())).cloned())
    }

    /// Save an entry. Ends the advance when the store fails or the run was cancelled.
    async fn record(&self, entry: Entry) -> Result<()> {
        let key = (entry.kind, entry.name.clone());
        match self.store.record(self.id, entry.clone()).await {
            Ok(true) => {
                self.state().journal.insert(key, entry);
                Ok(())
            }
            Ok(false) => Err(self.end(Ending::Cancelled)),
            Err(error) => Err(self.end(Ending::Store(error))),
        }
    }

    /// Note that an operation returned, for errors that name the last one.
    fn pass(&self, kind: Kind, name: &str) {
        self.state().passed = Some(format!("{} `{name}`", kind.as_str()));
    }

    pub(super) fn passed(&self) -> Option<String> {
        self.state().passed.clone()
    }

    /// End the advance, and return an error for `handle` to see.
    fn end(&self, ending: Ending) -> Error {
        let error = match &ending {
            Ending::Broken(error) | Ending::Store(error) => error.clone(),
            Ending::Cancelled => crate::error::fail("the workflow run was cancelled"),
        };
        self.state().ending.get_or_insert(ending);

        error
    }

    /// Suspend the run until `wake_at`, or until a resume when it's `None`, and never return.
    async fn suspend<T>(&self, wake_at: Option<Timestamp>, unnamed_sleep: bool) -> T {
        {
            let mut state = self.state();
            state.suspended = true;
            if unnamed_sleep {
                state.unnamed_sleeping += 1;
            }
            if let Some(wake_at) = wake_at {
                state.wake_at = Some(state.wake_at.map_or(wake_at, |earliest| earliest.min(wake_at)));
            }
        }

        std::future::pending().await
    }
}

impl State {
    fn break_with(&mut self, error: Error) -> Error {
        self.ending.get_or_insert(Ending::Broken(error.clone()));

        error
    }

    /// Whether `handle` is waiting on an operation that is doing work.
    pub(super) const fn is_busy(&self) -> bool {
        self.active > 0
    }

    pub(super) const fn suspension(&self) -> Option<Option<Timestamp>> {
        if self.suspended { Some(self.wake_at) } else { None }
    }
}

impl fmt::Debug for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id)
            .field("workflow", &self.workflow)
            .finish_non_exhaustive()
    }
}

struct Active<'a>(&'a Run);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.state().active -= 1;
    }
}

/// The time on the application's clock, which journal entries use, so a test can move it.
fn now() -> Timestamp {
    Timestamp::try_from(crate::clock::system_now()).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn later(time: Timestamp, after: Duration) -> Timestamp {
    jiff::SignedDuration::try_from(after)
        .ok()
        .and_then(|after| time.checked_add(after).ok())
        .unwrap_or(Timestamp::MAX)
}

fn entry(kind: Kind, name: &str, status: EntryStatus, started_at: Timestamp) -> Entry {
    Entry {
        kind,
        name: name.to_owned(),
        status,
        tries: 0,
        output: None,
        error: None,
        wake_at: None,
        started_at,
        finished_at: None,
    }
}

/// A step's work, its name and its options, from [`Run::step`]. Await it to run the work, or to
/// return what the run recorded for it.
#[must_use = "a step does nothing unless awaited"]
pub struct Step<'r, W> {
    run: &'r Run,
    name: String,
    work: W,
    tries: u32,
    backoff: Vec<Duration>,
    timeout: Option<Duration>,
}

impl<W> fmt::Debug for Step<'_, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Step")
            .field("name", &self.name)
            .field("tries", &self.tries)
            .finish_non_exhaustive()
    }
}

impl<W> Step<'_, W> {
    /// Run at most this many times; at least one. Defaults to three.
    pub fn tries(mut self, tries: u32) -> Self {
        self.tries = tries.max(1);
        self
    }

    /// Wait this long before each retry, in order: the last repeats once the list runs out.
    /// Defaults to 10 seconds, then a minute.
    pub fn backoff(mut self, delays: impl IntoIterator<Item = impl Into<ZonedDateTimeArithmetic>>) -> Self {
        self.backoff = delays.into_iter().map(crate::clock::exact_duration).collect();
        self
    }

    /// Let one try run at most this long. A try that runs longer fails.
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.timeout = Some(crate::clock::exact_duration(timeout));
        self
    }
}

impl<'r, W, T> IntoFuture for Step<'r, W>
where
    W: IntoFuture<Output = Result<T>> + Send + 'r,
    W::IntoFuture: Send + 'r,
    T: Serialize + DeserializeOwned + Send + 'r,
{
    type Output = Result<T>;
    type IntoFuture = BoxFuture<'r, Result<T>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl<'r, W, T> Step<'r, W>
where
    W: IntoFuture<Output = Result<T>> + Send + 'r,
    W::IntoFuture: Send + 'r,
    T: Serialize + DeserializeOwned + Send + 'r,
{
    async fn run(self) -> Result<T> {
        let Self {
            run,
            name,
            work,
            tries: max_tries,
            backoff,
            timeout,
        } = self;
        let recorded = run.reach(Kind::Step, &name, false)?;
        let mut tried = 0;
        if let Some(recorded) = &recorded {
            match recorded.status {
                EntryStatus::Completed => {
                    run.pass(Kind::Step, &name);
                    return decode(run, &name, recorded.output.as_deref().unwrap_or("null"));
                }
                EntryStatus::Failed => {
                    run.pass(Kind::Step, &name);
                    return Err(StepFailed::new(&name, recorded.error.clone().unwrap_or_default()).into());
                }
                EntryStatus::Pending => match recorded.wake_at {
                    Some(wake_at) if wake_at > now() => return run.suspend(Some(wake_at), false).await,
                    _ => tried = recorded.tries,
                },
            }
        }
        let started_at = recorded.as_ref().map_or_else(now, |recorded| recorded.started_at);

        let active = run.activate();
        let tries = tried + 1;
        let (output, tries) = match run.replacements.get(&name) {
            Some(replacement) => (decode(run, &name, replacement), tried),
            None => (attempt(run, &name, tries, timeout, work).await, tries),
        };
        let mut entry = entry(Kind::Step, &name, EntryStatus::Completed, started_at);
        entry.tries = tries;
        match output {
            Ok(value) => {
                entry.output = Some(serde_json::to_string(&value)?);
                entry.finished_at = Some(now());
                run.record(entry).await?;
                run.pass(Kind::Step, &name);

                Ok(value)
            }
            Err(error) => {
                let message = format!("{error:#}");
                entry.error = Some(message.clone());
                if error.is::<Fatal>() || tries >= max_tries {
                    entry.status = EntryStatus::Failed;
                    entry.finished_at = Some(now());
                    run.record(entry).await?;
                    run.pass(Kind::Step, &name);

                    return Err(StepFailed::new(&name, message).into());
                }

                let wake_at = match error.downcast_ref::<RetryAfter>() {
                    Some(RetryAfter { at, .. }) => Timestamp::try_from(at.time()).unwrap_or(Timestamp::MAX),
                    None => later(now(), backoff_after(&backoff, tries)),
                };
                tracing::warn!(
                    target: "laravel::workflow",
                    run = %run.id,
                    workflow = run.workflow,
                    step = %name,
                    r#try = tries,
                    error = %message,
                    "A workflow step failed, and will be tried again",
                );
                entry.status = EntryStatus::Pending;
                entry.wake_at = Some(wake_at);
                run.record(entry).await?;
                drop(active);

                run.suspend(Some(wake_at), false).await
            }
        }
    }
}

/// The wait before the retry after `tries` tries: the last delay repeats once the list runs out.
fn backoff_after(backoff: &[Duration], tries: u32) -> Duration {
    let index = usize::try_from(tries.saturating_sub(1)).unwrap_or(usize::MAX);

    backoff
        .get(index)
        .or_else(|| backoff.last())
        .copied()
        .unwrap_or_default()
}

/// Try a step's work once, within its timeout, counting a panic as a failed try.
async fn attempt<W, T>(run: &Run, name: &str, tries: u32, timeout: Option<Duration>, work: W) -> Result<T>
where
    W: IntoFuture<Output = Result<T>>,
{
    let span = tracing::info_span!(
        target: "laravel::workflow",
        "step",
        run = %run.id,
        workflow = run.workflow,
        step = %name,
        r#try = i64::from(tries),
        otel.name = %format_args!("step {name}"),
        otel.status_code = tracing::field::Empty,
    );
    let current = CurrentStep {
        key: format!("{}:{name}", run.id),
        name: name.to_owned(),
        attempt: tries,
    };
    let work = CURRENT_STEP.scope(current, work.into_future());
    let limited = async move {
        match timeout {
            Some(limit) => tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
                Err(crate::error::fail(format!(
                    "the step ran longer than its timeout of {}",
                    crate::time::ExactDuration::from(limit)
                )))
            }),
            None => work.await,
        }
    };

    let output = panic::catch(limited).instrument(span.clone()).await;
    if output.is_err() {
        span.record("otel.status_code", "error");
    }

    output
}

tokio::task_local! {
    static CURRENT_STEP: CurrentStep;
}

/// The step whose work is running, from [`current_step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentStep {
    key: String,
    name: String,
    attempt: u32,
}

impl CurrentStep {
    /// A key that is the same on every try of the step, and differs between steps and runs: the
    /// run's ID and the step's name, as in `0193b1a2-…:charge card`. Pass it as an API's
    /// idempotency key, so a try that runs again after a crash doesn't repeat the call.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The step's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Which try this is, counting from 1.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }
}

/// The step whose work is running, with a stable [`key`](CurrentStep::key) for an API's
/// idempotency key, and the try's [`attempt`](CurrentStep::attempt) number.
///
/// ```no_run
/// # struct Stripe;
/// # impl Stripe { async fn charge(&self, cents: i64, key: &str) -> laravel::Result<String> { Ok(String::new()) } }
/// use laravel::workflow;
///
/// async fn charge(stripe: &Stripe, cents: i64) -> laravel::Result<String> {
///     let step = workflow::current_step();
///
///     stripe.charge(cents, step.key()).await
/// }
/// ```
///
/// # Panics
///
/// Panics outside a step's work, such as in `handle` itself.
#[must_use]
#[track_caller]
pub fn current_step() -> CurrentStep {
    CURRENT_STEP
        .try_with(Clone::clone)
        .unwrap_or_else(|_| panic!("laravel::workflow::current_step() is called outside a workflow step's work"))
}

fn decode<T: DeserializeOwned>(run: &Run, name: &str, output: &str) -> Result<T> {
    serde_json::from_str(output).map_err(|error| {
        run.end(Ending::Broken(crate::error::fail(format!(
            "the step `{name}` of the workflow `{}` recorded a value that doesn't decode as `{}`: {error}",
            run.workflow,
            std::any::type_name::<T>()
        ))))
    })
}

#[derive(Debug, Clone, Copy)]
enum Until {
    After(Duration),
    At(Timestamp),
}

/// A sleep, from [`Run::sleep`] or [`Run::sleep_until`]. Await it to suspend the run until the
/// time comes.
#[derive(Debug)]
#[must_use = "a sleep does nothing unless awaited"]
pub struct Sleep<'r> {
    run: &'r Run,
    until: Until,
    name: Option<String>,
}

impl Sleep<'_> {
    /// Name the sleep, which a sleep that overlaps another operation needs, and which
    /// `workflow:show` lists.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    async fn run(self) -> Result<()> {
        let run = self.run;
        let unnamed = self.name.is_none();
        let name = self.name.unwrap_or_else(|| {
            let mut state = run.state();
            state.sleeps += 1;
            format!("sleep {}", state.sleeps)
        });
        let recorded = run.reach(Kind::Sleep, &name, unnamed)?;

        let active = run.activate();
        let wake_at = match &recorded {
            Some(recorded) if recorded.status == EntryStatus::Completed => {
                run.pass(Kind::Sleep, &name);
                return Ok(());
            }
            Some(recorded) => recorded.wake_at.unwrap_or_else(now),
            None => {
                let started_at = now();
                let wake_at = match self.until {
                    Until::After(duration) => later(started_at, duration),
                    Until::At(time) => time,
                };
                let mut entry = entry(Kind::Sleep, &name, EntryStatus::Pending, started_at);
                entry.wake_at = Some(wake_at);
                run.record(entry).await?;
                wake_at
            }
        };
        if wake_at > now() {
            drop(active);
            return run.suspend(Some(wake_at), unnamed).await;
        }

        let started_at = recorded.map_or(wake_at, |recorded| recorded.started_at);
        let mut entry = entry(Kind::Sleep, &name, EntryStatus::Completed, started_at);
        entry.wake_at = Some(wake_at);
        entry.finished_at = Some(now());
        run.record(entry).await?;
        run.pass(Kind::Sleep, &name);

        Ok(())
    }
}

impl<'r> IntoFuture for Sleep<'r> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'r, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// A wait for a token's value, from [`Run::wait_for`], [`Run::wait`] or [`Inbox::next`]. Await
/// it to suspend the run until [`workflow::resume`](super::resume) gives the token a value.
#[derive(Debug)]
#[must_use = "a wait does nothing unless awaited"]
pub struct Wait<'r, T> {
    run: &'r Run,
    token: Token<T>,
    /// The journal entry: a wait's token, or an inbox's token and the read's number.
    kind: Kind,
    name: String,
    /// Which of the token's values the wait reads, counting from 1.
    number: u32,
    value: PhantomData<fn() -> T>,
}

impl<'r, T> Wait<'r, T> {
    /// The token the wait is for, which [`workflow::resume`](super::resume) resumes with a `T`.
    #[must_use]
    pub const fn token(&self) -> &Token<T> {
        &self.token
    }

    /// A [resume URL](super::resume_url) that resumes this wait with `value`.
    ///
    /// # Errors
    ///
    /// Fails like [`workflow::resume_url`](super::resume_url).
    #[track_caller]
    pub fn resume_url(&self, value: impl Into<T>) -> Result<super::ResumeUrl>
    where
        T: Serialize,
    {
        super::resume_url(&self.token, value.into())
    }

    /// A [webhook URL](super::webhook_url) that resumes this wait with a request's JSON body.
    ///
    /// # Errors
    ///
    /// Fails like [`workflow::webhook_url`](super::webhook_url).
    #[track_caller]
    pub fn webhook_url(&self) -> Result<super::ResumeUrl> {
        super::webhook_url(&self.token)
    }

    /// Stop waiting after `span`, such as `11.days()`. The wait then returns `Some(value)` when a
    /// resume comes first, and `None` when the time passes first.
    pub fn timeout(self, span: impl Into<ZonedDateTimeArithmetic>) -> TimedWait<'r, T> {
        TimedWait {
            wait: self,
            timeout: crate::clock::exact_duration(span),
        }
    }
}

impl<'r, T: DeserializeOwned + Send + 'r> IntoFuture for Wait<'r, T> {
    type Output = Result<T>;
    type IntoFuture = BoxFuture<'r, Result<T>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let value = wait(&self, None).await?;
            let value = value.ok_or_else(|| crate::error::fail("the wait has no timeout, but timed out"))?;

            decode_value(self.run, &self.name, &value)
        })
    }
}

/// A wait that stops after a while, from [`Wait::timeout`]. Await it for `Some(value)`, or `None`
/// when the time passes first.
#[derive(Debug)]
#[must_use = "a wait does nothing unless awaited"]
pub struct TimedWait<'r, T> {
    wait: Wait<'r, T>,
    timeout: Duration,
}

impl<'r, T: DeserializeOwned + Send + 'r> IntoFuture for TimedWait<'r, T> {
    type Output = Result<Option<T>>;
    type IntoFuture = BoxFuture<'r, Result<Option<T>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            match wait(&self.wait, Some(self.timeout)).await? {
                Some(value) => decode_value(self.wait.run, &self.wait.name, &value).map(Some),
                None => Ok(None),
            }
        })
    }
}

/// Wait for the token's value, as JSON, or `None` once the timeout has passed.
async fn wait<T>(wait: &Wait<'_, T>, timeout: Option<Duration>) -> Result<Option<String>> {
    let Wait {
        run,
        token,
        kind,
        name,
        number,
        ..
    } = wait;
    let (run, kind) = (*run, *kind);
    let recorded = run.reach(kind, name, false)?;
    if let Some(recorded) = recorded
        .as_ref()
        .filter(|recorded| recorded.status == EntryStatus::Completed)
    {
        run.pass(kind, name);
        return Ok(recorded.output.clone());
    }

    let active = run.activate();
    let (started_at, wake_at) = match &recorded {
        Some(recorded) => (recorded.started_at, recorded.wake_at),
        None => {
            let started_at = now();
            let mut entry = entry(kind, name, EntryStatus::Pending, started_at);
            entry.wake_at = timeout.map(|timeout| later(started_at, timeout));
            run.record(entry.clone()).await?;
            (started_at, entry.wake_at)
        }
    };
    let token = token.as_str();
    let value = match run.store.wait(run.id, token, *number).await {
        Ok(value) => value,
        Err(error) => return Err(run.end(Ending::Store(error))),
    };
    if value.is_none() {
        if wake_at.is_none_or(|wake_at| wake_at > now()) {
            drop(active);
            return run.suspend(wake_at, false).await;
        }
        if let Err(error) = run.store.stop_waiting(run.id, token).await {
            return Err(run.end(Ending::Store(error)));
        }
    }

    let mut entry = entry(kind, name, EntryStatus::Completed, started_at);
    entry.output = value.clone();
    entry.wake_at = wake_at;
    entry.finished_at = Some(now());
    run.record(entry).await?;
    run.pass(kind, name);

    Ok(value)
}

/// A token that takes many values, from [`Run::inbox_for`] or [`Run::inbox`]. Read its values
/// in the order they arrived with [`next`](Self::next).
#[derive(Debug)]
pub struct Inbox<'r, T> {
    run: &'r Run,
    token: Token<T>,
    /// How many times the run has read the inbox.
    reads: u32,
    /// How many of those reads returned a value, rather than timing out.
    received: u32,
    value: PhantomData<fn() -> T>,
}

impl<'r, T> Inbox<'r, T> {
    /// The inbox's token, which [`workflow::resume`](super::resume) resumes with a `T`.
    #[must_use]
    pub const fn token(&self) -> &Token<T> {
        &self.token
    }

    /// A [resume URL](super::resume_url) that adds `value` to the inbox on each request.
    ///
    /// # Errors
    ///
    /// Fails like [`workflow::resume_url`](super::resume_url).
    #[track_caller]
    pub fn resume_url(&self, value: impl Into<T>) -> Result<super::ResumeUrl>
    where
        T: Serialize,
    {
        super::resume_url(&self.token, value.into())
    }

    /// A [webhook URL](super::webhook_url) that adds each request's JSON body to the inbox.
    ///
    /// # Errors
    ///
    /// Fails like [`workflow::webhook_url`](super::webhook_url).
    #[track_caller]
    pub fn webhook_url(&self) -> Result<super::ResumeUrl> {
        super::webhook_url(&self.token)
    }

    /// A wait for the inbox's next value. Await it for the value, or add
    /// [`timeout`](Wait::timeout) for `None` when no value arrives in time. A value that arrives
    /// after a read timed out goes to the next read.
    ///
    /// Each read is recorded as the token and the read's number, as in `expenses.7.votes #2`.
    /// Reading an inbox more than 1,000 times fails the run: hand a long conversation to a new
    /// run instead.
    #[expect(
        clippy::should_implement_trait,
        reason = "a read is a durable wait to await, which may time out, not an iterator's item"
    )]
    pub fn next(&mut self) -> Wait<'r, T> {
        if self.reads > 0 {
            let previous = (Kind::Inbox, read_name(self.token.as_str(), self.reads));
            let state = self.run.state();
            if state
                .journal
                .get(&previous)
                .is_some_and(|read| read.status == EntryStatus::Completed && read.output.is_some())
            {
                self.received += 1;
            }
        }
        self.reads += 1;
        if self.reads > INBOX_READS {
            let error = crate::error::fail(format!(
                "the workflow `{}` reads the inbox `{}` more than {INBOX_READS} times",
                self.run.workflow, self.token
            ));
            self.run.state().ending.get_or_insert(Ending::Broken(error));
        }

        Wait {
            run: self.run,
            token: self.token.clone(),
            kind: Kind::Inbox,
            name: read_name(self.token.as_str(), self.reads),
            number: self.received + 1,
            value: PhantomData,
        }
    }
}

/// The journal name of an inbox's `read`th read.
fn read_name(token: &str, read: u32) -> String {
    format!("{token} #{read}")
}

fn decode_value<T: DeserializeOwned>(run: &Run, token: &str, value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|error| {
        crate::error::fail(format!(
            "the value resumed for the token `{token}` of the workflow `{}` doesn't decode as `{}`: {error}",
            run.workflow,
            std::any::type_name::<T>()
        ))
    })
}

/// Fails a step for good, without another try, such as for a card the bank declined.
///
/// ```no_run
/// # #[derive(Debug, thiserror::Error)] #[error("the card was declined")] struct Declined;
/// # async fn charge() -> Result<String, Declined> { Ok(String::new()) }
/// use laravel::workflow;
///
/// async fn charge_card() -> laravel::Result<String> {
///     charge().await.map_err(workflow::fatal)
/// }
/// ```
pub fn fatal(error: impl Into<Error>) -> Error {
    let error = error.into();
    let status = error.status();

    Error::new(status, Fatal(format!("{error:#}")))
}

/// A step's error that [`fatal`] marked, so the step fails without another try.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
struct Fatal(String);

/// Tries a step again at a time it chooses, in place of its backoff, such as when an API's
/// rate limit says when to come back. `when` is a span from now, such as `30.seconds()`, or a
/// [`Timestamp`]. The try still counts against the step's [`tries`](Step::tries).
///
/// ```no_run
/// # #[derive(Debug, thiserror::Error)] #[error("rate limited")] struct RateLimited { retry_after: u32 }
/// # async fn sync() -> Result<(), RateLimited> { Ok(()) }
/// use laravel::time::ToSpan;
/// use laravel::workflow;
///
/// async fn sync_contacts() -> laravel::Result<()> {
///     sync().await.map_err(|error| {
///         let wait = i64::from(error.retry_after).seconds();
///
///         workflow::retry_after(wait, error)
///     })
/// }
/// ```
pub fn retry_after(when: impl Into<Moment>, error: impl Into<Error>) -> Error {
    let error = error.into();
    let status = error.status();

    Error::new(
        status,
        RetryAfter {
            at: when.into(),
            message: format!("{error:#}"),
        },
    )
}

/// A step's error that [`retry_after`] marked with when to try again.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
struct RetryAfter {
    at: Moment,
    message: String,
}

/// A step failed for good: it was out of tries, or it returned [`fatal`].
///
/// `run.step(..).await` returns it as the error on the advance where the step fails and on every
/// advance after, so a branch on it goes the same way in each replay.
///
/// ```no_run
/// # use laravel::workflow::{Run, StepFailed};
/// # async fn book_hotel() -> laravel::Result<()> { Ok(()) }
/// # async fn example(run: &Run) -> laravel::Result<()> {
/// if let Err(error) = run.step("book hotel", book_hotel()).await
///     && let Some(failed) = error.downcast_ref::<StepFailed>()
/// {
///     tracing::warn!(step = failed.step(), error = failed.error(), "the hotel couldn't be booked");
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the step `{step}` failed: {error}")]
pub struct StepFailed {
    step: String,
    error: String,
}

impl StepFailed {
    fn new(step: &str, error: String) -> Self {
        Self {
            step: step.to_owned(),
            error,
        }
    }

    /// The step's name.
    #[must_use]
    pub fn step(&self) -> &str {
        &self.step
    }

    /// The error of the step's last try.
    #[must_use]
    pub fn error(&self) -> &str {
        &self.error
    }
}

//! Durable workflows: a flow of steps written as one async function, which survives deploys,
//! worker crashes, and sleeps of days in between.
//!
//! A workflow is a [`Queueable`](crate::queue::Queueable) struct with a [`#[workflow]`](macro@workflow)
//! impl. Its `handle` takes a [`&Run`](Run), and every durable operation is a method on the run.
//! Each step runs once, and the framework records its result in a [store](store::Store), so a
//! run that stops for any reason continues from the last recorded step:
//!
//! ```no_run
//! use laravel::queue::Queueable;
//! use laravel::time::ToSpan;
//! use laravel::workflow::{Run, workflow};
//!
//! #[derive(Queueable)]
//! pub struct OnboardUser {
//!     pub user_id: i64,
//! }
//!
//! #[workflow]
//! impl OnboardUser {
//!     async fn handle(self, run: &Run) -> laravel::Result<()> {
//!         run.step("send welcome email", self.send_welcome_email()).await?;
//!
//!         run.sleep(3.days()).await?;
//!
//!         run.step("send tips", self.send_tips()).await
//!     }
//! }
//!
//! impl OnboardUser {
//!     async fn send_welcome_email(&self) -> laravel::Result<()> {
//!         // ...
//!         Ok(())
//!     }
//!
//!     async fn send_tips(&self) -> laravel::Result<()> {
//!         // ...
//!         Ok(())
//!     }
//! }
//!
//! # async fn example() -> laravel::Result<()> {
//! let run_id = OnboardUser { user_id: 42 }.start().await?;
//! # Ok(()) }
//! ```
//!
//! Each advance of a run is a job on the application's queue, so runs need a queue worker. The
//! [workflows guide](https://github.com/laravel/rust-framework/blob/1.x/docs/workflows.md) describes
//! replays, determinism rules, and testing.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;

use crate::Result;
use crate::config::workflow::{StoreConfig, Workflow as WorkflowConfig};
use crate::container::{Container, Services};
use crate::context::Context;

mod advance;
pub(crate) mod commands;
mod drivers;
pub mod events;
mod fake;
mod id;
mod info;
mod registration;
mod run;
mod start;
pub mod store;
mod token;
mod url;

pub(crate) use self::advance::{advance, encode_context, now};
pub(crate) use self::drivers::Factories;
pub use self::drivers::{Drivers, StoreDefinition};
pub(crate) use self::fake::Fakes;
pub use self::fake::{WorkflowFake, fake};
pub use self::id::RunId;
pub use self::info::{RunInfo, StepInfo};
pub use self::registration::Workflow;
#[doc(hidden)]
pub use self::registration::{__Registration, __WorkflowResult};
pub use self::run::{
    CurrentStep, Inbox, Run, Sleep, Step, StepFailed, TimedWait, Wait, current_step, fatal, retry_after,
};
pub use self::start::{PendingStart, Started};
use self::store::ErasedStore;
pub use self::token::Token;
#[doc(hidden)]
pub use self::url::TakesResume;
pub(crate) use self::url::routes;
pub use self::url::{Resume, ResumeUrl, resume_url, webhook_url};

/// Make a [`Queueable`](crate::queue::Queueable) struct a durable workflow, from the `impl`
/// holding its async `handle` method.
///
/// `handle` consumes `self`, takes a [`&Run`](Run), and may take
/// [`Inject<T>`](crate::container::Inject) services and
/// [`Section<T>`](struct@crate::config::Section) config sections, in any order. It returns
/// `laravel::Result<T>`, where `T` is `()` or any type that serializes, and `T` is the run's
/// output. An optional async `failed` method runs once when the run fails for good, with the
/// error as an `&laravel::Error` argument and the same kinds of services as `handle`.
///
/// The attribute adds a `start` method, implements [`Workflow`], and registers the workflow, so a
/// worker can find it by name. Its options are optional:
///
/// | Option | Meaning |
/// | --- | --- |
/// | `name = "users.onboard"` | The name runs are stored under. Defaults to the type's path |
/// | `queue = "workflows"` | The queue the run's jobs join unless its start names another |
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::workflow::{Run, workflow};
/// # pub struct Payments;
/// # impl Payments { async fn charge(&self, id: i64) -> laravel::Result<String> { Ok(String::new()) } }
/// # impl Payments { async fn alert(&self, error: &laravel::Error) {} }
///
/// #[derive(laravel::queue::Queueable)]
/// pub struct Checkout {
///     pub order_id: i64,
/// }
///
/// #[workflow(name = "orders.checkout", queue = "workflows")]
/// impl Checkout {
///     async fn handle(self, run: &Run, payments: Inject<Payments>) -> laravel::Result<String> {
///         run.step("charge card", payments.charge(self.order_id)).await
///     }
///
///     async fn failed(self, error: &laravel::Error, payments: Inject<Payments>) {
///         payments.alert(error).await;
///     }
/// }
/// ```
///
/// ```compile_fail
/// #[derive(laravel::queue::Queueable)]
/// struct NoRun;
/// #[laravel::workflow::workflow]
/// impl NoRun { async fn handle(self, id: i64) -> laravel::Result<()> { Ok(()) } }
/// ```
pub use laravel_rust_macros::workflow;

/// How far a run has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    /// Started, and waiting for its first advance.
    Pending,
    /// A worker is advancing it.
    Running,
    /// Sleeping, waiting for a token, or waiting to try a step again.
    Waiting,
    /// The workflow returned.
    Completed,
    /// The workflow returned an error, or broke a rule the runtime checks.
    Failed,
    /// [`cancel`] stopped it.
    Cancelled,
}

impl Status {
    /// The status's name, as a store may save it: `pending`, `running`, `waiting`, `completed`,
    /// `failed` or `cancelled`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The status with this name, as [`as_str`](Self::as_str) returns it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "waiting" => Some(Self::Waiting),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Whether the run has completed, failed or been cancelled, so nothing advances it again.
    #[must_use]
    pub const fn has_ended(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Gives `value` to the runs that wait for `token`, with [`Run::wait_for`] or an
/// [`Inbox`](Run::inbox_for), and returns whether one took it. The token is a string, or a
/// [`Token<T>`] whose `T` the value must be.
///
/// The store adds the value to the token's list. When no run waits for the token yet, the value
/// stays there for the runs that do, so a webhook that arrives before its run reaches the wait
/// isn't lost, and the resume returns [`Resumed::Kept`]. A wait takes the token's first value,
/// and an inbox reads them all in order. A run that has already taken its value, ended, or been
/// cancelled doesn't wait any more, so a resume for it is kept too, until the run is pruned or
/// `workflow:prune --resumes` deletes it.
///
/// Inside a database transaction, the resume happens when the transaction commits, and not at
/// all if it rolls back.
///
/// ```no_run
/// use laravel::workflow;
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// struct Subscribed { plan: String }
///
/// # async fn example(user_id: i64) -> laravel::Result<()> {
/// let resumed = workflow::resume(format!("users.{user_id}.subscribed"), Subscribed { plan: "pro".into() }).await?;
/// if resumed == workflow::Resumed::Kept {
///     tracing::info!("no run is waiting yet");
/// }
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the value doesn't serialize, or the store or the queue fails.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn resume<T: Serialize>(
    token: impl Into<Token<T>>,
    value: T,
) -> impl std::future::Future<Output = Result<Resumed>> + Send + 'static {
    let context = Context::expect("laravel::workflow::resume()");
    let token = String::from(token.into());
    let value = serde_json::to_string(&value);

    async move {
        let value = value?;
        let manager = Manager::of(context.services());
        let resume = move || async move {
            let store = manager.store()?;
            let resumed = store.resume(&token, value).await?;
            for id in &resumed {
                if let Some(run) = store.find(*id).await? {
                    advance::schedule(*id, &run.workflow, &run.connection, &run.queue, None).await?;
                }
            }

            Ok(if resumed.is_empty() {
                Resumed::Kept
            } else {
                Resumed::Delivered
            })
        };

        #[cfg(feature = "database")]
        if crate::db::callbacks::current().is_some() {
            crate::db::after_commit(move || async move { resume().await.map(drop) }).await?;
            return Ok(Resumed::Pending);
        }

        resume().await
    }
}

/// What [`resume`] did with its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Resumed {
    /// A run waiting for the token took the value, and its next advance is queued.
    Delivered,
    /// No run waits for the token, so the store keeps the value for the first run that does.
    Kept,
    /// The resume waits for the current database transaction to commit.
    Pending,
}

/// Reads a run by its ID, with its steps, or `None` when no run has the ID. The result
/// serializes, so a route may return it for a progress page.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::workflow::{self, RunId, RunInfo};
///
/// pub async fn show(Params(run_id): Params<RunId>) -> laravel::Result<Json<RunInfo>> {
///     let run = workflow::find(run_id).await?.or_abort(404)?;
///
///     Ok(Json(run))
/// }
/// ```
///
/// # Errors
///
/// Fails when the store fails.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn find(id: RunId) -> impl std::future::Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let context = Context::expect("laravel::workflow::find()");

    async move {
        let store = Manager::of(context.services()).store()?;
        let Some(run) = store.find(id).await? else {
            return Ok(None);
        };
        let entries = store.entries(id).await?;

        Ok(Some(RunInfo::new(run, entries)))
    }
}

/// Reads the runs waiting for a value of `token` now, with a wait or an inbox, oldest first. A
/// route may check them before it resumes the token, such as that the signed-in user may decide
/// the expense the run is for. A run that hasn't reached its wait yet isn't among them.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::workflow;
///
/// pub async fn decision(Params(expense_id): Params<i64>) -> laravel::Result<Json<workflow::RunInfo>> {
///     let runs = workflow::waiting_for(format!("expenses.{expense_id}.decision")).await?;
///     let run = runs.into_iter().next().or_abort(404)?;
///
///     Ok(Json(run))
/// }
/// ```
///
/// # Errors
///
/// Fails when the store fails.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn waiting_for(token: impl AsRef<str>) -> impl std::future::Future<Output = Result<Vec<RunInfo>>> + Send + 'static {
    let context = Context::expect("laravel::workflow::waiting_for()");
    let token = token.as_ref().to_owned();

    async move {
        let store = Manager::of(context.services()).store()?;
        let mut runs = Vec::new();
        for id in store.waiting(&token).await? {
            if let Some(run) = store.find(id).await? {
                runs.push(RunInfo::new(run, store.entries(id).await?));
            }
        }

        Ok(runs)
    }
}

/// Cancels a run, so nothing advances it again, and dispatches
/// [`RunCancelled`](events::RunCancelled). A step that's running finishes, and nothing starts
/// after it. Awaiting returns `false` when the run has already completed, failed or been
/// cancelled, or doesn't exist. Give the cancel a [`reason`](PendingCancel::reason) to show in
/// `workflow:show` and on the event:
///
/// ```no_run
/// # async fn example(run_id: laravel::workflow::RunId) -> laravel::Result<()> {
/// laravel::workflow::cancel(run_id).reason("the customer closed their account").await?;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn cancel(id: RunId) -> PendingCancel {
    PendingCancel {
        context: Context::expect("laravel::workflow::cancel()"),
        id,
        reason: None,
    }
}

/// A cancel from [`cancel`]. Await it to cancel the run.
///
/// # Errors
///
/// Awaiting fails when the store fails.
#[derive(Debug)]
#[must_use = "a run is cancelled only when its cancel is awaited"]
pub struct PendingCancel {
    context: Context,
    id: RunId,
    reason: Option<String>,
}

impl PendingCancel {
    /// Why the run is cancelled. [`RunInfo::error`] and `workflow:show` show it.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl std::future::IntoFuture for PendingCancel {
    type Output = Result<bool>;
    type IntoFuture = futures_util::future::BoxFuture<'static, Result<bool>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { advance::cancel(&self.context, self.id, self.reason).await })
    }
}

/// The application's workflow store: the default store of `config.workflow`, created when a run
/// first needs it.
pub(crate) struct Manager {
    name: String,
    config: StoreConfig,
    drivers: Factories,
    services: Container,
    store: Mutex<Option<Arc<dyn ErasedStore>>>,
}

impl Manager {
    pub(crate) fn new(config: &WorkflowConfig, drivers: Factories, services: Container) -> Self {
        Self {
            name: config.default.clone(),
            config: config
                .stores
                .get(&config.default)
                .cloned()
                .expect("startup checks that the default workflow store is defined"),
            drivers,
            services,
            store: Mutex::default(),
        }
    }

    pub(crate) fn of(services: &Services) -> Arc<Self> {
        services
            .built()
            .expect("the application registers its workflow manager as an instance")
    }

    /// The default store. The first call creates it, and later calls share it.
    pub(crate) fn store(&self) -> Result<Arc<dyn ErasedStore>> {
        if let Some(store) = &*self.store.lock().unwrap_or_else(PoisonError::into_inner) {
            return Ok(Arc::clone(store));
        }

        let created = self.create()?;
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);

        Ok(Arc::clone(store.get_or_insert(created)))
    }

    fn create(&self) -> Result<Arc<dyn ErasedStore>> {
        let (name, config) = (&self.name, &self.config);
        if let Some(factory) = self.drivers.0.get(&config.driver().to_ascii_lowercase()) {
            return Ok(Arc::new(store::lazy::LazyStore::new(
                format!("workflow store `{name}`"),
                StoreDefinition::new(name, config.clone()),
                Arc::clone(factory),
                self.services.clone(),
            )));
        }

        match config {
            StoreConfig::Memory => Ok(Arc::new(store::memory::MemoryStore::default())),
            #[cfg(feature = "database")]
            StoreConfig::Database(store) => {
                let database = self
                    .services
                    .built::<crate::db::DatabaseManager>()
                    .ok_or_else(|| crate::error::fail("the database workflow store needs the database manager"))?;

                Ok(Arc::new(store::database::DatabaseStore::new(database, store)?))
            }
            #[cfg(not(feature = "database"))]
            StoreConfig::Database(_) => Err(crate::error::fail(
                "the database workflow store needs a database driver feature: `database-sqlite`, \
                 `database-postgres` or `database-mysql`; set `WORKFLOW_STORE=memory` to keep runs in memory",
            )),
            StoreConfig::Custom(store) => Err(crate::error::fail(format!(
                "workflow store `{name}` uses driver `{}`, which isn't registered",
                store.driver
            ))),
            _ => unreachable!("every workflow store the configuration defines is handled above"),
        }
    }
}

impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manager")
            .field("store", &self.name)
            .finish_non_exhaustive()
    }
}

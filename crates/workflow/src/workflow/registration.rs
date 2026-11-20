use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock};

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{PendingStart, Run};
use crate::queue::Queueable;
use crate::{Error, Result};

/// A [`Queueable`] struct with a `handle` that takes a [`&Run`](Run): a durable workflow.
///
/// Implement it with [`#[workflow]`](macro@super::workflow) on the struct's `impl`, which names the
/// workflow, resolves the handler's services and registers it. The struct's fields are the run's
/// input, which the store keeps from the start of the run until it ends.
pub trait Workflow: Queueable {
    /// The name runs are stored under and found by. It defaults to the type's path, so moving or
    /// renaming the type orphans runs in flight, unless `#[workflow(name = "..")]` keeps it.
    /// Names must be unique: an application with two workflows of the same name doesn't start.
    const NAME: &'static str;

    /// What `handle` returns, which the store keeps as the run's output.
    type Output: Serialize + DeserializeOwned + Send + 'static;

    /// The queue the run's jobs join unless its start names another. Defaults to the connection's.
    #[must_use]
    fn queue() -> Option<&'static str> {
        None
    }

    /// Run the workflow from the top. Each advance of the run calls it again, and the run returns
    /// what it recorded for the steps it already passed.
    fn handle(self, run: &Run) -> impl Future<Output = Result<Self::Output>> + Send;

    /// Clean up once the run has failed for good. It receives a copy restored from the run's
    /// input.
    fn failed(self, error: &Error) -> impl Future<Output = Result<()>> + Send {
        let _ = error;
        async { Ok(()) }
    }

    /// Start a run of this workflow. Await the returned start to save the run and queue its first
    /// advance.
    #[track_caller]
    fn start(self) -> PendingStart<Self> {
        PendingStart::new(self)
    }
}

/// The return types a workflow's `handle` supports: `()` and `laravel::Result<T>`, where `T`
/// serializes.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a workflow's return type",
    label = "return `laravel::Result<T>`, where `T` serializes",
    note = "the run keeps what `handle` returns as its output, so `T` must be `Serialize` and `Deserialize`"
)]
pub trait __WorkflowResult {
    /// The run's output.
    type Output: Serialize + DeserializeOwned + Send + 'static;

    /// Normalize the method's result.
    fn into_result(self) -> Result<Self::Output>;
}

impl __WorkflowResult for () {
    type Output = ();

    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl<T: Serialize + DeserializeOwned + Send + 'static> __WorkflowResult for Result<T> {
    type Output = T;

    fn into_result(self) -> Result<T> {
        self
    }
}

/// Restore a workflow from its input, then return the future that runs `handle` and encodes its
/// output.
type Advance = fn(Value, Arc<Run>) -> BoxFuture<'static, Result<BoxFuture<'static, Result<String>>>>;
type Failed = for<'a> fn(Value, &'a Error) -> BoxFuture<'a, Result<()>>;

/// A workflow type the queue can advance by name, registered by [`#[workflow]`](macro@super::workflow).
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    name: &'static str,
    type_name: fn() -> &'static str,
    advance: Advance,
    failed: Failed,
}

impl __Registration {
    #[must_use]
    pub const fn new<W: Workflow>() -> Self {
        Self {
            name: W::NAME,
            type_name: std::any::type_name::<W>,
            advance: advance::<W>,
            failed: failed::<W>,
        }
    }

    pub(super) fn find(name: &str) -> Result<&'static Self> {
        registry().get(name).copied().ok_or_else(|| {
            crate::error::fail(format!(
                "no workflow named `{name}` is registered: was it renamed, or removed, after the run started?"
            ))
        })
    }

    pub(super) const fn name(&self) -> &'static str {
        self.name
    }

    #[doc(hidden)]
    pub fn advance(
        &self,
        input: Value,
        run: Arc<Run>,
    ) -> BoxFuture<'static, Result<BoxFuture<'static, Result<String>>>> {
        (self.advance)(input, run)
    }

    pub(super) fn failed<'a>(&self, input: Value, error: &'a Error) -> BoxFuture<'a, Result<()>> {
        (self.failed)(input, error)
    }
}

inventory::collect!(__Registration);

fn advance<W: Workflow>(input: Value, run: Arc<Run>) -> BoxFuture<'static, Result<BoxFuture<'static, Result<String>>>> {
    Box::pin(async move {
        let workflow = restore::<W>(input).await?;

        Ok(Box::pin(async move {
            let output = workflow.handle(&run).await?;

            Ok(serde_json::to_string(&output)?)
        }) as BoxFuture<'static, Result<String>>)
    })
}

fn failed<'a, W: Workflow>(input: Value, error: &'a Error) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move { restore::<W>(input).await?.failed(error).await })
}

async fn restore<W: Workflow>(input: Value) -> Result<W> {
    W::__restore(input)
        .await
        .map_err(|error| crate::queue::restore_error("workflow", W::NAME, error))
}

fn registry() -> &'static HashMap<&'static str, &'static __Registration> {
    static REGISTRY: LazyLock<HashMap<&'static str, &'static __Registration>> = LazyLock::new(|| {
        inventory::iter::<__Registration>
            .into_iter()
            .map(|registration| (registration.name, registration))
            .collect()
    });

    &REGISTRY
}

pub(super) fn check_names() -> Result<(), String> {
    crate::queue::duplicate_names(
        "workflows",
        "#[workflow(name = \"..\")]",
        inventory::iter::<__Registration>
            .into_iter()
            .map(|registration| (registration.name, (registration.type_name)())),
    )
}

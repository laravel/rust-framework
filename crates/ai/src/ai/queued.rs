//! Queued prompts: prompts that a queue worker runs later, with callbacks for their outcome.

use std::fmt;
use std::future::IntoFuture;

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use super::agent::{Agent, PendingPrompt, PromptSettings, Response};
use super::message::{AttachmentSource, ContentPart};
use crate::context::{Context, Internals as _};
use crate::queue::__queueable::{__undecodable, ModelRows};
use crate::queue::{Attempt, ChainCatch, EncodedCallback, Job, JobOptions, PendingChain, Point, Queueable, ThenWith};
use crate::time::Moment;
use crate::{Error, Result};

/// An agent whose prompts can run on the queue, implemented by the `queued` option of
/// [`#[ai::agent]`](macro@super::agent).
///
/// The queue stores the agent with its prompt, so the agent also derives
/// [`Queueable`](derive@crate::queue::Queueable).
#[diagnostic::on_unimplemented(
    message = "prompts to `{Self}` can't be queued",
    label = "this agent isn't queued",
    note = "add `queued` to its `#[ai::agent(..)]` attribute, and `#[derive(laravel::queue::Queueable)]` to the agent"
)]
pub trait QueuedAgent: Agent + Queueable {
    /// The name the queue stores the agent's prompts under. Defaults to the agent's path.
    const NAME: &'static str;

    /// The job's queue, retries, and timeout, from `queued(..)`.
    fn options() -> JobOptions;
}

impl<A: Agent> PendingPrompt<A> {
    /// Run this prompt on the queue, and handle its response or error in callbacks.
    ///
    /// ```no_run
    /// use laravel::ai::{self, Agent, Response};
    /// use laravel::queue::{Queueable, callback};
    ///
    /// #[derive(Queueable)]
    /// #[ai::agent(instructions = "Describe images for screen readers.", queued(tries = 3))]
    /// pub struct AltTextWriter;
    ///
    /// #[callback]
    /// async fn save_alt_text(asset_id: i64, response: &Response<String>) {
    ///     println!("{asset_id}: {}", response.output);
    /// }
    ///
    /// #[callback]
    /// async fn report_failure(asset_id: i64, error: &laravel::Error) {
    ///     println!("{asset_id}: {error}");
    /// }
    ///
    /// # async fn example(asset_id: i64) -> laravel::Result<()> {
    /// AltTextWriter
    ///     .prompt("Describe this image.")
    ///     .queue()
    ///     .then(save_alt_text(asset_id))
    ///     .catch(report_failure(asset_id))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The job stores the agent, the prompt, and the options set on this call. Awaiting reads
    /// uploaded attachments into the job, because their temporary files don't outlive the request.
    /// Other attachments are read when the prompt runs.
    ///
    /// # Errors
    ///
    /// Awaiting fails in the same cases as [`queue::dispatch`](crate::queue::dispatch). It also
    /// fails when this call sets something a job can't store: tools, stop conditions, middleware,
    /// steering, hooks, or a provider configured at runtime. Define those on the agent instead.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn queue(self) -> PendingQueuedPrompt<A>
    where
        A: QueuedAgent,
    {
        PendingQueuedPrompt {
            prompt: self,
            then: Ok(Vec::new()),
            chain: crate::queue::chain(Vec::<QueuedPrompt<A>>::new()),
        }
    }
}

/// A prompt on its way to the queue, returned by [`PendingPrompt::queue`].
///
/// Await it to dispatch the prompt's job. Inside a database transaction, the job waits for the
/// transaction to commit.
#[must_use = "a prompt is queued only when awaited"]
pub struct PendingQueuedPrompt<A: QueuedAgent> {
    prompt: PendingPrompt<A>,
    then: Result<Vec<EncodedCallback>>,
    chain: PendingChain,
}

impl<A: QueuedAgent> fmt::Debug for PendingQueuedPrompt<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingQueuedPrompt")
            .field("prompt", &self.prompt)
            .field("then", &self.then)
            .field("chain", &self.chain)
            .finish()
    }
}

impl<A: QueuedAgent> PendingQueuedPrompt<A> {
    /// Call `callback`'s `then` method with the [`Response`] once the prompt finishes.
    ///
    /// The worker reports an error from the callback, and doesn't run the prompt again. Each call
    /// adds another callback.
    pub fn then(mut self, callback: impl ThenWith<Value = Response<A::Output>>) -> Self {
        self.then = self.then.and_then(|mut then| {
            then.push(EncodedCallback::new(callback)?);
            Ok(then)
        });
        self
    }

    /// Call `callback`'s `catch` method with the error if the prompt fails and has no tries left.
    ///
    /// Each call adds another callback.
    pub fn catch(mut self, callback: impl ChainCatch) -> Self {
        self.chain = self.chain.catch(callback);
        self
    }

    /// Push the job to this connection rather than the default one.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.chain = self.chain.on_connection(connection);
        self
    }

    /// Push the job to this queue, rather than the queue that the agent or connection chooses.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.chain = self.chain.on_queue(queue);
        self
    }

    /// Delay the prompt by a span such as `10.minutes()`, or until a point in time.
    pub fn delay(mut self, delay: impl Into<Moment>) -> Self {
        self.chain = self.chain.delay(delay);
        self
    }
}

impl<A: QueuedAgent> IntoFuture for PendingQueuedPrompt<A> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let job = QueuedPrompt::new(self.prompt, self.then?).await?;

            self.chain.then(job).await.map(drop)
        })
    }
}

/// The job that runs a queued prompt, which [`queue::fake`](crate::queue::fake) assertions name.
///
/// ```no_run
/// # use laravel::ai;
/// # #[derive(laravel::queue::Queueable)]
/// # #[ai::agent(instructions = "Describe images.", queued)]
/// # pub struct AltTextWriter { pub asset_id: i64 }
/// use laravel::ai::QueuedPrompt;
///
/// # fn example() {
/// let queue = laravel::queue::fake();
/// // ...
/// queue.assert_pushed_where::<QueuedPrompt<AltTextWriter>>(|job| {
///     job.agent().asset_id == 42 && job.text().contains("image")
/// });
/// # }
/// ```
pub struct QueuedPrompt<A: QueuedAgent> {
    agent: A,
    settings: PromptSettings,
    then: Vec<EncodedCallback>,
}

impl<A: QueuedAgent> QueuedPrompt<A> {
    async fn new(prompt: PendingPrompt<A>, then: Vec<EncodedCallback>) -> Result<Self> {
        let PendingPrompt {
            agent,
            mut settings,
            override_tools,
            extra_tools,
            stop_conditions,
            prepare_step,
            middleware,
            repair_tool_call,
            steering,
            hooks,
        } = prompt;
        if override_tools.is_some()
            || !extra_tools.is_empty()
            || !stop_conditions.is_empty()
            || prepare_step.is_some()
            || !middleware.is_empty()
            || repair_tool_call.is_some()
            || steering.is_some()
            || !hooks.is_empty()
        {
            return Err(Error::msg(format!(
                "a queued prompt can't store the tools, stop conditions, middleware, steering, or hooks set on its \
                 call: define them on the agent `{}`",
                agent.name()
            )));
        }
        settings.read_uploads().await?;

        Ok(Self { agent, settings, then })
    }

    /// The agent the prompt is for.
    pub const fn agent(&self) -> &A {
        &self.agent
    }

    /// The user prompt text.
    pub fn text(&self) -> &str {
        self.settings.prompt_text.as_deref().unwrap_or_default()
    }
}

impl<A: QueuedAgent> fmt::Debug for QueuedPrompt<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueuedPrompt")
            .field("agent", &self.agent.name())
            .field("text", &self.text())
            .finish_non_exhaustive()
    }
}

impl PromptSettings {
    /// Read uploaded files into the prompt, because a worker can't open their temporary files.
    async fn read_uploads(&mut self) -> Result<()> {
        let from_messages = self.ad_hoc_messages.iter_mut().flat_map(|message| &mut message.content);
        let attachments = from_messages.filter_map(|part| match part {
            ContentPart::Attachment(attachment) => Some(attachment),
            _ => None,
        });
        for attachment in self.attachments.iter_mut().chain(attachments) {
            if matches!(attachment.source, AttachmentSource::Upload { .. }) {
                attachment.resolve().await?;
            }
        }

        Ok(())
    }
}

#[derive(Deserialize)]
struct Stored {
    agent: Value,
    settings: PromptSettings,
    then: Vec<EncodedCallback>,
}

impl<A: QueuedAgent> Queueable for QueuedPrompt<A> {
    fn __store(&self, rows: &mut ModelRows) -> Result<Value> {
        let agent = self.agent.__store(rows)?;
        let settings = serde_json::to_value(&self.settings).map_err(__undecodable)?;

        Ok(json!({ "agent": agent, "settings": settings, "then": self.then }))
    }

    fn __assemble(stored: Value, rows: &ModelRows) -> Result<Self> {
        let Stored { agent, settings, then } = serde_json::from_value(stored).map_err(__undecodable)?;
        let agent = A::__assemble(agent, rows)?;

        Ok(Self { agent, settings, then })
    }

    async fn __restore(stored: Value) -> Result<Self> {
        let Stored { agent, settings, then } = serde_json::from_value(stored).map_err(__undecodable)?;
        let agent = A::__restore(agent).await?;

        Ok(Self { agent, settings, then })
    }
}

impl<A: QueuedAgent> Job for QueuedPrompt<A> {
    const NAME: &'static str = <A as QueuedAgent>::NAME;

    fn options() -> JobOptions {
        <A as QueuedAgent>::options()
    }

    async fn handle(self, _: &Attempt) -> Result<()> {
        let mut prompt = PendingPrompt::new(self.agent);
        prompt.settings = self.settings;
        let response = prompt.await?;

        let context = Context::expect("a queued prompt");
        for callback in &self.then {
            callback.call(Point::Value(&response), &context).await;
        }

        Ok(())
    }
}

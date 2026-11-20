# Workflows

- [Introduction](#introduction)
    - [How a run advances](#how-a-run-advances)
- [Setup](#setup)
    - [The workflow tables](#the-workflow-tables)
    - [Choosing a store](#choosing-a-store)
- [Defining workflows](#defining-workflows)
- [Starting runs](#starting-runs)
    - [Starting a run once](#starting-a-run-once)
    - [Attributes](#attributes)
    - [Deleting a run's data](#deleting-a-runs-data)
- [Steps](#steps)
    - [Retries and timeouts](#retries-and-timeouts)
    - [When a step fails for good](#when-a-step-fails-for-good)
    - [Parallel steps](#parallel-steps)
- [Sleeping](#sleeping)
- [Waiting and resuming](#waiting-and-resuming)
    - [Typed tokens](#typed-tokens)
    - [Resume URLs](#resume-urls)
    - [Inboxes](#inboxes)
- [Rules for `handle`](#rules-for-handle)
    - [Changing a workflow with runs in flight](#changing-a-workflow-with-runs-in-flight)
- [Inspecting and cancelling runs](#inspecting-and-cancelling-runs)
    - [Commands](#commands)
    - [Events](#events)
- [Writing a store](#writing-a-store)
- [Testing](#testing)
    - [Running a workflow in a test](#running-a-workflow-in-a-test)
    - [Faking starts](#faking-starts)

<a name="introduction"></a>
## Introduction

Some work in your application takes days, not seconds. Onboarding a user might mean sending a welcome email, waiting three days, sending tips to a user who hasn't created a project, then waiting for a subscription until the trial ends. Written with [queues](queues.md) alone, that flow becomes several jobs that dispatch each other with delays, a status column that records how far each user got, and a scheduled command that finds the users who are stuck.

A workflow is that flow written as one async function. Each step runs once, and Laravel records its result. The function may sleep for days or wait for something outside your application, such as a payment webhook, and it continues after deploys and worker crashes in between:

```rust
// src/workflows/onboard_user.rs
use laravel::queue::Queueable;
use laravel::time::ToSpan;
use laravel::workflow::{Run, workflow};

#[derive(Queueable)]
pub struct OnboardUser {
    pub user_id: i64,
}

#[workflow]
impl OnboardUser {
    async fn handle(self, run: &Run) -> laravel::Result<String> {
        run.step("send welcome email", self.send_welcome_email()).await?;

        run.sleep(3.days()).await?;

        if run.step("count projects", self.count_projects()).await? == 0 {
            run.step("send tips", self.send_tips()).await?;
        }

        let subscribed = run
            .wait_for::<Subscribed>(format!("users.{}.subscribed", self.user_id))
            .timeout(11.days())
            .await?;

        match subscribed {
            Some(subscribed) => Ok(subscribed.plan),
            None => {
                run.step("end trial", self.end_trial()).await?;

                Ok("free".into())
            }
        }
    }
}
```

Branches are `if` and `match`, loops are `for`, and undoing work is an `Err` arm. Every durable operation is a method on the `&Run` that `handle` receives, so you can see at the call site what Laravel records.

<a name="how-a-run-advances"></a>
### How a run advances

A workflow runs on your queue workers, with your queue connections, so there's nothing new to deploy. Each advance of a run is a queued job. The worker calls `handle` from the top, and each step that the run already recorded returns its recorded result at once, without running its work again. The first step that isn't recorded runs, and its result is recorded.

When the run reaches a sleep, a wait, or a step that must wait before its retry, the run suspends. The worker ends the job and queues the next advance with the delay the run needs. No worker holds the run while it sleeps, so a run that sleeps for two weeks costs nothing in between.

<a name="setup"></a>
## Setup

Workflows need a [queue worker](queues.md#running-the-worker) on a connection that delays jobs, such as `database`, `redis`, or `sqs`. They also need the `database` Cargo feature for the default store.

<a name="the-workflow-tables"></a>
### The workflow tables

The `database` store keeps runs in five tables on your default database connection, which the skeleton doesn't create. Create them in a [migration](migrations.md) before you start a run:

```rust
// database/migrations/2026_01_01_000000_create_workflow_tables.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workflow_runs", |table| {
            table.string("id").length(36).primary();
            table.string("workflow");
            table.long_text("input");
            table.long_text("context");
            table.string("connection");
            table.string("queue");
            table.string("status").length(16);
            table.long_text("output").nullable();
            table.text("error").nullable();
            table.big_integer("wake_at").nullable();
            table.big_integer("leased_until").nullable();
            table.big_integer("created_at");
            table.big_integer("finished_at").nullable();
            table.string("unique_key").nullable().unique();
            table.boolean("purge_data").default(false);

            table.index(["workflow", "id"]);
            table.index(["status", "wake_at"]);
            table.index("finished_at");
        })
        .await?;

    tx.schema()
        .create("workflow_steps", |table| {
            table.id();
            table.string("run_id").length(36);
            table.string("kind").length(8);
            table.string("name");
            table.string("status").length(16);
            table.integer("tries");
            table.long_text("output").nullable();
            table.text("error").nullable();
            table.big_integer("wake_at").nullable();
            table.big_integer("started_at");
            table.big_integer("finished_at").nullable();

            table.unique(["run_id", "kind", "name"]);
        })
        .await?;

    tx.schema()
        .create("workflow_waits", |table| {
            table.string("token");
            table.string("run_id").length(36);
            table.integer("number").nullable();
            table.big_integer("resumed_at").nullable();

            table.primary(["token", "run_id"]);
            table.index("run_id");
        })
        .await?;

    tx.schema()
        .create("workflow_resumes", |table| {
            table.string("token");
            table.big_integer("number");
            table.long_text("value");
            table.big_integer("created_at");

            table.primary(["token", "number"]);
        })
        .await?;

    tx.schema()
        .create("workflow_attributes", |table| {
            table.string("run_id").length(36);
            table.string("name");
            table.string("value");

            table.primary(["run_id", "name"]);
            table.index(["name", "value"]);
        })
        .await
}
```

To keep the tables on another connection, set `DB_WORKFLOW_CONNECTION`.

<a name="choosing-a-store"></a>
### Choosing a store

`WORKFLOW_STORE` names the store that keeps every run. It's `database` by default, and `memory` in tests, so a workflow test needs no tables. The `memory` store loses its runs when the process exits, so don't use it in production.

You may define other stores in `src/config/workflow.rs`, such as a database store on another connection, or a store from a package:

```rust
// src/config/workflow.rs
use laravel::config::workflow::{DatabaseStore, Workflow};
use laravel::config::{self, Env};

#[config::section]
fn workflow(env: &Env) -> Workflow {
    let mut workflow = Workflow::from_env(env);

    workflow.add_store("database", DatabaseStore::new().connection("workflows"));

    workflow
}
```

<a name="defining-workflows"></a>
## Defining workflows

A workflow is a struct that derives `Queueable`, as a [job](queues.md#creating-jobs) does, with a `#[workflow]` impl. Keep each workflow in its own file in `src/workflows/`.

The struct's fields are the run's input. Laravel stores them when the run starts, and gives `handle` a fresh copy on each advance. A model field is stored as its key and read again on each advance, as it is for a job, so it holds the row as it is now, not as it was when the run started. Branch on a model's columns only inside a step, whose result the run records, and carry IDs rather than models when the row may change while the run sleeps.

`handle` takes `self` and a `&Run`, and may take `Inject<T>` services and `Section<T>` config sections, in any order. It returns `laravel::Result<T>`, where `T` is the run's output: `()` or any type that serializes.

`#[workflow]` takes two options:

| Option | Meaning |
| --- | --- |
| `name = "users.onboard"` | The name runs are stored under. Defaults to the type's path |
| `queue = "workflows"` | The queue the run's jobs join unless its start names another |

Runs in flight find their workflow by name, so moving or renaming a struct without a `name` orphans them. Give a workflow a name before it has runs in production.

A workflow may also have a `failed` method, which runs once when the run fails for good, with the error and the same kinds of services as `handle`. It returns `()` or `laravel::Result<()>`, and Laravel reports an error it returns. `failed` receives the workflow restored from its input, so it doesn't run when a model field's row is gone. Listen for [`RunFailed`](#events) to handle every failure:

```rust
use laravel::container::Inject;
use laravel::workflow::{Run, workflow};

#[workflow(name = "orders.checkout")]
impl Checkout {
    async fn handle(self, run: &Run, payments: Inject<Payments>) -> laravel::Result<()> {
        run.step("charge card", payments.charge(self.order_id)).await?;

        Ok(())
    }

    async fn failed(self, error: &laravel::Error, slack: Inject<Slack>) {
        slack.alert(format!("checkout {} failed: {error}", self.order_id)).await;
    }
}
```

<a name="starting-runs"></a>
## Starting runs

`#[workflow]` adds a `start` method, which is to a workflow what `dispatch` is to a job. Awaiting it saves the run, queues its first advance, and returns the run's `RunId`:

```rust
use laravel::prelude::*;

use crate::workflows::OnboardUser;

pub async fn store(user: User) -> laravel::Result<Redirect> {
    OnboardUser { user_id: user.id }.start().await?;

    Ok(Redirect::to("/dashboard"))
}
```

You may send the run's jobs to another connection or queue, or start it later. The run keeps its connection and queue for its whole life:

```rust
use laravel::time::ToSpan;

let run_id = OnboardUser { user_id: user.id }
    .start()
    .on_connection("redis")
    .on_queue("workflows")
    .delay(1.hours())
    .await?;
```

A start inside `db::transaction` waits for the commit, and doesn't happen if the transaction rolls back, as a [dispatch](queues.md#database-transactions) does. The run keeps the [context values](context.md) of the code that started it, such as a tenant, and every advance runs with them.

<a name="starting-a-run-once"></a>
### Starting a run once

A manager double-clicks "Submit", or a payment provider sends the same webhook twice. Each `start` makes a run, so two approval flows would email the manager twice. Give the start a key with `unique`, and a second start finds the run that holds the key instead of making another:

```rust
use laravel::workflow::Started;

pub async fn submit(Params(expense_id): Params<i64>) -> laravel::Result<Redirect> {
    let started = ApproveExpense { expense_id }
        .start()
        .unique(format!("expenses.{expense_id}"))
        .await?;

    if let Started::Existing(run_id) = started {
        tracing::info!(%run_id, "the expense is already waiting for approval");
    }

    Ok(Redirect::to("/expenses"))
}
```

A unique start returns `Started::New(run_id)` or `Started::Existing(run_id)`, and `started.id()` returns the ID either way. A run holds its key until it completes, fails, or is cancelled, so submitting the expense again after a rejection starts a new run. Inside `db::transaction`, the start returns `Started::Pending`, and checks the key when the transaction commits.

<a name="attributes"></a>
### Attributes

Attributes are labels on a run, such as its tenant or the phase it has reached. `workflow:list --attribute` filters by them, and `workflow:show` and `RunInfo::attributes()` show them. Set them when you start the run:

```rust
let run_id = OnboardUser { user_id: user.id }
    .start()
    .attribute("tenant", "acme")
    .attribute("plan", "pro")
    .await?;
```

A workflow may change its attributes as it goes, so you can see where a long run is without reading its steps. The last value set for a name wins:

```rust
run.step("charge card", self.charge_card()).await?;
run.set_attribute("phase", "shipping");
```

The run saves its attributes when the advance ends, as it sleeps, waits, completes, or fails. A replay sets them again in the same order and ends with the same values, so it writes nothing.

Attributes are strings. Keep them short and non-secret, since they stay with the run for as long as the run is kept.

<a name="deleting-a-runs-data"></a>
### Deleting a run's data

A run keeps its input, its steps' outputs, and its output until `workflow:prune` deletes it. For a workflow that handles data you mustn't keep, such as bank details, `purge_when_finished` deletes that data the moment the run completes, fails, or is cancelled:

```rust
let run_id = VerifyBankAccount { account_id }.start().purge_when_finished().await?;
```

The run keeps its ID, status, attributes, and its steps' names and times, so `workflow:list` and `workflow:show` still show it, with its input as `<data deleted>`. `RunInfo::purged()` returns `true`, and `output()` returns `None`, so a run whose result you need must save the result itself in a step. A purged run that failed can't be retried.

<a name="steps"></a>
## Steps

`run.step(name, work)` runs `work` once and records its result under `name`. The work is any future that returns a `laravel::Result<T>`, where `T` serializes. Most steps are async methods on the workflow, and a step may also be an async block that borrows locals:

```rust
let receipt = run.step("charge card", self.charge_card()).await?;

let total = run
    .step("total the order", async {
        let order = Order::find_or_fail(self.order_id).await?;

        order.total().await
    })
    .await?;
```

Pass the work without `.await`. The run awaits it only when it hasn't recorded the step, and otherwise returns the recorded value.

A step's name is how the next advance finds its result, how `workflow:show` lists it, and how a test replaces it. Each name may appear once in a run, so give the steps in a loop a name each:

```rust
for day in [1, 3, 7] {
    run.sleep(day.days()).await?;
    run.step(format!("send reminder {day}"), self.send_reminder(day)).await?;
}
```

<a name="retries-and-timeouts"></a>
### Retries and timeouts

A step that fails runs again, up to three tries, after a backoff of 10 seconds and then a minute. A step that panics counts as a failed try. You may change a step's tries, backoff, and timeout:

```rust
let receipt = run
    .step("charge card", self.charge_card())
    .tries(5)
    .backoff([10.seconds(), 1.minutes(), 10.minutes()])
    .timeout(30.seconds())
    .await?;
```

The run suspends during the backoff, so no worker waits for the retry. The last delay repeats once the list runs out.

Some failures say when to come back, such as an API's rate limit with a `Retry-After` header. Return `workflow::retry_after(when, error)` to try the step again then, instead of after its backoff. `when` is a span, such as `30.seconds()`, or a time. The try still counts against the step's tries:

```rust
use laravel::http::client;
use laravel::prelude::*;
use laravel::workflow;

#[derive(Debug, thiserror::Error)]
#[error("the CRM is busy")]
struct CrmBusy;

async fn sync_contacts(&self) -> laravel::Result<()> {
    let response = client::post("https://crm.example.com/contacts/sync").await?;

    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        let seconds: i64 = response
            .header("retry-after")
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or(60);

        return Err(workflow::retry_after(seconds.seconds(), CrmBusy));
    }

    Ok(())
}
```

A worker that crashes after a step did its work but before the run recorded it runs the step again, so make steps safe to run twice. Inside a step's work, `workflow::current_step()` returns the step, and its `key()` is the same on every try: the run's ID and the step's name. Send it as the idempotency key of a payment API, or any API that accepts one, and the provider ignores the second charge:

```rust
async fn charge_card(&self) -> laravel::Result<()> {
    let step = workflow::current_step();

    client::post("https://payments.example.com/charges")
        .header("Idempotency-Key", step.key())
        .json(json!({ "order_id": self.order_id }))
        .await?;

    Ok(())
}
```

`step.attempt()` returns which try is running, counting from 1, such as for a last try that does something different.

<a name="when-a-step-fails-for-good"></a>
### When a step fails for good

To fail a step without another try, such as for a card the bank declined, return `workflow::fatal(error)`:

```rust
use laravel::workflow;

async fn charge_card(&self) -> laravel::Result<Receipt> {
    self.gateway.charge(self.order_id).await.map_err(workflow::fatal)
}
```

A step that is out of tries, or returned `fatal`, makes `run.step(..).await` return an error holding a `workflow::StepFailed`, with the step's name and its last error. With `?`, the run fails. The step returns the same error on every later advance, so a branch on it goes the same way each time.

That's how you undo work. A workflow that books a trip cancels the flight when the hotel fails:

```rust
let flight = run.step("book flight", self.book_flight()).await?;

if let Err(error) = run.step("book hotel", self.book_hotel()).await {
    run.step("cancel flight", self.cancel_flight(&flight)).await?;

    return Err(error);
}
```

"cancel flight" is a step, so it's retried and recorded like any other.

<a name="parallel-steps"></a>
### Parallel steps

`task::try_join!` runs steps at the same time and returns the first error:

```rust
use laravel::task;

let (projects, teammates) = task::try_join!(
    run.step("count projects", self.count_projects()),
    run.step("count teammates", self.count_teammates()),
)?;
```

The steps run concurrently inside one worker. To spread work over workers, dispatch jobs from a step.

<a name="sleeping"></a>
## Sleeping

`run.sleep(3.days())` suspends the run for a span, and `run.sleep_until(time)` until a `Timestamp` or `ZonedDateTime`. Sleeps are numbered in the order the run reaches them, so a sleep needs no name in sequential code, though `workflow:show` lists an unnamed one as `sleep 1`. You may name any sleep, as in `run.sleep(3.days()).named("trial grace period")`. A sleep that overlaps another operation, as inside `task::try_join!`, must be named, and a run with an unnamed one fails with an error that says so:

```rust
task::try_join!(
    run.sleep(1.hours()).named("cooling off"),
    run.step("notify the team", self.notify_team()),
)?;
```

Sleeps are delayed jobs, so they work on every connection that delays jobs. An SQS FIFO queue can't delay a job, so a run on one can't sleep. The `sync` connection runs jobs as they're dispatched and can't delay them either, so a run on `sync` stops at its first sleep until a test or `workflow:recover` advances it.

<a name="waiting-and-resuming"></a>
## Waiting and resuming

`run.wait_for::<T>(token)` suspends the run until something in your application calls `workflow::resume(token, value)`, and returns the value. This workflow waits for a manager's decision:

```rust
use laravel::workflow::{Run, workflow};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub enum Decision {
    Approved,
    Rejected { reason: String },
}

#[workflow]
impl ApproveExpense {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        run.step("ask the manager", self.ask_manager()).await?;

        let decision = run
            .wait_for::<Decision>(format!("expenses.{}.decision", self.expense_id))
            .await?;

        match decision {
            Decision::Approved => run.step("pay out", self.pay_out()).await,
            Decision::Rejected { reason } => run.step("tell the employee", self.reject(&reason)).await,
        }
    }
}
```

The email that `ask_manager` sends links to an ordinary route, and the route's handler resumes the run:

```rust
use laravel::prelude::*;
use laravel::workflow;

pub async fn approve(Params(expense_id): Params<i64>) -> laravel::Result<Redirect> {
    workflow::resume(format!("expenses.{expense_id}.decision"), Decision::Approved).await?;

    Ok(Redirect::to("/expenses"))
}
```

A token is a name, not a secret. Anyone who may call the route may resume the run, so protect the route as you would any other, with a [policy](authorization.md) or a [signed URL](urls.md#signed-urls).

`.timeout(span)` makes the wait return `Option<T>`, with `None` when the time passes first. The [introduction's](#introduction) example uses it to end a trial.

To check a run before you resume it, such as that the signed-in user manages the expense the run is for, `workflow::waiting_for(token)` returns the runs waiting for the token now, as `RunInfo`s with their attributes. A run that hasn't reached its wait yet isn't among them.

`workflow::resume` returns `Resumed::Delivered` when a waiting run took the value, and `Resumed::Kept` when no run waits for the token. A resume that arrives before the run reaches its wait, such as a fast payment webhook, is kept until the run asks for it. When several resumes arrive first, the wait takes the earliest. A run that already took a value for the token, or that ended, doesn't take another, so a stale click on an approval link returns `Kept`. Check it when your handler tells the user what happened. A resume inside `db::transaction` happens when the transaction commits and returns `Resumed::Pending`.

<a name="typed-tokens"></a>
### Typed tokens

The wait decides the value's type, and the code that resumes it lives somewhere else, so nothing stops the route from sending a `String` to a wait for a `Decision`. The run fails when it can't decode the value. A `workflow::Token<T>` names the type once, in a function both sides call, and a resume with another type doesn't compile:

```rust
use laravel::workflow::Token;

pub fn decision(expense_id: i64) -> Token<Decision> {
    Token::new(format!("expenses.{expense_id}.decision"))
}
```

The workflow waits for the token, with no turbofish, and the route resumes it:

```rust
// In the workflow...
let decided = run.wait_for(decision(self.expense_id)).await?;

// In the route's handler...
workflow::resume(decision(expense_id), Decision::Approved).await?;
```

Strings still work everywhere a token does. A token serializes as its string, so a model or a workflow struct may hold one.

<a name="resume-urls"></a>
### Resume URLs

Often a route exists only to resume a run, like the `approve` handler above. Laravel can make that URL for you, in one of two kinds.

`workflow::resume_url(token, value)` is a link a person clicks. The value is inside the link, so the manager's "Approve" link resumes the run with `Decision::Approved`:

```rust
use laravel::time::ToSpan;
use laravel::workflow;

// In a step: a link to email to the manager...
let approve = workflow::resume_url("expenses.42.decision", Decision::Approved)?.expires(3.days());

// In `handle`: the run waits here until someone opens the link...
let decision = run.wait_for::<Decision>("expenses.42.decision").await?;
```

`workflow::webhook_url(token)` is a URL that another service calls when it finishes, such as a receipt scanner. The value is the JSON body the service sends:

```rust
#[derive(Deserialize)]
pub struct Scan {
    pub total_cents: i64,
}

// In a step: send `callback.to_string()` to the scanner with the receipt...
let callback = workflow::webhook_url("expenses.42.scan")?;

// In `handle`: the run waits here until the scanner POSTs `{"total_cents": 4200}`...
let scan = run.wait_for::<Scan>("expenses.42.scan").await?;
```

You don't need to make up a token. `run.wait::<T>()` makes one from the run's ID, so every advance makes the same one. Make the wait first, build its URLs, send them in a step, then await the wait:

```rust
let decision = run.wait::<Decision>();
let approve = decision.resume_url(Decision::Approved)?.to_string();

run.step("email the manager", self.ask_manager(approve)).await?;

let decision = decision.timeout(3.days()).await?;
```

`decision.webhook_url()` makes a webhook URL the same way, and `decision.token()` returns the token, such as for `workflow::resume`. Waits without a token are numbered in the order the run makes them, so adding one before another changes the other's token, and a link that a run in flight already sent no longer reaches it. When you may change the workflow while runs wait, or another part of your application must find the wait, use `run.wait_for` with a token of your own. In a test, the first wait without a token has the token `format!("{}.1", run.id())`.

The URL is signed with your application's key, so nobody can change the token or the value in it. A `GET` or a `POST` resumes the run at once. A `HEAD` request, which some link checkers send, resumes nothing. `.expires(span)` stops the link working after a while. Without it, the link never expires, though once the run has taken a value, a later request changes nothing. Build the URL in the step that sends it, so `.expires` counts from when the link went out. Building it reads and records nothing, so a replay that builds it again changes nothing.

Laravel serves the URL itself and answers `202 Accepted`. To answer with your own page, JSON, or redirect, pass `respond` one of your routes' handlers and its parameters. The URL then points at that route, and the handler takes a `workflow::Resume<T>` as its last argument:

```rust
use laravel::prelude::*;
use laravel::view::View;
use laravel::workflow::{self, Resume, Resumed};

pub async fn decided(Params(expense_id): Params<i64>, resume: Resume<Decision>) -> View {
    let approved = matches!(resume.value, Decision::Approved);
    let already_decided = resume.outcome == Resumed::Kept;

    view("expenses.decided", data! { expense_id => expense_id, approved => approved, already_decided => already_decided })
}
```

```rust
let approve = workflow::resume_url("expenses.42.decision", Decision::Approved)?
    .expires(3.days())
    .respond(expenses::decided, 42)?;
```

Extracting `Resume<T>` checks the URL's signature and resumes the run before your handler runs, and gives the handler the value. A bad or expired signature is a `403`, and your handler doesn't run. `resume.outcome` is `Resumed::Kept` when the run had already taken a value, such as when the manager clicks the link a second time. A handler that doesn't take a `Resume<T>` doesn't compile with `respond`. The route's middleware run first, so `Authenticate` on the route means only a signed-in user can resume the run.

The signature proves that Laravel made the link, not who opened it, so anyone who has the link can resume the run. Some mail scanners open links before the recipient does. For a decision that matters, put the route behind `Authenticate`, or link to a page that asks the manager to confirm and call `workflow::resume` there.

A webhook URL's body that isn't JSON gets a `400`, and the run keeps waiting. The run decodes the body as the `T` of its `run.wait_for::<T>`, and a body that doesn't decode fails the run. To reject such a body instead, respond with a handler whose `Resume<T>` names the type: a body that doesn't decode as `T` gets a `400` and resumes nothing. Register that route without the `web` middleware group, since a service can't send a CSRF token.

<a name="inboxes"></a>
### Inboxes

Some waits need more than one value. A large expense may need two approvers, and a support conversation goes back and forth until someone closes it. `run.inbox_for::<T>(token)` is a wait that takes many values. Each `.next()` suspends the run until a value arrives, and the values come back in the order they arrived, so the run loops over them:

```rust
use std::collections::HashSet;

use laravel::queue::Queueable;
use laravel::time::ToSpan;
use laravel::workflow::{Run, workflow};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Vote {
    pub approver_id: i64,
    pub approve: bool,
}

#[derive(Serialize, Deserialize)]
pub enum Outcome {
    Approved,
    Rejected,
    Expired,
}

#[derive(Queueable)]
pub struct ApproveLargeExpense {
    pub expense_id: i64,
}

#[workflow]
impl ApproveLargeExpense {
    async fn handle(self, run: &Run) -> laravel::Result<Outcome> {
        let mut votes = run.inbox_for::<Vote>(format!("expenses.{}.votes", self.expense_id));
        run.step("ask the approvers", self.ask_approvers()).await?;

        let mut approvers = HashSet::new();

        while let Some(vote) = votes.next().timeout(5.days()).await? {
            if !vote.approve {
                return Ok(Outcome::Rejected);
            }

            approvers.insert(vote.approver_id);

            if approvers.len() == 2 {
                return Ok(Outcome::Approved);
            }
        }

        Ok(Outcome::Expired)
    }
}
```

Each approver's vote reaches the inbox the same way a wait's value does, through `workflow::resume(format!("expenses.{expense_id}.votes"), vote)` in a route. The loop ends when your code returns or breaks, or when `.timeout(span)` passes with no value and `next()` returns `None`. The timeout counts from each read, and a value that arrives after a read timed out goes to the next read.

`run.inbox::<T>()` makes the token for you, as `run.wait::<T>()` does, and `votes.resume_url(value)` and `votes.webhook_url()` build its [URLs](#resume-urls). Build them before the first read and send them in a step. Each request adds a value, so a link clicked twice sends two votes. Count what the loop has seen, as the set does above, rather than the values themselves.

An inbox sees the values that arrived before the run reached it, and every run that reads a token reads all of its values. Every value replays on every advance, so a run reads one inbox at most 1,000 times and fails after that. For a conversation that may run longer, end the run and start a new one. `workflow:show` lists each read as the token and its number, such as `expenses.42.votes #2`.

<a name="rules-for-handle"></a>
## Rules for `handle`

`handle` runs from the top on every advance, so it must make the same decisions each time. Laravel checks the rules it can and fails the run with an error that names the problem:

- **Do all I/O in steps.** A database query in `handle` outside a step may return a different row on the next advance. When `handle` awaits something that isn't an operation on the run, the run fails with an error that names the last step it passed.
- **Branch only on the input and on what steps, sleeps, and waits return.** Read the clock and random values inside a step. `run.id()` and `run.started_at()` are the same on every advance, so you may use them anywhere.
- **Use each name once in a run.** A step name or wait token that appears twice fails the run, and so does reading one token's inbox through two `Inbox` values.
- **Make waits and inboxes without a token outside concurrent code.** `run.wait::<T>()` or `run.inbox::<T>()` inside `task::try_join!` while another operation runs fails the run, because its number could change on a replay. Give it a token with `run.wait_for` or `run.inbox_for`.
- **Don't race steps with `task::select!`, and don't spawn them.** A losing branch stops in the middle of its step and starts again on the next advance. Use `.timeout(..)` on a wait for the common race.

<a name="changing-a-workflow-with-runs-in-flight"></a>
### Changing a workflow with runs in flight

A sleeping run wakes up on whatever code is deployed, and names keep most changes safe:

| The change | What a run in flight does |
| --- | --- |
| Add a step | Runs it when the run reaches it |
| Remove a step | Ignores what it recorded |
| Rename a step | Runs it again under the new name, so don't rename a step with side effects |
| Change a step's output type | Fails with an error that names the step, unless the recorded JSON still decodes. `#[serde(default)]` and `#[serde(alias)]` help |
| Rewrite the flow | Add a new workflow struct, and keep the old one until its runs finish |

<a name="inspecting-and-cancelling-runs"></a>
## Inspecting and cancelling runs

`workflow::find` reads a run by its ID, with its status, its steps, and its output or error. The result serializes, so a handler may return it for a progress page:

```rust
use laravel::prelude::*;
use laravel::workflow::{self, RunId, RunInfo};

pub async fn show(Params(run_id): Params<RunId>) -> laravel::Result<Json<RunInfo>> {
    let run = workflow::find(run_id).await?.or_abort(404)?;

    Ok(Json(run))
}
```

`RunInfo` has `status()`, `steps()` with each step's tries and timing, `output::<T>()`, `error()`, `attributes()`, and `waiting_for()`. A wait's `timed_out()` tells a resumed wait from one whose time ran out.

`workflow::cancel(run_id)` stops a run and dispatches `RunCancelled`, as `workflow:cancel` does. A step that's running finishes, and nothing starts after it. Give it a reason, and `workflow:show`, `RunInfo::error()`, and the event show it:

```rust
workflow::cancel(run_id).reason("the customer closed their account").await?;
```

A `RunId` binds and reads as a UUID column, so a model may keep the run it started.

<a name="commands"></a>
### Commands

| Command | What it does |
| --- | --- |
| `workflow:list` | Lists runs, newest first. `--status=failed`, `--name=users.onboard`, and `--attribute tenant=acme` filter them |
| `workflow:show {id}` | Shows a run's input, status, attributes, output or error, and each step with its tries, time, and error |
| `workflow:retry {id}` | Continues a failed run from the step that failed. Recorded steps stay recorded, and the failed step gets its tries back |
| `workflow:cancel {id}` | Cancels runs. `--reason="..."` records why |
| `workflow:recover` | Wakes the runs whose sleep, timeout, or retry has passed, or whose wait was resumed, without a wake-up |
| `workflow:prune` | Deletes runs that finished more than 24 hours ago. `--hours=72` keeps them longer. `--resumes=720` also deletes resumed values that no run has taken in 30 days |

After you fix a bug that failed a run, `workflow:retry` continues it from the failed step, and the email it sent on day one isn't sent again.

Without IDs, `workflow:cancel` cancels the unfinished runs that `--status`, `--name`, and `--attribute` select, up to `--limit`, which is 50 by default. It asks before it cancels them, unless you pass `--force`:

```shell
cargo run -- workflow:cancel --attribute tenant=acme --reason="the tenant closed their account"
```

`workflow:list --json` and `workflow:show {id} --json` print the runs as JSON on one line, with no other output, for scripts and dashboards.

A run's wake-up is a delayed job, and a worker that crashes between saving a run and queuing its wake-up, or a queue you clear, loses it. `workflow:recover` finds those runs from the store and wakes them, so [schedule](scheduling.md) it in `src/console/mod.rs` in every application that has workflows, with `workflow:prune` to keep the tables small:

```rust
use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("workflow:recover").every_five_minutes();
    schedule.command("workflow:prune").daily();
}
```

<a name="events"></a>
### Events

Laravel dispatches `RunCompleted` when a run's workflow returns, `RunFailed` when a run fails for good, after the `failed` method, and `RunCancelled`, with its `reason`, when a run is cancelled. They're in `laravel::workflow::events`. A failed run is also reported to your exception handler, as a failed job is, and a step try that will run again logs a warning on the `laravel::workflow` target. Listeners see the run's context values:

```rust
use laravel::Application;
use laravel::event::Event;
use laravel::workflow::events::RunFailed;

Application::configure().with_events(|events, _| {
    events.listen(|event: Event<RunFailed>| async move {
        tracing::error!(run = %event.run_id, error = %event.error, "A workflow run failed");
    });
});
```

Each advance of a run is a [tracing](tracing.md) span named after the workflow, such as `workflow users.onboard`, inside the span of the queued job that advanced it. Each step try is a span inside it, such as `step charge card`, with the run's ID, the step's name, and the try's number. Both are marked as failed when the run or the try fails. The job that starts or resumes a run continues the trace of the code that queued it, so the request that started a run and its first advance share one trace.

<a name="writing-a-store"></a>
## Writing a store

To keep runs somewhere other than your database, such as DynamoDB, implement `laravel::workflow::store::Store`. Laravel replays runs, retries steps, encodes values, and dispatches jobs, so a store only keeps runs and hands them out, as a queue driver only keeps jobs. The trait's Rustdoc describes each method and the three operations a store must make atomic: claiming a run's lease, numbering a token's values, and a wait and a resume for one token.

Register the store by name in `src/app.rs` or a package's service provider:

```rust
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

impl ServiceProvider for DynamoWorkflowServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.workflow().extend("dynamodb", async |_app, definition| {
            let settings = definition.settings::<DynamoSettings>()?;

            DynamoStore::connect(&settings.table).await
        });
    }
}
```

Then define a store that uses the driver, and select it with `WORKFLOW_STORE=dynamodb`:

```rust
// src/config/workflow.rs
use laravel::config::workflow::{StoreConfig, Workflow};
use laravel::config::{self, Env};

#[config::section]
fn workflow(env: &Env) -> Workflow {
    let mut workflow = Workflow::from_env(env);

    workflow.add_store(
        "dynamodb",
        StoreConfig::custom("dynamodb").settings(DynamoSettings { table: "workflows".into() }),
    );

    workflow
}
```

<a name="testing"></a>
## Testing

Tests use the `memory` store and the `sync` queue connection, so a workflow test needs neither tables nor a worker.

<a name="running-a-workflow-in-a-test"></a>
### Running a workflow in a test

`app.workflow(..)` starts a run and advances it until it finishes or suspends. The test then moves time with `app.travel` and calls `run.advance()`, as a worker's wake-up would:

```rust
use laravel::mail;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_trial_ends_without_a_subscription(app: Application) -> laravel::Result<()> {
    let mail = mail::fake();
    let user = User::factory().create().await?;

    let run = app.workflow(OnboardUser { user_id: user.id }).await;

    mail.assert_sent::<Welcome>();
    run.assert_sleeping();

    app.travel(3.days());
    run.advance().await;
    run.assert_waiting_for(format!("users.{}.subscribed", user.id));

    app.travel(11.days());
    run.advance().await;
    run.assert_completed_with("free");

    Ok(())
}
```

`run.resume(token, value)` resumes a wait, or adds a value to an inbox, and advances the run. `run.assert_waiting_for(token)` takes an inbox's token too. The run also has `assert_completed`, `assert_failed`, `assert_failed_with(message)`, `assert_retrying(name)` for a step waiting out its backoff, `assert_step_ran(name)`, `assert_step_not_ran(name)`, and `assert_step_tries(name, count)`. `assert_completed_with` takes the output by value, such as `Outcome::Expired`.

Because steps have names, a test may give a step's output in place of running it, without faking the service behind it:

```rust
let run = app
    .workflow(Checkout { order_id: 1 })
    .with_step("charge card", Receipt { id: "re_1".into() })
    .await;
```

A replaced step records as completed with 0 tries, so `run.assert_step_tries("charge card", 0)` confirms the test used the replacement.

<a name="faking-starts"></a>
### Faking starts

For a handler test that only cares that a run started, `workflow::fake()` records starts without saving or running them:

```rust
use laravel::testing::prelude::*;
use laravel::workflow;

#[laravel::test]
async fn registering_starts_onboarding(app: Application) {
    let workflows = workflow::fake();

    app.post("/register").json(json!({ "email": "taylor@laravel.com" })).await.assert_redirect();

    workflows.assert_started::<OnboardUser>();
    workflows.assert_started_where::<OnboardUser>(|run| run.user_id == 1);
}
```

The fake also has `assert_started_times::<T>(count)` and `assert_nothing_started()`, and stays active while its handle is alive.

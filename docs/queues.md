# Queues

- [Introduction](#introduction)
    - [Connections and queues](#connections-and-queues)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [The jobs table](#the-jobs-table)
    - [Redis](#redis)
    - [Amazon SQS](#amazon-sqs)
    - [Laravel Cloud](#laravel-cloud)
- [Creating jobs](#creating-jobs)
    - [Job names](#job-names)
    - [Debounced jobs](#debounced-jobs)
- [Dispatching jobs](#dispatching-jobs)
    - [Connections, queues, and delays](#connections-queues-and-delays)
    - [Database transactions](#database-transactions)
    - [Running a job straight away](#running-a-job-straight-away)
    - [Dispatching jobs in bulk](#dispatching-jobs-in-bulk)
- [Retries and timeouts](#job-options)
    - [Limiting errors](#limiting-errors)
- [Inside a job](#inside-a-job)
    - [Releasing, deleting, and failing](#releasing-deleting-and-failing)
    - [Handling failures](#handling-failures)
- [Job middleware](#job-middleware)
    - [Defining middleware](#defining-middleware)
    - [Assigning middleware to jobs](#assigning-middleware-to-jobs)
- [Job chains](#job-chains)
    - [Adding jobs to the chain](#adding-jobs-to-the-chain)
    - [Chain failures](#chain-failures)
- [Job batches](#job-batches)
    - [The batches tables](#the-batches-tables)
    - [Batch callbacks](#batch-callbacks)
    - [Chains and batches](#chains-and-batches)
    - [Adding jobs and cancelling batches](#adding-jobs-and-cancelling-batches)
    - [Inspecting batches](#inspecting-batches)
    - [Batch failures](#batch-failures)
    - [Pruning batches](#pruning-batches)
- [Running the worker](#running-the-worker)
    - [Worker options](#worker-options)
    - [Running jobs at the same time](#running-jobs-at-the-same-time)
    - [Running workers in production](#running-workers-in-production)
    - [Restarting workers](#restarting-workers)
    - [Pausing queues](#pausing-queues)
    - [Counting jobs](#counting-jobs)
- [Failed jobs](#failed-jobs)
- [Events](#events)
- [Writing a driver](#writing-a-driver)
- [Testing](#testing)
    - [Faking the queue](#faking-the-queue)
    - [Testing a job](#testing-a-job)
    - [Testing chains](#testing-chains)
    - [Testing batches](#testing-batches)
    - [Testing the worker](#testing-the-worker)

<a name="introduction"></a>
## Introduction

While building your web application, you may have work that takes too long to do while a user waits, such as transcoding an uploaded podcast or sending a batch of emails. Queues let you hand that work to a worker as a job, so your application responds right away and the worker does the work a moment later, in another process.

A job is a struct whose fields are the job's data, with an async `handle` method that does the work. Your handler dispatches the job, and a worker that you start with `cargo run -- queue:work` runs it. Laravel Rust can keep queued jobs in your database, Redis, Amazon SQS, or Laravel Cloud's managed queues, and the code that dispatches and handles jobs is the same for each.

For work that doesn't need to survive a restart, [`task::background`](tasks.md#managed-background-work) runs it in the current process, without a queue. To run an event's listener on the queue, see [queued listeners](events.md#queued-listeners).

<a name="connections-and-queues"></a>
### Connections and queues

Before getting started, it helps to know the difference between connections and queues. A connection is a backend that keeps jobs, such as your database or a Redis server. A queue is a named list of jobs on a connection, and a connection may have any number of them.

Every connection has a default queue, named `default`, and a job joins it unless you send the job to another queue. Separate queues let you prioritize work. For example, you may send urgent jobs to a `high` queue and have the worker run them first:

```shell
cargo run -- queue:work --queue=high,default
```

<a name="configuration"></a>
## Configuration

The skeleton defines its queue connections in `src/config/queue.rs`. `QUEUE_CONNECTION` chooses the default connection, which is `database` unless you set it, so jobs go into a `jobs` table on your default database connection. These variables change the defaults:

| Variable | Sets | Default |
| --- | --- | --- |
| `QUEUE_CONNECTION` | The default connection | `database` |
| `DB_QUEUE_CONNECTION`, `DB_QUEUE_TABLE`, `DB_QUEUE` | The `database` connection's database connection, table, and default queue | The default database connection, `jobs`, and `default` |
| `REDIS_QUEUE_CONNECTION`, `REDIS_QUEUE` | The `redis` connection's Redis connection and default queue | `default` and `default` |
| `DB_QUEUE_FAILED_CONNECTION`, `DB_QUEUE_FAILED_TABLE` | Where [failed jobs](#failed-jobs) are kept | The default database connection and `failed_jobs` |

The [Amazon SQS](#amazon-sqs) and [Laravel Cloud](#laravel-cloud) connections have variables of their own.

You may add connections of your own in the same file, and several connections may use the same driver with different settings. This `reports` connection keeps its jobs in a `report_jobs` table on the `reporting` database connection:

```rust
// src/config/queue.rs
use laravel::config::queue::{ConnectionConfig, DatabaseFailedJobs, DatabaseQueue, Queue, RedisQueue, SqsQueue};
use laravel::config::{self, Env};

#[config::section]
fn queue(env: &Env) -> Queue {
    let mut queue = Queue::from_env(env);

    queue.add_connection("database", DatabaseQueue::from_env(env));
    queue.add_connection("redis", RedisQueue::from_env(env));
    queue.add_connection("sqs", SqsQueue::from_env(env));
    queue.add_connection("sync", ConnectionConfig::Sync);
    queue.add_connection("discard", ConnectionConfig::Discard);
    queue.failed = DatabaseFailedJobs::from_env(env).into();

    queue.add_connection("reports", DatabaseQueue::new().connection("reporting").table("report_jobs").queue("reports"));

    queue
}
```

<a name="drivers"></a>
### Drivers

Each connection uses one of these drivers:

| Driver | Keeps jobs |
| --- | --- |
| `database` | In a [table](#the-jobs-table) on one of your [database connections](database.md) |
| `redis` | In [Redis](#redis). Needs the `redis` feature |
| `sqs` | In [Amazon SQS](#amazon-sqs) queues. Needs the `sqs` feature |
| `cloud` | In [Laravel Cloud's managed queues](#laravel-cloud). Needs the `sqs` feature |
| `sync` | Nowhere. Each job runs as soon as you dispatch it, in the same process, and its error is returned from the dispatch |
| `discard` | Nowhere. Each job is thrown away |

The `sync` connection is handy in local development when you don't want to run a worker, and tests use it by default. To turn queued work off, set `QUEUE_CONNECTION=discard`.

<a name="the-jobs-table"></a>
<a name="the-failed-jobs-table"></a>
### The jobs table

The `database` driver keeps jobs in a `jobs` table, and moves the jobs that [fail for good](#failed-jobs) to a `failed_jobs` table, so you can retry them later. The skeleton's `create_jobs_table` migration creates both tables, so run your migrations before you dispatch jobs:

```shell
cargo run -- migrate
```

If you change `DB_QUEUE_TABLE` or `DB_QUEUE_FAILED_TABLE`, change the table names in that migration too. Failed jobs go to the `failed_jobs` table whichever driver keeps your queued jobs, except on Laravel Cloud. If you'd rather not keep failed jobs at all, set `queue.failed` in `src/config/queue.rs`:

```rust
// src/config/queue.rs
use laravel::config::queue::FailedJobs;

queue.failed = FailedJobs::Discard;
```

<a name="redis"></a>
### Redis

To keep jobs in Redis, enable Laravel Rust's `redis` feature in your `Cargo.toml`, configure a [Redis connection](redis.md), and set `QUEUE_CONNECTION=redis`:

```toml
laravel-rust = { path = "../rust-framework", features = ["database-postgres", "redis"] }
```

Keep your jobs in a different Redis database from your [cache](cache.md), because clearing the cache deletes every key in the cache's database. By default, the `default` Redis connection uses database 0 and the `cache` connection uses database 1. If `REDIS_URL` names a database, both connections use it, so give the queue a Redis connection of its own. Laravel Rust doesn't prefix the queue's keys, so applications that share a Redis server need different databases too.

<a name="blocking"></a>
#### Blocking

By default, a worker that finds no job waits for `--sleep` seconds before it checks again. With `block_for`, the worker instead waits on Redis for up to that long, and takes a job the moment it's pushed:

```rust
// src/config/queue.rs
use laravel::config::queue::RedisQueue;

queue.add_connection("redis", RedisQueue::from_env(env).block_for(5.seconds()));
```

`block_for` doesn't work with a Redis Cluster.

<a name="amazon-sqs"></a>
### Amazon SQS

To keep jobs in [Amazon SQS](https://aws.amazon.com/sqs/) queues, enable Laravel Rust's `sqs` feature in your `Cargo.toml`, and set `QUEUE_CONNECTION=sqs`:

```toml
laravel-rust = { path = "../rust-framework", features = ["database-postgres", "sqs"] }
```

The `sqs` connection reads these variables:

| Variable | Meaning | Default |
| --- | --- | --- |
| `AWS_DEFAULT_REGION` | The AWS region | The region the AWS SDK finds, such as `AWS_REGION` |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | An access key | The credentials the AWS SDK finds, such as a container's role |
| `SQS_PREFIX` | The start of every queue's URL, such as `https://sqs.us-east-1.amazonaws.com/123456789012` | Look each queue's URL up by its name |
| `SQS_SUFFIX` | Appended to every queue's name, such as `-production` | None |
| `SQS_QUEUE` | The connection's default queue | `default` |
| `AWS_ENDPOINT_URL_SQS` | Another SQS endpoint, such as a local emulator's | AWS's endpoint for the region |
| `SQS_OVERFLOW_ENABLED`, `SQS_OVERFLOW_STORE` | Whether payloads too large for SQS go into a cache store, and which store | Off, and the default store |

Each queue name is an SQS queue. With the prefix and suffix above, the queue `emails` is `https://sqs.us-east-1.amazonaws.com/123456789012/emails-production`. Laravel Rust doesn't create SQS queues, so create them in AWS first. To have an idle worker wait for jobs on a long poll, set each queue's receive message wait time in AWS, up to 20 seconds.

You may dispatch jobs with a delay longer than SQS's 15-minute limit, and they run once they're due. Failed jobs from SQS go to the [`failed_jobs` table](#the-jobs-table), so the `sqs` driver needs a database feature too, unless you discard failed jobs.

<a name="fifo-queues"></a>
#### FIFO queues

A queue whose name ends in `.fifo` is an SQS FIFO queue, which runs each message group's jobs one at a time, in the order you dispatched them. A suffix goes before `.fifo`, so `orders.fifo` becomes `orders-production.fifo`. Choose a job's group with `on_group`. Jobs dispatched without a group share one group. This handler ships an order, and keeps each customer's orders in order:

```rust
use laravel::routing::Params;

pub async fn ship(Params(order_id): Params<i64>) -> laravel::Result<Redirect> {
    let order = Order::find_or_fail(order_id).await?;

    ShipOrder { order_id }
        .dispatch()
        .on_queue("orders.fifo")
        .on_group(format!("customer-{}", order.customer_id))
        .await?;

    Ok(Redirect::back())
}
```

A FIFO queue drops a job whose deduplication ID matches another job's from the last five minutes. Each job gets a unique ID unless you give it one with `deduplication_id`, so a job you dispatch twice runs twice by default:

```rust
ShipOrder { order_id }
    .dispatch()
    .on_queue("orders.fifo")
    .deduplication_id(format!("ship-order-{order_id}"))
    .await?;
```

A FIFO queue can't delay a job, so dispatch delayed jobs to a standard queue.

<a name="large-payloads"></a>
#### Large payloads

An SQS message holds at most 1 MiB, and dispatching a larger job fails. To dispatch larger jobs, set `SQS_OVERFLOW_ENABLED=true`. A payload too large for SQS then goes into a [cache](cache.md) store, and the message carries its key. `SQS_OVERFLOW_STORE` names the store, or leave it out to use the default store. Use a store that every process shares, such as `database` or `redis`.

<a name="laravel-cloud"></a>
### Laravel Cloud

On [Laravel Cloud](https://cloud.laravel.com), an application with managed queues gets a `cloud` connection with no configuration. Enable the `sqs` feature, and set `QUEUE_CONNECTION=cloud` to use it for every job.

Managed queues are SQS queues, so they work as the [`sqs` driver](#amazon-sqs) describes, including [FIFO queues](#fifo-queues) and [large payloads](#large-payloads). Laravel Cloud's queue settings may turn on overflow, and so may `CLOUD_QUEUE_OVERFLOW_ENABLED` and `CLOUD_QUEUE_OVERFLOW_STORE`. The Laravel Cloud dashboard shows each job's progress, and keeps the jobs that fail for good instead of your `failed_jobs` table, so you retry and delete those jobs from the dashboard.

<a name="creating-jobs"></a>
## Creating jobs

A job is a struct that derives `Serialize` and `Deserialize`, with `#[job]` on the `impl` that holds its `handle` method. Put jobs in any module, such as `src/jobs/`. There's nothing to register:

```rust
// src/jobs/process_podcast.rs
use laravel::container::Inject;
use laravel::queue::job;

use crate::services::AudioProcessor;

#[derive(Serialize, Deserialize)]
pub struct ProcessPodcast {
    pub podcast_id: i64,
}

#[job]
impl ProcessPodcast {
    async fn handle(self, audio: Inject<AudioProcessor>) -> laravel::Result<()> {
        audio.process(self.podcast_id).await
    }
}
```

The queue stores the job's fields as JSON until a worker runs it, so a job carries IDs and other plain data, not database connections or open files. Here, the job carries the podcast's ID and looks up what it needs when it runs.

`handle` consumes the job and returns `()` or `laravel::Result<()>`. Besides `self`, it may take [services](container.md) as `Inject<T>`, [config sections](configuration.md#your-own-config-sections) as `Section<T>`, and the job's [`&Attempt`](#inside-a-job), in any order.

Each job runs in a fresh [application context](context.md), so `config`, `resolve`, URLs, and `once` all work, but there's no request or session. The context starts with the [context values](context.md) of the code that dispatched the job, so a value such as the current tenant carries over to the job.

<a name="job-names"></a>
### Job names

The queue stores each job under a name, and finds the job's type by that name when it runs. The name defaults to the type's path, such as `app::jobs::ProcessPodcast`, so if you move or rename the type, the jobs already on the queue have no type to run. To keep a job's name stable, give it one:

```rust
#[job(name = "podcasts.process")]
impl ProcessPodcast {
    // ...
}
```

Jobs queued before you add a field don't have that field, so give new fields a default with `#[serde(default)]`.

<a name="debounced-jobs"></a>
### Debounced jobs

Sometimes only the latest of many quick dispatches needs to run. For example, a product edited three times in a few seconds needs its search index updated once. Give the job a `debounce_for` option, and a `debounce_id` method that says which dispatches replace each other:

```rust
use laravel::container::Inject;
use laravel::queue::job;

use crate::services::Search;

#[derive(Serialize, Deserialize)]
pub struct UpdateSearchIndex {
    pub product_id: i64,
}

#[job(debounce_for = 30.seconds())]
impl UpdateSearchIndex {
    fn debounce_id(&self) -> i64 {
        self.product_id
    }

    async fn handle(self, search: Inject<Search>) -> laravel::Result<()> {
        search.index(self.product_id).await
    }
}
```

Each dispatch waits 30 seconds before it may run. When a dispatch's turn comes, the queue removes it without running it if a later dispatch for the same product is waiting. `debounce_id` may return any type that implements `Display`. Without it, every dispatch of the job replaces the ones before it.

A product that's edited all day would never have its index updated. To cap the wait, add `max_wait`. A dispatch made 2 minutes after the first waiting one runs without waiting:

```rust
#[job(debounce_for = 30.seconds(), max_wait = 2.minutes())]
```

The queue records each debounce ID's latest dispatch in your default [cache](cache.md) store, so use a store that every process shares, such as `database` or `redis`. The `sync` connection runs every dispatch straight away, so it doesn't debounce.

<a name="dispatching-jobs"></a>
## Dispatching jobs

`#[job]` gives the job a `dispatch` method. Await it to push the job to the default connection. This handler creates a podcast, then queues it for processing:

```rust
use laravel::model::create;
use laravel::validation::{Valid, Validate};

use crate::jobs::ProcessPodcast;

#[derive(Deserialize, Validate)]
#[validate(anyone)]
pub struct NewPodcast {
    #[validate(required, max_length = 255)]
    title: String,
}

pub async fn store(Valid(form): Valid<NewPodcast>) -> laravel::Result<Redirect> {
    let podcast = create!(Podcast { title: &form.title }).await?;

    ProcessPodcast { podcast_id: podcast.id }.dispatch().await?;

    Ok(Redirect::to("/podcasts"))
}
```

Awaiting returns the job's `JobId`, the same ID that `attempt.id()` and the [failed jobs](#failed-jobs) commands show. You may dispatch jobs from handlers, commands, scheduled tasks, listeners, and other jobs.

<a name="connections-queues-and-delays"></a>
### Connections, queues, and delays

Before you await the dispatch in `store`, you may choose the job's connection and queue, and delay it:

```rust
ProcessPodcast { podcast_id: podcast.id }
    .dispatch()
    .on_connection("redis")
    .on_queue("podcasts")
    .delay(10.minutes())
    .await?;
```

`delay` also takes a `Timestamp` or `Zoned` to wait until. The `sync` connection runs jobs straight away, whatever their delay.

To send every dispatch of a job to one queue, give the job a [`queue` option](#job-options) instead: `#[job(queue = "podcasts")]`. A dispatch's `on_queue` overrides it.

<a name="database-transactions"></a>
### Database transactions

A job dispatched inside a [database transaction](database.md#transactions) waits for the transaction to commit, and is thrown away if the transaction rolls back. That way, a worker never runs the job before the data it needs is committed. Here's the `store` handler's insert and dispatch in a transaction:

```rust
use laravel::db;
use laravel::model::create;

db::transaction(async |_tx| {
    let podcast = create!(Podcast { title: &form.title }).await?;

    ProcessPodcast { podcast_id: podcast.id }.dispatch().await?;

    Ok(())
})
.await?;
```

Inside the transaction, `dispatch` returns the job's ID straight away, and the queue gets the job once the transaction commits. If the push fails after the commit, the transaction returns an error, but the data stays committed, as [after-commit work](database.md#after-commit-work-from-business-logic) describes. Dispatch the job again on its own rather than retrying the transaction.

<a name="running-a-job-straight-away"></a>
### Running a job straight away

To run a job now, in the current process, call `dispatch_sync`:

```rust
ProcessPodcast { podcast_id: podcast.id }.dispatch_sync().await?;
```

The job runs as a worker would run it, and its error is returned to you. Unlike `dispatch`, it doesn't wait for a database transaction to commit.

<a name="dispatching-jobs-in-bulk"></a>
### Dispatching jobs in bulk

To dispatch many jobs at once, pass them to `queue::bulk`. The queue pushes them in as few requests to the backend as it can, which is much faster than dispatching each one. This dispatches a job for each of a podcast's subscribers:

```rust
use laravel::queue;

let subscriber_ids = Subscriber::query()
    .filter(Subscriber::podcast_id.eq(podcast.id))
    .pluck(Subscriber::id)
    .await?;

let jobs = subscriber_ids.into_iter().map(|subscriber_id| NotifySubscriber { podcast_id: podcast.id, subscriber_id });

queue::bulk(jobs).on_queue("notifications").await?;
```

`queue::bulk` takes a job, an iterator of jobs of one type, or a tuple of jobs of different types, and returns their IDs in order. If the queue can't push a job, the jobs before it may already be on the queue. To track the jobs together, or to run code once they've all finished, use a [batch](#job-batches).

<a name="job-options"></a>
<a name="how-jobs-are-retried"></a>
## Retries and timeouts

A job that fails, by returning an error or panicking, runs only once by default. `#[job]` takes options that let it try again, and that limit how long it runs:

```rust
use laravel::queue::job;

#[job(queue = "podcasts", tries = 3, backoff = [10.seconds(), 1.minutes()], timeout = 2.minutes())]
impl ProcessPodcast {
    // ...
}
```

With these options, a job that keeps failing waits 10 seconds before its second run and a minute before its third, then fails for good. A `backoff` list gives each retry its own wait, and its last wait repeats.

| Option | Meaning | Default |
| --- | --- | --- |
| `queue = "podcasts"` | The queue the job joins, unless its dispatch names another | The connection's queue |
| `tries = 3` | How many times the job may run, releases included | `1` |
| `backoff = 30.seconds()` | How long to wait before each retry, or a list such as `[10.seconds(), 1.minutes()]` | No wait |
| `timeout = 2.minutes()` | How long one run may take | 60 seconds |
| `retry_for = 1.hours()` | How long after its dispatch the job may keep running again. Replaces `tries` | No limit |
| `max_errors = 3` | How many runs may fail. See [Limiting errors](#limiting-errors) | No limit besides `tries` |
| `debounce_for`, `max_wait` | See [Debounced jobs](#debounced-jobs) | Not debounced |
| `name = "podcasts.process"` | See [Job names](#job-names) | The type's path |

A job's options are part of its type, so changing them also changes the jobs already on the queue.

A timeout stops the job at its next `.await` and fails the run with a `JobTimedOut` error. A job that blocks its thread without awaiting can't be stopped, so run blocking code in [`task::spawn_blocking`](tasks.md#blocking-work).

When a job fails for good, the worker moves it to the [failed jobs table](#failed-jobs), runs its [`failed` hook](#handling-failures), and reports the error to your [exception reporting](errors.md#reporting-errors).

<a name="limiting-errors"></a>
### Limiting errors

A job that [releases itself](#releasing-deleting-and-failing) often, such as one waiting on a rate limit, needs many runs, but should still give up if it keeps failing. Give it a `retry_for`, so it may release itself for as long as that allows, and a `max_errors`, so it fails for good after that many errors:

```rust
#[job(retry_for = 1.hours(), max_errors = 3)]
impl SyncContacts {
    // ...
}
```

The worker counts each job's errors in your default [cache](cache.md) store, so use a store that all your workers share, such as `database` or `redis`.

<a name="inside-a-job"></a>
## Inside a job

A job's `handle` may take an `&Attempt`, which describes the current run. `number()` counts the runs, starting at 1, and `id()` is the ID that the dispatch returned:

```rust
use laravel::queue::{Attempt, job};

#[job(tries = 3)]
impl ProcessPodcast {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        tracing::info!(id = %attempt.id(), run = attempt.number(), "processing podcast");

        // ...

        Ok(())
    }
}
```

`name()`, `connection()`, and `queue()` say which job is running and where it came from.

<a name="releasing-deleting-and-failing"></a>
### Releasing, deleting, and failing

The attempt also lets a job decide what happens to it next. This job puts itself back on the queue while the audio processor is busy, and removes itself if its podcast was deleted:

```rust
use laravel::container::Inject;
use laravel::queue::{Attempt, job};

use crate::services::AudioProcessor;

#[job(retry_for = 1.hours())]
impl ProcessPodcast {
    async fn handle(self, audio: Inject<AudioProcessor>, attempt: &Attempt) -> laravel::Result<()> {
        if audio.is_busy().await {
            attempt.release(30.seconds());
            return Ok(());
        }

        let Some(podcast) = Podcast::find(self.podcast_id).await? else {
            attempt.delete();
            return Ok(());
        };

        audio.process(podcast.id).await
    }
}
```

- `release(delay)` puts the job back on its queue, to run again once the delay passes. The next run counts toward the job's `tries`, so a job that releases itself often needs a `retry_for` instead, as [Limiting errors](#limiting-errors) shows.
- `delete()` removes the job without running it again.
- `fail(error)` fails the job for good, without retrying it.

Each takes effect when `handle` returns. A job that returns an error fails, even if it asked to be released.

<a name="handling-failures"></a>
### Handling failures

To clean up once a job has failed for good, such as to tell someone, add an async `failed` method next to `handle`. It takes the error as an `&laravel::Error`, and may take the same arguments as `handle`:

```rust
use laravel::container::Inject;
use laravel::mail;
use laravel::queue::job;

use crate::mail::ProcessingFailed;
use crate::services::AudioProcessor;

#[job(tries = 3)]
impl ProcessPodcast {
    async fn handle(self, audio: Inject<AudioProcessor>) -> laravel::Result<()> {
        audio.process(self.podcast_id).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let failure = ProcessingFailed { podcast_id: self.podcast_id, error: error.to_string() };

        mail::to("ops@example.com").send(failure).await?;

        Ok(())
    }
}
```

`failed` receives a fresh copy of the job, decoded from its stored data, so changes that `handle` made to its own copy are gone.

<a name="job-middleware"></a>
## Job middleware

Job middleware wrap code around a job's `handle`, so several jobs can share a check. For example, a middleware might delete a job for an account that has since been closed, or release a job while a service it calls is down. To keep a job within a rate limit, or stop it from overlapping with itself, build a middleware on [rate limiting](rate-limiting.md#outside-a-request) or a [cache lock](cache.md#atomic-locks).

<a name="defining-middleware"></a>
### Defining middleware

A job middleware is an async function marked with `#[middleware]` from `laravel::queue`. It takes `next`, the rest of the job, and returns `laravel::Result<()>`:

```rust
use laravel::container::Inject;
use laravel::queue::{Attempt, Next, middleware};

use crate::services::Maintenance;

#[middleware]
pub async fn wait_for_maintenance(maintenance: Inject<Maintenance>, attempt: &Attempt, next: Next) -> laravel::Result<()> {
    if maintenance.is_down().await {
        attempt.release(5.minutes());
        return Ok(());
    }

    next.run().await
}
```

`next.run()` runs the rest of the job and returns its result, so the middleware may run code before and after it, or skip it. Before `next`, a middleware may take the same arguments as `handle`. It shares the job's `Attempt`, so it may release, delete, or fail the job.

Some middleware need a value from the job, such as the ID of the account that the job works for. Put these parameters after `next`:

```rust
use crate::services::Accounts;

#[middleware]
pub async fn skip_closed_accounts(
    accounts: Inject<Accounts>,
    attempt: &Attempt,
    next: Next,
    account_id: i64,
) -> laravel::Result<()> {
    if accounts.is_closed(account_id).await? {
        attempt.delete();
        return Ok(());
    }

    next.run().await
}
```

A middleware may also handle the job's error. This one releases the job for another try when `handle` fails, instead of failing it:

```rust
#[middleware]
pub async fn release_on_error(attempt: &Attempt, next: Next) -> laravel::Result<()> {
    if let Err(error) = next.run().await {
        tracing::warn!(%error, "releasing the job after an error");
        attempt.release(1.minutes());
    }

    Ok(())
}
```

<a name="assigning-middleware-to-jobs"></a>
### Assigning middleware to jobs

To give a job middleware, add a `middleware` method to its `#[job]` impl. The method takes `&self` and returns the middleware, or a tuple of them. Pass a middleware's parameters, in order, when you list it:

```rust
use laravel::queue::{IntoMiddleware, job};

#[job(retry_for = 1.hours())]
impl SyncContacts {
    fn middleware(&self) -> impl IntoMiddleware {
        (wait_for_maintenance, skip_closed_accounts(self.account_id))
    }

    async fn handle(self) -> laravel::Result<()> {
        // ...

        Ok(())
    }
}
```

The middleware run in the order you list them, so here `wait_for_maintenance` runs first, around `skip_closed_accounts`, which runs around `handle`. To add a middleware only for some jobs, return an `Option`, such as `self.retry_errors.then_some(release_on_error)`.

To share one list of middleware between jobs, return a `MiddlewareGroup` from a function, and call it from each job's `middleware` method:

```rust
use laravel::queue::MiddlewareGroup;

pub fn external_api() -> MiddlewareGroup {
    MiddlewareGroup::new().with(wait_for_maintenance).with(release_on_error)
}
```

The job's [`timeout`](#job-options) covers its middleware and `handle` together. Middleware run wherever the job runs, including the `sync` connection and [test attempts](#testing-a-job).

<a name="job-chains"></a>
## Job chains

A chain is a list of jobs that run one after another. Each job is dispatched only after the one before it succeeds, so if one fails, the rest don't run. Pass the jobs to `queue::chain` as a tuple, in order, and await it:

```rust
use laravel::queue;
use laravel::routing::Params;

pub async fn publish(Params(podcast_id): Params<i64>) -> laravel::Result<Redirect> {
    queue::chain((
        ProcessPodcast { podcast_id },
        OptimizePodcast { podcast_id },
        ReleasePodcast { podcast_id },
    ))
    .await?;

    Ok(Redirect::back())
}
```

`queue::chain` also takes a single job or an iterator of jobs of one type, and `then` adds more. Build a chain in steps when you only know its jobs at runtime:

```rust
let podcast = Podcast::find_or_fail(podcast_id).await?;

let mut chain = queue::chain(ProcessPodcast { podcast_id });

if !podcast.transcribed {
    chain = chain.then(TranscribePodcast { podcast_id });
}

chain.then(ReleasePodcast { podcast_id }).await?;
```

Each job keeps its own [options](#job-options), so it's retried on its own before the chain continues. A job that [releases itself](#releasing-deleting-and-failing) holds up the chain until it runs again and succeeds, and a job that deletes itself lets the chain continue.

By default, each job goes where its own dispatch would go. To send every job in the chain to one connection and queue, call `on_connection` and `on_queue`. `delay` delays the first job:

```rust
queue::chain((ProcessPodcast { podcast_id }, OptimizePodcast { podcast_id }))
    .on_connection("redis")
    .on_queue("podcasts")
    .await?;
```

Make each job in a chain safe to run twice. If a job succeeds but the worker can't dispatch the next one, the job is retried.

<a name="adding-jobs-to-the-chain"></a>
### Adding jobs to the chain

A running job may add jobs to its chain through its [`&Attempt`](#inside-a-job). `prepend_to_chain` runs a job next, and `append_to_chain` runs a job at the end of the chain:

```rust
use laravel::queue::{Attempt, job};

#[job]
impl ProcessPodcast {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // ...

        // Run next...
        attempt.prepend_to_chain(TranscribePodcast { podcast_id: self.podcast_id });

        // Run at the end of the chain...
        attempt.append_to_chain(NotifyHosts { podcast_id: self.podcast_id });

        Ok(())
    }
}
```

The added jobs join the chain only if the job succeeds or deletes itself. A job that isn't in a chain may add jobs too, and they start a new chain.

<a name="callbacks"></a>
<a name="chain-failures"></a>
### Chain failures

When a job in a chain fails for good, the rest of the chain doesn't run. To respond, pass a callback to the chain's `catch`:

```rust
queue::chain((ProcessPodcast { podcast_id }, OptimizePodcast { podcast_id }))
    .catch(PodcastFailed { podcast_id })
    .await?;
```

A callback is like a job: a struct that derives `Serialize` and `Deserialize`, because the chain stores it until it's needed. Mark its `impl` with `#[callback]`, and give it a `catch` method, which takes the failed job's error:

```rust
use laravel::container::Inject;
use laravel::queue::callback;

use crate::services::Podcasts;

#[derive(Serialize, Deserialize)]
pub struct PodcastFailed {
    pub podcast_id: i64,
}

#[callback]
impl PodcastFailed {
    async fn catch(self, error: &laravel::Error, podcasts: Inject<Podcasts>) -> laravel::Result<()> {
        podcasts.mark_failed(self.podcast_id, &error.to_string()).await
    }
}
```

The worker calls `catch` straight away, before the failed job's [`failed` hook](#handling-failures). A callback isn't queued, so it isn't retried. If it fails, its error goes to your exception reporting. For work that must happen, or that takes a while, dispatch a job from the callback.

If you [retry the failed job](#failed-jobs) and the retry succeeds, the chain continues after it.

<a name="job-batches"></a>
## Job batches

A batch is a group of jobs that run in parallel on your workers, and that you track as one. When the batch's jobs have run, the worker calls the callbacks you gave the batch, such as one that marks an import as complete. Pass the jobs to `queue::batch` and await it. This handler splits an import into three jobs:

```rust
use laravel::queue;
use laravel::routing::Params;

pub async fn start(Params(import_id): Params<i64>) -> laravel::Result<Redirect> {
    let batch_id = queue::batch([
        ImportCsv { import_id, rows: 1..=100 },
        ImportCsv { import_id, rows: 101..=200 },
        ImportCsv { import_id, rows: 201..=300 },
    ])
    .name("Import CSV")
    .then(ImportFinished { import_id })
    .catch(ImportFinished { import_id })
    .await?;

    Ok(Redirect::to(format!("/imports/{import_id}/batches/{batch_id}")))
}
```

`queue::batch` takes an iterator of jobs of one type, or a tuple of jobs of different types. Awaiting dispatches every job and returns the batch's `BatchId`, which you may use to [check its progress](#inspecting-batches). The jobs may finish in any order. To send every job to one connection and queue, call `on_connection` and `on_queue`.

<a name="the-batches-tables"></a>
### The batches tables

Batches keep their progress in two database tables, which the skeleton doesn't create. Create them in a [migration](migrations.md) before you dispatch a batch:

```rust
// database/migrations/2026_01_01_000000_create_job_batches_tables.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("job_batches", |table| {
            table.string("id").length(36).primary();
            table.string("name").nullable();
            table.integer("total_jobs");
            table.integer("pending_jobs");
            table.integer("failed_jobs");
            table.long_text("options");
            table.big_integer("created_at");
            table.big_integer("cancelled_at").nullable();
            table.big_integer("finished_at").nullable();
        })
        .await?;

    tx.schema()
        .create("job_batch_jobs", |table| {
            table.string("batch_id").length(36);
            table.string("job_id").length(36);
            table.string("status").length(16);

            table.primary(["batch_id", "job_id"]);
        })
        .await
}
```

The tables are on your default database connection, whichever queue connection runs the batch's jobs, so batches need a database feature.

<a name="batch-callbacks"></a>
### Batch callbacks

A batch takes [callbacks](#chain-failures) for three points. The worker calls each callback's method of the same name:

| Method | The worker calls it | It may take |
| --- | --- | --- |
| `then` | When every job has succeeded | `&Batch` |
| `catch` | When the first job fails for good | `&Batch` and `&laravel::Error` |
| `finally` | When every job has run, whether it succeeded, failed, or was skipped | `&Batch` |

This callback marks the import as complete, or as failed:

```rust
use laravel::container::Inject;
use laravel::queue::{Batch, callback};

use crate::services::Imports;

#[derive(Serialize, Deserialize)]
pub struct ImportFinished {
    pub import_id: i64,
}

#[callback]
impl ImportFinished {
    async fn then(self, batch: &Batch, imports: Inject<Imports>) -> laravel::Result<()> {
        imports.complete(self.import_id, batch.total_jobs()).await
    }

    async fn catch(self, error: &laravel::Error, imports: Inject<Imports>) -> laravel::Result<()> {
        imports.fail(self.import_id, &error.to_string()).await
    }
}
```

The `&Batch` shows the batch as it is when the worker calls the callback. You may call `then`, `catch`, and `finally` more than once to add more callbacks.

For a callback with one action, you may put `#[callback]` on an async function instead. Its owned arguments, such as `import_id`, are stored with the batch, and the worker passes the rest:

```rust
#[callback]
async fn finish_import(import_id: i64, batch: &Batch, imports: Inject<Imports>) -> laravel::Result<()> {
    imports.complete(import_id, batch.total_jobs()).await
}

queue::batch(jobs).then(finish_import(import_id)).await?;
```

<a name="chains-and-batches"></a>
### Chains and batches

A batch may hold [chains](#job-chains). Each chain's jobs run one after another, in parallel with the batch's other jobs:

```rust
queue::batch((
    queue::chain(ReleasePodcast { podcast_id: 1 }).then(SendReleaseNotification { podcast_id: 1 }),
    queue::chain(ReleasePodcast { podcast_id: 2 }).then(SendReleaseNotification { podcast_id: 2 }),
))
.then(ReleaseFinished)
.await?;
```

A batch may also be a step of a chain. The chain continues when every job of the batch has run:

```rust
queue::chain(FlushPodcastCache)
    .then(queue::batch([ReleasePodcast { podcast_id: 1 }, ReleasePodcast { podcast_id: 2 }]))
    .then(queue::batch([SendReleaseNotification { podcast_id: 1 }, SendReleaseNotification { podcast_id: 2 }]))
    .await?;
```

If the batch is cancelled, such as when one of its jobs fails, the chain stops there.

<a name="adding-jobs-and-cancelling-batches"></a>
### Adding jobs and cancelling batches

A job of a batch may add jobs to its batch through its [`&Attempt`](#inside-a-job). For a large import, a few loader jobs may add the rest, rather than the handler building every job up front:

```rust
use laravel::queue::{Attempt, job};

#[job]
impl LoadContacts {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let contacts = self.load_contacts().await?;

        attempt.add_to_batch(contacts.into_iter().map(|contact| ImportContact { contact }));

        Ok(())
    }
}
```

The batch waits for the added jobs before it finishes. To cancel the batch, call `attempt.cancel_batch()`. The batch's jobs that haven't run yet are skipped, and its `then` callbacks never run. Outside a job, call `queue::cancel_batch(batch_id).await?`.

<a name="inspecting-batches"></a>
### Inspecting batches

`queue::find_batch` reads a batch by its ID, so you may show its progress. It returns `None` if the batch doesn't exist:

```rust
use laravel::queue::{self, Batch, BatchId};
use laravel::routing::Params;

pub async fn show(Params(batch_id): Params<BatchId>) -> laravel::Result<Json<Batch>> {
    let batch = queue::find_batch(batch_id).await?.or_abort(404)?;

    Ok(Json(batch))
}
```

A `Batch` serializes to JSON, so a route may return it. Its methods include `progress`, a percentage from 0 to 100, as well as `total_jobs`, `pending_jobs`, `failed_jobs`, `is_finished`, and `is_cancelled`.

<a name="batch-failures"></a>
### Batch failures

When a job of a batch fails for good, the batch is cancelled. The worker calls its `catch` callbacks, and skips the jobs that haven't run yet. To keep a batch running after a failure, call `allow_failures`:

```rust
queue::batch(jobs).allow_failures().catch(ImportFinished { import_id }).await?;
```

A batch that allows failures calls its `catch` callbacks after its first failure, and calls its `then` callbacks only once a retry of each failed job succeeds. To retry every failed job of a batch, pass the batch's ID to `queue:retry-batch`. A batch that doesn't allow failures was cancelled at its first failure, so it can't be retried this way:

```shell
cargo run -- queue:retry-batch 0199f3c2-5b8d-7f3e-9a16-2d4b8e0c7f53
```

A retried job may add jobs to the finished batch, or continue its chain. The batch isn't finished again until those jobs have run, and then it calls its `finally` callbacks a second time. Write `finally` callbacks so that running them twice is safe.

<a name="pruning-batches"></a>
### Pruning batches

The batches tables keep every batch until you delete it. `queue:prune-batches` deletes the batches that finished more than 24 hours ago. Use `--hours` to keep them longer, and [schedule](scheduling.md) the command to run daily in `src/console/mod.rs`:

```rust
use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("queue:prune-batches").args(["--hours=48"]).daily();
}
```

`--unfinished=N` also deletes unfinished batches created more than N hours ago, and `--cancelled=N` does the same for cancelled batches. Delete an unfinished batch only when you've given up on it, because its callbacks will never run.

<a name="running-the-worker"></a>
## Running the worker

The `queue:work` command starts a worker, which runs jobs as they become available:

```shell
cargo run -- queue:work
```

The worker keeps running until you stop it. After each run of a job, it prints the job's name, how the run ended, and how long it took:

```text
◆ app::jobs::ProcessPodcast  412.4ms
▲ app::jobs::SendInvoice retrying  18.2ms
  the payment service timed out
```

The worker runs the code it was compiled with, so restart it after you change your code. In development, the skeleton's `npm run dev` runs a worker alongside the server, and restarts both when your code changes.

<a name="worker-options"></a>
### Worker options

By default, the worker works the default connection's queue. You may name another connection, or list the queues to work in priority order. With several queues, the worker takes a job from `default` only when `high` is empty:

```shell
cargo run -- queue:work redis
cargo run -- queue:work --queue=high,default
```

| Option | Meaning | Default |
| --- | --- | --- |
| `[connection]` | The connection to work | The default connection |
| `--queue=high,default` | The queues to work, in priority order | The connection's queue |
| `--concurrency=4` | How many jobs to run at the same time | `1` |
| `--sleep=3` | How many seconds to wait before checking again when no job is available | `3` |
| `--max-jobs=1000` | Stop after this many jobs | No limit |
| `--max-time=3600` | Stop after this many seconds | No limit |
| `--stop-when-empty` | Stop once the queues are empty | Off |

Before it stops, the worker waits for the jobs it's running to finish.

<a name="running-jobs-at-the-same-time"></a>
### Running jobs at the same time

To run more than one job at a time, raise `--concurrency`:

```shell
cargo run -- queue:work --concurrency=8
```

The jobs share one process, so concurrency suits jobs that wait on the network or the database. Run code that blocks the thread, such as image processing, in [`task::spawn_blocking`](tasks.md#blocking-work), or it stalls the other jobs. You may also run several workers, on one server or many. Only one worker takes each job.

<a name="running-workers-in-production"></a>
### Running workers in production

In production, run the worker under a process manager, such as systemd or Supervisor, that starts it again when it exits:

```ini
# /etc/systemd/system/app-worker.service
[Unit]
Description=Queue worker
After=network.target

[Service]
WorkingDirectory=/srv/app
ExecStart=/srv/app/app queue:work --concurrency=4
Restart=always
KillSignal=SIGTERM
TimeoutStopSec=150

[Install]
WantedBy=multi-user.target
```

On `SIGTERM`, the worker stops taking jobs and waits for its running jobs to finish. Set the process manager's stop timeout to more than twice your longest job's `timeout`, so that a job that times out on its last try still has time to run its `failed` hook.

If a worker is killed, or its server shuts down, another worker takes its jobs about a minute later. The interrupted run counts as one of the job's tries.

<a name="restarting-workers"></a>
### Restarting workers

Workers keep running the code they started with, so restart them on each deploy. The `queue:restart` command tells every worker to finish its running jobs and exit, and your process manager then starts it again with the new code:

```shell
cargo run -- queue:restart
```

The command reaches the workers through your default [cache](cache.md) store, so use a store that every worker can reach, such as `database` or `redis`.

<a name="pausing-queues"></a>
### Pausing queues

To stop workers from taking a queue's jobs without stopping the workers, such as during maintenance, pause the queue. Name the connection and the queue, or only the queue to use the default connection:

```shell
cargo run -- queue:pause database:emails
cargo run -- queue:pause emails
```

The workers finish the jobs they're running, then leave the paused queue's jobs waiting. To resume the queue, run `queue:continue`:

```shell
cargo run -- queue:continue database:emails
```

`queue:pause --all` pauses every queue on every connection, and `queue:continue --all` resumes them. Pauses are kept in your default cache store, as restarts are.

<a name="counting-jobs"></a>
### Counting jobs

To see how far behind your workers are, count a queue's jobs with the queue manager's `sizes` method, such as in a scheduled task that alerts you when a queue backs up:

```rust
use laravel::queue;

if let Some(sizes) = queue::manager().sizes("database", "emails").await? {
    tracing::info!(pending = sizes.pending, running = sizes.reserved, total = sizes.total(), "emails");
}
```

`pending` counts the jobs a worker can take now, `delayed` the jobs waiting out a delay, and `reserved` the jobs that workers are running. `sizes` returns `None` for a driver that can't count its jobs. On SQS, the counts are estimates.

<a name="failed-jobs"></a>
## Failed jobs

Things don't always go as planned. When a job fails for good, the worker keeps it in the `failed_jobs` table. The `queue:failed` command lists those jobs, the most recent first:

```shell
cargo run -- queue:failed
```

To run a failed job again, pass its ID to `queue:retry`, or pass `all` to retry every failed job. The job goes back onto its connection and queue with all its tries:

```shell
cargo run -- queue:retry 0199f3c2-5b8d-7f3e-9a16-2d4b8e0c7f53
cargo run -- queue:retry all
```

To delete a failed job, pass its ID to `queue:forget`. `queue:flush` deletes every failed job, or with `--hours=48`, only the jobs that failed more than 48 hours ago. You may schedule it to keep the table small.

To delete the jobs waiting on a queue, use `queue:clear`, which takes a connection and a `--queue`:

```shell
cargo run -- queue:clear redis --queue=emails
```

<a name="events"></a>
## Events

The worker dispatches [events](events.md) as it runs jobs. `JobProcessed` follows each run of a job, with how it ended and how long it took. `JobFailed` follows a job that fails for good, with its error. Both are in `laravel::queue::events`. This listener posts to Slack when a job fails:

```rust
use laravel::container::Inject;
use laravel::event::{Event, listener};
use laravel::queue::JobTimedOut;
use laravel::queue::events::JobFailed;

use crate::services::Slack;

#[listener]
async fn alert_on_failure(event: Event<JobFailed>, slack: Inject<Slack>) -> laravel::Result<()> {
    if event.error.is::<JobTimedOut>() {
        return slack.post(format!("{} timed out", event.job.name)).await;
    }

    slack.post(format!("{} failed: {}", event.job.name, event.error)).await
}
```

The `sync` connection and `dispatch_sync` don't dispatch these events.

<a name="writing-a-driver"></a>
## Writing a driver

A package may keep jobs somewhere else, such as Beanstalkd, by adding a driver. A driver implements the `Driver` trait, which pushes and reserves jobs, and the `ReservedJob` trait, which deletes or releases a job that a worker reserved. The worker handles retries, timeouts, and failed jobs, so a driver only stores jobs and hands them out. The `Driver` trait's Rustdoc shows a full example and the rules each method follows.

Register the driver by name in your service provider's `register` method:

```rust
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

impl ServiceProvider for BeanstalkdServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.queue().extend("beanstalkd", async |_app, definition| {
            let settings = definition.settings::<BeanstalkdSettings>()?;

            BeanstalkdDriver::connect(&settings.host).await
        });
    }
}
```

Then point a connection at it in `src/config/queue.rs`, with settings of the driver's own type if it needs any:

```rust
use laravel::config::queue::ConnectionConfig;

queue.add_connection(
    "beanstalkd",
    ConnectionConfig::custom("beanstalkd").queue("emails").settings(BeanstalkdSettings { host: "127.0.0.1:11300".into() }),
);
```

<a name="testing"></a>
## Testing

When testing code that dispatches jobs, you'll usually want to check that the job was dispatched without running it, then test the job on its own. Tests use the `sync` connection, so jobs that you don't fake run as soon as they're dispatched.

<a name="faking-the-queue"></a>
### Faking the queue

Call `queue::fake()` to record dispatched jobs without pushing or running them, then make assertions on the handle it returns:

```rust
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn uploading_a_podcast_queues_it_for_processing(app: Application) {
    let queue = queue::fake();

    app.post("/podcasts").json(json!({ "title": "Episode 1" })).await.assert_redirect();

    queue.assert_pushed::<ProcessPodcast>();
    queue.assert_pushed_times::<ProcessPodcast>(1);
    queue.assert_pushed_where::<ProcessPodcast>(|job| job.podcast_id == 1 && job.queue() == "podcasts");
}
```

The predicate receives the job, along with its `id()`, `connection()`, `queue()`, and `delay()`. `delay()` compares equal to a span, as in `job.delay() == 10.minutes()`. The fake also has `assert_not_pushed::<T>()`, `assert_not_pushed_where`, and `assert_nothing_pushed()`.

The fake records jobs dispatched inside a transaction once it commits. It stores each job and reads it back, as the queue would, so a job that doesn't survive serialization fails the test.

To fake only some jobs, select them with `only`, or fake every job except some with `except`. The others are dispatched as usual:

```rust
let queue = queue::fake().only::<ProcessPodcast>();
let queue = queue::fake().except::<SendInvoice>();
```

The fake stays active while its handle is alive.

<a name="testing-a-job"></a>
### Testing a job

To test a job's `handle`, run one attempt with `app.job(..)`, and assert how it ended:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn busy_processors_release_podcasts(app: Application) {
    app.swap(AudioProcessor::busy());

    app.job(ProcessPodcast { podcast_id: 42 })
        .await
        .assert_released_after(30.seconds());
}
```

The job runs through its [middleware](#job-middleware), as a worker would run it. `attempt(n)` sets the run number that `attempt.number()` reports. The result has `assert_succeeded`, `assert_released`, `assert_released_after`, `assert_deleted`, `assert_failed`, and `assert_failed_with::<E>()`, which checks the error's type. A test attempt doesn't retry the job or run its `failed` hook.

<a name="testing-chains"></a>
### Testing chains

The [queue fake](#faking-the-queue) records the first job of a chain, together with the rest of the chain. `assert_chained` takes the chain's job types as a tuple, in order:

```rust
let queue = queue::fake();

app.post("/orders/42/ship").await.assert_redirect();

queue.assert_chained::<(ShipOrder, RecordShipment, UpdateInventory)>();
```

To check the data of the chained jobs, call `chain()` on the job in `assert_pushed_where`. Its `get::<T>(index)` reads the job at that position:

```rust
queue.assert_pushed_where::<ShipOrder>(|job| {
    job.chain().get::<RecordShipment>(0).is_some_and(|next| next.order_id == 42)
});
```

To test a job that [adds to its chain](#adding-jobs-to-the-chain), run it with [`app.job(..)`](#testing-a-job). The result's `chain()` lists the jobs it added, without running them:

```rust
let result = app.job(ProcessPodcast { podcast_id: 42 }).await;

result.assert_succeeded();
assert_eq!(result.chain().names(), [TranscribePodcast::NAME]);
```

<a name="testing-batches"></a>
<a name="testing-callbacks"></a>
### Testing batches

The [queue fake](#faking-the-queue) records each batch you dispatch, without storing it or running its jobs. Assert on the batch with `assert_batched`:

```rust
let queue = queue::fake();

app.post("/imports").json(json!({ "file": "contacts.csv" })).await.assert_redirect();

queue.assert_batched(|batch| {
    batch.name() == Some("Import CSV")
        && batch.jobs().len() == 3
        && batch.jobs().get::<ImportCsv>(0).is_some_and(|job| job.rows == (1..=100))
});
```

The predicate's batch also has `then()`, `catch()`, and `finally()`, which list its callbacks, and `allows_failures()`. `queue.assert_nothing_batched()` checks that no batch was dispatched.

The fake doesn't call the batch's callbacks, so test a callback on its own with `app.callback`, and await the method to call. The callback gets a batch of one job, as it would look at that point, and `total_jobs`, `failed_jobs`, and similar methods change it:

```rust
app.callback(ImportFinished { import_id: 7 }).total_jobs(3).then().await?;
```

To test a job that adds jobs to its batch or cancels it, run it with `app.job(..).in_batch()`. The result's `added_to_batch()` lists the jobs it added, and `assert_batch_cancelled()` checks that it cancelled the batch.

<a name="testing-the-worker"></a>
### Testing the worker

To test jobs end to end, create the jobs table in your test database, dispatch jobs to the `database` connection, and run the worker until the queue is empty:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn imported_podcasts_are_processed(app: Application) -> laravel::Result<()> {
    ProcessPodcast { podcast_id: 42 }.dispatch().on_connection("database").await?;

    app.command("queue:work database --stop-when-empty").await.assert_successful();

    Ok(())
}
```

The worker reads the application's clock, so after a failure you may [travel](testing.md#time-travel) past the job's backoff and run the worker again.

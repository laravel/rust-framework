# Queues

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [The jobs table](#the-jobs-table)
    - [The failed jobs table](#the-failed-jobs-table)
    - [The batches tables](#the-batches-tables)
    - [Redis](#redis)
    - [Amazon SQS](#amazon-sqs)
    - [Laravel Cloud](#laravel-cloud)
- [Creating jobs](#creating-jobs)
    - [Job options](#job-options)
    - [Job names](#job-names)
- [Dispatching jobs](#dispatching-jobs)
    - [Connections, queues, and delays](#connections-queues-and-delays)
    - [Database transactions](#database-transactions)
    - [Running a job straight away](#running-a-job-straight-away)
    - [Dispatching jobs in bulk](#dispatching-jobs-in-bulk)
    - [Debounced jobs](#debounced-jobs)
- [Callbacks](#callbacks)
- [Job chains](#job-chains)
    - [Chain connection and queue](#chain-connection-and-queue)
    - [Adding jobs to the chain](#adding-jobs-to-the-chain)
    - [Chain failures](#chain-failures)
- [Job batches](#job-batches)
    - [Batch callbacks](#batch-callbacks)
    - [Batch failures](#batch-failures)
    - [Chains and batches](#chains-and-batches)
    - [Adding jobs and cancelling batches](#adding-jobs-and-cancelling-batches)
    - [Inspecting batches](#inspecting-batches)
    - [Pruning batches](#pruning-batches)
- [Inside a job](#inside-a-job)
    - [Releasing, deleting, and failing](#releasing-deleting-and-failing)
    - [Handling failures](#handling-failures)
- [Job middleware](#job-middleware)
    - [Defining middleware](#defining-middleware)
    - [Assigning middleware to jobs](#assigning-middleware-to-jobs)
    - [Middleware parameters](#middleware-parameters)
    - [Middleware are types](#middleware-are-types)
    - [Rate limiting jobs](#rate-limiting-jobs)
- [Running the worker](#running-the-worker)
    - [Worker options](#worker-options)
    - [Running jobs at the same time](#running-jobs-at-the-same-time)
    - [Running workers in production](#running-workers-in-production)
    - [Restarting workers](#restarting-workers)
    - [Pausing queues](#pausing-queues)
    - [Counting jobs](#counting-jobs)
- [How jobs are retried](#how-jobs-are-retried)
- [Failed jobs](#failed-jobs)
- [Events](#events)
- [Writing a driver](#writing-a-driver)
- [Testing](#testing)
    - [Faking the queue](#faking-the-queue)
    - [Testing a job](#testing-a-job)
    - [Testing chains](#testing-chains)
    - [Testing batches](#testing-batches)
    - [Testing callbacks](#testing-callbacks)
    - [Testing the worker](#testing-the-worker)
- [Current scope](#current-scope)

<a name="introduction"></a>
## Introduction

Some work is too slow to do while a user waits for a response, like transcoding an uploaded podcast or sending a batch of emails. Queues let you hand that work off as a job, which a worker runs later.

In Laravel Omega, a job is a plain struct whose fields are the job's data, with an async `handle` method that does the work. Marking the struct's `impl` with `#[job]` lets you dispatch it:

```rust
ProcessPodcast { podcast_id: podcast.id }.dispatch().await?;
```

A job is stored as JSON until a worker runs it, so it carries IDs and other plain data rather than connections or open files. Start a worker with the `queue:work` command:

```shell
cargo run -- queue:work
```

<a name="configuration"></a>
## Configuration

The queue's configuration names the default connection and the connections themselves. Each connection uses a driver, and you set the defaults with these environment variables:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `QUEUE_CONNECTION` | `database` |
| `connections["database"]` connection | `DB_QUEUE_CONNECTION` | the default database connection |
| `connections["database"]` table | `DB_QUEUE_TABLE` | `jobs` |
| `connections["database"]` queue | `DB_QUEUE` | `default` |
| `connections["redis"]` connection | `REDIS_QUEUE_CONNECTION` | `default` |
| `connections["redis"]` queue | `REDIS_QUEUE` | `default` |
| `connections["sqs"]` | `AWS_DEFAULT_REGION`, `SQS_PREFIX`, `SQS_SUFFIX`, `SQS_QUEUE`, and the AWS credentials | See [Amazon SQS](#amazon-sqs) |
| `connections["cloud"]` | `LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG`, which Laravel Cloud sets | See [Laravel Cloud](#laravel-cloud) |
| `failed` connection | `DB_QUEUE_FAILED_CONNECTION` | the default database connection |
| `failed` table | `DB_QUEUE_FAILED_TABLE` | `failed_jobs` |

Laravel Omega defines `database`, `redis`, `sqs`, `sync`, and `discard` connections by default, and a `cloud` connection on Laravel Cloud. As with [cache stores](cache.md#configuration), you choose the names, and several connections can use the same driver with different settings. The skeleton defines its connections in `src/config/queue.rs`, where you can add your own:

```rust
use laravel::config::Env;
use laravel::config::queue::{ConnectionConfig, DatabaseQueue, Queue, RedisQueue, SqsQueue};

pub fn config(env: &Env) -> Queue {
    let mut queue = Queue::from_env(env);

    queue.add_connection("database", DatabaseQueue::from_env(env));
    queue.add_connection("redis", RedisQueue::from_env(env));
    queue.add_connection("sqs", SqsQueue::from_env(env));
    queue.add_connection("sync", ConnectionConfig::Sync);
    queue.add_connection("discard", ConnectionConfig::Discard);

    queue.add_connection("reports", DatabaseQueue::new().connection("reporting").table("report_jobs").queue("reports"));

    queue
}
```

`DatabaseQueue::new()` uses the default database connection, the `jobs` table, and the `default` queue. The `connection`, `table`, and `queue` methods change these settings, and `DatabaseQueue::from_env` reads them from the `DB_QUEUE_*` variables above. `add_connection` replaces any connection with the same name.

`queue.failed` says where [failed jobs](#failed-jobs) are kept. It defaults to the `failed_jobs` table on the default database connection. To keep them in another table, set `queue.failed` in the same file. To discard them, set it to `FailedJobs::Discard`:

```rust
use laravel::config::queue::{DatabaseFailedJobs, FailedJobs};

// Keep failed jobs in another table...
queue.failed = DatabaseFailedJobs::new().connection("reporting").table("failed_report_jobs").into();

// Or discard them...
queue.failed = FailedJobs::Discard;
```

> [!NOTE]
> The default connection must exist, and a connection using a [driver of your own](#writing-a-driver) needs that driver registered. The table names of database connections and of failed jobs can contain only letters, digits, underscores, and a schema qualifier. Otherwise, the application stops before it serves a request or runs a command. Connections don't open their backend until a job is pushed or a worker starts, so an unreachable database, Redis server, or SQS endpoint never stops the application from booting.

<a name="drivers"></a>
### Drivers

| Driver | Keeps jobs |
| --- | --- |
| `database` | In a table, through a [database connection](database.md), for [`queue:work`](#running-the-worker) to run. Every process and server that uses the table shares the jobs. |
| `redis` | In [Redis](#redis), through a [Redis connection](redis.md), for `queue:work` to run. Needs the `redis` feature. |
| `sqs` | In [Amazon SQS](#amazon-sqs) queues, for `queue:work` to run. Needs the `sqs` feature. |
| `cloud` | In [Laravel Cloud's managed queues](#laravel-cloud), for `queue:work` to run. Needs the `sqs` feature. |
| `sync` | Nowhere. Each job runs as it's dispatched, in the dispatching process, and its error is returned from the dispatch. |
| `discard` | Nowhere. Each job is discarded. |

The `database` driver needs one of the [database driver features](database.md#drivers), the `redis` driver needs the `redis` feature, and the `sqs` and `cloud` drivers need the `sqs` feature. Without them, dispatching to the connection returns an error that names the feature. Packages can add more drivers, as [Writing a driver](#writing-a-driver) shows.

The `sync` connection is useful for tests and local development, since jobs run without a worker. To turn queued work off, set `QUEUE_CONNECTION=discard`.

<a name="the-jobs-table"></a>
### The jobs table

The `database` driver needs a table, and Laravel Omega doesn't create it for you. Create the table with the schema for your database. If you changed `DB_QUEUE_TABLE`, use your table name:

```sql
-- SQLite
CREATE TABLE jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    queue VARCHAR(255) NOT NULL,
    payload TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    reserved_at BIGINT,
    available_at BIGINT NOT NULL,
    created_at BIGINT NOT NULL
);
CREATE INDEX jobs_queue_index ON jobs (queue);
```

```sql
-- PostgreSQL
CREATE TABLE jobs (
    id BIGSERIAL PRIMARY KEY,
    queue VARCHAR(255) NOT NULL,
    payload TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    reserved_at BIGINT,
    available_at BIGINT NOT NULL,
    created_at BIGINT NOT NULL
);
CREATE INDEX jobs_queue_index ON jobs (queue);
```

```sql
-- MySQL and MariaDB
CREATE TABLE jobs (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    queue VARCHAR(255) NOT NULL,
    payload LONGTEXT NOT NULL,
    attempts INT NOT NULL DEFAULT 0,
    reserved_at BIGINT NULL,
    available_at BIGINT NOT NULL,
    created_at BIGINT NOT NULL,
    INDEX jobs_queue_index (queue)
);
```

`attempts` counts how many times a worker has taken the job. While a worker runs the job, it renews `reserved_at` every 15 seconds. Otherwise `reserved_at` is `NULL`. Times are Unix timestamps in seconds, on the application's clock, so [time travel](testing.md#time-travel) in tests moves them too. A connection without its own database `connection` uses whichever connection is the default when the job is pushed, so a scoped default from [`db::using_connection`](database.md#scoped-default-connections) applies to it.

<a name="the-failed-jobs-table"></a>
### The failed jobs table

When a job fails for good, the worker moves it to the failed jobs table, so you can [retry it](#failed-jobs) later. Create this table too, with your table name if you changed `DB_QUEUE_FAILED_TABLE`:

```sql
-- SQLite
CREATE TABLE failed_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id VARCHAR(36) NOT NULL UNIQUE,
    connection VARCHAR(255) NOT NULL,
    queue VARCHAR(255) NOT NULL,
    payload TEXT NOT NULL,
    error TEXT NOT NULL,
    failed_at BIGINT NOT NULL
);
```

```sql
-- PostgreSQL
CREATE TABLE failed_jobs (
    id BIGSERIAL PRIMARY KEY,
    job_id VARCHAR(36) NOT NULL UNIQUE,
    connection VARCHAR(255) NOT NULL,
    queue VARCHAR(255) NOT NULL,
    payload TEXT NOT NULL,
    error TEXT NOT NULL,
    failed_at BIGINT NOT NULL
);
```

```sql
-- MySQL and MariaDB
CREATE TABLE failed_jobs (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    job_id VARCHAR(36) NOT NULL UNIQUE,
    connection VARCHAR(255) NOT NULL,
    queue VARCHAR(255) NOT NULL,
    payload LONGTEXT NOT NULL,
    error LONGTEXT NOT NULL,
    failed_at BIGINT NOT NULL
);
```

`job_id` is the `JobId` the dispatch returned, and `error` is the error the job failed with. If this table is missing when a job fails for good, the worker reports that it couldn't keep the job, and the job is lost.

<a name="the-batches-tables"></a>
### The batches tables

[Batches](#job-batches) keep their state in two tables: `job_batches` has a row for each batch, and `job_batch_jobs` has a row for each job of a batch. Create both tables if you use batches:

```sql
-- SQLite and PostgreSQL
CREATE TABLE job_batches (
    id VARCHAR(36) PRIMARY KEY,
    name VARCHAR(255),
    total_jobs INTEGER NOT NULL,
    pending_jobs INTEGER NOT NULL,
    failed_jobs INTEGER NOT NULL,
    options TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    cancelled_at BIGINT,
    finished_at BIGINT
);
CREATE TABLE job_batch_jobs (
    batch_id VARCHAR(36) NOT NULL,
    job_id VARCHAR(36) NOT NULL,
    status VARCHAR(16) NOT NULL,
    PRIMARY KEY (batch_id, job_id)
);
```

```sql
-- MySQL and MariaDB
CREATE TABLE job_batches (
    id VARCHAR(36) PRIMARY KEY,
    name VARCHAR(255) NULL,
    total_jobs INT NOT NULL,
    pending_jobs INT NOT NULL,
    failed_jobs INT NOT NULL,
    options LONGTEXT NOT NULL,
    created_at BIGINT NOT NULL,
    cancelled_at BIGINT NULL,
    finished_at BIGINT NULL
);
CREATE TABLE job_batch_jobs (
    batch_id VARCHAR(36) NOT NULL,
    job_id VARCHAR(36) NOT NULL,
    status VARCHAR(16) NOT NULL,
    PRIMARY KEY (batch_id, job_id)
);
```

`options` holds the batch's connection, queue, and callbacks as JSON. A job's `status` is `pending`, `succeeded`, `failed`, or `skipped`. Times are Unix timestamps in seconds. The tables are on the default database connection. To use other tables, or another connection, set `queue.batches` in `src/config/queue.rs`:

```rust
use laravel::config::queue::DatabaseBatches;

queue.batches = DatabaseBatches::new().connection("reporting").table("report_batches").jobs_table("report_batch_jobs");
```

Batches need a database driver feature, whichever connection runs their jobs. To delete old batches, use [`queue:prune-batches`](#pruning-batches).

<a name="redis"></a>
### Redis

The `redis` driver keeps jobs in Redis, through one of your [Redis connections](redis.md). Enable Laravel Omega's `redis` feature in your `Cargo.toml`:

```toml
laravel-omega = { path = "../omega-framework", features = ["database-postgres", "redis"] }
```

The `redis` connection reads these variables:

| Variable | Meaning | Default |
| --- | --- | --- |
| `REDIS_QUEUE_CONNECTION` | The Redis connection | `default` |
| `REDIS_QUEUE` | The connection's default queue | `default` |

Keep jobs in a different Redis database from your cache store, because clearing the cache deletes every key in the cache's database. By default, the `default` connection uses database 0 and the `cache` connection uses database 1. If `REDIS_URL` names a database, both connections use it, so give the queue a connection of its own in `config.redis`.

In code, build a connection with `RedisQueue::new()` and its `connection`, `queue`, and `block_for` methods:

```rust
use std::time::Duration;

use laravel::config::queue::RedisQueue;

queue.add_connection("redis", RedisQueue::from_env(env).block_for(Duration::from_secs(5)));
```

Without `block_for`, a worker that finds no job sleeps for `--sleep` seconds before it checks again. With `block_for`, the worker waits up to that long for a job to be pushed, and takes the job as soon as it arrives. Each worker waits on a Redis connection of its own, so `block_for` doesn't work with a Redis Cluster. With `--stop-when-empty`, the worker waits up to `block_for` one last time before it stops.

The driver pushes, reserves, renews, releases, deletes, and clears jobs with Lua scripts. Redis runs each script without running other commands in between, so two workers never reserve the same job, and no job is left half moved. Jobs on Redis follow the same [retry rules](#how-jobs-are-retried) as jobs in a table:

- A reservation lasts a minute, and the worker renews it every 15 seconds while the job runs. If the reservation lapses, the next worker that checks the queue takes the job ahead of the available jobs.
- A job's attempt number counts every reservation, including the one that lapsed.
- A release or a retry waits out its delay, then puts the job at the back of its queue, as a new job would be.
- Times are on the application's clock, in milliseconds, so [time travel](testing.md#time-travel) in tests moves them.
- `queue:clear` deletes every job on the queue, including jobs that workers are running. Those workers leave the jobs alone when they finish.

A queue's keys start with `queues:{name}`, such as `queues:{emails}:delayed`. The braces keep a queue's keys on one node of a Redis Cluster. Laravel Omega writes keys without a prefix, so applications that share a Redis server need different databases. Failed jobs from a Redis connection go to the [failed jobs table](#the-failed-jobs-table), so the `redis` driver needs a database driver feature too, unless you set `queue.failed` to `FailedJobs::Discard`.

<a name="amazon-sqs"></a>
### Amazon SQS

The `sqs` driver keeps jobs in [Amazon SQS](https://aws.amazon.com/sqs/) queues. Enable Laravel Omega's `sqs` feature in your `Cargo.toml`:

```toml
laravel-omega = { path = "../omega-framework", features = ["database-postgres", "sqs"] }
```

The `sqs` connection reads these variables:

| Variable | Meaning | Default |
| --- | --- | --- |
| `AWS_DEFAULT_REGION` | The AWS region | The region the AWS SDK finds, such as `AWS_REGION` |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | An access key | The credentials the AWS SDK finds, such as an instance's or a container's role |
| `SQS_PREFIX` | The start of every queue's URL, as `https://sqs.us-east-1.amazonaws.com/123456789012` | Look each queue's URL up by its name |
| `SQS_SUFFIX` | Appended to every queue's name, such as `-production` | None |
| `SQS_QUEUE` | The connection's default queue | `default` |
| `AWS_ENDPOINT_URL_SQS` | Another SQS endpoint, such as a local emulator's | AWS's endpoint for the region |
| `SQS_OVERFLOW_ENABLED`, `SQS_OVERFLOW_STORE` | Whether payloads too large for SQS go into a cache store, and which store | Off, and the default store |

A queue's name selects an SQS queue. With a prefix, the queue `emails` on the connection above is `https://sqs.us-east-1.amazonaws.com/123456789012/emails-production`. The connection uses a queue name that's a full URL as it is. Laravel Omega doesn't create queues, so create them in SQS yourself. In code, build a connection with `SqsQueue::new()` and its `region`, `prefix`, `suffix`, `queue`, `endpoint`, `credentials`, and `overflow` methods:

```rust
use laravel::config::queue::SqsQueue;

queue.add_connection(
    "reports",
    SqsQueue::new().region("eu-west-1").prefix("https://sqs.eu-west-1.amazonaws.com/123456789012").queue("reports"),
);
```

Jobs on SQS follow the same [retry rules](#how-jobs-are-retried) as jobs in a table:

- A reservation is the message's visibility timeout. A worker receives a message for one minute, and resets that minute every 15 seconds while the job runs.
- A job's attempt number is how many times SQS has delivered its message. SQS keeps this count only approximately, so a job can occasionally run once more or once less than its `tries`.
- A release or a retry hides the message until its delay passes, so the job keeps its place and its attempt count. SQS hides a message for at most 12 hours, so a longer release delay or backoff ends after 12 hours.
- SQS can delay a new message for at most 15 minutes. For a longer dispatch delay, the message carries the time the job is due. A worker that receives the message earlier sends a new copy, delayed up to another 15 minutes, and deletes the one it received. The job runs once it's due, and the early copies don't count toward its `tries`.
- A worker receives with the queue's receive message wait time. Set it to up to 20 seconds to have an idle worker wait for a job on a long poll, instead of asking again after each `--sleep`.
- `queue:clear` purges the SQS queue. SQS allows one purge per queue each minute, and the count it prints is SQS's estimate.

Failed jobs from an SQS connection go to the [failed jobs table](#the-failed-jobs-table), like any other connection's, so the `sqs` driver needs a database driver feature too unless you set `queue.failed` to `FailedJobs::Discard`.

<a name="fifo-queues"></a>
#### FIFO queues

A queue whose name ends in `.fifo` is an SQS FIFO queue. With a suffix, the suffix goes before `.fifo`, so `orders.fifo` becomes `orders-production.fifo`. A FIFO queue keeps jobs in message groups and runs each group's jobs one at a time, in the order they were dispatched. Choose a job's group with `on_group`. Jobs dispatched without a group share one group named after the queue:

```rust
ShipOrder { order_id: 42 }.dispatch().on_queue("orders.fifo").on_group(format!("customer-{customer_id}")).await?;
```

A FIFO queue drops a job dispatched with the same deduplication ID as another in the last five minutes. Each job gets a unique ID unless you set one with `deduplication_id`, so a job dispatched twice runs twice by default:

```rust
ShipOrder { order_id: 42 }.dispatch().on_queue("orders.fifo").deduplication_id("ship-order-42").await?;
```

`queue:retry` gives a retried job a new deduplication ID, so the queue doesn't drop it.

A released or retried job keeps its place at the front of its group, and the jobs behind it wait for its next run. That keeps the group in order.

A FIFO queue can't delay a new message, and a delayed job would hold up every job behind it in its group. Dispatching a job with a `delay` to a FIFO queue therefore fails. Dispatch delayed jobs to a standard queue instead.

On a standard queue, `on_group` sets the message group that SQS uses to share the queue fairly between groups, and `deduplication_id` is ignored. Other drivers ignore both.

<a name="large-payloads"></a>
#### Large payloads

An SQS message holds at most 1 MiB, and dispatching a larger job fails. To dispatch larger jobs, enable overflow with `SQS_OVERFLOW_ENABLED=true`, or in code:

```rust
use laravel::config::queue::{SqsOverflow, SqsQueue};

queue.add_connection("exports", SqsQueue::new().queue("exports").overflow(SqsOverflow::new().store("redis")));
```

With overflow enabled, a payload too large for SQS goes into a [cache](cache.md) store, and the message carries its key. `SQS_OVERFLOW_STORE` names the store. Without it, overflow uses the default store. `SqsOverflow::always()` puts every payload in the cache. Use a store that all your processes share, such as `database` or `redis`.

The worker reads the payload from the cache, and deletes it from the cache when the job finishes or fails for good. The cache keeps each payload for 14 days after dispatch, the longest SQS keeps a message. A job that hasn't finished by then, such as one delayed longer, fails for good because its payload is gone.

<a name="laravel-cloud"></a>
### Laravel Cloud

On [Laravel Cloud](https://cloud.laravel.com), an application with managed queues gets a `cloud` connection without any configuration. Laravel Cloud describes the managed queues in `LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG`, and `Queue::from_env` reads them into the `cloud` connection. To use it for every job, set `QUEUE_CONNECTION=cloud`. The `cloud` driver needs the `sqs` feature.

Managed queues are SQS queues, so they behave as the [`sqs` driver](#amazon-sqs) describes, including [FIFO queues](#fifo-queues) and [large payloads](#large-payloads). Laravel Cloud's queue configuration can enable overflow. So can `CLOUD_QUEUE_OVERFLOW_ENABLED`, `CLOUD_QUEUE_OVERFLOW_STORE`, and `CLOUD_QUEUE_OVERFLOW_ALWAYS`.

Laravel Cloud can run its agent beside a worker for a single queue. The worker then takes jobs from the agent and reports each job's outcome back to it, and the agent manages the job's reservation in SQS. A worker for several queues, such as `--queue=high,default`, receives from SQS itself. If the agent can't be reached, or can't take a job's outcome, the worker finishes its running jobs and exits so Laravel Cloud can restart it.

The `cloud` connection reports each job to Laravel Cloud as it's queued, started, processed, released, and failed, and the dashboard shows these reports. When a job fails for good, Laravel Cloud keeps it instead of the [failed jobs table](#the-failed-jobs-table), and the dashboard can retry it. To retry a job, the dashboard runs `queue:retry` with a Laravel Cloud URL. Like the other failed jobs commands, `queue:retry` needs a database driver feature. The connection writes its reports to the socket that `LARAVEL_CLOUD_LOG_SOCKET` names, which Laravel Cloud sets. If the socket can't be reached, the connection drops the reports, and jobs run as usual.

<a name="creating-jobs"></a>
## Creating jobs

A job is a struct that derives Serde's `Serialize` and `Deserialize`, with `#[job]` on the `impl` that holds its `handle` method:

```rust
use laravel::container::Inject;
use laravel::queue::job;
use serde::{Deserialize, Serialize};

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

`handle` consumes the job and returns `()` or `laravel::Result<()>`. Besides `self`, it can take [services](container.md) as `Inject<T>`, [config sections](configuration.md#your-own-config-sections) as `Section<T>`, and an [`&Attempt`](#inside-a-job), in any order. The job's data belongs in its fields, so other arguments are a compile error. If a service isn't registered, the job fails with an error that names it.

Each job runs in its own fresh [application context](context.md), as a scheduled task does, so `config`, `resolve`, URLs, and `once` all work, with no HTTP request or session. The context starts with the [context values](context.md) of the code that dispatched the job. Values the job adds carry on to its `failed` hook, the [callbacks](#callbacks) it causes, and the next job in its [chain](#job-chains). The job's log lines carry a `job` span with its ID, name, connection, queue, and attempt number.

Put jobs in any module, such as `src/jobs/`, as long as the module is compiled. There's nothing to register. Jobs can't be generic, and the struct's `impl` can't be a trait impl.

<a name="job-options"></a>
### Job options

`#[job]` takes options for the job's queue and how it's retried:

```rust
#[job(queue = "podcasts", tries = 3, backoff = [10.seconds(), 1.minutes()], timeout = 2.minutes(), retry_for = 1.hours())]
impl ProcessPodcast {
    // ...
}
```

| Option | Meaning | Default |
| --- | --- | --- |
| `queue = "podcasts"` | The queue the job joins, unless its dispatch names another | The connection's queue |
| `tries = 3` | How many times the job may run, releases included | `1` |
| `max_errors = 2` | How many of those runs may fail. See [Limiting errors](#limiting-errors) | No limit besides `tries` |
| `backoff = 30.seconds()` | How long to wait before each retry. A list, such as `[10.seconds(), 1.minutes()]`, gives each retry its own wait, and the last one repeats | No wait |
| `timeout = 2.minutes()` | How long one attempt may run | 60 seconds |
| `retry_for = 1.hours()` | How long after its dispatch the job may keep being retried. Replaces `tries` | No limit |
| `debounce_for = 30.seconds()` | How long each dispatch waits. Only the latest dispatch with the same debounce ID runs. See [Debounced jobs](#debounced-jobs) | Not debounced |
| `max_wait = 2.minutes()` | How long a debounced job's dispatches may keep waiting. Needs `debounce_for` | No limit |
| `name = "podcasts.process"` | The name the job is stored under. See [Job names](#job-names) | The type's path |

Durations are spans, written with `ToSpan`, which the attribute imports for you, or any other duration. [How jobs are retried](#how-jobs-are-retried) explains how `tries`, `max_errors`, `backoff`, `timeout`, and `retry_for` work together. A job's options are part of its type, not the stored job, so changing them applies to jobs that are already queued. In tests, `ProcessPodcast::options()` returns them.

<a name="job-names"></a>
### Job names

The queue stores each job under a name, and finds the job's type by that name when it runs. The name is the type's path, such as `app::jobs::ProcessPodcast`, so moving or renaming the type would leave jobs that are already queued without a type to run. To keep a job's name stable, give it one:

```rust
#[job(name = "podcasts.process")]
impl ProcessPodcast {
    // ...
}
```

Names must be unique. If two jobs, including jobs from packages, share a name, the application doesn't start.

Adding a field to a job that's already queued works the same way as any other Serde change. Jobs queued before the change don't have the new field, so give it a default with `#[serde(default)]`.

<a name="dispatching-jobs"></a>
## Dispatching jobs

`#[job]` gives the job a `dispatch` method. Await it to push the job to the default connection:

```rust
ProcessPodcast { podcast_id: podcast.id }.dispatch().await?;
```

Awaiting returns the job's `JobId`, a unique, time-ordered UUID. Dispatch from a handler, a command, a scheduled callback, a listener, or another job. Outside of those, dispatch inside an [application scope](context.md). For types without the attribute's methods, `laravel::queue::dispatch(job)` does the same.

Dispatching fails when the connection isn't defined, the job can't be serialized, or the connection can't take it, such as when the jobs table is missing.

<a name="connections-queues-and-delays"></a>
### Connections, queues, and delays

Before you await the dispatch, you can choose where the job goes and when it may run:

```rust
use laravel::time::ToSpan;

ProcessPodcast { podcast_id }
    .dispatch()
    .on_connection("database")
    .on_queue("podcasts")
    .delay(10.minutes())
    .await?;
```

`on_queue` overrides the job's `queue` option, which overrides the connection's default queue. `delay` takes a span or duration, or a `Timestamp` or `Zoned` to wait until. The `sync` connection runs jobs straight away, whatever their delay, and an SQS [FIFO queue](#fifo-queues) refuses delayed jobs. On SQS, `on_group` and `deduplication_id` set a job's message group and deduplication ID, as [FIFO queues](#fifo-queues) describes.

<a name="database-transactions"></a>
### Database transactions

A job dispatched inside a [database transaction](database.md#transactions) waits for the transaction to commit, and is discarded if the transaction rolls back. A worker never sees a job for data that isn't committed:

```rust
connection.transaction(async |tx| {
    let podcast = tx.query("INSERT INTO podcasts (title) VALUES (?)").bind(title).insert().await?;
    ProcessPodcast { podcast_id: podcast.last_insert_rowid() }.dispatch().await?;
    Ok(())
}).await?;
```

Inside the transaction, `dispatch` returns as soon as it holds the job, and returns the job's ID. Held jobs follow the rules for [after-commit work](database.md#after-commit-work-from-business-logic): if pushing one fails after the commit, the transaction helper returns an `AfterCommitError`, and the data stays committed. On the `sync` connection, the job runs once the transaction commits.

<a name="running-a-job-straight-away"></a>
### Running a job straight away

To run a job now, in the current process, call `dispatch_sync`:

```rust
ProcessPodcast { podcast_id }.dispatch_sync().await?;
```

The job runs as a worker would run it, in a fresh context with your context's values, and its error is returned to you. If it fails, its [`failed` hook](#handling-failures) runs first. Unlike `dispatch`, it doesn't wait for a database transaction to commit. The job's queries run outside the transaction, so they can't see its uncommitted data.

<a name="dispatching-jobs-in-bulk"></a>
### Dispatching jobs in bulk

To dispatch many jobs at once, pass them to `queue::bulk` and await it. The queue pushes them in as few requests as the connection's backend allows:

```rust
use laravel::queue;

let jobs = subscriber_ids.into_iter().map(|subscriber_id| NotifySubscriber { podcast_id, subscriber_id });

queue::bulk(jobs).on_queue("notifications").await?;
```

`queue::bulk` takes a job, an iterable of jobs of one type, or a tuple of jobs of different types. Iterables include arrays, vectors, and iterator adapters such as `map` and `filter`. The builder consumes and encodes the iterable when you pass it, so it must be finite. Awaiting returns the jobs' IDs, in the order you passed the jobs. `on_connection` and `on_queue` choose where every job goes. Otherwise, each job goes where a dispatch would send it, and the queue pushes each run of jobs for the same queue together. On the `database` connection, that's one statement per 500 jobs. On `redis`, it's one request per 1,000 jobs, and on `sqs` and Laravel Cloud, one request per 10 jobs.

Inside a [database transaction](#database-transactions), the jobs wait for the commit, as a single job does. On the `sync` connection, each job runs in turn, and awaiting returns the first error. A [debounced job](#debounced-jobs) is pushed on its own. If the queue can't push a job, awaiting returns the error, and the jobs before it may already be on the queue. To track the jobs together, or to run jobs once they've all finished, use a [batch](#job-batches).

<a name="debounced-jobs"></a>
### Debounced jobs

Sometimes a job is dispatched many times in a short while, and only the latest dispatch needs to run. For example, a product edited three times in a few seconds needs its search index updated once, with the last edit. To run only the latest dispatch, give the job a `debounce_for` option, and a `debounce_id` method that says which dispatches replace each other:

```rust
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

Each dispatch waits 30 seconds before it may run. When a job's turn comes, the queue checks for a later dispatch with the same debounce ID. If it finds one, it removes the job without running it. The worker prints `DEBOUNCED` for the removed job, and dispatches [`JobProcessed`](#events) with the outcome `JobOutcome::Debounced`. Dispatches with different debounce IDs don't affect each other.

`debounce_id` takes `&self` and returns any type that implements `Display`, such as a number or a string. Without `debounce_id`, every dispatch of the job has the same ID, so only the latest dispatch of the job runs. A dispatch's own [`delay`](#connections-queues-and-delays) replaces `debounce_for`, and the dispatch still replaces earlier dispatches.

A job that's dispatched again and again would wait forever, since each dispatch waits its full `debounce_for`. To limit the wait, add `max_wait`:

```rust
#[job(debounce_for = 30.seconds(), max_wait = 2.minutes())]
impl UpdateSearchIndex {
    // ...
}
```

The first dispatch of a debounce ID starts a wait. A dispatch made `max_wait` or longer after the wait started doesn't wait, and the wait ends. Later dispatches can't replace that dispatch's job, so it runs, and the next dispatch starts a new wait. Any other debounced job ends the wait when it starts its `handle`, since it has run. A job that a [middleware](#job-middleware) releases before `handle` hasn't run, so its wait goes on.

For each debounce ID, the queue records the latest dispatch's job ID in your default [cache](cache.md) store, so use a store that all your processes share, such as `database` or `redis`. The cache keeps each debounce ID for ten times `debounce_for` after its latest dispatch, and at least five minutes. It keeps the start of a wait for at least `max_wait`. If the cache can't be written, dispatching a debounced job fails. If the worker can't read the cache, or the cache has lost a debounce ID, the job runs. A debounced job can run more often than it should, and then a replaced job can run after the job that replaced it, but a job is never lost.

Debouncing works the same way on every driver. These cases have rules of their own:

- The `sync` connection runs each dispatch straight away, so no dispatch is replaced. `dispatch_sync` and [`app.job(..)`](#testing-a-job) don't debounce the job.
- A dispatch inside a [database transaction](#database-transactions) replaces earlier dispatches when the transaction commits. If the transaction rolls back, the dispatch replaces nothing, so the latest earlier dispatch runs.
- If the connection refuses a dispatch, such as when the jobs table is missing, the queue forgets the debounce ID. Every earlier dispatch that's still waiting then runs.
- If a later dispatch replaces a job, the job's [chain](#job-chains) doesn't run. The replacing dispatch doesn't take over the chain.
- A debounced job later in a chain doesn't claim its debounce ID until the job before it finishes. The worker then dispatches it, and it waits its `debounce_for`.
- The queue checks a job before its middleware, on every run. A job that's waiting for a retry, or that released itself, is removed if a later dispatch replaced it and the cache still keeps the debounce ID. A job that's already running finishes, even if a later dispatch is made while it runs.
- `queue:retry` puts a failed job back without making it the latest dispatch. If a later dispatch replaced it, the retried job ends as `DEBOUNCED`.
- The [queue fake](#faking-the-queue) records every dispatch, and `delay()` on a `Pushed` job returns the delay that debouncing chose.

<a name="callbacks"></a>
## Callbacks

A [chain](#chain-failures) or a [batch](#batch-callbacks) can call a callback when it reaches a point, such as when a job fails for good. A callback is a struct with `#[callback]` on its `impl`, and async `then`, `catch`, or `finally` methods. Like a job, it derives `Serialize` and `Deserialize`, because the chain or batch stores it until the worker calls it. Store the data the callback needs in its fields:

```rust
use laravel::queue::{Batch, callback};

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

`then` and `finally` can take the `&Batch`. `catch` can take the `&Batch` and the failed job's `&laravel::Error`. Each method can also take [services](container.md) as `Inject<T>` and [config sections](configuration.md#your-own-config-sections) as `Section<T>`, in any order. A callback needs only the methods you use.

The worker calls the method straight away, in the context of the job that reached the point. A callback isn't queued, so it isn't retried. If it returns an error or panics, the worker sends the error to your [exception reporting](errors.md#reporting-errors), and the job still counts as it ended. If the worker stops before it calls a callback, the callback doesn't run. For work that must happen, or that takes long, dispatch a job from the callback.

A chain or batch stores a callback under its type's path, as a job is stored. To keep a callback's name when you move the type, give it a name: `#[callback(name = "imports.finished")]`.

For a callback with one action, put `#[callback]` on an async function instead:

```rust
#[callback]
async fn finish_import(import_id: i64, batch: &Batch, imports: Inject<Imports>) -> laravel::Result<()> {
    imports.complete(import_id, batch.total_jobs()).await
}

queue::batch(jobs).then(finish_import(import_id)).await?;
```

The attribute turns the function into a serializable callback constructor. Owned arguments such as `import_id` become its stored data. `&Batch`, `&laravel::Error`, `Inject<T>`, and `Section<T>` come from the worker, so you leave them out when constructing the callback. These arguments can appear in any order. A function with no stored arguments is constructed with `finished()`.

A function without an `&laravel::Error` can be attached with `then` or `finally`. A function with an `&laravel::Error` can be attached with `catch`. A chain's `catch` also requires that the function doesn't take a `&Batch`. Function callbacks support the same `name` option as struct callbacks.

<a name="job-chains"></a>
## Job chains

A chain is a list of jobs that run one after another. The queue dispatches each job only after the job before it succeeds. Pass the jobs to `queue::chain` as a tuple, in the order they run, and await the chain. The jobs in a tuple can have different types:

```rust
use laravel::queue;

queue::chain((
    ProcessPodcast { podcast_id },
    OptimizePodcast { podcast_id },
    ReleasePodcast { podcast_id },
))
.await?;
```

`queue::chain` also takes a single job, an iterable of jobs of one type, or a [batch](#chains-and-batches). To add more jobs, call `then` with any of the same forms. An iterator builds a chain whose length you only know at runtime:

```rust
let mut chain = queue::chain(ProcessPodcast { podcast_id });
if needs_transcript {
    chain = chain.then(TranscribePodcast { podcast_id });
}

chain
    .then(platforms.iter().map(|platform| PublishTo { podcast_id, platform: platform.clone() }))
    .await?;
```

The builder consumes and encodes each iterable when you pass it. Awaiting a chain with no steps, such as one built from an empty iterator, returns an error.

Awaiting dispatches the first step and returns `ChainDispatched::Job(JobId)` or `ChainDispatched::Batch(BatchId)`, identifying that step. A job's payload holds the rest of the chain. When the job succeeds, the worker dispatches the next step with the rest of the chain, and so on. Each job keeps its own [options](#job-options) and [middleware](#job-middleware), and gets a new `JobId`.

How an attempt ends decides what happens to the chain:

| The attempt | The chain |
| --- | --- |
| Succeeds | Continues with the next job |
| Calls `attempt.delete()` | Continues with the next job |
| Is replaced by a later dispatch of the [debounced job](#debounced-jobs) | Stops. The rest of the chain doesn't run |
| Calls `attempt.release(..)` | Waits. The job runs again later, and the chain continues once a run succeeds |
| Fails, and has tries left | Waits for the retry |
| Fails for good | Stops. The rest of the chain doesn't run, and the worker calls the chain's [`catch` callbacks](#chain-failures) |

The worker dispatches the next job before it removes the finished job from its queue. If the dispatch fails, the attempt fails with the dispatch's error. For example, the next job's connection might use a table that doesn't exist. The worker then retries the finished job while it has tries left, so the rest of the chain stays queued. The retried job runs its `handle` a second time, so make each job in a chain safe to run twice.

A chain that you dispatch inside a [database transaction](#database-transactions) waits for the transaction to commit, as a single job does. If the transaction rolls back, the queue discards the chain. Chains run the same way on the worker, on the `sync` connection, and with `dispatch_sync`. On `sync`, the whole chain runs when you dispatch it, and the dispatch returns the error of a job that fails. The `sync` connection never runs a job again, so a release there ends the chain.

<a name="chain-connection-and-queue"></a>
### Chain connection and queue

By default, each job in a chain goes to the default connection. It joins the queue that its `queue` option names, or else the connection's queue. To send every job in the chain to one connection and queue, call `on_connection` and `on_queue`:

```rust
queue::chain((ProcessPodcast { podcast_id }, OptimizePodcast { podcast_id }))
    .on_connection("redis")
    .on_queue("podcasts")
    .await?;
```

As on a single dispatch, `on_queue` overrides each job's `queue` option. A batch step uses its own connection and queue settings for its jobs. `delay` delays only the first job and isn't supported when the chain starts with a batch. The worker dispatches each later job as soon as the job before it finishes.

<a name="adding-jobs-to-the-chain"></a>
### Adding jobs to the chain

A running job can add jobs to its chain through its [`&Attempt`](#inside-a-job). `prepend_to_chain` runs a job next, before the rest of the chain. `append_to_chain` runs a job after every job already in the chain. Both methods take the same forms as `then`, so a tuple or an iterable adds several jobs in order:

```rust
async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
    // ...

    // Run next...
    attempt.prepend_to_chain(TranscribePodcast { podcast_id: self.podcast_id });

    // Run at the end of the chain...
    attempt.append_to_chain(TranscribePodcast { podcast_id: self.podcast_id });

    Ok(())
}
```

A job that isn't in a chain can add jobs too, and they start a new chain. Adding jobs works on every connection and with `dispatch_sync`. The added jobs join the chain only if the attempt succeeds or deletes the job. If the attempt releases the job or fails, the queue discards the added jobs. The next run starts from the chain in the job's payload. If the method can't encode the job you pass, it calls `attempt.fail` with the encoding error.

<a name="chain-failures"></a>
### Chain failures

When a job in a chain fails for good, the rest of the chain doesn't run. To respond to the failure, pass a [callback](#callbacks) with a `catch` method to the chain's `catch`:

```rust
queue::chain((ProcessPodcast { podcast_id }, OptimizePodcast { podcast_id }))
    .catch(PodcastFailed { podcast_id })
    .await?;
```

```rust
use laravel::queue::callback;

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

The worker that ran the failed job calls the `catch` method straight away, with the job's error, before the job's [`failed` hook](#handling-failures) runs. `error.is::<E>()` tells you what failed. To call several callbacks, call `catch` again. A chain's `catch` callback can't take a `&Batch`, so the compiler rejects one that does.

The [failed jobs table](#failed-jobs) keeps a failed job's payload, with the rest of its chain. If you retry the job with `queue:retry` and the retry succeeds, the chain continues after that job.

<a name="job-batches"></a>
## Job batches

A batch is a group of jobs that run in parallel on your workers. When its jobs have run, a worker calls the [callbacks](#callbacks) you gave the batch. Pass the jobs to `queue::batch` and await it:

```rust
use laravel::queue;

let batch_id = queue::batch([
    ImportCsv { import_id, rows: 1..=100 },
    ImportCsv { import_id, rows: 101..=200 },
    ImportCsv { import_id, rows: 201..=300 },
])
.name("Import CSV")
.then(ImportFinished { import_id })
.catch(ImportFinished { import_id })
.finally(CleanUpImport { import_id })
.await?;
```

`queue::batch` takes an iterable of jobs of one type, such as an array, a `Vec`, or a mapped iterator, or a tuple of jobs of different types. Awaiting stores the batch in the [batches tables](#the-batches-tables), dispatches every job, and returns the batch's `BatchId`. The jobs can finish in any order. To run jobs one after another, use a [chain](#chains-and-batches) in the batch.

Each job of the batch keeps its own [options](#job-options) and [middleware](#job-middleware). By default, each job goes to the default connection and to the queue its options choose. To send every job to one connection and queue, call `on_connection` and `on_queue`.

A batch that you dispatch inside a [database transaction](#database-transactions) waits for the transaction to commit, as a single job does. If the transaction rolls back, the queue discards the batch. On the `sync` connection, each job runs when it's dispatched. If a job fails there, its error goes to your [exception reporting](errors.md#reporting-errors), and awaiting the batch still succeeds.

The queue pushes the batch's jobs in bulk, so a batch of thousands of jobs takes a few round trips to the queue's backend. If the queue can't dispatch one of the jobs, it cancels the batch, and awaiting returns the error. The jobs that were already dispatched still run, and the jobs that weren't dispatched count as skipped.

<a name="batch-callbacks"></a>
### Batch callbacks

A batch's `then`, `catch`, and `finally` take [callbacks](#callbacks). A worker calls each one's method of the same name when the batch reaches that point:

| Method | The worker calls it | It can take |
| --- | --- | --- |
| `then` | When every job of the batch has succeeded. Never for a cancelled batch | `&Batch` |
| `catch` | When the first job of the batch fails for good | `&Batch` and `&laravel::Error` |
| `finally` | When every job of the batch has run. Each job has succeeded, failed, or been skipped | `&Batch` |

```rust
use laravel::queue::{Batch, callback};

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
        if error.is::<InvalidRow>() {
            imports.mark_invalid(self.import_id, &error.to_string()).await?;
        }

        Ok(())
    }
}
```

The `&Batch` shows the batch as it is when the worker calls the callback, so `finally` sees the batch's final counts and `finished_at`. `catch` receives the error of the job that failed. You can call each of `then`, `catch`, and `finally` more than once to add more callbacks. A batch with no jobs calls its `then` and `finally` callbacks as soon as you dispatch it.

The worker that records the job that takes the batch to a point calls the callbacks, once its database transaction commits. Each worker records a job in its own transaction, so only one worker calls each callback, even when several jobs finish at the same time. When a batch fails, the worker calls the `catch` callbacks before the failed job's [`failed` hook](#handling-failures) runs.

<a name="batch-failures"></a>
### Batch failures

When a job of a batch fails for good, the queue cancels the batch, calls its `catch` callbacks, and skips the jobs that haven't run yet. A skipped job doesn't run, and the worker reports it as `DELETED`. To keep a batch running after a failure, call `allow_failures`:

```rust
queue::batch(jobs).allow_failures().catch(ImportFinished { import_id }).await?;
```

A batch that allows failures calls its `catch` callbacks after its first failure. It calls its `then` callbacks only if a [retry](#failed-jobs) of each failed job succeeds. A failed job of a batch goes to the failed jobs table. When you retry it with `queue:retry` and the retry succeeds, the job no longer counts as failed.

To retry every failed job of a batch, pass the batch's ID to `queue:retry-batch`. The command takes more than one ID:

```shell
cargo run -- queue:retry-batch 0199f3c2-5b8d-7f3e-9a16-2d4b8e0c7f53
```

`queue:retry-batch` refuses a cancelled batch, because the worker skips every job of a cancelled batch. A batch is cancelled after its first failure unless it allows failures, so the command is mostly for batches that allow failures.

When a job in a chain fails, the rest of that chain doesn't run, so the batch counts the rest of the chain as skipped. If a retry of the job succeeds, the rest of the chain runs, and the batch counts it as pending again.

<a name="chains-and-batches"></a>
### Chains and batches

A [chain](#job-chains) can be a job of a batch. The chain's jobs run one after another, in parallel with the batch's other jobs. Every job in the chain counts as a job of the batch, including the jobs that its jobs add with [`prepend_to_chain` or `append_to_chain`](#adding-jobs-to-the-chain):

```rust
queue::batch((
    queue::chain(ReleasePodcast { podcast_id: 1 }).then(SendReleaseNotification { podcast_id: 1 }),
    queue::chain(ReleasePodcast { podcast_id: 2 }).then(SendReleaseNotification { podcast_id: 2 }),
))
.then(ReleaseFinished)
.await?;
```

If the batch sets `on_connection` or `on_queue`, its setting replaces the chain's.

A batch can also be a step of a chain. Pass the batch to `then`, and the chain continues when every job of the batch has run:

```rust
queue::chain(FlushPodcastCache)
    .then(queue::batch([ReleasePodcast { podcast_id: 1 }, ReleasePodcast { podcast_id: 2 }]))
    .then(queue::batch([SendReleaseNotification { podcast_id: 1 }, SendReleaseNotification { podcast_id: 2 }]))
    .await?;
```

A batch can also start the chain:

```rust
queue::chain(queue::batch([
    ImportCsv { import_id, rows: 1..=100 },
    ImportCsv { import_id, rows: 101..=200 },
]))
.then(BuildSearchIndex { import_id })
.then(NotifyImportFinished { import_id })
.await?;
```

A chain starting with a batch can't have a `delay`. Its batch waits for a database transaction to commit, as a batch dispatched on its own does.

The chain continues after a batch that wasn't cancelled, including a batch that [allows failures](#batch-failures) and has failed jobs. If the batch is cancelled, the chain stops. When a job of a batch that doesn't allow failures fails for good, the worker calls the chain's [`catch` callbacks](#chain-failures) with the job's error, after the batch's own. When the queue can't dispatch the batch's jobs, it cancels the batch, calls the chain's `catch` callbacks with that error, and sends the error to your [exception reporting](errors.md#reporting-errors). A job before the batch still succeeds. A batch cancelled with `cancel_batch` stops the chain without calling them. The batch's own `then` callbacks run only if every job succeeded, so the chain can continue after a batch whose `then` callbacks never run.

Chains and batches can be nested to any depth. When a batch is a step of a chain that's inside another batch, the inner batch counts as one job of the outer batch.

<a name="adding-jobs-and-cancelling-batches"></a>
### Adding jobs and cancelling batches

A job of a batch can add jobs to its batch through its [`&Attempt`](#inside-a-job). For a large batch, a few loader jobs can add the rest of the batch's jobs:

```rust
async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
    let contacts = self.load_contacts().await?;
    attempt.add_to_batch(contacts.into_iter().map(|contact| ImportContact { contact }));

    Ok(())
}
```

`add_to_batch` takes the same jobs and chains as `queue::batch`. The added jobs join the batch only if the attempt succeeds or deletes the job, and the batch waits for them before it finishes. A job that isn't one of a batch's jobs fails when it calls `add_to_batch`.

To cancel the batch, call `attempt.cancel_batch()`. The queue cancels the batch when `handle` returns. The jobs that haven't run yet are skipped, the `then` callbacks never run, and the `finally` callbacks run once the running jobs finish. You don't need to check for cancellation in your jobs, because the worker doesn't run a job of a cancelled batch. Outside a job, cancel a batch with `queue::cancel_batch(batch_id).await?`.

<a name="inspecting-batches"></a>
### Inspecting batches

`queue::find_batch` reads a batch by its ID. It returns `None` if the batch doesn't exist, or doesn't exist yet because its transaction hasn't committed:

```rust
if let Some(batch) = queue::find_batch(batch_id).await? {
    tracing::info!(progress = batch.progress(), failed = batch.failed_jobs(), "importing");
}
```

A `Batch` has the accessors `id`, `name`, `total_jobs`, `pending_jobs`, `failed_jobs`, `processed_jobs`, `progress`, `created_at`, `cancelled_at`, and `finished_at`. `progress` is a percentage from 0 to 100. It also has `is_finished`, `is_cancelled`, and `has_failures`. The total includes every job of each chain in the batch, and the jobs that were added to the batch. A failed job is still pending until a retry succeeds. `Batch` implements `Serialize`, so a route can return it as JSON to show the batch's progress.

<a name="pruning-batches"></a>
### Pruning batches

The batches tables keep every batch until you delete it. `queue:prune-batches` deletes the batches that finished more than 24 hours ago, with their jobs' rows. Use `--hours` to keep them longer, and schedule the command to run daily:

```rust
schedule.command("queue:prune-batches").args(["--hours=48"]).daily();
```

The command doesn't delete unfinished batches unless you ask. `--unfinished=N` deletes the unfinished batches created more than N hours ago, and `--cancelled=N` deletes the cancelled batches created more than N hours ago. Delete an unfinished batch only when you've given up on it. Its queued jobs still run, even if the batch was cancelled, because the worker can no longer find the batch. The batch calls no callbacks, and if the batch is a step of a chain, the rest of the chain never runs.

<a name="inside-a-job"></a>
## Inside a job

A job's `handle` can take an `&Attempt`, which describes the current run:

```rust
use laravel::queue::Attempt;

#[job]
impl ProcessPodcast {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        tracing::info!(id = %attempt.id(), number = attempt.number(), "processing podcast");
        // ...
        Ok(())
    }
}
```

`id()` is the ID the dispatch returned, `name()` is the job's name, `connection()` and `queue()` say where it came from, and `number()` counts the runs, starting at 1.

<a name="releasing-deleting-and-failing"></a>
### Releasing, deleting, and failing

The attempt also lets a job decide what happens to it next:

```rust
async fn handle(self, audio: Inject<AudioProcessor>, attempt: &Attempt) -> laravel::Result<()> {
    if audio.is_busy().await {
        attempt.release(30.seconds());
        return Ok(());
    }
    if self.podcast_id == 0 {
        attempt.delete();
        return Ok(());
    }

    audio.process(self.podcast_id).await
}
```

- `release(delay)` puts the job back on its queue, to run again once the delay passes. The next run is another attempt, so it counts toward the job's `tries`. To let a job release itself many times, such as while it waits on a rate limit, give it a `retry_for` instead, and a `max_errors` to fail it once it errors too often.
- `delete()` removes the job without running it again or failing it.
- `fail(error)` fails the job for good, without retrying it, and runs its `failed` hook with the error.

Each request takes effect when `handle` returns, and a later request replaces an earlier one. A job that returns an error fails, even if it asked to be released. The `sync` connection never runs a job again, so a release there ends the job.

<a name="handling-failures"></a>
### Handling failures

A job fails when `handle` returns an error, panics, or calls `attempt.fail`. A panic in the job's `middleware` method fails it too. To clean up once a job has failed for good, add an async `failed` method to its `impl`:

```rust
#[job]
impl ProcessPodcast {
    async fn handle(self, audio: Inject<AudioProcessor>) -> laravel::Result<()> {
        audio.process(self.podcast_id).await
    }

    async fn failed(self, error: &laravel::Error, mailer: Inject<Mailer>) -> laravel::Result<()> {
        mailer.podcast_failed(self.podcast_id, error).await
    }
}
```

`failed` receives a fresh copy of the job, decoded from its stored data, so any changes `handle` made to its own copy are gone. It takes the error as an `&laravel::Error`, plus the same kinds of arguments as `handle`, and returns `()` or `laravel::Result<()>`. If `failed` itself fails, the error goes to your [exception reporting](errors.md#reporting-errors).

A job that can't be decoded, such as one whose type was renamed after it was queued, fails for good without running `failed`, since there's no job to call it on.

<a name="job-middleware"></a>
## Job middleware

Job middleware wrap code around a job's `handle`, so several jobs can share a check without repeating it in each `handle`. For example, a middleware might delete a job for an account that has since been closed, or release a job while a service it calls is down.

<a name="defining-middleware"></a>
### Defining middleware

A job middleware is an async function marked with `#[middleware]` from `laravel::queue`. It receives `next`, the rest of the job, and returns `laravel::Result<()>`:

```rust
use laravel::container::Inject;
use laravel::queue::{Attempt, Next, middleware};
use laravel::time::ToSpan;

#[middleware]
pub async fn wait_for_maintenance(maintenance: Inject<Maintenance>, attempt: &Attempt, next: Next) -> laravel::Result<()> {
    if maintenance.is_down().await {
        attempt.release(5.minutes());
        return Ok(());
    }

    next.run().await
}
```

`next.run()` runs the rest of the job and returns its result. The middleware can run code before and after that call, and can inspect or replace the result. If the middleware doesn't call `next.run()`, `handle` doesn't run.

Before `next`, a middleware can take the same arguments as `handle`: [services](container.md) as `Inject<T>`, [config sections](configuration.md#your-own-config-sections) as `Section<T>`, and the job's [`&Attempt`](#inside-a-job), in any order. The middleware and `handle` share one `Attempt`, so a middleware can release, delete, or fail the job as [Releasing, deleting, and failing](#releasing-deleting-and-failing) describes. The example above releases the job without running `handle`. A middleware that skips `handle` without releasing, deleting, or failing the job lets the attempt succeed, and the worker reports it as `DONE`.

An error that a middleware returns fails the attempt, as an error from `handle` does. A middleware can also handle an error itself and return `Ok(())`. This middleware releases the job when `handle` fails:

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

A panic in `handle`, or in a middleware listed after this one, reaches this middleware as an error, so code after `next.run()` still runs. The job's [`timeout`](#job-options) covers its middleware and `handle` together. A middleware doesn't wrap the job's [`failed` hook](#handling-failures).

<a name="assigning-middleware-to-jobs"></a>
### Assigning middleware to jobs

To give a job middleware, add a `middleware` method to the job's `#[job]` impl. The method takes `&self` and returns the middleware. To return several, use a tuple:

```rust
use laravel::queue::IntoMiddleware;

#[job]
impl ProcessPodcast {
    fn middleware(&self) -> impl IntoMiddleware {
        (wait_for_maintenance, release_on_error)
    }

    async fn handle(self, audio: Inject<AudioProcessor>) -> laravel::Result<()> {
        audio.process(self.podcast_id).await
    }
}
```

The middleware run in the order you list them. Here, `wait_for_maintenance` runs first, and `release_on_error` runs inside it, around `handle`.

Laravel Omega calls `middleware` before each attempt, so the middleware can depend on the job's fields. To add a middleware only for some jobs, return an `Option`:

```rust
fn middleware(&self) -> impl IntoMiddleware {
    (wait_for_maintenance, self.retry_errors.then_some(release_on_error))
}
```

To share one list of middleware between jobs, return a `MiddlewareGroup` from a function, and call that function from each job's `middleware` method:

```rust
use laravel::queue::MiddlewareGroup;

pub fn external_api() -> MiddlewareGroup {
    MiddlewareGroup::new().with(wait_for_maintenance).with(release_on_error)
}
```

A job's middleware are part of its type, as its [options](#job-options) are, so changing them applies to jobs that are already queued. A dispatch can't add middleware to a job. To choose a job's middleware when you dispatch it, store your choice in one of the job's fields, such as `retry_errors` in the example above, and read that field in `middleware`.

Middleware run the same way wherever a job runs: on the worker, on the `sync` connection, with [`dispatch_sync`](#running-a-job-straight-away), and in [test attempts](#testing-a-job). A middleware shares the attempt with `handle`, so a middleware can also [add jobs to the chain](#adding-jobs-to-the-chain).

<a name="middleware-parameters"></a>
### Middleware parameters

Some middleware need a value from the job, such as the ID of the account that the job works for. Put these parameters after `next`:

```rust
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

Pass the parameters when you list the middleware:

```rust
#[job]
impl SyncContacts {
    fn middleware(&self) -> impl IntoMiddleware {
        skip_closed_accounts(self.account_id)
    }

    // ...
}
```

Laravel Omega resolves the arguments before `next` for each attempt. The arguments after `next` come from the job's `middleware` method, in the order you declare them.

<a name="middleware-are-types"></a>
### Middleware are types

`#[middleware]` turns the function into a type of the same name, and the parameters become the type's fields. `skip_closed_accounts(self.account_id)` creates a value of that type, and `wait_for_maintenance`, which has no parameters, is a value itself.

A job middleware can also be a struct that implements the `Middleware` trait. The trait's `handle` method consumes the middleware, since each attempt gets its own:

```rust
use laravel::queue::{Attempt, Middleware, Next};

pub struct SkipClosedAccounts {
    pub account_id: i64,
}

impl Middleware for SkipClosedAccounts {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        // ...
        next.run().await
    }
}
```

<a name="rate-limiting-jobs"></a>
### Rate limiting jobs

The `RateLimited` middleware limits how often jobs run, through a [job limiter](rate-limiting.md#limiting-queued-jobs). A job over its limit goes back on its queue until the limit's window has passed:

```rust
use laravel::queue::RateLimited;

#[job(tries = 10)]
impl Backup {
    fn middleware(&self) -> impl IntoMiddleware {
        RateLimited::using("backups", self)
    }

    // ...
}
```

Each release counts toward the job's tries. To drop a job over its limit instead, use `RateLimited::using("backups", self).dont_release()`.

<a name="running-the-worker"></a>
## Running the worker

The `queue:work` command runs jobs from a connection as they become available:

```shell
cargo run -- queue:work
```

The worker takes the oldest available job, runs it, and then takes the next. After each attempt, it prints a line with the time, the job's name, how long the attempt ran, and how it ended:

```text
  2026-10-19 14:00:01 app::jobs::ProcessPodcast ............................... 412.35ms DONE
  2026-10-19 14:00:02 app::jobs::SendInvoice ................................... 18.20ms RETRYING
```

Each attempt ends in one of these outcomes. [`JobProcessed`](#events) carries it as a `JobOutcome`:

| Printed | `JobOutcome` | The attempt |
| --- | --- | --- |
| `DONE` | `Succeeded` | Finished, and the worker removed the job from its queue |
| `RELEASED` | `Released` | [Released the job](#releasing-deleting-and-failing), which runs again after the delay |
| `DELETED` | `Deleted` | [Deleted the job](#releasing-deleting-and-failing) |
| `DEBOUNCED` | `Debounced` | Didn't run, because a later dispatch of the [debounced job](#debounced-jobs) replaced it. The worker removed the job |
| `RETRYING` | `Retrying` | Failed, and the job runs again after its [backoff](#how-jobs-are-retried) |
| `FAILED` | `Failed` | Failed for good |

The worker also logs `Job processed` for each attempt, inside the job's `job` span, with the outcome and the duration in milliseconds.

The worker runs the code it was compiled with. In development, the skeleton's `npm run dev` runs a worker alongside the server and restarts both when your code changes.

<a name="worker-options"></a>
### Worker options

By default, the worker works the default connection's queue. Name another connection, or list queues in priority order:

```shell
cargo run -- queue:work reports
cargo run -- queue:work --queue=high,default
```

With several queues, the worker takes a job from `high` whenever one is available, and from `default` only when `high` is empty.

| Option | Meaning | Default |
| --- | --- | --- |
| `[connection]` | The connection to work | The default connection |
| `--queue=high,default` | The queues to work, in priority order | The connection's queue |
| `--concurrency=4` | How many jobs to run at the same time | `1` |
| `--sleep=3` | How many seconds to wait before checking again when no job is available | `3` |
| `--max-jobs=1000` | Stop after taking this many jobs | No limit |
| `--max-time=3600` | Stop after this many seconds | No limit |
| `--stop-when-empty` | Stop once no job is available | Off |

Before it stops, the worker waits for the jobs it's running to finish.

`queue:work` works any connection that keeps jobs. It fails for the `sync` connection, which runs its jobs as they're dispatched, and the `discard` connection, which discards them.

If the database, Redis, or SQS is unavailable, the worker reports the error and tries again. It doubles the wait each time, up to a minute. With `--stop-when-empty`, it stops and exits with status 1 instead.

<a name="running-jobs-at-the-same-time"></a>
### Running jobs at the same time

By default, a worker runs one job at a time. To run more, raise `--concurrency`:

```shell
cargo run -- queue:work --concurrency=8
```

The jobs share one process and the application's services. Concurrency suits jobs that spend their time waiting on the network or the database. Run code that blocks the thread, such as image processing, in [`task::spawn_blocking`](tasks.md#blocking-work). Otherwise it stalls the other jobs.

You can also run several workers, on one server or many. Only one worker takes each job: the `database` driver claims a job with a conditional `UPDATE`, the `redis` driver reserves it with a Lua script, and SQS hides a message from other workers while one has it.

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

When the worker receives `SIGTERM` or `SIGINT`, it stops taking jobs and waits for its running jobs to finish. [Restart your workers](#restarting-workers) on each deploy so they run your new code. Set the process manager's stop timeout longer than twice your longest job's `timeout`. A job that times out on its last try then runs its `failed` hook, which gets its own `timeout`.

While the worker runs a job, it renews the job's reservation every 15 seconds. If the worker is killed or its server shuts down, the reservation lapses a minute after its last renewal, and another worker takes the job. The interrupted run counts as one of the job's attempts, so a job that keeps crashing its worker runs out of tries.

<a name="restarting-workers"></a>
### Restarting workers

A worker runs the code it was compiled with, so restart your workers after each deploy. The `queue:restart` command restarts every worker:

```shell
cargo run -- queue:restart
```

Each worker stops taking jobs, waits for its running jobs to finish, and exits, as it does on `SIGTERM`. Your process manager then starts it again with the new code. A worker that starts after the command doesn't restart.

A worker checks for the restart before it takes each job. An idle worker checks again after each `--sleep`, and a worker that's waiting on a long poll checks when the poll returns.

The command and the workers share the restart through the default [cache](cache.md) store. Use a store that every worker can reach, such as `database` or `redis`. Each process has its own `memory` store, so with that store the command warns that workers in other processes won't see the restart. The `discard` store keeps nothing, so with it the command fails. While a worker can't read the cache, it logs a warning and keeps working. If you ran `queue:restart` in the meantime, the worker restarts once it can read the cache again.

<a name="pausing-queues"></a>
### Pausing queues

To stop workers from taking a queue's jobs without stopping the workers, such as during maintenance, pause the queue. Name the connection and the queue, or only the queue to use the default connection:

```shell
cargo run -- queue:pause database:emails
cargo run -- queue:pause emails
```

The workers finish the jobs they're running, then take no more jobs from the paused queue. Jobs dispatched to it wait until you resume it. A worker for several queues, such as `--queue=high,default`, keeps taking jobs from the queues that aren't paused. To resume the queue, run `queue:continue`:

```shell
cargo run -- queue:continue database:emails
```

`queue:pause --all` pauses every queue on every connection, and `queue:continue --all` resumes them. This pause is separate from the pauses of single queues. `queue:continue --all` doesn't resume a queue you paused by name, and `emails` stays paused after `queue:continue emails` while every queue is paused.

The default cache store keeps pauses too. A worker checks them before it takes each job, and prints a line when a queue it works is paused or resumed. While the worker can't read the cache, it uses the pauses it last read. With `--stop-when-empty`, a worker whose queues are all paused stops.

<a name="counting-jobs"></a>
### Counting jobs

To see how far behind your workers are, count a queue's jobs with the queue manager's `sizes` method. Name the connection and the queue:

```rust
use laravel::queue;

let manager = queue::manager();
if let Some(sizes) = manager.sizes("database", "emails").await? {
    tracing::info!(pending = sizes.pending, running = sizes.reserved, total = sizes.total(), "emails");
}
```

`sizes` returns a `QueueSizes`, or `None` when the connection's driver can't count its jobs. It has these fields:

| Field | Counts |
| --- | --- |
| `pending` | Jobs that a worker can take now. This includes delayed jobs whose delay has passed, and jobs whose reservation lapsed |
| `delayed` | Jobs that are waiting out a dispatch delay or a release |
| `reserved` | Jobs that a worker is running |
| `oldest_pending` | When the next pending job was dispatched, if the driver knows |
| `approximate` | Whether the counts are estimates |

The `database` and `redis` drivers count exactly and know `oldest_pending`. On `sqs` and Laravel Cloud, the counts are SQS's estimates, `oldest_pending` is `None`, and a released job counts as reserved until its delay passes. The `sync` and `discard` connections keep no jobs, so their counts are zero.

<a name="how-jobs-are-retried"></a>
## How jobs are retried

Every run of a job is an attempt, whether it's the first, a retry after an error, a run after a release, or a run its worker didn't finish. Before each run, the worker checks that the job may run again:

1. If its `retry_for` has passed since it was dispatched, it fails for good without running.
2. Otherwise, a job without `retry_for` that has already run `tries` times fails for good without running.

An attempt fails when `handle` returns an error, panics, runs past its `timeout`, or calls `attempt.fail`. The worker then decides what happens to the job:

1. If the job called `attempt.fail`, or can't be decoded, it fails for good.
2. If the attempt was its last, it fails for good: the run numbered `tries`, or for a job with `retry_for`, a run after its `retry_for` passed.
3. If the job sets `max_errors` and this was its last allowed error, it fails for good.
4. Otherwise, the worker reports the error and puts the job back on its queue, to run again after its `backoff`.

With `tries = 3` and `backoff = [10.seconds(), 1.minutes()]`, a job that keeps failing runs three times. It waits 10 seconds before the second run and a minute before the third, then fails for good. The worker picks each wait by the number of the run that failed. A release uses up a run, so a retry after a release waits as if the release had failed.

A timeout stops the job at its next `.await`, and counts as a failure with a `JobTimedOut` error. A job that blocks the thread without awaiting can't be stopped this way.

When a job fails for good, the worker:

1. Removes it from its queue.
2. Keeps it in the [failed jobs table](#the-failed-jobs-table), or in [Laravel Cloud](#laravel-cloud) for the `cloud` connection.
3. Runs its [`failed` hook](#handling-failures).
4. Dispatches [`JobFailed`](#events).
5. Reports its error through your [exception reporting](errors.md#reporting-errors).

<a name="limiting-errors"></a>
### Limiting errors

A job that releases itself often, such as one waiting on a rate limit, needs many tries. Give it a `retry_for`, so it can release itself for as long as that allows, and a `max_errors`, so it still fails for good once it errors too often:

```rust
#[job(retry_for = 1.hours(), max_errors = 3)]
impl SyncContacts {
    // ...
}
```

A run that stops its worker, such as one killed during a deploy, counts as an error too. The worker counts a job's errors in your default [cache](cache.md) store, so use a store all your workers share, such as `database` or `redis`. The cache keeps the count for a day, and the worker deletes it when the job finishes or fails for good. If the worker can't reach the cache, it reports the cache's error and doesn't count the job's error, so the job gets more runs, not fewer.

<a name="failed-jobs"></a>
## Failed jobs

The `queue:failed` command lists the jobs in the failed jobs table, the most recent first:

```shell
cargo run -- queue:failed
```

To run a failed job again, pass its ID to `queue:retry`, or pass `all` to retry every failed job. The job goes back onto its connection and queue with all its tries, and its `retry_for` starts again:

```shell
cargo run -- queue:retry 0199f3c2-5b8d-7f3e-9a16-2d4b8e0c7f53
cargo run -- queue:retry all
```

A retried job keeps its ID, so `attempt.id()` reports the same ID on every run.

To delete failed jobs, use `queue:forget` with an ID, or `queue:flush` to delete them all. `queue:flush --hours=48` deletes only the jobs that failed more than 48 hours ago. To delete the jobs waiting on a queue, use `queue:clear`, which takes a connection and a single `--queue`.

`queue:failed`, `queue:forget`, and `queue:flush` don't see the jobs that Laravel Cloud keeps. Manage those in the Laravel Cloud dashboard.

<a name="events"></a>
## Events

The worker dispatches [events](events.md) as it runs jobs:

| Event | Dispatched |
| --- | --- |
| `JobProcessed` | After each attempt, with the job, its [`outcome`](#running-the-worker), and its `duration` |
| `JobFailed` | When a job fails for good, after its `failed` hook, with the job and its `error` |

Both are in `laravel::queue::events`, and their `job` field holds the job's ID, name, connection, queue, and attempt number. The `error` of `JobFailed` is a `laravel::Error`, so a listener can check its type with `is`. Listeners run in the job's context, so they see the context values it was dispatched with:

```rust
use laravel::event::{Event, listener};
use laravel::queue::JobTimedOut;
use laravel::queue::events::JobFailed;

#[listener]
async fn alert_on_failure(event: Event<JobFailed>, slack: Inject<Slack>) -> laravel::Result<()> {
    if event.error.is::<JobTimedOut>() {
        return slack.post(format!("{} timed out", event.job.name)).await;
    }
    slack.post(format!("{} failed: {}", event.job.name, event.error)).await
}
```

The `sync` connection and `dispatch_sync` don't dispatch these events. Neither does a job whose stored payload can't be read: the worker fails it for good and reports its error.

<a name="writing-a-driver"></a>
## Writing a driver

A package can keep jobs somewhere else, such as Beanstalkd, by adding a driver. A driver implements two traits from `laravel::queue`:

- `Driver` pushes a job's payload to a queue, reserves the next available job from a list of queues in priority order, and clears a queue.
- `ReservedJob` is one reservation of a job. It has the job's queue, payload, and attempt number. It can renew the reservation, delete the job, release it with a delay, or fail it for good.

```rust
use std::time::Duration;

use laravel::queue::{Driver, Reservation, ReservedJob};

pub struct BeanstalkdDriver { /* a client */ }
pub struct BeanstalkdJob { /* the reserved job's ID, tube, and body */ }

impl Driver for BeanstalkdDriver {
    type Job = BeanstalkdJob;

    async fn push(&self, queue: &str, payload: String, delay: Duration) -> laravel::Result<()> {
        // use the tube, then put the payload with the delay...
    }

    async fn reserve(&self, queues: &[String]) -> laravel::Result<Option<BeanstalkdJob>> {
        // try each tube in turn, without waiting...
    }

    async fn clear(&self, queue: &str) -> laravel::Result<u64> {
        // delete every job in the tube...
    }
}

impl ReservedJob for BeanstalkdJob {
    fn queue(&self) -> &str { /* ... */ }
    fn payload(&self) -> &str { /* ... */ }
    fn attempts(&self) -> u32 { /* ... */ }

    async fn renew(&self) -> laravel::Result<Reservation> { /* touch the job... */ }
    async fn delete(&self) -> laravel::Result<Reservation> { /* delete the job... */ }
    async fn release(&self, delay: Duration) -> laravel::Result<Reservation> { /* release the job with the delay... */ }
}
```

`Driver` has two more methods, which a driver can override:

- `bulk` stores several jobs on a queue, in order and without a delay. [`queue::bulk`](#dispatching-jobs-in-bulk) and [batches](#job-batches) use it. By default, it pushes each job in turn. Override it when the backend can store many jobs in one request.
- `sizes` [counts the jobs](#counting-jobs) on a queue. By default, it returns `None`. Build the `QueueSizes` with `..QueueSizes::default()`, so fields added later don't break your driver.

The worker applies the retry rules and tells the reserved job what to do. A driver follows these rules:

- **Reservations.** A reservation lasts `laravel::queue::LEASE`, a minute. The worker renews it every `HEARTBEAT`, 15 seconds, while the job runs. When a reservation lapses, the job is available again.
- **Stopping.** `reserve` may wait for a job to arrive, as a long poll does. When the worker receives `SIGTERM` or `SIGINT`, it drops a pending `reserve`. A job reserved at that moment isn't run, and becomes available again once its reservation lapses.
- **Pausing.** The worker leaves [paused queues](#pausing-queues) out of the queues it passes to `reserve`, and doesn't call `reserve` while all of them are paused. A driver doesn't need to handle pauses itself.
- **Attempts.** `attempts` counts every reservation of the job, this one included. A release keeps the count, so the next reservation adds one to it.
- **Ownership.** `renew`, `delete`, and `release` return `Reservation::Held` when the job was still this worker's, and `Reservation::Lost` when the reservation lapsed and another worker took the job, so this worker leaves the job alone.
- **Failed jobs.** By default, `fail` deletes the job and returns `Failed::Removed`, and the worker keeps the job in the failed jobs table. A backend that keeps failed jobs itself overrides `fail` to record the failure there and return `Failed::Kept`. Return `Failed::Lost` when another worker took the job.

Register the driver by name in your service provider's `register` method, or in your application's `with_queue`:

```rust
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

impl ServiceProvider for BeanstalkdServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.queue().extend("beanstalkd", |_app, definition| async move {
            let settings = definition.settings::<BeanstalkdSettings>()?;
            BeanstalkdDriver::connect(&settings.host).await
        });
    }
}
```

Then point a connection at it, with settings of the driver's own type if it needs any:

```rust
use laravel::config::queue::ConnectionConfig;

queue.add_connection(
    "beanstalkd",
    ConnectionConfig::custom("beanstalkd").queue("emails").settings(BeanstalkdSettings { host: "127.0.0.1:11300".into() }),
);
```

Driver names are case-insensitive, and a later registration replaces an earlier one, including the built-in `database`, `redis`, `sqs`, and `cloud` drivers. The factory runs once for each connection that uses the driver, the first time a job is pushed to the connection or a worker works it. If the factory fails, that push or worker fails, and the next one tries again. A connection using a driver that isn't registered stops the application from starting.

<a name="testing"></a>
## Testing

<a name="faking-the-queue"></a>
### Faking the queue

Call `queue::fake()` to record dispatched jobs without pushing or running them, then make assertions on the handle it returns:

```rust
use laravel::Application;
use laravel::queue;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn uploading_a_podcast_queues_it_for_processing(app: Application) {
    let queue = queue::fake();

    app.post("/podcasts").json(&serde_json::json!({ "title": "Episode 1" })).await.assert_created();

    queue.assert_pushed::<ProcessPodcast>();
    queue.assert_pushed_where::<ProcessPodcast>(|job| job.podcast_id == 1 && job.queue() == "podcasts");
    queue.assert_pushed_times::<ProcessPodcast>(1);
}
```

The predicate receives a `Pushed<T>`, which dereferences to your job, so you can read its fields directly, and also has the job's `id()`, `connection()`, `queue()`, and `delay()`. To inspect jobs yourself, `queue.pushed::<ProcessPodcast>()` returns them in dispatch order. The fake also has `assert_not_pushed::<T>()`, `assert_not_pushed_where`, and `assert_nothing_pushed()`.

The fake decodes each job from the data it would have stored, so a job that doesn't survive serialization fails the test. It records `dispatch_sync` too, on the `sync` connection, and records jobs dispatched inside a transaction when it commits.

To fake only some jobs, select them with `only`, or fake every job except some with `except`. The others are pushed normally:

```rust
let queue = queue::fake().only::<ProcessPodcast>();
let queue = queue::fake().except::<SendInvoice>();
```

The fake stays active while its handle is alive, and it covers the application's requests, commands, and scopes, as [event fakes](events.md#fake-lifetime-and-isolation) do. `#[laravel::test]` provides the application context for you.

<a name="testing-a-job"></a>
### Testing a job

To test a job's `handle` itself, run one attempt with `app.job(..)`, from the `RunsJobs` trait, and assert how it ended:

```rust
use laravel::testing::RunsJobs;
use laravel::time::ToSpan;

#[laravel::test]
async fn busy_processors_release_podcasts(app: Application) {
    app.job(ProcessPodcast { podcast_id: 42 })
        .await
        .assert_released_after(30.seconds());

    app.job(ProcessPodcast { podcast_id: 0 }).attempt(3).await.assert_deleted();
}
```

The job is serialized and decoded, then runs through its [middleware](#job-middleware) in a fresh context of the application, as a worker would run it, on the default connection. `attempt(n)` sets the number `attempt.number()` reports. The result has `assert_succeeded`, `assert_released`, `assert_released_after`, `assert_deleted`, `assert_failed`, and `assert_failed_with::<E>()`, which checks the error's type, and `error()` returns the error itself. A test attempt doesn't run the job's `failed` hook or retry it.

In tests, the default connection is usually `sync`, so jobs that aren't faked run as they're dispatched. [`for_testing`](testing.md#configuring-your-tests) sets `QUEUE_CONNECTION=sync` for you.

<a name="testing-chains"></a>
### Testing chains

The [queue fake](#faking-the-queue) records the first job of a chain, together with the rest of the chain. `assert_chained` takes the chain's job types as a tuple, in order:

```rust
let queue = queue::fake();

// ...

queue.assert_chained::<(ShipOrder, RecordShipment, UpdateInventory)>();
queue.assert_pushed_without_chain::<SendInvoice>();
```

To check the data of the chained jobs, call `chain()` on the `Pushed` job in `assert_pushed_where`. `chain()` returns a `JobList`, which has `len`, `names`, and `get::<T>(index)`. `get` decodes the job at that position, or returns `None` if that job has another type. `chain_catch()` returns the chain's [`catch` callbacks](#chain-failures) as a `CallbackList`, which has the same methods:

```rust
queue.assert_pushed_where::<ShipOrder>(|job| {
    job.chain().get::<RecordShipment>(0).is_some_and(|next| next.order_id == 42)
        && job.chain_catch().get::<OrderFailed>(0).is_some_and(|callback| callback.order_id == 42)
});
```

The fake doesn't run the first job, so the rest of the chain doesn't run either. To test a job that [adds to its chain](#adding-jobs-to-the-chain), run it with [`app.job(..)`](#testing-a-job). The result's `chain()` lists the jobs that the attempt added, and doesn't run them:

```rust
let result = app.job(ProcessPodcast { podcast_id: 42 }).await;

result.assert_succeeded();
assert_eq!(result.chain().names(), [TranscribePodcast::NAME]);
```

To run a whole chain in a test, dispatch it to the `sync` connection, or to the `database` connection and [run the worker](#testing-the-worker).

<a name="testing-batches"></a>
### Testing batches

The [queue fake](#faking-the-queue) records each batch that you dispatch. It doesn't store the batch or push its jobs. Assert on the batch with `assert_batched`, which takes a predicate:

```rust
let queue = queue::fake();

// ...

queue.assert_batched(|batch| {
    batch.name() == Some("Import CSV")
        && batch.jobs().len() == 3
        && batch.jobs().get::<ImportCsv>(0).is_some_and(|job| job.rows == (1..=100))
        && batch.then().names() == [ImportFinished::NAME]
});
queue.assert_batch_count(1);
```

The predicate receives a `PushedBatch`. Its `jobs()` method returns the batch's jobs as a `JobList`, with the first job of each chain. `chain(index)` returns the rest of the chain at that index. `then()`, `catch()`, and `finally()` return the batch's callbacks as a `CallbackList`. The fake doesn't call them, so [test a callback](#testing-callbacks) on its own. A `PushedBatch` also has `id()`, `name()`, `allows_failures()`, `connection()`, and `queue()`. `queue.batches()` returns every recorded batch, and `assert_nothing_batched()` checks that no batch was dispatched. The fake records every batch, whatever `only` and `except` select. Under the fake, `queue::find_batch` returns a recorded batch with every job pending, and `queue::cancel_batch` marks a recorded batch as cancelled.

When a chain has a batch, `job.chain().batch(index)` on the `Pushed` job returns that batch as a `PushedBatch`. In `job.chain().names()`, a batch is named `batch`.

<a name="testing-callbacks"></a>
### Testing callbacks

To test what a [callback](#callbacks) does, pass it to `app.callback` from the `RunsJobs` trait, and await the method to call. The callback runs in a fresh context of the application, as a worker would run it, so you can check the database afterwards:

```rust
use laravel::testing::RunsJobs;

app.callback(ImportFinished { import_id: 7 })
    .catch(InvalidRow { row: 812 })
    .await
    .assert_succeeded();

app.callback(ImportFinished { import_id: 7 }).total_jobs(3).then().await.assert_succeeded();
```

`then()`, `catch(error)`, and `finally()` call the method of that name. The method receives a `&Batch` that the test doesn't store. By default, the batch has one job, and it looks as it would at that point: finished for `then` and `finally`, and with a failed job for `catch`. `name`, `total_jobs`, `pending_jobs`, `failed_jobs`, and `cancelled` change it. The result has `assert_succeeded()`, `assert_failed()`, and `error()`. A panic in the callback counts as a failure.

To test a job that adds jobs to its batch or cancels it, run the job [`in_batch`](#testing-a-job). The job gets a batch ID, but no batch is stored, and the jobs it adds don't run:

```rust
let result = app.job(LoadImport { import_id: 42 }).in_batch().await;

result.assert_succeeded();
assert_eq!(result.added_to_batch().names(), [ImportContact::NAME, ImportContact::NAME]);
```

`assert_batch_cancelled()` checks that the job called `attempt.cancel_batch()`.

To run a whole batch in a test, create the [batches tables](#the-batches-tables), dispatch the batch, and [run the worker](#testing-the-worker), or dispatch it to the `sync` connection.

<a name="testing-the-worker"></a>
### Testing the worker

To test jobs end to end, create the jobs table in your test database, dispatch jobs to the `database` connection, and run the worker until the queue is empty:

```rust
use laravel::testing::MakesConsoleRequests;

#[laravel::test]
async fn imported_podcasts_are_processed(app: Application) -> laravel::Result<()> {
    ProcessPodcast { podcast_id: 42 }.dispatch().on_connection("database").await?;

    app.command("queue:work database --stop-when-empty").await.assert_successful().assert_output_contains("DONE");
    Ok(())
}
```

The worker reads the application's clock, so after a failure you can [travel](testing.md#time-travel) past the job's backoff and run the worker again.

<a name="current-scope"></a>
## Current scope

Unique jobs and built-in job middleware, such as rate limiting and overlap prevention, aren't available yet.

To run an event's listener on the queue, see [queued listeners](events.md#queued-listeners).

For in-process work that doesn't need to survive a restart, [`task::background`](tasks.md#managed-background-work) and [background events](events.md#background-dispatch) run without a queue.

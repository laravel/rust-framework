# RFC 0001: Dispatching jobs from Laravel PHP to a Laravel Rust worker

- Status: draft, for maintainer discussion. Not a final API.
- Issue: [#424](https://github.com/laravel/rust-framework/issues/424)
- Scope of this change: this document and tests that record today's behavior. No production code, queue layout or public API changes.

## Problem

Teams with an existing Laravel PHP application want to move one heavy job to Rust without rewriting the application. Today a PHP app can only do this by copying the internal `Payload` struct and the Rust Redis Lua scripts (see the `laravel-rust-bridge` package linked from #424). Nothing promises which payload fields stay stable, what a foreign producer may safely send, or what happens when it sends something else.

This RFC proposes a small, documented, JSON-only contract for jobs that come from a foreign producer, and lists the decisions about transport that need a maintainer's answer. It doesn't cover the Rust-to-PHP callback direction from #424 (point 4) or the database table layout (point 3).

## Current state

Everything below was checked against the sources at `origin/0.x` (`8a64edbd`). The PHP-side claims come from the Laravel documentation and the text of #424, not from this repository.

### The payload

`crates/queue/src/queue/payload.rs`:

- `Payload` is serialized with serde as JSON. Required fields, with no `serde(default)`: `version: u32`, `id: JobId`, `job: String`, `data: Value`, `dispatched_at: i64` (Unix seconds).
- Optional fields: `display_name`, `context`, `hidden_context`, `group`, `deduplication_id`, `debounce_id`, `chain`, `batch`, and `trace` with the `opentelemetry` feature.
- `Payload` has no `deny_unknown_fields`, so unknown fields are ignored. The tests below confirm this.
- `const VERSION: u32 = 1`. `Payload::run` compares `version` with it and fails the attempt with `retry: false` and the message ``the job `X` was queued in payload format N, which this application can't read``. The check runs after decoding, so a payload with a different version must still contain all required fields to reach it.
- `Payload::decode` is `serde_json::from_str` and wraps any error as ``a queued job couldn't be read: {serde error}``.
- `JobId` is a UUID (`crates/queue/src/queue/job.rs`, `#[serde(transparent)]` over `uuid::Uuid`), so `id` must be a UUID string.

`chain`, `batch`, `context` and `hidden_context` are read from the payload as they are, whoever wrote it. A foreign payload can therefore queue further registered jobs through `chain.jobs` and join a batch. The `a_foreign_chain_runs_the_next_registered_job` test records this. The proposed envelope must not accept these fields from a foreign producer (see Security).

### How a job is found and decoded

`crates/queue/src/queue/job.rs`:

- `__Registration::find(name)` looks the `job` string up in a map built from the `inventory` registrations. A miss returns ``no job named `X` is registered: was it renamed, or removed, after it was dispatched?``. `Job::NAME` defaults to the type path, and `#[job(name = "..")]` sets a stable one.
- `restore::<J>(data)` calls the derived `__restore`, and maps its error through `restore_error`, which keeps `Undecodable` errors as ``the job `NAME` couldn't be decoded: ...``.
- `Payload::run` calls `registered.run(self.data.clone(), ..)`. A decode failure is an `Undecodable` error, which `payload.rs::unrestorable` turns into `Outcome::Failed { retry: false }`.

`crates/queue/src/queue/queueable.rs`: `Undecodable` is "a payload whose data doesn't match the type it names, which a retry can't fix".

### The worker

`crates/queue/src/queue/worker.rs`:

- `DEFAULT_TRIES = 1`, `DEFAULT_TIMEOUT = 60s`. `tries`, `timeout`, `max_errors`, `retry_for` and `backoff` come only from `Job::options()` (`JobOptions` in `job.rs`). The payload carries none of them. `queue:work` has no `--tries` or `--timeout` option (`crates/queue/src/queue/commands.rs`).
- `Worker::process` decodes the payload. If decoding fails, `unreadable` deletes the job through `ReservedJob::fail`, records it in `failed_jobs` with a fresh `JobId` when the payload has no parseable `id`, names it after `display_name`, `job` or "an unreadable job", and returns `JobOutcome::Failed`. It is never retried.
- Retries: `retry_or_fail` releases a failed attempt after its backoff unless `retry` is false or the job is out of tries (`attempts >= tries`, or the `retry_for` window has passed). `tries` counts releases too.
- `max_errors` counts failed attempts in the default cache store under `laravel:job-errors:{id}` for 24 hours, and also counts a run that stopped its worker (`laravel:job-running:{id}`). When the cache is unreachable the error isn't counted.
- Timeout: `tokio::time::timeout(self.timeout, ..)` cancels the attempt at its next `.await` and fails it with `JobTimedOut`, with `retry: true`. There is no `failOnTimeout` equivalent, so a timeout is retried while tries remain.
- A failed-for-good job runs the registered `failed` hook (`Payload::run_failed_hook`). This also happens for an unsupported `version` when the job name is registered: the hook restores the job from the foreign `data` and runs. The `another_version_fails_for_good_without_running_or_retrying` test records it.

### Redis driver

`crates/queue/src/queue/redis.rs`:

| Key | Type | Holds |
| --- | --- | --- |
| `queues:{name}` | list | ready job IDs |
| `queues:{name}:delayed` | zset | IDs scored by due time (ms) |
| `queues:{name}:reserved` | zset | IDs scored by when the lease lapses (ms) |
| `queues:{name}:payloads` | hash | ID to payload JSON |
| `queues:{name}:attempts` | hash | ID to reserve count |
| `queues:{name}:notify` | list | wake-up tokens for `BLPOP` |

- The list holds a driver-generated UUIDv7 (`crate::str::uuid7()` in `push`), not the payload's `id`. The payload lives in the `payloads` hash. This differs from Laravel PHP, which keeps the payload itself in the list and in the `reserved` zset (from the Laravel docs and the PHP driver, not checked here).
- The attempt counter lives in the `attempts` hash, not in the payload.
- Lease: `LEASE = 60s`, renewed every `HEARTBEAT = 15s` while the job runs (`crates/queue/src/queue/driver.rs`). `RENEW` rewrites the `reserved` score. A job whose worker dies becomes available again after at most 60s.
- Keys have no prefix. #486 adds one.

### Database driver

`crates/queue/src/queue/database.rs`: the `jobs` table is `queue`, `payload`, `attempts`, `reserved_at`, `available_at`, `created_at`, where the three time columns are `Timestamp` values. #424 states that Laravel PHP stores Unix-second integers there. The lease is the same `LEASE`, renewed by updating `reserved_at`. A foreign producer can insert a row if it writes the Rust column types.

## Proposal

### The foreign envelope (version 1)

A JSON object that a non-Rust producer writes as the queue payload. It is a strict subset of what `Payload` reads today, so existing workers can run it, and the contract is defined by the subset.

```json
{
    "version": 1,
    "id": "0199f3c2-0000-7000-8000-0000000000a1",
    "job": "invoices.send",
    "data": { "invoice_id": 42, "note": "from php" },
    "dispatched_at": 1800000000
}
```

(This is `tests/fixtures/queue/php_envelope_v1.json`.)

| Field | Required | Meaning |
| --- | --- | --- |
| `version` | yes | Integer, `1`. |
| `id` | yes | A UUID string, unique per job. Used for failed-job records and events. |
| `job` | yes | The `#[job(name = "..")]` of a registered Rust job. Used only as an allowlist key. |
| `data` | yes | A JSON **object** holding the job struct's fields. PHP must send `{}`, not `[]`, for an empty one. |
| `dispatched_at` | yes | Unix seconds when the producer dispatched it. |
| `display_name` | no | A label for logs and `queue:failed`. |
| `context` | no | A JSON object of logged context values. |

Not part of the contract, and ignored or rejected for a foreign producer: `hidden_context`, `chain`, `batch`, `group`, `deduplication_id`, `debounce_id`, `trace`, and everything PHP's own payload uses.

Rust jobs that accept foreign jobs should use `#[job(name = "..")]` with a name that never changes. The default name is a type path, which changes when the type moves.

### Stability and versioning

- Within `version: 1`, the required fields and their types never change, and new optional fields only add. Consumers ignore unknown fields.
- A change that removes or retypes a field, or changes what a field means, bumps `version`. A worker that sees a version it doesn't support fails the job once without retrying, as `Payload::run` does today. A worker may support several versions at once during a migration.
- The `data` shape belongs to the job's owner, not the framework. Changing a job's struct is a contract change between the PHP and Rust applications. The envelope only guarantees where `data` sits.
- Open question: whether the contract is "the subset of `Payload` that the tests pin" (no code) or a separate `ForeignEnvelope` type that decodes strictly and converts to `Payload` (new code, but the allowlist of fields is enforced by the type).

### Security model

The Rust worker never executes what the payload names. Rules:

1. **No PHP deserialization, ever.** The worker never reads `data.command` or `data.commandName`, and the framework must not add a PHP `unserialize` implementation. A payload written by PHP's own queue serializer fails to decode (see Measured behavior), which is the desired result.
2. **The job name is an allowlist key.** `job` selects among jobs the application registered with `#[job]`. It is never a class, path or command. An unregistered name fails once.
3. **Typed decoding.** `data` is decoded into the job's struct with serde. Wrong types fail without retry (`Undecodable`). Jobs should use small structs of primitive fields. Fields that are database models are restored by key, so a foreign producer chooses which row is loaded. Treat model keys in `data` as untrusted input.
4. **Strict envelope.** Control fields like `chain`, `batch` and `hidden_context` shouldn't be honored from a foreign producer, because they let it queue other registered jobs. Today `Payload` honors them (recorded by a test). A strict envelope type or an ingest step would drop them.
5. **Size cap.** Today the Redis and database drivers store any size. The SQS driver limits messages to 1 MiB (`docs/queues.md`). An ingest step should reject a payload above a configured size (suggested default 1 MiB) before decoding.
6. **Open question: an opt-in `external` flag.** A job marked `#[job(external)]` could be the only kind a foreign payload may name, so an app's internal jobs (which may do privileged things, like a workflow `Advance`) can't be queued by anything that can write to the Redis list. Without it, anything that can write to the queue can run any registered job with chosen data. That is already true today for any writer to the queue, but the RFC makes it a documented, visible decision.

The producer and the queue backend are trusted to the extent that whoever can write to the queue can run an `external` job with chosen data. Network access to Redis and the database remains the first control.

### Retry, acknowledgement and timeout differences from PHP

The envelope carries no retry settings. The Rust job's `#[job(..)]` options decide. A PHP developer moving a job needs these differences spelled out (PHP facts are from the Laravel queue documentation):

| Topic | Laravel PHP | Laravel Rust |
| --- | --- | --- |
| Tries default | `--tries=1` on the worker, `$tries` on the job, `0` means unlimited | `DEFAULT_TRIES = 1`, set with `#[job(tries = n)]`, no worker flag, counts releases (`worker.rs`) |
| Redelivery of a lost job | `retry_after` (default 90s) fixed from reservation. A job running longer is run again by another worker | 60s lease renewed every 15s while the worker lives, so a long job isn't redelivered. After a crash it returns within 60s (`driver.rs`). #644 proposes an opt-in fixed lifetime |
| Error budget | `$maxExceptions` | `max_errors`, counted in the cache, and a worker crash counts as an error (`worker.rs`) |
| Timeout | `$timeout` kills the worker process. `$failOnTimeout` decides if a timeout fails the job or retries it | `timeout` (default 60s) cancels the future at the next `.await`. The attempt is then retried while tries remain. There is no `failOnTimeout` equivalent |
| Retry window | `retryUntil()` | `retry_for`, replaces `tries` |
| Backoff | `$backoff` | `backoff = [..]`, last value repeats |
| Failure record | `failed_jobs` table with the PHP payload | `failed_jobs` with the Rust payload (`database.rs`) |

A job that must behave the same on both sides should set `tries`, `timeout` and `max_errors` explicitly on the Rust side.

## Measured behavior

`tests/queue_worker.rs`, module `php_interop`, with the fixture, run against the SQLite database queue. They record today's behavior and do not promise it.

- The fixture decodes and runs the registered job once. It's deleted and no failed job is recorded.
- Unknown top-level and `data` fields are ignored.
- `version` 0 or 2: one failed job, never released for retry, with the message from `Payload::run`. The registered `failed` hook still runs on the foreign data.
- A PHP-style payload (`uuid`, `displayName`, `job` as a handler string, `data.commandName`, `data.command` holding a serialized object, no `version`) fails without running anything, is not retried, and is recorded in `failed_jobs` with a freshly generated ID because `id` is missing. The error is ``a queued job couldn't be read: missing field `version` at line 1 column 405``. This is correct but unhelpful: it doesn't say that this is a PHP payload, and the column is the only hint. A clearer message, for example naming the missing required fields, is a possible follow-up.
- An unregistered `job` fails once. It's recorded in `failed_jobs` with ``no job named `X` is registered: ...``, and emits `JobFailed` and `JobProcessed`.
- Empty `data`: `{}` works for a job with no fields and for a job whose fields are all optional. `[]` works for a job with no fields but fails for a job with only optional fields, with ``expected an object, found []``. So PHP's `json_encode([])` is accepted by some jobs and rejected by others, which is why the envelope requires `{}`.
- `data` of the wrong type (a string where a number is expected, a missing field, a string, `null`) fails once with a precise ``the job `X` couldn't be decoded: ...`` message, and is not retried.

## Transport options

Orthogonal to the envelope: where does a PHP app put it?

**Option A: document the Rust Redis layout.** PHP writes with a Lua script equivalent to `PUSH` in `redis.rs` (`hset payloads`, `rpush` the list and `notify`, or `zadd delayed`). The layout becomes a contract.
- Pro: no Rust code, works now, behaves like every other Rust job (lease, heartbeat, attempts).
- Con: freezes six keys and three Lua scripts that other PRs are changing (#486 prefix, #622 codec, #644 reservation, #583 and #418 delay and release rounding, #415 subsecond `dispatched_at`). PHP must reimplement the scripts and keep them in sync.

**Option B: a PHP-compatible Redis layout.** The Rust driver reads (and optionally writes) the keys Laravel PHP's Redis queue uses, so the PHP app dispatches normally and a Rust worker consumes.
- Pro: no PHP-side code beyond a job that serializes the envelope.
- Con: PHP's list holds the payload and its `reserved` zset holds the payload, and the attempt count lives in the payload. That is a second driver or a mode of this one, with different acknowledgement and `retry_after` behavior, and a larger change to the driver than any open PR. Also conflicts with #644's "the same storage format" intent.

**Option C: an ingest entry.** The framework exposes one narrow way in that validates the envelope and pushes onto a normal Rust queue: for example `queue::ingest(raw_json, connection, queue)` called from an HTTP route, a console command, or a poller of a PHP-owned list or SQS queue.
- Pro: the envelope is validated by one code path (strict type, size cap, allowlist) before it touches the queue. The Redis, database and SQS layouts stay private. Works with any transport PHP can reach, including HTTP.
- Con: new public API and a hop (HTTP, or a poller process), which the application owns and must secure.

Relation to open work:

- **#486 (Redis key prefix)**: not duplicated here. With it, Option A's PHP script needs the prefix and the `{name}` hash tag. Option C avoids this.
- **#622 (`PayloadCodec`)**: a codec changes the stored bytes, so Option A needs the codec too. Option C doesn't.
- **#644 (fixed reservation lifetime)**: makes the Rust redelivery behave like PHP's `retry_after` for jobs that opt in. It doesn't change the envelope.
- **#583, #418** (delayed and release timing, retry deadline checks): change Lua scripts and timestamp rounding, which Option A freezes.
- **#415** (subsecond retry window): adds a fractional part next to `dispatched_at`. It needs to be an optional field in the envelope, with `dispatched_at` in whole seconds staying valid.
- **#668** (database table prefix): affects only database transports. The `jobs` timestamp column mismatch from #424 is a separate problem.

My recommendation to discuss: C as the supported route, A documented as unsupported or best effort until the layout stabilizes.

## Example: producing the envelope in PHP

```php
<?php

use Illuminate\Support\Str;

// Use `new stdClass` or `(object) []` for empty data: json_encode([]) is `[]`, not `{}`.
$data = ['invoice_id' => 42, 'note' => 'from php'];

$payload = json_encode([
    'version' => 1,
    'id' => (string) Str::uuid(),
    'job' => 'invoices.send',            // a Rust #[job(name = "invoices.send")]
    'data' => $data === [] ? new stdClass : $data,
    'dispatched_at' => time(),
], JSON_THROW_ON_ERROR);
```

How `$payload` reaches the worker is the transport question above.

## Open questions for maintainers

1. Does the project want to support PHP-to-Rust dispatch at all, and as a framework feature or a package (#424 question 3)?
2. Which transport: A, B or C? Is it acceptable to freeze the Redis layout (A) given the PRs listed above?
3. Should the contract be a pinned subset of `Payload`, or a separate strict `ForeignEnvelope` type?
4. Should `chain`, `batch`, `hidden_context` and the other control fields be refused from foreign producers? Today they are honored.
5. Do we want an opt-in `external` flag on `#[job]`, and should an unmarked job be unreachable from a foreign payload?
6. Size cap: which default, and enforced where?
7. Should the unreadable-payload error recognize PHP's payload shape and say so? Today the message is only `missing field `version``.
8. Should the unsupported-`version` path skip the `failed` hook, since it restores the job from data the worker can't interpret?
9. Which versioning promise: additive-only within a version, with how many versions a worker must read?
10. `[]` for empty `data`: reject always (consistent), or accept as `{}` in the strict envelope type?
11. Should `tries`, `timeout` and `max_errors` ever come from the envelope, or only from the Rust job?
12. Is a `failOnTimeout` equivalent wanted on the Rust side for migrated jobs?
13. The Rust-to-PHP callback direction (#424 point 4): in scope for a later RFC?

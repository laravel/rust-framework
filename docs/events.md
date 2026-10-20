# Events

- [Introduction](#introduction)
- [Built-in events](#built-in-events)
- [Defining events and listeners](#defining-events-and-listeners)
- [Registering listeners](#registering-listeners)
- [Discovering tagged listeners](#discovering-tagged-listeners)
- [Dispatching events](#dispatching-events)
    - [Event metadata](#event-metadata)
    - [Failures and cancellation](#failures-and-cancellation)
    - [Background dispatch](#background-dispatch)
- [Database transactions](#database-transactions)
    - [Dispatching events after commit](#dispatching-events-after-commit)
    - [Handling events after commit](#handling-events-after-commit)
    - [Commit behavior](#commit-behavior)
- [Testing events](#testing-events)
    - [Faking selected events](#faking-selected-events)
    - [Fake lifetime and isolation](#fake-lifetime-and-isolation)

<a name="introduction"></a>
## Introduction

Events let you decouple the parts of your application. When something happens, such as a customer placing an order, you dispatch an event, and any number of listeners react to it independently. Your order code doesn't need to know that a receipt gets emailed or an audit log gets written.

In Laravel Omega, an event is a plain Rust struct that carries the data, and listeners are async functions. Mark a listener with `#[listener]` and Laravel Omega discovers it for you, or register functions and closures yourself.

<a name="built-in-events"></a>
## Built-in events

Framework events use the same listeners and fakes as application events:

| Module | Events | Guide |
| --- | --- | --- |
| `cache::events` | `RetrievingKey`, `RetrievingManyKeys`, `CacheHit`, `CacheMissed`, `WritingKey`, `WritingManyKeys`, `KeyWritten`, `KeyWriteFailed`, `ForgettingKey`, `KeyForgotten`, `KeyForgetFailed`, `CacheFlushing`, `CacheFlushed`, `CacheFlushFailed`, `CacheFailedOver` | [Cache](cache.md#events) |
| `db::events` | `ConnectionEstablished`, `QueryExecuted`, `TransactionBeginning`, `TransactionCommitting`, `TransactionCommitted`, `TransactionRolledBack` | [Database](database.md#events) |
| `redis::events` | `CommandExecuted`, `CommandFailed` | [Redis](redis.md#events) |
| `http::client::events` | `RequestSending`, `ResponseReceived`, `ConnectionFailed` | [HTTP client](http-client.md#events) |
| `console::events` | `ArtisanStarting`, `CommandStarting`, `CommandFinished` | [Console](console.md#events) |
| `schedule::events` | `ScheduledTaskStarting`, `ScheduledTaskFinished`, `ScheduledTaskSkipped`, `ScheduledTaskFailed` | [Scheduling](scheduling.md#events) |
| `view::events` | `ViewCreating`, `ViewComposing` | [Views](views.md#events) |
| `foundation::events` | `MessageLogged` | [Logging](logging.md#events) |

Built-in events are observational notifications, not operation controls. Laravel Omega reports each listener error or unwinding panic and continues with later listeners. Listener failures cannot prevent an operation, replace its result, trigger a retry, or change a command's exit code. Use the component's hooks or application logic to control an operation.

Framework notification delivery ignores event-level and listener-level after-commit deferral, including `listen_after_commit`. Notifications describe occurrences, even when the surrounding transaction later rolls back. Use an application-defined event with [after-commit delivery](#database-transactions) for work that requires committed data.

Async producers await listeners in registration order, so listener latency delays the caller. Cancelling the caller can interrupt delivery and prevent the operation from continuing. Synchronous producers, Redis observations, and cache failover notifications use best-effort background delivery. Their guides describe context, admission, ordering, and shutdown behavior. Background delivery does not guarantee completion.

These rules apply to framework-produced notifications. Public `event::dispatch` and `event::dispatch_background` retain their fail-fast and after-commit behavior. The following sections describe those public dispatch APIs.

Database and Redis events require their Cargo features. All events expose dispatch-time [metadata](#event-metadata) through the listener's `Event<T>` handle.

<a name="defining-events-and-listeners"></a>
## Defining events and listeners

An event is a struct that derives `Event`. Its data must be `Send + Sync + 'static`, so use owned values instead of borrowing from a request:

```rust
use laravel::event::Event;

#[derive(Event)]
pub struct OrderPlaced {
    pub order_id: u64,
    pub email: String,
}
```

A listener takes an `Event<T>` as its first argument, followed by up to fifteen `Inject<T>` services, and returns `()` or `laravel::Result<()>`:

```rust
use laravel::container::Inject;
use laravel::event::Event;

async fn send_receipt(
    event: Event<OrderPlaced>,
    mailer: Inject<Mailer>,
) -> laravel::Result<()> {
    mailer.send_receipt(event.order_id, &event.email).await?;
    Ok(())
}
```

`Event<T>` dereferences to your struct. Every listener shares the same payload, so your event doesn't need `Clone` or `Serialize`.

Listeners run in the dispatching task's application context, so configuration, tracing, and `once` memos work as usual, and injected services are the same instances your handlers receive. If a service is missing, dispatch returns an error naming the listener and the service.

<a name="registering-listeners"></a>
## Registering listeners

To register listeners yourself, use `with_events` in `src/app.rs`. The event type is inferred from each function's first argument:

```rust
Application::configure()
    .with_events(|events, _config| {
        events.listen(send_receipt);
        events.listen(record_order);
    })
```

Closures work too, as long as they're `Send + Sync + 'static`. If you register the same listener twice, it runs twice.

Packages register listeners through `app.events()` in their service provider's `register` method:

```rust
fn register(&self, app: &mut Registrar) {
    app.events().listen(send_receipt);
}
```

Providers register their listeners first, in provider order. Laravel Omega then discovers the application's tagged listeners, and finally your `with_events` callbacks run. Configuration is final at this point, but services aren't built yet, so listeners resolve their services when they run. Once the application is created, you can't add or remove listeners.

<a name="discovering-tagged-listeners"></a>
## Discovering tagged listeners

Instead of registering a listener by hand, you may mark it with the `#[listener]` attribute:

```rust
use laravel::event::{Event, listener};

#[listener]
async fn record_order(event: Event<OrderPlaced>, audit: Inject<AuditLog>) {
    audit.record_order(event.order_id).await;
}
```

Laravel Omega discovers tagged functions in your application's library, the crate named `app` by `[lib] name = "app"` in the skeleton's `Cargo.toml`. Put them in any module, such as `src/listeners/`, as long as you declare the module with `mod` so it's compiled. Listeners must be async, and can't be generic or unsafe.

If your application's library has a different name, enable discovery for it:

```rust
Application::configure()
    .with_events(|events, _| {
        events.discover(env!("CARGO_CRATE_NAME"));
    })
```

Packages opt in the same way, by calling `app.events().discover(env!("CARGO_CRATE_NAME"))` from their provider's `register` method. Laravel Omega registers discovered listeners once per crate, in Rust path order.

> [!WARNING]
> Don't also pass a tagged listener to `listen`, or it will run twice.

<a name="dispatching-events"></a>
## Dispatching events

Dispatch an event from a handler, service, or console command by calling `dispatch` on it:

```rust
OrderPlaced {
    order_id: order.id,
    email: order.email.clone(),
}.dispatch().await?;
```

Listeners for that exact type run one after another, in registration order. They run only when you await the dispatch. Listeners may dispatch other events, and dispatching an event without listeners succeeds.

To handle a failure without failing the request, report it yourself:

```rust
if let Err(error) = order_placed.dispatch().await {
    laravel::report(error);
}
```

Outside a request or command, dispatch inside an application scope:

```rust
app.scope(order_placed.dispatch()).await?;
```

The `dispatch` and `dispatch_background` methods come from `#[derive(Event)]`. Types without the derive dispatch through the functions of the same name, such as `laravel::event::dispatch(order_placed)`, which is useful for types from other crates.

Boot hooks and service factories may dispatch events too. A listener that a factory waits for can't inject the service that factory is building, because that service doesn't exist yet. Resolving it fails as a [cycle](container.md#when-something-goes-wrong).

<a name="event-metadata"></a>
### Event metadata

Every `Event<T>` handle carries metadata captured once when dispatch begins. The payload struct stays unchanged. Listeners read the metadata with `event.metadata()`:

| Field | Value |
| --- | --- |
| `occurred_at` | A UTC `time::Timestamp` from the application's clock, including test time travel |
| `invocation_id` | The originating request or console invocation's `context::InvocationId`, or `None` outside an invocation |

Use these fields when recording events for an invocation timeline:

```rust
use laravel::event::Event;

async fn log_order(event: Event<OrderPlaced>) {
	tracing::info!(
		occurred_at = %event.metadata().occurred_at,
		invocation_id = ?event.metadata().invocation_id,
		order_id = event.order_id,
		"Order placed",
	);
}
```

Awaited dispatch captures metadata when its future is first polled. Background dispatch captures it before scheduling listeners. Events and listeners that wait for a transaction to commit retain the original metadata, not the commit time. `MessageLogged` captures its metadata when the logger observes the message, before scheduling its listeners. Cloned handles, other listeners, and [fake snapshots](#testing-events) share the same metadata.

For HTTP requests, the invocation ID matches the request's `X-Request-Id` response header. Each console invocation generates a fresh ID before application boot, including nested commands and command tests. A nested command has its own ID. When the caller resumes, its original ID is unchanged.

Background work that retains the context also retains the invocation ID. Application boot hooks run in a shared application-wide context without an invocation ID, even when a console command triggers boot. Application scopes and service factories without an invocation context also have no ID. Background listeners still inherit tracing spans. An invocation ID is not a distributed trace ID.

The timestamp records dispatch time, not when you constructed the payload or started the operation it describes. Log this captured timestamp rather than the listener's current time. Timestamps can match, and wall clocks can move backwards. They do not guarantee an exact order between concurrent events or across servers. Background delivery remains best effort, not a durable audit trail.

<a name="failures-and-cancellation"></a>
### Failures and cancellation

The first listener error stops dispatch, and `dispatch` returns that error to the caller unchanged. Later listeners don't run, and nothing undoes the work of earlier ones. If an HTTP handler returns the error, it goes through normal [exception handling](errors.md).

A listener can't stop propagation, so put authorization and validation before the operation that raises the event. If the dispatch future is cancelled, such as when a request times out, the current listener is dropped and the rest don't run.

Listeners don't roll back a database transaction they run in. To wait for the transaction's outcome, [hold them until it commits](#database-transactions).

<a name="background-dispatch"></a>
### Background dispatch

When a request should finish without waiting for its listeners, dispatch in the background:

```rust
order_placed.dispatch_background()?;
```

There's no `.await`. The call schedules the work immediately with the caller's context and tracing span, and its result says only whether scheduling succeeded. The application's exception handler reports listener errors and panics, and the first failure still skips later listeners.

During graceful shutdown, the server waits for background events up to its deadline, then cancels the rest. [Console commands](console.md#background-work) wait the same way when they finish. Once shutdown begins, `dispatch_background` rejects new events. Background dispatch requires a Tokio runtime.

> [!WARNING]
> Background events run in the current process, with no durable storage or retries. Nested command invocations, test command invocations, and custom runtimes don't wait for them, so await `dispatch` when completion matters.

<a name="database-transactions"></a>
## Database transactions

Listeners often send emails or call other services. Inside a database transaction, that work could act on data that later rolls back. For public application dispatch, Laravel Omega can hold an event, or individual listeners, until the transaction commits. Framework-produced [built-in notifications](#built-in-events) ignore this deferral.

<a name="dispatching-events-after-commit"></a>
### Dispatching events after commit

To hold every dispatch of an event, mark the event type with `#[event(after_commit)]`:

```rust
use laravel::event::Event;

#[derive(Event)]
#[event(after_commit)]
pub struct OrderPlaced {
    pub order_id: i64,
}
```

Dispatching it inside a [transaction](database.md#transactions) holds the event until the outermost transaction commits, and discards it if the transaction rolls back. With no transaction in progress, the event dispatches immediately:

```rust
connection.transaction(async |tx| {
    let order = tx.query("INSERT INTO orders (total) VALUES (?)").bind(total).insert().await?;
    OrderPlaced { order_id: order.last_insert_rowid() }.dispatch().await?;
    Ok(())
}).await?;
```

Inside the transaction, `dispatch` returns as soon as it holds the event. `dispatch_background` holds the event the same way and schedules it when the transaction commits. Generic event types can't wait for commit.

<a name="handling-events-after-commit"></a>
### Handling events after commit

When only some listeners should wait, mark those listeners instead:

```rust
use laravel::container::Inject;
use laravel::event::{Event, listener};

#[listener(after_commit)]
async fn send_receipt(event: Event<OrderPlaced>, mailer: Inject<Mailer>) -> laravel::Result<()> {
    mailer.send_receipt(event.order_id).await
}
```

To register one yourself, use `events.listen_after_commit(send_receipt)`. The event's other listeners still run immediately, in registration order. Each marked listener waits for the outermost transaction to commit, and Laravel Omega discards it if the transaction rolls back. With no transaction in progress, a marked listener runs in turn like any other. In a background dispatch, the marked listeners run in their own background task once the transaction commits.

<a name="commit-behavior"></a>
### Commit behavior

Held listeners run after the transaction commits and releases its connection, so they can query the committed data. They run in the order they were held, alongside other [`db::after_commit`](database.md#after-commit-work-from-business-logic) work, and follow the same rules:

- The transaction helper returns the first error as `laravel::db::AfterCommitError`. A background dispatch that can't be scheduled because the application is shutting down counts as an error. The data stays committed, and the transaction isn't retried.
- Work held in a savepoint waits for the outermost commit, and Laravel Omega discards it if that savepoint rolls back.
- Work belongs to the transaction of the current task, including tasks spawned with `task::spawn`. Manual transactions hold work only inside `tx.scope`.
- Held work lives in memory, so it's lost if the process exits before the listeners finish.

<a name="testing-events"></a>
## Testing events

Call `event::fake()` to record dispatched events without running their listeners, then make assertions on the handle it returns:

```rust
use laravel::Application;
use laravel::event;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn placing_an_order_dispatches_an_event(app: Application) {
    let events = event::fake();

    app.post("/orders")
        .json(&serde_json::json!({ "product_id": 123 }))
        .await
        .assert_created();

    events.assert_dispatched::<OrderPlaced>();
    events.assert_dispatched_where::<OrderPlaced>(|event| event.order_id == 42);
    events.assert_dispatched_times::<OrderPlaced>(1);
}
```

You may also use `assert_not_dispatched::<T>()`, `assert_nothing_dispatched()`, and `assert_not_dispatched_where`, which checks that no payload matches a predicate. A failing assertion names the event type and how many of that type were dispatched. To inspect payloads yourself, `events.dispatched::<OrderPlaced>()` returns a `Vec<Event<OrderPlaced>>` in dispatch order.

Fakes check that your code emits an event. Test listeners themselves separately, with normal dispatch and test implementations of their services.

<a name="faking-selected-events"></a>
### Faking selected events

To fake only some events, select their types before exercising the application:

```rust
let events = event::fake()
    .only::<OrderPlaced>()
    .only::<OrderCancelled>();
```

Other events run their listeners normally and aren't recorded. `assert_nothing_dispatched` checks only the selected types.

To fake every event except some, use `except`. The excepted events run their listeners as usual:

```rust
let events = event::fake().except::<OrderShipped>();
```

<a name="fake-lifetime-and-isolation"></a>
### Fake lifetime and isolation

The fake stays active while its handle is alive. Dropping it restores normal dispatch:

```rust
{
    let events = event::fake();
    order_placed.dispatch().await?;
    events.assert_dispatched::<OrderPlaced>();
}

// Listeners run again.
another_order_placed.dispatch().await?;
```

Fakes belong to the application, so they cover its requests, commands, and scopes, and separate test applications never share one. Nested fakes keep separate recordings, and the newest one is in control until you drop it. `#[laravel::test]` provides the application context for you. With an application you create yourself, install and use the fake inside `app.scope(async { ... })`.

A faked `dispatch_background` records the event before returning and doesn't run listeners. Dispatches rejected at shutdown aren't recorded. Inside a transaction, the fake records [`#[event(after_commit)]`](#dispatching-events-after-commit) events when the transaction commits, and not at all if it rolls back.

# Events

- [Introduction](#introduction)
- [Defining Events and Listeners](#defining-events-and-listeners)
- [Registering Listeners](#registering-listeners)
- [Discovering Tagged Listeners](#discovering-tagged-listeners)
- [Dispatching Events](#dispatching-events)
    - [Failures and Cancellation](#failures-and-cancellation)
    - [Background Dispatch](#background-dispatch)
- [Database Transactions](#database-transactions)
    - [Dispatching Events After Commit](#dispatching-events-after-commit)
    - [Handling Events After Commit](#handling-events-after-commit)
    - [Commit Behavior](#commit-behavior)
- [Testing Events](#testing-events)
    - [Faking Selected Events](#faking-selected-events)
    - [Fake Lifetime and Isolation](#fake-lifetime-and-isolation)

<a name="introduction"></a>
## Introduction

Events are a simple way to decouple the parts of your application. When something happens, such as an order being placed, you dispatch an event, and any number of listeners react to it independently. Your order code doesn't need to know that a receipt gets emailed or an audit log gets written.

In Laravel Omega, an event is a plain Rust struct carrying the data, and listeners are async functions. Mark a listener with `#[listener]` and it's discovered automatically, or register functions and closures yourself.

<a name="defining-events-and-listeners"></a>
## Defining Events and Listeners

Events need no derives or framework trait. Their data must be `Send + Sync + 'static`, so use owned values rather than borrowing from a request:

```rust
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

Listeners run in the dispatching task's application context, so configuration, tracing and `once` memos work as usual, and injected services are the same instances your handlers receive. If a service is missing, dispatch returns an error naming the listener and the service.

<a name="registering-listeners"></a>
## Registering Listeners

To register listeners yourself, use `with_events` in `src/app.rs`. The event type is inferred from each function's first argument:

```rust
Application::configure()
    .with_events(|events, _config| {
        events.listen(send_receipt);
        events.listen(record_order);
    })
```

Closures work too, as long as they're `Send + Sync + 'static`. Registering the same listener twice runs it twice.

Packages register listeners through `app.events()` in their service provider's `register` method:

```rust
fn register(&self, app: &mut Registrar) {
    app.events().listen(send_receipt);
}
```

Providers register first, in provider order, then the application's tagged listeners are discovered, then your `with_events` callbacks run. Configuration is final at this point, but services haven't been built yet, so listeners resolve their services when they run. Once the application is created, its listeners are fixed.

<a name="discovering-tagged-listeners"></a>
## Discovering Tagged Listeners

Rather than registering a listener by hand, you may mark it with the `#[listener]` attribute:

```rust
use laravel::event::{Event, listener};

#[listener]
async fn record_order(event: Event<OrderPlaced>, audit: Inject<AuditLog>) {
    audit.record_order(event.order_id).await;
}
```

Laravel Omega discovers tagged functions in your application's library, the crate named `app` by `[lib] name = "app"` in the skeleton's `Cargo.toml`. Put them in any module, such as `src/listeners/`, as long as the module is declared with `mod` so it's compiled. Listeners must be async, and can't be generic or unsafe.

If your application's library has a different name, enable discovery for it:

```rust
Application::configure()
    .with_events(|events, _| {
        events.discover(env!("CARGO_CRATE_NAME"));
    })
```

Packages opt in the same way, by calling `app.events().discover(env!("CARGO_CRATE_NAME"))` from their provider's `register` method. Discovered listeners are registered once per crate, in Rust path order.

> [!WARNING]
> Don't also pass a tagged listener to `listen`, or it will run twice.

<a name="dispatching-events"></a>
## Dispatching Events

Dispatch an event with `laravel::event::dispatch` from a handler, service or console command:

```rust
use laravel::event;

event::dispatch(OrderPlaced {
    order_id: order.id,
    email: order.email.clone(),
}).await?;
```

Listeners for that exact type run one after another, in registration order, and must be awaited to run at all. Listeners may dispatch other events, and an event without listeners simply succeeds.

To handle a failure without failing the request, report it yourself:

```rust
if let Err(error) = event::dispatch(order_placed).await {
    laravel::report(error);
}
```

Outside a request or command, dispatch inside an application scope:

```rust
app.scope(event::dispatch(order_placed)).await?;
```

Boot hooks and service factories may dispatch events too. A listener that a factory waits for can't inject the service that factory is building, since it isn't built yet: resolving it fails as a [cycle](container.md#when-something-goes-wrong).

<a name="failures-and-cancellation"></a>
### Failures and Cancellation

The first listener error stops dispatch and is returned to the caller unchanged. Later listeners don't run, and earlier ones aren't undone. Returned from an HTTP handler, the error goes through normal [exception handling](errors.md).

There's no way for a listener to stop propagation, so put authorization and validation before the operation that raises the event. If the dispatch future is cancelled, such as when a request times out, the current listener is dropped and the rest are skipped.

Listeners don't roll back a database transaction they run in. To wait for the transaction's outcome, [hold them until it commits](#database-transactions).

<a name="background-dispatch"></a>
### Background Dispatch

When a request should finish without waiting for its listeners, dispatch in the background:

```rust
event::dispatch_background(order_placed)?;
```

There's no `.await`: the work is scheduled immediately with the caller's context and tracing span, and the result only says whether scheduling succeeded. Listener errors and panics are reported through the application's exception handler, and the first failure still skips later listeners.

During graceful shutdown, the server waits for background events up to its deadline, then cancels the rest. [Console commands](console.md#background-work) wait the same way when they finish. New background dispatches are rejected once shutdown begins, and a Tokio runtime is required.

> [!WARNING]
> Background events run in the current process, with no durable storage or retries. Nested and test command invocations, and custom runtimes, don't wait for them, so use awaited dispatch when completion matters.

<a name="database-transactions"></a>
## Database Transactions

Listeners often send emails or call other services. Inside a database transaction, that work could act on data that later rolls back. To avoid that, Laravel Omega can hold an event, or individual listeners, until the transaction commits.

<a name="dispatching-events-after-commit"></a>
### Dispatching Events After Commit

To hold every dispatch of an event, mark the event type with `#[after_commit]`:

```rust
use laravel::event::after_commit;

#[after_commit]
pub struct OrderPlaced {
    pub order_id: i64,
}
```

Dispatching it inside a [transaction](database.md#transactions) holds the event until the outermost transaction commits, and discards it if the transaction rolls back. With no transaction in progress, the event dispatches immediately:

```rust
connection.transaction(|tx| Box::pin(async move {
    let order = tx.query("INSERT INTO orders (total) VALUES (?)").bind(total).insert().await?;
    event::dispatch(OrderPlaced { order_id: order.last_insert_rowid() }).await?;
    Ok(())
})).await?;
```

Inside the transaction, `dispatch` returns as soon as the event is held. `dispatch_background` holds the event the same way and schedules it when the transaction commits. Generic event types can't be marked.

<a name="handling-events-after-commit"></a>
### Handling Events After Commit

When only some listeners should wait, mark those listeners instead:

```rust
use laravel::container::Inject;
use laravel::event::{Event, listener};

#[listener(after_commit)]
async fn send_receipt(event: Event<OrderPlaced>, mailer: Inject<Mailer>) -> laravel::Result<()> {
    mailer.send_receipt(event.order_id).await
}
```

To register one yourself, use `events.listen_after_commit(send_receipt)`. The event's other listeners still run immediately, in registration order, while each marked listener waits for the outermost transaction to commit and is discarded on rollback. With no transaction in progress, a marked listener runs in turn like any other. In a background dispatch, the marked listeners run in their own background task once the transaction commits.

<a name="commit-behavior"></a>
### Commit Behavior

Held listeners run after the transaction commits and its connection is released, so they can query the committed data. They run in the order they were held, alongside other [`db::after_commit`](database.md#after-commit-work-from-business-logic) work, and follow the same rules:

- The first error, including a background dispatch that can't be scheduled because the application is shutting down, is returned from the transaction helper as `laravel::db::AfterCommitError`. The data stays committed, and the transaction isn't retried.
- Work held in a savepoint waits for the outermost commit, and is discarded if that savepoint rolls back.
- Work belongs to the transaction of the current task, including tasks spawned with `task::spawn`. Manual transactions only hold work inside `tx.scope`.
- Held work lives in memory, so it's lost if the process exits before the listeners finish.

<a name="testing-events"></a>
## Testing Events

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

You may also use `assert_not_dispatched::<T>()`, `assert_not_dispatched_where` to check that no payload matches a predicate, and `assert_nothing_dispatched()`. A failing assertion names the event type and how many were dispatched. To inspect payloads yourself, `events.dispatched::<OrderPlaced>()` returns a `Vec<Event<OrderPlaced>>` in dispatch order.

Fakes check that your code emits an event. Test listeners themselves separately, with normal dispatch and test implementations of their services.

<a name="faking-selected-events"></a>
### Faking Selected Events

To fake only some events, select their types before exercising the application:

```rust
let events = event::fake()
    .only::<OrderPlaced>()
    .only::<OrderCancelled>();
```

Other events run their listeners normally and aren't recorded. `assert_nothing_dispatched` only checks the selected types.

To fake every event except some, which run their listeners as usual, use `except`:

```rust
let events = event::fake().except::<OrderShipped>();
```

<a name="fake-lifetime-and-isolation"></a>
### Fake Lifetime and Isolation

The fake stays active while its handle is alive. Dropping it restores normal dispatch:

```rust
{
    let events = event::fake();
    event::dispatch(order_placed).await?;
    events.assert_dispatched::<OrderPlaced>();
}

// Listeners run again.
event::dispatch(another_order_placed).await?;
```

Fakes belong to the application, so they cover its requests, commands and scopes, and separate test applications never share one. Nested fakes keep separate recordings, with the newest in control until it's dropped. `#[laravel::test]` provides the application context for you; with an application you create yourself, install and use the fake inside `app.scope(async { ... })`.

A faked `dispatch_background` records the event before returning and doesn't run listeners, though dispatches rejected at shutdown aren't recorded. Inside a transaction, [`#[after_commit]`](#dispatching-events-after-commit) events are recorded when it commits, and not at all if it rolls back.

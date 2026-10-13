# Events

Events describe something that happened. A plain Rust struct carries the data, and async listener functions do the work that follows. Application functions marked with `#[listener]` are discovered automatically; functions and closures can also be registered explicitly.

## Defining Events and Listeners

Events need no derives or framework trait. Their data must be `Send + Sync + 'static`, so use owned values rather than borrowing from a request:

```rust
pub struct OrderPlaced {
    pub order_id: u64,
    pub email: String,
}
```

A listener's first argument is `Event<T>`, followed by up to fifteen `Inject<T>` service arguments. Listeners return `()` or `laravel::Result<()>`:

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

`Event<T>` dereferences to your struct. Each listener receives a read-only handle to the same event; cloning the handle doesn't clone its payload. The event itself doesn't need `Clone` or `Serialize`.

Listeners inherit the dispatching task's application context, including configuration, tracing, context values and `once` memos. Their injected services are the same shared instances handlers receive. A missing service returns a dispatch error naming the listener and the service.

## Registering Listeners

To register listeners explicitly, use `with_events` in `src/app.rs`. The event type is inferred from the function's first argument:

```rust
Application::configure()
    .with_events(|events, _config| {
        events.listen(send_receipt);
        events.listen(record_order);
    })
```

Functions and closures are supported. Closures may capture shared application state and must be `Send + Sync + 'static`.

Packages register listeners through `app.events()` in a provider's `register`:

```rust
fn register(&self, app: &mut Registrar) {
    app.events().listen(send_receipt);
}
```

Every provider's `register` runs in provider order, then tagged listeners in the `app` crate are discovered, then the application's `with_events` callbacks run in the order they were added. Configuration is final, but services have not been built. Listeners resolve their dependencies when they execute. Listener definitions freeze at `try_create`; the configured dispatcher is available as a service during boot.

Registration happens during startup. Runtime dispatch reads the registry, so independent requests may dispatch concurrently. Registering the same listener twice runs it twice.

## Discovering Tagged Listeners

Mark a listener with the attribute:

```rust
use laravel::event::{Event, listener};

#[listener]
async fn record_order(event: Event<OrderPlaced>, audit: Inject<AuditLog>) {
    audit.record_order(event.order_id).await;
}
```

Laravel Omega automatically discovers tagged functions compiled into the application library named `app`, as configured by `[lib] name = "app"` in the skeleton's `Cargo.toml`. No discovery callback is needed in `src/app.rs`.

You can put tagged functions in any compiled application module, such as `src/listeners/`; declare modules with `mod` as usual. An unreferenced source file is not compiled and cannot be discovered. Generic, unsafe and non-async listeners are unsupported.

If your application uses a different library name, enable discovery from that crate:

```rust
Application::configure()
    .with_events(|events, _| {
        events.discover(env!("CARGO_CRATE_NAME"));
    })
```

Package discovery remains opt-in. A package may discover its own tagged functions by calling `app.events().discover(env!("CARGO_CRATE_NAME"))` from its provider's `register`. Tagged functions from other crate names aren't activated automatically.

Discovery appends listeners in fully qualified Rust-path order, once per crate per application. Calling `discover("app")` again in a builder callback doesn't register the automatic listeners twice. Explicit listeners retain their registration order. Avoid also passing a discovered tagged function to `listen`; doing so runs it twice.

## Dispatching Events

Use `laravel::event::dispatch` from a handler, service or console command:

```rust
use laravel::event;

event::dispatch(OrderPlaced {
    order_id: order.id,
    email: order.email.clone(),
}).await?;
```

Dispatch awaits each listener sequentially, in registration order. Only listeners for that exact Rust type run. No listeners means success. Listeners may dispatch other events.

You must await the future to execute the listeners. To handle failure locally without failing the request:

```rust
if let Err(error) = event::dispatch(order_placed).await {
    laravel::report(error);
}
```

Outside a request or command, run dispatch inside an application scope:

```rust
app.scope(event::dispatch(order_placed)).await?;
```

Service factories and boot hooks run before the application is ready, so dispatching from them panics, saying so.

## Failures and Cancellation

The first listener error stops dispatch and returns unchanged to the caller. Later listeners do not run, and earlier side effects are not undone. Returning the error from an HTTP handler uses the normal exception reporting and rendering behavior.

There is no propagation-control API. Returning `Ok(())` early skips that listener's own work; other listeners still run. Put authorization and validation before the operation that raises an event.

Cancelling the dispatch future drops the current listener's future and skips remaining listeners. This happens naturally when an enclosing request times out. Listeners don't roll back a database transaction they run in; to wait for its outcome, [hold them until commit](#database-transactions).

## Background Dispatch

When a request should finish before listeners do, dispatch explicitly in the background:

```rust
event::dispatch_background(order_placed)?;
```

This schedules work immediately, without `.await`. Its result only indicates whether the work could be scheduled. It preserves the caller's context and tracing span. Listener errors and panics are reported through the application's exception handler; the first failure still skips later listeners.

The server waits for admitted background events during graceful shutdown, up to its configured deadline, then cancels remaining work. [Console commands](console.md#background-work) wait the same way when they finish. New background dispatches are rejected once shutdown begins. A Tokio runtime is required.

Background events run in the current process. They have no durable storage, retries or guarantee of completion if the process exits. Nested and test command invocations, and custom runtimes, do not wait for background work; use awaited dispatch when completion is required.

## Database Transactions

Listeners often send emails or call other services. Inside a database transaction, that work could act on data that later rolls back. Laravel Omega can hold an event, or individual listeners, until the transaction commits.

### Dispatching Events After Commit

Mark the event type with `#[after_commit]`:

```rust
use laravel::event::after_commit;

#[after_commit]
pub struct OrderPlaced {
    pub order_id: i64,
}
```

Dispatching it inside a [transaction](database.md#transactions) holds the whole dispatch until the outermost transaction commits. If the transaction rolls back, the event is discarded. With no transaction in progress, the event dispatches immediately:

```rust
connection.transaction(|tx| Box::pin(async move {
    let order = tx.query("INSERT INTO orders (total) VALUES (?)").bind(total).insert().await?;
    event::dispatch(OrderPlaced { order_id: order.last_insert_rowid() }).await?;
    Ok(())
})).await?;
```

Inside the transaction, `dispatch` resolves as soon as the event is held. `dispatch_background` waits the same way and schedules the event when the transaction commits. The marker belongs to the event type, so every dispatch of it waits; generic event types can't be marked.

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

Register explicit listeners with `events.listen_after_commit(send_receipt)`. Dispatch still runs the event's other listeners immediately, in registration order, but holds each marked listener until the outermost transaction commits, and discards it on rollback. With no transaction in progress, a marked listener runs in its place like any other. In a background dispatch, the marked listeners run in their own background task, scheduled when the transaction commits.

### Commit Behavior

Held listeners run once the transaction commits and its connection is released, so they can query the committed data. They run in the order they were held, alongside other [`db::after_commit`](database.md#after-commit-work-from-business-logic) work. The first error returns from the transaction helper as `laravel::db::AfterCommitError`; the data stays committed and the transaction isn't retried. This includes scheduling failures for background dispatch, such as when the application is shutting down. Work held in a savepoint waits for the outermost commit, and is discarded when that savepoint rolls back.

Holding follows the same rules as `db::after_commit`. Work belongs to the transaction of the current task and of tasks spawned with `task::spawn`. Manual transactions only hold work inside `tx.scope`. Held work lives in memory: if the process exits before the listeners finish, it is lost.

## Testing Events

Use `event::fake()` to record dispatched events without running their listeners. It returns a handle for typed assertions:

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

`assert_dispatched` requires at least one event of that exact type; `assert_dispatched_where` requires at least one payload matching its predicate. Use `assert_not_dispatched::<T>()` to check that a type wasn't dispatched, `assert_not_dispatched_where` to check that no payload matches a predicate, or `assert_nothing_dispatched()` to check the entire recording. Assertions can be chained and name the expected event type and observed count when they fail. Predicate callbacks run outside framework locks.

To inspect payloads yourself, use `events.dispatched::<OrderPlaced>()`. This returns a `Vec<Event<OrderPlaced>>` in dispatch order. Snapshots share the original payloads and remain valid after the fake is dropped. Events need no `Clone`, `Debug` or serialization implementation.

### Faking Selected Events

Select the types before exercising the application:

```rust
let events = event::fake()
    .only::<OrderPlaced>()
    .only::<OrderCancelled>();
```

The first `only` switches from all events to selected types; further calls add types. Other events run normally and aren't recorded by this fake. `assert_nothing_dispatched` on a selective fake checks only its selected types.

To fake every event except some, which run their listeners as usual, use `except`:

```rust
let events = event::fake().except::<OrderShipped>();
```

### Fake Lifetime and Isolation

Keep the handle alive while exercising the application. Dropping it restores normal dispatch for subsequent work, including when a scope unwinds or an async task is cancelled:

```rust
{
    let events = event::fake();
    event::dispatch(order_placed).await?;
    events.assert_dispatched::<OrderPlaced>();
}

// Listeners run again.
event::dispatch(another_order_placed).await?;
```

Each fake starts with an empty recording. Nested fakes have separate recordings: the newest active fake controls dispatch, and dropping it restores the previous one. A selective inner fake lets its unselected event types run real listeners, even if the outer fake selected them.

Fake state belongs to the application and covers its HTTP requests, commands and application scopes. Separate application tests never share it. Concurrent work using the same application shares its active fake. `#[laravel::test]` supplies application context automatically; with a manually created application, install and use the fake inside `app.scope(async { ... })`.

Awaited dispatch records when its future executes; creating an unpolled future records nothing. Inside a transaction, [`#[after_commit]`](#dispatching-events-after-commit) events are recorded when it commits, and not at all if it rolls back. Faked background dispatch records synchronously before `dispatch_background` returns success and doesn't spawn listeners. Runtime and shutdown admission checks still apply, and a rejected dispatch isn't recorded. An event already admitted for real background execution continues with real listeners even if a fake is installed afterward.

Fakes test that an operation emits an event. Test listener behavior separately with normal dispatch and test implementations of its injected services.

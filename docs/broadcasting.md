# Broadcasting

- [Configuration](#configuration)
- [Broadcasting events](#broadcasting-events)
- [Custom broadcasts](#custom-broadcasts)
- [One-off broadcasts](#one-off-broadcasts)
- [Dispatch options](#dispatch-options)
- [Delivery and transactions](#delivery-and-transactions)
- [Authorizing subscriptions](#authorizing-subscriptions)
- [Testing](#testing)
- [Current scope](#current-scope)

Broadcasting sends [events](events.md) to browsers connected to a Reverb server. Your application publishes events over HTTP and authorizes private and presence subscriptions. Reverb manages the WebSocket connections and presence membership.

<a name="configuration"></a>
## Configuration

Select a connection with `BROADCAST_CONNECTION`:

- `log` writes the event name, channels, public payload, and excluded socket to the application log at info level. The skeleton uses this default for local development.
- `discard` discards delivery without logging or contacting a server. Missing or empty environment values also select this connection.
- `reverb` publishes to a Reverb server.

Log and discard broadcasts use the same queue and transaction rules as Reverb broadcasts. Local listeners still run. Neither connection issues subscription grants. Authorization requests return 403.

The log connection records public payloads, which may contain application data. Restrict access to those logs as you would to queue storage.

To publish to Reverb, configure the same application credentials that your Reverb server uses:

```dotenv
BROADCAST_CONNECTION=reverb
REVERB_APP_ID=my-app
REVERB_APP_KEY=my-key
REVERB_APP_SECRET=my-secret
REVERB_HOST=localhost
REVERB_PORT=8080
REVERB_SCHEME=http
```

Keep `REVERB_APP_SECRET` on the server. The browser needs the application key, not the secret. Use `https` when publishing over an untrusted network.

Use `config.broadcast` to define named connections, select a default connection, and choose a delivery queue:

```rust
use laravel::config::broadcast::Reverb;
use laravel::config::{Config, Env};

pub fn configure(config: &mut Config, env: &Env) {
	config.broadcast.add_connection(
		"reverb",
		Reverb::from_env(env).endpoint("https://reverb.example.com"),
	);
	config.broadcast.default = "reverb".into();
	config.broadcast.queue_connection = Some("redis".into());
	config.broadcast.queue = Some("broadcasts".into());
}
```

`BROADCAST_QUEUE_CONNECTION` and `BROADCAST_QUEUE` set the same queue defaults from the environment. Without them, delivery jobs use the default queue connection and its default queue. Select the `discard` connection to disable delivery.

The default Reverb endpoint is `http://localhost:8080`, with a ten-second request timeout. An endpoint must be an HTTP or HTTPS origin without a path, query, fragment, or credentials.

Laravel Omega validates the default connection's settings at startup without contacting Reverb. If Reverb is unreachable, delivery fails but application startup does not.

<a name="broadcasting-events"></a>
## Broadcasting events

Add broadcast channels to an event's attribute:

```rust
use laravel::event::Event;

#[derive(Event)]
#[event(broadcast(private = "orders.{order_id}"))]
pub struct OrderShipped {
	pub order_id: u64,
	pub tracking_number: String,
	internal_note: String,
}
```

Dispatch the event as usual:

```rust
OrderShipped {
	order_id: 42,
	tracking_number: "TRACK-123".into(),
	internal_note: "Packed by warehouse B".into(),
}.dispatch().await?;
```

This publishes `OrderShipped` to `private-orders.42` with `order_id` and `tracking_number` in the payload. The payload excludes the private `internal_note` field. Local event listeners still run, even when the event has no browser subscribers.

Only unrestricted `pub` fields enter the default payload. Private fields, `pub(crate)` fields, and `pub(super)` fields do not. Each included field must implement `serde::Serialize`. The event itself needs no `Serialize`, `Deserialize`, or `Clone` implementation.

Use field attributes to skip or rename a public field:

```rust
#[derive(Event)]
#[event(broadcast(private = "orders.{order_id}"))]
pub struct OrderShipped {
	pub order_id: u64,
	#[event(rename = "trackingNumber")]
	pub tracking_number: String,
	#[event(skip)]
	pub internal_reference: String,
}
```

Use `public`, `private`, or `presence` to choose the channel type. Repeat these attributes to publish to several channels. Each placeholder names an event field and formats its value with `Display`. Placeholders can use private fields. Unknown fields fail compilation.

```rust
#[derive(Event)]
#[event(broadcast(
	name = "order.shipped",
	private = "orders.{order_id}",
	private = "users.{user_id}",
	public = "shipping",
))]
pub struct OrderShipped {
	pub order_id: u64,
	pub user_id: u64,
}
```

`name` overrides the default struct name. Event names are exact, without a module namespace. An Echo client listens to this custom name with a leading dot:

```javascript
Echo.channel('shipping').listen('.order.shipped', event => {
	console.log(event.order_id);
});
```

Broadcast events must be structs with named fields or unit structs, without generic parameters. Ordinary events still support generics. The attribute parser accepts `{{` and `}}` as literal braces, but channel names containing braces fail validation before delivery.

<a name="custom-broadcasts"></a>
## Custom broadcasts

For channels or payloads that need application logic, use `#[event(broadcast)]` and implement `Broadcast`. Implement `broadcast_on` to choose the channels. Override the other methods as needed:

```rust
use laravel::broadcast::{Broadcast, Channel};
use laravel::event::Event;
use serde_json::{Value, json};

#[derive(Event)]
#[event(broadcast)]
pub struct OrderUpdated {
	pub order_id: u64,
	pub status: String,
	notify: bool,
}

impl Broadcast for OrderUpdated {
	fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
		Ok(vec![Channel::private(format!("orders.{}", self.order_id))?])
	}

	fn broadcast_with(&self) -> laravel::Result<Value> {
		Ok(json!({ "id": self.order_id, "status": self.status }))
	}

	fn broadcast_when(&self) -> bool {
		self.notify
	}
}
```

An empty channel list skips delivery. `broadcast_when` defaults to `true`. Return `false` to skip broadcasting without suppressing local listeners.

The derive supplies the defaults for `broadcast_as` and `broadcast_with`: the struct name and its public fields. A custom `broadcast_with` must return a JSON object.

A custom payload does not remove the default payload's serialization requirements. Mark a nonserializable public field with `#[event(skip)]` or make it private.

<a name="one-off-broadcasts"></a>
## One-off broadcasts

For a message that does not need an application event, choose a channel and send a name and payload:

```rust
use laravel::broadcast;
use serde_json::json;

broadcast::private(format!("exports.{export_id}"))
	.send("export.progress", json!({"percent": 75}))
	.to_others()
	.await?;
```

Use `broadcast::public`, `broadcast::private`, or `broadcast::presence` with the channel name, without a `private-` or `presence-` prefix. The event name is exact. Echo listens to this example with `.listen('.export.progress', ...)`.

`send` queues a delivery job using the same connection, retry, and transaction rules as event broadcasts. `send_now` publishes immediately, without a queue or commit deferral. Both methods accept a serializable payload that produces a JSON object, including a borrowed struct. They serialize the payload when awaited, before any delivery deferral. Invalid channel names, event names, sockets, or payloads return errors without sending a message.

Set `to_others`, `except_socket`, `via`, `on_connection`, and `on_queue` after `send` or `send_now`. Repeated options use the last value; `except_socket` overrides an earlier `to_others`, and vice versa. Queue options have no effect on `send_now`. Dropping a builder or an unpolled send future does nothing.

One-offs do not dispatch an application event, so local listeners and `event::fake()` do not see them. `broadcast::fake()` records them alongside typed event broadcasts.

<a name="dispatch-options"></a>
## Dispatch options

`broadcast::event` uses the same dispatcher as an event's `dispatch` method. Its builder provides broadcast-specific options:

```rust
use laravel::broadcast;

broadcast::event(order_shipped)
	.to_others()
	.via("reverb")
	.on_connection("redis")
	.on_queue("broadcasts")
	.await?;
```

`via` selects a broadcast connection. `on_connection` selects a queue connection, and `on_queue` selects a queue. Both `broadcast::event` and `dispatch` run local listeners once. Dropping an unawaited builder does nothing.

`to_others` reads the request's `X-Socket-ID` when you await dispatch, before any transaction deferral. The delivery job stores the ID separately from the public payload. Reverb excludes that socket, not the user's other connections. Without the header, Reverb excludes no sockets. A supplied ID must have the form `digits.digits`.

Outside HTTP, set the excluded socket explicitly with `.except_socket("123.456")` before awaiting the builder. A malformed ID fails when awaited.

<a name="delivery-and-transactions"></a>
## Delivery and transactions

Broadcast preparation and queueing run before ordinary event listeners. Preparation or enqueueing errors stop dispatch. A later listener failure does not undo a broadcast job already accepted by the queue.

When the event executes, the dispatcher evaluates its condition, channels, name, and public payload once. It stores the result in a delivery job. The worker uses those stored values on every attempt, without deserializing the original event or calling its methods again. Credentials come from the worker's current configuration, not from the stored job.

Start a [queue worker](queues.md#running-the-worker) for the connection and queue receiving the delivery jobs:

```shell
cargo run -- queue:work redis --queue=broadcasts
```

Delivery jobs allow three attempts, with one-second and five-second backoffs. Reverb requests have no additional HTTP retry loop. The `sync` queue connection publishes in the dispatching process, without worker retries.

Like other queued jobs, a delivery job waits for the current database transaction to commit. A rollback discards the job. The job already contains its public payload while it waits for commit. To delay the whole event, including payload preparation and local listeners, add `after_commit`:

```rust
#[derive(Event)]
#[event(after_commit, broadcast(public = "orders"))]
pub struct OrderShipped {
	pub order_id: u64,
}
```

To bypass the queue, replace `broadcast` with `broadcast_now`. Immediate broadcasting does not wait for a transaction unless the whole event has `after_commit`. An immediate publish error is returned from dispatch.

`dispatch_background` follows the [background-event lifecycle](events.md#background-dispatch). Laravel Omega reports errors rather than returning them, and shutdown can cancel the task. Inside a transaction, queued background broadcasts begin after commit. A rollback discards them. Background events are not durable until their delivery jobs reach the queue.

The database commit and queue submission are separate operations. A process failure between them can lose a broadcast. If a request times out after Reverb accepts it, a retry can deliver the event twice.

Publishing to more than 100 channels uses multiple requests. If a later request fails, earlier channels may already have received the event. Concurrent workers can deliver events out of order. Include an application revision in the payload when subscribers need to reject stale updates.

Channel names allow ASCII letters, digits, and `_ - = @ , . ;`. The complete name, including the `private-` or `presence-` prefix, must not exceed 200 bytes. Event names allow up to 200 bytes and cannot start with the reserved `pusher:` prefix. Reverb enforces its configured message-size limit.

Delivery jobs and failed jobs store the public payload. Restrict access to queue storage to protect that data.

<a name="authorizing-subscriptions"></a>
## Authorizing subscriptions

Public channels need no authorization endpoint. Private and presence channels require a signed grant for each socket and channel. Register channel routes in `src/routes/channels.rs`:

```rust
use laravel::OrAbort;
use laravel::auth::Auth;
use laravel::broadcast::{Channels, Member};
use laravel::container::Inject;
use laravel::routing::Params;
use serde_json::json;

pub fn routes(channel: &mut Channels) {
	channel.private("orders.{order}", authorize_order);
	channel.presence("rooms.{room}",
		|Params(room): Params<u64>, rooms: Inject<Rooms>, auth: Auth<User>| async move {
			let user = auth.user().await?.or_abort(403)?;
			if !rooms.can_join(user.id, room).await? {
				return Ok(None);
			}
			Ok(Some(Member::new(user.id.to_string(), json!({
				"name": user.name,
			}))?))
		},
	);
}

async fn authorize_order(
	Params(order): Params<u64>,
	orders: Inject<Orders>,
	auth: Auth<User>,
) -> laravel::Result<bool> {
	let Some(user) = auth.user().await? else {
		return Ok(false);
	};
	orders.can_view(user.id, order).await
}
```

`Orders` and `Rooms` are application types. [`Auth`](authentication.md) returns the user who logged in with the session. Registering a channel does not authenticate anyone. `true` or `Ok(true)` grants access even to a guest. Never use a submitted user ID as proof of identity.

Presence member information is visible to other subscribers. Return only information those subscribers may read.

Wire the file into application routing:

```rust
.with_routing(|routing, _| {
	routing.channels(routes::channels::routes);
})
```

This installs `POST /broadcasting/auth` in the `web` group, with sessions and CSRF protection. Authorization requests preserve session flash data intended for the next navigation.

The skeleton already registers this file with an `example-channel` callback that returns `true`. Replace that example with your application's access checks. Unregistered channels are denied.

### Callback parameters and matching

Channel callbacks accept the same extractors as HTTP handlers, including `Inject<T>`, `Section<T>`, and `Request`. `Params<T>` reads channel captures rather than the HTTP endpoint's parameters. Scalar, tuple, and deserializable struct parameters work as they do in [routing](routing.md#route-parameters). A body-reading extractor such as `Request` must be last. The request retains its original URI, middleware extensions, session, and input.

Patterns use names without the `private-` or `presence-` prefix. Matching is case-sensitive and covers the whole name. A `{parameter}` occupies one nonempty dot-separated segment. Literal text has no wildcard or regular-expression behavior.

The first matching registration decides access. Private handlers return `bool` or `laravel::Result<bool>`. Presence handlers return `Option<Member>` or `laravel::Result<Option<Member>>`. Use a plain return when the decision cannot fail:

```rust
channel.private("example-channel", || async { true });
channel.private("orders.{order}", |Params(order): Params<u64>| async move {
	order == 42
});
```

`false` and `None` deny with 403, without trying later registrations. Unknown channels, unsupported channel kinds, and encrypted channels also return 403. Callback and extractor errors follow normal HTTP error handling. Fallible callbacks can continue to use `?`, including for `Member::new`.

### Authorization requests

The endpoint accepts `socket_id` and `channel_name` strings as form fields or JSON. Malformed supported channel names and socket IDs return 400 before any callback runs.

A private handler can authorize only private subscriptions. A presence handler can authorize only presence subscriptions. The server constructs and signs the response. Submitted member data and connection selectors cannot change it. Responses use `Cache-Control: no-store, private`.

Echo uses `/broadcasting/auth` by default. Same-origin browser requests pass the existing origin check. Otherwise, configure Echo's `auth.headers` with the current `X-CSRF-TOKEN`, or use another [supported CSRF mechanism](csrf.md#sending-the-token). CSRF protection is not an access check.

### Custom endpoints

For a custom path, middleware, or broadcast connection, use `Channels` as an ordinary POST handler instead of calling `routing.channels`:

```rust
let mut channels = Channels::default();
channels.via("secondary");
routes::channels::routes(&mut channels);
route.post("/realtime/auth", channels).middleware(Authenticate);
```

Place this route in the appropriate web or API route file. For cookie-based endpoints, keep the web group's CSRF protection. For bearer-token endpoints, verify credentials through application middleware or callbacks.

The default signing connection is `config.broadcast.default`. Use `via` to select another connection on the server. This connection must use the credentials for the browser's Reverb application.

<a name="testing"></a>
## Testing

Use `broadcast::fake()` to record public payloads without enqueueing or publishing delivery jobs. Local listeners still run:

```rust
let broadcasts = laravel::broadcast::fake();

OrderShipped { /* ... */ }.dispatch().await?;

broadcasts.assert_broadcasted_where::<OrderShipped>(|event| {
	event.channels == ["private-orders.42"]
		&& event.payload["order_id"] == 42
		&& event.payload.get("internal_note").is_none()
});
```

The fake also provides `assert_broadcasted`, `assert_broadcasted_times`, `assert_not_broadcasted`, and `assert_nothing_broadcasted`. `broadcasted::<T>()` returns the public payload and metadata for each broadcast of that event type.

Use `broadcasted_named` to inspect an exact wire event name, including one-offs:

```rust
broadcast::private("exports.42")
	.send("export.progress", json!({"percent": 75}))
	.await?;

let records = broadcasts.broadcasted_named("export.progress");
assert_eq!(records.len(), 1);
assert_eq!(records[0].channels, ["private-exports.42"]);
assert_eq!(records[0].payload, json!({"percent": 75}));
```

Named queries include both typed events and one-offs. Type-based assertions match only typed events, even when a one-off uses the same wire name. `assert_nothing_broadcasted` checks both kinds.

Keep the fake handle alive while exercising the application. Dropping a nested fake restores the enclosing fake. Requests and scopes within one application share the recording. Separate applications do not. The fake records queued broadcasts at transaction commit and immediate broadcasts during dispatch.

An [event fake](events.md#testing-events) suppresses a typed event's broadcasting and local listeners, but does not intercept one-offs. A [queue fake](queues.md#faking-the-queue) prevents queued delivery, but does not intercept `broadcast_now` or `send_now`. Use the [HTTP fake](http-client.md#testing) to inspect signed Reverb requests while exercising the real broadcast and queue paths.

<a name="current-scope"></a>
## Current scope

Laravel Omega supports Reverb publishing to public, private, and presence channels, with subscription authorization for private and presence channels. Your application supplies identity and access checks.

The log and discard connections support local development and applications that do not need browser delivery.

Laravel Omega does not provide a WebSocket server, native Pusher or Ably configuration, a Redis broadcasting bridge, encrypted channels, or model rehydration.

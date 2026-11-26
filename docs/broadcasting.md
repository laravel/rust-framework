# Broadcasting

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Broadcasting events](#broadcasting-events)
    - [Channels](#channels)
    - [The payload](#the-payload)
    - [Custom broadcasts](#custom-broadcasts)
- [Authorizing subscriptions](#authorizing-subscriptions)
- [Receiving broadcasts](#receiving-broadcasts)
    - [Installing Echo](#installing-echo)
    - [Listening for events](#listening-for-events)
    - [Public and presence channels](#public-and-presence-channels)
    - [Client events](#client-events)
    - [Connection status](#connection-status)
- [Dispatch options](#dispatch-options)
- [One-off broadcasts](#one-off-broadcasts)
- [Queues and transactions](#delivery-and-transactions)
- [Testing](#testing)
    - [Testing channel authorization](#testing-channel-authorization)

<a name="introduction"></a>
## Introduction

In many modern web applications, WebSockets power realtime, live-updating user interfaces. When an order ships, a deploy finishes, or a teammate joins a room, your application can broadcast its [events](events.md) to the browser over a WebSocket connection instead of having the page poll your server for changes.

Imagine a customer keeping their order page open while the warehouse packs their shipment. When the order ships, your application dispatches an `OrderShipped` event, and its listeners email the tracking number. With broadcasting, the same event also reaches the customer's browser so the page displays the tracking number without a refresh.

Laravel publishes broadcast events to a [Reverb](https://reverb.laravel.com) server, which maintains your users' WebSocket connections. Each event is published to one or more named channels, and each page subscribes to the channels it needs using Laravel Echo or Inertia's [live props](inertia.md#live-props). Anyone may subscribe to a public channel. Your application authorizes subscriptions to private channels and presence channels, where presence channels also inform subscribers who else is currently subscribed.

<a name="configuration"></a>
## Configuration

The `BROADCAST_CONNECTION` environment variable controls how Laravel publishes broadcasts:

| Connection | Behavior |
| --- | --- |
| `reverb` | Publishes events to a Reverb server. |
| `log` | Writes each broadcast's event name, channels, and payload to the log instead of publishing. New applications use this for local development. |
| `discard` | Drops all broadcasts without logging. Selected when `BROADCAST_CONNECTION` is unset or empty. |

To publish to Reverb, you need a running Reverb server. [Reverb's documentation](https://laravel.com/docs/reverb) walks through running one, or you may use managed WebSockets on [Laravel Cloud](https://laravel.com/cloud). Once Reverb is running, configure the matching credentials in your `.env` file:

```ini
BROADCAST_CONNECTION=reverb
REVERB_APP_ID=my-app
REVERB_APP_KEY=my-key
REVERB_APP_SECRET=my-secret
REVERB_HOST=localhost
REVERB_PORT=8080
REVERB_SCHEME=http
```

Keep `REVERB_APP_SECRET` on the server. The browser only needs the application key.

Laravel delivers broadcasts through your [queue](queues.md), so make sure a [queue worker](queues.md#running-the-worker) is running whenever you expect broadcasts to reach the browser, including in local development. You may choose a dedicated queue connection or queue name using `BROADCAST_QUEUE_CONNECTION` and `BROADCAST_QUEUE`, which default to your application's default queue connection and queue. If a broadcast needs to reach browsers without waiting for a worker, you may [publish it immediately](#delivery-and-transactions).

<a name="broadcasting-events"></a>
## Broadcasting events

Any [event](events.md#defining-events) can be broadcast by listing its channels in the `#[event(broadcast(..))]` attribute. For example, this `OrderShipped` event broadcasts on a private channel for its order:

```rust
use laravel::event::Event;

#[derive(Event)]
#[event(broadcast(private = "orders.{order_id}"))]
pub struct OrderShipped {
    pub order_id: i64,
    pub tracking_number: String,
    pub(crate) internal_note: String,
}
```

Dispatch the event as you normally would, such as from the handler that marks the order as shipped:

```rust
use crate::events::OrderShipped;

OrderShipped {
    order_id: 42,
    tracking_number: "TRACK-123".into(),
    internal_note: "Packed by warehouse B".into(),
}
.dispatch()
.await?;
```

This publishes an `OrderShipped` event to the `private-orders.42` channel with `order_id` and `tracking_number` in its payload. Any [listeners](events.md#defining-listeners) registered for the event still run as usual.

<a name="channels"></a>
### Channels

Use `public`, `private`, or `presence` to choose each channel's visibility, and repeat them to broadcast on multiple channels. Each `{field}` placeholder is replaced with the value of that field on the event, including private fields. A [model](models.md) field formats as its route key so your [channel authorization callback](#authorizing-subscriptions) can bind the model again:

```rust
use laravel::event::Event;

use crate::models::Order;

#[derive(Event)]
#[event(broadcast(
    name = "order.shipped",
    private = "orders.{order}",
    private = "users.{user_id}",
    public = "shipping",
))]
pub struct OrderShipped {
    pub order: Order,
    pub user_id: i64,
}
```

Use private channels for user-specific or order-specific updates, since anyone can subscribe to a public channel.

By default, an event broadcasts under its struct name, such as `OrderShipped`. You may override this with the `name` option. When [listening for events](#listening-for-events) in Echo, prefix any custom name containing dots with a leading dot, such as `'.order.shipped'`.

<a name="the-payload"></a>
### The payload

Laravel builds the broadcast payload from the event's `pub` fields and omits private and `pub(crate)` fields. Every `pub` field included in the payload must implement `Serialize`. You may also rename or exclude individual `pub` fields using attributes:

```rust
use laravel::event::Event;

#[derive(Event)]
#[event(broadcast(private = "orders.{order_id}"))]
pub struct OrderShipped {
    pub order_id: i64,
    #[event(rename = "trackingNumber")]
    pub tracking_number: String,
    #[event(skip)]
    pub warehouse: String,
    pub(crate) internal_note: String,
}
```

In this example, `order_id` and `trackingNumber` are sent to the browser, while `warehouse` and `internal_note` are omitted.

Every subscriber on the channel receives the same payload, so only include data that every authorized subscriber is allowed to see.

Keep payloads small, too. Reverb refuses any request over its `max_request_size`, which is 10,000 bytes by default, so an event that broadcasts a whole post with its body can fail once the post grows. Laravel checks each broadcast against the same limit before it publishes or queues it, and while broadcasts are [faked](#testing), so a test fails with the error production would see. For a large record, broadcast its ID and let the page load the rest. If you raise the limit on your Reverb server, set `REVERB_MAX_REQUEST_SIZE` in your application's `.env` file to the same value.

<a name="custom-broadcasts"></a>
### Custom broadcasts

When the attribute isn't flexible enough, such as when you need a custom payload shape or want to broadcast only under certain conditions, mark the event with `#[event(broadcast)]` and implement the `Broadcast` trait. Implement `broadcast_on` to return the channels, and optionally implement `broadcast_with` for the payload, `broadcast_as` for the event name, and `broadcast_when` to conditionally skip broadcasting:

```rust
use laravel::broadcast::{Broadcast, Channel};
use laravel::event::Event;
use serde_json::{Value, json};

#[derive(Event)]
#[event(broadcast)]
pub struct OrderUpdated {
    pub order_id: i64,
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

`broadcast_with` must return a JSON object. When `broadcast_when` returns `false`, Laravel skips the broadcast while still running the event's listeners. To push updated values to Inertia's live props, implement `broadcast_props` as covered in the [Inertia guide](inertia.md#broadcast-new-values).

<a name="authorizing-subscriptions"></a>
## Authorizing subscriptions

Before a browser can subscribe to a private or presence channel, Echo sends an authorization request to your application to verify that the current user may listen. New applications register their channels in `src/routes/channels.rs`, which `src/app.rs` passes to `routing.channels` to serve Echo's requests at `POST /broadcasting/auth`. Each channel pairs a pattern with an authorization callback that accepts the same arguments as a [handler](handlers.md), such as `Auth`, `Params`, and models.

For example, suppose your application has an `Order` [model](models.md) and each user has a `team_id` column. The following channel definitions allow users to subscribe to their own orders and to their team's presence channel:

```rust
use laravel::auth::Auth;
use laravel::broadcast::{Channels, Member};
use laravel::prelude::*;
use serde_json::json;

use crate::models::{Order, User};

pub fn routes(channel: &mut Channels) {
    channel.private("orders.{order}", order);
    channel.presence("teams.{team}", team);
}

async fn order(order: Order, auth: Auth<User>) -> laravel::Result<bool> {
    let Some(user) = auth.user().await? else {
        return Ok(false);
    };

    Ok(order.user_id == user.id)
}

async fn team(Params(team): Params<i64>, auth: Auth<User>) -> laravel::Result<Option<Member>> {
    let Some(user) = auth.user().await? else {
        return Ok(None);
    };

    if user.team_id != team {
        return Ok(None);
    }

    Ok(Some(Member::new(
        user.id.to_string(),
        json!({ "id": user.id, "name": user.name }),
    )?))
}
```

A private channel callback returns `true` to authorize the subscription or `false` to deny it. A presence channel callback returns `Some(Member)` with the member data visible to other subscribers on the channel, or `None` to deny the subscription. Only include member fields that every subscriber on the channel may see.

Channel patterns omit the `private-` or `presence-` prefix, and each `{parameter}` matches a single dot-separated segment. Browsers cannot subscribe to any private or presence channel that has not been registered.

Callbacks bind models like handlers do, matching each [route parameter](models.md#route-model-binding) by name so `order: Order` reads `{order}`. As with nested routes, `teams.{team}.orders.{order}` scopes the order to that team. If no matching row exists or a parameter fails to parse, Laravel rejects the subscription with a `403` response without calling your callback:

```rust
use laravel::auth::Auth;
use laravel::broadcast::Channels;

use crate::models::{Order, Team, User};

pub fn routes(channel: &mut Channels) {
    channel.private("teams.{team}.orders.{order}", team_order);
}

async fn team_order(team: Team, order: Order, auth: Auth<User>) -> laravel::Result<bool> {
    let Some(user) = auth.user().await? else {
        return Ok(false);
    };

    Ok(user.team_id == team.id && order.user_id == user.id)
}
```

New applications include a sample `example-channel` in `src/routes/channels.rs` that returns `true`; replace it with your own channels.

> [!WARNING]
> Registering a channel does not require authentication on its own. A callback that returns `true` without checking the user allows guests to subscribe as well.

<a name="receiving-broadcasts"></a>
## Receiving broadcasts

In the browser, [Laravel Echo](https://github.com/laravel/echo) subscribes to channels and listens for events. Echo provides React hooks that integrate cleanly with Laravel's React frontend.

If a page only needs to reload or update its Inertia props when an event arrives, use [live props](inertia.md#live-props) instead of writing Echo listeners by hand.

<a name="installing-echo"></a>
### Installing Echo

Reverb speaks the Pusher protocol, so install Echo's React package alongside `laravel-echo` and `pusher-js`:

```shell
npm install @laravel/echo-react laravel-echo pusher-js
```

Echo reads the Reverb server's address from Vite's environment variables. Your application's `.env` file exposes these values to Vite so the browser can connect (sharing only the application key, never the secret):

```ini
VITE_REVERB_APP_KEY="${REVERB_APP_KEY}"
VITE_REVERB_HOST="${REVERB_HOST}"
VITE_REVERB_PORT="${REVERB_PORT}"
VITE_REVERB_SCHEME="${REVERB_SCHEME}"
```

Next, configure Echo once at the top of `resources/js/app.tsx`, passing it these values:

```js
import { configureEcho } from '@laravel/echo-react';

configureEcho({
    broadcaster: 'reverb',
    key: import.meta.env.VITE_REVERB_APP_KEY,
    wsHost: import.meta.env.VITE_REVERB_HOST,
    wsPort: import.meta.env.VITE_REVERB_PORT,
    wssPort: import.meta.env.VITE_REVERB_PORT,
    forceTLS: (import.meta.env.VITE_REVERB_SCHEME ?? 'https') === 'https',
    enabledTransports: ['ws', 'wss'],
    namespace: false,
});
```

Echo can read these values itself in the browser, but not during [server-side rendering](inertia.md#server-side-rendering), so passing them explicitly keeps pages that use Echo's hooks rendering on the server. Without them, server-side rendering fails with "You must pass your app key when you instantiate Pusher", and each page falls back to rendering in the browser.

By default, Echo prefixes event names with `App.Events`, which Laravel Rust's events do not use. Setting `namespace: false` disables that prefix so you can listen for events by the exact name they broadcast with, such as `'OrderShipped'`.

Finally, rebuild your assets with `npm run build`, or run `laravel dev` during local development.

<a name="listening-for-events"></a>
### Listening for events

Call `useEcho` in a component with the channel name, event name, and a callback. Echo authorizes the private channel subscription automatically and leaves the channel when the component unmounts:

```js
import { useEcho } from '@laravel/echo-react';

export function OrderStatus({ order }) {
    useEcho(`orders.${order.id}`, 'OrderShipped', (event) => {
        console.log(event.tracking_number);
    });

    // ...
}
```

The callback receives the event's payload. To listen for multiple events on the same channel, pass an array of event names:

```js
useEcho(`orders.${order.id}`, ['OrderShipped', 'OrderCancelled'], (event) => {
    console.log(event.order_id);
});
```

In TypeScript, pass a type parameter to type the event payload:

```ts
type OrderShippedPayload = {
    order_id: number;
    tracking_number: string;
};

useEcho<OrderShippedPayload>(`orders.${order.id}`, 'OrderShipped', (event) => {
    console.log(event.tracking_number);
});
```

`useEcho` also returns helpers to pause listening, resume listening, or leave the channel early:

```js
const { stopListening, listen, leaveChannel } = useEcho(
    `orders.${order.id}`,
    'OrderShipped',
    (event) => {
        console.log(event.tracking_number);
    },
);

// Stop listening without leaving the channel...
stopListening();

// Start listening again...
listen();

// Leave the channel...
leaveChannel();
```

> [!WARNING]
> Even with `namespace: false`, Echo converts dots inside an event name into backslashes. Prefix any event name that contains dots with a leading dot, such as `'.order.shipped'` or `'.export.progress'`, so Echo uses the name as written.

<a name="public-and-presence-channels"></a>
### Public and presence channels

`useEcho` subscribes to private channels by default. To subscribe to a public channel, use `useEchoPublic`:

```js
import { useEchoPublic } from '@laravel/echo-react';

useEchoPublic('deploys', 'DeployFinished', (event) => {
    console.log(event.environment);
});
```

Presence channels also track who is currently subscribed. Subscribe with `useEchoPresence`, then attach `here`, `joining`, and `leaving` callbacks to the channel. `here` receives the list of members already present, while `joining` and `leaving` receive a single member as users arrive or depart. Each member object matches the `Member` payload returned by your channel authorization callback:

```js
import { useEffect, useState } from 'react';
import { useEchoPresence } from '@laravel/echo-react';

export function TeamMembers({ team }) {
    const [members, setMembers] = useState([]);
    const { channel } = useEchoPresence(`teams.${team.id}`);

    useEffect(() => {
        channel()
            ?.here((members) => setMembers(members))
            .joining((member) => setMembers((members) => [...members, member]))
            .leaving((member) =>
                setMembers((members) =>
                    members.filter((other) => other.id !== member.id),
                ),
            );
    }, [channel]);

    return members.map((member) => <span key={member.id}>{member.name}</span>);
}
```

<a name="client-events"></a>
### Client events

Sometimes a browser needs to notify other browsers directly without hitting your application server, such as showing a "typing" indicator. Send client events through Reverb with `whisper` and receive them with `listenForWhisper`. Client events work on private and presence channels:

```js
import { useEffect } from 'react';
import { useEchoPresence } from '@laravel/echo-react';

export function MessageBox({ team, user }) {
    const { channel } = useEchoPresence(`teams.${team.id}`);

    useEffect(() => {
        channel()?.listenForWhisper('typing', (event) => {
            console.log(`${event.name} is typing...`);
        });
    }, [channel]);

    const typing = () => channel()?.whisper('typing', { name: user.name });

    return <textarea onChange={typing} />;
}
```

<a name="connection-status"></a>
### Connection status

To display whether the browser is connected to Reverb, call `useConnectionStatus`. It returns `connected`, `connecting`, `reconnecting`, `disconnected`, or `failed`:

```js
import { useConnectionStatus } from '@laravel/echo-react';

export function ConnectionIndicator() {
    const status = useConnectionStatus();

    return <div>Connection: {status}</div>;
}
```

<a name="dispatch-options"></a>
## Dispatch options

Often, the browser that triggered an action already reflects the change and doesn't need to receive the broadcast. To exclude the current user's browser tab, dispatch the event with `broadcast::event` and call `to_others`:

```rust
use laravel::broadcast;

use crate::events::OrderShipped;

broadcast::event(OrderShipped {
    order_id: 42,
    tracking_number: "TRACK-123".into(),
    internal_note: "Packed by warehouse B".into(),
})
.to_others()
.await?;
```

`to_others` reads the socket ID from the request's `X-Socket-ID` header and excludes only that browser tab, leaving the user's other open tabs subscribed. Inertia sends this header automatically on its requests once you configure [live props](inertia.md#live-props) with `live: echo()`. When making requests with `fetch`, read the socket ID from Echo's `useSocketId` hook and pass it in the `X-Socket-ID` header. Outside a request, such as inside a queued job, you may exclude a specific socket directly with `except_socket("123.456")`.

`broadcast::event` dispatches the event and runs its listeners like `dispatch`, with these additional options:

| Method | Effect |
| --- | --- |
| `to_others()` | Excludes the browser tab that sent the current request. |
| `except_socket(id)` | Excludes the given socket ID. |
| `via(name)` | Publishes through the named broadcast connection. |
| `on_connection(name)`, `on_queue(name)` | Delivers the broadcast through the given queue connection or queue. |

<a name="one-off-broadcasts"></a>
## One-off broadcasts

Some messages don't warrant a dedicated event struct, such as progress updates from a long-running export. You may publish directly to a channel by passing an event name and payload. For example, a job exporting a report can broadcast its progress using its `export_id`:

```rust
use laravel::broadcast;
use serde_json::json;

broadcast::private(format!("exports.{export_id}"))
    .send("export.progress", json!({ "percent": 75 }))
    .await?;
```

`broadcast::public`, `broadcast::private`, and `broadcast::presence` take the channel name without its prefix. `send` delivers through the queue as broadcast events do, while `send_now` publishes immediately. Both support all of the [dispatch options](#dispatch-options). Because the event name above contains dots, listen for it in Echo with a leading dot: `'.export.progress'`.

One-off broadcasts do not dispatch an application event, so no listeners run.

<a name="delivery-and-transactions"></a>
## Queues and transactions

Dispatching a broadcast event prepares its channels and payload, then pushes a job onto your queue to publish them. If Reverb is temporarily unreachable, the job retries automatically. If Reverb rejects the broadcast, such as for an invalid `REVERB_APP_SECRET`, the job fails immediately with Reverb's error message. Inside a [database transaction](events.md#database-transactions), the broadcast waits until the transaction commits, and a rollback discards it so browsers never receive updates for rolled-back data.

To publish without using the queue, add `immediately` to the `broadcast` attribute. Dispatching then publishes right away and returns any Reverb error directly. Inside a transaction, the broadcast still waits for the commit, and `db::transaction` returns any publish failure as an `AfterCommitError`:

```rust
use laravel::event::Event;

#[derive(Event)]
#[event(broadcast(public = "orders", immediately))]
pub struct OrderShipped {
    pub order_id: i64,
}
```

Most applications should leave broadcasting on the queue so a Reverb outage doesn't fail incoming requests. Reach for `immediately` only when an update must reach browsers without waiting for a queue worker.

<a name="testing"></a>
## Testing

Call `broadcast::fake()` in a test to record broadcasts in memory instead of publishing them. The event's listeners still run as normal:

```rust
use laravel::broadcast;
use laravel::testing::prelude::*;

use crate::events::OrderShipped;

#[laravel::test]
async fn shipping_an_order_broadcasts_it(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();

    OrderShipped {
        order_id: 42,
        tracking_number: "TRACK-123".into(),
        internal_note: "Packed by warehouse B".into(),
    }
    .dispatch()
    .await?;

    broadcasts.assert_broadcasted_where::<OrderShipped>(|event| {
        event.channels == ["private-orders.42"]
            && event.payload["tracking_number"] == "TRACK-123"
            && event.payload.get("internal_note").is_none()
    });

    Ok(())
}
```

The broadcast fake also provides `assert_broadcasted`, `assert_broadcasted_times`, `assert_not_broadcasted`, and `assert_nothing_broadcasted`. To inspect a one-off broadcast, look it up by event name:

```rust
use serde_json::json;

let records = broadcasts.broadcast_named("export.progress");

assert_eq!(records[0].channels, ["private-exports.42"]);
assert_eq!(records[0].payload, json!({ "percent": 75 }));
```

An [event fake](events.md#testing-events) records the event without broadcasting it, so use `broadcast::fake()` on its own when testing broadcasts.

<a name="testing-channel-authorization"></a>
### Testing channel authorization

Your channel callbacks decide who may listen to private data, so test both sides of each one: the users who may subscribe, and the users who may not. Send the request Echo sends, a `POST` to `/broadcasting/auth` whose body holds a socket ID and the channel's full name, including its `private-` or `presence-` prefix. For example, these tests check the `orders.{order}` channel from [authorizing subscriptions](#authorizing-subscriptions):

```rust
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::json;

use app::models::{Order, User};

#[laravel::test]
async fn customers_may_listen_to_their_own_orders(app: Application) -> laravel::Result<()> {
    let customer = User::factory().create().await?;
    let order = create!(Order::factory() { user_id: customer.id }).await?;

    app.post("/broadcasting/auth")
        .acting_as(&customer)
        .json(json!({
            "socket_id": "1234.5678",
            "channel_name": format!("private-orders.{}", order.id),
        }))
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test]
async fn other_users_may_not_listen_to_an_order(app: Application) -> laravel::Result<()> {
    let customer = User::factory().create().await?;
    let stranger = User::factory().create().await?;
    let order = create!(Order::factory() { user_id: customer.id }).await?;
    let channel = format!("private-orders.{}", order.id);

    app.post("/broadcasting/auth")
        .acting_as(&stranger)
        .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
        .await
        .assert_forbidden();

    app.post("/broadcasting/auth")
        .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
        .await
        .assert_forbidden();

    Ok(())
}
```

Tests broadcast through the `discard` connection, which has no Reverb credentials to sign with. Laravel still runs your channel callbacks, and answers an authorized subscription with a `200` response that has no `auth` signature. A presence channel's response still includes the member's `channel_data`, so you may assert on the member information other subscribers would see.

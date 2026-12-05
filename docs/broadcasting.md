# Broadcasting

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Mercure](#mercure)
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
| `mercure` | Publishes events to a [Mercure](#mercure) hub. |
| `log` | Writes each broadcast's event name, channels, and payload to the log instead of publishing. New applications use this for local development. |
| `discard` | Drops all broadcasts without logging. Selected when `BROADCAST_CONNECTION` is unset or empty. |

To broadcast events to a browser on your machine, you need a running Reverb server. For local development, Laravel includes one behind the `reverb` feature. Add `reverb` to the features your application already enables for `laravel-rust` in `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "0.1", features = ["database-postgres", "redis", "sqs", "reverb"] }
```

Next, switch `BROADCAST_CONNECTION` to `reverb` and choose credentials in your `.env` file. The local Reverb server reads the same `REVERB_APP_ID`, `REVERB_APP_KEY`, and `REVERB_APP_SECRET` variables as the `reverb` broadcast connection, so values like these work for local development without extra setup:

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

Start the local Reverb server with the `reverb:start` command:

```shell
laravel reverb:start
```

To learn more about configuring and running the local server, check out the [WebSockets guide](websockets.md). In production, use Laravel Cloud's managed [Reverb server](https://laravel.com/cloud/docs/resources/websockets) instead of running `reverb:start`.

Laravel delivers broadcasts through your [queue](queues.md). For events to reach the browser locally, your application, a [queue worker](queues.md#running-the-worker), and `laravel reverb:start` all need to be running. Because `laravel dev` starts your application, queue worker, and Vite, run `laravel reverb:start` in a separate terminal alongside `laravel dev`. You may choose a dedicated queue connection or queue name using `BROADCAST_QUEUE_CONNECTION` and `BROADCAST_QUEUE`, which default to your application's default queue connection and queue. If a broadcast needs to reach browsers without waiting for a worker, you may [publish it immediately](#delivery-and-transactions).

<a name="mercure"></a>
### Mercure

Instead of Reverb, you may publish broadcasts to a [Mercure](https://mercure.rocks) hub. Browsers receive updates from the hub over a plain HTTP connection using server-sent events, and Echo's `mercure` connector supports private channels, presence channels, and client events.

Set `BROADCAST_CONNECTION` to `mercure`, then tell Laravel where the hub is and which secret signs its tokens. `MERCURE_JWT_SECRET` must match the hub's publisher and subscriber keys and be at least 32 bytes long:

```ini
BROADCAST_CONNECTION=mercure
MERCURE_URL=http://localhost:3000/.well-known/mercure
MERCURE_JWT_SECRET=a-secret-of-at-least-32-bytes-long
```

When your application reaches the hub on a different address than browsers do, such as a private hostname inside your network, set `MERCURE_URL` to the address your application uses and `MERCURE_PUBLIC_URL` to the address browsers use. The hub must share a registrable domain with your application, such as `hub.example.com` for an application served from `example.com`, because Laravel authorizes subscriptions with a cookie the browser sends to the hub.

To run a hub locally, you may use the official `dunglas/mercure` Docker image. Save the following `compose.yaml` file in your application's root directory. Docker Compose reads `APP_URL` and `MERCURE_JWT_SECRET` from your `.env` file, so the hub trusts the tokens your application signs:

```yaml
services:
  mercure:
    image: dunglas/mercure
    environment:
      SERVER_NAME: ":3000"
      MERCURE_TRUSTED_ISSUERS: ${APP_URL}
      MERCURE_PUBLISHER_JWT_KEY: ${MERCURE_JWT_SECRET}
      MERCURE_SUBSCRIBER_JWT_KEY: ${MERCURE_JWT_SECRET}
      MERCURE_EXTRA_DIRECTIVES: |
        anonymous
        subscriptions
        cookie_name mercure_access_token
        cors_origins ${APP_URL}
        publish_origins ${APP_URL}
    ports:
      - "3000:3000"
```

Then start the hub alongside `laravel dev`:

```shell
docker compose up mercure
```

The extra directives let guests subscribe to public channels, enable the subscriptions API that presence channels rely on, name the cookie your application sets over plain HTTP, and allow your application's pages to subscribe and send client events. The [prebuilt `mercure` binary](https://mercure.rocks/docs/getting-started/installation) reads the same environment variables, and the [Mercure quickstart](https://mercure.rocks/docs/getting-started/quickstart) walks through the hub itself. In production, serve the hub over HTTPS and set `MERCURE_TRUSTED_ISSUERS` to your application's URL, as described in Mercure's [deployment guide](https://mercure.rocks/docs/deployment/docker).

In the browser, Echo's Mercure connector does not need `pusher-js`:

```shell
npm install @laravel/echo-react laravel-echo
```

Expose the hub's public address to Vite in your `.env` file, then configure Echo with the `mercure` broadcaster in `resources/js/app.tsx`:

```ini
VITE_MERCURE_URL="${MERCURE_URL}"
```

```js
import { configureEcho } from '@laravel/echo-react';

configureEcho({
    broadcaster: 'mercure',
    host: import.meta.env.VITE_MERCURE_URL,
    namespace: false,
});
```

Your [channel definitions](#authorizing-subscriptions) and Echo listeners work unchanged. Echo authorizes all of the page's channels in a single request, and your application answers with a short-lived cookie that grants access to the channels it allowed. Because browsers limit a cookie to 4 KB, one page may join around 20 private channels at once with client events enabled, or twice as many without. Past that limit, authorization fails with an error instead of granting channels the browser would never use. Encrypted private channels are not supported with Mercure.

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

Dispatch the event as you normally would, for example from the handler that marks the order as shipped:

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

By default, an event broadcasts under its struct name (like `OrderShipped`). You may override this with the `name` option. When [listening for events](#listening-for-events) in Echo, prefix any custom name containing dots with a leading dot (for example, `'.order.shipped'`).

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

<a name="custom-broadcasts"></a>
### Custom broadcasts

When the attribute isn't flexible enough, for example when you need a custom payload shape or want to broadcast only under certain conditions, mark the event with `#[event(broadcast)]` and implement the `Broadcast` trait. Implement `broadcast_on` to return the channels, and optionally implement `broadcast_with` for the payload, `broadcast_as` for the event name, and `broadcast_when` to conditionally skip broadcasting:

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

Before a browser can subscribe to a private or presence channel, Echo sends an authorization request to your application to verify that the current user may listen. New applications register their channels in `src/routes/channels.rs`, which `src/app.rs` passes to `routing.channels` to serve Echo's requests at `POST /broadcasting/auth`. Each channel pairs a pattern with an authorization callback that accepts the same arguments as a [handler](handlers.md), including `Authenticated<User>`, `Auth<User>`, `Inject<T>`, `Params`, and models.

For example, suppose your application has an `Order` [model](models.md) and each user has a `team_id` column. The following channel definitions allow signed-in users to subscribe to their own orders and to their team's presence channel:

```rust
use laravel::broadcast::{Channels, Member};
use laravel::prelude::*;
use serde_json::json;

use crate::models::{Order, User};

pub fn routes(channel: &mut Channels) {
    channel.private("orders.{order}", order);
    channel.presence("teams.{team}", team);
}

async fn order(order: Order, user: Authenticated<User>) -> bool {
    order.user_id == user.id
}

async fn team(Params(team): Params<i64>, user: Authenticated<User>) -> laravel::Result<Option<Member>> {
    if user.team_id != team {
        return Ok(None);
    }

    Ok(Some(Member::new(
        user.id.to_string(),
        json!({ "id": user.id, "name": user.name }),
    )?))
}
```

Extracting `Authenticated<User>` denies guests with a `403` response automatically without calling your callback or redirecting to a login page. If a channel needs to inspect optional authentication state instead, extract `Auth<User>`.

A private channel callback returns `true` to authorize the subscription or `false` to deny it. A presence channel callback returns `Some(Member)` with the member data visible to other subscribers on the channel, or `None` to deny the subscription. Only include member fields that every subscriber on the channel may see.

Channel patterns omit the `private-` or `presence-` prefix, and each `{parameter}` matches a single dot-separated segment. Browsers cannot subscribe to any private or presence channel that has not been registered.

Callbacks bind models like handlers do, matching each [route parameter](models.md#route-model-binding) by name so `order: Order` reads `{order}`. As with nested routes, `teams.{team}.orders.{order}` scopes the order to that team. If no matching row exists or a parameter fails to parse, Laravel rejects the subscription with a `403` response without calling your callback:

```rust
use laravel::broadcast::Channels;
use laravel::prelude::*;

use crate::models::{Order, Team, User};

pub fn routes(channel: &mut Channels) {
    channel.private("teams.{team}.orders.{order}", team_order);
}

async fn team_order(team: Team, order: Order, user: Authenticated<User>) -> bool {
    user.team_id == team.id && order.user_id == user.id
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

Next, configure Echo once at the top of `resources/js/app.tsx`:

```js
import { configureEcho } from '@laravel/echo-react';

configureEcho({
    broadcaster: 'reverb',
    namespace: false,
});
```

By default, Echo prefixes event names with `App.Events`, which Laravel Rust's events do not use. Setting `namespace: false` disables that prefix so you can listen for events by the exact name they broadcast with, like `'OrderShipped'`.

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
> Even with `namespace: false`, Echo converts dots inside an event name into backslashes. Prefix any event name that contains dots with a leading dot (for example, `'.order.shipped'` or `'.export.progress'`) so Echo uses the name as written.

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

`to_others` reads the socket ID from the request's `X-Socket-ID` header and excludes only that browser tab, leaving the user's other open tabs subscribed. If the request does not include a socket ID, `to_others` broadcasts to everyone.

To send the `X-Socket-ID` header automatically on every Inertia request (including pages without a [live prop](inertia.md#live-props)), register a socket ID resolver alongside `configureEcho` in `resources/js/app.tsx`:

```js
import { socketId } from '@inertiajs/react';
import { configureEcho, echo } from '@laravel/echo-react';

configureEcho({
    broadcaster: 'reverb',
    namespace: false,
});

socketId.resolveUsing(() => echo().socketId());
```

When making requests with `fetch`, read the socket ID from Echo's `useSocketId` hook and pass it in the `X-Socket-ID` header. Outside a request (for example, inside a queued job), you may exclude a specific socket directly with `except_socket("123.456")`.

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

Dispatching a broadcast event prepares its channels and payload, then pushes a job onto your queue to publish them. If Reverb is temporarily unreachable, the job retries automatically. If Reverb rejects the broadcast (for example, due to an invalid `REVERB_APP_SECRET`), the job fails immediately with Reverb's error message. Inside a [database transaction](events.md#database-transactions), the broadcast waits until the transaction commits, and a rollback discards it so browsers never receive updates for rolled-back data.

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

# Wayfinder

- [Introduction](#introduction)
- [Generating Actions](#generating-actions)
    - [Generating as the Server Starts](#generating-as-the-server-starts)
    - [Building for Production](#building-for-production)
- [Using Actions](#using-actions)
    - [Parameters](#parameters)
    - [Query Strings](#query-strings)
    - [Methods and Forms](#methods-and-forms)
- [What Is Generated](#what-is-generated)
- [Page Types](#page-types)
    - [How Pages Are Learned](#how-pages-are-learned)
    - [What the Types Say](#what-the-types-say)
    - [Type-Checking in CI](#type-checking-in-ci)

<a name="introduction"></a>
## Introduction

PHP Laravel's [Wayfinder](https://github.com/laravel/wayfinder) generates TypeScript functions for your routes, so your frontend links to them as your backend does. Laravel Omega's Wayfinder generates one for each handler, which builds its route's URL exactly as [`url::route`](urls.md) does:

```ts
import { show, update } from '@/actions/app/http/handlers/users';

show(1); // { url: '/users/1', method: 'get' }
show.url(1); // '/users/1'
update.patch(1); // { url: '/users/1', method: 'patch' }
```

There's nothing to keep in sync by hand: when a route's URI changes, so does its action, and when a handler is renamed or removed, every page that still imports it fails to type-check.

An action is an object with a `url` and a `method`. For a `GET`, `POST`, `PUT`, `PATCH` or `DELETE` route, Inertia's `router`, `<Form>` and `useForm` accept it wherever they take a URL:

```ts
router.visit(show(1));
form.submit(update(1));
```

```tsx
<Form action={store()}>...</Form>
```

```vue
<Form :action="store()">...</Form>
```

<a name="generating-actions"></a>
## Generating Actions

The `wayfinder:generate` command writes the actions for every route with a handler to link to:

```shell
cargo run -- wayfinder:generate
```

The actions go in `resources/js/actions`, and the small runtime they share in `resources/js/wayfinder`. Write them elsewhere with `--path`, relative to your application. Your own files in those directories are left alone: only files the command generated are updated or removed.

<a name="generating-as-the-server-starts"></a>
### Generating as the Server Starts

Your routes only change when your application is compiled again, so the server can write the actions itself when it starts. Turn this on with `generate` in a [config file](configuration.md#config-files), as the application skeleton does, so `WAYFINDER_GENERATE=false` in `.env` can still turn it off. It also [learns your pages' types](#page-types):

```rust
pub fn configure(config: &mut Config, env: &Env) {
    config.wayfinder.generate = env.get("WAYFINDER_GENERATE").unwrap_or(true);
}
```

In [debug mode](configuration.md#debug-mode), `serve` then writes the actions before it starts listening. They always match the routes being served, and Vite picks up the changed files as you restart the server. A file that can't be written is reported as a warning, without stopping the server. Outside of debug mode, `serve` never writes files.

To restart the server whenever your Rust code changes, so the actions follow your routes as you work, run it under a watcher such as [cargo-watch](https://crates.io/crates/cargo-watch):

```shell
cargo watch -x run
```

<a name="building-for-production"></a>
### Building for Production

Run the command before building your frontend:

```shell
cargo run -- wayfinder:generate
npm run build
```

If you commit the actions instead, commit `resources/js/actions` and the runtime they import, `resources/js/wayfinder/index.ts`, but not `resources/js/wayfinder/types.ts`: the [page types](#page-types) are learned as pages render, rather than committed. Check that the actions are up to date in CI with `--check`, which fails when any would change. It writes nothing, and leaves the page types alone:

```shell
cargo run -- wayfinder:generate --check
```

<a name="using-actions"></a>
## Using Actions

<a name="parameters"></a>
### Parameters

Parameters fill the route's placeholders as `url::route` fills them: domain parameters first, then the path's. Pass a single value, an array in order, or an object by name:

```ts
// route.get("/posts/{post}/comments/{comment}", comments::show);

show([1, 2]); // { url: '/posts/1/comments/2', method: 'get' }
show({ post: 1, comment: 2 });
```

Values are percent-encoded for you, and a wildcard `{*path}` keeps its slashes. Trailing optional parameters may be omitted, as in Rust, but not skipped: `/archive/{year?}/{month?}` can't link to a month without a year. A missing parameter throws an error, and is a type error first: each action's arguments are typed by its route.

<a name="query-strings"></a>
### Query Strings

Pass `query` in the options, after the parameters:

```ts
index.url({ query: { page: 2, tags: ['rust', 'php'] } }); // '/users?page=2&tags%5B%5D=rust&tags%5B%5D=php'
show.url(1, { query: { tab: 'posts' } }); // '/users/1?tab=posts'
show(1, { query: { tab: 'posts' } }); // { url: '/users/1?tab=posts', method: 'get' }
```

Arrays of values and nested objects use PHP's bracket syntax, which Laravel Omega's [input](requests.md) understands, and booleans become `1` and `0`. `mergeQuery` keeps the current page's query string and changes the given parameters: each replaces all of that parameter's values, and `null` removes them. When rendering on the server there's no current page, so its values are only added.

<a name="methods-and-forms"></a>
### Methods and Forms

An action uses its route's first method, and has a function for each of its methods:

```ts
// route.on(&[Method::PUT, Method::PATCH], "/users/{user}", users::update);

update(1); // { url: '/users/1', method: 'put' }
update.patch(1); // { url: '/users/1', method: 'patch' }
update.definition; // { methods: ['put', 'patch'], uri: '/users/{user}' }
```

HTML forms can only send `GET` and `POST`, so `form` gives a form's `action` and `method`, with `PUT`, `PATCH` and `DELETE` [spoofed](routing.md#form-method-spoofing) by `_method` in the URL. A route with only `OPTIONS` has no `form`:

```ts
update.form(1); // { action: '/users/1?_method=PUT', method: 'post' }
update.form.patch(1); // { action: '/users/1?_method=PATCH', method: 'post' }
```

```tsx
<form {...update.form(user.id)}>...</form>
```

```vue
<form v-bind="update.form(user.id)">...</form>
```

<a name="what-is-generated"></a>
## What Is Generated

Each module of handlers gets a file at its path, as `route:list` names it, and each handler is exported in camelCase:

| Handler | Import |
| --- | --- |
| `app::http::handlers::users::show` | `import { show } from '@/actions/app/http/handlers/users'` |
| `app::http::handlers::forms::submit_validation` | `import { submitValidation } from '@/actions/app/http/handlers/forms'` |

The path is the handler's, as Rust names its type: see [Routes Are Identified by Their Handlers](routing.md#routes-are-identified-by-their-handlers). Each file also has a default export of all its actions. A handler named after a reserved word, such as `delete`, is exported as `deleteMethod`, and is `delete` in the default export.

Some routes have no action:

- Redirects, fallbacks and closures have no handler to import.
- A handler that handles more than one URI, which `url::route` can't link to either: the command warns about it.
- Two handlers whose names are the same in camelCase, such as `show_user` and `showUser`: the command warns about them.

URLs are relative to your site's root, so they work wherever the application is served. A route with a [domain](routing.md#domain-routing) gets a URL without a scheme, such as `//acme.example.com/users/1`, which the browser completes with the page's scheme. In the browser, it keeps the page's port as `url::route` keeps the request's, such as `//acme.localhost:8000/users/1` in development. During server-side rendering, there's no page to take a port from.

<a name="page-types"></a>
## Page Types

Wayfinder also types the props of each [Inertia](inertia.md) page, so your frontend knows exactly what a handler passes it. Derive `Type` alongside `Serialize` on the types your props use, and render pages as you always do:

```rust
use laravel::inertia::{self, Inertia, Response};
use laravel::prelude::*;
use serde::Serialize;

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    pub id: u32,
    pub number: String,
    pub status: OrderStatus,
    pub shipped_at: Option<laravel::time::Timestamp>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Pending,
    Shipped,
}

pub async fn show(inertia: Inertia, orders: Inject<Orders>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let order = orders.find(id).await?.or_abort(404)?;

    Ok(inertia.render("Orders/Show", props! {
        "order" => order,
        "items" => inertia::defer(move || async move { load_items(id).await }),
    }))
}
```

Each page's props are then a type in the `Inertia.Pages` namespace, named after its component. There's nothing to import:

```tsx
export default function Show({ order, items }: Inertia.Pages.Orders.Show) {
    order.status; // 'pending' | 'shipped'
    items; // Item[] | undefined: deferred, so missing at first
}
```

```vue
<script setup lang="ts">
const props = defineProps<Inertia.Pages.Orders.Show>();
</script>
```

The types your props use are named by their Rust module, such as `app.models.Order`, and the [shared props](inertia.md#shared-data) are `Inertia.SharedProps`, which Inertia's `usePage().props` knows too. The `Type` derive finds what it needs through the prelude, so import `laravel::prelude::*` where you derive it.

Vue compiles `defineProps` into runtime props, so it needs to read the types too. Point its Vite plugin at them, by absolute path so it recompiles your pages when they change:

```ts
vue({
    script: { globalTypeFiles: [`${import.meta.dirname}/resources/js/wayfinder/types.ts`] },
}),
```

The types tell Inertia about your shared props by extending `@inertiajs/core`. npm installs it alongside your Inertia adapter; with pnpm, add it to your own dependencies: `pnpm add -D @inertiajs/core`.

<a name="how-pages-are-learned"></a>
### How Pages Are Learned

A handler's props aren't known until the page renders, so that's when Wayfinder learns them. With `generate` on, every page that renders in [debug mode](configuration.md#debug-mode) records its props' types under `storage/framework/wayfinder`, and `resources/js/wayfinder/types.ts` is updated from every page recorded. Visit a page as you work on it, and its types are current; your tests render the same pages, so running them learns every page they visit.

Pages are recorded by handler and component. `wayfinder:generate` forgets the pages of handlers that no longer have a route; delete `storage/framework/wayfinder` to forget the rest, such as a component a handler no longer renders.

<a name="what-the-types-say"></a>
### What the Types Say

- Props follow their types' `serde` attributes: renamed fields, skipped fields, `skip_serializing_if`, flattening and every enum representation.
- Deferred and optional props may be missing, as they are on the first render, as may a rescued prop, which is left out when it fails.
- Dotted keys such as `"auth.user"` are nested objects, as Inertia sends them.
- A value whose type doesn't derive `Type`, such as a third-party struct, is `unknown`. So are the fields of a props struct passed to `render` without `props!`: only `props!` sees each value's type.
- A component rendered by several handlers with different props is either one's props.
- Numbers are `number`. With [`preserve_big_integers`](inertia.md#large-integers), 64-bit integers are `number | bigint`, as integers beyond JavaScript's safe range arrive as `BigInt`s. A float that's `NaN` arrives as `null`, which its type leaves out.
- A `serde_json::Value` is `Inertia.JsonValue`.

<a name="type-checking-in-ci"></a>
### Type-Checking in CI

The learned pages aren't committed: `resources/js/wayfinder/types.ts` and the records in `storage/framework/wayfinder` are written as pages render. In CI, run your tests before checking your frontend's types, so every page your tests visit is typed:

```shell
cargo test
cargo run -- wayfinder:generate
npm run types:check
```

A page your tests never render has no type, so a component that uses `Inertia.Pages` for it fails to type-check: a reminder to test it.

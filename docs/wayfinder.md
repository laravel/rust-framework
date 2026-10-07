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

<a name="introduction"></a>
## Introduction

Just as Rust links to a route by its handler, with [`url::route`](urls.md), Wayfinder lets your frontend do the same. It generates a TypeScript function for each handler, which builds its route's URL exactly as `url::route` does:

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

```vue
<Form :action="store()">...</Form>
```

<a name="generating-actions"></a>
## Generating Actions

The `wayfinder:generate` command writes the actions for every route with a handler to link to:

```bash
cargo run -- wayfinder:generate
```

The actions go in `resources/js/actions`, and the small runtime they share in `resources/js/wayfinder`. Write them elsewhere with `--path`, relative to your application. Your own files in those directories are left alone: only files the command generated are updated or removed.

<a name="generating-as-the-server-starts"></a>
### Generating as the Server Starts

Your routes only change when your application is compiled again, so the server can write the actions itself when it starts. Turn this on with `generate_on_serve`, as the application skeleton does:

```rust
config.wayfinder.generate_on_serve = true;
```

In [debug mode](configuration.md#debug-mode), `serve` then writes the actions before it starts listening. They always match the routes being served, and Vite picks up the changed files as you restart the server. A file that can't be written is reported as a warning, without stopping the server. Outside of debug mode, `serve` never writes files.

<a name="building-for-production"></a>
### Building for Production

Run the command before building your frontend:

```bash
cargo run -- wayfinder:generate
npm run build
```

If you commit the generated files instead, check that they're up to date in CI with `--check`, which fails when any would change:

```bash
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
index({ query: { page: 2, tags: ['rust', 'php'] } }); // '/users?page=2&tags%5B%5D=rust&tags%5B%5D=php'
show(1, { query: { tab: 'posts' } }); // '/users/1?tab=posts'
```

Arrays of values and nested objects use PHP's bracket syntax, which Laravel Omega's [input](requests.md) understands, and booleans become `1` and `0`. In the browser, `mergeQuery` keeps the current page's query string and changes the given values.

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

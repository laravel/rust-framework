# Wayfinder

- [Introduction](#introduction)
- [Installation](#installation)
- [Generating TypeScript](#generating-typescript)
    - [Where files are written](#where-files-are-written)
    - [Keeping files up to date](#keeping-files-up-to-date)
- [Linking to routes](#linking-to-routes)
    - [Route parameters](#route-parameters)
    - [Query strings](#query-strings)
    - [Forms](#forms)
    - [Handlers with several routes](#handlers-with-several-routes)
    - [Which handlers are included](#which-handlers-are-included)
- [Models and enums](#models-and-enums)
- [Form input](#form-input)
- [Page props and other data](#page-props-and-other-data)
    - [Shared data](#shared-data)
- [Broadcasting](#broadcasting)
- [Environment variables](#environment-variables)
- [Matching your JSON](#matching-your-json)
- [Leaving things out](#leaving-things-out)
- [Renaming types](#renaming-types)
- [Deploying](#deploying)

<a name="introduction"></a>
## Introduction

With [Laravel Wayfinder](https://github.com/laravel/wayfinder), you can link to your Rust route handlers from TypeScript without hardcoding URLs in your frontend. Wayfinder generates typed route functions from your routes and reads their parameter types directly from each handler.

For example, imagine a handler in `src/http/handlers/posts.rs` that shows a post:

```rust
use laravel::inertia::{self, Page, props};

use crate::models::Post;

pub async fn show(post: Post) -> Page {
    inertia::render("Posts/Show", props! { post })
}
```

A component that links to the post imports the handler's function and the `Post` model's type:

```tsx
import { Link } from "@inertiajs/react";
import { show } from "@/wayfinder/http/handlers/posts";
import type { Post } from "@/wayfinder/models";

export default function PostLink({ post }: { post: Post }) {
    return <Link href={show(post)}>{post.title}</Link>;
}
```

When you regenerate the files after changing the route's URI, the link follows. If you remove the post's `title` column, TypeScript points you to the line that still reads it.

Wayfinder also generates types for your form input, enums, and broadcast events. You'll find the generated files in `resources/js/wayfinder`.

> [!NOTE]
> The examples in this guide import from `@/wayfinder`, which assumes your Vite configuration maps `@` to `resources/js`, as new Laravel applications do. Otherwise, import from a relative path like `../wayfinder/models`.

<a name="installation"></a>
## Installation

Wayfinder is built into Laravel via the `wayfinder` Cargo feature. Enable it in your `Cargo.toml`:

```toml
laravel-rust = { version = "0.1", features = ["database-postgres", "wayfinder"] }
```

<a name="generating-typescript"></a>
## Generating TypeScript

To generate your TypeScript, run the `wayfinder:generate` command:

```shell
laravel wayfinder:generate
```

The command only reads your routes and types. It doesn't connect to your database or start any of your application's services, so you may run it on any machine, including a build server.

If you use Vite Plus, add `resources/js/wayfinder/**` to `fmt.ignorePatterns` in `vite.config.ts`. Otherwise, `vp fmt` may rewrite the generated files and cause `wayfinder:generate --check` to fail:

```ts
fmt: {
    // ...
    ignorePatterns: ['**/*.md', 'resources/views/**', 'resources/js/wayfinder/**'],
},
```

<a name="where-files-are-written"></a>
### Where files are written

By default, Laravel writes the files to `resources/js/wayfinder`. To write them somewhere else, pass the `--path` option:

```shell
laravel wayfinder:generate --path=resources/js/generated
```

The files follow the layout of your `src` directory, so you import things from the same place in TypeScript as you would in Rust:

| In your application | Import from |
| --- | --- |
| The handlers in `src/http/handlers/posts.rs` | `@/wayfinder/http/handlers/posts` |
| Your models and their enums, in `src/models` | `@/wayfinder/models` |
| Anything else in `src/enums` | `@/wayfinder/enums` |

Everything in a directory under `src` shares one file. For example, `Post` in `src/models/post.rs` and `Customer` in `src/models/customer.rs` are both imported from `@/wayfinder/models`. Types you define alongside a handler (like a page's props struct) are written next to that handler's functions.

Each file Laravel writes begins with a comment saying so. Laravel only ever replaces or removes files with that comment, so your own files are safe, even in the same directory.

<a name="keeping-files-up-to-date"></a>
### Keeping files up to date

While you work locally, you won't usually need to run the command yourself. When your application has a `resources/js` directory, `serve` updates `resources/js/wayfinder` each time it starts, so `laravel dev` keeps your TypeScript current as you work. Laravel doesn't rewrite files that haven't changed, so Vite only reloads the page when something actually changes.

You may commit the generated files, so your editor always has them. If you do, run the command with `--check` in your CI. It writes nothing, lists any files that are out of date, and fails if there are some:

```shell
laravel wayfinder:generate --check
```

<a name="linking-to-routes"></a>
## Linking to routes

Each of your handlers gets a function with the same name, which returns the URL and method of its route:

```ts
import { show, store } from "@/wayfinder/http/handlers/posts";

show(post); // { url: "/posts/hello-world", method: "get" }
show.url(post); // "/posts/hello-world"
show.head(post); // { url: "/posts/hello-world", method: "head" }
show.definition; // { methods: ["get", "head"], url: "/posts/{post}" }

store(); // { url: "/posts", method: "post" }
```

Inertia's `Link` component, `router.visit`, and `useForm`'s `submit` all accept a URL and method, so you may pass these results to them directly.

Each file's default export holds all of its functions, so you may also write `posts.show(post)`. When a handler's name is reserved in JavaScript (like `delete`), its function is named `deleteMethod` instead.

<a name="route-parameters"></a>
### Route parameters

You may pass a route's parameters as an object, as an array in the order they appear in the URI, or, when the route has only one parameter, as the value itself:

```ts
import { edit } from "@/wayfinder/http/handlers/comments";

// Route: /posts/{post}/comments/{comment}/edit
edit({ post: 1, comment: 7 });
edit([1, 7]);
```

When a parameter is a [model](models.md#route-model-binding), you may pass the model itself, and Laravel uses whichever field the route looks the model up by. For example, if `Post`'s route key is its `slug`, all of these link to the same post:

```ts
show(post); // "/posts/hello-world"
show({ slug: "hello-world" });
show("hello-world");
```

Passing a post's `id` here is a type error, since the route expects a slug. A route that names another column, like `/posts/{post:id}`, accepts that field instead.

For scalar parameters, `Params<u64>` expects a number and `Params<String>` expects a string. If your handler uses `Params` with a struct, derive `Wayfinder` alongside `Deserialize` so Wayfinder can inspect each field's type (and optional parameters like `{year?}` in `/archive/{year?}/{month?}` become optional in TypeScript too):

```rust
use laravel::wayfinder::Wayfinder;

#[derive(Deserialize, Wayfinder)]
pub struct ArchiveParams {
    pub year: Option<u16>,
    pub month: Option<u8>,
}

pub async fn archive(Params(params): Params<ArchiveParams>) -> Page {
    // ...
}
```

```ts
archive({ year: 2026, month: 4 });
archive({ year: 2026 });
archive();
```

For tuples or other types Wayfinder can't describe, each parameter accepts a string or number.

<a name="query-strings"></a>
### Query strings

Every route function accepts an options object as its last argument. Use `query` to set the query string. To change pages and keep the current filters, pass `mergeQuery` and the URL to read them from. In an Inertia component, `usePage().url` gives you the same URL on the server and in the browser:

```ts
import { usePage } from "@inertiajs/react";
import { index } from "@/wayfinder/http/handlers/posts";

const { url } = usePage(); // "/posts?status=live&page=1"

index.url({ query: { page: 2 } }); // "/posts?page=2"
index.url({ from: url, mergeQuery: { page: 3 } }); // "/posts?status=live&page=3"
index.url({ from: url, mergeQuery: { status: null } }); // "/posts?page=1"
```

To remove an optional filter, pass `null` in `mergeQuery`. Leaving the field out or passing `undefined` keeps its current value.

When the handler reads its [query string](requests.md#query-string-input) with `Query`, TypeScript checks the values you pass. For example, given this handler:

```rust
#[laravel::query]
pub struct PostFilters {
    #[default = 1]
    pub page: u32,
    pub status: Option<PostStatus>,
}

pub async fn index(Query(filters): Query<PostFilters>) -> Page {
    // ...
}
```

Your frontend may only pass a number for `page`, and one of the post's statuses for `status`:

```ts
index({ query: { page: 2, status: PostStatus.Published } });
```

You may also call `index()` with no arguments because `page` has a default and `status` is optional. If a query field is required, you must pass it in `query` (or preserve it from an existing URL with `mergeQuery`).

<a name="forms"></a>
### Forms

HTML forms can only send `GET` and `POST` requests. When you're building a plain `<form>`, the `form` function returns its `action` and `method` attributes, and sends any other method in the `_method` field that Laravel reads:

```tsx
import { update } from "@/wayfinder/http/handlers/posts";

<form {...update.form(post)}>
    {/* action="/posts/hello-world?_method=PUT" method="post" */}
</form>
```

When a route accepts several methods, `form` uses the first one. You may choose another by name, like `update.form.patch(post)`.

<a name="handlers-with-several-routes"></a>
### Handlers with several routes

Sometimes a single handler serves more than one route:

```rust
route.get("/feed", posts::feed);
route.get("/feed.xml", posts::feed);
```

Since the function can't know which route you mean, it becomes an object with a function for each route, keyed by URI:

```ts
import { feed } from "@/wayfinder/http/handlers/posts";

feed["/feed.xml"].url(); // "/feed.xml"
```

When two routes share a URI and only differ by method, their keys include the HTTP method, like `"post /posts"`.

<a name="which-handlers-are-included"></a>
### Which handlers are included

Laravel writes a function for each handler registered in your application's route files, skipping:

- Routes registered by Laravel itself or third-party packages.
- Routes that use a closure instead of a named handler.
- Routes without a handler, like redirects and view routes.
- Handlers marked with `#[laravel::wayfinder(ignore)]`, as described in [Leaving things out](#leaving-things-out).

<a name="models-and-enums"></a>
## Models and enums

Each of your [models](models.md) gets a type with the fields its JSON has. Relationships are optional, since a model's JSON only includes a relationship once you've loaded it:

```rust
/// A blog post.
#[model(route_key = "slug")]
pub struct Post {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub body: Option<String>,
    pub status: PostStatus,
    #[belongs_to]
    pub user: BelongsTo<User>,
}
```

```ts
/**
 * A blog post.
 */
export type Post = {
    id: number;
    slug: string;
    title: string;
    body: string | null;
    status: PostStatus;
    user?: User;
};
```

Your doc comments carry over as JSDoc, so your editor shows them in TypeScript too. Fields hidden from your model's JSON (like password hashes) never appear in the generated types.

Each of your [enums](models.md#enum-columns) becomes a list of its values, and a type with the same name, so your frontend can compare values without typing out strings:

```rust
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum PostStatus {
    Draft,
    InReview,
    Published,
}
```

```ts
export const PostStatus = {
    Draft: "draft",
    InReview: "in_review",
    Published: "published",
} as const;

export type PostStatus = (typeof PostStatus)[keyof typeof PostStatus];
```

```ts
import { PostStatus } from "@/wayfinder/models";

if (post.status === PostStatus.InReview) {
    // ...
}
```

Your [JSON columns](models.md#json-columns) and embedded values get types too.

<a name="form-input"></a>
## Form input

Your [form input](validation.md) structs get matching TypeScript types with the fields your frontend sends. Fields that can be omitted (like optional fields or those with defaults) are marked optional. For example, given an input struct in `src/http/handlers/posts.rs` next to its handler:

```rust
#[laravel::input]
#[validate(authenticated)]
pub struct NewPost {
    #[validate(required)]
    pub title: String,
    pub body: Option<String>,
    pub tags: Vec<String>,
}

pub async fn store(Valid(input): Valid<NewPost>) -> Redirect {
    // ...
}
```

To build the form in an Inertia component, use `Input<typeof store>`. Wayfinder gets the input type from the handler's `Valid<NewPost>` or `ValidRequest<NewPost>` argument, so the form follows the handler even if you rename or move `NewPost`:

```ts
import { useForm } from "@inertiajs/react";
import type { Input } from "@/wayfinder";
import { store } from "@/wayfinder/http/handlers/posts";

const form = useForm<Input<typeof store>>({ title: "", tags: [] });

form.submit(store());
```

Wayfinder also includes virtual fields that [validation](validation.md) reads even when your struct doesn't store them. For example, `#[validate(required, confirmed)]` on `email` makes both `email` and `email_confirmation` required in the generated type.

Adding `required` to an `Option<String>` field types it as `string` in the form, while `Sometimes` fields remain optional. Conditional rules like `required_if` are still evaluated by Laravel when the request arrives.

<a name="page-props-and-other-data"></a>
## Page props and other data

Your frontend often receives data that isn't a model, like the props of an Inertia page. Props built with `props!` aren't typed since their shape isn't known at compile time. Instead, [pass a struct](inertia.md#props) to `inertia::render` and derive `Wayfinder` alongside `Serialize`:

```rust
use laravel::inertia::{self, Page};
use laravel::wayfinder::Wayfinder;

use crate::models::Post;

#[derive(Serialize, Wayfinder)]
#[serde(rename_all = "camelCase")]
pub struct ShowProps {
    pub post: Post,
    pub can_edit: bool,
}

pub async fn show(post: Post) -> Page {
    inertia::render("Posts/Show", ShowProps { post, can_edit: true })
}
```

`ShowProps` keeps its name, and since it's defined in `src/http/handlers/posts.rs`, your page component imports it from the same file as the handler's functions:

```tsx
import type { ShowProps } from "@/wayfinder/http/handlers/posts";

export default function Show({ post, canEdit }: ShowProps) {
    // ...
}
```

We recommend naming each props struct after its handler (`IndexProps`, `ShowProps`) and keeping it next to the handler. When several handlers render the same page (for example, `create` and `edit` sharing a form), name it after the page instead (`PostFormProps`). The same pattern works for any other data your frontend receives: derive `Wayfinder` next to `Serialize`, and the type is generated alongside where you define it.

If you [paginate](pagination.md) your posts, a `posts: Paginator<Post>` field gives you `posts.data` as `Post[]`, along with the page numbers, links, and total. `SimplePaginator` and `CursorPaginator` also preserve the item type and include only the fields each paginator sends.

<a name="custom-type-descriptions"></a>
#### Custom type descriptions

When Wayfinder can't infer a field's type, it falls back to `unknown`. If you have a type that implements `Serialize` by hand, implement `Describe` so Wayfinder knows what JSON it produces. For example, a price serialized as whole cents uses `Type::Integer`:

```rust
use laravel::wayfinder::{Describe, Type, Types};

pub struct Cents(u64);

impl Describe for Cents {
    fn describe(_: &mut Types) -> Type {
        Type::Integer
    }
}
```

<a name="shared-data"></a>
### Shared data

Your navigation bar may need the logged-in user on every page. To give `usePage().props` a type for the [data you share](inertia.md#shared-data), mark a struct with `#[wayfinder(shared)]`. In your middleware's `share` method, call `into_props()` to turn that struct into Inertia props:

```rust
use laravel::inertia::{self, IntoProps, Props};
use laravel::prelude::*;
use laravel::wayfinder::Wayfinder;

use crate::models::User;

#[derive(Serialize, Wayfinder)]
#[wayfinder(shared)]
pub struct SharedProps {
    pub name: String,
    pub user: Option<User>,
}

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        let props = SharedProps {
            name: laravel::config().app.name.clone(),
            user: request.user().await?,
        };

        Ok(props.into_props()?)
    }
}
```

Wayfinder writes `SharedProps` into Inertia's configuration in `inertia.d.ts`. In any component, TypeScript now knows that `user` is a `User` or `null`:

```tsx
import { usePage } from "@inertiajs/react";

const { user } = usePage().props;
```

Only one struct in your application may carry `#[wayfinder(shared)]`. The attribute controls the generated TypeScript type, while your middleware still decides what data is actually sent on each request.

<a name="broadcasting"></a>
## Broadcasting

When your application [broadcasts events](broadcasting.md), Laravel writes a function for each of your channels and a type for each event's payload, so listening with Echo is typed from end to end.

Wayfinder names each channel function after its authorization callback. For example, the `post` callback in `src/routes/channels.rs` becomes `post`, imported from `@/wayfinder/routes/channels`. You may pass the model or its route key:

```rust
pub fn routes(channel: &mut Channels) {
    channel.private("posts.{post}", post);
}

async fn post(post: Post, user: Authenticated<User>) -> bool {
    post.user_id == user.id
}
```

```tsx
import { useEcho } from "@laravel/echo-react";
import { post as postChannel } from "@/wayfinder/routes/channels";

useEcho(postChannel(post), "PostPublished", (event) => {
    console.log(event.post.title);
});
```

Unlike HTTP route parameters, broadcast channel names can only contain ASCII letters, digits, and `_`, `-`, `=`, `@`, `,`, `;`, and `.`, and must stay within 200 bytes. The generated helper throws if a parameter breaks those rules. If a model's slug may contain other characters, key the channel by ID (`posts.{id}`) instead.

<a name="event-payloads"></a>
#### Event payloads

Each event that lists its channels in `#[event(broadcast(..))]` gets a payload type next to your other types (for example, `@/wayfinder/events`). It mirrors the broadcast payload itself, including the event's `pub` fields, any `#[event(rename = "..")]` renames, and omitting `#[event(skip)]` fields:

```rust
use laravel::event::Event;

use crate::models::PostStatus;

#[derive(Event)]
#[event(broadcast(private = "posts.{post_id}"))]
pub struct PostPublished {
    pub post_id: i64,
    #[event(rename = "headline")]
    pub title: String,
    pub status: PostStatus,
    #[event(skip)]
    pub editor: String,
}
```

```ts
export type PostPublished = {
    post_id: number;
    headline: string;
    status: PostStatus;
};
```

Wayfinder also writes `echo.d.ts` so Echo knows the payload type for each event name automatically. If an event's broadcast name contains a dot (like `order.shipped`), listen for `.order.shipped` so Echo matches the exact name.

Channels registered with closures and events that [build a custom payload](broadcasting.md#custom-broadcasts) are skipped since their shapes aren't known statically. If two events broadcast under the same name, `wayfinder:generate` fails and reports both of them.

<a name="environment-variables"></a>
## Environment variables

Vite exposes every variable in your `.env` file beginning with `VITE_` on `import.meta.env`. Wayfinder declares those variables in `vite-env.d.ts` so your editor autocompletes them:

```ini
VITE_APP_NAME="${APP_NAME}"
VITE_REVERB_HOST=localhost
```

```ts
/// <reference types="vite/client" />

interface ImportMetaEnv {
    readonly VITE_APP_NAME: string;
    readonly VITE_REVERB_HOST: string;
}

interface ImportMeta {
    readonly env: ImportMetaEnv;
}
```

Wayfinder reads variable names from `.env.example` and `.env` in your application's [base path](configuration.md#the-base-path), writing only the names and never their values. Because it ignores machine-level environment variables, everyone on your team generates the same file, and build servers without a `.env` file still get every variable listed in `.env.example`.

<a name="matching-your-json"></a>
## Matching your JSON

Wayfinder reads Serde attributes to match the exact shape your application sends and accepts:

| Attribute | In TypeScript |
| --- | --- |
| `#[serde(rename = "..")]`, `#[serde(rename_all = "..")]` | Uses the renamed field or variant name. |
| `#[serde(skip)]` | Omits the field or variant. |
| `#[serde(skip_serializing)]` | Omits the field from outgoing data like models and props. |
| `#[serde(skip_deserializing)]` | Omits the field from form input. |
| `#[serde(skip_serializing_if = "..")]` | Marks the field optional since it may be absent. |
| `#[serde(default)]` | Marks the field optional in form input. |
| `#[serde(flatten)]` | Merges the inner type's fields into the outer type. |
| `#[serde(tag = "..")]`, `#[serde(untagged)]` | Matches the tagged or untagged JSON shape (for example, `{ type: "linked"; href: string }`). |
| `#[serde(with = "..")]` | Emits `unknown`, since your custom serializer controls the JSON. |

<a name="leaving-things-out"></a>
## Leaving things out

Some handlers aren't meant for your frontend, like a Stripe webhook endpoint. To exclude a handler from Wayfinder, add `#[laravel::wayfinder(ignore)]`:

```rust
#[laravel::wayfinder(ignore)]
pub async fn stripe(request: Request) -> StatusCode {
    // ...
}
```

To leave out a model, enum, or struct, use `#[wayfinder(ignore)]`. Types that refer to it have `unknown` in its place:

```rust
#[derive(Serialize, Wayfinder)]
#[wayfinder(ignore)]
pub struct QueryLog {
    pub queries: Vec<String>,
}
```

`#[wayfinder(ignore)]` also works on an individual field or enum variant. Unlike `#[serde(skip)]`, the value still appears in your JSON and is only hidden from TypeScript:

```rust
#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    #[wayfinder(ignore)]
    pub is_admin: bool,
}
```

> [!WARNING]
> `#[wayfinder(ignore)]` doesn't stop a value from reaching the browser. To keep a value on the server, use `#[serde(skip)]`, which leaves it out of both your JSON and your TypeScript.

<a name="renaming-types"></a>
## Renaming types

Since everything in a directory shares one file, two types with the same name there would clash. When they do, `wayfinder:generate` fails and names both of them. Give one of them another name with `#[wayfinder(rename = "..")]`:

```rust
/// A post, as a list shows it.
#[derive(Serialize, Wayfinder)]
#[wayfinder(rename = "PostSummary")]
pub struct Post {
    pub title: String,
}
```

This only changes the type's name in TypeScript. To rename a field, use `#[serde(rename = "..")]`, which changes your JSON too.

<a name="deploying"></a>
## Deploying

Your frontend imports the generated files, so they need to exist before `npm run build`. If you don't commit them, generate them with your release build before building your frontend:

```shell
cargo build --release
./target/release/example-app wayfinder:generate
npm run build
```

Generating doesn't connect to your database or any other service, so this works on any build server, including [Laravel Cloud](deployment.md#deploying-to-laravel-cloud). If you commit the generated files instead, run `wayfinder:generate --check` in CI so stale files fail the build before you deploy.

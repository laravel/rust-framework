# Wayfinder

- [Introduction](#introduction)
- [Installation](#installation)
- [Generating TypeScript](#generating-typescript)
    - [Where files are written](#where-files-are-written)
    - [Keeping files up to date](#keeping-files-up-to-date)
- [Route functions](#route-functions)
    - [Route parameters](#route-parameters)
    - [Query strings](#query-strings)
    - [Forms](#forms)
    - [Handlers with several routes](#handlers-with-several-routes)
    - [Which handlers are generated](#which-handlers-are-generated)
- [Types](#types)
    - [Models](#models)
    - [Enums](#enums)
    - [Request input](#request-input)
    - [Your own types](#your-own-types)
    - [Serde attributes](#serde-attributes)
- [Environment variables](#environment-variables)
- [Leaving things out](#leaving-things-out)
- [Renaming types](#renaming-types)
- [Deploying](#deploying)

<a name="introduction"></a>
## Introduction

When your frontend talks to your backend, it usually does so through strings and hand-written types: a URL like `/posts/${post.slug}` here, a `type Post = { .. }` there. Each one is a copy of something your Rust code already knows, and nothing tells you when the two drift apart. Rename a route or drop a column, and you find out when a user does.

Wayfinder removes the copies. It reads your routes and your Rust types and generates TypeScript from them, so your frontend calls your handlers and uses your models with full type checking. It's the Laravel Rust version of [Laravel Wayfinder](https://github.com/laravel/wayfinder), and since Rust's types already describe your JSON exactly, there's nothing for you to annotate.

For example, say `src/http/handlers/posts.rs` has a handler that shows a post:

```rust
use laravel::inertia::{self, Page, props};

use crate::models::Post;

pub async fn show(post: Post) -> Page {
    inertia::render("Posts/Show", props! { post })
}
```

Your React component imports the handler's route function and the `Post` model's type, and links to the post:

```tsx
import { Link } from "@inertiajs/react";
import { show } from "@/wayfinder/http/handlers/posts";
import type { Post } from "@/wayfinder/models";

export default function PostLink({ post }: { post: Post }) {
    return <Link href={show(post)}>{post.title}</Link>;
}
```

Now, if you change the route's URI, the URL follows. If you change the post's route key or remove its `title` column, TypeScript points you at every component you need to update.

> [!NOTE]
> The examples in this guide import from `@/wayfinder`, which assumes your Vite configuration maps `@` to `resources/js`, as new Laravel applications do. If yours doesn't, import from a relative path, such as `../wayfinder/models`.

<a name="installation"></a>
## Installation

Wayfinder is built into Laravel via the `wayfinder` Cargo feature. To get started, enable it in your `Cargo.toml`:

```toml
laravel-rust = { version = "0.1", features = ["database-postgres", "wayfinder"] }
```

When the feature is off, the derives and attributes in this guide compile to nothing, so you may leave them in your code either way.

<a name="generating-typescript"></a>
## Generating TypeScript

To generate your TypeScript, run the `wayfinder:generate` command:

```shell
laravel wayfinder:generate
```

Generating only reads your routes and types. It doesn't connect to your database or boot your application's services, so it runs in a fraction of a second, even on a machine with none of your production services available.

<a name="where-files-are-written"></a>
### Where files are written

By default, the command writes to `resources/js/wayfinder`. If you'd prefer another directory, pass `--path`:

```shell
laravel wayfinder:generate --path=resources/js/generated
```

The generated files mirror your crate's modules, so you import from TypeScript the same way you'd import from Rust:

| Rust | TypeScript |
| --- | --- |
| The handlers in `crate::http::handlers::posts` | `@/wayfinder/http/handlers/posts` |
| The types in `crate::models` and its submodules | `@/wayfinder/models` |
| The types in `crate::enums` and its submodules | `@/wayfinder/enums` |
| Types at the root of your crate | `@/wayfinder/types` |

Types are grouped by your crate's top-level module. So `crate::models::post::Post` and `crate::models::customer::Customer` both come from `@/wayfinder/models`, just as you'd `use crate::models::{Customer, Post}` in Rust. A type that lives in a handler module is written next to that module's route functions, so a handler and the types it works with stay together.

Each file the command writes starts with a comment saying so. The command only replaces or removes files that have this comment, so it never touches a file of your own, even if it sits in the same directory.

<a name="keeping-files-up-to-date"></a>
### Keeping files up to date

While you work locally, you won't usually need to run the command yourself. When your application has a `resources/js` directory, `serve` updates `resources/js/wayfinder` each time it starts, so `laravel dev` keeps your TypeScript current as it rebuilds your server. Files that haven't changed aren't rewritten, so Vite only reloads the page when your TypeScript actually changes.

You may commit the generated files, so your editor and type checker always have them. If you do, add the `--check` option to your CI. It writes nothing, lists the files that are out of date, and fails if there are any:

```shell
laravel wayfinder:generate --check
```

<a name="route-functions"></a>
## Route functions

Wayfinder gives each of your handlers a function, with the handler's name, that returns the URL and method of its route:

```ts
import { show, store } from "@/wayfinder/http/handlers/posts";

show(post); // { url: "/posts/hello-world", method: "get" }
show.url(post); // "/posts/hello-world"
show.head(post); // { url: "/posts/hello-world", method: "head" }
show.definition; // { methods: ["get", "head"], url: "/posts/{post}" }

store(); // { url: "/posts", method: "post" }
```

Inertia's `Link` component, `router.visit`, and `useForm`'s `submit` all accept a `{ url, method }` object, so you may pass a route function's result straight to them.

Each file also has a default export that holds all of its handlers, which reads nicely when you'd like to keep the module's name in view, such as `posts.show(post)`. If a handler's name is reserved in JavaScript, like `delete`, Wayfinder adds `Method` to its name, so you'd import `deleteMethod`.

<a name="route-parameters"></a>
### Route parameters

You may pass a route's parameters as an object, as an array in the order they appear in the URI, or, when the route has only one, as the value itself:

```ts
import { edit } from "@/wayfinder/http/handlers/comments";

// Route: /posts/{post}/comments/{comment}/edit
edit({ post: 1, comment: 7 });
edit([1, 7]);
```

When a parameter binds a [model](models.md#route-model-binding), you may simply pass the model. Wayfinder knows which field the route finds the model by, and reads it for you. For example, if `Post` is declared with `#[model(route_key = "slug")]`, these all link to the same post:

```ts
show(post); // "/posts/hello-world"
show({ slug: "hello-world" });
show("hello-world");
```

The parameter has the type of that field, so passing a post's `id` to a route that expects its `slug` is a type error. If a route names another field, such as `/posts/{post:id}`, its function takes the `id` instead.

When a handler receives its parameters with `Params<T>`, each parameter has the type of `T`'s matching field. Optional parameters, such as the `{year?}` in `/archive/{year?}`, are optional in TypeScript too.

<a name="query-strings"></a>
### Query strings

Every route function accepts an `options` argument. Its `query` sets the URL's query string, while `mergeQuery` merges your values into the current page's query string:

```ts
index({ query: { page: 2 } }); // "/posts?page=2"
index({ mergeQuery: { page: 3 } }); // Keeps the current page's other parameters...
```

When the handler takes a [`Query<T>`](requests.md#query-string-input), `query` has the type of `T`, so TypeScript checks the parameters you pass. For example, given this handler:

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

Your frontend may only pass a numeric `page` and one of the post statuses:

```ts
index({ query: { page: 2, status: PostStatus.Published } });
```

<a name="forms"></a>
### Forms

HTML forms can only send `GET` and `POST` requests. So, when you're building a plain `<form>`, the `form` method returns its `action` and `method` attributes, and passes any other method in the `_method` field that Laravel reads:

```tsx
import { update } from "@/wayfinder/http/handlers/posts";

<form {...update.form(post)}>
    {/* action="/posts/hello-world?_method=PUT" method="post" */}
</form>
```

If a route answers several methods, `form` uses the first one. You may pick another with its name, such as `update.form.patch(post)`.

<a name="handlers-with-several-routes"></a>
### Handlers with several routes

Sometimes a single handler serves more than one route:

```rust
route.get("/feed", posts::feed);
route.get("/feed.xml", posts::feed);
```

Wayfinder can't guess which one you mean, so the handler's export is an object of route functions, keyed by each route's URI:

```ts
import { feed } from "@/wayfinder/http/handlers/posts";

feed["/feed.xml"].url(); // "/feed.xml"
```

If two of the routes share a URI and differ only by method, their keys start with the methods, such as `"post /posts"`.

<a name="which-handlers-are-generated"></a>
### Which handlers are generated

Wayfinder generates route functions for your application's handlers: the functions in your crate that your own route files register. It skips:

- Routes that the framework and your packages register for themselves.
- Closures, since your frontend has no name to import them by.
- Routes without a handler, such as redirects and `route.view`.
- Handlers you've marked with `#[laravel::wayfinder(ignore)]`, which we'll [cover below](#leaving-things-out).

<a name="types"></a>
## Types

Along with your routes, Wayfinder generates a TypeScript type for every type that one of Laravel's macros defines, whether or not a route uses it. There's nothing to opt in to: if you've written a model, an enum, or a request input, your frontend already has its type.

<a name="models"></a>
### Models

A model's type has each field its JSON has. Relations are optional, since the JSON only includes them once you've loaded them:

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

Documentation comments come along too, so your editor shows them on the frontend just as it does in Rust. And since fields that hold secrets, such as a `PasswordHash`, must already be marked `#[serde(skip)]`, they never appear in your TypeScript.

<a name="enums"></a>
### Enums

An enum of unit variants becomes a constant and a type with the same name, so your frontend may compare values without repeating their strings:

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

Types that derive `Newtype`, `db::Json`, or `db::Embed` are generated too.

<a name="request-input"></a>
### Request input

Structs marked [`#[laravel::input]`](validation.md) or [`#[laravel::query]`](requests.md#query-string-input) describe what your frontend sends. So any field the frontend may leave out, such as an `Option`, a `Sometimes`, or a field with a default, is optional:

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

To save you from remembering which struct each handler takes, every handler's file also names its request body and query string after the handler: `StoreRequest` for `store`'s body, or `IndexQuery` for `index`'s query string. They work nicely with Inertia's `useForm`:

```ts
import { useForm } from "@inertiajs/react";
import { store, type StoreRequest } from "@/wayfinder/http/handlers/posts";

const form = useForm<StoreRequest>({ title: "", tags: [] });

form.submit(store());
```

<a name="your-own-types"></a>
### Your own types

For any other type your frontend receives, such as the props of an Inertia page, derive `TypeScript` alongside `Serialize` or `Deserialize`:

```rust
use laravel::wayfinder::TypeScript;

#[derive(Serialize, TypeScript)]
pub struct DashboardStats {
    pub posts: u64,
    pub drafts: u64,
    pub latest: Option<Post>,
}
```

If a field's type doesn't implement `TypeScript`, Wayfinder writes it as `unknown`, with a comment naming the Rust type, so your generated code always compiles. Of course, you may also describe a type by hand. Implement the `TypeScript` trait and return a TypeScript type:

```rust
use laravel::wayfinder::{TypeScript, Types};

pub struct Cents(u64);

impl TypeScript for Cents {
    fn typescript(_: &mut Types) -> String {
        "number".to_owned()
    }
}
```

<a name="serde-attributes"></a>
### Serde attributes

Wayfinder reads the same Serde attributes that `Serialize` and `Deserialize` do, so your TypeScript always matches the JSON your application sends and receives:

| Attribute | In TypeScript |
| --- | --- |
| `rename`, `rename_all` | The field or variant has its renamed key. |
| `skip` | The field or variant is left out. |
| `skip_serializing` | The field or variant is left out of the types your application sends, such as models. |
| `skip_deserializing` | The field or variant is left out of the types your application receives, such as input. |
| `skip_serializing_if` | The field is optional, since it may be missing. |
| `default` | In request input, the field is optional. |
| `flatten` | The inner type's fields are merged into the outer type. |
| `transparent` | The type is its only field's type. |
| `tag`, `content`, `untagged` | The enum is the union its tagging writes, such as `{ type: "linked"; href: string }`. |
| `with`, `serialize_with`, `deserialize_with` | The field is `unknown`, since only the function knows its JSON. |

<a name="environment-variables"></a>
## Environment variables

Vite exposes the variables in your `.env` file that start with `VITE_` to your frontend on `import.meta.env`. Wayfinder declares each of them in `vite-env.d.ts`, so your editor completes their names and TypeScript knows they're strings:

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

Wayfinder reads the names from both your `.env.example` and `.env` files, in your application's [base path](configuration.md#the-base-path). It only ever writes names, never values, so your secrets stay out of your frontend. Since it doesn't read the variables set on your machine, everyone on your team generates the same file, and a build machine without a `.env` file still has every variable your `.env.example` lists.

<a name="leaving-things-out"></a>
## Leaving things out

Some handlers aren't meant for your frontend at all, such as a webhook that only Stripe calls. To leave a handler out of the generated files, add the `#[laravel::wayfinder(ignore)]` attribute:

```rust
#[laravel::wayfinder(ignore)]
pub async fn stripe(request: Request) -> StatusCode {
    // ...
}
```

Likewise, you may leave a type out by adding `#[wayfinder(ignore)]` to it. Any type that refers to it has `unknown` in its place:

```rust
#[derive(Serialize, TypeScript)]
#[wayfinder(ignore)]
pub struct QueryLog {
    pub queries: Vec<String>,
}
```

`#[wayfinder(ignore)]` also works on a single field or enum variant. Unlike `#[serde(skip)]`, it keeps the value in your JSON and only hides it from your TypeScript, which is handy for a field your frontend has no business reading:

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
> `#[wayfinder(ignore)]` doesn't stop a value from being sent to the browser. To keep a value on the server, use `#[serde(skip)]` instead, which leaves it out of both your JSON and your TypeScript.

<a name="renaming-types"></a>
## Renaming types

Since types are grouped by top-level module, two types with the same name in the same module would clash. When they do, `wayfinder:generate` fails and tells you which two types collided. To resolve it, give one of them another name with `#[wayfinder(rename = "..")]`:

```rust
/// A post as a list shows it.
#[derive(Serialize, TypeScript)]
#[wayfinder(rename = "PostSummary")]
pub struct Post {
    pub title: String,
}
```

`rename` only changes the type's name in TypeScript. To rename a field or variant, use Serde's `rename`, since that changes your JSON too.

<a name="deploying"></a>
## Deploying

Your frontend imports the generated files, so they need to exist before `npm run build` runs. If you don't commit them, generate them with your release binary as part of your build:

```shell
cargo build --release
./target/release/example-app wayfinder:generate
npm run build
```

Since generating never connects to your database or other services, this works on any build machine, including [Laravel Cloud](deployment.md#deploying-to-laravel-cloud)'s. If you commit the files instead, run `wayfinder:generate --check` in CI, so a stale file fails your build rather than your deploy.

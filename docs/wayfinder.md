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

Your frontend and your backend share a lot of knowledge. A page that links to a post needs to know the post's URL, and a component that shows a post needs to know which fields it has. Usually, that knowledge gets copied by hand into your TypeScript, and nothing tells you when a copy falls out of date. If you rename a route or remove a column, you find out when a user does.

Wayfinder generates that TypeScript for you. Laravel reads your routes, models, enums, form input, and broadcast events, and writes a function for each of your handlers and a type for each piece of data your frontend sends or receives. Wayfinder is the Laravel Rust version of [Laravel Wayfinder](https://github.com/laravel/wayfinder).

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

If you later change the route's URI, the link follows. If you change the post's route key or remove its `title` column, TypeScript shows you every component that needs updating.

> [!NOTE]
> The examples in this guide import from `@/wayfinder`, which assumes your Vite configuration maps `@` to `resources/js`, as new Laravel applications do. Otherwise, import from a relative path, such as `../wayfinder/models`.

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

Everything in a directory under `src` shares one file. For example, `Post` in `src/models/post.rs` and `Customer` in `src/models/customer.rs` are both imported from `@/wayfinder/models`. Types you define in a handler's file, such as a page's props, are written next to that handler's functions.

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

Each file's default export holds all of its functions, so you may also write `posts.show(post)`. When a handler's name is reserved in JavaScript, such as `delete`, its function is named `deleteMethod` instead.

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

Passing a post's `id` here is a type error, since the route expects a slug. A route that names another field, such as `/posts/{post:id}`, takes that field instead.

When a handler reads its parameters with `Params`, each parameter has the type of its field. Optional parameters, such as `{year?}` in `/archive/{year?}`, are optional in TypeScript too.

<a name="query-strings"></a>
### Query strings

Every function accepts an options object as its last argument. Use `query` to set the URL's query string, or `mergeQuery` to merge values into the current page's query string:

```ts
index({ query: { page: 2 } }); // "/posts?page=2"
index({ mergeQuery: { page: 3 } }); // Keeps the current page's other parameters...
```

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

<a name="forms"></a>
### Forms

HTML forms can only send `GET` and `POST` requests. When you're building a plain `<form>`, the `form` function returns its `action` and `method` attributes, and sends any other method in the `_method` field that Laravel reads:

```tsx
import { update } from "@/wayfinder/http/handlers/posts";

<form {...update.form(post)}>
    {/* action="/posts/hello-world?_method=PUT" method="post" */}
</form>
```

When a route accepts several methods, `form` uses the first one. You may choose another by name, such as `update.form.patch(post)`.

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

When two of the routes share a URI and only differ by method, their keys begin with the methods, such as `"post /posts"`.

<a name="which-handlers-are-included"></a>
### Which handlers are included

Laravel writes a function for each handler that your application's route files register. It leaves out:

- Routes that Laravel and your packages register for themselves.
- Routes that use a closure instead of a handler.
- Routes without a handler, such as redirects and views.
- Handlers you've marked with `#[laravel::wayfinder(ignore)]`, as described in [Leaving things out](#leaving-things-out).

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

Your documentation comments are included, so your editor shows them in your frontend too. Fields that hold secrets, such as passwords, must already be hidden from your model's JSON, so they never appear here either.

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

Your [form input](validation.md) gets a type with the same name, and the fields your frontend sends. Fields that may be left out, such as optional ones and those with a default, are optional. For example, this input sits in `src/http/handlers/posts.rs`, next to the handler that receives it:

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

So your frontend imports `NewPost` from the same file as `store`, and may pass it to Inertia's `useForm`:

```ts
import { useForm } from "@inertiajs/react";
import { store, type NewPost } from "@/wayfinder/http/handlers/posts";

const form = useForm<NewPost>({ title: "", tags: [] });

form.submit(store());
```

<a name="page-props-and-other-data"></a>
## Page props and other data

Your frontend often receives data that isn't a model, such as the props of an Inertia page. Props built with `props!` aren't typed, since Laravel can't know their shape until the page renders. Instead, [pass a struct](inertia.md#props) to `inertia::render`, and add `Wayfinder` next to `Serialize`:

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

We suggest naming each props struct after its handler, such as `IndexProps` or `ShowProps`, and keeping it next to the handler. When several handlers render the same page, such as `create` and `edit` sharing a form, name it after the page instead, such as `PostFormProps`. The same works for any other data your frontend receives: add `Wayfinder` next to `Serialize`, and the type is written next to where you define it.

When a field holds something Laravel can't describe, its type is `unknown`, with a comment naming the field's Rust type, so your generated files always compile. You may also describe a type yourself by implementing the `TypeScript` trait, which returns its TypeScript type:

```rust
use laravel::wayfinder::{TypeScript, Types};

pub struct Cents(u64);

impl TypeScript for Cents {
    fn typescript(_: &mut Types) -> String {
        "number".to_owned()
    }
}
```

<a name="shared-data"></a>
### Shared data

Data that you [share with every page](inertia.md#shared-data), such as the logged-in user, may be typed too. Return a struct from your `HandleInertiaRequests` middleware's `share` method, and mark it with `#[wayfinder(shared)]`:

```rust
use laravel::inertia;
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
    async fn share(&self, request: &Request) -> laravel::Result<impl inertia::Shared> {
        Ok(SharedProps {
            name: laravel::config().app.name.clone(),
            user: request.user().await?,
        })
    }
}
```

Laravel writes `SharedProps` like any other type, and also writes `inertia.d.ts`, which tells Inertia that every page receives it. So `usePage` is typed in every component without importing anything:

```tsx
import { usePage } from "@inertiajs/react";

const { user } = usePage().props;
```

Only one struct may be shared with every page, so `wayfinder:generate` fails if you mark more than one. Marking a struct works without the `wayfinder` feature too, so you may return it from `share` either way.

<a name="broadcasting"></a>
## Broadcasting

When your application [broadcasts events](broadcasting.md), Laravel writes a function for each of your channels and a type for each event's payload, so listening with Echo is typed from end to end.

Each channel's function is named after its authorization callback, just like route functions are named after handlers. So the `post` callback in `src/routes/channels.rs` becomes `post`, imported from `@/wayfinder/routes/channels`. Its parameters are typed the same way a route's are, so a model parameter accepts the model or its route key:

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

Each event that lists its channels in `#[event(broadcast(..))]` has a type for its payload, written next to your other types, such as `@/wayfinder/events`. The type follows the same rules as the payload itself, so it has the event's `pub` fields, renamed with `#[event(rename = "..")]` and without those marked `#[event(skip)]`.

Laravel also writes `echo.d.ts`, which tells Echo the payload of each event by the name you listen for, so `useEcho` types your callback's `event` without a type parameter. An event with a dot in its name, such as `order.shipped`, is listed with its leading dot, `.order.shipped`, just as you listen for it.

Channels registered with closures are left out, as are events that [build their own payload](broadcasting.md#custom-broadcasts), since Laravel can't know their shape. Two events that broadcast under the same name can't be told apart, so `wayfinder:generate` fails and names both of them.

<a name="environment-variables"></a>
## Environment variables

Vite gives your frontend the variables in your `.env` file that begin with `VITE_`, on `import.meta.env`. Laravel declares each of them in `vite-env.d.ts`, so your editor completes their names:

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

Laravel reads the names from your `.env.example` and `.env` files, in your application's [base path](configuration.md#the-base-path). It only writes the names, never the values. Since it ignores the variables set on your machine, everyone on your team generates the same file, and a build server without a `.env` file still has every variable your `.env.example` lists.

<a name="matching-your-json"></a>
## Matching your JSON

The types always match the JSON your application sends and receives, so when you rename or skip a field for JSON, the TypeScript changes with it:

| Attribute | In TypeScript |
| --- | --- |
| `#[serde(rename = "..")]`, `#[serde(rename_all = "..")]` | The field or value has its new name. |
| `#[serde(skip)]` | The field or value is left out. |
| `#[serde(skip_serializing)]` | Left out of data your application sends, such as models. |
| `#[serde(skip_deserializing)]` | Left out of form input. |
| `#[serde(skip_serializing_if = "..")]` | The field is optional, since it may be missing. |
| `#[serde(default)]` | In form input, the field is optional. |
| `#[serde(flatten)]` | The inner value's fields are merged into the outer one. |
| `#[serde(tag = "..")]`, `#[serde(untagged)]` | The enum has the shape its JSON has, such as `{ type: "linked"; href: string }`. |
| `#[serde(with = "..")]` | The field is `unknown`, since only your function knows its JSON. |

<a name="leaving-things-out"></a>
## Leaving things out

Some handlers aren't meant for your frontend, such as a webhook that only Stripe calls. To leave a handler out, add `#[laravel::wayfinder(ignore)]` to it:

```rust
#[laravel::wayfinder(ignore)]
pub async fn stripe(request: Request) -> StatusCode {
    // ...
}
```

You may leave out a model, an enum, or any other type the same way, with `#[wayfinder(ignore)]`. Types that refer to it have `unknown` in its place:

```rust
#[derive(Serialize, Wayfinder)]
#[wayfinder(ignore)]
pub struct QueryLog {
    pub queries: Vec<String>,
}
```

`#[wayfinder(ignore)]` also works on a single field or enum value. Unlike `#[serde(skip)]`, the value stays in your JSON. It's only hidden from your TypeScript:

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

Generating doesn't connect to your database or any other service, so this works on any build server, including [Laravel Cloud](deployment.md#deploying-to-laravel-cloud)'s. If you commit the files instead, run `wayfinder:generate --check` in your CI, so a stale file fails your build rather than your deploy.

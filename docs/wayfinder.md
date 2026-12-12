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

With [Laravel Wayfinder](https://github.com/laravel/wayfinder), you can link to a handler from TypeScript without copying its URL into your frontend. Laravel generates the link function from your route and reads the types of its parameters from the handler.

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
> The examples in this guide import from `@/wayfinder`, which assumes your Vite configuration maps `@` to `resources/js`, as new Laravel applications do. Otherwise, import from a relative path, such as `../wayfinder/models`.

<a name="installation"></a>
## Installation

Wayfinder is built into Laravel via the `wayfinder` Cargo feature. Enable it in your `Cargo.toml`:

```toml
laravel-rust = { version = "1", features = ["database-postgres", "wayfinder"] }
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

For a single parameter, `Params<u64>` takes a number and `Params<String>` takes a string. If you use `Params` with a struct, derive `Wayfinder` alongside `Deserialize` so Laravel can read the type of each field. For a tuple or another type Laravel can't describe, you may pass a string or number for each parameter. Optional parameters, such as `{year?}` in `/archive/{year?}`, are optional in TypeScript too.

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

You may also call `index()` because `page` has a default and `status` is optional. If a query field is required, you must pass it in `query` or use `mergeQuery` to keep its value from an existing URL. TypeScript can't check which fields that URL contains.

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

To build the form in an Inertia component, use `Input<typeof store>`. Wayfinder gets the input type from the handler's `Valid<NewPost>` or `ValidRequest<NewPost>` argument, so the form follows the handler even if you rename or move `NewPost`:

```ts
import { useForm } from "@inertiajs/react";
import type { Input } from "@/wayfinder";
import { store } from "@/wayfinder/http/handlers/posts";

const form = useForm<Input<typeof store>>({ title: "", tags: [] });

form.submit(store());
```

Wayfinder includes fields that [validation](validation.md) reads even when your struct doesn't store them. For example, `#[validate(required, confirmed)]` on `email` makes both `email` and `email_confirmation` required. Laravel checks that the email addresses match when you submit the form.

A `required` rule on an `Option<String>` field makes it a `string` in the form. You may still omit a `Sometimes` field. Laravel evaluates conditional rules such as `required_if` when it receives the request.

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

If you [paginate](pagination.md) your posts, a `posts: Paginator<Post>` field gives you `posts.data` as `Post[]`, along with the page numbers, links, and total. `SimplePaginator` and `CursorPaginator` also keep the item type and include only the fields each paginator sends.

When Laravel can't describe a field's type, Wayfinder writes `unknown`. If your type implements `Serialize` by hand, you may describe the value it writes. For example, a price that serializes as a whole number of cents uses `Type::Integer`:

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

Mark only one struct with `#[wayfinder(shared)]`. The attribute tells Wayfinder which type to generate. Your middleware still decides what to send.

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

An HTTP route can use a slug like `café`, but a channel parameter can only contain ASCII letters, digits, or `_`, `-`, `=`, `@`, `,`, and `;`. A dot separates channel segments. The helper throws if a parameter breaks these rules or the channel name exceeds 200 bytes including its prefix. If your slugs may contain other characters, use `posts.{id}` and `Params<u64>` in your channel callback, pass `post.id` to the helper, and broadcast on the same ID.

Each event that lists its channels in `#[event(broadcast(..))]` has a type for its payload, written next to your other types, such as `@/wayfinder/events`. The type follows the same rules as the payload itself, so it has the event's `pub` fields, renamed with `#[event(rename = "..")]` and without those marked `#[event(skip)]`.

Laravel also writes `echo.d.ts`, which gives Echo the payload type for each event name. If the name contains a dot, such as `order.shipped`, listen for `.order.shipped` so Echo uses the exact name.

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

Wayfinder reads Serde attributes to find out which fields your application sends or accepts and what it calls them:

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
| `#[serde(with = "..")]` | The field is `unknown`, since your function determines its JSON. |

<a name="leaving-things-out"></a>
## Leaving things out

Some handlers aren't meant for your frontend, such as a webhook that only Stripe calls. To leave a handler out, add `#[laravel::wayfinder(ignore)]` to it:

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

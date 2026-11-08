# Database: models

- [Introduction](#introduction)
- [Declaring models](#declaring-models)
    - [Table and column names](#table-and-column-names)
    - [Primary keys](#primary-keys)
    - [Timestamps](#timestamps)
- [Retrieving models](#retrieving-models)
    - [Filtering with typed columns](#filtering-with-typed-columns)
    - [Ordering results](#ordering-results)
    - [Scopes](#scopes)
    - [Chunking and streaming](#chunking-and-streaming)
- [Creating models](#creating-models)
    - [Fill structs](#fill-structs)
    - [Required columns](#required-columns)
    - [Creating related models together](#creating-related-models-together)
    - [Building a create in steps](#building-a-create-in-steps)
    - [Finding or creating models](#finding-or-creating-models)
    - [Upserts](#upserts)
- [Updating models](#updating-models)
    - [Updating only the fields a request sends](#updating-only-the-fields-a-request-sends)
    - [Incrementing a column](#incrementing-a-column)
    - [Building an update in steps](#building-an-update-in-steps)
    - [Reloading from the database](#reloading-from-the-database)
- [Deleting models](#deleting-models)
- [Route model binding](#route-model-binding)
    - [Nested models](#nested-models)
- [Hooks](#hooks)
- [Events](#events)
    - [Muting events](#muting-events)
    - [Which writes run hooks and events](#which-writes-run-hooks-and-events)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Nearly every page of an application reads or writes rows, such as the users who sign up and the posts they write. A model is a Rust struct marked `#[model]` that stands for one table. Each field is a column, and each value of the struct is one row. You read models with the same [query builder](queries.md) you use for any table, and you write them with `create!` and `update!`, which check your column names and types when your application compiles.

Before you start, [configure a database connection](database.md#configuration) and create the model's table with a [migration](migrations.md). Models usually live in `src/models`, one file per model, next to the `User` model that the skeleton gives you. Here's a `Post` model, which the examples on this page use:

```rust
// src/models/post.rs
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

#[model]
#[derive(Clone, Debug, Serialize)]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    #[default]
    pub votes: i64,
    #[default]
    pub views: i64,
    pub published_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
}
```

`#[default]` marks a column that has a default in the database, such as `votes` and `views`. A create may leave those columns out, and the created post holds the database's value. The `user` field isn't a column. It's a [relationship](model-relationships.md#belongs-to) to the user who wrote the post.

A handler queries the model, then uses the rows it gets back:

```rust
use laravel::inertia::{self, props};

use crate::models::Post;

pub async fn index() -> laravel::Result<inertia::Response> {
    let posts = Post::query()
        .filter(Post::votes.gt(100) & !Post::published_at.is_null())
        .order_by(Post::published_at.desc())
        .get()
        .await?;

    inertia::render("Posts/Index", props! { posts })
}
```

`Post::votes` and `Post::published_at` are [typed columns](#filtering-with-typed-columns). Comparing `Post::votes` with a string doesn't compile, so a typo or a type mismatch fails the build instead of the query.

<a name="declaring-models"></a>
## Declaring models

`#[model]` goes on a struct with named fields. A field's type decides how its column is read and written. Besides the usual integers, floats, `bool`, and `String`, a field may be a `Json<T>`, a `#[derive(db::Enum)]` enum, a `PasswordHash`, a `RememberToken`, a `Decimal`, a `Uuid` or `Ulid`, or one of the `laravel::time` types, the same types that [`db::FromRow`](database.md) reads. Wrap a field in `Option` when its column is nullable.

A model that derives `Serialize` includes every column when you send it to a page or return it as JSON. Mark the columns that must stay on the server `#[serde(skip)]`, as the skeleton's `User` does for its password and remember token. A `PasswordHash` and a `RememberToken` don't implement `Serialize`, so the model doesn't compile until you skip them.

<a name="table-and-column-names"></a>
### Table and column names

Laravel names the table and the columns for you. Most models need none of these overrides:

| Convention | Rule | Override |
| --- | --- | --- |
| Table | The struct's name in snake case, made plural: `BlogPost` is `blog_posts`, and `Category` is `categories` | `#[model(table = "people")]` |
| Key | The `id` field | `#[key]` on another field |
| Column | The field's name | `#[column("is_admin")]` on the field |
| Connection | The default connection | `#[model(connection = "directory")]` |
| Route key | The key | `#[model(route_key = "slug")]` |

```rust
use laravel::model::model;
use laravel::str::Uuid;

#[model(table = "people", connection = "directory", route_key = "slug")]
#[derive(Clone, Debug)]
pub struct Person {
    #[key]
    pub uuid: Uuid,
    pub slug: String,
    #[column("is_admin")]
    pub admin: bool,
}
```

`#[model]` adds functions and methods to the struct, such as `query`, `find`, `create`, `update`, and `delete`, so a field can't take one of their names. To keep a column named `query`, give the field another name and add `#[column("query")]`.

<a name="primary-keys"></a>
### Primary keys

The key field's type decides where a new row's key comes from. Most tables use an `i64` key that the database assigns:

| Key type | New keys |
| --- | --- |
| `i64`, `i32`, and the other integer types | The database assigns them, such as with the auto-incrementing column that `table.id()` creates |
| `Uuid` | `create` generates a version 7 UUID, which sorts by creation time |
| `Ulid` | `create` generates a ULID |
| `String` | The create must set the key |

<a name="timestamps"></a>
### Timestamps

When a model has `created_at` and `updated_at` fields, `create` sets both, and every update sets `updated_at`, so you don't need to set them yourself. The fields may be `Timestamp` or `Option<Timestamp>`, to match the columns that [`table.timestamps()`](schema.md#column-types) creates. A create or an update that does set a timestamp keeps your value, which lets an import keep the original times.

A model query's `update`, `increment`, and `decrement` set `updated_at` too. Its `insert` sets no timestamps, and neither does a [`db::table`](queries.md) query, so set them yourself there.

<a name="retrieving-models"></a>
## Retrieving models

Once you've declared a model and created its table, you may retrieve its rows. The model's associated functions cover the common lookups:

```rust
use crate::models::Post;

let posts = Post::all().await?;
let post: Option<Post> = Post::find(1).await?;
let post: Post = Post::find_or_fail(1).await?;
let ids = vec![1, 2, 3];

let posts: Vec<Post> = Post::find_many(&ids).await?;
let post: Option<Post> = Post::first_where(Post::title.eq("Hello")).await?;
```

`find` and its relatives look up rows by the model's key, whatever the key column is named. They accept owned keys or references, such as `Order::find(&order_id)` for a string key. `find_many` and `destroy` also accept borrowed arrays, slices, and vectors. When no row has the key, `find_or_fail` fails with a `ModelNotFound` error. A handler that returns the error with `?` responds with a 404, so you don't need to check for `None` yourself.

For anything else, start with `Post::query()`. It's the [query builder](queries.md) on the model's table, so every clause from that guide works, and these methods return models:

| Method | Returns |
| --- | --- |
| `get()` | `Vec<Post>` |
| `first()` | `Option<Post>` |
| `find(key)` | `Option<Post>` |
| `find_or_fail(key)` | `Post`, or a `ModelNotFound` error |
| `find_many(keys)` | `Vec<Post>` |
| `sole()` | `Post`, or an error unless exactly one row matches |
| `paginate(per_page)`, `simple_paginate(per_page)`, `cursor_paginate(per_page)` | A page of posts. See [Pagination](pagination.md) |

`count`, `exists`, and the other aggregates work as they do on any query. On a model query, `pluck` and `value` take a typed column and return values of its type, so `pluck(Post::title)` returns a `Vec<String>`:

```rust
let published = Post::query().filter(!Post::published_at.is_null()).count().await?;

let titles = Post::query().order_by(Post::title).pluck(Post::title).await?;
let title = Post::query().filter(Post::id.eq(1)).value(Post::title).await?;
```

When you already have the models and need their keys, such as to filter another query by them, call `keys` on the list. It returns the keys in the list's order, as the key's type:

```rust
let users = User::query().order_by(User::name).limit(10).get().await?;

let posts = Post::query().filter(Post::user_id.is_in(users.keys())).get().await?;
```

A model query always selects every column, because the model needs them all, so it has no `select`. To read only some columns, or to map rows into another type, start with [`db::table`](queries.md#retrieving-rows) instead.

<a name="filtering-with-typed-columns"></a>
### Filtering with typed columns

`#[model]` adds a constant for each field, such as `Post::title`. A typed column works wherever the query builder takes a column name, such as `order_by`, `pluck`, and the list that `group_by` takes, as in `group_by([Post::user_id])`. Its methods build conditions:

| Method | Columns | SQL |
| --- | --- | --- |
| `eq`, `ne`, `lt`, `le`, `gt`, `ge` | Every column | `=`, `<>`, `<`, `<=`, `>`, `>=` |
| `is_in(values)` | Every column | `in (...)`. An empty list matches no rows |
| `between(low, high)` | Every column | `between ... and ...` |
| `is_null()` | `Option<T>` columns | `is null` |
| `like(pattern)` | `String` and `Option<String>` columns | `like`, where `%` and `_` are wildcards |
| `starts_with`, `ends_with`, `contains` | `String` and `Option<String>` columns | `like`, where `%` and `_` in the text match only themselves |
| `asc()`, `desc()` | Every column | An ordering |

A column compares with a value of its type, a reference to one, or another column of the same type. A `String` column also takes a `&str`, and an `Option<T>` column also takes a `T`. Combine conditions with `&`, `|`, and `!`:

```rust
let posts = Post::query()
    .filter(Post::title.starts_with("Laravel") & Post::votes.ge(10))
    .filter(!Post::published_at.is_null())
    .filter(Post::updated_at.gt(Post::created_at))
    .order_by(Post::votes.desc())
    .get()
    .await?;
```

For SQL that typed columns don't cover, mix in an untyped condition with `db::raw!`:

```rust
use laravel::db;

let posts = Post::query()
    .filter(Post::votes.gt(100) & db::raw!("extract(dow from created_at) = 1"))
    .get()
    .await?;
```

<a name="ordering-results"></a>
### Ordering results

A list page usually shows its rows in a set order, such as the most popular posts first. Pass a typed column to `order_by`, with `desc()` for descending order. Each later `order_by` sorts the rows that the earlier ones leave tied:

```rust
let posts = Post::query()
    .order_by(Post::votes.desc())
    .order_by(Post::title)
    .get()
    .await?;
```

To show the newest rows first, pass a timestamp column to `latest`. `oldest` sorts the other way:

```rust
let posts = Post::query().latest(Post::created_at).limit(10).get().await?;
```

Some orders don't follow a column's values. A support team works through urgent tickets first, then high ones, but the text `"urgent"` doesn't sort before `"high"`. Here's a ticket whose priority is stored as text:

```rust
// src/models/ticket.rs
use laravel::db;
use laravel::model::model;
use laravel::time::Timestamp;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, db::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Medium,
    High,
    Urgent,
}

#[model]
#[derive(Clone, Debug, Serialize)]
pub struct Ticket {
    pub id: i64,
    pub priority: Priority,
    pub created_at: Timestamp,
}
```

`in_order_of` sorts the rows by where each row's value appears in a list you give. Rows whose value isn't in the list come last:

```rust
use crate::models::{Priority, Ticket};

let tickets = Ticket::query()
    .in_order_of(Ticket::priority, [Priority::Urgent, Priority::High])
    .order_by(Ticket::created_at)
    .get()
    .await?;
```

Urgent tickets come first, then high ones, then low and medium tickets together, each group oldest first. The list takes values of the column's type, as comparisons do, so `[Priority::Urgent]` works and `["urgent"]` doesn't compile.

<a name="scopes"></a>
### Scopes

You'll often filter by the same condition in many places, such as posts that are popular or published. A scope gives that condition a name. Write it as an associated function on the model that returns a `db::Condition`, and use it in `filter` like any other condition:

```rust
use laravel::db::Condition;

impl Post {
    pub fn popular() -> Condition {
        Post::votes.gt(100)
    }

    pub fn is_published() -> Condition {
        !Post::published_at.is_null()
    }
}

let posts = Post::query().filter(Post::popular() & Post::is_published()).get().await?;
```

A scope can't share a column's name, because `#[model]` already uses it for the typed column. Name the scope for the `published_at` column `is_published`, as above.

A scope may take arguments, such as the user whose posts you want:

```rust
impl Post {
    pub fn by(user: &User) -> Condition {
        Post::user_id.eq(user.id)
    }
}
```

A scope that orders or limits the query takes the query and returns it:

```rust
use laravel::db::Builder;

impl Post {
    pub fn trending(query: Builder<Post>) -> Builder<Post> {
        query.filter(Post::votes.gt(10)).order_by(Post::votes.desc()).limit(10)
    }
}

let posts = Post::trending(Post::query()).get().await?;
```

<a name="chunking-and-streaming"></a>
### Chunking and streaming

A command that cleans up old posts or backfills a column may need to work through tens of thousands of rows, more than you want to hold in memory at once. Stream them in pages instead. `chunk_by_id` reads the models in pages ordered by their key, so it stays correct while the loop changes or deletes the rows it reads:

```rust
use laravel::stream::TryStreamExt;

let mut pages = Post::query().filter(Post::votes.eq(0)).chunk_by_id(100);

while let Some(posts) = pages.try_next().await? {
    for post in posts {
        post.delete().await?;
    }
}
```

`lazy_by_id` streams the same pages one model at a time, and `chunk` pages by the query's own order. These three load the query's [relationships](model-relationships.md#eager-loading) into each page. `cursor` reads one row at a time with a single query, so it can't load relationships.

<a name="creating-models"></a>
## Creating models

`create!` inserts a row and returns the model as the database stored it, with its key, its [timestamps](#timestamps), and its database defaults. This handler creates a post for the logged-in user:

```rust
use laravel::auth::Authenticated;
use laravel::model::create;

use crate::models::{Post, User};

pub async fn store(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    let post = create!(Post { title: "My first post", user: &user }).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

Each field sets the column of the same name, and the columns you leave out get NULL or their database default. A field name alone, such as `title`, takes the variable of that name, as in a Rust struct literal. A [`#[belongs_to]` relationship](model-relationships.md#belongs-to) takes the related model, so `user: &user` sets `user_id` to the user's key.

A field takes a value of its column's type or a reference to one, which it clones. It also takes the values you usually have on hand: a `&str` for a `String` column, a `T` for an `Option<T>` column, `laravel::now()` for a `Timestamp` column, and a plain-text password, such as a form's [`Password`](hashing.md#password-length), for a `PasswordHash` column. The create hashes the password with [`hash::make`](hashing.md) and never stores the plain text. When a value doesn't fit its column, the compiler error lists the types the column takes.

<a name="fill-structs"></a>
### Fill structs

Most creates take their values from a form, and a request can send fields that your form never showed. If a create wrote every field the request sent, a user could add `is_admin=1` and make themselves an administrator. A fill struct lists the columns a request may write. Declare it with `#[laravel::form(fills = Post)]`, which names the model and derives `Deserialize`, [`Validate`](validation.md), and `Fill`. Each field fills the column of the same name. Put `..input` at the end of `create!` to fill the columns from it:

```rust
use laravel::auth::Authenticated;
use laravel::model::create;
use laravel::validation::Valid;

use crate::models::{Post, User};

#[laravel::form(fills = Post)]
#[validate(authenticated)]
pub struct NewPost {
    #[validate(required, max_length = 255)]
    pub title: String,
    #[validate(required)]
    pub body: String,
}

pub async fn store(Authenticated(user): Authenticated<User>, Valid(input): Valid<NewPost>) -> laravel::Result<Redirect> {
    let post = create!(Post { user: &user, ..input }).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

A request can't set a column that the fill struct leaves out, such as `user_id` here, so give each form its own fill struct with only the fields that form should write. The fields before `..input` replace its values, as in Rust's struct update syntax.

Two field attributes change which column a field fills:

- `#[fill(column = "nickname")]` fills a column with another name.
- `#[fill(skip)]` fills no column, for a form field such as `tag_ids` that you handle yourself.

To keep using `input` after the create, fill from a reference with `..&input`, which fills the columns with clones of the fields. Then you can still read a `#[fill(skip)]` field afterward. This example attaches tags through a [`#[belongs_to_many]` relationship](model-relationships.md#belongs-to-many), a `pub tags: BelongsToMany<Tag>` field on `Post`:

```rust
use crate::models::Tag;

#[laravel::form(fills = Post)]
#[validate(authenticated)]
pub struct NewPost {
    #[validate(required, max_length = 255)]
    pub title: String,
    #[fill(skip)]
    #[serde(default)]
    #[validate(max_items = 10, each(exists(Tag::id)))]
    pub tag_ids: Vec<i64>,
}

pub async fn store(Authenticated(user): Authenticated<User>, Valid(input): Valid<NewPost>) -> laravel::Result<Redirect> {
    let post = create!(Post { user: &user, ..&input }).await?;

    post.tags().attach(&input.tag_ids).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

`update!(post { ..&input })` and the builders' `fill(&input)` take a reference the same way.

A `Sometimes` field fills its column only when the request sends the field, for an API or a form that sends only what changed. [Updating only the fields a request sends](#updating-only-the-fields-a-request-sends) shows how.

<a name="required-columns"></a>
### Required columns

A column is required unless it's an `Option`, it has `#[default]`, it's a key that the database or `create` generates, or it's a timestamp. When `create!` leaves out a required column, your application doesn't compile, and the error names what's missing:

```text
error[E0080]: evaluation panicked: can't create a `Post` without `user` (or `user_id`) and `title`
```

`create!` can't see a value that a fill struct, a [`creating` hook](#hooks), or a relationship such as `user.posts()` sets. In those cases, it checks the required columns when you await the create, and the create fails before it inserts the row. To skip the compile-time check yourself, end the fields with a bare `..`, as the [`first_or_create`](#finding-or-creating-models) example does.

<a name="creating-related-models-together"></a>
### Creating related models together

A field set to a related model's struct literal creates that model too. `create!` creates a `#[belongs_to]` parent before the row, and `#[has_one]`, `#[has_many]`, and `#[belongs_to_many]` models after it:

```rust
use laravel::model::create;

use crate::models::{Post, User};

let post = create!(Post {
    title: "Hello",
    user: User { name: "Abigail", email: "abigail@laravel.com", password: "secret" },
})
.await?;
```

To create several rows of one model, list them. The list returns a `Vec` of the models, in order:

```rust
let posts = create!([Post { title: "One", user: &user }, Post { title: "Two", user: &user }]).await?;
```

Both forms insert every row in one transaction, so an error rolls back all of them. The created models hold the related models they wrote, so `post.user` above reads Abigail without a query.

<a name="building-a-create-in-steps"></a>
### Building a create in steps

When your code decides which columns to set, build the create in steps. `Post::create()` returns a builder with a setter for each column and each relationship, and `.fill(input)` is the builder's `..input`. Awaiting the builder inserts the row. This version of the `store` handler from [Fill structs](#fill-structs) publishes the post right away when the user has verified their email:

```rust
use laravel::auth::Authenticated;
use laravel::validation::Valid;

use crate::models::{Post, User};

pub async fn store(Authenticated(user): Authenticated<User>, Valid(input): Valid<NewPost>) -> laravel::Result<Redirect> {
    let mut create = Post::create().user(&user).fill(input);

    if user.email_verified_at.is_some() {
        create = create.published_at(laravel::now());
    }

    let post = create.await?;

    Ok(Redirect::route(posts::show, &post))
}
```

<a name="finding-or-creating-models"></a>
### Finding or creating models

Sometimes you want a row that may already exist, such as the user with an email address. `first_or_create` returns the first row that meets a condition, or creates one when no row does. Here, `email`, `name`, and `password` are `&str` values from a sign-up form:

```rust
use laravel::model::create;

use crate::models::User;

let user = User::first_or_create(User::email.eq(email), create!(User { name, password, .. })).await?;
```

The second argument is a create, as above, or a fill struct. A new row also takes the values of the condition's `eq` comparisons joined with `&`, so the create doesn't repeat `email`, and the bare `..` tells `create!` that the condition sets it. Other parts of the condition, such as `gt` or `|`, only find the row.

`update_or_create` takes the same arguments. When it finds the row, it updates the row with the values instead of returning it unchanged.

Add a unique index on the condition's columns, such as `email`. Two requests may both look for the row before either inserts it. With the index, the second insert fails, and the second call uses the row the other request inserted. Without the index, you get two rows.

<a name="upserts"></a>
### Upserts

When you import a batch of rows, such as users from another system, some of them may already exist. `upsert` inserts many rows in one statement, and updates the rows that already exist. Pass the rows, the columns that identify an existing row, and the columns to update. Pass columns of one type as an array, or columns of several types as a tuple, such as `(User::name, User::email_verified_at)`:

```rust
use laravel::model::create;

use crate::models::User;

let rows = [
    create!(User { email: "taylor@laravel.com", name: "Taylor", password: "secret" }),
    create!(User { email: "abigail@laravel.com", name: "Abigail", password: "secret" }),
];

let affected = User::upsert(rows, [User::email], [User::name]).await?;
```

`upsert` inserts a user with a new email and sets both timestamps. For a user whose email exists, it updates only `name` and `updated_at` and keeps the rest of the row. The `email` column needs a unique index, as with the [query builder's `upsert`](queries.md#upserts).

`upsert` changes rows without reading them as models, so it runs no [hooks](#hooks) and dispatches no [events](#events). It can't create related models, so pass a parent that exists, such as `user: &user`.

<a name="updating-models"></a>
## Updating models

`update!` sets columns on a model you have, then writes the columns that changed, along with `updated_at`. This handler takes the post from the route, as [route model binding](#route-model-binding) describes, and fills it from a form:

```rust
use laravel::model::update;
use laravel::validation::Valid;

use crate::models::Post;

#[laravel::form(fills = Post)]
#[validate(anyone)]
pub struct EditPost {
    #[validate(required, max_length = 255)]
    pub title: String,
}

pub async fn update(mut post: Post, Valid(input): Valid<EditPost>) -> laravel::Result<Redirect> {
    update!(post { published_at: laravel::now(), ..input }).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

The fields work as they do in `create!`, and a `None` clears an `Option` column. A `#[belongs_to]` relationship takes the related model, so `update!(post { user: &other })` sets `user_id`. After the update, `post` holds the new values. When nothing changed, the update runs no query, no hook, and no event.

To update many rows without loading them, use the query builder: `Post::query().filter(..).update(db::values! { .. })`.

<a name="updating-only-the-fields-a-request-sends"></a>
### Updating only the fields a request sends

An `Option` field fills NULL when the request leaves it out. That suits an HTML form, which sends every field and turns an empty text input into `null`. A JSON `PATCH` request, or an Inertia form that sends only the changed fields, leaves the other fields out, so an `Option` field would clear their columns.

Declare those fields as `Sometimes<T>`. A field the request leaves out is `Sometimes::Missing`, and `..input` skips it, so the column keeps its value. A field the request sends is `Sometimes::Present`. For a `Sometimes<Option<T>>` field, a `null` is `Present(None)`, which clears the column. This profile form assumes you've added a nullable `bio` column to `users` and a `pub bio: Option<String>` field to `User`:

```rust
use laravel::auth::Authenticated;
use laravel::model::update;
use laravel::validation::{Sometimes, Valid};

use crate::models::User;

#[laravel::form(fills = User)]
#[validate(authenticated)]
pub struct EditProfile {
    #[validate(required, max_length = 255)]
    pub name: Sometimes<String>,
    #[validate(max_length = 1000)]
    pub bio: Sometimes<Option<String>>,
}

pub async fn update(Authenticated(mut user): Authenticated<User>, Valid(input): Valid<EditProfile>) -> laravel::Result<Redirect> {
    update!(user { ..input }).await?;

    Ok(Redirect::back())
}
```

A request with `{"name": "Taylor"}` changes the name and keeps the bio. A request with `{"bio": null}` clears the bio and keeps the name.

Validation skips a `Sometimes` field that the request leaves out, so `required` on `name` means "not empty, if sent". [Fields a request may leave out](validation.md#fields-a-request-may-leave-out) covers the rules, and the helpers such as `present()` that tell you what the request sent.

A create skips a missing `Sometimes` field too, and the column gets its database default. Declare the fields that a create needs without `Sometimes`, so validation requires them.

<a name="incrementing-a-column"></a>
### Incrementing a column

A counter such as a post's views goes up on every visit, and two visits can arrive at the same time. `+=` and `-=` add and subtract in the database, as `views = views + 1`, so two requests that increment at once don't overwrite each other. The update then applies the same change to the model:

```rust
update!(post { views += 1 }).await?;
update!(post { votes -= 1 }).await?;
```

`+=` and `-=` work on integer, float, and `Decimal` columns. `post.increment(Post::views, 1)` and `post.decrement(..)` do the same.

<a name="building-an-update-in-steps"></a>
### Building an update in steps

As with creates, `post.update()` returns a builder with a setter for each column, along with `fill`, `increment`, and `decrement`. This version of the `update` handler from [Updating models](#updating-models) also hides a post that readers voted down:

```rust
use laravel::time::Timestamp;

let hide = post.votes < -10;
let mut update = post.update().fill(input);

if hide {
    update = update.published_at(None::<Timestamp>);
}

update.await?;
```

An `Option` column's setter takes more than one kind of `Option`, so a `None` needs its type, as in `None::<Timestamp>`.

<a name="reloading-from-the-database"></a>
### Reloading from the database

After a query update, a listener, or another request changes a row, the model you hold still has the old values. `fresh` reads the model's row again and returns it, or `None` when the row is gone. `refresh` replaces the model with its row, and loads its [loaded relationships](model-relationships.md#eager-loading) again:

```rust
let latest: Option<Post> = post.fresh().await?;

post.refresh().await?;
```

<a name="deleting-models"></a>
## Deleting models

`delete` deletes the model's row. It takes the model by value, so you can't use the deleted model again:

```rust
post.delete().await?;
```

When you have only the keys, such as the IDs of the posts a user checked in a list, `destroy` deletes the models with those keys and returns how many it deleted. It loads each one first, so each model's [hooks](#hooks) and [events](#events) run, as with `delete`:

```rust
let deleted = Post::destroy([1, 2, 3]).await?;
```

To delete many rows without loading them, use the query builder: `Post::query().filter(..).delete()`.

<a name="route-model-binding"></a>
## Route model binding

A route that shows or changes one model usually takes its key in the URL, such as `/posts/42`. Instead of looking up the post yourself, take it as a handler argument. Laravel finds it by the route parameter named after the model in snake case: `{post}` for `Post`, and `{blog_post}` for `BlogPost`. Define the route in a route file, and take the model in the handler:

```rust
// src/routes/web.rs
route.get("/posts/{post}", posts::show);
```

```rust
use laravel::inertia::{self, props};

use crate::models::Post;

pub async fn show(post: Post) -> laravel::Result<inertia::Response> {
    inertia::render("Posts/Show", props! { post })
}
```

The parameter holds the model's key, or the field that `route_key` names. A key with no row gives a 404, and so does one that doesn't parse, such as `/posts/hello` for an `i64` key.

A model is also a route parameter when you build URLs, so `url::route` and `Redirect::route` take it in place of its key:

```rust
Ok(Redirect::route(posts::show, &post)) // "/posts/42", or "/posts/hello-world" with route_key = "slug"
```

To bind two parameters of one model type, such as `/users/{user}/friends/{friend}`, take one as `user: User` and find the other with `request.model::<User>("friend").await?`.

<a name="nested-models"></a>
### Nested models

In a route such as `/users/{user}/posts/{post}`, the post binds only when it belongs to the user, through its [`#[belongs_to]` relationship](model-relationships.md#belongs-to). A request for another user's post gets a 404, the same as for a missing one:

```rust
route.get("/users/{user}/posts/{post}", posts::show);

pub async fn show(user: User, post: Post) -> laravel::Result<inertia::Response> {
    inertia::render("Posts/Show", props! { user, post })
}
```

To bind any post on a nested route, call `without_scoped_bindings` on the route, or on a group before `group`:

```rust
route.get("/users/{user}/posts/{post}", posts::show).without_scoped_bindings();
```

<a name="hooks"></a>
## Hooks

Some rules apply to every write of a model, wherever the write comes from, such as a slug that always follows the article's title, or a locked article that nobody may change. Hooks run inside a model's own writes, before the row changes. A hook may change what's written, or return an error to stop the write, and the caller gets the error. Declare the model `#[model(hooks)]` and implement `Hooks`. Every method has a default that does nothing, so implement only the ones you need:

```rust
use laravel::model::{Changes, Draft, Hooks, model};
use laravel::str::Str;

#[model(hooks)]
#[derive(Clone)]
pub struct Article {
    pub id: i64,
    pub title: String,
    pub slug: String,
    pub locked: bool,
}

impl Hooks for Article {
    async fn creating(article: &mut Draft<Self>) -> laravel::Result<()> {
        if let Some(slug) = article.get(Article::title).map(|title| title.slug()) {
            article.set(Article::slug, slug);
        }

        Ok(())
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes.has(Article::title) {
            laravel::abort_if(self.locked, 409)?;

            self.slug = self.title.slug();
        }

        Ok(())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        laravel::abort_if(self.locked, 409)
    }
}
```

| Hook | Receives | Runs |
| --- | --- | --- |
| `creating` | A `Draft` of the columns about to be inserted | Before an insert |
| `updating` | The model with its changes, and the `Changes` | Before an update. The update also writes the changes the hook makes to the model |
| `deleting` | The model | Before the delete |

The slug needs both hooks. `creating` sets it from the new row's title, and `updating` sets it again when the title changes. `creating` receives a `Draft` instead of the model, because there's no model until the row is inserted. `draft.get(column)` returns the value the insert gives a column, or `None`, and `draft.set(column, value)` changes it.

<a name="events"></a>
## Events

After each write of one model, Laravel dispatches an [event](events.md): `Created<Post>`, `Updated<Post>`, or `Deleted<Post>`, from `laravel::model`. Listen for them to react to a write without changing the code that makes it, such as to send a welcome email when a user signs up:

```rust
// src/listeners/send_welcome_email.rs
use laravel::event::{Event, listener};
use laravel::model::Created;

use crate::models::User;

#[listener]
async fn send_welcome_email(event: Event<Created<User>>) -> laravel::Result<()> {
    let user = &event.model;

    // Send the welcome email to user.email...

    Ok(())
}
```

Each event has a `model` field. `Created` holds the row as the database stored it, and `Deleted` holds the model whose row is gone. Inside a [transaction](database.md#transactions), the listener waits until the transaction around the write commits, and doesn't run after a rollback, so the email never goes out for a user who doesn't exist. A listener marked [`#[listener(at_dispatch)]`](events.md#running-listeners-in-the-transaction) runs during the write instead, so its own writes roll back with the transaction.

`Updated` also has `changes`, the columns whose values changed:

```rust
use laravel::event::{Event, listener};
use laravel::model::Updated;

#[listener]
async fn verify_new_email(event: Event<Updated<User>>) -> laravel::Result<()> {
    if event.changes.has(User::email) {
        let previous: &str = event.changes.old(User::email);

        // Tell the previous address about the change...
    }

    Ok(())
}
```

`changes.new(column)` returns the new value. Iterating `changes` gives each changed column with its `column` name and its `old` and `new` values, which suits an audit log.

To send the email from a worker instead, mark the listener [`#[listener(queued)]`](events.md#queued-listeners). The queue stores the model's key. The worker reads the row again before the listener runs. In a queued listener, `changes` has the names of the changed columns but not their values, so call `changes.has(column)` or `changes.columns()`. A queued listener can't take `Deleted`, because its row is gone. [Jobs](queues.md#models-in-jobs) may hold models the same way.

<a name="muting-events"></a>
### Muting events

To write without dispatching events, such as in a seeder that shouldn't send email, call `quietly` on a create or an update, or call `delete_quietly`:

```rust
create!(Post { title: "Hello", user: &user }).quietly().await?;
update!(post { views += 1 }).quietly().await?;
post.delete_quietly().await?;
```

`model::without_events` mutes every model event in a block of work. Hooks still run, so a slug that `creating` sets is still written:

```rust
use laravel::model::{self, create};

model::without_events(async {
    create!(User { name: "Taylor", email: "taylor@laravel.com", password: "secret" }).await?;
    create!(User { name: "Abigail", email: "abigail@laravel.com", password: "secret" }).await?;

    Ok::<_, laravel::Error>(())
})
.await?;
```

<a name="which-writes-run-hooks-and-events"></a>
### Which writes run hooks and events

Hooks and events run for writes of one model. Query writes and `upsert` change rows without reading them as models, so they run neither:

| Write | Hooks | Event |
| --- | --- | --- |
| `create!`, `create`, lists, related models, and creates through a relationship | `creating` for each row | `Created` for each row |
| `first_or_create` and `update_or_create` | `creating` when they insert, `updating` when they update | `Created` when they insert, `Updated` when they change a row |
| `update!`, `update`, `increment`, and `decrement` | `updating` | `Updated` |
| `delete` and `destroy` | `deleting` | `Deleted` for each model |
| `upsert`, and the query builder's `insert`, `update`, and `delete` | None | None |

<a name="testing"></a>
## Testing

In a test, create the rows you need with [factories](factories.md), make your request, then check the database with the [database assertions](testing.md#testing-the-database). Use [`refresh_database`](testing.md#refreshing-the-database) so each test starts from your migrations and its rows disappear when it ends:

```rust
// tests/posts.rs
use laravel::testing::prelude::*;

use app::models::{Post, User};

#[laravel::test]
async fn users_can_delete_their_posts(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let post = Post::factory().for_(Post::user, &user).create().await?;

    app.delete(&format!("/posts/{}", post.id)).acting_as(&user).await.assert_redirect();

    app.assert_model_missing(&post).await;

    Ok(())
}
```

Auto-increment keys keep counting from one test to the next, so assert the keys of the rows you created, as above, rather than fixed ones such as `1`.

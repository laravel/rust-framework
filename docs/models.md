# Database: Models

- [Introduction](#introduction)
- [Declaring models](#declaring-models)
    - [Table and column names](#table-and-column-names)
    - [Primary keys](#primary-keys)
    - [Timestamps](#timestamps)
    - [Column types of your own](#column-types-of-your-own)
    - [Values over several columns](#values-over-several-columns)
- [Retrieving models](#retrieving-models)
    - [Comparing models](#comparing-models)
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
    - [Inserting many rows](#inserting-many-rows)
    - [Replicating models](#replicating-models)
- [Updating models](#updating-models)
    - [Updating only the fields a request sends](#updating-only-the-fields-a-request-sends)
    - [Incrementing a column](#incrementing-a-column)
    - [Building an update in steps](#building-an-update-in-steps)
    - [Updating many rows](#updating-many-rows)
    - [Reloading from the database](#reloading-from-the-database)
- [Deleting models](#deleting-models)
- [Route model binding](#route-model-binding)
    - [Customizing the key](#customizing-the-key)
    - [Nested models](#nested-models)
- [Hooks](#hooks)
- [Events](#events)
    - [Muting events](#muting-events)
    - [Which writes run hooks and events](#which-writes-run-hooks-and-events)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

A model is a Rust struct annotated with `#[model]` representing a database table, where each field maps to a column and each instance represents a row. You query models with the same [query builder](queries.md) used for raw tables, and write them with `create!` and `update!`, which validate column names and types at compile time.

Before getting started, [configure a database connection](database.md#configuration) and create the model's table with a [migration](migrations.md). Models live in `src/models/`, one file per model, alongside the included `User` model:

```rust
// src/models/post.rs
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

#[model]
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

`#[default]` marks a column that has a database default (such as `votes` and `views`), allowing you to omit those fields in `create!` and receive the database-assigned value back. The `user` field is not a database column; it defines a [relationship](model-relationships.md#belongs-to) to the user who authored the post.

You can query a model directly from a route handler:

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

`Post::votes` and `Post::published_at` are [typed columns](#filtering-with-typed-columns). Because each column carries its Rust type, comparing `Post::votes` against a string fails at compile time rather than failing at runtime.

<a name="declaring-models"></a>
## Declaring models

Apply `#[model]` to a struct with named fields. Each field's Rust type determines how its column is read and written. In addition to standard primitives (`i64`, `f64`, `bool`, `String`), fields may use `Json<T>`, `PasswordHash`, `RememberToken`, [`Encrypted<T>`](encryption.md#encrypting-model-columns), `Decimal`, `Uuid`, `Ulid`, `laravel::time` types, or [custom column types](#column-types-of-your-own) such as an `Email` newtype or a `Plan` enum. Wrap nullable columns in `Option<T>`.

The `#[model]` macro derives `Clone`, `Debug`, and `Serialize` automatically, so you do not need to derive them yourself. Because every column is included when a model is serialized to JSON or an Inertia page, mark sensitive columns with `#[serde(skip)]` (as the default `User` model does for `password` and `remember_token`). Sensitive wrappers like `PasswordHash`, `RememberToken`, and `Encrypted<T>` do not implement `Serialize`, so forgetting `#[serde(skip)]` produces a compile error. Derive `Deserialize` only if you need to deserialize the model back from JSON, such as when storing it in the [cache](cache.md).

<a name="table-and-column-names"></a>
### Table and column names

Laravel infers table, primary key, and column names by convention, so most models require no overrides:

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
pub struct Person {
    #[key]
    pub uuid: Uuid,
    pub slug: String,
    #[column("is_admin")]
    pub admin: bool,
}
```

To read models from another connection for one query, call `connection` on the query. Each loaded model tracks the connection it came from, so subsequent updates, deletes, `fresh`, and `refresh` run on that connection, along with queries, creates, and eager loads of its relationships unless the related model specifies its own connection:

```rust
let mut user = User::query().connection("archive").find_or_fail(id).await?;

update!(user { name: "Taylor" }).await?;
let posts = user.posts().get().await?;
```

Because `#[model]` stores the connection metadata in a hidden field, constructing a modified copy via struct update syntax requires spreading an existing model (such as `User { name: "Taylor".into(), ..user.clone() }`), which also preserves that model's connection.

`#[model]` generates associated functions and methods such as `query`, `find`, `create`, `update`, and `delete`, so a struct field cannot reuse those names. If a table has a column named `query`, name the Rust field something else and annotate it with `#[column("query")]`.

<a name="primary-keys"></a>
### Primary keys

Laravel determines how new primary keys are generated from the key field's type. Most tables use an auto-incrementing `i64` key assigned by the database:

| Key type | New keys |
| --- | --- |
| `i64`, `i32`, and the other integer types | Assigned by the database, such as with the auto-incrementing column created by `table.id()` |
| `Uuid` | `create` generates a time-ordered version 7 UUID |
| `Ulid` | `create` generates a ULID |
| `String` | Must be provided explicitly when creating the model |

A primary key may also be a [`db::Newtype`](#column-types-of-your-own) wrapping one of these types, such as `CustomerId(i64)`, preventing you from accidentally passing a customer's ID where an order's ID is expected. New keys are generated using the same rule as the wrapped type. In addition to the standard column derives, key newtypes must implement `Eq`, `Hash`, and `Display`.

<a name="timestamps"></a>
### Timestamps

If your model defines `created_at` and `updated_at` fields (as `Timestamp` or `Option<Timestamp>` to match [`table.timestamps()`](schema.md#column-types)), Laravel populates both automatically on `create!` and refreshes `updated_at` on every update. If you explicitly pass a timestamp during a create or update, Laravel preserves your value, which is useful when importing historical records. Laravel truncates the times to the connection's [time precision](database.md#time-precision), as the database stores them, so a model equals its fresh copy.

Model query methods (`update`, `increment`, and `decrement`) also maintain `updated_at`. Bulk `insert` calls and raw [`db::table`](queries.md) queries do not set timestamps automatically, so supply them explicitly when needed.

<a name="column-types-of-your-own"></a>
### Column types of your own

Many columns carry stronger domain meaning than their underlying primitive type. An email address is stored as a string, yet a mailer shouldn't accept a customer's name where an email is expected, and a balance in cents shouldn't be mixed with a vote count. Wrapping those values in dedicated Rust types lets the compiler catch mix-ups while Laravel handles reading and writing the column automatically.

Derive one of three traits depending on how the type maps to your schema:

| Derive | For | The column holds |
| --- | --- | --- |
| `db::Newtype` | A struct with one field, such as `Email(String)` or `Cents(i64)` | The field's value, in a column of the field's type |
| `db::Enum` | An enum without fields, such as `Plan` | The variant's Serde name as text, such as `pro` |
| `db::Json` | A struct, or an enum with fields, such as `Address` | JSON |

In addition to the database derive, each custom type should derive `Clone`, `Debug`, `Serialize`, and `Deserialize` so the model can be serialized and deserialized cleanly. For example, this `Customer` model uses all three derives:

```rust
// src/models/customer.rs
use laravel::db;
use laravel::model::model;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Newtype)]
pub struct Email(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, db::Newtype)]
pub struct Cents(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, db::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Free,
    Pro,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Json)]
pub struct Address {
    pub city: String,
    pub country: String,
}

#[model]
pub struct Customer {
    pub id: i64,
    pub email: Email,
    pub balance: Cents,
    pub credit: Option<Cents>,
    pub plan: Plan,
    pub address: Address,
}
```

Define each underlying column in your migration with its matching [schema type](schema.md#column-types): `string` for `email` and `plan`, `big_integer` for `balance` and `credit`, and `json` for `address`. When serialized to JSON or passed to an Inertia page, each field uses its Serde representation: `Email` as `"taylor@laravel.com"`, `Cents` as `1500`, `Plan` as `"pro"`, and `Address` as an object.

[Typed columns](#filtering-with-typed-columns) enforce the custom type in comparisons, so `Customer::balance.ge(Cents(1000))` compiles while `Customer::balance.ge(1000)` does not. Newtypes wrapping `String` also support text comparisons such as `like`, `starts_with`, `ends_with`, and `contains`:

```rust
use crate::models::{Cents, Customer, Plan};

let customers = Customer::query()
    .filter(Customer::email.ends_with("@laravel.com") & Customer::plan.eq(Plan::Pro))
    .filter(Customer::balance.ge(Cents(1000)))
    .order_by(Customer::balance.desc())
    .get()
    .await?;
```

Custom column types also work seamlessly with `create!`, `update!`, [fill structs](#fill-structs), and [factories](factories.md). Because a bare struct literal inside `create!` creates a [related model](#creating-related-models-together), wrap embedded struct values such as `Address` in parentheses:

```rust
use laravel::model::{create, update};

use crate::models::{Address, Cents, Customer, Email, Plan};

let mut customer = create!(Customer {
    email: Email("taylor@laravel.com".into()),
    balance: Cents(0),
    plan: Plan::Free,
    address: (Address { city: "Little Rock".into(), country: "US".into() }),
})
.await?;

update!(customer { balance: Cents(1500), plan: Plan::Pro }).await?;
```

If a numeric newtype implements `Add` and `Sub`, you may also use `+=` and `-=` inside `update!` to increment or decrement the column atomically in the database:

```rust
use std::ops::Add;

impl Add for Cents {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
}

update!(customer { balance += Cents(500) }).await?;
```

Numeric newtypes also work with relationship aggregates such as [`with_sum`, `with_max`, and `with_min`](model-relationships.md#other-aggregate-functions): `sum` returns the underlying integer sum (for example, `i64`), while `max` and `min` return `Option<Cents>`.

When a custom type should validate its invariant on construction, such as requiring an `@` in `Email`, keep the inner field private and implement `TryFrom<String>`. Adding `#[serde(try_from = "String")]` runs the same validation automatically when deserializing requests:

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Newtype)]
#[serde(try_from = "String")]
pub struct Email(String);

impl TryFrom<String> for Email {
    type Error = &'static str;

    fn try_from(address: String) -> Result<Self, Self::Error> {
        if address.contains('@') {
            Ok(Self(address))
        } else {
            Err("expected an email address")
        }
    }
}
```

A fill struct field of type `Email` will now reject `"taylor"` with `"The email field is invalid."`, and `#[validate(unique(Customer::email))]` works as it does on `String`. Loading existing rows from the database bypasses `TryFrom` since the stored values have already been accepted.

<a name="values-over-several-columns"></a>
### Values over several columns

When a value spans multiple columns, such as a price with an amount and currency that you want to sum and index separately, derive `db::Embed` on a struct holding those columns and mark the model field `#[embed]`:

```rust
// src/models/order.rs
use laravel::db;
use laravel::model::model;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Embed)]
pub struct Money {
    pub amount: i64,
    pub currency: String,
}

#[model]
pub struct Order {
    pub id: i64,
    #[embed]
    pub total: Money,
    #[embed(prefix = "refunded")]
    pub refunded: Money,
}
```

By default, Laravel prefixes each embedded column with the model's field name, so `total` maps to `total_amount` and `total_currency`, and `refunded` maps to `refunded_amount` and `refunded_currency`. Pass `#[embed(prefix = "")]` to use the embedded struct's field names without a prefix. The embedded struct should derive `Clone`, `Debug`, `Serialize`, and `Deserialize` alongside `db::Embed`, and each of its fields must be a valid column type.

Passing a single `Money` value populates all of its underlying columns across `create!`, `update!`, [fill structs](#fill-structs), and query updates. As with custom JSON structs, wrap a literal in parentheses inside `create!` so it is not parsed as a nested related model:

```rust
use laravel::model::{create, update};

let usd = |amount| Money { amount, currency: "USD".into() };

let mut order = create!(Order { total: usd(1500), refunded: (Money { amount: 0, currency: "USD".into() }) }).await?;

update!(order { refunded: usd(500) }).await?;
```

`Order::total` exposes a typed column for each embedded field, so you can filter with `Order::total.amount.gt(1000)`, pluck a single column with `pluck(Order::total.currency)`, or compare the whole value with `Order::total.eq(&price)`. Updates only write the sub-columns that actually changed, and JSON serialization represents the field as a nested object (such as `"total": { "amount": 1500, "currency": "USD" }`).

<a name="retrieving-models"></a>
## Retrieving models

Once you have declared a model and migrated its table, you can fetch records using the model's associated lookup methods:

```rust
use crate::models::Post;

let posts = Post::all().await?;
let post: Option<Post> = Post::find(1).await?;
let post: Post = Post::find_or_fail(1).await?;
let posts: Vec<Post> = Post::find_many([1, 2, 3]).await?;
let post: Option<Post> = Post::first_where(Post::title.eq("Hello")).await?;
```

`find`, `find_or_fail`, and `find_many` query by the model's primary key regardless of the column's name. If no matching row exists, `find_or_fail` returns a `ModelNotFound` error, which Laravel automatically converts into a `404` response (rendering ``No query results for model `Post` with the key `1`.`` for JSON clients or a 404 error page for browsers).

For custom filters, ordering, or pagination, begin a query with `Post::query()`. It wraps the [query builder](queries.md) for the model's table, so all query clauses work alongside these model-returning terminal methods:

| Method | Returns |
| --- | --- |
| `get()` | `Vec<Post>` |
| `first()` | `Option<Post>` |
| `first_or_fail()` | `Post`, or a `ModelNotFound` error |
| `find(key)` | `Option<Post>` |
| `find_or_fail(key)` | `Post`, or a `ModelNotFound` error |
| `find_many(keys)` | `Vec<Post>` |
| `sole()` | `Post`, or an error unless exactly one row matches |
| `paginate(per_page)`, `simple_paginate(per_page)`, `cursor_paginate(per_page)` | A [paginated](pagination.md) page of posts |

`first_or_fail` behaves like `find_or_fail` for arbitrary queries: for example, `Post::query().filter(Post::slug.eq(slug)).first_or_fail()` responds with a `404` when no matching post exists (with the JSON message ``No query results for model `Post`.``).

Aggregate methods such as `count` and `exists` work as they do on `db::table`. On a model query, `pluck` and `value` accept a typed column and return its exact Rust type, so `pluck(Post::title)` returns `Vec<String>`:

```rust
let published = Post::query().filter(!Post::published_at.is_null()).count().await?;

let titles = Post::query().order_by(Post::title).pluck(Post::title).await?;
let title = Post::query().filter(Post::id.eq(1)).value(Post::title).await?;
```

When you already have a collection of models and need their primary keys, call `keys()` on the slice or `Vec` to extract them in order:

```rust
let users = User::query().order_by(User::name).limit(10).get().await?;

let posts = Post::query().filter(Post::user_id.is_in(users.keys())).get().await?;
```

Because hydrating a model requires every column, model queries always select all columns and do not expose `select` or `add_select`. To include computed values from related records, such as each post's comment count, use [`with_count` and other relationship aggregates](model-relationships.md#counting-related-rows). To select only a subset of columns into a custom struct, use [`db::table`](queries.md#retrieving-rows) instead.

<a name="comparing-models"></a>
### Comparing models

To check whether two model instances represent the same database record, such as checking whether a comment's author also wrote the post, call `is` or `is_not`. Loaded `#[belongs_to]` and `#[has_one]` relationships support both methods directly:

```rust
let post = Post::query()
    .with(Post::user)
    .with(Post::comments.with(Comment::user))
    .find_or_fail(id)
    .await?;

for comment in &post.comments {
    let from_author = comment.user.is(&post.user);
}
```

`is` compares only the models' primary keys and database connections, so a user loaded from an `archive` connection is not considered equal to a user with the same key on the default connection, while a model whose other columns were updated still matches its original record. If you want value-level comparison across every field (for example in tests), derive `PartialEq` and use `==`. When a `#[belongs_to]` relationship is not loaded, compare the foreign key directly (`post.user_id == user.id`).

<a name="filtering-with-typed-columns"></a>
### Filtering with typed columns

`#[model]` generates a typed column constant for every field on your struct, such as `Post::title`. You may pass typed columns anywhere the query builder expects a column, including `order_by`, `pluck`, and `group_by([Post::user_id])`. Each column provides type-checked comparison methods:

| Method | Columns | SQL |
| --- | --- | --- |
| `eq`, `ne`, `lt`, `le`, `gt`, `ge` | Every column | `=`, `<>`, `<`, `<=`, `>`, `>=` |
| `is_in(values)` | Every column | `in (...)`. An empty list matches no rows |
| `between(low, high)` | Every column | `between ... and ...` |
| `is_null()` | `Option<T>` columns | `is null` |
| `like(pattern)` | `String` and `Option<String>` columns | `like`, where `%` and `_` are wildcards |
| `like_case_sensitive(pattern)` | `String` and `Option<String>` columns | Case-sensitive `like` across all databases |
| `starts_with`, `ends_with`, `contains` | `String` and `Option<String>` columns | `like`, where `%` and `_` in the text match only themselves |
| `is_past()`, `is_future()` | `Timestamp` and `Option<Timestamp>` columns | `<` or `>` the [current time](queries.md#dates) |
| `is_today()`, `is_before_today()`, `is_after_today()` | `Timestamp` and `Option<Timestamp>` columns | The column's date `=`, `<`, or `>` today's date in UTC |
| `asc()`, `desc()` | Every column | An ordering |

Each comparison accepts an owned value, a reference, or another column of the same type; `String` columns also accept `&str`, and `Option<T>` columns accept `T`. Combine conditions with `&`, `|`, and `!`:

```rust
let posts = Post::query()
    .filter(Post::title.starts_with("Laravel") & Post::votes.ge(10))
    .filter(!Post::published_at.is_null())
    .filter(Post::updated_at.gt(Post::created_at))
    .order_by(Post::votes.desc())
    .get()
    .await?;
```

When you need a SQL condition that typed columns do not model, combine them with `db::raw!`:

```rust
use laravel::db;

let posts = Post::query()
    .filter(Post::votes.gt(100) & db::raw!("extract(dow from created_at) = 1"))
    .get()
    .await?;
```

<a name="ordering-results"></a>
### Ordering results

To sort model queries, pass a typed column to `order_by` (ascending by default, or call `.desc()` for descending order). Chaining multiple `order_by` calls adds tie-breakers in order:

```rust
let posts = Post::query()
    .order_by(Post::votes.desc())
    .order_by(Post::title)
    .get()
    .await?;
```

For sorting by a timestamp column, `latest` orders newest first and `oldest` orders oldest first:

```rust
let posts = Post::query().latest(Post::created_at).limit(10).get().await?;
```

Sometimes you need to sort rows in a custom domain order rather than alphabetically or numerically. For example, a support queue should display urgent tickets before high-priority tickets, even though `"urgent"` sorts after `"high"` alphabetically:

```rust
// src/models/ticket.rs
use laravel::db;
use laravel::model::model;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, db::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Medium,
    High,
    Urgent,
}

#[model]
pub struct Ticket {
    pub id: i64,
    pub priority: Priority,
    pub created_at: Timestamp,
}
```

Use `in_order_of` to sort rows according to the position of their column value in a list. Any rows whose value is not in the list appear last:

```rust
use crate::models::{Priority, Ticket};

let tickets = Ticket::query()
    .in_order_of(Ticket::priority, [Priority::Urgent, Priority::High])
    .order_by(Ticket::created_at)
    .get()
    .await?;
```

This query returns urgent tickets first, followed by high-priority tickets, and then low and medium tickets together (ordered oldest first within each group). Because `in_order_of` is type-checked against the column, `[Priority::Urgent]` compiles while `["urgent"]` does not.

<a name="scopes"></a>
### Scopes

You'll often reuse the same filter across queries, such as popular or published posts. Define a scope as an associated function on the model returning `db::Condition`, then pass it to `filter`:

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

Because `#[model]` defines a typed column constant for every field, give scopes distinct names from column fields (such as `is_published` rather than `published_at`).

Scopes may also accept parameters, such as filtering posts by a specific author:

```rust
impl Post {
    pub fn by(user: &User) -> Condition {
        Post::user_id.eq(user.id)
    }
}
```

If a reusable scope needs to apply ordering, limits, or eager loads in addition to filters, accept and return `Builder<Self>`:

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

When a console command or background job needs to process tens of thousands of models, loading them all into memory at once is impractical. Instead, stream models in pages with `chunk_by_id`, which paginates by primary key so it remains safe even if your loop updates or deletes rows as it goes:

```rust
use laravel::stream::TryStreamExt;

let mut pages = Post::query().filter(Post::votes.eq(0)).chunk_by_id(100);

while let Some(posts) = pages.try_next().await? {
    for post in posts {
        post.delete().await?;
    }
}
```

`lazy_by_id` yields the same paged results one model at a time, and `chunk` paginates using the query's own `order_by` clause. Use `chunk_by_id_desc` or `lazy_by_id_desc` to walk primary keys from highest to lowest. All of these chunked methods eager-load any [relationships](model-relationships.md#eager-loading) requested with `with` for each page. By contrast, `cursor` streams individual rows over a single query and therefore cannot eager-load relationships.

<a name="creating-models"></a>
## Creating models

`create!` inserts a row and returns the stored model populated with its generated key, [timestamps](#timestamps), and database defaults. This handler creates a post for the logged-in user:

```rust
use laravel::model::create;
use laravel::prelude::*;

use crate::models::{Post, User};

pub async fn store(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    let post = create!(Post { title: "My first post", user: &user }).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

Each field sets the column of the same name, and any omitted columns receive `NULL` or their database default. Shorthand field syntax works as in standard Rust struct literals, and a [`#[belongs_to]` relationship](model-relationships.md#belongs-to) accepts the related model so `user: &user` populates `user_id`.

Each field accepts a value of its column's type or a reference to clone from, along with common conversions: `&str` for `String`, `T` for `Option<T>`, `laravel::now()` for `Timestamp`, and a plain-text password or [`Password`](hashing.md#password-fields) for `PasswordHash`, which Laravel hashes with [`hash::make`](hashing.md) before storing. If a value does not match the column, the compiler error lists the accepted types.

<a name="fill-structs"></a>
### Fill structs

When creating models from request input, a client can submit fields your form never rendered. Allowing arbitrary fields to populate a model would let an attacker send `is_admin=1` and escalate their privileges. A fill struct explicitly lists the columns a request is allowed to write. Annotate it with `#[laravel::form(fills = Post)]` to target the model and derive `Deserialize`, [`Validate`](validation.md), and `Fill`, then spread `..input` at the end of `create!`:

```rust
use laravel::model::create;
use laravel::prelude::*;

use crate::models::{Post, User};

#[laravel::form(fills = Post)]
#[validate(authenticated)]
pub struct NewPost {
    #[validate(required, max_length = 255)]
    pub title: String,
    #[validate(required)]
    pub body: String,
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewPost>,
) -> laravel::Result<Redirect> {
    let post = create!(Post { user: &user, ..input }).await?;

    Ok(Redirect::route(posts::show, &post))
}
```

Because a fill struct only writes the fields you declare on it, columns like `user_id` cannot be tampered with by the client. Define a dedicated fill struct for each form containing only the fields that form is allowed to modify. Explicit fields placed before `..input` override values from `input`, matching Rust's struct update syntax.

Two field attributes customize how a field maps to the model:

- `#[fill(column = "nickname")]` maps the form field to a differently named column on the model.
- `#[fill(skip)]` excludes the field from the model write, which is useful for extra inputs like `tag_ids` that you handle separately.

If you need to keep using `input` after creating the model, such as reading a `#[fill(skip)]` field, borrow it with `..&input` instead. For example, this handler creates a post and then attaches tags through a [`#[belongs_to_many]` relationship](model-relationships.md#belongs-to-many):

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

`update!(post { ..&input })` and the builder's `fill(&input)` accept a borrowed reference as well.

When building partial-update endpoints that only submit changed fields, wrap optional form fields in `Sometimes<T>`. To learn more, check out [Updating only the fields a request sends](#updating-only-the-fields-a-request-sends).

<a name="required-columns"></a>
### Required columns

Every non-nullable column is required unless it carries `#[default]`, is a generated primary key, or is a managed timestamp. If you omit a required column in `create!`, compilation fails with a message listing the missing fields:

```text
error[E0080]: evaluation panicked: can't create a `Post` without `user` (or `user_id`) and `title`
```

When a required column is supplied dynamically by a fill struct, a [`creating` hook](#hooks), or a relationship builder such as `user.posts()`, Laravel defers the check until runtime and returns an error before executing the insert if anything is missing. You may also opt out of the compile-time check explicitly by ending the fields with `..`, as shown in [`first_or_create`](#finding-or-creating-models).

<a name="creating-related-models-together"></a>
### Creating related models together

Passing a struct literal for a relationship field inside `create!` inserts that related record automatically. Laravel inserts `#[belongs_to]` parents before the main row, and inserts `#[has_one]`, `#[has_many]`, `#[belongs_to_many]`, and their [polymorphic](model-relationships.md#polymorphic-relationships) counterparts afterward:

```rust
use laravel::model::create;

use crate::models::{Post, User};

let post = create!(Post {
    title: "Hello",
    user: User { name: "Abigail", email: "abigail@laravel.com", password: "secret" },
})
.await?;
```

To insert multiple models of the same type at once, pass a bracketed list to `create!`, which returns a `Vec` of the created models in order:

```rust
let posts = create!([Post { title: "One", user: &user }, Post { title: "Two", user: &user }]).await?;
```

Both forms wrap all inserts in a single transaction so any failure rolls everything back. The returned models already have their newly created relationships hydrated in memory, so reading `post.user` above requires no extra query, and child models created alongside a parent already hold that parent in their `#[belongs_to]` or `#[morph_to]` field.

<a name="building-a-create-in-steps"></a>
### Building a create in steps

When the columns to set depend on runtime conditions, use the builder returned by `Post::create()` instead of `create!`. It exposes a setter for every column and relationship, plus `.fill(input)` as the builder equivalent of `..input`. This version of the `store` handler publishes the post immediately if the author's email is verified:

```rust
use laravel::prelude::*;

use crate::models::{Post, User};

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewPost>,
) -> laravel::Result<Redirect> {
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

Sometimes you want to retrieve an existing record matching a condition, or insert it if no match exists (such as looking up a user by email). Pass a condition and a `create!` expression or fill struct to `first_or_create`:

```rust
use laravel::model::create;

use crate::models::User;

let user = User::first_or_create(User::email.eq(email), create!(User { name, password, .. })).await?;
```

When inserting a new row, Laravel automatically copies any `eq` values combined with `&` from the lookup condition, so you do not need to repeat `email` inside `create!` (the trailing `..` tells `create!` that the condition supplies it). Non-equality clauses such as `gt` or `|` are used only for the lookup.

`update_or_create` accepts the same arguments, but updates the matching row with the provided values if it already exists instead of returning it unchanged.

When you need to know whether the record was newly created or already existed (for example, to send a welcome email only on creation), chain `.found_or_created()` before awaiting. It returns `FoundOrCreated::Created(model)` or `FoundOrCreated::Found(model)`:

```rust
use laravel::mail;
use laravel::model::FoundOrCreated;

use crate::mail::Welcome;

let user = User::first_or_create(User::email.eq(email), create!(User { name, password, .. }))
    .found_or_created()
    .await?;

if let FoundOrCreated::Created(user) = &user {
    mail::to(user).queue(Welcome::new(user)?).await?;
}

let user = user.into_model();
```

If another concurrent request inserts the row between the lookup and the insert, the losing request resolves to `Found`, ensuring the welcome email is sent only once.

Add a unique index on the lookup columns (such as `email`) so concurrent requests cannot insert duplicate rows. With a unique index in place, Laravel catches the constraint violation from the losing insert and fetches the winning row automatically.

<a name="inserting-many-rows"></a>
### Inserting many rows

When importing a large batch of records, inserting them one by one with `create!` is slow and you rarely need every hydrated model back. Use `insert` with the `row!` macro (or a list of [fill structs](#fill-structs)) to write all rows in a single SQL statement and return the number of inserted rows:

```rust
use laravel::model::row;

use crate::models::User;

let inserted = User::insert(row!([
    User { email: "taylor@laravel.com", name: "Taylor", password: "secret" },
    User { email: "abigail@laravel.com", name: "Abigail", password: "secret" },
]))
.await?;
```

`insert` still sets timestamps and hashes `PasswordHash` columns automatically. `row!` verifies required columns at compile time, while fill structs are validated before the statement executes.

<a name="upserts"></a>
When some incoming rows may already exist, use `upsert` to insert new rows and update existing ones in a single statement. Pass the rows, the unique columns that identify existing records, and the columns to update on conflict (using an array for columns of the same type, or a tuple such as `(User::name, User::email_verified_at)` for mixed types):

```rust
let rows = row!([
    User { email: "taylor@laravel.com", name: "Taylor Otwell", password: "secret" },
    User { email: "jess@laravel.com", name: "Jess", password: "secret" },
]);

let affected = User::upsert(rows, [User::email], [User::name]).await?;
```

When a user with a matching email already exists, `upsert` updates only `name` and `updated_at` while leaving all other columns untouched. As with the [query builder's `upsert`](queries.md#upserts), the identifying columns must have a unique index.

Because `insert` and `upsert` write rows without hydrating models, they do not run [hooks](#hooks), dispatch [events](#events), or create nested related models (pass an existing parent such as `user: &user` instead). Here is how the creation methods compare:

| Write | Hooks and events | Statements | Returns |
| --- | --- | --- | --- |
| `create!(Post { .. })` | `creating` and `Created` | One insert, plus any nested related models | The `Post` |
| `create!([..])` and a query's `create_many` | `creating` and `Created` for each row | One per row inside a transaction | `Vec<Post>` |
| `Post::insert(rows)` | None | One | Number of rows inserted |
| `Post::upsert(rows, unique_by, updates)` | None | One | Number of rows inserted or updated (MySQL counts each updated row as two) |

All four forms manage `created_at` and `updated_at` automatically, and `upsert` refreshes `updated_at` on any updated rows.

<a name="replicating-models"></a>
### Replicating models

When you want to create a new record that shares most of its attributes with an existing model, such as duplicating a shipping address as a billing address, spread `..shipping.replicate()` at the end of `create!` and override only the fields that differ:

```rust
use laravel::model::create;

use crate::models::Address;

let shipping = create!(Address {
    kind: "shipping",
    line_1: "123 Example Street",
    city: "Victorville",
    state: "CA",
    postcode: "90001",
})
.await?;

let billing = create!(Address { kind: "billing", ..shipping.replicate() }).await?;
```

The new row receives a fresh primary key and timestamps, and any fields before `..shipping.replicate()` override the copied columns. Loaded relationships from `shipping` are not copied because related rows such as orders remain linked to the original row; [load them](model-relationships.md#loading-into-models-you-already-have) on the new model when needed. A create builder also accepts the copy via `.fill(shipping.replicate())`.

To exclude specific columns from the copy so they fall back to their database defaults or `NULL`, chain `.except(...)` with an array (for columns of one type) or a tuple (for mixed types). For example, this handler duplicates a flight without copying its last flight time or pilot:

```rust
use laravel::model::create;
use laravel::prelude::*;

use crate::models::Flight;

pub async fn duplicate(flight: Flight) -> laravel::Result<Redirect> {
    let copy = create!(Flight {
        ..flight.replicate().except((Flight::last_flown_at, Flight::last_pilot_id))
    })
    .await?;

    Ok(Redirect::route(flights::show, &copy))
}
```

<a name="updating-models"></a>
## Updating models

`update!` modifies an existing model and writes only the columns that changed along with `updated_at`. For example, this handler resolves a post via [route model binding](#route-model-binding) and updates it from a validated form:

```rust
use laravel::model::update;
use laravel::prelude::*;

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

Field assignments follow the same rules as `create!`: passing `None` clears an `Option` column, and passing a related model to a `#[belongs_to]` field such as `user: &other` updates `user_id`. After awaiting, `post` reflects the updated values in memory. If no field values actually changed, Laravel skips the query, hooks, and events completely.

To update multiple records in a single query, check out [Updating many rows](#updating-many-rows).

<a name="updating-only-the-fields-a-request-sends"></a>
### Updating only the fields a request sends

An `Option` field writes `NULL` when omitted from the request. This matches HTML forms, which submit every field and send empty text inputs as `null`. A JSON `PATCH` request or an Inertia form sending only changed fields omits untouched fields, so an `Option` field would clear those columns.

To distinguish omitted fields from explicit `null` values, declare those fields as `Sometimes<T>`. Omitted fields decode as `Sometimes::Missing` and are skipped by `..input`, preserving their existing column values, while submitted fields decode as `Sometimes::Present`. For a `Sometimes<Option<T>>` field, an explicit `null` decodes as `Present(None)` and clears the column. For example, assuming `users` has a nullable `bio` column:

```rust
use laravel::model::update;
use laravel::prelude::*;
use laravel::validation::Sometimes;

use crate::models::User;

#[laravel::form(fills = User)]
#[validate(authenticated)]
pub struct EditProfile {
    #[validate(required, max_length = 255)]
    pub name: Sometimes<String>,
    #[validate(max_length = 1000)]
    pub bio: Sometimes<Option<String>>,
}

pub async fn update(
    Authenticated(mut user): Authenticated<User>,
    Valid(input): Valid<EditProfile>,
) -> laravel::Result<Redirect> {
    update!(user { ..input }).await?;

    Ok(Redirect::back())
}
```

With this form, sending `{"name": "Taylor"}` updates `name` without touching `bio`, whereas sending `{"bio": null}` clears `bio` without touching `name`.

Validation skips any `Sometimes` field omitted from the request, so `required` on `name` means the value cannot be empty when it is present. To learn more about validation rules and helper methods such as `present()`, check out [Fields a request may leave out](validation.md#fields-a-request-may-leave-out).

`create!` also skips missing `Sometimes` fields so their columns receive database defaults. Omit `Sometimes` on fields that a creation form must always supply.

<a name="incrementing-a-column"></a>
### Incrementing a column

Counters such as a post's view count are frequently updated by concurrent requests. Using `+=` or `-=` inside `update!` emits an atomic database update (such as `views = views + 1`) so concurrent increments never overwrite each other, and updates the in-memory model afterward:

```rust
update!(post { views += 1 }).await?;
update!(post { votes -= 1 }).await?;
```

`+=` and `-=` work on integer, floating-point, and `Decimal` columns. You may also call `post.increment(Post::views, 1)` or `post.decrement(Post::votes, 1)` directly.

<a name="building-an-update-in-steps"></a>
### Building an update in steps

Just as `Post::create()` builds an insert dynamically, `post.update()` returns a builder exposing a setter for every column along with `fill`, `increment`, and `decrement`. For example, this handler updates a post from a form and unpublishes it if its vote score dropped below `-10`:

```rust
use laravel::time::Timestamp;

let hide = post.votes < -10;
let mut update = post.update().fill(input);

if hide {
    update = update.published_at(None::<Timestamp>);
}

update.await?;
```

Because an `Option` column's setter accepts multiple optional types, annotate `None` with its inner type (such as `None::<Timestamp>`).

<a name="updating-many-rows"></a>
### Updating many rows

When you need to apply the same change to every record matching a query, such as publishing all of a user's drafts, pass the query to `update!` instead of a single model to execute one bulk `UPDATE` statement without loading rows into memory:

```rust
use laravel::model::update;
use laravel::prelude::*;

use crate::models::{Post, User};

pub async fn publish_drafts(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    let drafts = user.posts().filter(Post::published_at.is_null());
    let published = update!(drafts { published_at: laravel::now() }).await?;

    tracing::info!(published, "published the drafts");

    Ok(Redirect::back())
}
```

`update!` returns the number of affected rows. Fields work like single-model updates, so misspelled columns and mismatched types fail to compile, and `views += 1`, `..input`, and `user: &editor` all work. Laravel also updates `updated_at` automatically unless you set it explicitly.

Because bulk query updates never instantiate models, they do not run [hooks](#hooks) or dispatch [events](#events). When listeners must receive events for each changed record, load the models and update them individually.

You may also pass a relationship query to `update!`, including `#[belongs_to_many]` relationships (for instance, `update!(post.tags() { featured: true })` updates only that post's tags). You may also build a bulk update dynamically with `Post::query().update()`, `increment`, or `decrement`.

For writes that typed setters cannot express, such as updating a single JSON path or computing a column from another column in SQL, call `update_values` with `db::values!`. Your query's filters, table, connection, and `updated_at` timestamp still apply, though column names and value types are not checked at compile time:

```rust
use laravel::db::{col, values};

Post::query()
    .filter(Post::votes.gt(100))
    .update_values(values! { "options->theme": "dark", score: col("votes") * 2 })
    .await?;
```

Models also provide `update_values`, which updates the row and reloads it like [`refresh`](#reloading-from-the-database) so the model reflects database-written columns:

```rust
post.update_values(values! { "options->theme": "dark" }).await?;
```

<a name="reloading-from-the-database"></a>
### Reloading from the database

If another request, listener, or bulk query updates a record after you loaded it, use `fresh` to fetch a brand-new `Option<Post>` from the database (returning `None` if the row was deleted), or `refresh` to reload the existing model and any [loaded relationships](model-relationships.md#eager-loading) in place:

```rust
let latest: Option<Post> = post.fresh().await?;

post.refresh().await?;
```

<a name="deleting-models"></a>
## Deleting models

Call `delete` on a model to remove its row from the database. Because `delete` consumes the model by value, Rust prevents you from accidentally using the deleted model afterward:

```rust
post.delete().await?;
```

If you already know the primary keys of the records to delete, such as IDs selected in a bulk action, pass them to `destroy`. It loads each model before deleting it so [hooks](#hooks) and [events](#events) still run, and returns the number of deleted records:

```rust
let deleted = Post::destroy([1, 2, 3]).await?;
```

To delete matching rows directly in SQL without loading them, call `delete` on a query (such as `Post::query().filter(..).delete()`). It returns the number of deleted rows and, like [bulk updates](#updating-many-rows), skips hooks and events. Note that calling `post.tags().delete()` on a `#[belongs_to_many]` relationship deletes the `Tag` rows themselves; to only unlink tags from the post, call [`detach`](model-relationships.md#attaching-and-syncing-join-rows) instead.

Model query deletes also support `order_by` and `limit`, making it easy to prune old rows in bounded batches. For example, this query deletes the 1,000 oldest posts:

```rust
let deleted = Post::query().oldest(Post::created_at).limit(1000).delete().await?;
```

[Bulk updates](#updating-many-rows) support `order_by` and `limit` as well. For example, this query publishes the ten oldest drafts:

```rust
let drafts = Post::query().filter(Post::published_at.is_null()).oldest(Post::created_at).limit(10);
update!(drafts { published_at: laravel::now() }).await?;
```

<a name="route-model-binding"></a>
## Route model binding

Routes that inspect or modify a model typically include its key in the URL, such as `/posts/42`. Instead of querying the post manually, declare it as a handler parameter. Laravel resolves the model from the route parameter matching the struct name in snake case: `{post}` for `Post`, or `{blog_post}` for `BlogPost`:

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

Laravel matches the parameter against the model's primary key or configured `route_key`. A missing record or an unparseable value, such as `/posts/hello` for an `i64` key, returns a `404` response automatically.

You may also pass a model directly to `url::route` and `Redirect::route` in place of its raw key:

```rust
Ok(Redirect::route(posts::show, &post)) // "/posts/42", or "/posts/hello-world" with route_key = "slug"
```

When a route binds two parameters of the same model type, such as `/users/{user}/friends/{friend}`, extract one as `user: User` and resolve the other with `request.model::<User>("friend").await?`.

<a name="customizing-the-key"></a>
### Customizing the key

Sometimes a single route should resolve a model by a different column. For example, a public blog route might look up posts by `slug` while admin routes continue using the primary key. Specify the column name after a colon in the route parameter while still extracting `post: Post` in the handler:

```rust
// src/routes/web.rs
route.get("/blog/{post:slug}", blog::show);
route.get("/admin/posts/{post}", admin::posts::show);
```

Laravel parses the route segment using that column's Rust type, which must be text, an integer, a UUID, or a ULID. Naming a field that does not exist on the model fails with a `500` error naming the unknown field.

URL generation respects each route's parameter syntax automatically, so passing the same `Post` generates the right URL for both routes:

```rust
url::route(blog::show, &post)?;         // "http://localhost/blog/hello-world"
url::route(admin::posts::show, &post)?; // "http://localhost/admin/posts/42"
```

If every route should bind a model by the same column, set `route_key` on `#[model]` instead as shown in [Table and column names](#table-and-column-names).

<a name="nested-models"></a>
### Nested models

A route can nest one model under another, such as `/users/{user}/blog/{post:slug}`. When the child parameter uses a [custom key](#customizing-the-key) like `{post:slug}`, Laravel scopes the post to that user automatically. A request for another user's post returns `404`, allowing two users to each own a post with the slug `hello-world`:

```rust
route.get("/users/{user}/blog/{post:slug}", blog::show);

pub async fn show(user: User, post: Post) -> laravel::Result<inertia::Response> {
    inertia::render("Posts/Show", props! { user, post })
}
```

When the child parameter binds by primary key (as in `/users/{user}/posts/{post}`), Laravel binds it independently by default. To require that the child belong to the parent, call `scope_bindings` on the route:

```rust
route.get("/users/{user}/posts/{post}", posts::show).scope_bindings();
```

To enable scoped bindings for an entire group of routes, call `scope_bindings` before `group`:

```rust
route.scope_bindings().group(|route| {
    route.get("/users/{user}/posts/{post}", posts::show);
    route.get("/teams/{team}/members/{user}", members::show);
});
```

Laravel resolves the scoped child through a [relationship](model-relationships.md) connecting the two models. First, it looks for a relationship on the parent matching the pluralized child parameter name (such as `User::posts` for `{post}`), supporting `#[has_one]`, `#[has_many]`, `#[belongs_to_many]`, and [through relationships](model-relationships.md#has-many-through). With `scope_bindings`, `/teams/{team}/members/{user}` matches only members of that team, and `/projects/{project}/deployments/{deployment}` matches only deployments belonging to that project's environments. If the parent has no matching relationship name, Laravel falls back to the child's `#[belongs_to]` relationship pointing to the parent, or to the sole relationship between the two models. [Has-one-of-many](model-relationships.md#has-one-of-many) relationships such as `latest_order` are never used to scope bindings, and [filtered relationships](model-relationships.md#filtered-relationships) such as `admins` never shadow an unfiltered relationship such as `members`.

The parent parameter is the parameter immediately preceding the child, named after its model (such as `{user}` for `User`). You may also name the parent parameter after a `#[belongs_to]` relationship on the child, such as `{author}` when `Post` declares an `author` relationship:

```rust
use laravel::model::{BelongsTo, model};

#[model]
pub struct Post {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    #[belongs_to]
    pub author: BelongsTo<User>,
}
```

```rust
route.get("/authors/{author}/posts/{post}", posts::show).scope_bindings();
```

In this handler, extract `post: Post` and look up the author with `request.model::<User>("author").await?`.

If two models share multiple relationships and none matches the parameter names, Laravel responds with a `500` error listing the ambiguous relationships. If no relationship exists between the two models, the child binds without scoping.

To disable automatic scoping on a route with a custom key, call `without_scoped_bindings` on the route or group:

```rust
route.get("/users/{user}/blog/{post:slug}", blog::show).without_scoped_bindings();
```

A route-level call overrides its group's setting, so an individual route inside a `scope_bindings` group can opt out with `without_scoped_bindings` and vice versa.

<a name="hooks"></a>
## Hooks

Some invariants should apply to every write of a model regardless of where it originates, such as keeping an article's slug in sync with its title or preventing edits to locked articles. Model hooks run before a model write executes and may mutate the pending values or return an error to abort the operation. Annotate the model with `#[model(hooks)]` and implement `Hooks`. Every method has a default no-op implementation, so implement only the hooks you need:

```rust
use laravel::model::{Changes, Draft, Hooks, model};
use laravel::str::Str;

#[model(hooks)]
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

Because no model instance exists before an insert, `creating` receives a `Draft` instead of `&mut Self`. Call `draft.get(column)` to inspect a pending column value (returning `Option`) and `draft.set(column, value)` to modify it. Implementing both `creating` and `updating` keeps `slug` in sync when a record is inserted and whenever its title changes.

<a name="events"></a>
## Events

After each single-model write, Laravel dispatches a `Created<M>`, `Updated<M>`, or `Deleted<M>` [event](events.md) from `laravel::model`. Register a listener to react to model writes without coupling side effects to your handlers, such as sending a welcome email whenever a new user signs up:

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

Every model event exposes the affected record on `event.model`. Inside a [transaction](database.md#transactions), model event listeners wait until the transaction commits and are skipped if it rolls back, preventing emails from going out for failed sign-ups. To run a listener synchronously inside the transaction instead so its own database writes roll back together, annotate it with [`#[listener(at_dispatch)]`](events.md#running-listeners-in-the-transaction).

`Updated` events also include `event.changes`, detailing which columns changed during the update:

```rust
use laravel::event::{Event, listener};
use laravel::model::Updated;

#[listener]
async fn verify_new_email(event: Event<Updated<User>>) -> laravel::Result<()> {
    if event.changes.has(User::email) {
        let previous: &str = event.changes.old(User::email);

        // Notify the previous address about the change...
    }

    Ok(())
}
```

Use `changes.new(column)` to inspect the updated value, or iterate over `changes` to receive each changed column's name alongside its previous and new values (useful for writing audit logs).

To handle an event asynchronously on a queue worker, mark the listener [`#[listener(queued)]`](events.md#queued-listeners). Laravel serializes only the model's key and reloads the record when the job runs. In a queued listener, `changes` tracks changed column names without their values, so inspect it with `changes.has(column)` or `changes.columns()`. Queued listeners cannot subscribe to `Deleted` because the record no longer exists in the database. [Queued jobs](queues.md#models-in-jobs) serialize and reload models using the same key-based lookup.

<a name="muting-events"></a>
### Muting events

To perform a write without dispatching model events (for example, inside a seeder that shouldn't send emails), chain `quietly()` on a create or update, or call `delete_quietly()`:

```rust
create!(Post { title: "Hello", user: &user }).quietly().await?;
update!(post { views += 1 }).quietly().await?;
post.delete_quietly().await?;
```

To mute model events across multiple operations, wrap the async block in `model::without_events`. Model hooks still execute inside the block, so derived fields such as slugs are still populated:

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

Hooks and events run only for writes that operate on model instances. Bulk query writes, `insert`, and `upsert` modify rows directly in SQL without hydrating models, so they skip both:

| Write | Hooks | Event |
| --- | --- | --- |
| `create!`, `create`, lists, related models, and creates through a relationship | `creating` for each row | `Created` for each row |
| `first_or_create` and `update_or_create` | `creating` on insert, `updating` on update | `Created` on insert, `Updated` on update |
| `update!`, `update`, `increment`, and `decrement` | `updating` | `Updated` |
| `delete` and `destroy` | `deleting` | `Deleted` for each model |
| `insert`, `upsert`, `update_values`, and `update!`, `update`, and `delete` on a query | None | None |

<a name="testing"></a>
## Testing

In your tests, seed records with [factories](factories.md), exercise your routes, and verify database state with the [database assertions](testing.md#testing-the-database). Enable [`refresh_database`](testing.md#refreshing-the-database) so every test runs against a clean migrated schema:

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

Because auto-increment sequences continue incrementing across tests, assert against the keys returned by the models you created rather than hard-coded IDs like `1`.

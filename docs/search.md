# Search

- [Introduction](#introduction)
- [Installation](#installation)
    - [Configuration](#configuration)
- [Making models searchable](#making-models-searchable)
    - [Marking fields](#marking-fields)
    - [Choosing which rows are searchable](#choosing-which-rows-are-searchable)
- [Searching](#searching)
    - [Filtering and ordering](#filtering-and-ordering)
    - [Loading relationships](#loading-relationships)
    - [Pagination](#pagination)
    - [Empty searches](#empty-searches)
- [Keeping the index in sync](#keeping-the-index-in-sync)
    - [Queueing syncs](#queueing-syncs)
    - [Writes that skip model events](#writes-that-skip-model-events)
    - [Pausing syncing](#pausing-syncing)
    - [Importing and flushing](#importing-and-flushing)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Most applications eventually grow a search box, such as one that finds blog posts by their title and body. Laravel adds full-text search to your [models](models.md): you mark the fields a search reads, and `Post::search("rust")` returns the matching posts, ready to filter, order, and paginate like any model query.

For example, this model makes its posts searchable by title and body, and lets a search filter on whether a post is published:

```rust
use laravel::model::model;
use laravel::search::Searchable;
use laravel::time::Timestamp;

#[model(searchable)]
pub struct Post {
    pub id: i64,
    #[search]
    pub title: String,
    #[search(full_text)]
    pub body: String,
    #[search(filter)]
    pub published: bool,
    #[search(filter, sort)]
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Searchable for Post {}
```

A handler then searches for the request's `q` parameter and returns a page of results:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true))
    .paginate(15)
    .await?;
```

Laravel searches with the `database` engine, which runs each search as a query of the model's own table using `LIKE` conditions and your database's full-text indexes. It needs no other service and no copy of your data to keep up to date, so it's the right choice for most applications.

<a name="installation"></a>
## Installation

Search is an optional part of Laravel. Enable the `search` feature of `laravel-rust` in your application's `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "0.1", features = ["database-postgres", "search"] }
```

The `database` engine searches PostgreSQL, MySQL, MariaDB, and SQLite. A field marked `full_text` needs a full-text index on PostgreSQL, MySQL, and MariaDB. Create it in the table's migration with [`table.full_text`](schema.md#creating-indexes):

```rust
table.text("body");
table.full_text(["body"]);
```

SQLite has no full-text index that Laravel creates, so on SQLite a `full_text` field matches the terms anywhere in its text, as a plain `#[search]` field does.

<a name="configuration"></a>
### Configuration

Laravel reads the search settings from these environment variables:

| Variable | Default | What it does |
| --- | --- | --- |
| `SEARCH_ENGINE` | `database` | The engine that answers searches |
| `SEARCH_QUEUE` | `false` | Whether model writes sync the index from a [queued job](#queueing-syncs) |
| `SEARCH_PREFIX` | No prefix | Text before each index's name, such as `staging_`, so applications that share a search service or a cache don't collide |

<a name="making-models-searchable"></a>
## Making models searchable

To make a model searchable, add `searchable` to its `#[model(..)]` attribute, mark the fields that searches read with `#[search]`, and implement `Searchable` for the model. Every method of `Searchable` has a default, so the implementation may be empty:

```rust
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable)]
pub struct Post {
    pub id: i64,
    #[search]
    pub title: String,
    #[search(filter)]
    pub published: bool,
}

impl Searchable for Post {}
```

Each searchable model has an index, named after its table, that holds the marked fields of each searchable row. On the `database` engine, the index is the table itself. If you'd like a different name, such as when two models share a table, pass it to `searchable`:

```rust
#[model(searchable(index = "articles"))]
pub struct Post {
    // ...
}
```

<a name="marking-fields"></a>
### Marking fields

A search reads only the fields you mark. A bare `#[search]` matches the terms anywhere in a field. That fits short text such as a title or a name, where a user may type any part of it. Other text fields need a different match. For example, a user's email address should match from its start, so that `taylor@` finds `taylor@laravel.com` but `aylor` doesn't, and an article's body is long enough that only a full-text index finds words in it quickly:

```rust
#[model(searchable)]
pub struct User {
    pub id: i64,
    #[search]
    pub name: String,
    #[search(prefix)]
    pub email: String,
    #[search(full_text)]
    pub bio: String,
}
```

Filtering and ordering a search need marks too, because a search can only filter and order on the fields its index holds. Mark a field `filter` to filter on it and `sort` to order by it. A field may be both, and it may also match as text:

```rust
#[search(filter, sort)]
pub created_at: Timestamp,
```

These are the marks a field may take:

| Mark | The field is |
| --- | --- |
| `#[search]` | Text that matches when it contains the terms |
| `#[search(prefix)]` | Text that matches when it starts with the terms, such as an email address |
| `#[search(full_text)]` | Long text that matches by its words, through a full-text index |
| `#[search(weight = 3)]` | Text whose matches count for more when an engine ranks the results |
| `#[search(filter)]` | A value that a search may filter on |
| `#[search(sort)]` | A value that a search may order by |

Text marks go on `String` fields. Marking a field of another type, such as a `bool`, with `#[search]` is a compile error that suggests `filter` or `sort` instead. The one exception is the key: marking an integer, UUID, or ULID key with `#[search]` lets a search for `42` find the row whose ID is 42.

<a name="choosing-which-rows-are-searchable"></a>
### Choosing which rows are searchable

By default, every row of the table is searchable. When only some rows should be found, such as published posts and not drafts, implement `indexed`. It receives the model's query and narrows it, and every search starts from the query it returns:

```rust
use laravel::db::Builder;
use laravel::search::Searchable;

impl Searchable for Post {
    fn indexed(query: Builder<Self>) -> Builder<Self> {
        query.filter(Post::published.eq(true))
    }
}
```

The query in `indexed` is an ordinary model query, so it may use any condition, including relationship conditions such as `has`.

<a name="searching"></a>
## Searching

You may search a model with its `search` method, which the `searchable` option adds. Pass it the terms to search for, then call `get` to run the search and receive the matching models:

```rust
use laravel::prelude::*;

pub async fn index(request: Request) -> laravel::Result<Json<Vec<Post>>> {
    let terms = request.query("q").unwrap_or_default();
    let posts = Post::search(terms).get().await?;

    Ok(Json(posts))
}
```

A search matches a row when any of its text fields matches the terms, and the case of the letters doesn't matter. Without an [order](#filtering-and-ordering), PostgreSQL, MySQL, and MariaDB put the rows whose `full_text` fields match best first. After that, and on SQLite, the newest rows come first.

Besides `get`, a search may return its first result, a limited number of results, or only the keys of the results:

```rust
let post = Post::search("rust").first().await?;

let posts = Post::search("rust").limit(5).get().await?;

let ids = Post::search("rust").keys().await?;
```

`first` returns an `Option`, which is `None` when no row matches.

<a name="filtering-and-ordering"></a>
### Filtering and ordering

A search takes the same conditions and orders as a model query. For example, a search box on a blog's archive might show only published posts, newest first:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true))
    .latest(Post::created_at)
    .get()
    .await?;
```

You may also use `order_by` with a direction, such as `Post::created_at.desc()`, and `oldest`.

A filter compares a field marked `filter`, or the model's key, with a value. It may use `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `between`, `is_in`, `is_not_in`, `is_null`, and `is_not_null`, and join conditions with `&`, `|`, and `!`. An order names a field marked `sort`. Any other filter or order fails when the search runs, and the error says what to change. For example, filtering on an unmarked `views` field fails with:

```text
a search of `Post` can't filter on `views`, which isn't marked `#[search(filter)]`; add `filter` to the `#[search(..)]` of `Post`'s `views` field
```

Conditions that only SQL can run, such as `like`, a relationship's `has`, and `db::raw!`, fail too, and their errors list the comparisons a search supports. To narrow the searchable rows with one of those, put it in [`indexed`](#choosing-which-rows-are-searchable) instead.

<a name="loading-relationships"></a>
### Loading relationships

When the results need their relationships, such as each post's author, call `with`. It loads the [relationships](model-relationships.md#eager-loading) into each result, as a model query's `with` does:

```rust
let posts = Post::search(terms)
    .with(Post::author)
    .get()
    .await?;
```

To load a relationship into every search of the model, add the `with` to [`indexed`](#choosing-which-rows-are-searchable).

<a name="pagination"></a>
### Pagination

You may paginate a search with `paginate` and `simple_paginate`, which return the same [paginators](pagination.md) as a model query. The page links keep the request's whole query string, so the link to page 2 of `/posts?q=rust` is `/posts?q=rust&page=2`:

```rust
use laravel::pagination::Paginator;
use laravel::prelude::*;

pub async fn index(request: Request) -> laravel::Result<Json<Paginator<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = Post::search(terms)
        .filter(Post::published.eq(true))
        .paginate(15)
        .await?;

    Ok(Json(posts))
}
```

`paginate` counts every result so it can show the number of pages. If you only need links to the previous and next pages, `simple_paginate` skips the count.

<a name="empty-searches"></a>
### Empty searches

A search needs terms. Running a search whose terms are empty or only spaces fails with an error, because there's nothing to search for. When a search box may be empty, such as on the first visit to the page, decide what to show before you call `search`. For example, this handler lists the newest posts until the user types something:

```rust
use laravel::pagination::Paginator;
use laravel::prelude::*;

pub async fn index(request: Request) -> laravel::Result<Json<Paginator<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = if terms.trim().is_empty() {
        Post::query()
            .filter(Post::published.eq(true))
            .latest(Post::created_at)
            .paginate(15)
            .await?
    } else {
        Post::search(terms)
            .filter(Post::published.eq(true))
            .paginate(15)
            .await?
    };

    Ok(Json(posts))
}
```

<a name="keeping-the-index-in-sync"></a>
## Keeping the index in sync

An engine that stores a copy of each searchable row needs every write to reach that copy. Laravel syncs a searchable model after each `create!`, `update!`, `delete`, and `destroy`, once the write's [transaction](database.md#transactions) commits. A write in a transaction that rolls back doesn't sync.

A sync reads the row again through [`indexed`](#choosing-which-rows-are-searchable). If `indexed` still returns the row, its marked fields go into the index. If it doesn't, such as for a post that was unpublished or deleted, the row leaves the index.

An update syncs only when it changes a marked field, the key, or a column that `indexed` filters on. So updating a post's view count doesn't sync, but unpublishing it does. If a sync depends on something else, such as a field you include through a relationship, implement `needs_reindex`:

```rust
use laravel::model::Changes;
use laravel::search::Searchable;

impl Searchable for Post {
    fn needs_reindex(changes: &Changes<Self>) -> bool {
        changes.has(Post::title) || changes.has(Post::author_id)
    }
}
```

The `database` engine searches the table itself, so its index is always up to date and it has nothing to sync. The settings in this section matter for the [search fake](#testing), which keeps an index in memory.

<a name="queueing-syncs"></a>
### Queueing syncs

By default, a write syncs the index before it returns. To sync from a [queued job](queues.md) instead, so a slow index doesn't slow the request, set `SEARCH_QUEUE`:

```ini
SEARCH_QUEUE=true
```

A post's editor may save it several times in a minute, and the index only needs its last version. So Laravel [debounces](queues.md#debounced-jobs) each row's sync: the job waits 5 seconds for more writes of the same row, and runs after at most 1 minute while the row keeps changing.

Each sync also holds a lock on its row in your default [cache](cache.md) store, so a slow sync that read the row earlier can't overwrite a newer one. A queued sync that finds its row locked goes back onto the queue and tries again for up to 10 minutes. Because the debounce and the lock live in the cache, use a shared store such as `database` or `redis` in production.

To change the debounce times, write a `src/config/search.rs` [configuration file](configuration.md#config-files):

```rust
// src/config/search.rs
use laravel::config::search::Search;
use laravel::config::{self, Env};
use laravel::time::ToSpan;

#[config::section]
fn search(env: &Env) -> Search {
    Search {
        debounce_for: 10.seconds().into(),
        max_wait: 2.minutes().into(),
        ..Search::from_env(env)
    }
}
```

Then add the file to `src/config/mod.rs`.

<a name="writes-that-skip-model-events"></a>
### Writes that skip model events

Writes through a query, such as `Post::query().filter(..).update()`, and `insert` and `upsert` don't dispatch [model events](models.md#events), so they don't sync. After such a write, pass the same query to `search::sync`:

```rust
use laravel::search;

Post::query()
    .filter(Post::author_id.eq(author.id))
    .update()
    .published(false)
    .await?;

search::sync(Post::query().filter(Post::author_id.eq(author.id))).await?;
```

`search::sync` also takes a model, such as `&post`, or a list of models. It syncs 500 rows at a time, and with `SEARCH_QUEUE=true` it dispatches a job for each 500 rows, which runs without the debounce.

<a name="pausing-syncing"></a>
### Pausing syncing

Sometimes you may need to write many rows without syncing each one, such as in a seeder that imports the whole table afterward. Wrap the writes in `search::without_syncing`:

```rust
use laravel::search;

search::without_syncing(async {
    // Create the posts...
    Ok::<_, laravel::Error>(())
})
.await?;
```

Other listeners of the model's events still run. `search::sync` still syncs inside `without_syncing`, because you call it on purpose.

<a name="importing-and-flushing"></a>
### Importing and flushing

When you make an existing model searchable, its rows aren't in the index yet. The `search:import` command adds every row that `indexed` returns, 500 at a time. Pass it the model's struct name or its index's name:

```shell
cargo run -- search:import Post
```

To start from an empty index, such as after you change which fields are marked, add `--fresh`. The `search:flush` command removes every row from a model's index:

```shell
cargo run -- search:import Post --fresh

cargo run -- search:flush Post
```

On the `database` engine both commands report that there's nothing to do.

<a name="testing"></a>
## Testing

To test code that searches or writes searchable models without depending on your database's full-text matching, call `search::fake()`. While the returned handle lives, syncs write to an index in memory, and searches answer from that index, matching the terms anywhere in each text field and applying the filters and orders. You may then assert what the index holds:

```rust
use laravel::model::create;
use laravel::search;
use laravel::testing::prelude::*;

#[laravel::test]
async fn publishing_a_post_makes_it_searchable(app: Application) -> laravel::Result<()> {
    let index = search::fake();
    let post = create!(Post { title: "Rust tips", published: false }).await?;
    index.assert_not_indexed(&post);

    app.post(format!("/posts/{}/publish", post.id)).await.assert_redirect();

    index.assert_indexed(&post);
    assert_eq!(Post::search("rust").keys().await?, [post.id]);

    Ok(())
}
```

`assert_nothing_indexed::<Post>()` checks that the index is empty, and `documents::<Post>()` returns the fields the index holds for each row, as JSON.

> [!NOTE]
> On MySQL and MariaDB, a full-text search doesn't find rows that the current transaction wrote until it commits. A test with [`refresh_database`](testing.md#refreshing-the-database) never commits, so a search there only finds a `full_text` match with `search::fake()` or on PostgreSQL.

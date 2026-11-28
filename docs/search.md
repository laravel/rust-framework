# Search

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Search engines](#search-engines)
    - [Creating indexes](#creating-indexes)
- [Making models searchable](#making-models-searchable)
    - [Marking fields](#marking-fields)
    - [Naming the index](#naming-the-index)
    - [Choosing which rows are searchable](#choosing-which-rows-are-searchable)
    - [Documents with other fields](#documents-with-other-fields)
- [Searching](#searching)
    - [Filtering and ordering](#filtering-and-ordering)
    - [Loading relationships](#loading-relationships)
    - [Pagination](#pagination)
    - [Empty searches](#empty-searches)
    - [How each engine matches](#how-each-engine-matches)
    - [Engine options](#engine-options)
- [Semantic search](#semantic-search)
    - [Embedding your models](#embedding-your-models)
    - [Searching by meaning](#searching-by-meaning)
    - [Hybrid search](#hybrid-search)
    - [Letting the engine embed](#letting-the-engine-embed)
- [Keeping the index in sync](#keeping-the-index-in-sync)
    - [Queueing syncs](#queueing-syncs)
    - [Writes that skip model events](#writes-that-skip-model-events)
    - [Pausing syncing](#pausing-syncing)
    - [Importing and flushing](#importing-and-flushing)
- [Custom engines](#custom-engines)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel adds full-text and semantic search to your [models](models.md). For example, a blog might let readers search posts by title and body while showing only published entries. You mark the fields a search should read on your model, and `Post::search("rust")` returns the matching posts, ready to filter, order, and paginate like any model query:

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

A handler then passes the reader's search terms to `Post::search` and returns a page of results:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true))
    .paginate(15)
    .await?;
```

By default, Laravel uses the `database` engine, which runs each search directly against the model's table using `LIKE` conditions and your database's full-text indexes. Because it requires no extra service and no separate copy of your data, it's the right choice for most applications.

When your application outgrows database search, such as when readers expect typo tolerance or a table holds millions of rows, you may switch to [Meilisearch](#meilisearch), [Typesense](#typesense), or [Turbopuffer](#turbopuffer) by changing your environment variables. These services keep a dedicated index of your searchable rows, and Laravel keeps that index [in sync](#keeping-the-index-in-sync) when your models change. Your model definitions and search queries stay the same across engines.

<a name="configuration"></a>
## Configuration

Search is an optional Cargo feature. Enable `search` on `laravel-rust` in your application's `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "0.1", features = ["database-postgres", "search"] }
```

Laravel reads your search settings from environment variables. The defaults work for most applications:

| Variable | Default | What it does |
| --- | --- | --- |
| `SEARCH_ENGINE` | `database` | Selects the search engine: `database`, `meilisearch`, `typesense`, `turbopuffer`, or `discard`. |
| `SEARCH_QUEUE` | `false` | Runs index syncs from a [queued job](#queueing-syncs) instead of during the request. |
| `SEARCH_PREFIX` | No prefix | Prepends text, such as `staging_`, to every index name and sync lock key so applications that share a search service or cache don't collide. |

<a name="search-engines"></a>
### Search engines

The `database` engine searches PostgreSQL, MySQL, MariaDB, and SQLite directly and needs no extra environment variables. When you want to disable indexing and searching, such as on a staging server that shares production's database, set `SEARCH_ENGINE=discard`. The `discard` engine stores nothing, finds nothing, and never calls your [embedder](#embedding-your-models).

To use a dedicated search service, set `SEARCH_ENGINE` along with that service's credentials in your `.env` file.

<a name="meilisearch"></a>
#### Meilisearch

[Meilisearch](https://www.meilisearch.com) is an open-source search engine that you may self-host or run on Meilisearch Cloud. Set `SEARCH_ENGINE`, your server URL, and your master or API key:

```ini
SEARCH_ENGINE=meilisearch
MEILISEARCH_HOST=http://127.0.0.1:7700
MEILISEARCH_KEY=masterKey
```

`MEILISEARCH_HOST` defaults to `http://localhost:7700`. You may leave `MEILISEARCH_KEY` unset for a local server started without a master key.

<a name="typesense"></a>
#### Typesense

[Typesense](https://typesense.org) is an open-source search engine that you may self-host or run on Typesense Cloud. Set `SEARCH_ENGINE` along with your server's host, port, protocol, and API key:

```ini
SEARCH_ENGINE=typesense
TYPESENSE_HOST=localhost
TYPESENSE_PORT=8108
TYPESENSE_PROTOCOL=http
TYPESENSE_API_KEY=xyz
```

`TYPESENSE_HOST` defaults to `localhost`, `TYPESENSE_PORT` defaults to `8108`, and `TYPESENSE_PROTOCOL` defaults to `http`.

<a name="turbopuffer"></a>
#### Turbopuffer

[Turbopuffer](https://turbopuffer.com) is a hosted search engine built on object storage. Set `SEARCH_ENGINE`, your API key, and your region if it differs from the default `gcp-us-central1`:

```ini
SEARCH_ENGINE=turbopuffer
TURBOPUFFER_API_KEY=your-api-key
TURBOPUFFER_REGION=gcp-us-central1
```

<a name="creating-indexes"></a>
### Creating indexes

Meilisearch, Typesense, and Turbopuffer each require an index per searchable model with settings that declare which fields to search, filter, and sort. Laravel derives those settings from your [field marks](#marking-fields). Run `search:index` after deploying, or whenever you change a model's marks, to create missing indexes and bring their settings up to date:

```shell
laravel search:index
```

The command prints ``Index `posts` created.`` for a new index, ``Index `posts` updated.`` when it changed an index's settings, and ``Index `posts` is up to date.`` when an index already matches your marks. It waits until the engine finishes applying the new settings, so searches that run right after a deploy use them. Running the command again changes nothing, so you may run it on every deploy before `search:import`.

To create or update a single model's index, pass its struct name or its index name:

```shell
laravel search:index Post
```

You may pass the index name with or without `SEARCH_PREFIX`. With a prefix of `staging_`, both `laravel search:index staging_posts` and `laravel search:index posts` match `Post`. Typesense and Turbopuffer also create a missing index on the first write, while Meilisearch rejects filters and sorts until `search:index` pushes its settings. On the `database` and `discard` engines, which keep no indexes, `search:index` reports that there's no index to create, and `search:delete-index` reports that there's no index to delete for any name, so a deploy script that deletes an old index runs in every environment.

A search of an index that doesn't exist finds nothing rather than failing, so a page keeps working before its first import. If searches on a new server find nothing at all, check that its `SEARCH_PREFIX` matches the prefix you created the indexes with.

Some changes can't be made to an index that already holds documents. For example, Typesense refuses to turn a text field into a number when you change a field's type. When the engine refuses a change, `search:index` fails with the engine's reason and the commands that rebuild the index:

```text
Typesense can't change index `posts` in place: the type of `rank` changes from `string` to `int64`; run `search:delete-index posts`, then `search:index` and `search:import Post`
```

To delete an index along with all of its documents and settings, such as after renaming an index with `searchable(index = "..")`, run `search:delete-index` with the model's name or the index's name. `SEARCH_PREFIX` is added automatically unless the name already starts with it:

```shell
laravel search:delete-index Post
laravel search:delete-index old_posts
```

If a model's index doesn't exist yet, the command reports that there is nothing to delete. On Meilisearch, Typesense, and Turbopuffer, a name that matches neither a searchable model nor an existing index, such as a mistyped `Posts`, fails with an error that lists your searchable models.

<a name="making-models-searchable"></a>
## Making models searchable

To make a model searchable, add `searchable` to its `#[model(..)]` attribute, mark the fields that searches read with `#[search]`, and implement `Searchable`. Every method on `Searchable` has a default implementation, so an empty block is enough to start:

```rust
// src/models/post.rs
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

<a name="marking-fields"></a>
### Marking fields

A search reads only the fields you mark, so unmarked columns such as `stripe_customer_id` stay out of your index. A bare `#[search]` matches the search terms anywhere in a field, which fits short text such as a title or a name where readers may type any part of it.

Other text fields benefit from a different match strategy. For example, an email address should match from its start so `taylor@` finds `taylor@laravel.com` while `aylor` doesn't, and a long bio or article body should use a full-text index so the database finds words without scanning every character:

```rust
use laravel::model::model;
use laravel::search::Searchable;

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

impl Searchable for User {}
```

Filtering and ordering also require marks, because a search can only filter and order on fields that the index tracks. Mark a field `filter` to filter on it and `sort` to order by it. A single field may carry both:

```rust
#[search(filter, sort)]
pub created_at: Timestamp,
```

A text field may also be filterable or sortable. Write `text` beside `filter` or `sort` when a field should both match search terms and allow filtering, such as a category that readers search by typing or pick from a dropdown:

```rust
#[search(text, filter)]
pub category: String,
```

Each field mark controls how the index treats that field:

| Mark | The field is |
| --- | --- |
| `#[search]` or `#[search(text)]` | Text that matches when it contains the terms anywhere. |
| `#[search(prefix)]` | Text that matches when it starts with the terms, such as an email address or slug. |
| `#[search(full_text)]` | Long text that matches by word through a full-text index. |
| `#[search(weight = 3)]` | Text whose matches rank higher than lighter fields on engines that rank by weight. |
| `#[search(filter)]` | A value that a search may filter on. |
| `#[search(sort)]` | A value that a search may order by. |
| `#[search(embedding, dimensions = 1536)]` | The row's vector embedding, for [semantic search](#semantic-search). |

On the `database` engine, a `full_text` field requires a full-text index on PostgreSQL, MySQL, and MariaDB. Create it in the table's migration with [`table.full_text`](schema.md#creating-indexes):

```rust
table.text("body");
table.full_text(["body"]);
```

SQLite has no full-text index that Laravel creates, so on SQLite a `full_text` field matches terms anywhere in its text, as `#[search]` does. Creating a full-text index on SQLite fails, so if your migrations also run on SQLite, such as in tests, add the index only on the other databases:

```rust
use laravel::db::Driver;

tx.schema()
    .create("posts", |table| {
        table.id();
        table.string("title");
        table.text("body");
        if tx.driver() != Driver::Sqlite {
            table.full_text(["body"]);
        }
    })
    .await?;
```

Text marks apply to `String` fields. Putting `#[search]` on another type, such as a `bool`, produces a compile error suggesting `filter` or `sort` instead. The one exception is the primary key: marking an integer, UUID, or ULID key with `#[search]` lets a search for `42` find the row whose ID is 42, on every engine. The key matches only when the whole search is the key, so `4` doesn't find row 42, the first characters of a UUID don't find its row, and `42 compiler` doesn't find row 42 by its key. The key matches in any spelling its type accepts, such as a UUID in upper case or without its hyphens. The key is always stored in the index, and a search may filter on it without a `filter` mark.

<a name="naming-the-index"></a>
### Naming the index

By default, each searchable model's index is named after its table, with `SEARCH_PREFIX` in front. On the `database` engine, the index is the table itself. If you'd like a different index name, such as when two models share one table, pass `index` to `searchable`:

```rust
#[model(searchable(index = "articles"))]
pub struct Post {
    // ...
}
```

<a name="choosing-which-rows-are-searchable"></a>
### Choosing which rows are searchable

By default, every row in the model's table is searchable. When only some rows should appear in search results, such as published posts and never drafts, implement `indexed` on `Searchable`. It receives the model's query and narrows it. Every search, sync, and import starts from the query it returns:

```rust
use laravel::db::Builder;
use laravel::search::Searchable;

impl Searchable for Post {
    fn indexed(query: Builder<Self>) -> Builder<Self> {
        query.filter(Post::published.eq(true))
    }
}
```

Because `indexed` uses an ordinary model query, it supports any condition, including relationship conditions and eager loading with `with`. For example, a forum might only make threads with at least one reply searchable. A relationship's `exists` condition comes from the `Relation` trait, so import it in the model's file:

```rust
use laravel::db::Builder;
use laravel::model::Relation;
use laravel::search::Searchable;

impl Searchable for Post {
    fn indexed(query: Builder<Self>) -> Builder<Self> {
        query.filter(Post::comments.exists())
    }
}
```

<a name="documents-with-other-fields"></a>
### Documents with other fields

Sometimes a search needs a value that lives outside the model's table, such as the name of a post's author, so that searching for `taylor` finds Taylor's posts. Define a document struct instead of marking fields on the model itself.

Derive `search::Document` on the struct, add the same `#[search]` marks to its fields, and implement `From<&Post>` to build it. Then name the struct in `#[model(searchable(document = PostDocument))]` and eager-load the relationship in `indexed` so every sync reads each post's author:

```rust
use laravel::db::Builder;
use laravel::model::{BelongsTo, model};
use laravel::search::{self, Searchable};

use crate::models::User;

#[model(searchable(document = PostDocument))]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: String,
    #[belongs_to]
    pub user: BelongsTo<User>,
}

#[derive(search::Document)]
pub struct PostDocument {
    #[search(weight = 3)]
    title: String,
    #[search]
    body: String,
    #[search(text, filter)]
    author: String,
}

impl From<&Post> for PostDocument {
    fn from(post: &Post) -> Self {
        PostDocument {
            title: post.title.clone(),
            body: post.body.clone(),
            author: post.user.name.clone(),
        }
    }
}

impl Searchable for Post {
    fn indexed(query: Builder<Self>) -> Builder<Self> {
        query.with(Post::user)
    }
}
```

Because `author` is a document field rather than a column on `Post`, filter on it with `db::col`:

```rust
use laravel::db;

let posts = Post::search("rust")
    .filter(db::col("author").eq("Taylor"))
    .get()
    .await?;
```

A model with a document struct marks every field a search reads on the document, including the key. For example, to let a search for a ticket's UUID find the ticket, add the key to the document and mark it `#[search]`. A filter on the key still compares the model's `id` field, so it takes a `Uuid`:

```rust
use laravel::model::model;
use laravel::search::{self, Searchable};
use laravel::str::Uuid;

#[model(searchable(document = TicketDocument))]
pub struct Ticket {
    pub id: Uuid,
    pub title: String,
}

#[derive(search::Document)]
pub struct TicketDocument {
    #[search]
    id: Uuid,
    #[search]
    title: String,
}

impl From<&Ticket> for TicketDocument {
    fn from(ticket: &Ticket) -> Self {
        TicketDocument {
            id: ticket.id,
            title: ticket.title.clone(),
        }
    }
}

impl Searchable for Ticket {}
```

A document's `From` implementation can read any column on the model, so every update to the post triggers a sync. To sync only when the columns the document reads change, override [`needs_reindex`](#keeping-the-index-in-sync).

A document that reads a related model goes stale when that model changes. For example, renaming a user doesn't update the `author` of their posts' documents, because the write touched the `users` table. After saving the user, sync their posts:

```rust
use laravel::model::update;
use laravel::search;

update!(user { name: "Taylor Otwell" }).await?;

search::sync(Post::query().filter(Post::user_id.eq(user.id))).await?;
```

The `database` engine queries the model's table directly, so it matches only document text fields that are also columns of that table, such as `title` and `body` above. Filtering or ordering on a non-column document field such as `author` fails on the `database` engine with an error naming the field.

<a name="searching"></a>
## Searching

Adding `searchable` gives your model a `search` method. Pass it the terms to look for, then call `get` to run the search and receive the matching models. For example, this handler reads the `q` query parameter and returns the matching posts as JSON:

```rust
use laravel::prelude::*;

use crate::models::Post;

pub async fn index(request: Request) -> laravel::Result<Json<Vec<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = Post::search(terms).get().await?;

    Ok(Json(posts))
}
```

Besides `get`, you may fetch only the best match, cap the number of results, or retrieve only the matching primary keys without loading the models:

```rust
let post = Post::search("rust").first().await?;

let posts = Post::search("rust").limit(5).get().await?;

let ids = Post::search("rust").keys().await?;
```

`first` returns `Option<Post>`, which is `None` when no row matches. On Meilisearch, Typesense, and Turbopuffer, calling `get` without `limit` returns at most the first 1,000 results, while the `database` engine returns every match. To browse more than 1,000 results, [paginate](#pagination) the search.

`Post::search` returns a `laravel::search::Query<Post>`. If several handlers add the same filters to their searches, such as a public search page and an admin page that both search only published posts, you may write a function that takes and returns that type:

```rust
use laravel::search::Query;

use crate::models::Post;

fn published(search: Query<Post>) -> Query<Post> {
    search.filter(Post::published.eq(true))
}
```

<a name="filtering-and-ordering"></a>
### Filtering and ordering

A search accepts the same filter conditions and order clauses as a model query. For example, an archive search box might show only published posts, newest first:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true))
    .latest(Post::created_at)
    .get()
    .await?;
```

You may also call `order_by` with an explicit direction, such as `Post::created_at.desc()`, or `oldest`.

Some filters apply only when the reader asks for them, such as a category picked from a dropdown beside the search box. Instead of building the search in several steps, pass the optional value to `when_some`. Laravel applies the filter only when the value is `Some`, and passes it the value inside. If `Post` has a `category` field marked `#[search(filter)]`, a handler might filter on the `category` query parameter only when the request has one:

```rust
use laravel::prelude::*;

use crate::models::Post;

pub async fn index(request: Request) -> laravel::Result<Json<Vec<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = Post::search(terms)
        .when_some(request.query("category"), |search, category| {
            search.filter(Post::category.eq(category))
        })
        .get()
        .await?;

    Ok(Json(posts))
}
```

`when` does the same for a `bool`, such as `.when(only_published, |search| search.filter(Post::published.eq(true)))`. Both work on [semantic and hybrid searches](#semantic-search) too.

A filter must compare either a field marked `filter` or the model's key against a value. Supported comparisons are `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `between`, `is_in`, `is_not_in`, `is_null`, and `is_not_null`, combined with `&`, `|`, and `!`. An order must name a field marked `sort` or the model's key. Any other filter or order fails when the search runs with an error naming the mark to add, even on the `database` engine, so searches that work locally keep working on a dedicated search service. For example, filtering on an unmarked `views` field fails with:

```text
a search of `Post` can't filter on `views`, which isn't marked `#[search(filter)]`; add `filter` to the `#[search(..)]` of `Post`'s `views` field
```

Conditions that only SQL can evaluate, such as `like`, a relationship's `has`, and `db::raw!`, also fail with an error listing the supported comparisons. To narrow searchable rows with a SQL condition, put it in [`indexed`](#choosing-which-rows-are-searchable) instead.

Two engines have their own limits on filtering and ordering:

- Typesense stores each row's key as the document's text `id`. A search on Typesense may filter the key only with `eq`, `ne`, `is_in`, and `is_not_in`, and can't order by the key. Mark another field `sort`, such as `created_at`, and order by that field instead.
- Typesense can't filter on whether a field has a value, so `is_null` and `is_not_null` fail there. It also can't leave rows without a value out of `ne` and `is_not_in` on an optional text field, as SQL does, so those fail too. Filter an optional text field with `eq` or `is_in`, or make the field required.
- Typesense compares only numbers, timestamps, and dates with `lt`, `le`, `gt`, `ge`, and `between`. A range of a text field, such as `Post::category.lt("m")`, fails there, while the `database` engine and Meilisearch compare the text.
- Turbopuffer ranks a query either by text relevance or by one field, never both, and every search has terms. Calling `order_by`, `latest`, or `oldest` on Turbopuffer fails with an error explaining why. Let Turbopuffer rank results by relevance, or use a model query when you need rows in a fixed order.

Rows without a value in the field you order by come in a different place on each engine. PostgreSQL puts them last in an ascending order and first in a descending one. MySQL, MariaDB, and SQLite do the reverse, and Meilisearch and Typesense put them last in both. If the order of those rows matters, such as posts that were never published in a list ordered by `published_at`, order by a field that always has a value.

<a name="loading-relationships"></a>
### Loading relationships

When your results need related models, such as each post's author, call `with`. It [eager-loads the relationships](model-relationships.md#eager-loading) onto the returned models as a model query's `with` does:

```rust
let posts = Post::search(terms)
    .with(Post::author)
    .get()
    .await?;
```

To eager-load a relationship on every search of the model, call `with` inside [`indexed`](#choosing-which-rows-are-searchable).

<a name="pagination"></a>
### Pagination

To paginate search results, call `paginate` or `simple_paginate`. Both return the same [paginators](pagination.md) as a model query, and their page links keep the request's entire query string, so page 2 of `/posts?q=rust` links to `/posts?q=rust&page=2`:

```rust
use laravel::pagination::Paginator;
use laravel::prelude::*;

use crate::models::Post;

pub async fn index(request: Request) -> laravel::Result<Json<Paginator<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = Post::search(terms)
        .filter(Post::published.eq(true))
        .paginate(15)
        .await?;

    Ok(Json(posts))
}
```

`paginate` counts every matching row so it can display the total number of pages. If you only need previous and next links, call `simple_paginate` to skip the count.

Meilisearch and Turbopuffer return at most the first 10,000 results of a text search, so `paginate` stops there.

<a name="empty-searches"></a>
### Empty searches

Every search requires terms. Running a search whose terms are empty or contain only whitespace fails with an error. When a handler returns that error, Laravel responds with a `422` status and the message "Enter something to search for.", which is written for the reader rather than for you.

When a search box may be empty, such as on a visitor's first visit to an index page, check the query string before calling `Post::search`. For example, this handler lists the newest posts until the reader enters a query. A search's page links keep the request's whole query string, so the listing calls `with_query_string` to keep its links the same:

```rust
use laravel::pagination::Paginator;
use laravel::prelude::*;

use crate::models::Post;

pub async fn index(request: Request) -> laravel::Result<Json<Paginator<Post>>> {
    let terms = request.query("q").unwrap_or_default();

    let posts = if terms.trim().is_empty() {
        Post::query()
            .latest(Post::created_at)
            .paginate(15)
            .await?
            .with_query_string()
    } else {
        Post::search(terms).paginate(15).await?
    };

    Ok(Json(posts))
}
```

The `422` response has no field errors, so a form doesn't show it beside the search box. If your search box is a form, such as an Inertia page that submits `q`, validate `q` before searching. Laravel then sends the reader back to the form with the error under the search box, as it does for any [validation](validation.md) failure:

```rust
use laravel::inertia::{self, Page, props};
use laravel::validation::Valid;

use crate::models::Post;

#[laravel::input]
#[validate(anyone)]
pub struct SearchPosts {
    #[validate(required, max_length = 100)]
    q: String,
}

pub async fn search(Valid(input): Valid<SearchPosts>) -> laravel::Result<Page> {
    let posts = Post::search(input.q).paginate(15).await?;

    Ok(inertia::render("Posts/Search", props! { posts }))
}
```

<a name="how-each-engine-matches"></a>
### How each engine matches

Your searches run unchanged across every engine, but each engine decides which rows match and how to rank them. After switching engines, the same search may return a few extra posts or order the same posts differently:

- The `database` engine matches a row when every word in the search terms matches at least one text column, in any order and ignoring case. Searching for "tomato soup" or "soup tomato" finds both a post titled "Tomato soup" and a post titled "Soup" whose body mentions "tomato", but not a post about "tomato sauce". Without an explicit order, PostgreSQL, MySQL, and MariaDB put the best `full_text` matches first and break ties newest key first. SQLite sorts every match newest key first.
- Meilisearch tolerates typos and matches the last word as a prefix, so "bread" may also find "breakfast". By default it uses the `last` matching strategy: when no post contains every word, it drops trailing words until posts match, so "tomato soup" may also find "tomato sauce". To require every word, pass `options(json!({ "matchingStrategy": "all" }))`.
- Typesense matches every word as a prefix and tolerates typos. When no post contains every word, it drops words until some posts match. A search for `*` matches every post.
- Turbopuffer ranks posts that contain any of the words by BM25 score. It matches the last word as a prefix, so "carb" finds "carbonara", but it doesn't tolerate typos, so "carbonra" finds nothing.

On the `database` engine, text matches that tie in relevance come newest key first. On Meilisearch, Typesense, and Turbopuffer, tied text matches come in the engine's own order.

Each database also compares text in its own way. PostgreSQL matches English word stems in `full_text` fields, so "cooking" also finds "cooked". MySQL and MariaDB ignore accents, so "cafe" finds "café". SQLite ignores case only for ASCII letters, so "ZÜRICH" doesn't find "Zürich". The databases also rank `full_text` matches differently, so the best matches may come in another order after you move between them.

<a name="engine-options"></a>
### Engine options

Each search service offers settings that Laravel doesn't wrap, such as Meilisearch's `matchingStrategy` or Typesense's `num_typos`. Pass them to `options` as JSON, and Laravel merges them into the outgoing request:

```rust
use serde_json::json;

let posts = Post::search(terms)
    .options(json!({ "matchingStrategy": "all" }))
    .get()
    .await?;
```

When you need more of the engine's response than the loaded models, such as Meilisearch's highlighted snippets, call `raw` instead of `get`. It returns the engine's full JSON response as a `serde_json::Value`:

```rust
use serde_json::json;

let response = Post::search(terms)
    .options(json!({ "attributesToHighlight": ["title"] }))
    .raw()
    .await?;
```

Typesense's hits hold only each post's `id` unless you name more fields with `include_fields`, such as `options(json!({ "include_fields": "id,title" }))`.

A hybrid search sends a text query and a semantic query together, so `raw` returns their answers under `results`, the text answers first. Meilisearch and Turbopuffer answer each query once, so on them a hybrid `raw` holds two answers:

```rust
let response = Post::search(terms).hybrid().raw().await?;

let text_hits = &response["results"][0]["hits"];
let semantic_hits = &response["results"][1]["hits"];
```

Typesense answers each query in four pages of 250 hits, so its hybrid `raw` holds eight answers: the four text pages, then the four semantic pages.

An option with the same name as a parameter Laravel sets replaces Laravel's value, with two exceptions. An engine's filter option, which is Meilisearch's `filter`, Typesense's `filter_by`, or Turbopuffer's `filters`, joins the search's own filters with `and`, so an option can never widen a search past a filter such as a tenant's. And Laravel pages every search itself, so a search whose options set `page`, `hitsPerPage`, `per_page`, `offset`, `limit`, or `top_k` fails when it runs. Size the results with `limit` or `paginate` instead.

On Typesense, a `query_by` option chooses which fields to search. Laravel's `query_by_weights`, `prefix`, and `num_typos` name Laravel's fields, so Laravel leaves them out unless your options set them too.

The `database` engine sends no HTTP request, so it ignores `options` and fails if you call `raw`. A filter passed in `options` doesn't narrow a search there either. The paging options are the exception: a search whose options set `limit` or `page` fails on every engine, the `database` engine included, so the search fails in your tests too. To combine conditions in a way that works on every engine, pass them to `filter` and group them with `|` and `&`. For example, this search finds published posts in either of two categories:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true) & (Post::category.eq("rust") | Post::category.eq("go")))
    .get()
    .await?;
```

<a name="semantic-search"></a>
## Semantic search

A text search finds posts that contain the reader's words, but readers often describe what they want in different words. Someone typing "pasta recipes" wants your post titled "How I make carbonara" even though it never uses the word "pasta".

Semantic search matches posts by meaning. An embedding model converts each post's text into an embedding, a list of numbers that places texts with similar meanings close together, and each search compares the reader's terms against the stored embeddings.

<a name="embedding-your-models"></a>
### Embedding your models

Laravel stores each model's embedding in a vector column on its table. Add the column in a migration with the number of dimensions your embedding model produces, such as 1,536 for OpenAI's `text-embedding-3-small`. Make the column nullable because a post has no embedding until Laravel embeds it:

```rust
table.vector("embedding", 1536).nullable();
```

On PostgreSQL, a semantic search of a large table runs faster with a vector index. Chain `.index()` on the column to add an HNSW index, and keep the column nullable. Other databases may not support an index on this column. To learn more, check out the [schema builder guide's section on vector columns](schema.md#vector-columns):

```rust
table.vector("embedding", 1536).nullable().index();
```

Next, add an `Option<Vector>` field to your model and mark it with `embedding` and the matching dimension count:

```rust
use laravel::db::Vector;
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable)]
pub struct Post {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search(full_text)]
    pub body: String,
    #[search(embedding, dimensions = 1536)]
    pub embedding: Option<Vector>,
}

impl Searchable for Post {}
```

A model that uses a [document struct](#documents-with-other-fields) keeps its embedding field on the model too, because Laravel stores each embedding in the model's table column. The embedding field is the only `#[search]` mark on that model, while the document struct holds the remaining field marks:

```rust
use laravel::db::Vector;
use laravel::model::{BelongsTo, model};

use crate::models::User;

#[model(searchable(document = PostDocument))]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: String,
    #[search(embedding, dimensions = 1536)]
    pub embedding: Option<Vector>,
    #[belongs_to]
    pub user: BelongsTo<User>,
}
```

Laravel doesn't call an embedding provider itself, so your application registers an embedder function that takes a `Vec<String>` and returns one `Vector` per input text in the same order. API clients such as this one live in `src/services/`. For example, this `embed` function in `src/services/openai.rs` calls OpenAI's embeddings API:

```rust
// src/services/openai.rs
use laravel::db::Vector;
use laravel::http::client;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Embeddings {
    data: Vec<Embedding>,
}

#[derive(Deserialize)]
struct Embedding {
    embedding: Vector,
}

pub async fn embed(api_key: String, texts: Vec<String>) -> laravel::Result<Vec<Vector>> {
    let response: Embeddings = client::post("https://api.openai.com/v1/embeddings")
        .token(&api_key)
        .json(json!({ "model": "text-embedding-3-small", "input": texts }))
        .ensure_successful()
        .await?
        .json()?;

    Ok(response.data.into_iter().map(|data| data.embedding).collect())
}
```

Read your `OPENAI_API_KEY` through a [custom configuration section](configuration.md#your-own-config-sections) and register the embedder with `app.search().embed_with` in `src/app.rs`:

```rust
// src/config/services.rs
use laravel::config::Section;

#[derive(Clone, Section)]
pub struct OpenAi {
    #[env("OPENAI_API_KEY", required)]
    pub api_key: String,
}
```

```rust
// src/app.rs
use crate::config::services::OpenAi;
use crate::services::openai;

// ...

.with_services(|app| {
    let api_key = app.config().section::<OpenAi>().api_key.clone();

    app.search()
        .embed_with(move |texts| openai::embed(api_key.clone(), texts));
})
```

Once registered, Laravel embeds a post whenever it [syncs](#keeping-the-index-in-sync), at most 100 posts per call, and saves each embedding to the `embedding` column with a query that doesn't trigger another sync. That includes the `database` engine, which maintains no separate index but still embeds posts after `create!` and after any `update!` that changes a marked field. To embed posts that already exist in your database, run [`search:import`](#importing-and-flushing).

By default, Laravel embeds only the text fields marked for search: the model's fields marked `#[search]`, `prefix`, `full_text`, or `weight`, or the text fields of its [document struct](#documents-with-other-fields), such as an author's name. It joins the ones that aren't empty with blank lines. A field you don't mark, such as a password hash, is never embedded or sent to the index. If you want to embed different text, such as only the title when a post body exceeds your embedding model's token limit, implement `embedding_input`. Because Laravel can't tell which columns `embedding_input` reads, returning `Some` causes the model to sync on every update:

```rust
use laravel::search::Searchable;

impl Searchable for Post {
    fn embedding_input(&self) -> Option<String> {
        Some(self.title.clone())
    }
}
```

When the text to embed is blank, Laravel skips calling your embedder and stores `NULL`, so semantic searches don't return that post.

On the `database` engine, semantic search requires PostgreSQL with the pgvector extension or MariaDB 11.7 or later. On Meilisearch, Typesense, and Turbopuffer, run `search:index` after adding the embedding mark so the index includes the vector field, then run `search:import` to send your posts' embeddings to the index.

<a name="searching-by-meaning"></a>
### Searching by meaning

Call `semantic` to rank posts by how close their stored embedding is to the embedding of the reader's terms, most similar first. Laravel embeds the terms when the search runs and doesn't match the post's text directly, so "pasta recipes" finds the carbonara post:

```rust
let posts = Post::search("pasta recipes")
    .semantic()
    .limit(10)
    .get()
    .await?;
```

Closeness is measured by cosine similarity, where 1 represents identical meaning and values fall toward 0 for unrelated text. By default, a semantic search keeps posts whose similarity is at least `0.6` and puts equally similar posts newest key first on every engine. Pass `min_similarity` to tighten or relax that cutoff:

```rust
let posts = Post::search(terms)
    .semantic()
    .min_similarity(0.75)
    .paginate(15)
    .await?;
```

Because each embedding model distributes cosine similarity scores differently, you may need to tune `min_similarity` for your model. For example, Typesense's built-in `ts/all-MiniLM-L12-v2` often scores even closely related posts below `0.56`, so the `0.6` default returns nothing there, while `BAAI/bge-small-en-v1.5` scores most posts between `0.47` and `0.74`. Scores also vary with your text. In one set of short posts, Turbopuffer's `nvidia/nemotron-3-embed-8b` scored the right post between `0.44` and `0.56` and the wrong ones between `0.06` and `0.28`, and OpenAI's `text-embedding-3-small` rarely scores a post above `0.54`. Short texts score lower than long ones. In a set of one-sentence tips, `nvidia/nemotron-3-embed-8b` scored the right tip between `0.20` and `0.35` and the wrong ones between `0.07` and `0.17`, so a cutoff of `0.4` returned nothing. Measure your own data: run a few sample queries with a low threshold, inspect where irrelevant posts begin, and pass a cutoff above that point:

```rust
let posts = Post::search(terms)
    .semantic()
    .min_similarity(0.4)
    .paginate(15)
    .await?;
```

On Meilisearch and Turbopuffer, a semantic search evaluates at most the first 1,000 matches, so pages past them are empty.

Filters, `with`, `limit`, and pagination work as they do in a text search. Because similarity determines the order, calling `order_by`, `latest`, or `oldest` after `semantic` doesn't compile, and adding an order before `semantic` fails at runtime with an error naming the conflict. A semantic search still requires terms, so handle an empty search box before calling `Post::search`, as [empty searches](#empty-searches) describes.

<a name="hybrid-search"></a>
### Hybrid search

A semantic search can miss a post that contains an exact keyword or product code, while a text search misses posts that express the same idea in different words. Calling `hybrid` combines both: Laravel takes the first 1,000 text matches and the first 1,000 semantic matches and merges their rankings so posts that score well in both appear first:

```rust
let posts = Post::search(terms).hybrid().paginate(15).await?;
```

Text and semantic rankings carry equal weight by default. If meaning should weigh more heavily, such as in a help center where readers rarely guess your exact terminology, call `weights` with the text weight followed by the semantic weight:

```rust
let posts = Post::search(terms)
    .hybrid()
    .weights(1.0, 2.0)
    .paginate(15)
    .await?;
```

`min_similarity` sets the minimum similarity for the semantic half of a hybrid search, so a post that matches neither the reader's words nor their meaning never appears. A hybrid search returns at most 1,000 results, so pages beyond them are empty.

If the model's key is [marked `#[search]`](#marking-fields) and the reader searches for a key, such as an order number pasted into a help center, the row with that key comes first, followed by the semantic matches. An embedding of the bare number means nothing to the model, so without this rule the row could rank below unrelated posts.

On every engine, Laravel fuses the two rankings by each post's position. Because each engine ranks text matches differently, as [how each engine matches](#how-each-engine-matches) describes, hybrid ordering can still vary across engines.

<a name="letting-the-engine-embed"></a>
### Letting the engine embed

If you prefer not to call an embedding provider from your application, Meilisearch, Typesense, and Turbopuffer can generate embeddings for your documents and search terms themselves. Leave out the embedding field and `embed_with`, and configure the engine's embedding variable instead. `semantic` and `hybrid` then work as usual, and Laravel ignores `embedding_input`. If a model has an embedding field while the engine's embedding variable is set, Laravel embeds that model with your embedder and stores the embeddings in its column, and the engine doesn't embed it.

On **Typesense**, set `TYPESENSE_EMBEDDING_MODEL` to a model Typesense supports, such as its built-in `ts/all-MiniLM-L12-v2`, then run `laravel search:index`. The command adds an `embedding` field that Typesense computes from your model's text fields:

```ini
TYPESENSE_EMBEDDING_MODEL=ts/all-MiniLM-L12-v2
```

On **Turbopuffer**, set `TURBOPUFFER_EMBEDDING_MODEL` to one of [Turbopuffer's embedding models](https://turbopuffer.com/docs/embedding) available in your region. Laravel writes each post's text fields, joined with blank lines, to an `embedding_input` attribute that Turbopuffer embeds. Because Turbopuffer bills per embedded token, run `laravel search:import` once to embed existing rows rather than on every deploy:

```ini
TURBOPUFFER_EMBEDDING_MODEL=nvidia/nemotron-3-embed-8b
```

On **Meilisearch**, set `MEILISEARCH_EMBEDDING_SOURCE` to `huggingFace` for a model that Meilisearch runs itself, or to `openAi`, and name the model in `MEILISEARCH_EMBEDDING_MODEL`. An OpenAI model also needs `MEILISEARCH_EMBEDDING_API_KEY`, the OpenAI API key that Meilisearch embeds with:

```ini
MEILISEARCH_EMBEDDING_SOURCE=huggingFace
MEILISEARCH_EMBEDDING_MODEL=BAAI/bge-small-en-v1.5
```

```ini
MEILISEARCH_EMBEDDING_SOURCE=openAi
MEILISEARCH_EMBEDDING_MODEL=text-embedding-3-small
MEILISEARCH_EMBEDDING_API_KEY=sk-...
```

Then run `laravel search:index`, which adds an embedder named `laravel` to each searchable model's index. The embedder embeds the model's text fields, in the order the model declares them, joined with blank lines, and Meilisearch embeds at most the first 400 bytes of that text. When you change the source, the model, or the marked text fields, Meilisearch embeds every post again, which an OpenAI model bills for, so `search:index` only updates the embedder when one of them changed. Changing only the API key doesn't embed the posts again. If you later unset `MEILISEARCH_EMBEDDING_SOURCE`, the next `search:index` removes the `laravel` embedder from each index.

If you'd like to configure the embedder in code, such as to read the API key from a secret store, set `MeilisearchEmbedder::HuggingFace { model }` or `MeilisearchEmbedder::OpenAi { model, api_key }` as the `embedder` of the Meilisearch engine in `src/config/search.rs`:

```rust
// src/config/search.rs
use laravel::config::search::{EngineConfig, MeilisearchEmbedder, MeilisearchEngine, Search};
use laravel::config::{self, Env};

#[config::section]
fn search(env: &Env) -> Search {
    Search {
        engine: EngineConfig::Meilisearch(MeilisearchEngine {
            embedder: Some(MeilisearchEmbedder::HuggingFace {
                model: "BAAI/bge-small-en-v1.5".into(),
            }),
            ..MeilisearchEngine::from_env(env)
        }),
        ..Search::from_env(env)
    }
}
```

If you'd rather set up the embedder in each index's settings yourself, such as one with a custom `documentTemplate`, as [Meilisearch's AI-powered search guide](https://www.meilisearch.com/docs/capabilities/hybrid_search/getting_started) describes, set `MEILISEARCH_EMBEDDER` to its name instead, which is `MeilisearchEmbedder::Named` in code. Laravel then searches with that embedder and never changes its settings. Setting both `MEILISEARCH_EMBEDDER` and `MEILISEARCH_EMBEDDING_SOURCE` stops your application from starting:

```ini
MEILISEARCH_EMBEDDER=posts
```

Running a semantic search on a model that has neither an embedding field nor the engine's embedding variable fails with an error naming both ways to configure embeddings.

<a name="keeping-the-index-in-sync"></a>
## Keeping the index in sync

Dedicated search engines store a copy of each searchable row, so Laravel keeps that copy up to date automatically. Whenever your application calls `create!`, `update!`, `delete`, or `destroy` on a searchable model, Laravel syncs the row after the write's [database transaction](database.md#transactions) commits. If a transaction rolls back, nothing syncs.

Typesense and Turbopuffer reflect a synced write as soon as it returns. Meilisearch applies writes asynchronously in the background, so a new or updated post may take a moment to appear in search results after the write completes.

Each sync re-reads the row through [`indexed`](#choosing-which-rows-are-searchable). If `indexed` still returns the row, Laravel sends its marked fields to the index. If it doesn't, such as when a post is unpublished or deleted, Laravel removes the row from the index.

An update syncs only when it changes a marked field, the primary key, or a column that `indexed` filters on. Updating an unmarked column such as a view count skips syncing, while unpublishing a post syncs right away. If a sync depends on another column, such as a foreign key read through a relationship, override `needs_reindex`:

```rust
use laravel::model::Changes;
use laravel::search::Searchable;

impl Searchable for Post {
    fn needs_reindex(changes: &Changes<Self>) -> bool {
        changes.has(Post::title) || changes.has(Post::author_id)
    }
}
```

If the search engine fails during a sync, such as when the search service is unreachable, the database write still succeeds because the row is already saved. Instead of failing the write, Laravel [reports](errors.md#reporting-errors) the sync error with the model name and key, and `create!`, `update!`, `delete`, or the surrounding transaction returns as usual. Once the service recovers, pass the affected rows to `search::sync` or run `search:import` to resync the table. Because you call `search::sync` directly, it returns sync errors to the caller.

The `database` engine queries the table directly and has no separate index to sync, except for embedding models with an [embedding field](#embedding-your-models). Sync rules still apply when using the [search fake](#testing), which maintains an in-memory index.

<a name="queueing-syncs"></a>
### Queueing syncs

By default, Laravel syncs the index before the model write returns. In production, set `SEARCH_QUEUE=true` so syncs run on your [queue](queues.md) and a slow search service never delays web requests:

```ini
SEARCH_QUEUE=true
```

When an editor saves a post several times in a minute, the index only needs the final version. Laravel [debounces](queues.md#debounced-jobs) each row's sync so the job waits 5 seconds for further writes to the same row, while still running after at most 1 minute if edits keep arriving. With `SEARCH_QUEUE=true`, the write only dispatches the sync job, and a failing sync job retries up to 10 times before moving to your failed jobs.

Each single-row sync also acquires a lock on that row in your default [cache](cache.md) store so an older, slower sync can't overwrite a newer one. If a queued sync finds the row locked, it releases back onto the queue and retries for up to 10 minutes. Because both debouncing and row locks live in your cache, use a shared cache store such as `database` or `redis` in production.

To adjust the debounce windows, create a `src/config/search.rs` [configuration file](configuration.md#config-files) and register it in `src/config/mod.rs`:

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

<a name="writes-that-skip-model-events"></a>
### Writes that skip model events

Bulk query operations such as `Post::query().filter(..).update()`, `insert`, and `upsert` don't dispatch [model events](models.md#events), so Laravel doesn't sync them automatically. After running a bulk write, pass the same query to `search::sync`:

```rust
use laravel::search;

Post::query()
    .filter(Post::author_id.eq(author.id))
    .update()
    .published(false)
    .await?;

search::sync(Post::query().filter(Post::author_id.eq(author.id))).await?;
```

`search::sync` also accepts a single model such as `&post`, or a list of models. It processes 500 rows at a time, and when `SEARCH_QUEUE=true` it dispatches one job per 500 rows without debouncing.

A query passed to `search::sync` finds only the rows that still exist, so it can't remove the rows a bulk delete took out. Load the posts before deleting them, then pass the loaded posts to `search::sync`, which removes each post whose row is gone from the index:

```rust
use laravel::search;

let posts = Post::query().filter(Post::author_id.eq(author.id));
let deleted = posts.get().await?;

posts.delete().await?;

search::sync(&deleted).await?;
```

<a name="pausing-syncing"></a>
### Pausing syncing

When you need to write many rows without syncing each one individually, such as inside a seeder that imports the whole table afterward, wrap the writes in `search::without_syncing`:

```rust
use laravel::search;

search::without_syncing(async || {
    // Create the posts...
    Ok(())
})
.await?;
```

Other model event listeners continue to run inside `without_syncing`. Calling `search::sync` explicitly inside the closure still syncs the rows you pass to it. A write inside a [transaction](database.md#transactions) skips syncing too, whether `without_syncing` wraps the transaction or the transaction calls `without_syncing`.

After a seeder that pauses syncing, or one that inserts rows with a bulk `insert`, run `search:import` so the index holds the new posts:

```shell
laravel db:seed
laravel search:import Post
```

<a name="importing-and-flushing"></a>
### Importing and flushing

When you make an existing model searchable, or change its marks, run `search:import` to send every row that `indexed` returns to the index in chunks of 500. When `SEARCH_QUEUE=true`, Laravel queues one job per 500 rows instead. Pass the model's struct name or its index name, with or without `SEARCH_PREFIX`:

```shell
laravel search:import Post
```

To clear the index before importing, pass `--fresh`. To remove every row from a model's index without re-importing, run `search:flush`:

```shell
laravel search:import Post --fresh
laravel search:flush Post
```

Meilisearch flushes an index by deleting all of its documents, while Typesense and Turbopuffer delete the collection or namespace, which the next write or `search:index` recreates. If the index doesn't exist, `search:flush` reports that there's nothing to flush. The `database` and `discard` engines keep no indexes, so on them `search:import` and `search:flush` report that there is nothing to do.

For a model with an [embedding field](#embedding-your-models), `search:import` embeds only rows whose embedding column is `NULL` and sends existing stored embeddings for all other rows without re-embedding them. On the `database` engine, `search:import` reads only the rows missing an embedding and embeds them. To embed every row again on any engine, such as after you switch embedding models, pass `--fresh`.

<a name="custom-engines"></a>
## Custom engines

If you want to use a search service that Laravel doesn't ship with, such as Algolia, implement `search::Engine` for your own type. An engine stores the documents Laravel sends and answers searches with the keys of matching rows. Laravel validates filters and orders against your marks before calling the engine, then loads the models for the returned keys:

```rust
use laravel::search::{Document, Engine, Hits, Index, Search, SyncedIndex};
use serde_json::Value;

pub struct Algolia {
    pub app_id: String,
}

impl Engine for Algolia {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        // Send the documents to Algolia...
        todo!()
    }

    async fn delete(&self, index: &Index, keys: &[Value]) -> laravel::Result<()> {
        // Remove the documents with these keys...
        todo!()
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        // Search Algolia and return the keys it finds...
        todo!()
    }

    async fn flush(&self, index: &Index) -> laravel::Result<bool> {
        // Remove every document, and return whether the index existed...
        todo!()
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<SyncedIndex> {
        // Create the index or update its settings, and say which you did...
        todo!()
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
        // Delete the index, and return whether it existed...
        todo!()
    }
}
```

Next, select the engine in `src/config/search.rs` using `EngineConfig::custom` and attach your settings struct:

```rust
// src/config/search.rs
use laravel::config::search::{EngineConfig, Search};
use laravel::config::{self, Env};

#[derive(Debug)]
pub struct AlgoliaSettings {
    pub app_id: String,
}

#[config::section]
fn search(env: &Env) -> Search {
    let settings = AlgoliaSettings {
        app_id: env.get("ALGOLIA_APP_ID").unwrap_or_default(),
    };

    Search {
        engine: EngineConfig::custom("algolia").settings(settings).into(),
        ..Search::from_env(env)
    }
}
```

Finally, register the engine factory under the same name in `src/app.rs`. Laravel invokes the factory on the first search or sync and passes your settings through `definition.settings`:

```rust
// src/app.rs
Application::configure()
    .with_services(|app| {
        app.search().extend("algolia", async |_app, definition| {
            let settings = definition.settings::<AlgoliaSettings>()?;

            Ok(Algolia {
                app_id: settings.app_id.clone(),
            })
        });
    })
```

A package may register a custom engine inside its [service provider's](packages.md#service-providers) `register` method instead. If `SEARCH_ENGINE` names an engine that no code registered, the application fails to start with an error naming it.

<a name="testing"></a>
## Testing

Most tests of searchable models should run on the `database` engine. New applications pin `SEARCH_ENGINE=database` in `src/testing.rs`, so your tests use it even when your `.env` selects Meilisearch for development, and a test never writes to your development index. The `database` engine searches your test database directly, so a test that creates a post and searches for it needs no search service and no setup beyond your usual [test database](testing.md#refreshing-the-database):

```rust
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_search_page_finds_published_posts(app: Application) -> laravel::Result<()> {
    create!(Post { title: "Rust tips", published: true }).await?;
    create!(Post { title: "Rust drafts", published: false }).await?;

    app.get("/posts?q=rust")
        .await
        .assert_ok()
        .assert_json(json!({ "data": [{ "title": "Rust tips" }] }));

    Ok(())
}
```

A model with an [embedding field](#embedding-your-models) calls your embedder each time it syncs, even on the `database` engine, so these tests would call your embedding provider. When a test doesn't care about search, such as a test of a post's edit form, run it on the `discard` engine instead. The `discard` engine indexes nothing, finds nothing, and never calls your embedder. To use it for every test, change the `SEARCH_ENGINE` override in `src/testing.rs`:

```rust
// src/testing.rs
.with_envs([
    // ...
    ("SEARCH_ENGINE", "discard"),
])
```

The behavior of a dedicated search service, such as Typesense's typo tolerance, only shows up against the real service. Keep those tests in a small group in their own file, such as `tests/search_engines.rs`, and mark each one `#[ignore]`. Only `#[ignore]` keeps them out of a plain `cargo test`, because Cargo runs every file in `tests/`. Each test overrides the `database` engine that `src/testing.rs` pins by passing `SEARCH_ENGINE` to `with_envs`, which replaces a variable of the same name. Give these tests their own `SEARCH_PREFIX` that includes your application's name, such as `test_blog_`, so flushing the index never touches your development index or another application's indexes on a shared account. For example, this test runs against a local Typesense server, which needs no account:

```rust
// tests/search_engines.rs
use laravel::model::create;
use laravel::testing::prelude::*;

fn app_on_typesense() -> Application {
    app::testing::configure()
        .with_envs([
            ("SEARCH_ENGINE", "typesense"),
            ("SEARCH_PREFIX", "test_blog_"),
        ])
        .create()
}

#[laravel::test(app = app_on_typesense)]
#[ignore = "needs Typesense"]
async fn typesense_tolerates_typos(app: Application) -> laravel::Result<()> {
    app.command("search:flush Post").await.assert_successful();
    app.command("search:index Post").await.assert_successful();
    let post = create!(Post { title: "Carbonara at home" }).await?;

    assert_eq!(Post::search("carbonra").keys().await?, [post.id]);

    Ok(())
}
```

Typesense indexes a post before `create!` returns, but Meilisearch indexes it in the background, so a search that runs right away may not find it yet. On Meilisearch, retry the search for a few seconds before failing the test:

```rust
use std::time::Duration;

let mut found = Vec::new();
for _ in 0..50 {
    found = Post::search("carbonra").keys().await?;
    if !found.is_empty() {
        break;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
}

assert_eq!(found, [post.id]);
```

To run only this group, pass `--ignored`, and add `--test search_engines` to run only the tests in that file:

```shell
cargo test -- --ignored

cargo test --test search_engines -- --ignored
```

If you'd like to check which posts a test syncs without a search service, call `search::fake()`. While the returned index is in scope, syncs write to it in memory, and searches read from it:

```rust
use laravel::search;

#[laravel::test]
async fn publishing_a_post_makes_it_searchable(app: Application) -> laravel::Result<()> {
    let index = search::fake();
    let post = create!(Post { title: "Rust tips", published: false }).await?;
    index.assert_not_indexed(&post);

    app.post(format!("/posts/{}/publish", post.id)).await.assert_redirect();

    index.assert_indexed(&post);

    Ok(())
}
```

You may also call `index.assert_nothing_indexed::<Post>()` to check that the index is empty, or `index.documents::<Post>()` to read the JSON document stored for each row.

> [!NOTE]
> On MySQL and MariaDB, a full-text search can't see rows written inside an uncommitted transaction. Because tests using [`refresh_database`](testing.md#refreshing-the-database) roll back without committing, a test on MySQL or MariaDB only finds `full_text` matches with `search::fake()` or on PostgreSQL.

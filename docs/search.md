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
laravel-rust = { version = "1", features = ["database-postgres", "search"] }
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

Meilisearch, Typesense, and Turbopuffer each require an index per searchable model with settings that declare which fields to search, filter, and sort. Laravel derives those settings from your [field marks](#marking-fields). Run `search:index` after deploying, or whenever you change a model's marks, to create missing indexes and send the settings your marks derive:

```shell
laravel search:index
```

The command creates any missing indexes and pushes the settings derived from your marks. On Meilisearch, Laravel waits for the settings update to finish so searches immediately after a deploy use them. Neither Typesense nor Turbopuffer can change the type of an existing field, so after changing a marked field's Rust type, run `search:delete-index`, `search:index`, and `search:import` to rebuild the index. Running `search:index` again is safe when nothing changed, so you may include it in your deploy script before `search:import`.

To create or update a single model's index, pass its struct name or its index name:

```shell
laravel search:index Post
```

You may pass an index name with or without `SEARCH_PREFIX` (with a prefix of `staging_`, both `staging_posts` and `posts` match `Post`). Typesense and Turbopuffer also create missing indexes on the first write, whereas Meilisearch rejects filters and sorts until `search:index` pushes its settings. On the `database` and `discard` engines, `search:index` and `search:delete-index` report that there is nothing to do.

Searching an index that doesn't exist yet returns empty results (and `null` for `raw`) rather than failing, so pages keep working before your first import. If searches on a new server find nothing at all, check that `SEARCH_PREFIX` matches the prefix used when creating the indexes.

To delete an index along with all of its documents and settings, such as after renaming an index with `searchable(index = "..")`, run `search:delete-index` with the model's name or the index's name. `SEARCH_PREFIX` is added automatically unless the name already starts with it:

```shell
laravel search:delete-index Post
laravel search:delete-index old_posts
```

The command succeeds when the index doesn't exist, on every engine and for any name, so a deploy script that deletes an old index may run again.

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

The table above describes the `database` engine. Dedicated engines match words differently: Meilisearch and Typesense match whole words and word prefixes with typo tolerance (so `onara` won't match "Editorial Carbonara", while `otw` on a `prefix` field matches "Taylor Otwell"), and Turbopuffer matches whole words plus a prefix match on the final word. Turbopuffer does not support sorting queries that have search terms, so `order_by`, `latest`, and `oldest` fail there unless the search terms are blank.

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

Text marks apply to `String` fields, while `filter` and `sort` apply to any scalar column. The model's primary key is always indexed and can be filtered or ordered without a mark (on Typesense, keys are stored as text and only support `eq`, `ne`, `is_in`, and `is_not_in`). Primary keys can't be marked for text search; if a query might be an ID, look the row up by primary key in your handler instead.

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

`first` returns `Option<Post>`, which is `None` when no row matches. On Meilisearch, Typesense, and Turbopuffer, calling `get` without `limit` returns at most the first 1,000 results, while the `database` engine returns every match. To browse more than 1,000 results, [paginate](#pagination) the search. Meilisearch stops at 1,000 matches unless you raise the index's `pagination.maxTotalHits` setting, as [Meilisearch's pagination guide](https://www.meilisearch.com/docs/guides/front_end/pagination) describes, so pages past that point are empty there. `search:index` keeps the value you set.

A search with blank terms, such as an empty search box, finds every searchable post that passes its filters, in the order the search asks for, so a search page may list posts before the reader types anything.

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

Each `filter` compares one field with a value, using `eq`, `ne`, `lt`, `le`, `gt`, or `ge`, or with a list of values, using `is_in` or `is_not_in`. Every match must pass each filter you add. To match any of several values of one field, such as posts in either of two categories, use `is_in`:

```rust
let posts = Post::search(terms)
    .filter(Post::published.eq(true))
    .filter(Post::category.is_in(["go", "rust"]))
    .get()
    .await?;
```

To match either of two conditions on different fields, such as posts that are published or that the reader wrote, pass your engine's own filter through [`options`](#engine-options).

Filters must target a field marked `filter` or the model's primary key, and ordering must target a field marked `sort` or the primary key. Any other filter or order fails with an error naming the missing mark, even on the `database` engine, so queries that work locally keep working on dedicated engines.

Compound conditions (`&`, `|`, `!`) and SQL-only conditions (`like`, relationship `has`, `db::raw!`) aren't supported on search queries. Put SQL-only constraints in [`indexed`](#choosing-which-rows-are-searchable) instead.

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

When you need more of the engine's response than the loaded models, such as Meilisearch's highlighted snippets, call `raw` instead of `get`. It returns the engine's full JSON response as a `serde_json::Value`. On Typesense, Laravel asks for only each document's `id`, so pass an `include_fields` option, such as `json!({ "include_fields": "title,body" })`, to see more of each document in `raw`:

```rust
use serde_json::json;

let response = Post::search(terms)
    .options(json!({ "attributesToHighlight": ["title"] }))
    .raw()
    .await?;
```

Any option with the same name as a parameter Laravel sends replaces Laravel's value. For example, passing Meilisearch's `filter` replaces Laravel's generated filters, and passing `limit` overrides Laravel's pagination size.

Passing a native filter option is also how you express `OR` conditions across different fields. Because it replaces every filter Laravel builds (including tenant filters such as `team_id`), include all required conditions in the expression. For example, on Meilisearch, with `team_id`, `shared`, and `user_id` marked `filter`:

```rust
let filter = format!(
    "team_id = {} AND (shared = true OR user_id = {})",
    user.team_id, user.id
);

let posts = Post::search(terms)
    .options(json!({ "filter": filter }))
    .get()
    .await?;
```

On Typesense, the option is `filter_by`, which writes OR as `||`. On Turbopuffer, the option is `filters`, which takes an `["Or", [...]]` condition, as [Turbopuffer's filtering docs](https://turbopuffer.com/docs/query#filtering) describe.

The `database` engine sends no HTTP request, so it ignores `options` and fails if you call `raw`. A filter passed in `options` doesn't narrow a search there either, so a test on the `database` engine finds the posts the option would leave out.

<a name="semantic-search"></a>
## Semantic search

A text search finds posts that contain the reader's words, but readers often describe what they want in different words. Someone typing "pasta recipes" wants your post titled "How I make carbonara" even though it never uses the word "pasta".

Semantic search matches posts by meaning. An embedding model converts each post's text into an embedding, a list of numbers that places texts with similar meanings close together, and each search compares the reader's terms against the stored embeddings.

<a name="embedding-your-models"></a>
### Embedding your models

To make a model's posts searchable by meaning, declare its embeddings in `#[model(..)]` with the number of dimensions your embedding model produces, such as 1,536 for OpenAI's `text-embedding-3-small`:

```rust
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable(embedding(dimensions = 1536)))]
pub struct Post {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search(full_text)]
    pub body: String,
}

impl Searchable for Post {}
```

A model with a [document struct](#documents-with-other-fields) declares its embeddings beside the document, as in `#[model(searchable(document = PostDocument, embedding(dimensions = 1536)))]`.

On the `database` engine, Laravel stores each post's embedding in an `embedding` column on the posts table. The model doesn't need a field for it. Add the column in a migration with the same number of dimensions, and make it nullable because a post has no embedding until Laravel embeds it. Only PostgreSQL with the pgvector extension and MariaDB 11.7 or later can hold this column. On MySQL and SQLite, `table.vector` returns an error:

```rust
table.vector("embedding", 1536).nullable();
```

On PostgreSQL, a semantic search of a large table runs faster with a vector index. Chain `.index()` on the column to add an HNSW index, and keep the column nullable. Other databases may not support an index on this column. To learn more, check out the [schema builder guide's section on vector columns](schema.md#vector-columns):

```rust
table.vector("embedding", 1536).nullable().index();
```

On Meilisearch, Typesense, and Turbopuffer, Laravel sends each post's embedding to the index along with the post's other fields, so the posts table needs no `embedding` column. After declaring the embeddings, run `search:index` so the index has a vector field, then run [`search:import`](#importing-and-flushing) to embed your existing posts.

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

pub async fn embed(
    api_key: String,
    texts: Vec<String>,
) -> laravel::Result<Vec<Vector>> {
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

Once registered, Laravel embeds a post whenever it [syncs](#keeping-the-index-in-sync), at most 100 posts per call. On the `database` engine, which keeps no separate index, Laravel still embeds posts after `create!` and after any `update!` that changes a marked field, and saves each embedding to the `embedding` column with a query that doesn't trigger another sync. A sync that retries, such as after the search service failed, calls your embedder again, so an embedder that caches embeddings by their text saves those calls too. To embed posts that already exist in your database, run [`search:import`](#importing-and-flushing).

By default, Laravel embeds all non-empty text fields marked for search (`#[search]`, `prefix`, `full_text`, `weight`, or the text fields of a [document struct](#documents-with-other-fields)), joined with blank lines. Unmarked columns are never embedded or sent to the index. To customize the text that gets embedded (for example, embedding only the title when bodies exceed your model's token limit), implement `embedding_input`. Because Laravel can't tell which columns `embedding_input` reads, returning `Some` syncs on every update unless you also override [`needs_reindex`](#keeping-the-index-in-sync):

```rust
use laravel::search::Searchable;

impl Searchable for Post {
    fn embedding_input(&self) -> Option<String> {
        Some(self.title.clone())
    }
}
```

When the text to embed is blank, Laravel skips calling your embedder and clears the post's embedding, so a semantic search on the `database` engine doesn't find it. Meilisearch and Turbopuffer rank the post last in semantic searches, Typesense leaves it out of them, and Turbopuffer, which needs a vector on every row, stores a zero vector for it.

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

Closeness is measured by cosine similarity, where 1 represents identical meaning and values fall toward 0 for unrelated text. On the `database` engine, a semantic search keeps posts whose similarity is at least `0.6` by default. Meilisearch, Typesense, and Turbopuffer rank every post by similarity, with no cutoff. Pass `min_similarity` to set the cutoff yourself:

```rust
let posts = Post::search(terms)
    .semantic()
    .min_similarity(0.75)
    .paginate(15)
    .await?;
```

On Meilisearch, `min_similarity` is a threshold on Meilisearch's ranking score rather than on cosine similarity, and a post with an unrelated meaning scores about 0.5 there. Turbopuffer has no similarity cutoff, so `min_similarity` fails there.

Because each embedding model distributes cosine similarity scores differently, you may need to tune `min_similarity` against your own data by testing a few sample queries and raising the threshold where irrelevant results begin.

Filters, `with`, `limit`, and pagination work as they do in a text search. Because similarity determines the order, a semantic search with `order_by`, `latest`, or `oldest` fails with an error naming the conflict. A semantic or hybrid search with blank terms also fails, because there is no meaning to compare, so fall back to text search when the search box is empty.

<a name="hybrid-search"></a>
### Hybrid search

A semantic search can miss a post that contains an exact keyword or product code, while a text search misses posts that express the same idea in different words. Calling `hybrid` combines both, merging the text ranking and the semantic ranking so posts that score well in both appear first:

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

`min_similarity` sets the minimum similarity for the semantic half of a hybrid search, so a post that matches neither the reader's words nor their meaning never appears.

Each engine merges the two rankings its own way, so the same search may order posts differently on each. The `database` engine merges the first 1,000 text matches and the first 1,000 semantic matches by each post's position in them, so a hybrid search there returns at most 1,000 results.

<a name="letting-the-engine-embed"></a>
### Letting the engine embed

If you prefer not to call an embedding provider from your application, Meilisearch, Typesense, and Turbopuffer can generate embeddings for your documents and search terms themselves. Leave out the model's `embedding(..)` declaration and `embed_with`, and configure the engine's embedding variable instead. `semantic` and `hybrid` then work as usual, and Laravel ignores `embedding_input`. If a model declares its embeddings while the engine's embedding variable is set, Laravel embeds that model with your embedder, and the engine doesn't embed it.

On **Typesense**, set `TYPESENSE_EMBEDDING_MODEL` to a model Typesense supports, such as its built-in `ts/all-MiniLM-L12-v2`, then run `laravel search:index`. The command adds an `embedding` field that Typesense computes from your model's text fields:

```ini
TYPESENSE_EMBEDDING_MODEL=ts/all-MiniLM-L12-v2
```

On **Turbopuffer**, set `TURBOPUFFER_EMBEDDING_MODEL` to one of [Turbopuffer's embedding models](https://turbopuffer.com/docs/embedding) available in your region. Laravel writes each post's text fields, joined with blank lines, to an `embedding_input` attribute that Turbopuffer embeds. Because Turbopuffer bills per embedded token, run `laravel search:import` once to embed existing rows rather than on every deploy. If the namespace already holds documents from before you set `TURBOPUFFER_EMBEDDING_MODEL`, Turbopuffer refuses the next writes, so rebuild the namespace with `search:delete-index`, `search:index`, and `search:import`:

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
use laravel::config::search::{
    EngineConfig, MeilisearchEmbedder, MeilisearchEngine, Search,
};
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

If you'd rather configure the embedder in each index's settings yourself, such as one with a custom `documentTemplate` as [Meilisearch's AI-powered search guide](https://www.meilisearch.com/docs/capabilities/hybrid_search/getting_started) describes, set `MEILISEARCH_EMBEDDER` to its name instead (`MeilisearchEmbedder::Named` in code). Laravel then searches with that embedder without modifying its settings:

```ini
MEILISEARCH_EMBEDDER=posts
```

<a name="keeping-the-index-in-sync"></a>
## Keeping the index in sync

Dedicated search engines store a copy of each searchable row, so Laravel keeps that copy up to date automatically. Whenever your application calls `create!`, `update!`, `delete`, or `destroy` on a searchable model, Laravel syncs the row after the write's [database transaction](database.md#transactions) commits. If a transaction rolls back, nothing syncs.

Typesense and Turbopuffer reflect a synced write as soon as it returns. Meilisearch applies writes asynchronously in the background, so a new or updated post may take a moment to appear in search results after the write completes.

Each sync re-reads the row through [`indexed`](#choosing-which-rows-are-searchable). If `indexed` still returns the row, Laravel sends its marked fields to the index. If it doesn't, such as when a post is unpublished or deleted, Laravel removes the row from the index.

An update syncs only when it changes a marked field or the primary key, so updating an unmarked column such as a view count skips syncing. A model whose `indexed` filters its rows, or that has a [search document](#documents-with-other-fields), syncs on every update, because Laravel can't tell which columns those read. To choose which updates sync, such as when a sync depends on a foreign key read through a relationship, override `needs_reindex`:

```rust
use laravel::model::Changes;
use laravel::search::Searchable;

impl Searchable for Post {
    fn needs_reindex(&self, changes: &Changes<Self>) -> bool {
        changes.has(Post::title) || changes.has(Post::author_id)
    }
}
```

If the model also defines `embedding_input`, `needs_reindex` decides instead.

If the search engine fails during a sync, such as when the search service is unreachable, the database write still succeeds because the row is already saved. Instead of failing the write, Laravel [reports](errors.md#reporting-errors) the sync error with the model name and key, and `create!`, `update!`, `delete`, or the surrounding transaction returns as usual. Once the service recovers, pass the affected rows to `search::sync` or run `search:import` to resync the table. Because you call `search::sync` directly, it returns sync errors to the caller.

The `database` engine queries the table directly and has no separate index to sync, except for the embeddings of a model that [declares them](#embedding-your-models).

<a name="queueing-syncs"></a>
### Queueing syncs

By default, Laravel syncs the index before the model write returns. In production, set `SEARCH_QUEUE=true` so syncs run on your [queue](queues.md) and a slow search service never delays web requests:

```ini
SEARCH_QUEUE=true
```

When an editor saves a post several times in a minute, the index only needs the final version. Laravel [debounces](queues.md#debounced-jobs) single-row syncs so the job waits 5 seconds for further edits (up to 1 minute maximum) before running. If the search service is temporarily unavailable, queued syncs retry up to 10 times with a 1, 5, and 30 second backoff before moving to the failed jobs table with an error naming the model and keys (such as ``syncing `Post` 42: ...``).

Each single-row sync also acquires a lock on that row in your default [cache](cache.md) store so an older, slower sync can't overwrite a newer one. If a queued sync finds the row locked, it releases back onto the queue for a second, which counts as one of its 10 tries. Because both debouncing and row locks live in your cache, use a shared cache store such as `database` or `redis` in production.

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

The `database` and `discard` engines keep no indexes, so on them `search:flush` reports that there's nothing to do, and so does `search:import`, except for a model that declares its embeddings on the `database` engine.

For a model that [declares its embeddings](#embedding-your-models), `search:import` embeds every row again, on every engine but `discard`, and stores the embeddings in the `embedding` column on the `database` engine. Run it after you switch embedding models or change the text a model embeds, such as its `#[search]`, `prefix`, and `full_text` marks or its `embedding_input`. Embedding every row calls your embedding provider once per 100 rows, so expect it to take a while on a large table.

<a name="custom-engines"></a>
## Custom engines

If you want to use a search service that Laravel doesn't ship with, such as Algolia, implement `search::Engine` for your own type. An engine stores the documents Laravel sends and answers searches with the keys of matching rows. Laravel validates filters and orders against your marks before calling the engine, then loads the models for the returned keys:

```rust
use laravel::search::{Document, Engine, Hits, Index, Search};
use serde_json::Value;

pub struct Algolia {
    pub app_id: String,
}

impl Engine for Algolia {
    async fn upsert(
        &self,
        index: &Index,
        documents: &[Document],
    ) -> laravel::Result<()> {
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

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        // Remove every document...
        todo!()
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<()> {
        // Create the index when it's missing, and send its settings...
        todo!()
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<()> {
        // Delete the index, if it exists...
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
async fn the_search_page_finds_published_posts(
    app: Application,
) -> laravel::Result<()> {
    create!(Post { title: "Rust tips", published: true }).await?;
    create!(Post { title: "Rust drafts", published: false }).await?;

    app.get("/posts?q=rust")
        .await
        .assert_ok()
        .assert_json(json!({ "data": [{ "title": "Rust tips" }] }));

    Ok(())
}
```

A model that [declares its embeddings](#embedding-your-models) calls your embedder each time it syncs, even on the `database` engine, so these tests would call your embedding provider. When a test doesn't care about search, such as a test of a post's edit form, run it on the `discard` engine instead. The `discard` engine indexes nothing, finds nothing, and never calls your embedder. To use it for every test, change the `SEARCH_ENGINE` override in `src/testing.rs`:

```rust
// src/testing.rs
.with_envs([
    // ...
    ("SEARCH_ENGINE", "discard"),
])
```

Engine-specific behavior, such as Typesense's typo tolerance, only shows up against the real service. Keep those tests in a separate file such as `tests/search_engines.rs` and mark them `#[ignore]`. Override `SEARCH_ENGINE` with `with_envs` and set a dedicated `SEARCH_PREFIX` (such as `test_blog_`) so deleting the test index never touches your development indexes:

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
    app.command("search:index Post").await.assert_successful();
    let post = create!(Post { title: "Carbonara at home" }).await?;

    let found = Post::search("carbonra").keys().await;
    app.command("search:delete-index Post").await.assert_successful();

    assert_eq!(found?, [post.id]);

    Ok(())
}
```

To run only this group, pass `--ignored`, and add `--test search_engines` to run only the tests in that file:

```shell
cargo test -- --ignored

cargo test --test search_engines -- --ignored
```

> [!NOTE]
> On MySQL and MariaDB, a full-text search can't see rows written inside an uncommitted transaction. Because tests using [`refresh_database`](testing.md#refreshing-the-database) roll back without committing, a test on MySQL or MariaDB doesn't find `full_text` matches. Test them on PostgreSQL.

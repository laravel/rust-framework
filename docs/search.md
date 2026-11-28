# Search

- [Introduction](#introduction)
- [Installation](#installation)
    - [Configuration](#configuration)
    - [Meilisearch](#meilisearch)
    - [Typesense](#typesense)
    - [Turbopuffer](#turbopuffer)
    - [Creating indexes](#creating-indexes)
- [Making models searchable](#making-models-searchable)
    - [Marking fields](#marking-fields)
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

When your application outgrows it, such as when users expect typo tolerance or the table holds millions of rows, you may switch to [Meilisearch](#meilisearch), [Typesense](#typesense), or [Turbopuffer](#turbopuffer). These engines keep their own index of your searchable rows, and Laravel keeps that index [in sync](#keeping-the-index-in-sync) with your models. Your models and searches stay the same, though each engine matches and ranks text in its own way, as [how each engine matches](#how-each-engine-matches) describes.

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
| `SEARCH_ENGINE` | `database` | The engine that answers searches: `database`, `meilisearch`, `typesense`, `turbopuffer`, or `discard` |
| `SEARCH_QUEUE` | `false` | Whether model writes sync the index from a [queued job](#queueing-syncs) |
| `SEARCH_PREFIX` | No prefix | Text before each index's name, such as `staging_`, so applications that share a search service or a cache don't collide |

The `discard` engine keeps nothing and finds nothing. You may use it in an environment that shouldn't reach a search service, such as a staging server that shares a database with production.

<a name="meilisearch"></a>
### Meilisearch

[Meilisearch](https://www.meilisearch.com) is an open-source search engine that you may run yourself or use as Meilisearch Cloud. To use it, set `SEARCH_ENGINE` and point Laravel at your server:

```ini
SEARCH_ENGINE=meilisearch
MEILISEARCH_HOST=http://127.0.0.1:7700
MEILISEARCH_KEY=masterKey
```

`MEILISEARCH_HOST` defaults to `http://localhost:7700`, and you may leave `MEILISEARCH_KEY` out for a local server started without a master key. Meilisearch applies each write in the background, so a row may take a moment to appear in searches after it syncs.

<a name="typesense"></a>
### Typesense

[Typesense](https://typesense.org) is an open-source search engine that you may run yourself or use as Typesense Cloud. Set `SEARCH_ENGINE` and your server's address and API key:

```ini
SEARCH_ENGINE=typesense
TYPESENSE_HOST=localhost
TYPESENSE_PORT=8108
TYPESENSE_PROTOCOL=http
TYPESENSE_API_KEY=xyz
```

Typesense stores each row's key as the text of the document's `id`, so a search may filter the key only with `eq`, `ne`, `is_in`, and `is_not_in`, and it can't order by the key. Mark another field `sort`, such as `created_at`, and order by that field instead.

<a name="turbopuffer"></a>
### Turbopuffer

[Turbopuffer](https://turbopuffer.com) is a hosted search engine built on object storage. Set `SEARCH_ENGINE` and your API key, and the region your namespaces live in if it isn't `gcp-us-central1`:

```ini
SEARCH_ENGINE=turbopuffer
TURBOPUFFER_API_KEY=your-api-key
TURBOPUFFER_REGION=gcp-us-central1
```

Turbopuffer ranks a search either by how well its text matches or by one field, not both, and every search has terms. So a search on Turbopuffer can't use `order_by`, `latest`, or `oldest`, and fails with an error that says so. Let Turbopuffer rank the results by relevance, or list the rows with a model query when you need them in order. Turbopuffer also returns at most the first 10,000 results of a search, so `paginate` stops there.

<a name="creating-indexes"></a>
### Creating indexes

Meilisearch, Typesense, and Turbopuffer each need an index for every searchable model, with settings that say which fields to search, filter, and sort. Laravel derives those settings from your [marks](#marking-fields). The `search:index` command creates each model's index when it's missing and brings its settings up to date:

```shell
cargo run -- search:index
```

The command prints `Index \`posts\` created.` for an index it creates and `Index \`posts\` is up to date.` for one that already existed. It waits until the engine has applied the settings, so searches after a deploy use them. Running the command again changes nothing, so you may run it on every deploy, before `search:import`. To create or update one model's index, pass the model's struct name or its index's name, such as `search:index Post`. The index's name may include the `SEARCH_PREFIX` or leave it out, so with a prefix of `staging_`, `search:index staging_posts` and `search:index posts` both work. Typesense and Turbopuffer also create a missing index on the first write, but Meilisearch can only filter and sort once `search:index` has pushed its settings.

To delete a model's index with all of its rows and settings, such as after you remove a model's `searchable` option, run `search:delete-index`:

```shell
cargo run -- search:delete-index Post
```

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

Filtering and ordering a search need marks too, because a search can only filter and order on the fields its index holds. Mark a field `filter` to filter on it and `sort` to order by it. A field may be both:

```rust
#[search(filter, sort)]
pub created_at: Timestamp,
```

A text field may also be filtered or ordered on. Write `text` beside `filter` or `sort` for a field that matches when it contains the terms, such as a category that readers both search for and pick from a list:

```rust
#[search(text, filter)]
pub category: String,
```

These are the marks a field may take:

| Mark | The field is |
| --- | --- |
| `#[search]` or `#[search(text)]` | Text that matches when it contains the terms |
| `#[search(prefix)]` | Text that matches when it starts with the terms, such as an email address |
| `#[search(full_text)]` | Long text that matches by its words, through a full-text index |
| `#[search(weight = 3)]` | Text whose matches count for more when an engine ranks the results |
| `#[search(filter)]` | A value that a search may filter on |
| `#[search(sort)]` | A value that a search may order by |
| `#[search(embedding, dimensions = 1536)]` | The row's embedding, for [semantic search](#semantic-search) |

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

<a name="documents-with-other-fields"></a>
### Documents with other fields

Sometimes a search needs a value the model's table doesn't hold, such as the name of a post's author, so that searching for `taylor` finds the posts Taylor wrote. Describe the index's rows with a document struct instead of marking the model's fields. The struct derives `search::Document`, carries the same `#[search]` marks, and is built from the model with `From<&Post>`. Name it in the model's `searchable` option, and load the relationship in `indexed`, so every sync reads the author along with the post:

```rust
use laravel::db::Builder;
use laravel::model::{BelongsTo, model};
use laravel::search::{self, Searchable};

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

A document field isn't a column of the model, so filter on it with `db::col`, such as `.filter(db::col("author").eq("Taylor"))`. Because the document may read any of the model's columns, every update of the post syncs it.

The `database` engine searches the model's table, so it only matches the document's text fields that are also columns of the table, such as `title` and `body` here. A filter or order on another document field fails on the `database` engine with an error that names the field.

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

On the `database` engine, a search matches a row when each word of the terms matches one of its text fields, in any order, and the case of the letters doesn't matter. So "tomato soup" and "soup tomato" both find a post titled "Tomato soup" and a post whose title says "soup" and whose body says "tomato", but not a post about tomato sauce. Without an [order](#filtering-and-ordering), PostgreSQL, MySQL, and MariaDB put the rows whose `full_text` fields match best first. After that, and on SQLite, the newest rows come first.

Besides `get`, a search may return its first result, a limited number of results, or only the keys of the results:

```rust
let post = Post::search("rust").first().await?;

let posts = Post::search("rust").limit(5).get().await?;

let ids = Post::search("rust").keys().await?;
```

`first` returns an `Option`, which is `None` when no row matches. On Meilisearch, Typesense, and Turbopuffer, `get` without `limit` returns at most the first 1,000 results. To show more, [paginate](#pagination) the search.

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

A search needs terms. Running a search whose terms are empty or only spaces fails with an error, because there's nothing to search for. A handler that returns the error responds with a `422` status, as it would for other invalid input, and a JSON response carries the error's message. When a search box may be empty, such as on the first visit to the page, decide what to show before you call `search`. For example, this handler lists the newest posts until the user types something:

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

<a name="how-each-engine-matches"></a>
### How each engine matches

Your searches run unchanged on every engine, but each engine decides for itself which rows match the terms and how to rank them. So the same search may find a few more posts, or the same posts in another order, after you switch engines:

- The `database` engine matches each word against the table's columns, as [searching](#searching) describes. It doesn't search the fields of a [document struct](#documents-with-other-fields) that aren't columns, such as an author's name, and a filter or order on one fails there.
- Meilisearch forgives typos and matches the last word as a prefix, so a word may match a near one: "bread" may also find "breakfast". By default it uses the `last` matching strategy: when no post has every word, it drops words from the end of the terms until some posts match, so "tomato soup" may also find "tomato sauce". To require every word, pass `options(json!({ "matchingStrategy": "all" }))`.
- Typesense matches every word, each as a prefix, and also forgives typos. When no post has every word, it drops words from the terms until some posts match.
- Turbopuffer ranks the posts that contain any of the words by their BM25 score. It matches whole words only, so "carb" doesn't find "carbonara".

On the `database` engine, posts that match the text equally well come newest first. On Meilisearch and Turbopuffer, they come in the engine's own order.

<a name="engine-options"></a>
### Engine options

Each engine has search settings of its own that Laravel doesn't wrap, such as Meilisearch's `matchingStrategy` or Typesense's `num_typos`. To use one, pass it to `options` as JSON. Laravel merges the options into the request it sends, and an option replaces any value Laravel sets with the same name:

```rust
let posts = Post::search(terms)
    .options(json!({ "matchingStrategy": "all" }))
    .get()
    .await?;
```

When you need more of the engine's answer than the models, such as Meilisearch's highlighted matches, call `raw` instead of `get`. It returns the engine's whole response as a `serde_json::Value`:

```rust
let response = Post::search(terms)
    .options(json!({ "attributesToHighlight": ["title"] }))
    .raw()
    .await?;
```

A hybrid search on Meilisearch or Turbopuffer sends a text query and a semantic query together, so its `raw` holds both answers under `results`, the text answer first:

```rust
let response = Post::search(terms).hybrid().raw().await?;

let text_hits = &response["results"][0]["hits"];
let semantic_hits = &response["results"][1]["hits"];
```

Laravel sets the parameters that page the results itself, from the search's `limit` and from `paginate`. In a text search, an option with one of those names, such as Meilisearch's `hitsPerPage`, replaces Laravel's value. An option that pages the results another way than Laravel did, such as Turbopuffer's `top_k` beside Laravel's `limit`, fails with an error that names both, because the engine can't take the two together. On Meilisearch and Turbopuffer, Laravel reads a [semantic or hybrid search](#semantic-search)'s first 1,000 matches and pages them itself, so a paging option fails there. Size those pages with `limit` or `paginate`. The `database` engine sends no request, so it ignores `options`, and `raw` fails on it.

<a name="semantic-search"></a>
## Semantic search

A text search finds the posts that contain the reader's words. Readers often describe what they want instead, though. A reader who types "pasta recipes" wants your post titled "How I make carbonara", which never says "pasta". Semantic search finds posts by meaning. An embedding model turns each post's text into an embedding, a list of numbers that places texts with similar meanings close together, and a search compares the embedding of the reader's terms with each post's embedding.

<a name="embedding-your-models"></a>
### Embedding your models

Laravel stores each post's embedding in a vector column of the `posts` table. Add the column in a migration with the number of dimensions your embedding model returns, such as 1,536 for OpenAI's `text-embedding-3-small`. Make the column nullable, because a post has no embedding until Laravel embeds it. To learn more about vector columns, check out the [schema builder guide's section on vector columns](schema.md#vector-columns):

```rust
table.vector("embedding", 1536).nullable();
```

Then add an `Option<db::Vector>` field for the column to the model, and mark it `embedding` with the same dimensions:

```rust
use laravel::db::Vector;
use laravel::model::model;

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
```

A model with a [document struct](#documents-with-other-fields) keeps its embedding field on the model too, because Laravel stores each embedding in the model's column. The embedding field is the only field such a model marks, and the document's fields keep their own marks:

```rust
use laravel::model::BelongsTo;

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

Laravel doesn't call an embedding provider itself, so your application registers an embedder: a function that receives a list of texts and returns one embedding for each text, in order. For example, this function in `src/embeddings.rs` embeds texts with OpenAI's embeddings API:

```rust
// src/embeddings.rs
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

pub async fn openai(api_key: String, texts: Vec<String>) -> laravel::Result<Vec<Vector>> {
    let response: Embeddings = client::post("https://api.openai.com/v1/embeddings")
        .token(&api_key)
        .json(json!({ "model": "text-embedding-3-small", "input": texts }))
        .ensure_successful()
        .await?
        .json()?;

    Ok(response.data.into_iter().map(|data| data.embedding).collect())
}
```

Register the function with `app.search().embed_with` in `src/app.rs`. In this example, the API key comes from a [custom config section](configuration.md#your-own-config-sections) that reads `OPENAI_API_KEY` from your `.env` file:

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
.with_services(|app| {
    let api_key = app.config().section::<OpenAi>().api_key.clone();

    app.search()
        .embed_with(move |texts| embeddings::openai(api_key.clone(), texts));
})
```

From then on, Laravel embeds a post each time it [syncs](#keeping-the-index-in-sync) the post, at most 100 posts at a time, and stores the embedding in the post's `embedding` column with a query, so storing the embedding doesn't sync the post again. That includes the `database` engine, which keeps no index but still embeds a post after each `create!` and after an `update!` that changes a marked field. To embed the posts you already have, run `search:import`, as [importing](#importing-and-flushing) describes.

By default, Laravel embeds a post's text fields, joined with blank lines. That includes the text fields of a [document struct](#documents-with-other-fields) that aren't columns, such as an author's name. If you'd rather embed other text, such as only the title of a post whose body is too long for your embedding model, return it from `embedding_input`. A post whose `embedding_input` returns text syncs on every update, because Laravel can't tell which columns the text reads:

```rust
impl Searchable for Post {
    fn embedding_input(&self) -> Option<String> {
        Some(self.title.clone())
    }
}
```

When the text is blank, Laravel stores no embedding and doesn't call your embedder, so semantic searches don't find that post. On the `database` engine, semantic search runs on PostgreSQL with the pgvector extension and on MariaDB 11.7 or later.

<a name="searching-by-meaning"></a>
### Searching by meaning

To rank the posts by how close their embedding is to the terms' embedding, most similar first, call `semantic`. Laravel embeds the terms with your embedder when the search runs. A semantic search doesn't match the posts' text at all, so in this example "pasta recipes" finds the carbonara post:

```rust
let posts = Post::search("pasta recipes").semantic().limit(10).get().await?;
```

Closeness is the cosine similarity of two embeddings, which is 1 for the same meaning and falls toward 0 for unrelated texts. A semantic search keeps the posts whose similarity is at least 0.6, and puts equally similar posts newest first. You may pass `min_similarity` to keep only closer matches, or to let in more distant ones:

```rust
let posts = Post::search(terms)
    .semantic()
    .min_similarity(0.75)
    .paginate(15)
    .await?;
```

The right threshold depends on your embedding model, because each model spreads its scores differently. For example, Typesense's built-in `ts/all-MiniLM-L12-v2` scores even closely related texts below about 0.56, so the default finds nothing there, while `BAAI/bge-small-en-v1.5` scores most texts between about 0.47 and 0.74. Try a few searches your readers would type, look at which posts each threshold keeps, and pass the one that keeps the posts you'd expect:

```rust
let posts = Post::search(terms)
    .semantic()
    .min_similarity(0.4)
    .paginate(15)
    .await?;
```

On Meilisearch and Turbopuffer, a semantic search reads its first 1,000 matches, so a page past them is empty.

Filters, `with`, `limit`, and pagination work as they do for a text search. Similarity is the order, so `order_by`, `latest`, and `oldest` don't compile after `semantic`, and a search that was ordered before `semantic` fails with an error that names the order. A semantic search still needs terms, so handle an empty search box before calling `search`, as [empty searches](#empty-searches) describes.

<a name="hybrid-search"></a>
### Hybrid search

A semantic search can miss a post that contains the reader's exact words, such as a product code, and a text search misses posts that say the same thing in other words. A hybrid search combines both. When you call `hybrid`, Laravel ranks the first 1,000 text matches and the first 1,000 semantic matches together, so the posts that both rankings place high come first:

```rust
let posts = Post::search(terms).hybrid().paginate(15).await?;
```

Both rankings count the same by default. If you'd like meaning to count for more, such as on a help center whose readers rarely know the right words, pass `weights` with the text weight and the semantic weight:

```rust
let posts = Post::search(terms)
    .hybrid()
    .weights(1.0, 2.0)
    .paginate(15)
    .await?;
```

`min_similarity` sets the least similarity of a hybrid search's semantic matches, so a post that's neither close in meaning nor contains the reader's words never appears. A hybrid search has at most 1,000 results, so a page past them is empty.

On the `database` engine, Meilisearch, and Turbopuffer, Laravel combines the two rankings by each post's position in them. Typesense combines the rankings itself, so posts that rank close together may come in another order there. On every engine, the text ranking follows the engine's own relevance, as [how each engine matches](#how-each-engine-matches) describes, so a hybrid search's order may differ between engines too.

<a name="letting-the-engine-embed"></a>
### Letting the engine embed

If you'd rather not call an embedding provider from your application, Meilisearch, Typesense, and Turbopuffer can embed your posts and the reader's terms themselves. Leave out the embedding field and `embed_with`, and tell the engine which model to use. `semantic` and `hybrid` then work as they do with your own embeddings, and Laravel ignores `embedding_input`.

On Typesense, set `TYPESENSE_EMBEDDING_MODEL` to a model Typesense runs, such as its built-in `ts/all-MiniLM-L12-v2`. Then run `search:index`, which adds an `embedding` field that Typesense computes from the post's text fields:

```ini
TYPESENSE_EMBEDDING_MODEL=ts/all-MiniLM-L12-v2
```

On Turbopuffer, set `TURBOPUFFER_EMBEDDING_MODEL` to one of [Turbopuffer's embedding models](https://turbopuffer.com/docs/embedding) available in your region. Laravel writes each post's text fields, joined with blank lines, to an `embedding_input` attribute that Turbopuffer embeds. Turbopuffer bills each token it embeds, so run `search:import` once to embed the posts you already have rather than on every deploy:

```ini
TURBOPUFFER_EMBEDDING_MODEL=nvidia/nemotron-3-embed-8b
```

On Meilisearch, add an embedder to the index's settings yourself, such as a Hugging Face or OpenAI embedder with a `documentTemplate` that names the post's fields, as [Meilisearch's AI-powered search guide](https://www.meilisearch.com/docs/capabilities/hybrid_search/getting_started) describes. Then set `MEILISEARCH_EMBEDDER` to the embedder's name:

```ini
MEILISEARCH_EMBEDDER=posts
```

A semantic search of a model that has neither an embedding field nor the engine's variable fails with an error that names both ways to add embeddings.

<a name="keeping-the-index-in-sync"></a>
## Keeping the index in sync

An engine that stores a copy of each searchable row needs every write to reach that copy. Laravel syncs a searchable model after each `create!`, `update!`, `delete`, and `destroy`, once the write's [transaction](database.md#transactions) commits. A write in a transaction that rolls back doesn't sync.

Meilisearch applies each write in the background, so a post may take a moment to appear in its searches after the write returns. Typesense and Turbopuffer search a write as soon as it returns.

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

If the engine fails while it syncs, such as when the search service is down, the write still succeeds, because the row is already saved. Laravel [reports](errors.md#reporting-errors) the failure instead. The report names the model and key of the row whose change the index missed, and `create!`, `update!`, `delete`, or the transaction around them returns as usual. Once the service is back, pass the rows that missed their sync to `search::sync`, or run `search:import` to send the index the whole table. With [`SEARCH_QUEUE`](#queueing-syncs) set, the write only dispatches the sync job, and a job that fails tries again up to 10 times before it lands in your failed jobs.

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

When you make an existing model searchable, its rows aren't in the index yet. The `search:import` command adds every row that `indexed` returns, 500 at a time. Pass it the model's struct name or its index's name, with or without the `SEARCH_PREFIX`:

```shell
cargo run -- search:import Post
```

To start from an empty index, such as after you change which fields are marked, add `--fresh`. The `search:flush` command removes every row from a model's index:

```shell
cargo run -- search:import Post --fresh

cargo run -- search:flush Post
```

Meilisearch and Turbopuffer flush an index by removing its rows, and Typesense deletes the collection, which the next write or `search:index` creates again. On the `database` engine both commands report that there's nothing to do.

For a model with an [embedding field](#embedding-your-models), `search:import` also embeds the rows whose embedding is NULL, such as the posts you had before you added the column, and sends the other rows' stored embeddings without embedding them again. On the `database` engine, the table is the index, so `search:import` reads only the rows without an embedding and embeds them.

<a name="custom-engines"></a>
## Custom engines

If you'd like to search with a service Laravel doesn't include, such as Algolia, implement `search::Engine` for a type of your own. An engine stores the documents Laravel sends it and answers each search with the keys of the matching rows. Laravel checks each search's filters and orders against the marks first, and then loads the models for the keys the engine returns:

```rust
use laravel::search::{Document, Engine, Hits, Index, Search, SyncedIndex};
use serde_json::Value;

pub struct Algolia {
    pub app_id: String,
}

impl Engine for Algolia {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        // Send the documents to `index.name`...
        todo!()
    }

    async fn delete(&self, index: &Index, keys: &[Value]) -> laravel::Result<()> {
        // Remove the documents with these keys...
        todo!()
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        // Translate `search.terms`, `search.filter`, and `search.sort`, then return the keys...
        todo!()
    }

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        // Remove every document...
        todo!()
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<SyncedIndex> {
        // Create the index if it's missing, push its settings from `index.fields`, and return
        // `SyncedIndex::Created` or `SyncedIndex::Existing`...
        todo!()
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<()> {
        // Delete the index...
        todo!()
    }
}
```

Next, choose the engine in your search [configuration file](configuration.md#config-files) and give it the settings it needs. `EngineConfig::custom` names the engine, and `settings` takes a type of your own:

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

Then register the engine under the same name in `src/app.rs`. The factory runs on the application's first search or sync, and reads the settings with `definition.settings`:

```rust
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

A package may register its engine in its [service provider's](packages.md#service-providers) `register` method instead. If no engine is registered under the configured name, the application fails to start with an error that names it.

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

The fake also answers [semantic and hybrid searches](#semantic-search). It ranks the posts by the cosine similarity of the embeddings that the syncs stored, so give a test an embedder whose embeddings you can predict instead of calling your embedding provider. For example, this test app's embedder counts a few topic words in each text. It replaces the embedder your application registers in `src/app.rs`, because a later `embed_with` replaces an earlier one:

```rust
use laravel::db::Vector;
use laravel::testing::prelude::*;

/// Count the words about pasta and dessert, plus 1, so that no embedding is all zeros.
fn topics(text: &str) -> Vector {
    let text = text.to_lowercase();
    let count = |words: &[&str]| words.iter().filter(|word| text.contains(*word)).count() as f32;

    vec![count(&["pasta", "carbonara"]), count(&["cake", "dessert"]), 1.0].into()
}

fn app_with_topics() -> Application {
    app::testing::configure()
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                Ok(texts.iter().map(|text| topics(text)).collect())
            });
        })
        .create()
}

#[laravel::test(app = app_with_topics)]
async fn pasta_finds_the_carbonara_post(app: Application) -> laravel::Result<()> {
    let _index = search::fake();
    create!(Post { title: "How I make carbonara", body: "Guanciale and eggs." }).await?;

    let posts = Post::search("pasta").semantic().get().await?;
    assert_eq!(posts[0].title, "How I make carbonara");

    Ok(())
}
```

The test embedder returns embeddings of 3 dimensions, so mark the model's embedding field and create its column with the same number in your test database. A sync still stores each embedding in the table, so run these tests on PostgreSQL with pgvector or on MariaDB.

> [!NOTE]
> On MySQL and MariaDB, a full-text search doesn't find rows that the current transaction wrote until it commits. A test with [`refresh_database`](testing.md#refreshing-the-database) never commits, so a search there only finds a `full_text` match with `search::fake()` or on PostgreSQL.

//! The remote search engines, through the HTTP fake: each test asserts the exact requests an
//! engine sends and how Laravel reads the responses. The `live` module runs the same searches
//! against real servers.

use std::collections::BTreeMap;

use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::config::search::{
    EngineConfig, MeilisearchEngine, Search as SearchConfig, TurbopufferEngine, TypesenseEngine,
};
use laravel::db::{self, col};
use laravel::http::client::{self, Request};
use laravel::model::{BelongsTo, create, model};
use laravel::search::{self, Searchable};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

use crate::search::Author;

#[model(searchable)]
pub struct Article {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search]
    pub body: String,
    #[search(filter)]
    pub published: bool,
    #[search(filter, sort)]
    pub rank: i64,
}

impl Searchable for Article {}

#[model(searchable(document = NoteDocument))]
pub struct Note {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    #[belongs_to]
    pub author: BelongsTo<Author>,
}

#[derive(search::Document)]
pub struct NoteDocument {
    #[search(weight = 2)]
    title: String,
    #[search(filter)]
    author: String,
}

impl From<&Note> for NoteDocument {
    fn from(note: &Note) -> Self {
        Self {
            title: note.title.clone(),
            author: note.author.name.clone(),
        }
    }
}

impl Searchable for Note {
    fn indexed(query: db::Builder<Self>) -> db::Builder<Self> {
        query.with(Note::author)
    }
}

async fn app(directory: &crate::support::TempDir, engine: EngineConfig) -> Application {
    app_with(
        directory,
        SearchConfig {
            engine,
            ..SearchConfig::default()
        },
    )
    .await
}

async fn app_with(directory: &crate::support::TempDir, search: SearchConfig) -> Application {
    let url = format!("sqlite://{}?mode=rwc", directory.join("search.sqlite").display());
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.add_connection("primary", ConnectionConfig::new(url));
            config.set(search);
        })
        .create();
    app.scope(async || {
        let connection = db::default_connection()?;
        connection
            .schema()
            .create("authors", |table| {
                table.id();
                table.string("name");
            })
            .await?;
        connection
            .schema()
            .create("articles", |table| {
                table.id();
                table.string("title");
                table.text("body");
                table.boolean("published");
                table.big_integer("rank");
            })
            .await?;
        connection
            .schema()
            .create("notes", |table| {
                table.id();
                table.big_integer("author_id");
                table.string("title");
            })
            .await?;
        search::without_syncing(async {
            create!(Author { name: "Taylor" }).await?;
            for (title, body, published, rank) in [
                ("Rust for web developers", "Ownership", true, 30),
                ("Go concurrency", "Channels and rust futures", true, 10),
                ("Rust drafts", "Unfinished", false, 5),
            ] {
                create!(Article {
                    title,
                    body,
                    published,
                    rank
                })
                .await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await
    })
    .await
    .unwrap();

    app
}

fn meilisearch() -> EngineConfig {
    EngineConfig::Meilisearch(MeilisearchEngine {
        host: "http://meili.test".into(),
        key: Some("secret".into()),
    })
}

fn typesense() -> EngineConfig {
    EngineConfig::Typesense(TypesenseEngine {
        host: "typesense.test".into(),
        port: 8108,
        protocol: "http".into(),
        api_key: Some("xyz".into()),
    })
}

fn turbopuffer() -> EngineConfig {
    EngineConfig::Turbopuffer(TurbopufferEngine {
        api_key: Some("tpuf".into()),
        region: "gcp-us-central1".into(),
        base_url: None,
    })
}

fn query(request: &Request) -> BTreeMap<String, String> {
    let url = url::Url::parse(request.url()).unwrap();
    url.query_pairs().into_owned().collect()
}

fn path(request: &Request) -> String {
    let url = url::Url::parse(request.url()).unwrap();
    format!("{} {}", request.method(), url.path())
}

fn titles(articles: &[Article]) -> Vec<&str> {
    articles.iter().map(|article| article.title.as_str()).collect()
}

#[tokio::test]
async fn meilisearch_writes_searches_and_derives_settings_from_the_marks() {
    let directory = crate::support::TempDir::new("search-meilisearch");
    let app = app(&directory, meilisearch()).await;
    app.scope(async || {
        let http = client::fake()
            .with(
                "meili.test/indexes/articles/search",
                json!({ "hits": [{ "id": 2 }, { "id": 99 }, { "id": 1 }], "totalHits": 3 }),
            )
            .with("meili.test/indexes/articles", 404)
            .with(
                "meili.test/indexes/articles/settings/ranking-rules",
                json!([
                    "words",
                    "typo",
                    "proximity",
                    "attributeRank",
                    "sort",
                    "wordPosition",
                    "exactness"
                ]),
            )
            .with("*", json!({ "taskUid": 1 }))
            .prevent_stray_requests();

        let article = create!(Article {
            title: "Typesense notes",
            body: "Collections",
            published: true,
            rank: 7
        })
        .await?;
        let found = Article::search("rust")
            .filter(Article::published.eq(true) & !Article::rank.is_in([1, 2]))
            .order_by(Article::rank.desc())
            .options(json!({ "matchingStrategy": "all" }))
            .get()
            .await?;
        // The engine's order holds, and 99, whose row is gone, is dropped.
        assert_eq!(titles(&found), ["Go concurrency", "Rust for web developers"]);
        let page = Article::search("rust").paginate(2).await?;
        assert_eq!(page.total(), 3);
        article.delete().await?;
        app.command("search:index Article").await.assert_successful();

        let sent = http.sent();
        let summary: Vec<String> = sent.iter().map(path).collect();
        assert_eq!(
            summary,
            [
                "POST /indexes/articles/documents",
                "POST /indexes/articles/search",
                "POST /indexes/articles/search",
                "POST /indexes/articles/documents/delete-batch",
                "GET /indexes/articles",
                "POST /indexes",
                "GET /indexes/articles/settings/ranking-rules",
                "PATCH /indexes/articles/settings",
            ]
        );
        assert!(
            sent.iter()
                .all(|request| request.has_header("authorization", "Bearer secret"))
        );
        assert_eq!(query(&sent[0]), BTreeMap::from([("primaryKey".into(), "id".into())]));
        assert_eq!(
            sent[0].json::<Value>()?,
            json!([{ "id": 4, "title": "Typesense notes", "body": "Collections", "published": true, "rank": 7 }])
        );
        assert_eq!(
            sent[1].json::<Value>()?,
            json!({
                "q": "rust",
                "filter": "published = true AND NOT (rank IN [1, 2])",
                "sort": ["rank:desc"],
                "hitsPerPage": 1000,
                "page": 1,
                "attributesToRetrieve": ["id"],
                "matchingStrategy": "all",
            })
        );
        assert_eq!(
            sent[2].json::<Value>()?,
            json!({ "q": "rust", "hitsPerPage": 2, "page": 1, "attributesToRetrieve": ["id"] })
        );
        assert_eq!(sent[3].json::<Value>()?, json!([4]));
        assert_eq!(
            sent[5].json::<Value>()?,
            json!({ "uid": "articles", "primaryKey": "id" })
        );
        assert_eq!(
            sent[7].json::<Value>()?,
            json!({
                "searchableAttributes": ["title", "body"],
                "filterableAttributes": ["id", "published", "rank"],
                "sortableAttributes": ["id", "rank"],
                "rankingRules": ["sort", "words", "typo", "proximity", "attributeRank", "wordPosition", "exactness"],
            })
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn meilisearch_quotes_text_and_returns_the_raw_response() {
    let directory = crate::support::TempDir::new("search-meilisearch-raw");
    let app = app(&directory, meilisearch()).await;
    app.scope(async || {
        let response = json!({ "hits": [], "totalHits": 0, "processingTimeMs": 1 });
        let http = client::fake().with("*", response.clone()).prevent_stray_requests();

        let raw = Article::search("rust")
            .filter(Article::rank.between(1, 9) | Article::id.eq(3))
            .limit(5)
            .raw()
            .await?;
        assert_eq!(raw, response);
        assert_eq!(
            http.sent()[0].json::<Value>()?,
            json!({
                "q": "rust",
                "filter": "rank 1 TO 9 OR id = 3",
                "hitsPerPage": 5,
                "page": 1,
                "attributesToRetrieve": ["id"],
            })
        );

        let error = Article::search("rust")
            .filter(Article::title.eq("x"))
            .get()
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "a search of `Article` can't filter on `title`, which isn't marked `#[search(filter)]`; add `filter` to \
             the `#[search(..)]` of `Article`'s `title` field"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn typesense_creates_the_collection_on_the_first_write_and_reads_text_keys() {
    let directory = crate::support::TempDir::new("search-typesense");
    let app = app(&directory, typesense()).await;
    app.scope(async || {
        let http = client::fake()
            .with(
                "typesense.test:8108/collections/articles/documents/import*",
                client::sequence()
                    .push(404)
                    .push(client::response().body("{\"success\":true}\n")),
            )
            .with(
                "typesense.test:8108/collections/articles/documents/search*",
                json!({ "hits": [{ "document": { "id": "2" } }, { "document": { "id": "1" } }], "found": 2 }),
            )
            .with("*", json!({}))
            .prevent_stray_requests();

        create!(Article {
            title: "Typesense notes, part `2`",
            body: "Collections",
            published: true,
            rank: 7
        })
        .await?;
        let found = Article::search("rust")
            .filter(Article::published.eq(true) & Article::rank.ge(10) & !Article::id.is_in([3]))
            .latest(Article::rank)
            .get()
            .await?;
        assert_eq!(titles(&found), ["Go concurrency", "Rust for web developers"]);

        let sent = http.sent();
        let summary: Vec<String> = sent.iter().map(path).collect();
        assert_eq!(
            summary,
            [
                "POST /collections/articles/documents/import",
                "POST /collections",
                "POST /collections/articles/documents/import",
                "GET /collections/articles/documents/search",
            ]
        );
        assert!(sent.iter().all(|request| request.has_header("x-typesense-api-key", "xyz")));
        assert_eq!(query(&sent[0]), BTreeMap::from([("action".into(), "upsert".into())]));
        let line: Value = serde_json::from_slice(sent[2].body().strip_suffix(b"\n").unwrap())?;
        assert_eq!(
            line,
            json!({ "id": "4", "title": "Typesense notes, part `2`", "body": "Collections", "published": true, "rank": 7 })
        );
        assert_eq!(
            sent[1].json::<Value>()?,
            json!({
                "name": "articles",
                "fields": [
                    { "name": "title", "type": "string", "facet": false, "optional": false },
                    { "name": "body", "type": "string", "facet": false, "optional": false },
                    { "name": "published", "type": "bool", "facet": true, "optional": false },
                    { "name": "rank", "type": "int64", "facet": true, "optional": false, "sort": true },
                ],
            })
        );
        assert_eq!(
            query(&sent[3]),
            BTreeMap::from([
                ("q".into(), "rust".into()),
                ("query_by".into(), "title,body".into()),
                ("query_by_weights".into(), "3,1".into()),
                ("filter_by".into(), "(published:=true) && (rank:>=10) && (id:!=[`3`])".into()),
                ("sort_by".into(), "rank:desc".into()),
                ("include_fields".into(), "id".into()),
                ("offset".into(), "0".into()),
                ("limit".into(), "250".into()),
            ])
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn turbopuffer_ranks_by_weighted_bm25_counts_matches_and_refuses_orders() {
    let directory = crate::support::TempDir::new("search-turbopuffer");
    let app = app(&directory, turbopuffer()).await;
    app.scope(async || {
        let http = client::fake()
            .with(
                "gcp-us-central1.turbopuffer.com/v2/namespaces/articles/query",
                |request: &Request| {
                    if request.json::<Value>().unwrap().get("aggregate_by").is_some() {
                        json!({ "aggregations": { "count": 2 } })
                    } else {
                        json!({ "rows": [{ "id": 1, "$dist": 2.5 }, { "id": 2, "$dist": 1.0 }] })
                    }
                },
            )
            .with("*", json!({ "status": "OK" }))
            .prevent_stray_requests();

        create!(Article {
            title: "Turbopuffer notes",
            body: "Namespaces",
            published: false,
            rank: 7
        })
        .await?;
        let page = Article::search("rust")
            .filter(Article::published.eq(true) & !Article::rank.lt(3))
            .paginate(2)
            .await?;
        assert_eq!(titles(page.items()), ["Rust for web developers", "Go concurrency"]);
        assert_eq!(page.total(), 2);
        // Only a page reads the total, so `keys` sends no count query.
        assert_eq!(Article::search("rust").keys().await?, [1, 2]);
        let error = Article::search("rust").order_by(Article::rank.asc()).get().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Turbopuffer can't order a search of `articles`: it ranks a search by its text's BM25 score or by one \
             attribute, not both, and every search has text; remove `order_by`, or search with another engine"
        );

        let sent = http.sent();
        assert!(sent.iter().all(|request| request.has_header("authorization", "Bearer tpuf")));
        assert_eq!(
            sent[0].json::<Value>()?,
            json!({
                "upsert_rows": [{ "id": 4, "title": "Turbopuffer notes", "body": "Namespaces", "published": false, "rank": 7 }],
                "schema": {
                    "id": "uint",
                    "title": { "type": "string", "full_text_search": true },
                    "body": { "type": "string", "full_text_search": true },
                    "published": "bool",
                    "rank": "int",
                },
            })
        );
        let filters = json!(["And", [["published", "Eq", true], ["Not", ["rank", "Lt", 3]]]]);
        assert_eq!(
            sent[1].json::<Value>()?,
            json!({
                "rank_by": ["Sum", [["Product", 3, ["title", "BM25", "rust"]], ["body", "BM25", "rust"]]],
                "filters": filters,
                "offset": 0,
                "limit": 2,
            })
        );
        assert_eq!(
            sent[2].json::<Value>()?,
            json!({
                "aggregate_by": { "count": ["Count"] },
                "filters": ["And", [
                    ["Or", [["title", "ContainsAnyToken", "rust"], ["body", "ContainsAnyToken", "rust"]]],
                    filters,
                ]],
            })
        );
        assert_eq!(sent[3].json::<Value>()?["aggregate_by"], Value::Null);
        assert_eq!(sent.len(), 4, "the refused order sends nothing");
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn documents_index_the_fields_their_struct_marks() {
    let directory = crate::support::TempDir::new("search-documents");
    let app = app(&directory, meilisearch()).await;
    app.scope(async || {
        let http = client::fake()
            .with("*/search", json!({ "hits": [{ "id": 1 }], "totalHits": 1 }))
            .with("*", json!({ "taskUid": 1 }))
            .prevent_stray_requests();

        create!(Note {
            author_id: 1,
            title: "Release notes"
        })
        .await?;
        let notes = Note::search("release").filter(col("author").eq("Taylor")).get().await?;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].author.name, "Taylor", "the results load `indexed`'s relations");

        let sent = http.sent();
        assert_eq!(
            sent[0].json::<Value>()?,
            json!([{ "id": 1, "title": "Release notes", "author": "Taylor" }])
        );
        assert_eq!(sent[1].json::<Value>()?["filter"], json!("author = \"Taylor\""));
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_database_engine_rejects_a_document_field_that_isnt_a_column() {
    let directory = crate::support::TempDir::new("search-documents-database");
    let app = app(&directory, EngineConfig::Database).await;
    app.scope(async || {
        create!(Note {
            author_id: 1,
            title: "Release notes"
        })
        .await?;
        let found = Note::search("release").get().await?;
        assert_eq!(found.len(), 1);
        let error = Note::search("release")
            .filter(col("author").eq("Taylor"))
            .get()
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the `database` engine can't filter or order a search of `Note` by `author`, because `author` is a \
             field of the search document and not a column of `notes`; set `SEARCH_ENGINE` to an engine with an \
             index, or use a column"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_discard_engine_keeps_and_finds_nothing() {
    let directory = crate::support::TempDir::new("search-discard");
    let app = app(&directory, EngineConfig::Discard).await;
    app.scope(async || {
        let http = client::fake().prevent_stray_requests();
        create!(Article {
            title: "Rust again",
            body: "More",
            published: true,
            rank: 1
        })
        .await?;
        assert!(Article::search("rust").get().await?.is_empty());
        assert!(http.sent().is_empty());
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

mod custom {
    use std::sync::{Arc, Mutex};

    use laravel::foundation::StartupError;
    use laravel::search::{Document, Engine, Hits, Index, Search};

    use super::*;

    #[derive(Debug)]
    struct Settings {
        keys: Vec<i64>,
    }

    struct Fixed {
        keys: Vec<i64>,
        written: Arc<Mutex<Vec<String>>>,
    }

    impl Engine for Fixed {
        async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
            let mut written = self.written.lock().unwrap();
            written.extend(
                documents
                    .iter()
                    .map(|document| format!("{} {}", index.name, document.key)),
            );
            Ok(())
        }

        async fn delete(&self, _index: &Index, _keys: &[Value]) -> laravel::Result<()> {
            Ok(())
        }

        async fn search(&self, _index: &Index, search: &Search) -> laravel::Result<Hits> {
            assert_eq!(search.terms, "rust");
            Ok(Hits::new(
                self.keys.iter().map(|key| json!(key)).collect(),
                self.keys.len() as u64,
            ))
        }

        async fn flush(&self, _index: &Index) -> laravel::Result<()> {
            Ok(())
        }

        async fn sync_index(&self, _index: &Index) -> laravel::Result<()> {
            Ok(())
        }

        async fn delete_index(&self, _name: &str) -> laravel::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_registered_engine_reads_its_settings_and_answers_searches() {
        let directory = crate::support::TempDir::new("search-custom");
        let url = format!("sqlite://{}?mode=rwc", directory.join("search.sqlite").display());
        let written = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&written);
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(move |config, _| {
                config.database.default = "primary".into();
                config.database.add_connection("primary", ConnectionConfig::new(url));
                config.set(SearchConfig {
                    engine: EngineConfig::custom("fixed")
                        .settings(Settings { keys: vec![2, 1] })
                        .into(),
                    ..SearchConfig::default()
                });
            })
            .with_services(move |app| {
                let written = Arc::clone(&shared);
                app.search().extend("fixed", move |_app, definition| {
                    let keys = definition.settings::<Settings>().map(|settings| settings.keys.clone());
                    let written = Arc::clone(&written);
                    async move { Ok(Fixed { keys: keys?, written }) }
                });
            })
            .create();
        app.scope(async || {
            db::default_connection()?
                .schema()
                .create("articles", |table| {
                    table.id();
                    table.string("title");
                    table.text("body");
                    table.boolean("published");
                    table.big_integer("rank");
                })
                .await?;
            for title in ["First", "Second"] {
                create!(Article {
                    title,
                    body: "",
                    published: true,
                    rank: 1
                })
                .await?;
            }
            assert_eq!(titles(&Article::search("rust").get().await?), ["Second", "First"]);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        assert_eq!(*written.lock().unwrap(), ["articles 1", "articles 2"]);
    }

    #[tokio::test]
    async fn an_unregistered_engine_fails_at_startup() {
        let error = Application::configure()
            .replace_env(Env::from_iter([("SEARCH_ENGINE", "algolia")]))
            .try_create()
            .unwrap_err();
        assert_eq!(
            error,
            StartupError::Search(
                "`SEARCH_ENGINE` is set to `algolia`, which isn't a search engine: use `database`, `discard`, \
                 `meilisearch`, `turbopuffer`, `typesense`, or an engine registered with \
                 `app.search().extend(\"algolia\", ..)`"
                    .into()
            )
        );
    }
}

/// The same searches against real servers, each run in indexes of its own, which it deletes by
/// name afterward, even when an assertion fails. Start them as the guide's testing section shows.
mod live {
    use std::panic::AssertUnwindSafe;
    use std::time::Duration;

    use futures_util::FutureExt as _;

    use super::*;

    /// A prefix no other run shares, so a run only touches the indexes it creates.
    fn prefix() -> String {
        format!("omega_rust_test_{}_", ulid::Ulid::new().to_string().to_lowercase())
    }

    fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("set `{name}` to run this test"))
    }

    async fn live_app(directory: &crate::support::TempDir, engine: EngineConfig, prefix: &str) -> Application {
        app_with(
            directory,
            SearchConfig {
                engine,
                prefix: prefix.to_owned(),
                ..SearchConfig::default()
            },
        )
        .await
    }

    /// Run `body`, then delete the `articles` index this run created, then report `body`'s failure.
    async fn with_cleanup(app: &Application, body: impl Future<Output = laravel::Result<()>>) {
        let outcome = AssertUnwindSafe(app.scope(async || body.await)).catch_unwind().await;
        app.command("search:delete-index Article").await.assert_successful();
        match outcome {
            Ok(result) => result.unwrap(),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Wait until `found` returns `expected`, for engines that apply writes in the background.
    async fn eventually<T: PartialEq + std::fmt::Debug>(
        expected: T,
        mut found: impl AsyncFnMut() -> laravel::Result<T>,
    ) -> laravel::Result<()> {
        let mut last = None;
        for _ in 0..100 {
            let value = found().await?;
            if value == expected {
                return Ok(());
            }
            last = Some(value);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("expected {expected:?}, but the engine still returns {last:?}");
    }

    async fn keys(search: search::Query<Article>) -> laravel::Result<Vec<i64>> {
        search.keys().await
    }

    async fn sorted(search: search::Query<Article>) -> laravel::Result<Vec<i64>> {
        let mut keys = search.keys().await?;
        keys.sort_unstable();
        Ok(keys)
    }

    /// The searches every engine answers the same way, after `search:index` and `search:import`.
    async fn exercise(app: &Application, orders: bool) -> laravel::Result<()> {
        app.command("search:index Article").await.assert_successful();
        app.command("search:import Article").await.assert_successful();
        eventually(vec![1, 2, 3], async || sorted(Article::search("rust")).await).await?;

        // `title` weighs 3, so the posts with `rust` in their title rank above the one with it in
        // its body.
        let ranked = keys(Article::search("rust")).await?;
        assert_eq!(ranked.last(), Some(&2), "{ranked:?}");
        assert_eq!(
            sorted(Article::search("rust").filter(Article::published.eq(true))).await?,
            [1, 2]
        );
        assert_eq!(
            sorted(Article::search("rust").filter(Article::rank.between(1, 40) & !Article::rank.is_in([10]))).await?,
            [1, 3]
        );
        assert_eq!(
            sorted(Article::search("rust").filter(Article::rank.lt(6) | Article::rank.gt(29))).await?,
            [1, 3]
        );
        if orders {
            assert_eq!(
                keys(Article::search("rust").order_by(Article::rank.asc())).await?,
                [3, 2, 1]
            );
            assert_eq!(
                keys(
                    Article::search("rust")
                        .filter(Article::published.eq(true))
                        .latest(Article::rank)
                )
                .await?,
                [1, 2]
            );
        }
        let page = Article::search("rust").paginate(2).await?;
        assert_eq!((page.items().len(), page.total()), (2, 3));
        assert!(Article::search("kubernetes").get().await?.is_empty());

        Article::find(3)
            .await?
            .expect("the drafts post exists")
            .delete()
            .await?;
        eventually(vec![1, 2], async || sorted(Article::search("rust")).await).await?;

        app.command("search:flush Article").await.assert_successful();
        eventually(Vec::new(), async || sorted(Article::search("rust")).await).await?;

        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_MEILISEARCH_URL and LARAVEL_TEST_MEILISEARCH_KEY pointing to a Meilisearch server"]
    async fn meilisearch() {
        let directory = crate::support::TempDir::new("search-live-meilisearch");
        let engine = EngineConfig::Meilisearch(MeilisearchEngine {
            host: var("LARAVEL_TEST_MEILISEARCH_URL"),
            key: Some(var("LARAVEL_TEST_MEILISEARCH_KEY")),
        });
        let app = live_app(&directory, engine, &prefix()).await;
        with_cleanup(&app, async {
            exercise(&app, true).await?;
            // `options` reaches the request, and `raw` returns Meilisearch's whole response.
            app.command("search:import Article").await.assert_successful();
            eventually(vec![1, 2], async || sorted(Article::search("rust")).await).await?;
            let raw = Article::search("rust")
                .filter(Article::id.eq(1))
                .options(json!({ "showRankingScore": true }))
                .raw()
                .await?;
            assert_eq!(
                (raw["query"].clone(), raw["totalHits"].clone()),
                (json!("rust"), json!(1))
            );
            assert!(raw["hits"][0]["_rankingScore"].is_number(), "{raw}");
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_TYPESENSE_URL and LARAVEL_TEST_TYPESENSE_KEY pointing to a Typesense server"]
    async fn typesense() {
        let directory = crate::support::TempDir::new("search-live-typesense");
        let url = url::Url::parse(&var("LARAVEL_TEST_TYPESENSE_URL")).unwrap();
        let engine = EngineConfig::Typesense(TypesenseEngine {
            host: url.host_str().unwrap().into(),
            port: url.port_or_known_default().unwrap(),
            protocol: url.scheme().into(),
            api_key: Some(var("LARAVEL_TEST_TYPESENSE_KEY")),
        });
        let app = live_app(&directory, engine, &prefix()).await;
        with_cleanup(&app, async {
            exercise(&app, true).await?;
            // Running it again on a collection that exists changes nothing.
            app.command("search:index Article").await.assert_successful();
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_TURBOPUFFER_KEY for a Turbopuffer account in gcp-us-central1; run with --nocapture to log the namespace"]
    async fn turbopuffer() {
        let directory = crate::support::TempDir::new("search-live-turbopuffer");
        let engine = EngineConfig::Turbopuffer(TurbopufferEngine {
            api_key: Some(var("LARAVEL_TEST_TURBOPUFFER_KEY")),
            region: "gcp-us-central1".into(),
            base_url: None,
        });
        let prefix = prefix();
        // The one namespace this run creates and deletes, logged so every run can be audited.
        let namespace = format!("{prefix}articles");
        eprintln!("turbopuffer namespace created: {namespace}");
        let app = live_app(&directory, engine, &prefix).await;
        // `with_cleanup` deletes the namespace before it rethrows a failure, and the guard logs it
        // after either.
        let _logged = Deleted(namespace);
        with_cleanup(&app, async { exercise(&app, false).await }).await;
    }

    struct Deleted(String);

    impl Drop for Deleted {
        fn drop(&mut self) {
            eprintln!("turbopuffer namespace deleted: {}", self.0);
        }
    }
}

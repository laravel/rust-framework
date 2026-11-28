//! The remote search engines, through the HTTP fake: each test asserts the exact requests an
//! engine sends and how Laravel reads the responses. The `live` module runs the same searches
//! against real servers.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::config::search::{
    EngineConfig, MeilisearchEmbedder, MeilisearchEngine, Search as SearchConfig, TurbopufferEngine, TypesenseEngine,
};
use laravel::db::{self, col};
use laravel::http::client::{self, Request};
use laravel::http::{Json, Request as HttpRequest};
use laravel::model::{BelongsTo, create, model, update};
use laravel::search::{self, Searchable};
use laravel::str::Uuid;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

use crate::search::Author;
use crate::search_semantic::{Memo, Recipe};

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

/// A model with optional filter fields, whose rows without a value every engine leaves out of a
/// comparison, even a negated one, as SQL does.
#[model(searchable)]
pub struct Review {
    #[search]
    pub id: i64,
    #[search]
    pub title: String,
    #[search(filter)]
    pub stars: Option<i64>,
    #[search(filter)]
    pub verified: Option<bool>,
}

impl Searchable for Review {}

/// A model with a UUID key that a search matches as text.
#[model(searchable)]
pub struct Ticket {
    #[search]
    pub id: Uuid,
    #[search]
    pub title: String,
}

impl Searchable for Ticket {}

/// The tickets again, through a search document that marks the UUID key.
#[model(table = "tickets", searchable(index = "ticket_documents", document = TicketDocument))]
pub struct Issue {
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

impl From<&Issue> for TicketDocument {
    fn from(issue: &Issue) -> Self {
        Self {
            id: issue.id,
            title: issue.title.clone(),
        }
    }
}

impl Searchable for Issue {}

/// A search for a key marked `#[search]` finds its row, the integer `Review` key and the UUID
/// `Ticket` keys alike, which share their first characters because each is a UUIDv7 made a
/// moment after the last. The key matches only whole, as on the `database` engine, so part of a
/// UUID finds nothing.
async fn keys_match_as_text() -> laravel::Result<()> {
    assert_eq!(Review::search("3").keys().await?, [3]);
    assert!(Review::search("33").keys().await?.is_empty());
    for ticket in Ticket::query().get().await? {
        assert_eq!(Ticket::search(ticket.id.to_string()).keys().await?, [ticket.id]);
        assert!(Ticket::search(&ticket.id.to_string()[..8]).keys().await?.is_empty());
        assert_eq!(
            Ticket::search(ticket.id.to_string().to_uppercase()).keys().await?,
            [ticket.id]
        );
    }

    Ok(())
}

/// A search document that marks a UUID key matches each key whole, and a filter on the key
/// still takes a `Uuid`.
async fn issues_match_their_keys() -> laravel::Result<()> {
    for issue in Issue::query().get().await? {
        assert_eq!(Issue::search(issue.id.to_string()).keys().await?, [issue.id]);
        let others = Issue::search("login").filter(Issue::id.ne(issue.id)).keys().await?;
        assert!(!others.contains(&issue.id));
    }

    Ok(())
}

/// The filters on `Review`'s optional fields, and the keys SQL finds for each. Typesense can't
/// filter on whether a field has a value, so `nulls` is false there.
async fn reviews_follow_sql_on_nulls(nulls: bool) -> laravel::Result<()> {
    let found = async |condition: db::Condition| -> laravel::Result<Vec<i64>> {
        let mut keys = Review::search("pasta").filter(condition).keys().await?;
        keys.sort_unstable();
        Ok(keys)
    };
    assert_eq!(found(Review::stars.ne(4)).await?, [3, 4]);
    assert_eq!(found(Review::stars.lt(4)).await?, [3]);
    assert_eq!(found(Review::stars.le(4)).await?, [1, 3]);
    assert_eq!(found(!Review::stars.ge(4)).await?, [3]);
    assert_eq!(found(Review::stars.is_not_in([4])).await?, [3, 4]);
    assert_eq!(found(!Review::stars.is_in([4, 5])).await?, [3]);
    assert_eq!(found(!Review::stars.between(3, 5)).await?, [3]);
    assert_eq!(found(!(Review::stars.eq(4) | Review::stars.eq(5))).await?, [3]);
    assert_eq!(found(Review::verified.ne(true)).await?, [3]);
    assert_eq!(found(!Review::verified.eq(false)).await?, [1, 4]);
    if nulls {
        assert_eq!(found(Review::stars.is_null()).await?, [2]);
        assert_eq!(found(Review::stars.is_not_null()).await?, [1, 3, 4]);
        assert_eq!(found(!Review::stars.is_null() & Review::stars.ne(5)).await?, [1, 3]);
    }

    Ok(())
}

/// A model with both a search document and an embedding: the document holds the author's name,
/// and the model holds the embedding of the document's text.
#[model(searchable(document = DishDocument))]
pub struct Dish {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    #[search(embedding, dimensions = 4)]
    pub embedding: Option<db::Vector>,
    #[belongs_to]
    pub author: BelongsTo<Author>,
}

#[derive(search::Document)]
pub struct DishDocument {
    #[search]
    title: String,
    #[search(text, filter)]
    author: String,
}

impl From<&Dish> for DishDocument {
    fn from(dish: &Dish) -> Self {
        Self {
            title: dish.title.clone(),
            author: dish.author.name.clone(),
        }
    }
}

impl Searchable for Dish {
    fn indexed(query: db::Builder<Self>) -> db::Builder<Self> {
        query.with(Dish::author)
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
    app_on(ConnectionConfig::new(url), search).await
}

async fn app_on(connection: ConnectionConfig, search: SearchConfig) -> Application {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.add_connection("primary", connection);
            config.set(search);
        })
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                Ok(texts
                    .iter()
                    .map(|text| crate::search_semantic::keywords(text))
                    .collect())
            });
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/articles", |request: HttpRequest| async move {
                    let terms = request.query("q").unwrap_or_default();
                    Ok::<_, laravel::Error>(Json(Article::search(terms).paginate(1000).await?))
                });
                route.get("/memos", |request: HttpRequest| async move {
                    let terms = request.query("q").unwrap_or_default();
                    Ok::<_, laravel::Error>(Json(Memo::search(terms).semantic().paginate(1).await?))
                });
            });
        })
        .create();
    app.scope(async || {
        crate::search_semantic::create_tables().await?;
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
            .create("reviews", |table| {
                table.id();
                table.string("title");
                table.big_integer("stars").nullable();
                table.boolean("verified").nullable();
            })
            .await?;
        connection
            .schema()
            .create("tickets", |table| {
                table.uuid("id").primary();
                table.string("title");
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
        let vectors = matches!(connection.driver(), db::Driver::Postgres | db::Driver::MariaDb);
        connection
            .schema()
            .create("dishes", |table| {
                table.id();
                table.big_integer("author_id");
                table.string("title");
                if vectors {
                    table.vector("embedding", 4).nullable();
                } else {
                    table.text("embedding").nullable();
                }
            })
            .await?;
        search::without_syncing(async || {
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
            for (stars, verified) in [
                (Some(4), Some(true)),
                (None, None),
                (Some(2), Some(false)),
                (Some(5), Some(true)),
            ] {
                create!(Review {
                    title: "Pasta night",
                    stars,
                    verified
                })
                .await?;
            }
            create!(Ticket { title: "Broken login" }).await?;
            create!(Ticket { title: "Slow search" }).await?;
            Ok(())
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
        embedder: None,
    })
}

fn typesense() -> EngineConfig {
    EngineConfig::Typesense(TypesenseEngine {
        host: "typesense.test".into(),
        port: 8108,
        protocol: "http".into(),
        api_key: Some("xyz".into()),
        embedding_model: None,
    })
}

fn turbopuffer() -> EngineConfig {
    EngineConfig::Turbopuffer(TurbopufferEngine {
        api_key: Some("tpuf".into()),
        region: "gcp-us-central1".into(),
        base_url: None,
        embedding_model: None,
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
            .with(
                "meili.test/indexes/articles",
                client::sequence().push(404).push(json!({ "uid": "articles" })),
            )
            // A new index's settings, the answer to the update, then the settings after it, in
            // Meilisearch's own order.
            .with(
                "meili.test/indexes/articles/settings",
                client::sequence()
                    .push(json!({
                        "searchableAttributes": ["*"],
                        "filterableAttributes": [],
                        "sortableAttributes": [],
                        "rankingRules": ["words", "typo", "proximity", "attributeRank", "sort", "wordPosition", "exactness"],
                        "pagination": { "maxTotalHits": 1000 },
                    }))
                    .push(json!({ "taskUid": 2 }))
                    .push(json!({
                        "displayedAttributes": ["*"],
                        "searchableAttributes": ["title", "body"],
                        "filterableAttributes": ["rank", "id", "published"],
                        "sortableAttributes": ["rank", "id"],
                        "rankingRules": ["sort", "words", "typo", "proximity", "attributeRank", "wordPosition", "exactness"],
                        "pagination": { "maxTotalHits": 10000 },
                    })),
            )
            .with("meili.test/tasks/1", json!({ "uid": 1, "status": "succeeded" }))
            .with("meili.test/tasks/2", json!({ "uid": 2, "status": "succeeded" }))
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
        app.command("search:index Article")
            .await
            .assert_successful()
            .assert_error_output_contains("Index `articles` created.");
        // The settings already match, so the second run updates nothing.
        app.command("search:index Article")
            .await
            .assert_successful()
            .assert_error_output_contains("Index `articles` is up to date.");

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
                "GET /tasks/1",
                "GET /indexes/articles/settings",
                "PATCH /indexes/articles/settings",
                "GET /tasks/2",
                "GET /indexes/articles",
                "GET /indexes/articles/settings",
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
                "filter": "published = true AND rank NOT IN [1, 2]",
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
            sent[8].json::<Value>()?,
            json!({
                "searchableAttributes": ["title", "body"],
                "filterableAttributes": ["id", "published", "rank"],
                "sortableAttributes": ["id", "rank"],
                "pagination": { "maxTotalHits": 10000 },
                "rankingRules": ["sort", "words", "typo", "proximity", "attributeRank", "wordPosition", "exactness"],
            })
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

/// `search:index` sets up the configured OpenAI embedder as `laravel`, with the text fields in
/// field order as its template. Meilisearch masks the API key in its settings, so the key isn't
/// compared, and a second run with the same source, model, and template sends no settings,
/// because a changed embedder embeds every document again.
#[tokio::test]
async fn meilisearch_sets_up_its_own_embedder_once() {
    let directory = crate::support::TempDir::new("search-meilisearch-embedder");
    let engine = EngineConfig::Meilisearch(MeilisearchEngine {
        host: "http://meili.test".into(),
        key: Some("secret".into()),
        embedder: Some(MeilisearchEmbedder::OpenAi {
            model: "text-embedding-3-small".into(),
            api_key: "sk-live-1234".into(),
        }),
    });
    let app = app(&directory, engine).await;
    app.scope(async || {
        let embedder = json!({
            "source": "openAi",
            "model": "text-embedding-3-small",
            "apiKey": "sk-live-1234",
            "documentTemplate": "{{doc.title}}\n\n{{doc.body}}",
        });
        let http = client::fake()
            .with("meili.test/indexes/articles/search", json!({ "hits": [], "totalHits": 0 }))
            .with("meili.test/indexes/articles", json!({ "uid": "articles" }))
            .with(
                "meili.test/indexes/articles/settings",
                client::sequence()
                    .push(json!({
                        "searchableAttributes": ["*"],
                        "filterableAttributes": [],
                        "sortableAttributes": [],
                        "rankingRules": ["words", "typo", "proximity", "attributeRank", "sort", "wordPosition", "exactness"],
                        "pagination": { "maxTotalHits": 1000 },
                        "embedders": {},
                    }))
                    .push(json!({ "taskUid": 2 }))
                    // Meilisearch masks the key and adds the defaults Laravel leaves out.
                    .push(json!({
                        "searchableAttributes": ["title", "body"],
                        "filterableAttributes": ["id", "published", "rank"],
                        "sortableAttributes": ["id", "rank"],
                        "rankingRules": ["sort", "words", "typo", "proximity", "attributeRank", "wordPosition", "exactness"],
                        "pagination": { "maxTotalHits": 10000 },
                        "embedders": { "laravel": {
                            "source": "openAi",
                            "model": "text-embedding-3-small",
                            "apiKey": "sk-l…",
                            "documentTemplate": "{{doc.title}}\n\n{{doc.body}}",
                            "documentTemplateMaxBytes": 400,
                            "dimensions": 1536,
                        } },
                    })),
            )
            .with("meili.test/tasks/2", json!({ "uid": 2, "status": "succeeded" }))
            .prevent_stray_requests();

        // The first run changes the settings, and the second finds them up to date.
        app.command("search:index Article")
            .await
            .assert_successful()
            .assert_error_output_contains("Index `articles` updated.");
        app.command("search:index Article")
            .await
            .assert_successful()
            .assert_error_output_contains("Index `articles` is up to date.");
        Article::search("pasta").semantic().get().await?;

        let sent = http.sent();
        let summary: Vec<String> = sent.iter().map(path).collect();
        assert_eq!(
            summary,
            [
                "GET /indexes/articles",
                "GET /indexes/articles/settings",
                "PATCH /indexes/articles/settings",
                "GET /tasks/2",
                "GET /indexes/articles",
                "GET /indexes/articles/settings",
                "POST /indexes/articles/search",
            ]
        );
        assert_eq!(sent[2].json::<Value>()?["embedders"], json!({ "laravel": embedder }));
        let search = sent[6].json::<Value>()?;
        assert_eq!(search["hybrid"], json!({ "embedder": "laravel", "semanticRatio": 1 }));
        assert_eq!(search["vector"], Value::Null, "Meilisearch embeds the terms");
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

/// The Meilisearch embedder's variables that don't make one embedder stop the application from
/// starting, with an error that names the fix.
#[test]
fn meilisearch_embedder_variables_must_make_one_embedder() {
    use laravel::foundation::StartupError;

    let error = |vars: &[(&str, &str)]| {
        let mut env = vec![("SEARCH_ENGINE", "meilisearch")];
        env.extend_from_slice(vars);
        match Application::configure().replace_env(Env::from_iter(env)).try_create() {
            Err(StartupError::Env(error)) => error.to_string(),
            Err(error) => panic!("expected an environment error, got {error}"),
            Ok(_) => panic!("expected {vars:?} to stop startup"),
        }
    };

    assert!(
        error(&[
            ("MEILISEARCH_EMBEDDER", "posts"),
            ("MEILISEARCH_EMBEDDING_SOURCE", "huggingFace")
        ])
        .contains(
            "`MEILISEARCH_EMBEDDER` and `MEILISEARCH_EMBEDDING_SOURCE` are both set, but Meilisearch embeds with one \
             embedder"
        )
    );
    assert!(error(&[("MEILISEARCH_EMBEDDING_SOURCE", "ollama")])
        .contains("`MEILISEARCH_EMBEDDING_SOURCE` is set to `ollama`, which is invalid: it isn't an embedding source: use `huggingFace` or `openAi`"));
    assert!(error(&[("MEILISEARCH_EMBEDDING_SOURCE", "huggingFace")]).contains(
        "`MEILISEARCH_EMBEDDING_SOURCE` is set to `huggingFace`, but `MEILISEARCH_EMBEDDING_MODEL` isn't set: name the \
         model to embed with, such as `BAAI/bge-small-en-v1.5`"
    ));
    assert!(
        error(&[
            ("MEILISEARCH_EMBEDDING_SOURCE", "openAi"),
            ("MEILISEARCH_EMBEDDING_MODEL", "text-embedding-3-small"),
        ])
        .contains(
            "`MEILISEARCH_EMBEDDING_API_KEY` isn't set: set it to the OpenAI API key that Meilisearch embeds with"
        )
    );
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

        // Meilisearch keeps the key sortable, so ordering by it needs no mark.
        Article::search("rust").order_by(Article::id.desc()).raw().await?;
        assert_eq!(http.sent()[1].json::<Value>()?["sort"], json!(["id:desc"]));
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

/// Meilisearch splits a UUID into words, so a search for one key matches that row by key equality
/// in a federated multi-search with the text search, and the key isn't a searchable attribute.
#[tokio::test]
async fn meilisearch_matches_a_searched_key_whole() {
    let directory = crate::support::TempDir::new("search-meilisearch-key");
    let app = app(&directory, meilisearch()).await;
    app.scope(async || {
        let ticket = Ticket::query().first().await?.expect("a ticket");
        let http = client::fake()
            .with(
                "*/multi-search",
                json!({ "hits": [{ "id": ticket.id }], "totalHits": 1 }),
            )
            .with("*", json!({ "hits": [], "totalHits": 0 }))
            .prevent_stray_requests();

        let found = Ticket::search(ticket.id.to_string().to_uppercase())
            .order_by(Ticket::id.desc())
            .keys()
            .await?;
        assert_eq!(found, [ticket.id]);
        Ticket::search("broken").keys().await?;
        let id = ticket.id.to_string();
        let sent = http.sent();
        assert_eq!(
            sent[0].json::<Value>()?,
            json!({
                "federation": { "hitsPerPage": 1000, "page": 1 },
                "queries": [
                    {
                        "indexUid": "tickets",
                        "q": id.to_uppercase(),
                        "sort": ["id:desc"],
                        "attributesToRetrieve": ["id"],
                    },
                    {
                        "indexUid": "tickets",
                        "q": "",
                        "filter": format!("id = \"{id}\""),
                        "sort": ["id:desc"],
                        "attributesToRetrieve": ["id"],
                        "federationOptions": { "weight": 2 },
                    },
                ],
            })
        );
        assert_eq!(
            path(&sent[1]),
            "POST /indexes/tickets/search",
            "other terms search as text"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

/// A hybrid search whose terms are a key finds the key's row, which the index doesn't search, with
/// a third query, and puts it first, then the semantic matches. Other terms search as text alone,
/// even when one of their words is a key.
#[tokio::test]
async fn meilisearch_puts_a_searched_keys_row_first_in_a_hybrid_search() {
    let directory = crate::support::TempDir::new("search-meilisearch-hybrid-key");
    let engine = EngineConfig::Meilisearch(MeilisearchEngine {
        host: "http://meili.test".into(),
        key: Some("secret".into()),
        embedder: Some(MeilisearchEmbedder::Named("reviews-embedder".into())),
    });
    let app = app(&directory, engine).await;
    app.scope(async || {
        // Review 3 ties review 4 at 1/61, and the newer key would win the tie...
        let http = client::fake()
            .with(
                "*/multi-search",
                json!({ "results": [
                    { "hits": [] },
                    { "hits": [{ "id": 4, "_rankingScore": 0.9 }] },
                    { "hits": [{ "id": 3 }] },
                ] }),
            )
            .with("*/search", json!({ "hits": [], "totalHits": 0 }))
            .prevent_stray_requests();

        assert_eq!(Review::search("3").hybrid().keys().await?, [3, 4]);
        let sent = http.sent();
        let queries = sent[0].json::<Value>()?["queries"].clone();
        assert_eq!(
            queries[2],
            json!({
                "indexUid": "reviews",
                "q": "",
                "filter": "id = 3",
                "limit": 1,
                "attributesToRetrieve": ["id"],
            })
        );

        Review::search("3 pasta").keys().await?;
        assert_eq!(
            path(&http.sent()[1]),
            "POST /indexes/reviews/search",
            "a key among other words searches as text"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

/// Meilisearch accepts the deletion of a missing index's documents as a task that fails later,
/// so `search:flush` asks for the index first, and says when there's nothing to flush.
#[tokio::test]
async fn meilisearch_flushes_only_an_index_that_exists() {
    let directory = crate::support::TempDir::new("search-meilisearch-flush");
    let app = app(&directory, meilisearch()).await;
    let http = app
        .scope(async || client::fake().with("*", 404).prevent_stray_requests())
        .await;

    app.command("search:flush Article")
        .await
        .assert_successful()
        .assert_error_output_contains("Index `articles` doesn't exist, so there's nothing to flush.");
    let sent: Vec<String> = http.sent().iter().map(path).collect();
    assert_eq!(sent, ["GET /indexes/articles"]);
}

/// Meilisearch counts every match but returns only the first 10,000, so a paginator's total
/// stops there and its last page has results.
#[tokio::test]
async fn meilisearch_totals_stop_at_the_results_it_returns() {
    let directory = crate::support::TempDir::new("search-meilisearch-total");
    let app = app(&directory, meilisearch()).await;
    let _http = app
        .scope(async || {
            client::fake()
                .with("*/search", json!({ "hits": [{ "id": 1 }], "totalHits": 10_600 }))
                .prevent_stray_requests()
        })
        .await;

    let page = app.get("/api/articles?q=rust").await.assert_ok().json();
    assert_eq!(
        (page["total"].clone(), page["last_page"].clone()),
        (json!(10_000), json!(10))
    );
}

/// An engine's failure names the application's line that ran the search, not the framework's.
#[tokio::test]
async fn a_failed_search_points_at_the_line_that_ran_it() {
    let directory = crate::support::TempDir::new("search-outage");
    let app = app(&directory, meilisearch()).await;
    app.scope(async || {
        let _http = client::fake().with("*", 503).prevent_stray_requests();
        let errors = [
            Article::search("rust").get().await.map(|_| ()).unwrap_err(),
            Article::search("rust").keys().await.map(|_| ()).unwrap_err(),
            Article::search("rust").first().await.map(|_| ()).unwrap_err(),
            Article::search("rust").raw().await.map(|_| ()).unwrap_err(),
            Article::search("rust").paginate(2).await.map(|_| ()).unwrap_err(),
            Article::search("rust")
                .simple_paginate(2)
                .await
                .map(|_| ())
                .unwrap_err(),
        ];
        for error in errors {
            assert!(error.to_string().contains("503"), "{error}");
            assert_eq!(
                error.location().map(|location| location.file()),
                Some(file!()),
                "{error}"
            );
        }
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
                    { "name": "title", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "body", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "published", "type": "bool", "facet": true, "optional": false, "sort": false },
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
                ("page".into(), "1".into()),
                ("per_page".into(), "250".into()),
            ])
        );

        let error = Note::search("release").filter(col("author").ge("m")).get().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Typesense can't compare the text of `author` with `lt`, `le`, `gt`, `ge`, or `between`; filter \
             `author` with `eq` or `is_in`, or search with another engine"
        );
        let error = Article::search("rust").order_by(Article::id.desc()).get().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Typesense can't order a search of `Article` by its key, because it keeps the key as each document's \
             text `id`, which it can't sort by; mark another field `#[search(sort)]`, such as a timestamp, and \
             order by it"
        );
        assert_eq!(http.sent().len(), 4, "the refused search sent nothing");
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
                    "title": { "type": "string", "full_text_search": true, "filterable": false },
                    "body": { "type": "string", "full_text_search": true, "filterable": false },
                    "published": "bool",
                    "rank": "int",
                },
            })
        );
        let filters = json!(["And", [["published", "Eq", true], ["rank", "Gte", 3]]]);
        assert_eq!(
            sent[1].json::<Value>()?,
            json!({
                "rank_by": ["Sum", [["Product", 3, ["Sum", [["title", "BM25", "rust"], ["title", "BM25", "rust", { "last_as_prefix": true }]]]], ["Sum", [["body", "BM25", "rust"], ["body", "BM25", "rust", { "last_as_prefix": true }]]]]],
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
                    ["Or", [
                        ["title", "ContainsAnyToken", "rust", { "last_as_prefix": true }],
                        ["body", "ContainsAnyToken", "rust", { "last_as_prefix": true }],
                    ]],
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

/// An engine's filter option joins the search's own filters, so it can't widen a search past a
/// tenant's filter, and a Typesense `query_by` option drops Laravel's weights for its fields.
#[tokio::test]
async fn a_filter_option_narrows_the_search_filters() {
    let tenant = || Article::search("rust").filter(Article::published.eq(true));

    let directory = crate::support::TempDir::new("search-filter-options");
    let meilisearch = app(&directory, meilisearch()).await;
    meilisearch
        .scope(async || {
            let http = client::fake()
                .with("*", json!({ "hits": [], "totalHits": 0 }))
                .prevent_stray_requests();
            tenant()
                .options(json!({ "filter": "rank > 1 OR published = false" }))
                .get()
                .await?;
            tenant()
                .options(json!({ "filter": ["rank > 1", ["id = 1", "id = 2"]] }))
                .get()
                .await?;
            let sent = http.sent();
            assert_eq!(
                sent[0].json::<Value>()?["filter"],
                "(published = true) AND (rank > 1 OR published = false)"
            );
            assert_eq!(
                sent[1].json::<Value>()?["filter"],
                json!(["published = true", "rank > 1", ["id = 1", "id = 2"]])
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    let directory = crate::support::TempDir::new("search-filter-options");
    let typesense = app(&directory, typesense()).await;
    typesense
        .scope(async || {
            let http = client::fake()
                .with("*", json!({ "hits": [], "found": 0 }))
                .prevent_stray_requests();
            tenant()
                .options(json!({ "filter_by": "rank:>1 || published:=false", "query_by": "title" }))
                .get()
                .await?;
            let sent = query(&http.sent()[0]);
            assert_eq!(sent["filter_by"], "(published:=true) && (rank:>1 || published:=false)");
            assert_eq!(sent["query_by"], "title");
            assert_eq!(sent.get("query_by_weights"), None);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    let directory = crate::support::TempDir::new("search-filter-options");
    let turbopuffer = app(&directory, turbopuffer()).await;
    turbopuffer
        .scope(async || {
            let http = client::fake().with("*", json!({ "rows": [] })).prevent_stray_requests();
            tenant()
                .options(json!({ "filters": ["Or", [["rank", "Gt", 1], ["published", "Eq", false]]] }))
                .keys()
                .await?;
            assert_eq!(
                http.sent()[0].json::<Value>()?["filters"],
                json!([
                    "And",
                    [
                        ["published", "Eq", true],
                        ["Or", [["rank", "Gt", 1], ["published", "Eq", false]]]
                    ]
                ])
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

/// `search:index` says whether it created an index, changed it, or found it up to date. It
/// changes an existing index in place, and a change the engine refuses fails with the commands
/// that build the index again.
#[tokio::test]
async fn search_index_changes_an_index_in_place_or_says_how_to_rebuild_it() {
    let directory = crate::support::TempDir::new("search-index-typesense");
    let typesense = app(&directory, typesense()).await;
    typesense
        .scope(async || {
            // `rank` lost its `sort`, and `legacy` is a field no mark names any more.
            let fields = json!([
                { "name": "title", "type": "string", "facet": false, "optional": false, "sort": false },
                { "name": "body", "type": "string", "facet": false, "optional": false, "sort": false },
                { "name": "published", "type": "bool", "facet": true, "optional": false, "sort": false },
                { "name": "rank", "type": "int64", "facet": true, "optional": false, "sort": false },
                { "name": "legacy", "type": "string", "facet": false, "optional": true, "sort": false },
            ]);
            // `rank` held text, which Typesense can't turn into numbers.
            let mut retyped = fields.clone();
            retyped[3]["type"] = json!("string");
            let http = client::fake()
                .with(
                    "typesense.test:8108/collections/articles",
                    client::sequence()
                        .push(json!({ "name": "articles", "fields": fields }))
                        .push(json!({}))
                        .push(json!({ "name": "articles", "fields": retyped }))
                        .push(client::response().status(400).json(json!({
                            "message": "Existing data for field `rank` cannot be coerced into an int64."
                        }))),
                )
                .prevent_stray_requests();
            typesense
                .command("search:index Article")
                .await
                .assert_successful()
                .assert_error_output_contains("Index `articles` updated.");
            assert_eq!(
                http.sent()[1].json::<Value>()?,
                json!({ "fields": [
                    { "name": "rank", "drop": true },
                    { "name": "rank", "type": "int64", "facet": true, "optional": false, "sort": true },
                    { "name": "legacy", "drop": true },
                ] })
            );
            typesense
                .command("search:index Article")
                .await
                .assert_failed()
                .assert_error_output_contains(
                    "Typesense can't change index `articles` in place: the type of `rank` changes from `string` to \
                     `int64`; run `search:delete-index articles`, then `search:index` and `search:import Article`",
                );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    let directory = crate::support::TempDir::new("search-index-turbopuffer");
    let turbopuffer = app(&directory, turbopuffer()).await;
    turbopuffer
        .scope(async || {
            let text = json!({ "type": "string", "filterable": false, "full_text_search": { "k1": 1.2 } });
            let current = json!({ "schema": {
                "id": { "type": "uint" },
                "title": text,
                "body": text,
                "published": { "type": "bool", "filterable": true },
                "rank": { "type": "int", "filterable": true },
            } });
            let mut stale = current.clone();
            stale["schema"]["rank"] = json!({ "type": "string", "filterable": true });
            // `Article`'s key was once marked `#[search]`.
            let mut unmarked = current.clone();
            unmarked["schema"]["_laravel_key"] = json!({ "type": "[]string", "filterable": false });
            let http = client::fake()
                .with(
                    "gcp-us-central1.turbopuffer.com/v1/namespaces/articles/metadata",
                    client::sequence().push(current).push(stale).push(unmarked),
                )
                .with(
                    "gcp-us-central1.turbopuffer.com/v2/namespaces/articles",
                    client::response().status(400).json(json!({
                        "status": "error",
                        "error": "invalid schema update for attribute 'rank': cannot change attribute type from string to int",
                    })),
                )
                .prevent_stray_requests();
            turbopuffer
                .command("search:index Article")
                .await
                .assert_successful()
                .assert_error_output_contains("Index `articles` is up to date.");
            assert_eq!(http.sent().len(), 1, "an index that's up to date gets no write");
            turbopuffer
                .command("search:index Article")
                .await
                .assert_failed()
                .assert_error_output_contains(
                    "Turbopuffer can't change index `articles` in place: invalid schema update for attribute 'rank': \
                     cannot change attribute type from string to int; run `search:delete-index articles`",
                );
            let writes = http.sent().len();
            turbopuffer
                .command("search:index Article")
                .await
                .assert_failed()
                .assert_error_output_contains(
                    "Turbopuffer can't change index `articles` in place: `id` isn't marked `#[search]` any more, and a \
                     namespace can't drop the `_laravel_key` attribute that matched it; run `search:delete-index \
                     articles`",
                );
            assert_eq!(http.sent().len(), writes + 1, "the refused change sent only the metadata read");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    // Laravel owns the `laravel` embedder, so it goes once `MEILISEARCH_EMBEDDING_SOURCE` does.
    let directory = crate::support::TempDir::new("search-index-meilisearch");
    let meilisearch = app(&directory, meilisearch()).await;
    meilisearch
        .scope(async || {
            let http = client::fake()
                .with("meili.test/indexes/articles", json!({ "uid": "articles" }))
                .with(
                    "meili.test/indexes/articles/settings",
                    client::sequence()
                        .push(json!({
                            "searchableAttributes": ["title", "body"],
                            "filterableAttributes": ["id", "published", "rank"],
                            "sortableAttributes": ["id", "rank"],
                            "rankingRules": ["sort", "words"],
                            "pagination": { "maxTotalHits": 10000 },
                            "embedders": { "laravel": { "source": "huggingFace", "model": "BAAI/bge-small-en-v1.5" } },
                        }))
                        .push(json!({ "taskUid": 3 })),
                )
                .with("meili.test/tasks/3", json!({ "uid": 3, "status": "succeeded" }))
                .prevent_stray_requests();
            meilisearch
                .command("search:index Article")
                .await
                .assert_successful()
                .assert_error_output_contains("Index `articles` updated.");
            assert_eq!(
                http.sent()[2].json::<Value>()?,
                json!({ "embedders": { "laravel": null } })
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

/// The `database` engine and the fake leave rows without a value out of every comparison, as the
/// live engines do.
#[tokio::test]
async fn filters_follow_sql_on_nulls() {
    let directory = crate::support::TempDir::new("search-nulls");
    let app = app(&directory, EngineConfig::Database).await;
    app.scope(async || {
        reviews_follow_sql_on_nulls(true).await?;
        keys_match_as_text().await?;
        issues_match_their_keys().await?;
        let _index = search::fake();
        search::sync(Review::query()).await?;
        search::sync(Ticket::query()).await?;
        search::sync(Issue::query()).await?;
        reviews_follow_sql_on_nulls(true).await?;
        keys_match_as_text().await?;
        issues_match_their_keys().await
    })
    .await
    .unwrap();
}

/// Typesense and Turbopuffer match a key marked `#[search]` through a text copy of it, because\
/// neither matches `id` as text, and Meilisearch's embedder leaves the key out of its template.
#[tokio::test]
async fn a_key_marked_search_matches_through_its_text_copy() {
    let directory = crate::support::TempDir::new("search-key-typesense");
    let typesense = app(&directory, typesense()).await;
    typesense
        .scope(async || {
            let http = client::fake()
                .with(
                    "typesense.test:8108/collections/reviews/documents/import*",
                    client::response().body("{\"success\":true}\n"),
                )
                .with("*", json!({ "hits": [{ "document": { "id": "3" } }], "found": 1 }))
                .prevent_stray_requests();
            search::sync(Review::query().filter(Review::id.eq(3))).await?;
            assert_eq!(Review::search("3").keys().await?, [3]);
            let sent = http.sent();
            let line: Value = serde_json::from_slice(sent[0].body().strip_suffix(b"\n").unwrap())?;
            assert_eq!(
                line,
                json!({ "id": "3", "_laravel_key": "3", "title": "Pasta night", "stars": 2, "verified": false })
            );
            let query = query(&sent[1]);
            assert_eq!(
                (
                    query["query_by"].as_str(),
                    query["prefix"].as_str(),
                    query["num_typos"].as_str()
                ),
                ("title,_laravel_key", "true,false", "2,0")
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    let directory = crate::support::TempDir::new("search-key-turbopuffer");
    let turbopuffer = app(&directory, turbopuffer()).await;
    turbopuffer
        .scope(async || {
            let http = client::fake().with("*", json!({ "rows": [{ "id": 3 }] })).prevent_stray_requests();
            search::sync(Review::query().filter(Review::id.eq(3))).await?;
            assert_eq!(Review::search("3").keys().await?, [3]);
            let sent = http.sent();
            let write = sent[0].json::<Value>()?;
            assert_eq!(write["upsert_rows"][0]["_laravel_key"], json!(["3"]));
            assert_eq!(
                write["schema"]["_laravel_key"],
                json!({ "type": "[]string", "full_text_search": { "tokenizer": "pre_tokenized_array" }, "filterable": false })
            );
            assert_eq!(write["schema"]["id"], "uint");
            assert_eq!(
                sent[1].json::<Value>()?["rank_by"],
                json!(["Sum", [
                    ["Sum", [["title", "BM25", "3"], ["title", "BM25", "3", { "last_as_prefix": true }]]],
                    ["_laravel_key", "BM25", ["3"]],
                ]])
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

    let directory = crate::support::TempDir::new("search-key-meilisearch");
    let engine = EngineConfig::Meilisearch(MeilisearchEngine {
        host: "http://meili.test".into(),
        key: None,
        embedder: Some(MeilisearchEmbedder::HuggingFace {
            model: "BAAI/bge-small-en-v1.5".into(),
        }),
    });
    let meilisearch = app(&directory, engine).await;
    meilisearch
        .scope(async || {
            let http = client::fake()
                .with("meili.test/indexes/reviews", json!({ "uid": "reviews" }))
                .with(
                    "meili.test/indexes/reviews/settings",
                    client::sequence().push(json!({})).push(json!({ "taskUid": 1 })),
                )
                .with("meili.test/tasks/1", json!({ "uid": 1, "status": "succeeded" }))
                .prevent_stray_requests();
            meilisearch.command("search:index Review").await.assert_successful();
            assert_eq!(
                http.sent()[2].json::<Value>()?["embedders"]["laravel"]["documentTemplate"],
                "{{doc.title}}"
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

/// A search of an index that doesn't exist, such as one just flushed, finds nothing, and its `raw`
/// is an empty response of the engine's usual shape rather than `null`.
#[tokio::test]
async fn a_missing_index_answers_an_empty_response() {
    for (engine, raw) in [
        (meilisearch(), json!({ "hits": [] })),
        (typesense(), json!({ "hits": [] })),
        (turbopuffer(), json!({ "rows": [] })),
    ] {
        let directory = crate::support::TempDir::new("search-missing-index");
        let app = app(&directory, engine).await;
        app.scope(async || {
            let _http = client::fake().with("*", 404).prevent_stray_requests();
            assert_eq!(Article::search("rust").raw().await?, raw);
            assert!(Article::search("rust").get().await?.is_empty());
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
}

/// Laravel pages every search, so each engine's paging options fail on every engine, before a
/// request.
#[tokio::test]
async fn options_never_page_a_search() {
    for engine in [EngineConfig::Database, meilisearch(), typesense(), turbopuffer()] {
        let directory = crate::support::TempDir::new("search-paging-options");
        let app = app(&directory, engine).await;
        app.scope(async || {
            let http = client::fake().prevent_stray_requests();
            for option in ["page", "hitsPerPage", "per_page", "offset", "limit", "top_k"] {
                let search = Article::search("rust").options(json!({ option: 2, "matchingStrategy": "all" }));
                for error in [search.get().await.unwrap_err(), search.paginate(5).await.unwrap_err()] {
                    assert_eq!(
                        error.to_string(),
                        format!(
                            "a search's `options` sets `{option}`, but Laravel pages every search itself; size the \
                             page with `limit` or `paginate` instead"
                        )
                    );
                }
            }
            assert!(http.sent().is_empty());
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
}

/// Semantic and hybrid searches on each engine, of memos that the application embeds and of
/// articles that the engine embeds. Storing an embedding needs vectors, so the memos live in
/// PostgreSQL.
#[cfg(feature = "database-postgres")]
mod meaning {
    use super::*;

    async fn app(database: &str, engine: EngineConfig) -> Application {
        let url = std::env::var("LARAVEL_TEST_POSTGRES_URL").expect("set `LARAVEL_TEST_POSTGRES_URL` to run this test");
        let connection = crate::support::fresh_database(&url, database).await.unwrap();
        app_on(
            connection,
            SearchConfig {
                engine,
                ..SearchConfig::default()
            },
        )
        .await
    }

    /// Seed the four memos of `search_semantic`, each embedded by its keywords, and a fifth without
    /// text, which has no embedding.
    async fn seed_memos() -> laravel::Result<Vec<Memo>> {
        let mut memos = crate::search_semantic::seed_memos().await?;
        memos.push(
            create!(Memo {
                title: " ",
                body: "",
                category: "dinner",
                views: 0,
                embedding: None
            })
            .await?,
        );

        Ok(memos)
    }

    fn memo_titles(memos: &[Memo]) -> Vec<&str> {
        memos.iter().map(|memo| memo.title.as_str()).collect()
    }

    /// Two dishes whose titles mean nothing to the keywords embedder, so only their authors'
    /// names place them: "Pasta Grannies" embeds as `[1, 0, 0, 1]`, and "Sweet Tooth Bakery" as
    /// `[0, 1, 0, 1]`, which is 0.5 similar to it.
    pub(super) async fn seed_dishes() -> laravel::Result<Vec<Dish>> {
        let grannies = create!(Author { name: "Pasta Grannies" }).await?;
        let bakery = create!(Author {
            name: "Sweet Tooth Bakery"
        })
        .await?;
        let lunch = create!(Dish {
            author_id: grannies.id,
            title: "Sunday lunch",
            embedding: None
        })
        .await?;
        let baking = create!(Dish {
            author_id: bakery.id,
            title: "Sunday baking",
            embedding: None
        })
        .await?;

        Ok(vec![lunch, baking])
    }

    pub(super) async fn dish_titles<S: search::SearchMode>(
        query: search::Query<Dish, S>,
    ) -> laravel::Result<Vec<String>> {
        Ok(query.get().await?.into_iter().map(|dish| dish.title).collect())
    }

    /// The embedding of a model with a search document embeds the document's text, which
    /// includes the author's name, and a semantic search reads it from the model's column.
    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
    async fn a_model_with_a_document_embeds_the_documents_text() {
        let app = app("search_document_meaning", EngineConfig::Database).await;
        app.scope(async || {
            let dishes = seed_dishes().await?;
            let stored = Dish::find(dishes[0].id).await?.expect("the lunch").embedding;
            assert_eq!(stored, Some(vec![1.0, 0.0, 0.0, 1.0].into()));
            assert_eq!(
                dish_titles(Dish::search("pasta grannies").semantic()).await?,
                ["Sunday lunch"]
            );
            assert_eq!(dish_titles(Dish::search("sweet").semantic()).await?, ["Sunday baking"]);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }

    /// The requests to `route`, such as `POST /multi-search`, in order.
    fn sent_to(http: &client::HttpFake, route: &str) -> Vec<Request> {
        http.sent()
            .into_iter()
            .filter(|request| path(request) == route)
            .collect()
    }

    const PASTA: [f64; 4] = [1.0, 0.0, 0.0, 1.0];

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
    async fn meilisearch_searches_by_meaning_with_the_applications_embeddings_or_its_embedder() {
        let app = app(
            "search_meilisearch_meaning",
            EngineConfig::Meilisearch(MeilisearchEngine {
                host: "http://meili.test".into(),
                key: Some("secret".into()),
                embedder: Some(MeilisearchEmbedder::Named("articles-embedder".into())),
            }),
        )
        .await;
        app.scope(async || {
            let rules = json!(["words", "typo", "proximity", "attributeRank", "sort", "wordPosition", "exactness"]);
            // A new index's ranking rules, and the task of an update.
            let settings = |rules: Value| {
                move |request: &Request| match request.method().as_str() {
                    "GET" => json!({ "rankingRules": rules }),
                    _ => json!({ "taskUid": 1 }),
                }
            };
            let http = client::fake()
                // The cake and the spaghetti are equally similar, and Meilisearch puts the older
                // one first.
                .with(
                    "meili.test/indexes/memos/search",
                    json!({ "hits": [
                        { "id": 1, "_rankingScore": 1.0 },
                        { "id": 2, "_rankingScore": 0.85 },
                        { "id": 3, "_rankingScore": 0.85 },
                    ] }),
                )
                // The text query finds the spaghetti, and the semantic query the cake and the
                // spaghetti.
                .with(
                    "meili.test/multi-search",
                    json!({ "results": [
                        { "indexUid": "memos", "hits": [{ "id": 3 }] },
                        { "indexUid": "memos", "hits": [{ "id": 2, "_rankingScore": 0.9 }, { "id": 3, "_rankingScore": 0.8 }] },
                    ] }),
                )
                .with(
                    "meili.test/indexes/articles/search",
                    json!({ "hits": [{ "id": 2, "_rankingScore": 0.9 }, { "id": 1, "_rankingScore": 0.8 }] }),
                )
                .with("meili.test/indexes/memos", 404)
                .with("meili.test/indexes/articles", 404)
                .with("meili.test/indexes/memos/settings", settings(rules.clone()))
                .with("meili.test/indexes/articles/settings", settings(rules))
                .with("meili.test/tasks/1", json!({ "uid": 1, "status": "succeeded" }))
                .with("*", json!({ "taskUid": 1 }))
                .prevent_stray_requests();

            seed_memos().await?;
            // Meilisearch reads a userProvided embedder's vectors from `_vectors`, and a memo without
            // text has a `null` one.
            let upserts = sent_to(&http, "POST /indexes/memos/documents");
            assert_eq!(
                upserts[0].json::<Value>()?,
                json!([{
                    "id": 1,
                    "title": "How I make carbonara",
                    "body": "Guanciale and eggs.",
                    "category": "dinner",
                    "_vectors": { "embedding": PASTA },
                }])
            );
            assert_eq!(upserts[4].json::<Value>()?[0]["_vectors"], json!({ "embedding": null }));

            // Laravel orders the matches by score, and the newer spaghetti before the cake.
            let found = Memo::search("pasta").semantic().limit(10).get().await?;
            assert_eq!(
                memo_titles(&found),
                ["How I make carbonara", "Spaghetti for dessert", "Chocolate cake"]
            );
            let found = Memo::search("pasta").semantic().limit(1).get().await?;
            assert_eq!(memo_titles(&found), ["How I make carbonara"]);
            // The least similarity of 0.6 is a ranking score of 0.8, and Laravel reads the first
            // 1,000 matches to order them itself.
            assert_eq!(
                sent_to(&http, "POST /indexes/memos/search")[0].json::<Value>()?,
                json!({
                    "q": "pasta",
                    "limit": 1000,
                    "attributesToRetrieve": ["id"],
                    "vector": PASTA,
                    "hybrid": { "embedder": "embedding", "semanticRatio": 1 },
                    "rankingScoreThreshold": 0.8,
                    "showRankingScore": true,
                })
            );

            // Laravel fuses the two queries: the spaghetti's 1/61 + 3/62 beats the cake's 3/61.
            let fused = Memo::search("pasta")
                .hybrid()
                .weights(1.0, 3.0)
                .filter(Memo::category.eq("dessert"))
                .get()
                .await?;
            assert_eq!(memo_titles(&fused), ["Spaghetti for dessert", "Chocolate cake"]);
            let text = json!({
                "indexUid": "memos",
                "q": "pasta",
                "filter": "category = \"dessert\"",
                "limit": 1000,
                "attributesToRetrieve": ["id"],
            });
            let mut semantic = text.clone();
            semantic["vector"] = json!(PASTA);
            semantic["hybrid"] = json!({ "embedder": "embedding", "semanticRatio": 1 });
            semantic["rankingScoreThreshold"] = json!(0.8);
            semantic["showRankingScore"] = json!(true);
            assert_eq!(
                sent_to(&http, "POST /multi-search")[0].json::<Value>()?,
                json!({ "queries": [text, semantic] })
            );

            // A semantic search's `raw` is Meilisearch's one answer, and a hybrid search's holds
            // both of the multi-search's answers.
            assert_eq!(
                Memo::search("pasta").semantic().raw().await?["hits"][2],
                json!({ "id": 3, "_rankingScore": 0.85 })
            );
            let raw = Memo::search("pasta").hybrid().raw().await?;
            assert_eq!(
                (raw["results"][0]["hits"].clone(), raw["results"][1]["hits"][0].clone()),
                (json!([{ "id": 3 }]), json!({ "id": 2, "_rankingScore": 0.9 }))
            );

            // Articles have no embedding field, so Meilisearch embeds the terms with its own embedder.
            let found = Article::search("rust").semantic().min_similarity(0.5).limit(10).get().await?;
            assert_eq!(titles(&found), ["Go concurrency", "Rust for web developers"]);
            assert_eq!(
                sent_to(&http, "POST /indexes/articles/search")[0].json::<Value>()?,
                json!({
                    "q": "rust",
                    "limit": 1000,
                    "attributesToRetrieve": ["id"],
                    "hybrid": { "embedder": "articles-embedder", "semanticRatio": 1 },
                    "rankingScoreThreshold": 0.75,
                    "showRankingScore": true,
                })
            );

            app.command("search:index Memo").await.assert_successful();
            app.command("search:index Article").await.assert_successful();
            assert_eq!(
                sent_to(&http, "PATCH /indexes/memos/settings")[0].json::<Value>()?,
                json!({
                    "searchableAttributes": ["title", "body"],
                    "filterableAttributes": ["id", "category"],
                    "sortableAttributes": ["id", "category"],
                    "pagination": { "maxTotalHits": 10000 },
                    "rankingRules": ["sort", "words", "typo", "proximity", "attributeRank", "wordPosition", "exactness"],
                    "embedders": { "embedding": { "source": "userProvided", "dimensions": 4 } },
                })
            );
            // `MEILISEARCH_EMBEDDER` names an embedder that the index's settings already have.
            let articles = sent_to(&http, "PATCH /indexes/articles/settings")[0].json::<Value>()?;
            assert_eq!(articles["embedders"], Value::Null, "{articles}");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
    async fn typesense_searches_by_meaning_through_multi_search() {
        let app = app(
            "search_typesense_meaning",
            EngineConfig::Typesense(TypesenseEngine {
                host: "typesense.test".into(),
                port: 8108,
                protocol: "http".into(),
                api_key: Some("xyz".into()),
                embedding_model: Some("ts/all-MiniLM-L12-v2".into()),
            }),
        )
        .await;
        app.scope(async || {
            let http = client::fake()
                .with(
                    "typesense.test:8108/collections/memos/documents/import*",
                    client::response().body("{\"success\":true}\n"),
                )
                .with("typesense.test:8108/multi_search", |request: &Request| {
                    let body = request.json::<Value>().unwrap();
                    let results: Vec<Value> = body["searches"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|search| {
                            let ids: &[&str] = match (search["page"].as_str(), search["collection"].as_str()) {
                                (Some("1"), Some("articles")) => &["2", "1"],
                                (Some("1"), _) => &["1", "3"],
                                _ => &[],
                            };
                            let hits: Vec<Value> = ids
                                .iter()
                                .map(|id| json!({ "document": { "id": id }, "vector_distance": 0.1 }))
                                .collect();
                            json!({ "found": ids.len(), "hits": hits })
                        })
                        .collect();
                    json!({ "results": results })
                })
                .with("typesense.test:8108/collections/memos", 404)
                .with("typesense.test:8108/collections/articles", 404)
                .with("*", json!({}))
                .prevent_stray_requests();

            seed_memos().await?;
            // Typesense rejects a `null` vector, so the memo without text has no embedding field.
            let lines: Vec<Value> = sent_to(&http, "POST /collections/memos/documents/import")
                .iter()
                .map(|request| serde_json::from_slice(request.body().strip_suffix(b"\n").unwrap()).unwrap())
                .collect();
            assert_eq!(lines[0]["embedding"], json!(PASTA));
            assert_eq!(
                lines[4],
                json!({ "id": "5", "title": " ", "body": "", "category": "dinner" })
            );

            // Both memos are equally similar, so the newest comes first, though Typesense lists the
            // oldest first.
            let found = Memo::search("pasta").semantic().limit(10).get().await?;
            assert_eq!(memo_titles(&found), ["Spaghetti for dessert", "How I make carbonara"]);
            // Laravel fuses the text and semantic rankings, so the memo that ranks first by
            // meaning, which counts three times as much, comes first.
            let fused = Memo::search("pasta")
                .hybrid()
                .weights(1.0, 3.0)
                .min_similarity(0.5)
                .limit(10)
                .keys()
                .await?;
            assert_eq!(fused, [3, 1]);
            // Articles have no embedding field, so Typesense embeds them and the terms with
            // `TYPESENSE_EMBEDDING_MODEL`.
            let found = Article::search("rust").semantic().limit(10).get().await?;
            assert_eq!(titles(&found), ["Go concurrency", "Rust for web developers"]);
            Article::search("rust").hybrid().limit(10).get().await?;

            let requests: Vec<Value> = sent_to(&http, "POST /multi_search")
                .iter()
                .map(|request| request.json::<Value>().unwrap()["searches"].clone())
                .collect();
            // A semantic search reads the first 1,000 matches in four pages of 250, and a hybrid
            // search reads the first 1,000 text and semantic matches each, in one request, and
            // Laravel pages them.
            for semantic in [&requests[0], &requests[2]] {
                let pages: Vec<&str> = semantic
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|search| search["page"].as_str().unwrap())
                    .collect();
                assert_eq!(pages, ["1", "2", "3", "4"]);
            }
            for hybrid in [&requests[1], &requests[3]] {
                let pages: Vec<&str> = hybrid
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|search| search["page"].as_str().unwrap())
                    .collect();
                assert_eq!(pages, ["1", "2", "3", "4", "1", "2", "3", "4"]);
                assert!(hybrid.as_array().unwrap().iter().all(|search| search["per_page"] == "250"));
            }
            let searches = [
                requests[0][0].clone(),
                requests[1][0].clone(),
                requests[1][4].clone(),
                requests[2][0].clone(),
                requests[3][0].clone(),
                requests[3][4].clone(),
            ];
            assert_eq!(
                searches,
                [
                    json!({
                        "collection": "memos",
                        "q": "*",
                        "query_by": "title,body",
                        "include_fields": "id",
                        "vector_query": "embedding:([1,0,0,1], k: 1000, distance_threshold: 0.4)",
                        "exclude_fields": "embedding",
                        "page": "1",
                        "per_page": "250",
                    }),
                    json!({
                        "collection": "memos",
                        "q": "pasta",
                        "query_by": "title,body",
                        "include_fields": "id",
                        "page": "1",
                        "per_page": "250",
                    }),
                    json!({
                        "collection": "memos",
                        "q": "*",
                        "query_by": "title,body",
                        "include_fields": "id",
                        "vector_query": "embedding:([1,0,0,1], k: 1000, distance_threshold: 0.5)",
                        "exclude_fields": "embedding",
                        "page": "1",
                        "per_page": "250",
                    }),
                    json!({
                        "collection": "articles",
                        "q": "rust",
                        "query_by": "embedding",
                        "prefix": "false",
                        "include_fields": "id",
                        "vector_query": "embedding:([], k: 1000, distance_threshold: 0.4)",
                        "exclude_fields": "embedding",
                        "page": "1",
                        "per_page": "250",
                    }),
                    json!({
                        "collection": "articles",
                        "q": "rust",
                        "query_by": "title,body",
                        "query_by_weights": "3,1",
                        "include_fields": "id",
                        "page": "1",
                        "per_page": "250",
                    }),
                    json!({
                        "collection": "articles",
                        "q": "rust",
                        "query_by": "embedding",
                        "prefix": "false",
                        "include_fields": "id",
                        "vector_query": "embedding:([], k: 1000, distance_threshold: 0.4)",
                        "exclude_fields": "embedding",
                        "page": "1",
                        "per_page": "250",
                    }),
                ]
            );

            app.command("search:index").await.assert_successful();
            let collections: BTreeMap<String, Value> = sent_to(&http, "POST /collections")
                .iter()
                .map(|request| {
                    let collection = request.json::<Value>().unwrap();
                    (collection["name"].as_str().unwrap().to_owned(), collection)
                })
                .collect();
            assert_eq!(
                collections["memos"]["fields"],
                json!([
                    { "name": "title", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "body", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "category", "type": "string", "facet": true, "optional": false, "sort": true },
                    { "name": "embedding", "type": "float[]", "facet": false, "optional": true, "sort": false, "num_dim": 4 },
                ])
            );
            assert_eq!(
                collections["articles"]["fields"],
                json!([
                    { "name": "title", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "body", "type": "string", "facet": false, "optional": false, "sort": false },
                    { "name": "published", "type": "bool", "facet": true, "optional": false, "sort": false },
                    { "name": "rank", "type": "int64", "facet": true, "optional": false, "sort": true },
                    {
                        "name": "embedding",
                        "type": "float[]",
                        "embed": { "from": ["title", "body"], "model_config": { "model_name": "ts/all-MiniLM-L12-v2" } },
                    },
                ])
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
    async fn turbopuffer_searches_by_meaning_and_fuses_ranks() {
        let app = app(
            "search_turbopuffer_meaning",
            EngineConfig::Turbopuffer(TurbopufferEngine {
                api_key: Some("tpuf".into()),
                region: "gcp-us-central1".into(),
                base_url: None,
                embedding_model: Some("openai/text-embedding-3-small".into()),
            }),
        )
        .await;
        // Cosine distances of 0, 0.29, 0.29, and 0.78, so the Japan memo is less than 0.6 similar,
        // and Turbopuffer puts the older of the equally close cake and spaghetti first.
        let neighbors = json!([
            { "id": 1, "$dist": 0 },
            { "id": 2, "$dist": 0.29 },
            { "id": 3, "$dist": 0.29 },
            { "id": 4, "$dist": 0.78 },
        ]);
        let http = app
            .scope(async || {
                let neighbors = neighbors.clone();
                client::fake()
                    .with(
                        "gcp-us-central1.turbopuffer.com/v2/namespaces/memos/query",
                        move |request: &Request| {
                            if request.json::<Value>().unwrap().get("queries").is_some() {
                                // BM25 finds the spaghetti.
                                json!({ "results": [{ "rows": [{ "id": 3, "$dist": 2.4 }] }, { "rows": neighbors }] })
                            } else {
                                json!({ "rows": neighbors })
                            }
                        },
                    )
                    .with(
                        "gcp-us-central1.turbopuffer.com/v2/namespaces/articles/query",
                        |request: &Request| {
                            if request.json::<Value>().unwrap().get("aggregate_by").is_some() {
                                json!({ "aggregations": { "count": 12_000 } })
                            } else {
                                json!({ "rows": [{ "id": 2, "$dist": 0.1 }, { "id": 1, "$dist": 0.2 }] })
                            }
                        },
                    )
                    .with("*", json!({ "status": "OK" }))
                    .prevent_stray_requests()
            })
            .await;

        app.scope(async || {
            seed_memos().await?;
            // Every row of a namespace with a vector attribute has a vector, so the memo without text
            // is deleted instead.
            let schema = json!({
                "id": "uint",
                "title": { "type": "string", "full_text_search": true, "filterable": false },
                "body": { "type": "string", "full_text_search": true, "filterable": false },
                "category": "string",
                "embedding": { "type": "[4]f32", "ann": true },
            });
            let writes = sent_to(&http, "POST /v2/namespaces/memos");
            assert_eq!(
                writes[0].json::<Value>()?,
                json!({
                    "upsert_rows": [{
                        "id": 1,
                        "title": "How I make carbonara",
                        "body": "Guanciale and eggs.",
                        "category": "dinner",
                        "embedding": PASTA,
                    }],
                    "schema": schema,
                    "distance_metric": "cosine_distance",
                })
            );
            assert_eq!(
                writes[4].json::<Value>()?,
                json!({ "deletes": [5], "schema": schema, "distance_metric": "cosine_distance" })
            );

            // Laravel orders the neighbors, and the newer spaghetti before the cake.
            let found = Memo::search("pasta").semantic().limit(10).get().await?;
            assert_eq!(
                memo_titles(&found),
                ["How I make carbonara", "Spaghetti for dessert", "Chocolate cake"]
            );
            let page = Memo::search("pasta").semantic().paginate(1).await?;
            assert_eq!(
                (memo_titles(page.items()), page.total()),
                (vec!["How I make carbonara"], 3)
            );
            // The spaghetti's 1/61 + 3/62 beats the carbonara's 3/61 and the cake's 3/63, and the
            // Japan memo is left out.
            let fused = Memo::search("pasta")
                .hybrid()
                .weights(1.0, 3.0)
                .filter(Memo::category.eq("dessert"))
                .get()
                .await?;
            assert_eq!(
                memo_titles(&fused),
                ["Spaghetti for dessert", "How I make carbonara", "Chocolate cake"]
            );

            let queries: Vec<Value> = sent_to(&http, "POST /v2/namespaces/memos/query")
                .iter()
                .map(|request| request.json::<Value>().unwrap())
                .collect();
            let filters = json!(["category", "Eq", "dessert"]);
            assert_eq!(
                queries,
                [
                    json!({ "rank_by": ["embedding", "ANN", PASTA], "limit": 1000 }),
                    json!({ "rank_by": ["embedding", "ANN", PASTA], "limit": 1000 }),
                    json!({ "queries": [
                        {
                            "rank_by": ["Sum", [["Sum", [["title", "BM25", "pasta"], ["title", "BM25", "pasta", { "last_as_prefix": true }]]], ["Sum", [["body", "BM25", "pasta"], ["body", "BM25", "pasta", { "last_as_prefix": true }]]]]],
                            "filters": filters,
                            "limit": 1000,
                        },
                        { "rank_by": ["embedding", "ANN", PASTA], "filters": filters, "limit": 1000 },
                    ] }),
                ]
            );

            // Articles have no embedding field, so Turbopuffer embeds their text fields, joined, and
            // the terms with `TURBOPUFFER_EMBEDDING_MODEL`.
            create!(Article {
                title: "Turbopuffer notes",
                body: "Namespaces",
                published: false,
                rank: 7
            })
            .await?;
            let write = sent_to(&http, "POST /v2/namespaces/articles")[0].json::<Value>()?;
            assert_eq!(
                write["upsert_rows"][0]["embedding_input"],
                "Turbopuffer notes\n\nNamespaces"
            );
            assert_eq!(
                write["schema"]["embedding_input"],
                json!({ "type": "string", "embed": "openai/text-embedding-3-small", "filterable": false })
            );
            assert_eq!(write["distance_metric"], "cosine_distance");
            let found = Article::search("rust").semantic().limit(10).get().await?;
            assert_eq!(titles(&found), ["Go concurrency", "Rust for web developers"]);
            assert_eq!(
                sent_to(&http, "POST /v2/namespaces/articles/query")[0].json::<Value>()?,
                json!({ "rank_by": ["embedding_input", "ANN", ["Embed", "rust"]], "limit": 1000 })
            );
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        // A text page past the first 10,000 matches is empty, sends only the count, and keeps it.
        let before = http.sent().len();
        let page = app.get("/api/articles?q=rust&page=11").await.assert_ok().json();
        assert_eq!(
            (page["total"].clone(), page["data"].clone()),
            (json!(10_000), json!([]))
        );
        let sent = http.sent();
        assert_eq!(sent.len(), before + 1);
        assert!(sent[before].json::<Value>().unwrap().get("aggregate_by").is_some());
    }
}

#[tokio::test]
async fn a_failed_sync_is_reported_and_the_write_succeeds() {
    let directory = crate::support::TempDir::new("search-failed-sync");
    let url = format!("sqlite://{}?mode=rwc", directory.join("search.sqlite").display());
    let reported = Arc::new(Mutex::new(Vec::new()));
    let reports = Arc::clone(&reported);
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.database.default = "primary".into();
            config.database.add_connection("primary", ConnectionConfig::new(url));
            config.set(SearchConfig {
                engine: meilisearch(),
                ..SearchConfig::default()
            });
        })
        .with_errors(move |errors, _| {
            errors.report_all(move |error| {
                let line = error.location().filter(|at| at.file() == file!()).map(|at| at.line());
                reports.lock().unwrap().push((format!("{error:?}"), line));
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
        let http = client::fake().with("*", 503).prevent_stray_requests();

        let created_at = line!() + 1;
        let mut article = create!(Article {
            title: "Rust for web developers",
            body: "Ownership",
            published: true,
            rank: 1
        })
        .await?;
        let created_in_transaction_at = line!() + 2;
        db::transaction(async |_| {
            create!(Article {
                title: "Go concurrency",
                body: "Channels",
                published: true,
                rank: 2
            })
            .await
        })
        .await?;
        let updated_at = line!() + 1;
        update!(article { rank: 3 }).await?;
        let deleted_at = line!() + 1;
        article.delete().await?;

        assert_eq!(http.sent().len(), 4, "each write tried to sync");
        assert_eq!(
            db::table("articles").pluck::<String>("title").await?,
            ["Go concurrency"]
        );
        let reported = reported.lock().unwrap();
        assert_eq!(reported.len(), 4, "{reported:#?}");
        let written_at = [created_at, created_in_transaction_at, updated_at, deleted_at];
        for ((report, line), (key, written_at)) in reported.iter().zip([1, 2, 1, 1].into_iter().zip(written_at)) {
            assert_eq!(*line, Some(written_at), "the report points at the write: {report}");
            assert!(
                report.contains(&format!(
                    "the write of `Article` {key} is saved, but syncing it failed, so the index may be stale; sync the row \
                     again with `search::sync`, or run `search:import Article`"
                )) && report.contains("503 Service Unavailable"),
                "{report}"
            );
        }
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

        let error = Note::search("release")
            .filter(col("title").eq("x"))
            .get()
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "a search of `Note` can't filter on `title`, which isn't marked `#[search(filter)]`; add `filter` to the \
             `#[search(..)]` of `NoteDocument`'s `title` field, adding the field when it's missing"
        );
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

/// `search:delete-index` deletes an index that no model uses by exactly its name, with the
/// prefix added unless the name starts with it, on each remote engine.
#[tokio::test]
async fn deleting_an_index_no_model_uses() {
    for (engine, route) in [
        (meilisearch(), "/indexes/demo_old_posts"),
        (typesense(), "/collections/demo_old_posts"),
        (turbopuffer(), "/v2/namespaces/demo_old_posts"),
    ] {
        let directory = crate::support::TempDir::new("search-delete-index");
        let search = SearchConfig {
            engine,
            prefix: "demo_".into(),
            ..SearchConfig::default()
        };
        let app = app_with(&directory, search).await;
        // `old_posts` exists, and every other index is missing.
        let http = app
            .scope(async || {
                client::fake()
                    .with(&format!("*{route}"), json!({ "uid": "demo_old_posts" }))
                    .with("*", 404)
                    .prevent_stray_requests()
            })
            .await;
        for name in ["old_posts", "demo_old_posts"] {
            app.command(&format!("search:delete-index {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("Index `demo_old_posts` deleted.");
        }
        let deleted = format!("DELETE {route}");
        assert!(http.sent().iter().map(path).any(|sent| sent == deleted));

        // A missing model's index is nothing to delete, and a name of neither is a typo.
        app.command("search:delete-index Article")
            .await
            .assert_successful()
            .assert_error_output_contains("Index `demo_articles` doesn't exist, so there's nothing to delete.");
        app.command("search:delete-index Articles")
            .await
            .assert_failed()
            .assert_error_output_contains(
                "no searchable model is called `Articles`, and index `demo_Articles` doesn't exist; the searchable \
                 models are `Article`,",
            );
    }
}

/// The terms come from the reader, so an empty search answers 422 with the error's message, as
/// invalid input does, rather than a server error.
#[tokio::test]
async fn an_empty_search_answers_422_with_its_message() {
    let directory = crate::support::TempDir::new("search-empty");
    let app = app(&directory, EngineConfig::Database).await;
    let response = app.get("/api/articles?q=%20").await;
    response.assert_status(422);
    assert_eq!(response.json()["message"], "Enter something to search for.");

    // The developer's advice stays in the error, for logs and tests.
    let error = app.scope(async || Article::search(" ").get().await.unwrap_err()).await;
    assert!(
        error.to_string().contains(
            "`Article::search` needs search terms, and they're empty; handle an empty query before calling \
             `search`, such as by listing the rows with `Article::query()`"
        ),
        "{error}"
    );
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

    // It keeps no indexes, so the commands that manage them say so rather than claim success.
    for (command, line) in [
        (
            "search:index Article",
            "The `discard` engine keeps no indexes, so there's no index to create.",
        ),
        (
            "search:flush Article",
            "The `discard` engine keeps no indexes, so there's no index `articles` to flush.",
        ),
        (
            "search:delete-index Article",
            "The `discard` engine keeps no indexes, so there's no index `articles` to delete.",
        ),
    ] {
        app.command(command)
            .await
            .assert_successful()
            .assert_error_output_contains(line);
    }
    // A name that's no model's fails, as `search:index` and `search:import` do.
    app.command("search:delete-index old_posts")
        .await
        .assert_failed()
        .assert_error_output_contains(
            "no searchable model is called `old_posts`, and the `discard` engine keeps no indexes; the searchable \
             models are",
        );
}

mod custom {
    use std::sync::{Arc, Mutex};

    use laravel::foundation::StartupError;
    use laravel::search::{Document, Engine, Hits, Index, Search, SyncedIndex};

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

        async fn flush(&self, index: &Index) -> laravel::Result<bool> {
            self.written.lock().unwrap().push(format!("flush {}", index.name));
            Ok(true)
        }

        async fn sync_index(&self, index: &Index) -> laravel::Result<SyncedIndex> {
            self.written.lock().unwrap().push(format!("index {}", index.name));
            Ok(SyncedIndex::UpToDate)
        }

        async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
            self.written.lock().unwrap().push(format!("delete {name}"));
            Ok(true)
        }
    }

    /// An application on the `fixed` engine, whose writes and index operations `written`
    /// records, with the `articles` table.
    async fn fixed_app(
        directory: &crate::support::TempDir,
        prefix: &str,
        written: &Arc<Mutex<Vec<String>>>,
    ) -> Application {
        let url = format!("sqlite://{}?mode=rwc", directory.join("search.sqlite").display());
        let shared = Arc::clone(written);
        let prefix = prefix.to_owned();
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(move |config, _| {
                config.database.default = "primary".into();
                config.database.add_connection("primary", ConnectionConfig::new(url));
                config.set(SearchConfig {
                    engine: EngineConfig::custom("fixed")
                        .settings(Settings { keys: vec![2, 1] })
                        .into(),
                    prefix,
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
                .await
        })
        .await
        .unwrap();

        app
    }

    #[tokio::test]
    async fn a_registered_engine_reads_its_settings_and_answers_searches() {
        let directory = crate::support::TempDir::new("search-custom");
        let written = Arc::new(Mutex::new(Vec::new()));
        let app = fixed_app(&directory, "", &written).await;
        app.scope(async || {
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

    /// Each command takes the model's struct name, its index's name without the prefix, or the
    /// name with the prefix that the commands print.
    #[tokio::test]
    async fn the_commands_take_the_index_name_with_or_without_the_prefix() {
        let directory = crate::support::TempDir::new("search-custom-prefix");
        let written = Arc::new(Mutex::new(Vec::new()));
        let app = fixed_app(&directory, "demo_", &written).await;
        app.scope(async || {
            search::without_syncing(async || {
                create!(Article {
                    title: "First",
                    body: "",
                    published: true,
                    rank: 1
                })
                .await
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        for name in ["Article", "articles", "demo_articles"] {
            app.command(&format!("search:index {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("Index `demo_articles` is up to date.");
            app.command(&format!("search:import {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("1 `Article` row imported into index `demo_articles`.");
            app.command(&format!("search:flush {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("Index `demo_articles` flushed.");
            app.command(&format!("search:delete-index {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("Index `demo_articles` deleted.");
            assert_eq!(
                std::mem::take(&mut *written.lock().unwrap()),
                [
                    "index demo_articles",
                    "demo_articles 1",
                    "flush demo_articles",
                    "delete demo_articles"
                ],
                "{name}"
            );
        }
        app.command("search:index demo_")
            .await
            .assert_failed()
            .assert_error_output_contains("no searchable model is called `demo_`; the searchable models are `");

        // An index no model uses, such as one a rename left behind, is deleted by its name, which
        // gets the prefix unless it already has it.
        for name in ["old_articles", "demo_old_articles"] {
            app.command(&format!("search:delete-index {name}"))
                .await
                .assert_successful()
                .assert_error_output_contains("Index `demo_old_articles` deleted.");
        }
        assert_eq!(
            *written.lock().unwrap(),
            ["delete demo_old_articles", "delete demo_old_articles"]
        );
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
        cleaning(app, &["Article"], body).await;
    }

    /// Run `body`, then delete the indexes of `models` that this run created, then report
    /// `body`'s failure.
    async fn cleaning(app: &Application, models: &[&str], body: impl Future<Output = laravel::Result<()>>) {
        let outcome = AssertUnwindSafe(app.scope(async || body.await)).catch_unwind().await;
        for model in models {
            app.command(&format!("search:delete-index {model}"))
                .await
                .assert_successful();
        }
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
        for _ in 0..300 {
            let value = found().await?;
            if value == expected {
                return Ok(());
            }
            last = Some(value);
            tokio::time::sleep(Duration::from_millis(200)).await;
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
        // Every engine matches the last word as a prefix, and counts the rows it finds.
        assert_eq!(keys(Article::search("concurr")).await?, [2]);
        assert_eq!(Article::search("concurr").paginate(10).await?.total(), 1);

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

    /// Index the reviews, then check their filters on optional fields against SQL's answers.
    async fn reviews(app: &Application, nulls: bool) -> laravel::Result<()> {
        app.command("search:index Review").await.assert_successful();
        app.command("search:import Review").await.assert_successful();
        eventually(vec![1, 2, 3, 4], async || {
            let mut keys = Review::search("pasta").keys().await?;
            keys.sort_unstable();
            Ok(keys)
        })
        .await?;

        reviews_follow_sql_on_nulls(nulls).await?;
        app.command("search:index Ticket").await.assert_successful();
        app.command("search:import Ticket").await.assert_successful();
        for title in ["broken", "slow"] {
            eventually(1, async || Ok(Ticket::search(title).keys().await?.len())).await?;
        }

        keys_match_as_text().await
    }

    fn meilisearch_engine(embedder: Option<MeilisearchEmbedder>) -> EngineConfig {
        EngineConfig::Meilisearch(MeilisearchEngine {
            host: var("LARAVEL_TEST_MEILISEARCH_URL"),
            key: Some(var("LARAVEL_TEST_MEILISEARCH_KEY")),
            embedder,
        })
    }

    fn typesense_engine(embedding_model: Option<&str>) -> EngineConfig {
        let url = url::Url::parse(&var("LARAVEL_TEST_TYPESENSE_URL")).unwrap();
        EngineConfig::Typesense(TypesenseEngine {
            host: url.host_str().unwrap().into(),
            port: url.port_or_known_default().unwrap(),
            protocol: url.scheme().into(),
            api_key: Some(var("LARAVEL_TEST_TYPESENSE_KEY")),
            embedding_model: embedding_model.map(Into::into),
        })
    }

    fn turbopuffer_engine(embedding_model: Option<&str>) -> EngineConfig {
        EngineConfig::Turbopuffer(TurbopufferEngine {
            api_key: Some(var("LARAVEL_TEST_TURBOPUFFER_KEY")),
            region: "gcp-us-central1".into(),
            base_url: None,
            embedding_model: embedding_model.map(Into::into),
        })
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_MEILISEARCH_URL and LARAVEL_TEST_MEILISEARCH_KEY pointing to a Meilisearch server"]
    async fn meilisearch() {
        let directory = crate::support::TempDir::new("search-live-meilisearch");
        let engine = meilisearch_engine(None);
        let app = live_app(&directory, engine, &prefix()).await;
        cleaning(&app, &["Article", "Review", "Ticket"], async {
            exercise(&app, true).await?;
            reviews(&app, true).await?;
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
        let engine = typesense_engine(None);
        let app = live_app(&directory, engine, &prefix()).await;
        cleaning(&app, &["Article", "Review", "Ticket"], async {
            exercise(&app, true).await?;
            reviews(&app, false).await?;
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
        let engine = turbopuffer_engine(None);
        let prefix = prefix();
        let _logged = Deleted::created(format!("{prefix}articles"));
        let _reviews = Deleted::created(format!("{prefix}reviews"));
        let _tickets = Deleted::created(format!("{prefix}tickets"));
        let app = live_app(&directory, engine, &prefix).await;
        cleaning(&app, &["Article", "Review", "Ticket"], async {
            exercise(&app, false).await?;
            reviews(&app, true).await
        })
        .await;
    }

    fn names<const N: usize>(titles: [&str; N]) -> Vec<String> {
        titles.into_iter().map(Into::into).collect()
    }

    async fn memo_titles<S: search::SearchMode>(query: search::Query<Memo, S>) -> laravel::Result<Vec<String>> {
        Ok(query.get().await?.into_iter().map(|memo| memo.title).collect())
    }

    /// Search the memos by meaning on `engine`, after syncing them from PostgreSQL with the
    /// embeddings of their keywords. `pasta` embeds as `[1, 0, 0, 1]`, so the carbonara's
    /// similarity is 1, the spaghetti's 0.71, Japan's 0.22, and the cake's 0.17.
    #[cfg(feature = "database-postgres")]
    async fn search_memos_by_meaning(engine: EngineConfig, database: &str, prefix: &str) {
        let connection = crate::support::fresh_database(&var("LARAVEL_TEST_POSTGRES_URL"), database)
            .await
            .unwrap();
        let search = SearchConfig {
            engine,
            prefix: prefix.to_owned(),
            ..SearchConfig::default()
        };
        let app = app_on(connection, search).await;
        cleaning(&app, &["Memo", "Recipe"], async {
            app.command("search:index Memo").await.assert_successful();
            crate::search_semantic::seed_memos().await?;

            let pasta = || Memo::search("pasta");
            eventually(names(["How I make carbonara", "Spaghetti for dessert"]), async || {
                memo_titles(pasta().semantic()).await
            })
            .await?;
            eventually(names(["How I make carbonara"]), async || {
                memo_titles(pasta().semantic().min_similarity(0.8)).await
            })
            .await?;
            eventually(names(["Spaghetti for dessert"]), async || {
                memo_titles(pasta().semantic().filter(Memo::category.eq("dessert"))).await
            })
            .await?;
            // Only the spaghetti's text says pasta, and it's second by meaning, so it leads the
            // fusion. Every engine keeps only the semantic matches at least 0.6 similar, so
            // neither Japan nor the cake is found.
            eventually(names(["Spaghetti for dessert", "How I make carbonara"]), async || {
                memo_titles(pasta().hybrid()).await
            })
            .await?;
            let page = app.get("/api/memos?q=pasta&page=2").await.assert_ok().json();
            assert_eq!(
                (page["total"].clone(), page["data"][0]["title"].clone()),
                (json!(2), json!("Spaghetti for dessert"))
            );

            // The twin embeds as the spaghetti does, `[2, 2, 0, 1]`, so the newer twin comes first.
            create!(Memo {
                title: "Spaghetti dessert again",
                body: "Pasta with chocolate.",
                category: "dessert",
                views: 0,
                embedding: None
            })
            .await?;
            eventually(
                names([
                    "How I make carbonara",
                    "Spaghetti dessert again",
                    "Spaghetti for dessert",
                ]),
                async || memo_titles(pasta().semantic()).await,
            )
            .await?;

            // A hybrid search for a recipe's key puts the recipe first, then the semantic
            // matches: the key embeds as `[0, 0, 0, 1]`, so the notes are 1 similar, the pasta
            // 0.71, and the trip itself 0.45, below the cutoff.
            app.command("search:index Recipe").await.assert_successful();
            let trip = create!(Recipe { title: "Trip to Japan" }).await?;
            let notes = create!(Recipe { title: "Notes" }).await?;
            let pasta = create!(Recipe { title: "Pasta" }).await?;
            eventually(vec![trip.id, notes.id, pasta.id], async || {
                Recipe::search(trip.id.to_string()).hybrid().keys().await
            })
            .await?;
            Ok(())
        })
        .await;
    }

    /// Search dishes, whose document holds the author's name and whose model holds the
    /// embedding of the document's text, by their authors on `engine`.
    #[cfg(feature = "database-postgres")]
    async fn search_dishes_by_their_authors(engine: EngineConfig, database: &str, prefix: &str) {
        use super::meaning::{dish_titles, seed_dishes};

        let connection = crate::support::fresh_database(&var("LARAVEL_TEST_POSTGRES_URL"), database)
            .await
            .unwrap();
        let search = SearchConfig {
            engine,
            prefix: prefix.to_owned(),
            ..SearchConfig::default()
        };
        let app = app_on(connection, search).await;
        cleaning(&app, &["Dish"], async {
            app.command("search:index Dish").await.assert_successful();
            seed_dishes().await?;

            eventually(names(["Sunday lunch"]), async || {
                dish_titles(Dish::search("pasta grannies").semantic()).await
            })
            .await?;
            eventually(names(["Sunday baking"]), async || {
                dish_titles(Dish::search("sunday").filter(col("author").eq("Sweet Tooth Bakery"))).await
            })
            .await?;
            eventually(names(["Sunday lunch"]), async || {
                dish_titles(Dish::search("grannies")).await
            })
            .await?;
            Ok(())
        })
        .await;
    }

    /// Search articles by meaning with the engine's own embedding model, after `prepare` sets
    /// up anything the engine needs beyond `search:index`. None of the articles says pasta, and
    /// the two about cooking carbonara mean it.
    async fn search_articles_natively(engine: EngineConfig, prefix: &str, prepare: impl AsyncFnOnce(&Application)) {
        let directory = crate::support::TempDir::new("search-live-native");
        let app = live_app(&directory, engine, prefix).await;
        with_cleanup(&app, async {
            app.command("search:index Article").await.assert_successful();
            prepare(&app).await;
            for (title, body, published, rank) in [
                ("Hello World", "A first post.", true, 1),
                ("Carbonara at home", "Guanciale, eggs, and pecorino.", true, 2),
                ("Weeknight dinners", "Carbonara takes fifteen minutes.", true, 3),
                ("Draft about carbonara", "Unfinished.", false, 4),
            ] {
                create!(Article {
                    title,
                    body,
                    published,
                    rank
                })
                .await?;
            }

            eventually((4, names(["Carbonara at home", "Weeknight dinners"])), async || {
                let mut found = Article::search("pasta recipes")
                    .semantic()
                    .min_similarity(0.0)
                    .get()
                    .await?
                    .into_iter()
                    .map(|article| article.title)
                    .collect::<Vec<_>>();
                eprintln!("the semantic search for pasta recipes found {found:?}");
                let count = found.len();
                found.truncate(2);
                found.sort();
                Ok((count, found))
            })
            .await?;
            // Hello World is less than 0.6 similar to carbonara, and doesn't say it. Typesense fuses
            // the two rankings itself, so the order of the three is each engine's own.
            let found = Article::search("carbonara").hybrid().get().await?;
            eprintln!("the hybrid search for carbonara found {:?}", titles(&found));
            let mut found = titles(&found);
            found.sort_unstable();
            assert_eq!(
                found,
                ["Carbonara at home", "Draft about carbonara", "Weeknight dinners"]
            );
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_MEILISEARCH_URL and LARAVEL_TEST_MEILISEARCH_KEY pointing to a Meilisearch server"]
    async fn meilisearch_searches_by_meaning() {
        search_memos_by_meaning(meilisearch_engine(None), "search_live_meilisearch_meaning", &prefix()).await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_TYPESENSE_URL and LARAVEL_TEST_TYPESENSE_KEY pointing to a Typesense server"]
    async fn typesense_searches_by_meaning() {
        search_memos_by_meaning(typesense_engine(None), "search_live_typesense_meaning", &prefix()).await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_TURBOPUFFER_KEY for a Turbopuffer account in gcp-us-central1; run with --nocapture to log the namespace"]
    async fn turbopuffer_searches_by_meaning() {
        let prefix = prefix();
        let _logged = Deleted::created(format!("{prefix}memos"));
        let _recipes = Deleted::created(format!("{prefix}recipes"));
        search_memos_by_meaning(turbopuffer_engine(None), "search_live_turbopuffer_meaning", &prefix).await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_MEILISEARCH_URL and LARAVEL_TEST_MEILISEARCH_KEY pointing to a Meilisearch server"]
    async fn meilisearch_searches_a_document_with_an_embedding() {
        search_dishes_by_their_authors(meilisearch_engine(None), "search_live_meilisearch_dishes", &prefix()).await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_TYPESENSE_URL and LARAVEL_TEST_TYPESENSE_KEY pointing to a Typesense server"]
    async fn typesense_searches_a_document_with_an_embedding() {
        search_dishes_by_their_authors(typesense_engine(None), "search_live_typesense_dishes", &prefix()).await;
    }

    #[tokio::test]
    #[cfg(feature = "database-postgres")]
    #[ignore = "requires LARAVEL_TEST_POSTGRES_URL with pgvector, and LARAVEL_TEST_TURBOPUFFER_KEY for a Turbopuffer account in gcp-us-central1; run with --nocapture to log the namespace"]
    async fn turbopuffer_searches_a_document_with_an_embedding() {
        let prefix = prefix();
        let _logged = Deleted::created(format!("{prefix}dishes"));
        search_dishes_by_their_authors(turbopuffer_engine(None), "search_live_turbopuffer_dishes", &prefix).await;
    }

    /// Meilisearch embeds with a Hugging Face model in its own process, from the `laravel`
    /// embedder that `search:index` sets up from the configuration, with no settings of the
    /// application's own.
    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_MEILISEARCH_URL and LARAVEL_TEST_MEILISEARCH_KEY pointing to a Meilisearch server that can download BAAI/bge-small-en-v1.5"]
    async fn meilisearch_embeds_natively() {
        let engine = meilisearch_engine(Some(MeilisearchEmbedder::HuggingFace {
            model: "BAAI/bge-small-en-v1.5".into(),
        }));
        search_articles_natively(engine, &prefix(), async |app: &Application| {
            // The embedder is already set up, so Meilisearch doesn't embed the index again.
            app.command("search:index Article")
                .await
                .assert_successful()
                .assert_error_output_contains("is up to date.");
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_TYPESENSE_URL and LARAVEL_TEST_TYPESENSE_KEY pointing to a Typesense server that can download ts/all-MiniLM-L12-v2"]
    async fn typesense_embeds_natively() {
        search_articles_natively(
            typesense_engine(Some("ts/all-MiniLM-L12-v2")),
            &prefix(),
            async |_: &Application| {},
        )
        .await;
    }

    /// Turbopuffer's `nvidia/nemotron-3-embed-8b` bills about $0.01 for each million tokens, far
    /// less than a cent for the four short articles.
    #[tokio::test]
    #[ignore = "requires LARAVEL_TEST_TURBOPUFFER_KEY for a Turbopuffer account in gcp-us-central1; run with --nocapture to log the namespace"]
    async fn turbopuffer_embeds_natively() {
        let prefix = prefix();
        let _logged = Deleted::created(format!("{prefix}articles"));
        search_articles_natively(
            turbopuffer_engine(Some("nvidia/nemotron-3-embed-8b")),
            &prefix,
            async |_: &Application| {},
        )
        .await;
    }

    /// Logs the one namespace a Turbopuffer test creates, so every run can be audited, and logs
    /// it again when dropped. The test deletes the namespace before it reports a failure, so the
    /// guard logs the deletion after either outcome.
    struct Deleted(String);

    impl Deleted {
        fn created(namespace: String) -> Self {
            eprintln!("turbopuffer namespace created: {namespace}");
            Self(namespace)
        }
    }

    impl Drop for Deleted {
        fn drop(&mut self) {
            eprintln!("turbopuffer namespace deleted: {}", self.0);
        }
    }
}

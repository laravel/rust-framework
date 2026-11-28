use std::sync::{Arc, Mutex, PoisonError};

use laravel::config::database::ConnectionConfig;
use laravel::config::search::{EngineConfig, Search as SearchConfig};
use laravel::db::{self, Driver, Vector, col, values};
use laravel::http::{Json, Request};
use laravel::model::{create, model, update};
use laravel::search::{self, Searchable};
use laravel::testing::prelude::*;

#[model(searchable)]
pub struct Memo {
    pub id: i64,
    #[search]
    pub title: String,
    #[search]
    pub body: String,
    #[search(filter, sort)]
    pub category: String,
    pub views: i64,
    #[search(embedding, dimensions = 4)]
    pub embedding: Option<Vector>,
}

impl Searchable for Memo {}

#[model(searchable)]
pub struct Plain {
    pub id: i64,
    #[search]
    pub title: String,
}

impl Searchable for Plain {}

/// A model whose key a search matches as text, which its embeddings leave out.
#[model(searchable)]
pub struct Recipe {
    #[search]
    pub id: laravel::str::Uuid,
    #[search]
    pub title: String,
    #[search(embedding, dimensions = 4)]
    pub embedding: Option<Vector>,
}

impl Searchable for Recipe {}

/// The texts of each call to the embedder, in order.
type Batches = Arc<Mutex<Vec<Vec<String>>>>;

fn taken(batches: &Batches) -> Vec<Vec<String>> {
    std::mem::take(&mut *batches.lock().unwrap_or_else(PoisonError::into_inner))
}

fn sizes(batches: &Batches) -> Vec<usize> {
    taken(batches).iter().map(Vec::len).collect()
}

/// An embedding of four dimensions that counts topic words: pasta, dessert, and travel, plus 1 in
/// the last dimension so that no embedding is all zeros.
pub(crate) fn keywords(text: &str) -> Vector {
    let mut vector = vec![0.0, 0.0, 0.0, 1.0];
    for word in text.to_lowercase().split(|letter: char| !letter.is_alphabetic()) {
        match word {
            "pasta" | "carbonara" | "spaghetti" => vector[0] += 1.0,
            "dessert" | "cake" | "chocolate" | "sweet" => vector[1] += 1.0,
            "trip" | "travel" | "flight" | "japan" => vector[2] += 1.0,
            _ => {}
        }
    }
    vector.into()
}

fn app(connection: ConnectionConfig, embedder: bool) -> (Application, Batches) {
    app_on(connection, embedder, EngineConfig::Database)
}

fn app_on(connection: ConnectionConfig, embedder: bool, engine: EngineConfig) -> (Application, Batches) {
    let batches = Batches::default();
    let recorded = Arc::clone(&batches);
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
            config.set(SearchConfig {
                engine,
                ..SearchConfig::default()
            });
        })
        .with_services(move |app| {
            if embedder {
                let recorded = Arc::clone(&recorded);
                app.search().embed_with(move |texts: Vec<String>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        let vectors = texts.iter().map(|text| keywords(text)).collect();
                        recorded.lock().unwrap_or_else(PoisonError::into_inner).push(texts);
                        Ok(vectors)
                    }
                });
            }
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/memos/semantic", |request: Request| async move {
                    let terms = request.query("q").unwrap_or_default();
                    Ok::<_, laravel::Error>(Json(Memo::search(terms).semantic().paginate(1).await?))
                });
                route.get("/memos/hybrid", |request: Request| async move {
                    let terms = request.query("q").unwrap_or_default();
                    Ok::<_, laravel::Error>(Json(Memo::search(terms).hybrid().paginate(1).await?))
                });
                route.get("/memos/hybrid/simple", |request: Request| async move {
                    let terms = request.query("q").unwrap_or_default();
                    Ok::<_, laravel::Error>(Json(Memo::search(terms).hybrid().simple_paginate(1).await?))
                });
            });
        })
        .create();

    (app, batches)
}

pub(crate) async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    if connection.driver() == Driver::Postgres {
        connection.schema().ensure_vector_extension().await?;
    }
    let vectors = matches!(connection.driver(), Driver::Postgres | Driver::MariaDb);
    connection
        .schema()
        .create("memos", |table| {
            table.id();
            table.string("title");
            table.text("body");
            table.string("category");
            table.big_integer("views").default(0);
            if vectors {
                table.vector("embedding", 4).nullable();
            } else {
                table.text("embedding").nullable();
            }
        })
        .await?;
    connection
        .schema()
        .create("plains", |table| {
            table.id();
            table.string("title");
        })
        .await?;
    connection
        .schema()
        .create("recipes", |table| {
            table.uuid("id").primary();
            table.string("title");
            if vectors {
                table.vector("embedding", 4).nullable();
            } else {
                table.text("embedding").nullable();
            }
        })
        .await
}

/// | Memo | Title | Body | Category | Embedding |
/// | --- | --- | --- | --- | --- |
/// | 1 | How I make carbonara | Guanciale and eggs. | dinner | `[1, 0, 0, 1]` |
/// | 2 | Chocolate cake | A sweet dessert. | dessert | `[0, 4, 0, 1]` |
/// | 3 | Spaghetti for dessert | Pasta with chocolate. | dessert | `[2, 2, 0, 1]` |
/// | 4 | Packing for Japan | A trip by flight. | travel | `[0, 0, 3, 1]` |
///
/// `pasta` embeds as `[1, 0, 0, 1]`, so its similarity is 1 to the carbonara, 0.71 to the
/// spaghetti, 0.22 to Japan, and 0.17 to the cake.
async fn seed() -> laravel::Result<Vec<Memo>> {
    create_tables().await?;
    seed_memos().await
}

pub(crate) async fn seed_memos() -> laravel::Result<Vec<Memo>> {
    let mut notes = Vec::new();
    for (title, body, category) in [
        ("How I make carbonara", "Guanciale and eggs.", "dinner"),
        ("Chocolate cake", "A sweet dessert.", "dessert"),
        ("Spaghetti for dessert", "Pasta with chocolate.", "dessert"),
        ("Packing for Japan", "A trip by flight.", "travel"),
    ] {
        notes.push(
            create!(Memo {
                title,
                body,
                category,
                views: 0,
                embedding: None
            })
            .await?,
        );
    }

    Ok(notes)
}

fn titles(notes: &[Memo]) -> Vec<&str> {
    notes.iter().map(|note| note.title.as_str()).collect()
}

async fn stored(id: i64) -> laravel::Result<Option<Vector>> {
    db::table("memos").filter(col("id").eq(id)).value("embedding").await
}

async fn semantic_and_hybrid_searches_rank_by_meaning(app: Application, batches: Batches) -> laravel::Result<()> {
    let notes = app.scope(seed).await?;
    assert_eq!(sizes(&batches), [1, 1, 1, 1], "each create embeds its note's text");

    app.scope(async || {
        assert_eq!(stored(notes[2].id).await?, Some(vec![2.0, 2.0, 0.0, 1.0].into()));

        let search = async |query: laravel::search::Query<Memo, search::SemanticSearch>| {
            Ok::<_, laravel::Error>(titles(&query.get().await?).join(", "))
        };
        assert_eq!(
            search(Memo::search("pasta").semantic()).await?,
            "How I make carbonara, Spaghetti for dessert"
        );
        assert_eq!(
            search(Memo::search("pasta").semantic().min_similarity(0.8)).await?,
            "How I make carbonara"
        );
        assert_eq!(
            search(Memo::search("pasta").semantic().min_similarity(0.2)).await?,
            "How I make carbonara, Spaghetti for dessert, Packing for Japan"
        );
        assert_eq!(
            search(Memo::search("pasta").semantic().filter(Memo::category.eq("dessert"))).await?,
            "Spaghetti for dessert"
        );
        assert_eq!(
            search(Memo::search("pasta").semantic().limit(1)).await?,
            "How I make carbonara"
        );
        // `when` keeps the mode, so its clauses may call the mode's own methods.
        assert_eq!(
            search(
                Memo::search("pasta")
                    .semantic()
                    .when(true, |search| search.min_similarity(0.8))
            )
            .await?,
            "How I make carbonara"
        );

        let hybrid = async |query: laravel::search::Query<Memo, search::HybridSearch>| {
            Ok::<_, laravel::Error>(titles(&query.get().await?).join(", "))
        };
        // The text matches only the spaghetti's body, and both rankings place it.
        assert_eq!(
            hybrid(Memo::search("pasta").hybrid()).await?,
            "Spaghetti for dessert, How I make carbonara"
        );
        // Each is first in one ranking and second in the other, so the newest key wins the tie.
        assert_eq!(
            hybrid(Memo::search("dessert").hybrid()).await?,
            "Spaghetti for dessert, Chocolate cake"
        );
        assert_eq!(
            hybrid(Memo::search("dessert").hybrid().weights(1.0, 2.0)).await?,
            "Chocolate cake, Spaghetti for dessert"
        );
        assert_eq!(
            hybrid(
                Memo::search("dessert")
                    .hybrid()
                    .when_some(Some(2.0), |search, semantic| search.weights(1.0, semantic))
            )
            .await?,
            "Chocolate cake, Spaghetti for dessert"
        );
        assert_eq!(
            hybrid(Memo::search("dessert").hybrid().weights(2.0, 1.0)).await?,
            "Spaghetti for dessert, Chocolate cake"
        );
        assert_eq!(
            hybrid(Memo::search("pasta").hybrid().limit(1)).await?,
            "Spaghetti for dessert"
        );
        assert_eq!(Memo::search("pasta").hybrid().keys().await?, [notes[2].id, notes[0].id]);
        assert_eq!(
            Memo::search("pasta").semantic().first().await?.map(|note| note.title),
            Some("How I make carbonara".to_owned())
        );
        assert_eq!(sizes(&batches), [1; 14], "each search embeds its terms");

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let page = app.get("/memos/semantic?q=pasta&page=2").await.assert_ok().json();
    assert_eq!(
        (page["total"].clone(), page["data"][0]["title"].clone()),
        (json!(2), json!("Spaghetti for dessert"))
    );
    let page = app.get("/memos/hybrid?q=pasta&page=2").await.assert_ok().json();
    assert_eq!(
        (page["total"].clone(), page["data"][0]["title"].clone()),
        (json!(2), json!("How I make carbonara"))
    );
    assert_eq!(page["prev_page_url"], "http://localhost/memos/hybrid?q=pasta&page=1");
    for past in ["/memos/hybrid?q=pasta&page=3", "/memos/hybrid?q=pasta&page=11"] {
        let page = app.get(past).await.assert_ok().json();
        assert_eq!(
            (page["total"].clone(), page["data"].clone()),
            (json!(2), json!([])),
            "{past}"
        );
    }
    let page = app.get("/memos/hybrid/simple?q=pasta").await.assert_ok().json();
    assert_eq!(page["data"][0]["title"], "Spaghetti for dessert");
    assert_eq!(
        page["next_page_url"],
        "http://localhost/memos/hybrid/simple?q=pasta&page=2"
    );
    taken(&batches);

    app.scope(async || {
        let mut carbonara = notes[0].clone();
        update!(carbonara { views: 5 }).await?;
        assert!(
            taken(&batches).is_empty(),
            "an update of an unmarked column embeds nothing"
        );
        update!(carbonara {
            title: "Chocolate carbonara"
        })
        .await?;
        assert_eq!(taken(&batches), [["Chocolate carbonara\n\nGuanciale and eggs."]]);
        assert_eq!(stored(carbonara.id).await?, Some(vec![1.0, 1.0, 0.0, 1.0].into()));

        // Blank text stores no embedding, and asks the embedder for nothing.
        update!(carbonara { title: " ", body: "" }).await?;
        assert!(taken(&batches).is_empty());
        assert_eq!(stored(carbonara.id).await?, None);

        // A muted write keeps the stored embedding; `search::sync` embeds the rows it's given.
        let mut cake = notes[1].clone();
        search::without_syncing(async || update!(cake { title: "Travel cake" }).await).await?;
        assert_eq!(stored(cake.id).await?, Some(vec![0.0, 4.0, 0.0, 1.0].into()));
        search::sync(Memo::query().filter(Memo::id.is_in([notes[1].id, notes[3].id]))).await?;
        assert_eq!(sizes(&batches), [2]);
        assert_eq!(stored(cake.id).await?, Some(vec![0.0, 3.0, 1.0, 1.0].into()));

        let rows: Vec<_> = (0..150)
            .map(|number| values! { title: format!("Imported {number}"), body: "pasta", category: "dinner" })
            .collect();
        db::table("memos").insert(rows).await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.command("search:import Memo")
        .await
        .assert_successful()
        .assert_error_output_contains("150 `Memo` rows without an embedding embedded.");
    assert_eq!(sizes(&batches), [100, 50]);
    // The carbonara's text is blank, so it stays without an embedding and isn't counted.
    app.command("search:import Memo")
        .await
        .assert_successful()
        .assert_error_output_contains("0 `Memo` rows without an embedding embedded.");
    assert!(taken(&batches).is_empty());
    app.scope(async || {
        assert_eq!(
            Memo::search("spaghetti").semantic().keys().await?.len(),
            151,
            "the imported rows and the spaghetti match pasta"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
}

macro_rules! on_vector_databases {
    ($($scenario:ident => $database:literal,)*) => {
        #[cfg(feature = "database-postgres")]
        mod postgres {
            $(
                #[tokio::test]
                #[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
                async fn $scenario() -> laravel::Result<()> {
                    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
                    let (app, batches) = super::app(crate::support::fresh_database(&url, $database).await?, true);
                    super::$scenario(app, batches).await
                }
            )*
        }

        #[cfg(feature = "database-mysql")]
        mod mariadb {
            $(
                #[tokio::test]
                #[ignore = "requires LARAVEL_TEST_MARIADB_URL pointing to a disposable MariaDB 11.7 or later database"]
                async fn $scenario() -> laravel::Result<()> {
                    let url = std::env::var("LARAVEL_TEST_MARIADB_URL")?;
                    let (app, batches) = super::app(crate::support::fresh_database(&url, $database).await?, true);
                    super::$scenario(app, batches).await
                }
            )*
        }
    };
}

/// A queued `search:import` dispatches each chunk with `keep_embeddings`, so the job embeds only
/// the rows without an embedding and sends the others' stored embeddings.
async fn queued_imports_keep_stored_embeddings(connection: ConnectionConfig) -> laravel::Result<()> {
    let batches = Batches::default();
    let recorded = Arc::clone(&batches);
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
            config.queue.default = "database".into();
            config.set(laravel::config::search::Search {
                queue: true,
                ..laravel::config::search::Search::default()
            });
        })
        .with_services(move |app| {
            app.search().embed_with(move |texts: Vec<String>| {
                let recorded = Arc::clone(&recorded);
                async move {
                    let vectors = texts.iter().map(|text| keywords(text)).collect();
                    recorded.lock().unwrap_or_else(PoisonError::into_inner).push(texts);
                    Ok(vectors)
                }
            });
        })
        .create();
    let index = app
        .scope(async || {
            let connection = db::default_connection()?;
            connection
                .query(crate::queue::database::create_table(connection.driver()))
                .statement()
                .await?;
            create_tables().await?;
            search::without_syncing(seed_memos).await?;
            db::table("memos")
                .filter(col("title").ne("Chocolate cake"))
                .update(values! { embedding: Vector::from(vec![9.0, 0.0, 0.0, 1.0]) })
                .await?;
            Ok::<_, laravel::Error>(search::fake())
        })
        .await?;

    app.command("search:import Memo")
        .await
        .assert_successful()
        .assert_error_output_contains("4 `Memo` rows queued for index `memos`.");
    assert!(taken(&batches).is_empty(), "the import only queues");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        app.command("queue:work --stop-when-empty"),
    )
    .await
    .expect("the worker should stop once no job is available")
    .assert_successful();

    assert_eq!(taken(&batches), [["Chocolate cake\n\nA sweet dessert."]]);
    let embeddings: Vec<serde_json::Value> = index
        .documents::<Memo>()
        .iter()
        .map(|document| document["embedding"].clone())
        .collect();
    assert_eq!(
        embeddings,
        [
            json!([9.0, 0.0, 0.0, 1.0]),
            json!([0.0, 4.0, 0.0, 1.0]),
            json!([9.0, 0.0, 0.0, 1.0]),
            json!([9.0, 0.0, 0.0, 1.0]),
        ]
    );

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
async fn queued_imports_keep_stored_embeddings_on_postgres() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    queued_imports_keep_stored_embeddings(crate::support::fresh_database(&url, "laravel_search_semantic_queued").await?)
        .await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MARIADB_URL pointing to a disposable MariaDB 11.7 or later database"]
async fn queued_imports_keep_stored_embeddings_on_mariadb() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_MARIADB_URL")?;
    queued_imports_keep_stored_embeddings(crate::support::fresh_database(&url, "laravel_search_semantic_queued").await?)
        .await
}

fn sqlite() -> ConnectionConfig {
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    connection
}

/// A sync stores each embedding in the table on every engine, so the fake runs on a database with
/// vector columns too.
async fn the_fake_ranks_by_cosine_similarity(app: Application, _batches: Batches) -> laravel::Result<()> {
    app.scope(async || {
        create_tables().await?;
        let index = search::fake();
        let notes = seed_memos().await?;
        assert_eq!(index.documents::<Memo>()[2]["embedding"], json!([2.0, 2.0, 0.0, 1.0]));

        let pasta = Memo::search("pasta").semantic().get().await?;
        assert_eq!(titles(&pasta), ["How I make carbonara", "Spaghetti for dessert"]);
        let close = Memo::search("pasta").semantic().min_similarity(0.2).keys().await?;
        assert_eq!(close, [notes[0].id, notes[2].id, notes[3].id]);
        let hybrid = Memo::search("dessert").hybrid().get().await?;
        assert_eq!(titles(&hybrid), ["Spaghetti for dessert", "Chocolate cake"]);
        let weighed = Memo::search("dessert").hybrid().weights(1.0, 2.0).get().await?;
        assert_eq!(titles(&weighed), ["Chocolate cake", "Spaghetti for dessert"]);
        let dessert = Memo::search("pasta")
            .semantic()
            .filter(Memo::category.eq("dessert"))
            .get()
            .await?;
        assert_eq!(titles(&dessert), ["Spaghetti for dessert"]);

        Ok(())
    })
    .await
}

/// A hybrid search whose terms are a key puts the key's row first, as a text search does, and
/// then the semantic matches, on the `database` engine and on the fake. The key's row matches
/// only as text, and it ties the newer, most similar row, which would otherwise come first.
async fn a_hybrid_search_for_a_key_puts_its_row_first(app: Application, _batches: Batches) -> laravel::Result<()> {
    app.scope(async || {
        create_tables().await?;
        let trip = create!(Recipe { title: "Trip to Japan" }).await?;
        let notes = create!(Recipe { title: "Notes" }).await?;
        let pasta = create!(Recipe { title: "Pasta" }).await?;
        let expected = [trip.id, notes.id, pasta.id];
        assert_eq!(Recipe::search(trip.id.to_string()).hybrid().keys().await?, expected);

        let _index = search::fake();
        for recipe in [&trip, &notes, &pasta] {
            search::sync(recipe).await?;
        }
        assert_eq!(Recipe::search(trip.id.to_string()).hybrid().keys().await?, expected);

        Ok(())
    })
    .await
}

on_vector_databases! {
    semantic_and_hybrid_searches_rank_by_meaning => "laravel_search_semantic",
    the_fake_ranks_by_cosine_similarity => "laravel_search_semantic_fake",
    a_hybrid_search_for_a_key_puts_its_row_first => "laravel_search_semantic_key",
}

#[tokio::test]
async fn semantic_searches_name_what_stops_them() -> laravel::Result<()> {
    let (app, _batches) = app(sqlite(), true);
    app.scope(async || {
        create_tables().await?;
        let error = async |result: laravel::Result<Vec<Memo>>| result.unwrap_err().to_string();

        assert!(
            error(Memo::search(" ").semantic().get().await)
                .await
                .starts_with("`Memo::search` needs search terms")
        );
        assert_eq!(
            error(
                Memo::search("pasta")
                    .order_by(Memo::category.asc())
                    .semantic()
                    .get()
                    .await
            )
            .await,
            "a semantic search of `Memo` ranks its matches by similarity, so it can't also order them by \
             `category`; remove `order_by`, `latest`, or `oldest`, or search with text alone"
        );
        assert_eq!(
            error(Memo::search("pasta").semantic().min_similarity(1.5).get().await).await,
            "`min_similarity` takes a cosine similarity from 0 to 1, but the search of `Memo` passed 1.5"
        );
        assert_eq!(
            error(Memo::search("pasta").hybrid().weights(0.0, 1.0).get().await).await,
            "`weights` takes positive weights, but the search of `Memo` passed 0 and 1"
        );
        assert_eq!(
            error(Memo::search("pasta").hybrid().get().await).await,
            "the `database` engine runs a hybrid search of `Memo` on PostgreSQL with pgvector and on MariaDB 11.7 \
             or later, but the database is SQLite; use one of them, or set `SEARCH_ENGINE` to an engine that keeps \
             an index"
        );
        assert_eq!(
            Plain::search("pasta").semantic().get().await.unwrap_err().to_string(),
            "a semantic search of `Plain` compares embeddings, but `Plain` has no embedding field; mark an \
             `Option<db::Vector>` field `#[search(embedding, dimensions = N)]`, such as `#[search(embedding, \
             dimensions = 1536)] pub embedding: Option<db::Vector>`, and register an embedder with \
             `app.search().embed_with(..)`, or search with Meilisearch, Typesense, or Turbopuffer and set its \
             embedding variable, so the engine embeds the documents itself"
        );

        Ok(())
    })
    .await
}

/// The `discard` engine keeps and finds nothing, so a sync, an import, and a semantic search never
/// call the embedder, and tests of a model with an embedding field don't reach the embedding
/// provider.
#[tokio::test]
async fn the_discard_engine_never_calls_the_embedder() -> laravel::Result<()> {
    let (app, batches) = app_on(sqlite(), true, EngineConfig::Discard);
    app.scope(async || {
        let mut memo = seed().await?.remove(0);
        update!(memo {
            title: "Pasta carbonara"
        })
        .await?;
        assert_eq!(Memo::find(memo.id).await?.expect("the memo").embedding, None);
        assert!(Memo::search("pasta").semantic().get().await?.is_empty());
        assert!(Memo::search("pasta").hybrid().get().await?.is_empty());
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.command("search:import Memo --fresh")
        .await
        .assert_successful()
        .assert_error_output_contains("The `discard` engine keeps no indexes, so there's nothing to import.");
    assert!(taken(&batches).is_empty());

    Ok(())
}

/// `search:import --fresh` embeds every row again, such as after a change of embedding model,
/// on the `database` engine and on an engine with an index, which the fake stands in for.
#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
async fn a_fresh_import_embeds_every_row_again() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let connection = crate::support::fresh_database(&url, "laravel_search_semantic_fresh").await?;
    let (app, batches) = app(connection, true);
    app.scope(seed).await?;
    assert_eq!(sizes(&batches), [1, 1, 1, 1], "each write embedded its row");

    app.command("search:import Memo")
        .await
        .assert_successful()
        .assert_error_output_contains("0 `Memo` rows without an embedding embedded.");
    assert!(taken(&batches).is_empty());
    app.command("search:import Memo --fresh")
        .await
        .assert_successful()
        .assert_error_output_contains("4 `Memo` rows embedded again.");
    assert_eq!(sizes(&batches), [4]);

    let index = app.scope(async || search::fake()).await;
    app.command("search:import Memo --fresh")
        .await
        .assert_successful()
        .assert_error_output_contains("4 `Memo` rows imported into index `memos`.");
    assert_eq!(sizes(&batches), [4]);
    assert_eq!(index.documents::<Memo>().len(), 4);

    Ok(())
}

/// A UUID key marked `#[search]` matches as text, but means nothing to an embedding model, so the
/// default embedding input leaves it out.
#[tokio::test]
async fn the_default_embedding_input_leaves_out_the_key() -> laravel::Result<()> {
    let (app, batches) = app(sqlite(), true);
    app.scope(async || {
        create_tables().await?;
        create!(Recipe { title: "Pasta" }).await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(taken(&batches), [vec!["Pasta".to_owned()]]);

    Ok(())
}

#[tokio::test]
async fn embedding_needs_an_embedder() -> laravel::Result<()> {
    let (app, _batches) = app(sqlite(), false);
    app.scope(async || {
        create_tables().await?;
        let index = search::fake();
        let note = search::without_syncing(async || {
            create!(Memo {
                title: "Pasta",
                body: "",
                category: "dinner",
                views: 0,
                embedding: None
            })
            .await
        })
        .await?;

        assert_eq!(
            search::sync(&note).await.unwrap_err().to_string(),
            "a sync of `Memo` needs embeddings, and the application has no embedder; register one with \
             `app.search().embed_with(..)` that calls your embedding provider"
        );
        assert_eq!(
            Memo::search("pasta").semantic().get().await.unwrap_err().to_string(),
            "a semantic search of `Memo` needs embeddings, and the application has no embedder; register one with \
             `app.search().embed_with(..)` that calls your embedding provider"
        );
        index.assert_nothing_indexed::<Memo>();

        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_embedder_returns_one_embedding_of_the_marked_dimensions_for_each_text() -> laravel::Result<()> {
    for (embeddings, message) in [
        (
            vec![],
            "the embedder returned 0 embeddings for 1 texts of `Memo`; return one embedding for each text, in order",
        ),
        (
            vec![Vector::from(vec![1.0, 0.0, 0.0])],
            "the embedder returned an embedding of 3 dimensions for `Memo`, whose `embedding` field is marked \
             `dimensions = 4`; mark the dimensions your embedding model returns",
        ),
    ] {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_config(move |config, _| {
                config.database.default = "app".into();
                config.database.add_connection("app", sqlite());
            })
            .with_services(move |app| {
                app.search()
                    .embed_with(move |_texts: Vec<String>| std::future::ready(Ok(embeddings.clone())));
            })
            .create();
        app.scope(async || {
            create_tables().await?;
            let _index = search::fake();
            let note = search::without_syncing(async || {
                create!(Memo {
                    title: "Pasta",
                    body: "",
                    category: "dinner",
                    views: 0,
                    embedding: None
                })
                .await
            })
            .await?;
            assert_eq!(search::sync(&note).await.unwrap_err().to_string(), message);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

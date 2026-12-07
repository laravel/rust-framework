//! A model keyed by `Ulid`, which generates, stores, filters, and serializes its key in lowercase.

use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{BelongsTo, HasMany, create, model};
use laravel::str::Ulid;
use laravel::testing::prelude::*;

#[model]
pub struct Note {
    pub id: Ulid,
    pub title: String,
    #[has_many]
    pub comments: HasMany<Comment>,
}

#[model]
pub struct Comment {
    pub id: Ulid,
    pub note_id: Ulid,
    pub body: String,
    #[belongs_to]
    pub note: BelongsTo<Note>,
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

#[tokio::test]
async fn ulid_keys_are_generated_stored_and_serialized_in_lowercase() -> laravel::Result<()> {
    app()
        .scope(async || {
            let connection = db::default_connection()?;
            connection
                .schema()
                .create("notes", |table| {
                    table.ulid("id").primary();
                    table.string("title");
                })
                .await?;
            connection
                .schema()
                .create("comments", |table| {
                    table.ulid("id").primary();
                    table.foreign_ulid("note_id");
                    table.string("body");
                })
                .await?;

            let note = create!(Note { title: "first" }).await?;
            let comment = create!(Comment {
                note_id: note.id,
                body: "hi"
            })
            .await?;

            let stored: String = db::table("notes").value("id").await?.expect("a row");
            assert_eq!(stored, note.id.to_string());
            assert_eq!(stored, stored.to_lowercase());
            assert_eq!(stored.len(), 26);

            assert_eq!(Note::find(note.id).await?.map(|found| found.id), Some(note.id));
            assert_eq!(Note::query().filter(Note::id.eq(note.id)).count().await?, 1);
            assert_eq!(serde_json::to_value(&note)?["id"], serde_json::json!(stored));
            let notes = Note::query().with(Note::comments).get().await?;
            assert_eq!(notes[0].comments[0].id, comment.id);
            let comments = Comment::query().with(Comment::note).get().await?;
            assert_eq!(comments[0].note.id, note.id);

            // A row that an older version wrote in uppercase still loads.
            db::table("notes")
                .insert(db::values! { "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "title": "legacy" })
                .await?;
            let legacy = Note::query().filter(Note::title.eq("legacy")).first().await?.unwrap();
            assert_eq!(legacy.id.to_string(), "01arz3ndektsv4rrffq69g5fav");

            Ok(())
        })
        .await
}

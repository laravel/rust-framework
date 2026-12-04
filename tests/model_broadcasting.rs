use laravel::broadcast::{self, Channel};
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{self, BroadcastsEvents, ModelEvent, create, model, update};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// A model that broadcasts with every default.
#[model(broadcasts)]
pub struct Post {
    pub id: i64,
    pub title: String,
    #[serde(skip)]
    pub secret: String,
}

impl BroadcastsEvents for Post {}

/// A model that chooses its own channels, names, and payload, and doesn't broadcast deletes.
#[model(broadcasts)]
pub struct Comment {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
}

impl BroadcastsEvents for Comment {
    fn broadcast_on(&self, event: ModelEvent) -> laravel::Result<Vec<Channel>> {
        if event == ModelEvent::Deleted {
            return Ok(Vec::new());
        }
        Ok(vec![
            Channel::private(format!("posts.{}", self.post_id))?,
            Channel::public("comments")?,
        ])
    }

    fn broadcast_as(&self, event: ModelEvent) -> String {
        format!("comment.{}", event.as_str().to_lowercase())
    }

    fn broadcast_with(&self, _event: ModelEvent) -> laravel::Result<Value> {
        Ok(json!({ "id": self.id, "body": self.body }))
    }
}

/// A model that doesn't broadcast.
#[model]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

fn app() -> Application {
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    for (table, columns) in [
        (
            "posts",
            "id INTEGER PRIMARY KEY, title TEXT NOT NULL, secret TEXT NOT NULL",
        ),
        (
            "comments",
            "id INTEGER PRIMARY KEY, post_id INTEGER NOT NULL, body TEXT NOT NULL",
        ),
        ("tags", "id INTEGER PRIMARY KEY, name TEXT NOT NULL"),
    ] {
        connection
            .query(db::sqlx::AssertSqlSafe(format!("CREATE TABLE {table} ({columns})")))
            .statement()
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn writes_broadcast_on_the_models_channel() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        let broadcasts = broadcast::fake();

        let mut post = create!(Post {
            title: "Hello",
            secret: "hidden"
        })
        .await?;
        update!(post { title: "Hello again" }).await?;
        update!(post { title: "Hello again" }).await?;
        post.delete().await?;
        create!(Tag { name: "rust" }).await?;

        let created = broadcasts.broadcast_named("PostCreated");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].channels, ["private-App.Models.Post.1"]);
        assert_eq!(
            created[0].payload,
            json!({
                "model": { "id": 1, "title": "Hello" },
                "connection": null,
                "queue": null,
                "afterCommit": true,
            })
        );
        assert!(created[0].queued);

        let updated = broadcasts.broadcast_named("PostUpdated");
        assert_eq!(updated.len(), 1, "an update that changes nothing doesn't broadcast");
        assert_eq!(updated[0].payload["model"]["title"], "Hello again");

        let deleted = broadcasts.broadcast_named("PostDeleted");
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].channels, ["private-App.Models.Post.1"]);
        assert_eq!(deleted[0].payload["model"]["id"], 1);

        assert!(broadcasts.broadcast_named("TagCreated").is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_model_chooses_its_channels_name_and_payload() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        let broadcasts = broadcast::fake();

        let mut comment = create!(Comment {
            post_id: 7,
            body: "First"
        })
        .await?;
        update!(comment { body: "Edited" }).await?;
        comment.delete().await?;

        let created = broadcasts.broadcast_named("comment.created");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].channels, ["private-posts.7", "comments"]);
        assert_eq!(created[0].payload, json!({ "id": 1, "body": "First" }));
        let updated = broadcasts.broadcast_named("comment.updated");
        assert_eq!(updated[0].payload, json!({ "id": 1, "body": "Edited" }));
        assert!(
            broadcasts.broadcast_named("comment.deleted").is_empty(),
            "no channels skip the broadcast"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn quiet_and_rolled_back_writes_broadcast_nothing() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        let broadcasts = broadcast::fake();

        let mut post = create!(Post {
            title: "Quiet",
            secret: ""
        })
        .quietly()
        .await?;
        update!(post { title: "Still quiet" }).quietly().await?;
        model::without_events(async {
            create!(Post {
                title: "Muted",
                secret: ""
            })
            .await
        })
        .await?;
        let rolled_back = db::transaction(async |_tx| {
            create!(Post {
                title: "Rolled back",
                secret: ""
            })
            .await?;
            Err::<(), _>(laravel::abort_with(409, "roll back"))
        })
        .await;
        assert!(rolled_back.is_err());
        post.delete_quietly().await?;

        broadcasts.assert_nothing_broadcasted();
        Ok(())
    })
    .await
}

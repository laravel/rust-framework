use std::sync::Mutex;

use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db;
use laravel::event::Event;
use laravel::model::{Deleted, HasMany, create, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

#[model(soft_deletes)]
pub struct Post {
    pub id: i64,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
    #[has_many]
    pub comments: HasMany<Comment>,
}

#[model(soft_deletes)]
pub struct Comment {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    pub deleted_at: Option<Timestamp>,
}

#[derive(Default)]
struct Recorded(Mutex<Vec<String>>);

impl Recorded {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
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
        .with_services(|app| {
            app.instance(Recorded::default());
        })
        .with_events(|events, _| {
            events.listen(|event: Event<Deleted<Post>>, recorded: Inject<Recorded>| async move {
                let state = if event.model.trashed() { "trashed" } else { "removed" };
                recorded
                    .0
                    .lock()
                    .unwrap()
                    .push(format!("deleted {} {state}", event.model.title));
            });
        })
        .create()
}

async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.string("title");
            table.timestamps();
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.big_integer("post_id");
            table.string("body");
            table.soft_deletes();
        })
        .await?;

    Ok(())
}

async fn titles(query: db::Builder<Post>) -> laravel::Result<Vec<String>> {
    let posts = query.order_by(Post::id).get().await?;
    Ok(posts.into_iter().map(|post| post.title).collect())
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

#[tokio::test]
async fn deleting_a_model_trashes_its_row_and_queries_leave_it_out() -> laravel::Result<()> {
    let app = app();
    let recorded = app.resolve::<Recorded>().await;
    app.travel_to(at("2026-12-01T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let draft = create!(Post { title: "Draft" }).await?;
        create!(Post { title: "Published" }).await?;
        let draft_id = draft.id;

        app.travel_to(at("2026-12-02T10:00:00Z"));
        draft.delete().await?;
        assert_eq!(recorded.take(), ["deleted Draft trashed"]);

        assert_eq!(titles(Post::query()).await?, ["Published"]);
        assert_eq!(Post::query().count().await?, 1);
        assert!(Post::find(draft_id).await?.is_none());
        assert!(Post::find_or_fail(draft_id).await.is_err());
        assert_eq!(titles(Post::query().with_trashed()).await?, ["Draft", "Published"]);
        assert_eq!(titles(Post::query().only_trashed()).await?, ["Draft"]);

        let trashed = Post::query().with_trashed().find_or_fail(draft_id).await?;
        assert!(trashed.trashed());
        assert_eq!(trashed.deleted_at, Some(at("2026-12-02T10:00:00Z")));
        assert_eq!(trashed.updated_at, at("2026-12-02T10:00:00Z"));
        assert_eq!(db::table("posts").count().await?, 2, "the row stays in the table");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_trashed_model_restores_refreshes_and_force_deletes() -> laravel::Result<()> {
    let app = app();
    let recorded = app.resolve::<Recorded>().await;
    app.travel_to(at("2026-12-01T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let post = create!(Post { title: "Draft" }).await?;
        let id = post.id;
        post.delete().await?;
        recorded.take();

        let mut post = Post::query().only_trashed().find_or_fail(id).await?;
        post.refresh().await?;
        assert!(post.trashed(), "a trashed model reloads its own row");

        app.travel_to(at("2026-12-03T08:00:00Z"));
        post.restore().await?;
        assert!(!post.trashed());
        assert_eq!(post.updated_at, at("2026-12-03T08:00:00Z"));
        assert_eq!(Post::find_or_fail(id).await?.deleted_at, None);

        post.force_delete().await?;
        assert_eq!(recorded.take(), ["deleted Draft removed"]);
        assert_eq!(db::table("posts").count().await?, 0);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn query_deletes_trash_rows_and_query_restores_and_force_deletes_reach_them() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-12-01T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        for title in ["First", "Second", "Third"] {
            create!(Post { title }).await?;
        }

        let trashed = Post::query().filter(Post::title.ne("Third")).delete().await?;
        assert_eq!(trashed, 2);
        assert_eq!(titles(Post::query()).await?, ["Third"]);
        assert_eq!(db::table("posts").count().await?, 3);

        let restored = Post::query().filter(Post::title.ne("Second")).restore().await?;
        assert_eq!(restored, 1, "only the trashed row that the filter matches");
        assert_eq!(titles(Post::query()).await?, ["First", "Third"]);

        assert_eq!(Post::query().only_trashed().force_delete().await?, 1);
        assert_eq!(titles(Post::query().with_trashed()).await?, ["First", "Third"]);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn relations_leave_out_trashed_related_rows() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let post = create!(Post { title: "Post" }).await?;
        create!(Comment {
            post_id: post.id,
            body: "Kept"
        })
        .await?;
        let spam = create!(Comment {
            post_id: post.id,
            body: "Spam"
        })
        .await?;
        spam.delete().await?;

        let post = Post::query()
            .with(Post::comments)
            .with_count(Post::comments)
            .first_or_fail()
            .await?;
        let bodies: Vec<&str> = post.comments.iter().map(|comment| comment.body.as_str()).collect();
        assert_eq!(bodies, ["Kept"]);
        assert_eq!(post.comments.count(), 1);

        assert_eq!(post.comments().count().await?, 1);
        assert_eq!(post.comments().with_trashed().count().await?, 2);
        assert_eq!(
            Post::query().filter(Post::comments.exists()).count().await?,
            1,
            "a post with a trashed comment still has a kept one"
        );

        Ok(())
    })
    .await
}

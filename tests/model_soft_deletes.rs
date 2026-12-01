use std::sync::Mutex;

use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::{self, col};
use laravel::event::Event;
use laravel::model::{BelongsTo, Deleted, HasMany, Hooks, Restored, create, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

#[model(soft_deletes)]
pub struct Author {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
    #[has_many]
    pub posts: HasMany<Post>,
}

#[model(soft_deletes, hooks)]
pub struct Post {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    pub locked: bool,
    pub deleted_at: Option<Timestamp>,
    #[belongs_to]
    pub author: BelongsTo<Author>,
}

impl Hooks for Post {
    async fn restoring(&self) -> laravel::Result<()> {
        laravel::abort_if(self.locked, 409)
    }
}

#[derive(Default)]
struct Recorded(Mutex<Vec<String>>);

impl Recorded {
    fn push(&self, event: String) {
        self.0.lock().unwrap().push(event);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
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
            events.listen(|event: Event<Deleted<Author>>, recorded: Inject<Recorded>| async move {
                let model = &event.model;
                let trashed = model.trashed();
                let touched = if trashed && model.deleted_at == Some(model.updated_at) {
                    format!(" at {}", model.updated_at)
                } else {
                    String::new()
                };
                recorded.push(format!("deleted {} trashed={trashed}{touched}", model.name));
            });
            events.listen(
                |event: Event<Restored<Author>>, recorded: Inject<Recorded>| async move {
                    recorded.push(format!("restored {}", event.model.name));
                },
            );
        })
        .create()
}

async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("authors", |table| {
            table.id();
            table.string("name");
            table.timestamps();
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("author_id");
            table.string("title");
            table.boolean("locked");
            table.soft_deletes();
        })
        .await?;

    Ok(())
}

async fn author(name: &str) -> laravel::Result<Author> {
    create!(Author { name }).await
}

async fn post(author: &Author, title: &str) -> laravel::Result<Post> {
    create!(Post {
        author_id: author.id,
        title,
        locked: false,
    })
    .await
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

fn names(authors: &[Author]) -> Vec<&str> {
    authors.iter().map(|author| author.name.as_str()).collect()
}

#[tokio::test]
async fn delete_sets_deleted_at_and_queries_leave_the_row_out() -> laravel::Result<()> {
    let app = app();
    let recorded = app.resolve::<Recorded>().await;
    app.travel_to(at("2026-12-01T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        author("Abigail").await?;
        assert!(!taylor.trashed());

        app.travel_to(at("2026-12-01T10:00:00Z"));
        taylor.delete().await?;
        assert_eq!(recorded.take(), ["deleted Taylor trashed=true at 2026-12-01T10:00:00Z"]);

        assert_eq!(names(&Author::all().await?), ["Abigail"]);
        assert!(Author::find(1).await?.is_none());
        assert_eq!(Author::query().count().await?, 1);
        assert_eq!(
            names(&Author::query().with_trashed().get().await?),
            ["Taylor", "Abigail"]
        );

        let trashed = Author::query().only_trashed().get().await?;
        assert_eq!(names(&trashed), ["Taylor"]);
        assert_eq!(trashed[0].deleted_at, Some(at("2026-12-01T10:00:00Z")));
        assert_eq!(
            trashed[0].updated_at,
            at("2026-12-01T10:00:00Z"),
            "the soft delete also touches `updated_at`"
        );
        assert!(trashed[0].trashed());

        let raw = db::table("authors").count().await?;
        assert_eq!(raw, 2, "the row stays in the table");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn restore_clears_deleted_at_after_the_restoring_hook() -> laravel::Result<()> {
    let app = app();
    let recorded = app.resolve::<Recorded>().await;

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        taylor.delete().await?;
        recorded.take();

        let mut taylor = Author::query().with_trashed().find_or_fail(1).await?;
        app.travel_to(at("2026-12-02T09:00:00Z"));
        taylor.restore().await?;
        assert!(!taylor.trashed());
        assert_eq!(
            taylor.updated_at,
            at("2026-12-02T09:00:00Z"),
            "the model gets the row's `updated_at`"
        );
        assert_eq!(Author::find_or_fail(1).await?.updated_at, at("2026-12-02T09:00:00Z"));
        assert_eq!(recorded.take(), ["restored Taylor"]);
        assert_eq!(names(&Author::all().await?), ["Taylor"]);

        let locked = post(&taylor, "Locked").await?;
        let id = locked.id;
        db::table("posts")
            .filter(col("id").eq(id))
            .update(db::values! { locked: true })
            .await?;
        locked.delete().await?;
        let mut locked = Post::query().only_trashed().find_or_fail(id).await?;
        let error = locked.restore().await.unwrap_err();
        assert_eq!(error.status(), 409, "the `restoring` hook stops the restore");
        assert!(locked.trashed());
        assert_eq!(Post::query().only_trashed().count().await?, 1);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn force_delete_removes_the_row() -> laravel::Result<()> {
    let app = app();
    let recorded = app.resolve::<Recorded>().await;

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        taylor.delete().await?;
        let taylor = Author::query().with_trashed().find_or_fail(1).await?;
        recorded.take();

        taylor.force_delete().await?;
        let events = recorded.take();
        assert_eq!(events.len(), 1);
        assert!(events[0].starts_with("deleted Taylor trashed=true"), "{events:?}");
        assert_eq!(Author::query().with_trashed().count().await?, 0);
        assert_eq!(db::table("authors").count().await?, 0);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn query_writes_soft_delete_restore_and_force_delete() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        for name in ["Taylor", "Abigail", "James", "Jess"] {
            author(name).await?;
        }

        let deleted = Author::query()
            .filter(Author::name.is_in(["Taylor", "Abigail"]))
            .delete()
            .await?;
        assert_eq!(deleted, 2);
        assert_eq!(names(&Author::all().await?), ["James", "Jess"]);
        assert_eq!(
            Author::query().delete().await?,
            2,
            "a second delete leaves out the rows it already trashed"
        );
        assert_eq!(Author::query().with_trashed().count().await?, 4);

        let restored = Author::query().filter(Author::name.eq("Taylor")).restore().await?;
        assert_eq!(restored, 1, "`restore` includes soft-deleted rows");
        assert_eq!(names(&Author::all().await?), ["Taylor"]);

        let removed = Author::query()
            .filter(Author::name.is_in(["Taylor", "Abigail"]))
            .force_delete()
            .await?;
        assert_eq!(
            removed, 2,
            "like Eloquent, `force_delete` also removes soft-deleted rows"
        );
        assert_eq!(names(&Author::query().with_trashed().get().await?), ["James", "Jess"]);
        assert_eq!(Author::query().force_delete().await?, 2);
        assert_eq!(db::table("authors").count().await?, 0);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn relations_leave_out_soft_deleted_rows() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        let abigail = author("Abigail").await?;
        post(&taylor, "Kept").await?;
        post(&taylor, "Trashed").await?.delete().await?;
        post(&abigail, "Orphaned").await?.delete().await?;

        let titles: Vec<String> = taylor.posts().get().await?.into_iter().map(|post| post.title).collect();
        assert_eq!(titles, ["Kept"]);
        assert_eq!(taylor.posts().with_trashed().count().await?, 2);

        let authors = Author::query()
            .with(Author::posts)
            .with_count(Author::posts)
            .get()
            .await?;
        assert_eq!(authors[0].posts.len(), 1);
        assert_eq!(authors[1].posts.len(), 0);

        let with_posts = Author::query().has(Author::posts).get().await?;
        assert_eq!(names(&with_posts), ["Taylor"]);

        let constrained = Author::query()
            .with_count(Author::posts.query(|posts| posts.with_trashed()))
            .get()
            .await?;
        assert_eq!(constrained[0].posts.count(), 2);
        assert_eq!(constrained[1].posts.count(), 1);

        abigail.delete().await?;
        let posts = Post::query().with(Post::author).get().await?;
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].author.name, "Taylor");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_scope_names_its_table_in_joins() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        post(&taylor, "Kept").await?;
        post(&taylor, "Trashed").await?.delete().await?;

        let posts = Post::query()
            .join("authors", Author::id.eq(Post::author_id))
            .filter(Author::name.eq("Taylor"))
            .get()
            .await?;
        assert_eq!(posts.len(), 1, "both tables have a `deleted_at` column");
        assert_eq!(posts[0].title, "Kept");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn saving_and_refreshing_a_trashed_model_reach_its_row() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = author("Taylor").await?;
        taylor.delete().await?;
        let mut taylor = Author::query().with_trashed().find_or_fail(1).await?;

        laravel::model::update!(taylor { name: "Otwell" }).await?;
        taylor.refresh().await?;
        assert_eq!(taylor.name, "Otwell");
        assert!(taylor.trashed());
        assert!(taylor.fresh().await?.is_some());

        Ok(())
    })
    .await
}

#[tokio::test]
async fn trashed_rows_can_be_pruned_by_age() -> laravel::Result<()> {
    use laravel::time::{Dates, ToSpan};

    let app = app();
    app.travel_to(at("2026-10-01T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        author("Old").await?.delete().await?;
        app.travel_to(at("2026-11-25T09:00:00Z"));
        author("Recent").await?.delete().await?;
        author("Active").await?;
        app.travel_to(at("2026-12-01T09:00:00Z"));

        let pruned = Author::query()
            .only_trashed()
            .filter(Author::deleted_at.lt(laravel::now().minus(30.days()).timestamp()))
            .force_delete()
            .await?;
        assert_eq!(pruned, 1);
        assert_eq!(
            names(&Author::query().with_trashed().get().await?),
            ["Recent", "Active"]
        );

        Ok(())
    })
    .await
}

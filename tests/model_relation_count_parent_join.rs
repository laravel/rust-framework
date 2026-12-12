use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{HasMany, Relation, model};
use laravel::testing::prelude::*;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub posts: HasMany<Post>,
}

#[model]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub editor_id: Option<i64>,
    pub title: String,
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

/// Taylor has posts One and Two, Abigail none, and Abigail edits post One. Post One has comments a, b, and c, post Two has d.
async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("user_id");
            table.big_integer("editor_id").nullable();
            table.string("title");
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.big_integer("post_id");
            table.string("body");
        })
        .await?;
    db::table("users")
        .insert([db::values! { name: "Taylor" }, db::values! { name: "Abigail" }])
        .await?;
    db::table("posts")
        .insert([
            db::values! { user_id: 1, editor_id: 2, title: "One" },
            db::values! { user_id: 1, editor_id: None::<i64>, title: "Two" },
        ])
        .await?;
    db::table("comments")
        .insert([
            db::values! { post_id: 1, body: "a" },
            db::values! { post_id: 1, body: "b" },
            db::values! { post_id: 1, body: "c" },
            db::values! { post_id: 2, body: "d" },
        ])
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_relations_count_using_a_query_that_joins_the_parent_table_counts_each_parents_rows() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let authored = Post::query().join("users as authors", db::col("posts.user_id").eq(db::col("authors.id")));

            let users = User::query()
                .filter(User::posts.count_using(authored).ge(1))
                .pluck(User::name)
                .await?;
            assert_eq!(users, ["Taylor"], "Abigail has no posts");

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_relations_count_using_a_query_that_joins_the_parent_table_keeps_its_raw_references() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let edited_by_abigail = Post::query()
                .join("users as editors", db::col("editors.id").eq(db::col("posts.editor_id")))
                .filter(db::raw!("editors.name = 'Abigail'"));

            let users = User::query()
                .filter(User::posts.count_using(edited_by_abigail).eq(1))
                .pluck(User::name)
                .await?;
            assert_eq!(users, ["Taylor"], "Abigail edits Taylor's post One");

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_relations_count_using_a_query_that_joins_the_parent_table_keeps_its_nested_queries() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let abigail = db::table("users").filter(db::col("users.name").eq("Abigail"));
            let authored = Post::query()
                .join("users as authors", db::col("posts.user_id").eq(db::col("authors.id")))
                .filter(db::exists(abigail));

            let users = User::query()
                .filter(User::posts.count_using(authored).eq(2))
                .pluck(User::name)
                .await?;
            assert_eq!(
                users,
                ["Taylor"],
                "a user named Abigail exists, so both of Taylor's posts count"
            );

            Ok(())
        })
        .await
}

#[test]
#[should_panic(expected = "`count_using`'s query joins a table or subquery named `users`, the parent's table")]
fn a_relations_count_using_a_query_that_joins_the_parent_table_without_an_alias_panics() {
    let _ = User::posts.count_using(Post::query().join("users", Post::user_id.eq(User::id)));
}

#[test]
#[should_panic(expected = "`count_using`'s query joins a table or subquery named `users`, the parent's table")]
fn a_relations_count_using_a_query_that_joins_the_parent_table_by_its_schema_panics() {
    let _ = User::posts
        .count_using(Post::query().join("main.users", db::col("posts.user_id").eq(db::col("main.users.id"))));
}

#[test]
#[should_panic(expected = "`count_using`'s query joins a table or subquery named `users`, the parent's table")]
fn a_relations_count_using_a_query_that_joins_another_table_under_the_parents_name_panics() {
    let _ = User::posts.count_using(Post::query().join("posts as users", db::col("posts.id").eq(db::col("users.id"))));
}

#[test]
#[should_panic(expected = "`count_using`'s query joins a table or subquery named `users`, the parent's table")]
fn a_relations_count_using_a_query_that_joins_a_subquery_under_the_parents_name_panics() {
    let _ = User::posts.count_using(Post::query().join(
        db::sub(User::query(), "users"),
        db::col("posts.user_id").eq(db::col("users.id")),
    ));
}

#[test]
#[should_panic(expected = "`count_using`'s query joins a table or subquery named `users`, the parent's table")]
fn a_relations_count_using_a_query_that_joins_the_parent_table_under_another_case_panics() {
    let _ =
        User::posts.count_using(Post::query().join("users as USERS", db::col("posts.user_id").eq(db::col("USERS.id"))));
}

#[model(table = "main.users")]
pub struct MainUser {
    pub id: i64,
    pub name: String,
    #[has_many(foreign_key = "user_id")]
    pub posts: HasMany<Post>,
}

#[tokio::test]
async fn a_relations_count_using_a_query_that_joins_the_parents_table_in_another_schema_counts_each_parents_rows()
-> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let connection = db::default_connection()?;
            for sql in [
                "ATTACH DATABASE ':memory:' AS archive",
                "CREATE TABLE archive.users (id INTEGER PRIMARY KEY, name TEXT)",
                "INSERT INTO archive.users (id, name) VALUES (1, 'Old Taylor')",
            ] {
                connection.query(db::AssertSqlSafe(sql)).statement().await?;
            }
            let archived = Post::query().join(
                "archive.users",
                db::col("posts.user_id").eq(db::col("archive.users.id")),
            );

            let users = MainUser::query()
                .filter(MainUser::posts.count_using(archived).eq(2))
                .pluck(MainUser::name)
                .await?;
            assert_eq!(users, ["Taylor"], "both of Taylor's posts have an archived author");

            Ok(())
        })
        .await
}

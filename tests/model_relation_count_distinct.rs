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
pub struct Category {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    #[has_many(foreign_key = "parent_id")]
    pub children: HasMany<Category>,
}

#[model]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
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

/// Taylor has posts One and Two, Abigail none. Post One has comments a, b, and c, post Two has d.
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
            db::values! { user_id: 1, title: "One" },
            db::values! { user_id: 1, title: "Two" },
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
async fn a_relations_count_using_a_distinct_query_counts_each_related_row_once() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let commented = || {
                Post::query()
                    .join("comments", db::col("comments.post_id").eq(db::col("posts.id")))
                    .distinct()
            };
            let taylors = commented().filter(Post::user_id.eq(1)).count().await?;
            assert_eq!(taylors, 2, "a distinct query counts Taylor's posts One and Two once");

            let users = User::query()
                .filter(User::posts.count_using(commented()).eq(2))
                .pluck(User::name)
                .await?;
            assert_eq!(
                users,
                ["Taylor"],
                "the relation's count agrees with the query's own count"
            );

            Ok(())
        })
        .await
}

/// Root has children A and B, A has child C. A has three tags, B one, C none.
async fn seed_categories() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("categories", |table| {
            table.id();
            table.big_integer("parent_id").nullable();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("tags", |table| {
            table.id();
            table.big_integer("category_id");
        })
        .await?;
    db::table("categories")
        .insert([
            db::values! { parent_id: None::<i64>, name: "Root" },
            db::values! { parent_id: 1, name: "A" },
            db::values! { parent_id: 1, name: "B" },
            db::values! { parent_id: 2, name: "C" },
        ])
        .await?;
    db::table("tags")
        .insert([
            db::values! { category_id: 2 },
            db::values! { category_id: 2 },
            db::values! { category_id: 2 },
            db::values! { category_id: 3 },
        ])
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_self_relations_count_using_a_distinct_query_counts_each_child_once() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed_categories().await?;
            let tagged = || {
                Category::query()
                    .join("tags", db::col("tags.category_id").eq(db::col("categories.id")))
                    .distinct()
            };

            let parents = Category::query()
                .filter(Category::children.count_using(tagged()).eq(2))
                .pluck(Category::name)
                .await?;
            assert_eq!(
                parents,
                ["Root"],
                "Root's tagged children A and B count once each, not once per tag or once for the parent row"
            );

            let ordered = Category::query()
                .order_by(Category::children.count_using(tagged()).desc())
                .order_by(Category::id.asc())
                .pluck(Category::name)
                .await?;
            assert_eq!(ordered.first().map(String::as_str), Some("Root"));

            Ok(())
        })
        .await
}

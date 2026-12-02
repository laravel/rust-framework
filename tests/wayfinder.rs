//! The TypeScript that the framework's macros describe for `wayfinder:generate`.

use laravel::wayfinder::{TypeScript, Types};

mod models {
    use laravel::model::{BelongsTo, HasMany, model};
    use laravel::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum)]
    #[serde(rename_all = "snake_case")]
    pub enum PostStatus {
        Draft,
        InReview,
        #[serde(rename = "live")]
        Published,
    }

    #[model]
    #[serde(rename_all = "camelCase")]
    pub struct User {
        pub id: i64,
        pub name: String,
        pub email_verified_at: Option<laravel::time::Timestamp>,
        #[serde(skip)]
        pub remember_token: Option<String>,
        #[has_many]
        pub posts: HasMany<Post>,
    }

    /// A blog post.
    #[model(route_key = "slug")]
    pub struct Post {
        pub id: i64,
        pub user_id: i64,
        pub slug: String,
        /// The post's headline.
        pub title: String,
        pub body: Option<String>,
        pub status: PostStatus,
        #[belongs_to]
        pub user: BelongsTo<User>,
    }
}

mod http {
    use laravel::validation::Sometimes;
    use laravel::wayfinder::TypeScript;
    use serde::Serialize;

    use super::models::PostStatus;

    #[laravel::input]
    #[validate(authenticated)]
    pub struct NewPost {
        #[validate(required)]
        pub title: String,
        pub body: Option<String>,
        pub status: Sometimes<PostStatus>,
        pub tags: Vec<String>,
    }

    #[laravel::query]
    pub struct PostFilters {
        #[default = 1]
        pub page: u32,
        pub status: Option<PostStatus>,
    }

    #[allow(dead_code)]
    #[derive(Serialize, TypeScript)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum Notice {
        Plain { text: String },
        Linked { text: String, href: String },
        Cleared,
    }

    #[derive(Serialize, TypeScript)]
    pub struct Stats {
        pub counts: std::collections::BTreeMap<String, u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub notice: Option<Notice>,
        #[serde(flatten)]
        pub totals: Totals,
    }

    #[derive(Serialize, TypeScript)]
    pub struct Totals {
        pub views: u64,
    }
}

fn declaration<'a>(types: &'a Types, path: &str) -> &'a str {
    &types
        .declarations()
        .iter()
        .find(|declaration| declaration.path == path)
        .unwrap_or_else(|| panic!("no declaration at {path}: {:#?}", types.declarations()))
        .body
}

#[test]
fn models_declare_their_serialized_columns_and_loaded_relations() {
    let mut types = Types::default();
    assert_eq!(models::Post::typescript(&mut types), "wayfinder.models.Post");

    assert_eq!(
        declaration(&types, "wayfinder::models::Post"),
        r#"{
    id: number;
    user_id: number;
    slug: string;
    /**
     * The post's headline.
     */
    title: string;
    body: string | null;
    status: wayfinder.models.PostStatus;
    user?: wayfinder.models.User;
}"#
    );
    assert_eq!(
        declaration(&types, "wayfinder::models::User"),
        "{\n    id: number;\n    name: string;\n    emailVerifiedAt: string | null;\n    posts?: wayfinder.models.Post[];\n}"
    );
}

#[test]
fn enums_declare_their_serde_names_and_constants() {
    let mut types = Types::default();
    models::PostStatus::typescript(&mut types);

    let status = &types.declarations()[0];
    assert_eq!(status.body, r#""draft" | "in_review" | "live""#);
    assert_eq!(
        status.constants.as_deref(),
        Some(
            &[
                ("Draft".to_owned(), r#""draft""#.to_owned()),
                ("InReview".to_owned(), r#""in_review""#.to_owned()),
                ("Published".to_owned(), r#""live""#.to_owned()),
            ][..]
        )
    );
}

#[test]
fn inputs_and_queries_make_fields_that_may_be_left_out_optional() {
    let mut types = Types::default();
    http::NewPost::typescript(&mut types);
    http::PostFilters::typescript(&mut types);

    assert_eq!(
        declaration(&types, "wayfinder::http::NewPost"),
        "{\n    title: string;\n    body?: string | null;\n    status?: wayfinder.models.PostStatus;\n    tags: string[];\n}"
    );
    assert_eq!(
        declaration(&types, "wayfinder::http::PostFilters"),
        "{\n    page?: number;\n    status?: wayfinder.models.PostStatus | null;\n}"
    );
}

#[test]
fn derived_types_follow_tagging_skipping_and_flattening() {
    let mut types = Types::default();
    http::Stats::typescript(&mut types);

    assert_eq!(
        declaration(&types, "wayfinder::http::Stats"),
        "{\n    counts: Record<string, number>;\n    notice?: wayfinder.http.Notice | null;\n    views: number;\n}"
    );
    assert_eq!(
        declaration(&types, "wayfinder::http::Notice"),
        "{\n    type: \"plain\";\n    text: string;\n} | {\n    type: \"linked\";\n    text: string;\n    href: string;\n} | { type: \"cleared\" }"
    );
}

#[test]
fn every_described_type_is_listed_for_generation() {
    let mut types = Types::default();
    types.declare_all();
    let rendered = types.render();

    for name in [
        "Post",
        "User",
        "PostStatus",
        "NewPost",
        "PostFilters",
        "Stats",
        "Notice",
        "Totals",
    ] {
        assert!(
            rendered.contains(&format!("export type {name} = ")),
            "{name}:\n{rendered}"
        );
    }
    assert!(rendered.contains("export namespace wayfinder {"), "{rendered}");
}

mod handlers {
    pub mod posts {
        use laravel::prelude::*;
        use laravel::routing::Params;
        use laravel::wayfinder::TypeScript;
        use serde::Deserialize;

        use crate::http::{NewPost, PostFilters};
        use crate::models::Post;

        pub async fn index(Query(_filters): Query<PostFilters>) -> &'static str {
            ""
        }

        pub async fn show(_post: Post) -> &'static str {
            ""
        }

        pub async fn store(Valid(_input): Valid<NewPost>) -> &'static str {
            ""
        }

        pub async fn update(_post: Post, Valid(_input): Valid<NewPost>) -> &'static str {
            ""
        }

        #[allow(dead_code)]
        #[derive(Deserialize, TypeScript)]
        pub struct ArchiveParams {
            pub year: Option<u16>,
            pub month: Option<u8>,
        }

        pub async fn archive(Params(_params): Params<ArchiveParams>) -> &'static str {
            ""
        }

        pub async fn feed() -> &'static str {
            ""
        }

        pub async fn delete() -> &'static str {
            ""
        }
    }
}

fn generated_app() -> laravel::Application {
    use handlers::posts;

    laravel::Application::configure()
        .replace_env(laravel::config::Env::from_iter([("APP_ENV", "production")]))
        // A build machine has no database, so generating mustn't boot the application...
        .booted(async |_| -> laravel::Result<()> { Err(laravel::Error::msg("the database is unreachable")) })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/posts", posts::index);
                route.post("/posts", posts::store);
                route.get("/posts/{post}", posts::show);
                route.put("/posts/{post:id}", posts::update);
                route.get("/archive/{year?}/{month?}", posts::archive);
                route.get("/feed", posts::feed);
                route.get("/feed.xml", posts::feed);
                route.delete("/everything", posts::delete);
                route.get("/closure", async || "");
            });
        })
        .create()
}

#[tokio::test]
async fn generate_writes_route_functions_types_and_enum_constants() {
    use laravel::testing::MakesConsoleRequests;

    let directory = tempfile::tempdir().unwrap();
    let app = generated_app();
    app.command(&format!("wayfinder:generate --path={}", directory.path().display()))
        .await
        .assert_successful();

    let read = |path: &str| std::fs::read_to_string(directory.path().join(path)).unwrap();
    let posts = read("wayfinder/handlers/posts.ts");

    // A model parameter takes the model or its route key, or the field that the URI names...
    assert!(
        posts.contains(r#"args: { post: string | { slug: string } }"#),
        "{posts}"
    );
    assert!(posts.contains(r#"args: { post: number | { id: number } }"#), "{posts}");
    assert!(
        posts.contains(r#"__wayfinder.routeArgs(args, ["post"], { post: "slug" })"#),
        "{posts}"
    );
    // The query string has the handler's query type...
    assert!(
        posts.contains("RouteQueryOptions<wayfinder.handlers.posts.index.Query>"),
        "{posts}"
    );
    // Optional parameters keep their types and come last...
    assert!(posts.contains("args?: { year?: number; month?: number }"), "{posts}");
    // A handler of several routes is a dictionary by URI, and a reserved name gains `Method`...
    assert!(
        posts.contains("export const feed = {\n    \"/feed\": feed$0,\n    \"/feed.xml\": feed$1,\n};"),
        "{posts}"
    );
    assert!(posts.contains("export const deleteMethod = "), "{posts}");
    assert!(posts.contains("formSafeOptions(\"delete\", options)"), "{posts}");
    assert!(!posts.contains("closure"), "{posts}");

    let types = read("types.d.ts");
    assert!(
        types.contains("export type Request = wayfinder.http.NewPost;"),
        "{types}"
    );
    assert!(
        types.contains("export type Query = wayfinder.http.PostFilters;"),
        "{types}"
    );

    let status = read("wayfinder/models/PostStatus.ts");
    assert!(
        status.contains("export const PostStatus = { Draft, InReview, Published } as const;"),
        "{status}"
    );
    assert!(read("index.ts").contains("export const routeArgs"));

    let command = format!("wayfinder:generate --path={}", directory.path().display());
    let check = format!("{command} --check");
    app.command(&check)
        .await
        .assert_successful()
        .assert_error_output_contains("up to date");

    // An unchanged file isn't rewritten, so a bundler watching it doesn't reload...
    let modified = |path: &str| {
        std::fs::metadata(directory.path().join(path))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = modified("types.d.ts");
    std::thread::sleep(std::time::Duration::from_millis(20));
    app.command(&command).await.assert_successful();
    assert_eq!(modified("types.d.ts"), before);

    // `--check` fails for a changed or stale file without writing, and a run replaces only the
    // files that a run wrote...
    let header = "// Generated by `wayfinder:generate`. Run the command again instead of editing it.\n";
    std::fs::write(directory.path().join("types.d.ts"), header).unwrap();
    std::fs::write(directory.path().join("wayfinder/stale.ts"), header).unwrap();
    std::fs::write(directory.path().join("mine.ts"), "export {};").unwrap();
    app.command(&check)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("types.d.ts` is out of date")
        .assert_error_output_contains("stale.ts` is no longer generated");
    assert_eq!(read("types.d.ts"), header);

    app.command(&command).await.assert_successful();
    assert_eq!(read("types.d.ts"), types);
    assert!(!directory.path().join("wayfinder/stale.ts").exists());
    assert_eq!(read("mine.ts"), "export {};");

    // A file the command didn't write is never replaced...
    std::fs::write(directory.path().join("index.ts"), "export {};").unwrap();
    app.command(&command)
        .await
        .assert_failed()
        .assert_error_output_contains("didn't write it");
    assert_eq!(read("index.ts"), "export {};");
}

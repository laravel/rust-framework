//! The TypeScript that the framework's macros describe for `wayfinder:generate`.

use laravel::wayfinder::Types;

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
        #[wayfinder(ignore)]
        Purged,
    }

    #[model]
    #[serde(rename_all = "camelCase")]
    pub struct User {
        pub id: i64,
        pub name: String,
        pub email_verified_at: Option<laravel::time::Timestamp>,
        #[serde(skip)]
        pub remember_token: Option<String>,
        #[wayfinder(ignore)]
        pub is_admin: bool,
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
    use laravel::wayfinder::Wayfinder;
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
        /// A field that only bots fill in.
        #[wayfinder(ignore)]
        pub website: Option<String>,
    }

    #[laravel::query]
    pub struct PostFilters {
        #[default = 1]
        pub page: u32,
        pub status: Option<PostStatus>,
    }

    #[allow(dead_code)]
    #[derive(Serialize, Wayfinder)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum Notice {
        Plain { text: String },
        Linked { text: String, href: String },
        Cleared,
    }

    #[derive(Serialize, Wayfinder)]
    pub struct Stats {
        pub counts: std::collections::BTreeMap<String, u64>,
        #[wayfinder(ignore)]
        pub cache_key: String,
        pub debug: Debug,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub notice: Option<Notice>,
        #[serde(flatten)]
        pub totals: Totals,
    }

    /// A type the frontend never reads, which other types refer to as `unknown`.
    #[derive(Serialize, Wayfinder)]
    #[wayfinder(ignore)]
    pub struct Debug {
        pub queries: Vec<String>,
    }

    #[derive(Serialize, Wayfinder)]
    pub struct Totals {
        pub views: u64,
    }

    /// What every Inertia page receives from the middleware's `share`.
    #[derive(Serialize, Wayfinder)]
    #[serde(rename_all = "camelCase")]
    #[wayfinder(shared)]
    pub struct SharedProps {
        pub app_name: String,
        pub status: Option<String>,
    }

    /// A post as a list shows it, which shares its Rust name with the model.
    #[derive(Serialize, Wayfinder)]
    #[wayfinder(rename = "PostSummary")]
    pub struct Post {
        pub title: String,
    }
}

/// The file of the top-level module `path`, such as `models`, as `wayfinder:generate` writes it.
fn module(path: &str) -> String {
    let mut types = Types::default();
    types.declare_all();
    let modules = types.modules().unwrap();
    modules
        .get(path)
        .unwrap_or_else(|| panic!("no module `{path}`: {:?}", modules.keys().collect::<Vec<_>>()))
        .render(path)
}

#[test]
fn models_declare_their_serialized_columns_and_loaded_relations() {
    let models = module("models");

    assert!(
        models.contains(
            r#"/**
 * A blog post.
 */
export type Post = {
    id: number;
    user_id: number;
    slug: string;
    /**
     * The post's headline.
     */
    title: string;
    body: string | null;
    status: PostStatus;
    user?: User;
};"#
        ),
        "{models}"
    );
    assert!(
        models.contains(
            "export type User = {\n    id: number;\n    name: string;\n    emailVerifiedAt: string | null;\n    posts?: Post[];\n};"
        ),
        "{models}"
    );
    // Types of the same module need no imports...
    assert!(!models.contains("import"), "{models}");
}

#[test]
fn enums_are_a_constant_and_a_type_of_the_same_name() {
    let models = module("models");

    assert!(
        models.contains(
            "export const PostStatus = {\n    Draft: \"draft\",\n    InReview: \"in_review\",\n    Published: \"live\",\n} as const;\n\nexport type PostStatus = (typeof PostStatus)[keyof typeof PostStatus];"
        ),
        "{models}"
    );
}

#[test]
fn inputs_and_queries_make_fields_that_may_be_left_out_optional() {
    let http = module("http");

    assert!(
        http.starts_with("import type { PostStatus } from \"./models\";\n"),
        "{http}"
    );
    assert!(
        http.contains(
            "export type NewPost = {\n    title: string;\n    body?: string | null;\n    status?: PostStatus;\n    tags: string[];\n};"
        ),
        "{http}"
    );
    assert!(
        http.contains("export type PostFilters = {\n    page?: number;\n    status?: PostStatus | null;\n};"),
        "{http}"
    );
}

#[test]
fn derived_types_follow_tagging_skipping_flattening_and_renames() {
    let http = module("http");

    assert!(
        http.contains(
            "export type Stats = {\n    counts: Record<string, number>;\n    debug: unknown;\n    notice?: Notice | null;\n    views: number;\n};"
        ),
        "{http}"
    );
    assert!(
        http.contains(
            "export type Notice = {\n    type: \"plain\";\n    text: string;\n} | {\n    type: \"linked\";\n    text: string;\n    href: string;\n} | { type: \"cleared\" };"
        ),
        "{http}"
    );
    assert!(!http.contains("Debug"), "{http}");
    // `#[wayfinder(rename)]` lets two types that share a Rust name live side by side...
    assert!(
        http.contains("export type PostSummary = {\n    title: string;\n};"),
        "{http}"
    );
    assert!(!http.contains("export type Post ="), "{http}");
}

mod handlers {
    pub mod posts {
        use laravel::prelude::*;
        use laravel::routing::Params;
        use laravel::wayfinder::Wayfinder;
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
        #[derive(Deserialize, Wayfinder)]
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

        #[laravel::wayfinder(ignore)]
        pub async fn webhook() -> &'static str {
            ""
        }
    }
}

mod events {
    use laravel::event::Event;

    use crate::models::PostStatus;

    /// A post went live.
    #[allow(dead_code)]
    #[derive(Event)]
    #[event(broadcast(private = "posts.{post_id}"))]
    pub struct PostPublished {
        pub post_id: i64,
        /// The post's headline.
        #[event(rename = "headline")]
        pub title: String,
        pub status: PostStatus,
        #[event(skip)]
        pub editor: String,
        pub(crate) note: String,
    }

    #[allow(dead_code)]
    #[derive(Event)]
    #[event(broadcast(name = "post.archived", public = "posts"))]
    pub struct PostArchived {
        pub post_id: i64,
    }

    /// An event that builds its own payload, which can't be typed.
    #[allow(dead_code)]
    #[derive(Event)]
    #[event(broadcast)]
    pub struct PostEdited {
        pub post_id: i64,
    }

    impl laravel::broadcast::Broadcast for PostEdited {
        fn broadcast_on(&self) -> laravel::Result<Vec<laravel::broadcast::Channel>> {
            Ok(vec![laravel::broadcast::Channel::public("posts")?])
        }
    }
}

mod channels {
    use laravel::broadcast::{Channels, Member};
    use laravel::routing::Params;

    use crate::models::Post;

    pub fn routes(channel: &mut Channels) {
        channel.private("posts.{post}", post);
        channel.presence("teams.{team}.chat", chat);
        channel.private("announcements", announcements);
        channel.private("drafts.{post}", async || true);
    }

    async fn post(_post: Post) -> bool {
        true
    }

    async fn chat(Params(_team): Params<i64>) -> Option<Member> {
        None
    }

    async fn announcements() -> bool {
        true
    }
}

fn generated_app(base_path: &std::path::Path) -> laravel::Application {
    use handlers::posts;

    laravel::Application::configure()
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_BASE_PATH", base_path.to_str().unwrap()),
        ]))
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
                route.post("/webhook", posts::webhook);
                route.get("/closure", async || "");
            });
            routing.channels(channels::routes);
        })
        .create()
}

#[tokio::test]
async fn generate_writes_route_functions_types_and_enum_constants() {
    use laravel::testing::MakesConsoleRequests;

    let directory = tempfile::tempdir().unwrap();
    // `VITE_` variables come from `.env.example` and `.env`, so a machine without a `.env` still
    // has the ones `.env.example` lists...
    let base = tempfile::tempdir().unwrap();
    std::fs::write(
        base.path().join(".env.example"),
        "APP_NAME=Laravel\nVITE_APP_NAME=\"${APP_NAME}\"\n",
    )
    .unwrap();
    std::fs::write(
        base.path().join(".env"),
        "VITE_API_URL=https://api.test\nDB_PASSWORD=secret\n",
    )
    .unwrap();
    let app = generated_app(base.path());
    app.command(&format!("wayfinder:generate --path={}", directory.path().display()))
        .await
        .assert_successful();

    let read = |path: &str| std::fs::read_to_string(directory.path().join(path)).unwrap();
    let posts = read("handlers/posts.ts");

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
    assert!(posts.contains("RouteQueryOptions<PostFilters>"), "{posts}");
    // Input keeps its own name, and is imported from its module only where a route function
    // refers to it, as the query string's type...
    assert!(
        !posts.contains("StoreRequest") && !posts.contains("IndexQuery"),
        "{posts}"
    );
    assert!(
        posts.contains("import type { PostFilters } from \"../http\";"),
        "{posts}"
    );
    assert!(posts.contains("import * as __wayfinder from \"../index\";"), "{posts}");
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
    assert!(!posts.contains("webhook"), "{posts}");
    // The handler module's own types are next to its route functions...
    assert!(
        posts.contains("export type ArchiveParams = {\n    year: number | null;\n    month: number | null;\n};"),
        "{posts}"
    );
    assert!(!directory.path().join("handlers.ts").exists());
    // Only the application's handlers have route functions, not the framework's...
    assert!(!directory.path().join("workflow").exists());

    let models = read("models.ts");
    assert!(models.contains("export const PostStatus = {"), "{models}");
    assert!(!directory.path().join("types.d.ts").exists());
    assert!(read("index.ts").contains("export const routeArgs"));
    assert!(
        read("vite-env.d.ts").ends_with(
            "/// <reference types=\"vite/client\" />\n\ninterface ImportMetaEnv {\n    readonly VITE_API_URL: string;\n    readonly VITE_APP_NAME: string;\n}\n\ninterface ImportMeta {\n    readonly env: ImportMetaEnv;\n}\n"
        ),
        "{}",
        read("vite-env.d.ts")
    );

    // A channel's function is named after its handler, and takes the model or its route key...
    let channels = read("channels.ts");
    assert!(
        channels.contains(
            "/**\n * @see wayfinder::channels::post\n * @channel private posts.{post}\n */\nexport const post = (args: { post: string | { slug: string } } | [string | { slug: string }] | string | { slug: string }): `posts.${string}` => {\n    const parsed = __wayfinder.routeArgs(args, [\"post\"], { post: \"slug\" });\n\n    return `posts.${__wayfinder.channelSegment(parsed[\"post\"], \"post\")}`;\n};"
        ),
        "{channels}"
    );
    assert!(channels.contains("@channel presence teams.{team}.chat"), "{channels}");
    assert!(
        channels.contains("export const announcements = (): \"announcements\" => \"announcements\";"),
        "{channels}"
    );
    assert!(!channels.contains("drafts"), "{channels}");
    // Each event's payload is its `pub` fields, by the name Echo listens for...
    let events = read("events.ts");
    assert!(
        events.contains(
            "/**\n * A post went live.\n */\nexport type PostPublished = {\n    post_id: number;\n    /**\n     * The post's headline.\n     */\n    headline: string;\n    status: PostStatus;\n};"
        ),
        "{events}"
    );
    assert!(!events.contains("PostEdited"), "{events}");
    assert_eq!(
        read("echo.d.ts"),
        "// Generated by `wayfinder:generate`. Run the command again instead of editing it.\n\
         import type { PostArchived, PostPublished } from \"./events\";\n\n\
         declare global {\n    interface Events {\n        \".post.archived\": PostArchived;\n        \
         PostPublished: PostPublished;\n    }\n}\n"
    );

    // The struct marked shared types every page's props in `usePage()`...
    assert_eq!(
        read("inertia.d.ts"),
        "// Generated by `wayfinder:generate`. Run the command again instead of editing it.\n\
         import type { SharedProps } from \"./http\";\n\n\
         declare module \"@inertiajs/core\" {\n    export interface InertiaConfig {\n        \
         sharedPageProps: SharedProps;\n    }\n}\n"
    );
    assert!(read("http.ts").contains("export type SharedProps = {"));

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
    let before = modified("models.ts");
    std::thread::sleep(std::time::Duration::from_millis(20));
    app.command(&command).await.assert_successful();
    assert_eq!(modified("models.ts"), before);

    // `--check` fails for a changed or stale file without writing, and a run replaces only the
    // files that a run wrote...
    let header = "// Generated by `wayfinder:generate`. Run the command again instead of editing it.\n";
    std::fs::write(directory.path().join("models.ts"), header).unwrap();
    std::fs::write(directory.path().join("handlers/stale.ts"), header).unwrap();
    std::fs::write(directory.path().join("mine.ts"), "export {};").unwrap();
    app.command(&check)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("models.ts` is out of date")
        .assert_error_output_contains("stale.ts` is no longer generated");
    assert_eq!(read("models.ts"), header);

    app.command(&command).await.assert_successful();
    assert_eq!(read("models.ts"), models);
    assert!(!directory.path().join("handlers/stale.ts").exists());
    assert_eq!(read("mine.ts"), "export {};");

    // A file the command didn't write is never replaced...
    std::fs::write(directory.path().join("index.ts"), "export {};").unwrap();
    app.command(&command)
        .await
        .assert_failed()
        .assert_error_output_contains("didn't write it");
    assert_eq!(read("index.ts"), "export {};");
}

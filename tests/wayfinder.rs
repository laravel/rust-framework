//! The TypeScript that the framework's macros describe for `wayfinder:generate`.

use laravel::testing::MakesConsoleRequests;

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

    #[laravel::input]
    pub struct Handover {
        #[serde(rename = "contactEmail")]
        #[validate(required, email, confirmed)]
        pub email: String,
        #[validate(required.message("Choose a crew."))]
        pub crew: Option<String>,
        #[validate(required)]
        pub note: Sometimes<Option<String>>,
        #[validate(confirmed)]
        pub password: Option<laravel::hash::Password>,
        #[validate(required, confirmed)]
        pub code: Option<String>,
        pub code_confirmation: Option<String>,
    }

    #[derive(Serialize, Wayfinder)]
    pub struct Board {
        pub posts: laravel::pagination::Paginator<super::models::Post>,
        pub recent: laravel::pagination::SimplePaginator<Post>,
        pub feed: laravel::pagination::CursorPaginator<Post>,
    }

    #[expect(
        dead_code,
        reason = "the generated union includes variants the test never constructs"
    )]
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

#[test]
fn descriptions_preserve_wire_types_before_rendering_typescript() {
    use laravel::wayfinder::{Describe, Type, Types, Wayfinder};

    #[laravel::input]
    struct Price {
        cents: u64,
        discount: Option<f64>,
    }

    #[derive(serde::Serialize, Wayfinder)]
    struct Category {
        parent: Option<Box<Category>>,
    }

    let mut types = Types::default();
    let price = Price::describe(&mut types);
    let category = Category::describe(&mut types);
    let fields = types.fields(&price).unwrap();
    assert_eq!(fields[0].ty, Type::Integer);
    assert!(!fields[0].optional);
    assert_eq!(fields[1].ty, Type::Nullable(Box::new(Type::Number)));
    assert!(fields[1].optional);

    let parent = &types.fields(&category).unwrap()[0];
    assert!(!parent.optional);
    assert_eq!(parent.ty, Type::Nullable(Box::new(category.clone())));
    assert_eq!(types.declarations().count(), 2);
}

async fn module(path: &str) -> String {
    let base = tempfile::tempdir().unwrap();
    generated_app(base.path())
        .command("wayfinder:generate")
        .await
        .assert_successful();
    std::fs::read_to_string(base.path().join(format!("resources/js/wayfinder/{path}.ts"))).unwrap()
}

#[tokio::test]
async fn models_declare_their_serialized_columns_and_loaded_relations() {
    let models = module("models").await;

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
    assert!(!models.contains("import"), "{models}");
}

#[tokio::test]
async fn enums_are_a_constant_and_a_type_of_the_same_name() {
    let models = module("models").await;

    assert!(
        models.contains(
            "export const PostStatus = {\n    Draft: \"draft\",\n    InReview: \"in_review\",\n    Published: \"live\",\n} as const;\n\nexport type PostStatus = (typeof PostStatus)[keyof typeof PostStatus];"
        ),
        "{models}"
    );
}

#[tokio::test]
async fn inputs_and_queries_make_fields_that_may_be_left_out_optional() {
    let http = module("http").await;

    assert!(
        http.contains("import type { Post, PostStatus } from \"./models\";\n"),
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
    assert!(
        http.contains(
            r#"export type Handover = {
    contactEmail: string;
    contactEmail_confirmation: string;
    crew: string;
    note?: string;
    password?: string | null;
    password_confirmation?: string | null;
    code: string;
    code_confirmation: string;
};"#
        ),
        "{http}"
    );
}

#[tokio::test]
async fn pages_keep_their_item_types_and_nullable_metadata() {
    let http = module("http").await;

    assert!(http.contains("        data: Post[];"), "{http}");
    assert_eq!(http.matches("        data: PostSummary[];").count(), 2);
    assert_eq!(http.matches("        next_page_url: string | null;").count(), 3);
    assert!(http.contains("        total: number;"), "{http}");
    assert!(http.contains("            page?: number | null;"), "{http}");
    assert!(http.contains("        current_page_url: string;"), "{http}");
    assert!(http.contains("        next_cursor: string | null;"), "{http}");
}

#[tokio::test]
async fn derived_types_follow_tagging_skipping_flattening_and_renames() {
    let http = module("http").await;

    assert!(
        http.contains(
            "export type Stats = {\n    counts: Record<string, number>;\n    debug: unknown;\n    notice?: Notice | null;\n    views: number;\n};"
        ),
        "{http}"
    );
    assert!(
        http.contains(
            "export type Notice = {\n    type: \"plain\";\n    text: string;\n} | {\n    type: \"linked\";\n    text: string;\n    href: string;\n} | {\n    type: \"cleared\";\n};"
        ),
        "{http}"
    );
    assert!(!http.contains("Debug"), "{http}");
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

        #[laravel::query]
        pub struct Lookup {
            pub code: String,
        }

        pub async fn lookup(Query(filters): Query<Lookup>) -> String {
            filters.code
        }

        pub async fn search(Query(filters): Query<Lookup>) -> String {
            filters.code
        }

        pub async fn show(_post: Post) -> &'static str {
            ""
        }

        pub async fn store(Valid(_input): Valid<NewPost>) -> &'static str {
            ""
        }

        pub async fn update(_post: Post, _input: laravel::validation::ValidRequest<NewPost>) -> &'static str {
            ""
        }

        pub async fn revision(Params(id): Params<u64>) -> String {
            id.to_string()
        }

        #[derive(Deserialize, Wayfinder)]
        pub struct ArchiveParams {
            pub year: Option<u16>,
            pub month: Option<u8>,
        }

        pub async fn archive(Params(params): Params<ArchiveParams>) -> String {
            format!("{:?}/{:?}", params.year, params.month)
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
    #[expect(dead_code, reason = "only the public payload fields are read")]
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

    #[derive(Event)]
    #[event(broadcast(name = "post.archived", public = "posts"))]
    pub struct PostArchived {
        pub post_id: i64,
    }

    /// An event that builds its own payload, which can't be typed.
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
                route.get("/lookup", posts::lookup);
                route.get("/search/{scope?}", posts::search);
                route.post("/posts", posts::store);
                route.get("/posts/{post}", posts::show);
                route.put("/posts/{post:id}", posts::update);
                route.get("/revisions/{revision}", posts::revision);
                route.get("/archive/{year?}/{month?}", posts::archive);
                route.get("/feed", posts::feed);
                route.post("/feed", posts::feed);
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
async fn route_functions_use_the_parameter_query_and_input_types_from_the_handler() {
    let posts = module("handlers/posts").await;

    assert!(posts.contains("args: { post: string | { slug: string } }"));
    assert!(posts.contains("args: { post: number | { id: number } }"));
    assert!(posts.contains("args: { revision: number }"));
    assert!(posts.contains("args?: { year?: number; month?: number }"));
    assert!(posts.contains(r#"__wayfinder.routeArgs(args, ["post"], { post: "slug" })"#));

    assert!(posts.contains("options?: __wayfinder.RouteQueryOptions<PostFilters>"));
    assert!(posts.contains("(options: __wayfinder.RouteQueryOptions<Lookup>"));
    assert!(posts.contains(" | undefined, options: __wayfinder.RouteQueryOptions<Lookup>"));
    assert!(posts.contains(r#"RouteDefinition<"post", NewPost>"#));
    assert!(posts.contains(r#"RouteDefinition<"put", NewPost>"#));

    assert!(posts.contains(r#"import type { NewPost, PostFilters } from "../http";"#));
    assert!(posts.contains(r#"import * as __wayfinder from "../index";"#));
    assert!(posts.contains("export type ArchiveParams = {\n    year: number | null;\n    month: number | null;\n};"));
}

#[tokio::test]
async fn handlers_use_methods_only_to_distinguish_routes_with_the_same_uri() {
    let posts = module("handlers/posts").await;

    assert!(posts.contains("export const feed = {"));
    assert!(posts.contains(r#""get /feed":"#));
    assert!(posts.contains(r#""post /feed":"#));
    assert!(posts.contains(r#""/feed.xml":"#));
    assert!(posts.contains("export const deleteMethod = "));
    assert!(posts.contains(r#"queryParams(options, "delete")"#));
    assert!(!posts.contains("webhook"));
}

#[tokio::test]
async fn vite_exposes_only_public_variable_names_from_both_env_files() {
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

    generated_app(base.path())
        .command("wayfinder:generate --path=client")
        .await
        .assert_successful();

    let env = std::fs::read_to_string(base.path().join("client/vite-env.d.ts")).unwrap();
    assert!(env.contains("readonly VITE_API_URL: string;"), "{env}");
    assert!(env.contains("readonly VITE_APP_NAME: string;"), "{env}");
    assert!(!env.contains("DB_PASSWORD"), "{env}");
    assert!(!env.contains("https://api.test"), "{env}");
}

#[tokio::test]
async fn channel_functions_accept_model_keys_and_scalar_parameters() {
    let channels = module("channels").await;

    assert!(channels.contains("export const post = (args: { post: string | { slug: string } }"));
    assert!(channels.contains("| string | { slug: string }): `posts.${string}`"));
    assert!(channels.contains("args: { team: number } | [number] | number): `teams.${string}.chat`"));
    assert!(channels.contains(r#".chat`, "presence-")"#));
    assert!(channels.contains(r#"export const announcements = (): "announcements""#));
    assert!(!channels.contains("drafts"));
}

#[tokio::test]
async fn echo_maps_listener_names_to_public_event_payloads() {
    let events = module("events").await;

    assert!(
        events.contains(
            "/**\n * A post went live.\n */\nexport type PostPublished = {\n    post_id: number;\n    /**\n     * The post's headline.\n     */\n    headline: string;\n    status: PostStatus;\n};"
        ),
        "{events}"
    );
    assert!(!events.contains("PostEdited"), "{events}");

    let echo = module("echo.d").await;
    assert!(echo.contains(r#"import type { PostArchived, PostPublished } from "./events";"#));
    assert!(echo.contains("declare global {\n    interface Events {"));
    assert!(echo.contains(r#"".post.archived": PostArchived;"#));
    assert!(echo.contains("PostPublished: PostPublished;"));
}

#[tokio::test]
async fn inertia_types_shared_props_on_every_page() {
    let inertia = module("inertia.d").await;

    assert!(inertia.contains(r#"import type { SharedProps } from "./http";"#));
    assert!(inertia.contains(r#"declare module "@inertiajs/core""#));
    assert!(inertia.contains("interface InertiaConfig {\n        sharedPageProps: SharedProps;"));
}

#[tokio::test]
async fn check_reports_stale_files_and_only_generation_updates_them() {
    let base = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let app = generated_app(base.path());
    let command = format!("wayfinder:generate --path={}", directory.path().display());
    let check = format!("{command} --check");
    let read = |path: &str| std::fs::read_to_string(directory.path().join(path)).unwrap();
    app.command(&command).await.assert_successful();
    let models = read("models.ts");
    app.command(&check)
        .await
        .assert_successful()
        .assert_error_output_contains("up to date");

    let outdated = format!("{models}// local change\n");
    std::fs::write(directory.path().join("models.ts"), &outdated).unwrap();
    std::fs::write(directory.path().join("handlers/stale.ts"), &models).unwrap();
    std::fs::write(directory.path().join("mine.ts"), "export {};").unwrap();
    app.command(&check)
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("models.ts` is out of date")
        .assert_error_output_contains("stale.ts` is no longer generated");
    assert_eq!(read("models.ts"), outdated);
    assert_eq!(read("handlers/stale.ts"), models);

    app.command(&command).await.assert_successful();
    assert_eq!(read("models.ts"), models);
    assert!(!directory.path().join("handlers/stale.ts").exists());
    assert_eq!(read("mine.ts"), "export {};");
}

#[tokio::test]
async fn generation_leaves_unchanged_and_handwritten_files_alone() {
    let base = tempfile::tempdir().unwrap();
    let app = generated_app(base.path());
    let command = "wayfinder:generate --path=client";
    let index = base.path().join("client/index.ts");
    app.command(command).await.assert_successful();

    std::fs::File::options()
        .write(true)
        .open(&index)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    app.command(command).await.assert_successful();
    assert_eq!(index.metadata().unwrap().modified().unwrap(), std::time::UNIX_EPOCH);

    let utf16 = b"\xff\xfeA\0";
    std::fs::write(&index, utf16).unwrap();
    app.command(command)
        .await
        .assert_failed()
        .assert_error_output_contains("didn't write it");
    assert_eq!(std::fs::read(index).unwrap(), utf16);
}

use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Method;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

use crate::support;

use support::TempDir;

#[cfg(feature = "inertia")]
struct HandleInertiaRequests;

#[cfg(feature = "inertia")]
impl laravel::inertia::Middleware for HandleInertiaRequests {}

/// A base path without `resources` or `public`, so the views and public files can only come from
/// the binary.
fn root(name: &str) -> TempDir {
    TempDir::new(&format!("embedded-{name}"))
}

fn app(root: &Path) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", "false"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_views(|views, _| {
            views.embed(laravel::embed!("tests/fixtures/app/resources/views"));
        })
        .with_routing(|routing, _| {
            routing.public(laravel::embed!("tests/fixtures/app/public"));
            routing.web(|route: &mut Router| {
                route.get("/welcome", || async {
                    laravel::view("welcome", laravel::view::data! { name => "Taylor" })
                });
                #[cfg(feature = "inertia")]
                route.get("/", |inertia: laravel::inertia::Inertia| async move {
                    inertia.render("Home", laravel::inertia::props! {})
                });
            });
        })
        .with_middleware(|_middleware, _| {
            #[cfg(feature = "inertia")]
            _middleware.web(|web| {
                web.append(laravel::inertia::middleware(HandleInertiaRequests));
            });
        })
        .create()
}

#[cfg(feature = "minijinja")]
const SCRIPT: &str = r#"<script type="module" src="/build/assets/app-4ed993c7.js"></script>"#;

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn views_render_from_the_binary_with_tags_from_its_vite_manifest() {
    let root = root("views");

    app(&root)
        .get("/welcome")
        .await
        .assert_ok()
        .assert_see_html("<p>Hello, Taylor!</p>")
        .assert_see_html(SCRIPT);
    assert!(!root.join("resources").exists() && !root.join("public").exists());
}

#[cfg(all(feature = "inertia", feature = "minijinja"))]
#[tokio::test]
async fn the_root_view_renders_from_the_binary_and_versions_pages_by_its_manifest() {
    let root = root("root-view");
    let app = app(&root);

    let response = app.get("/").await;
    response
        .assert_ok()
        .assert_see_html(r#"<body data-root="embedded">"#)
        .assert_see_html(SCRIPT);

    // The asset version is the manifest's hash, so a page from an older build reloads...
    let html = response.text();
    let version = html
        .split(r#""version":""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next());
    assert!(version.is_some_and(|version| version.len() == 16), "{html}");
    app.get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", version.unwrap())
        .await
        .assert_ok();
    app.get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", "old")
        .await
        .assert_status(409);
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn mail_views_render_from_the_binary() {
    use laravel::mail::{self, Message};

    let root = root("mail");
    let app = app(&root);

    app.scope(async || {
        let message = Message::new().html(laravel::view("mail.welcome", laravel::view::data! { name => "Taylor" }));
        let email = mail::render(message).unwrap();

        assert!(email.html().unwrap().contains("<p>Welcome aboard, Taylor.</p>"));
    })
    .await;
}

#[tokio::test]
async fn built_assets_are_served_from_the_binary() {
    let app = app(&root("assets"));

    let response = app.get("/build/assets/app-4ed993c7.js").await;
    response
        .assert_ok()
        .assert_header("content-type", "text/javascript")
        .assert_see(r#"console.log("embedded");"#);
    let etag = response.header("etag").unwrap().to_owned();

    app.get("/build/assets/app-4ed993c7.js")
        .header("if-none-match", &etag)
        .await
        .assert_status(304)
        .assert_header("etag", &etag);

    let head = app.request(Method::HEAD, "/robots.txt").await;
    head.assert_ok().assert_header("content-length", "14");
    assert_eq!(head.text(), "");
}

#[tokio::test]
async fn public_directories_serve_their_index_and_keep_their_trailing_slash() {
    let app = app(&root("directories"));

    app.get("/docs?page=2")
        .await
        .assert_status(307)
        .assert_header("location", "/docs/?page=2");
    app.get("/docs/").await.assert_ok().assert_see_html("<h1>Docs</h1>");
}

#[tokio::test]
async fn missing_and_hidden_public_files_are_not_found() {
    let app = app(&root("missing"));

    for path in [
        "/missing.js",
        "/build/../Cargo.toml",
        "/%2e%2e/Cargo.toml",
        "/build/",
        "/build/.vite/manifest.json",
    ] {
        app.get(path).await.assert_not_found();
    }
    app.post("/robots.txt").await.assert_not_found();
}

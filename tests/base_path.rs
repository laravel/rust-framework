//! The base path: where the application's files are, wherever it's started.

// Its application uses Inertia, as most do.
#![cfg(feature = "inertia")]

use std::path::Path;

use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::File;
use laravel::inertia::{self, Inertia, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::{Application, Request};

use crate::support;

use support::TempDir;

/// A temporary application root, with a file in each of its directories.
fn root(name: &str) -> TempDir {
    TempDir::with_files(
        &format!("base-{name}"),
        &[
            ("storage/app/report.txt", "Revenue is up."),
            ("public/robots.txt", "User-agent: *"),
            (
                "resources/views/app.html",
                "<html><body data-root=\"base\">{{ inertia }}</body></html>",
            ),
        ],
    )
}

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

fn app(root: &Path) -> Application {
    Application::configure()
        .with_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::File;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/report", || async { File::new("storage/app/report.txt") });
                route.get(
                    "/page",
                    |inertia: Inertia| async move { inertia.render("Home", props! {}) },
                );
                route.get("/remember", |request: Request| async move {
                    request.session()?.put("name", "Taylor");
                    Ok::<_, laravel::Error>(())
                });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .create()
}

#[tokio::test]
async fn files_are_in_the_base_path() {
    let root = root("files");

    app(&root).get("/report").await.assert_ok().assert_see("Revenue is up.");
}

#[tokio::test]
async fn routes_match_with_a_trailing_slash_but_public_directories_keep_theirs() {
    let root = root("slashes");
    root.write("public/docs/index.html", "<h1>Docs</h1>");
    let app = app(&root);

    app.get("/report/").await.assert_ok().assert_see("Revenue is up.");
    app.get("/docs/").await.assert_ok().assert_see("<h1>Docs</h1>");
}

#[tokio::test]
async fn static_files_are_in_its_public_directory() {
    let root = root("public");

    app(&root)
        .get("/robots.txt")
        .await
        .assert_ok()
        .assert_see("User-agent: *");
}

// Its root view is in Jinja's syntax.
#[cfg(feature = "minijinja")]
#[tokio::test]
async fn the_root_view_is_in_its_resources_directory() {
    let root = root("views");

    app(&root)
        .get("/page")
        .await
        .assert_ok()
        .assert_see(r#"data-root="base""#);
}

#[tokio::test]
async fn sessions_are_kept_in_its_storage_directory() {
    let root = root("sessions");

    app(&root).get("/remember").await.assert_ok();

    let sessions = std::fs::read_dir(root.join("storage/framework/sessions")).unwrap();
    assert_eq!(sessions.count(), 1);
}

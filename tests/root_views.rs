//! Inertia's root view: rendered by the application's middleware, through
//! the view system by default.

#![cfg(all(feature = "inertia", feature = "minijinja"))]

use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia::{self, Inertia, RootPage, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::view::Html;

use crate::support;

use support::TempDir;

/// The skeleton's middleware: the default root view.
struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

/// Renders the root view without any engine.
struct PlainRootView;

impl inertia::Middleware for PlainRootView {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        Ok(Html::raw(format!(
            "<html><head>{}</head><body data-component=\"{}\">{}</body></html>",
            page.head(),
            page.page().component,
            page.body()
        )))
    }
}

/// A temporary application root, with the given root view.
fn root(name: &str, root_view: &str) -> TempDir {
    TempDir::with_files(
        &format!("root-views-{name}"),
        &[("resources/views/app.html", root_view)],
    )
}

fn app(root: &Path, debug: bool, middleware: impl inertia::Middleware) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", if debug { "true" } else { "false" }),
        ]))
        .with_config(|config, _| {
            config.app.name = "Tom & Jerry".to_owned();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", |inertia: Inertia| async move {
                    inertia
                        .render("Home", props! { "greeting" => "<b>Hello</b>" })
                        .with_view_data("theme", "dark")
                });
                route.get("/headed", |inertia: Inertia| async move {
                    inertia.render("Home", props! {}).with_header("x-page", "home")
                });
                route.get(
                    "/plain",
                    |inertia: Inertia| async move { inertia.render("Home", props! {}) },
                );
            });
        })
        .with_middleware(move |middleware_config, _| {
            middleware_config.web(|web| {
                web.append(inertia::middleware(middleware));
            });
        })
        .create()
}

#[tokio::test]
async fn the_root_view_is_the_app_view_by_default() {
    let root = root(
        "default",
        r#"<html data-theme="{{ theme }}"><head>{{ inertia_head }}</head><body data-component="{{ page.component }}">{{ inertia }}</body></html>"#,
    );

    let html = app(&root, false, HandleInertiaRequests)
        .get("/")
        .await
        .assert_ok()
        .text();

    assert!(
        html.starts_with(r#"<html data-theme="dark"><head><title>Tom &amp; Jerry</title></head>"#),
        "{html}"
    );
    assert!(html.contains(r#"<body data-component="Home">"#), "{html}");
    // The page is markup, displayed as it is, with its props in it.
    assert!(html.contains(r#"<div id="app""#), "{html}");
    assert!(html.contains("Hello"), "{html}");
}

#[tokio::test]
async fn applications_render_the_root_view_however_they_like() {
    let root = root("plain", "unused");

    let html = app(&root, false, PlainRootView).get("/plain").await.assert_ok().text();

    assert!(
        html.starts_with("<html><head><title>Tom &amp; Jerry</title></head>"),
        "{html}"
    );
    assert!(html.contains(r#"<body data-component="Home"><script"#), "{html}");
}

#[tokio::test]
async fn a_root_view_that_fails_is_an_error_like_any_view() {
    let root = root("failing", "<html>\n{{ missing.title }}\n</html>");

    let response = app(&root, true, HandleInertiaRequests).get("/").await;

    response
        .assert_server_error()
        .assert_see("Template</h2>")
        .assert_see(r#"aria-current="true"><span class="line-number">2</span>{{ missing.title }}"#);
    assert!(
        response
            .error()
            .is_some_and(|error| error.is::<laravel::view::TemplateError>())
    );
}

#[tokio::test]
async fn inertia_visits_dont_render_the_root_view() {
    let root = root("visits", "<html>{{ broken(</html>");

    app(&root, false, HandleInertiaRequests)
        .get("/")
        .header("x-inertia", "true")
        .await
        .assert_ok()
        .assert_inertia()
        .component("Home");
}

#[tokio::test]
async fn whole_pages_keep_the_pages_headers() {
    let root = root("headers", "");

    app(&root, false, PlainRootView)
        .get("/headed")
        .await
        .assert_ok()
        .assert_see(r#"data-component="Home""#)
        .assert_header("x-page", "home");
}

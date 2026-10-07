//! Packages' files, embedded in the binary: views by namespace, and assets
//! served at `/vendor/<namespace>`.

use std::path::Path;

use laravel::Application;
use laravel::config::{Config, Env};
use laravel::foundation::{Routing, ServiceProvider};
use laravel::http::Method;
use laravel::testing::MakesHttpRequests;
use laravel::view::ViewConfig;

use crate::support;

use support::TempDir;

/// A package with views and assets, embedded from `tests/fixtures/package`.
struct PackageProvider;

impl ServiceProvider for PackageProvider {
    fn views(&self, views: &mut ViewConfig, _: &Config) {
        views.namespace("package", laravel::embed!("tests/fixtures/package/views"));
    }

    fn routes(&self, routing: &mut Routing, _: &Config) {
        routing.assets("package", laravel::embed!("tests/fixtures/package/public"));
        routing.routes(|route| {
            route.get("/greeting", || async {
                laravel::view("package::greeting", laravel::view::data! { name => "Taylor" })
            });
        });
    }
}

/// An application root, with the given files in it.
fn root(name: &str, files: &[(&str, &str)]) -> TempDir {
    TempDir::with_files(&format!("vendor-{name}"), files)
}

fn app(root: &Path) -> Application {
    // Not in debug mode, so the embedded files are served, as in production.
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", "false"),
        ]))
        .with_providers(|providers| {
            providers.add(PackageProvider);
        })
        .create()
}

#[tokio::test]
async fn assets_are_served_from_the_binary() {
    let response = app(&root("assets", &[])).get("/vendor/package/app.css").await;

    response
        .assert_ok()
        .assert_header("content-type", "text/css")
        .assert_header("cache-control", "no-cache")
        .assert_see("rebeccapurple");
    assert!(response.header("etag").is_some());
}

#[tokio::test]
async fn nested_assets_are_served_too() {
    app(&root("nested", &[]))
        .get("/vendor/package/js/app.js")
        .await
        .assert_ok()
        .assert_header("content-type", "text/javascript")
        .assert_see("console.log");
}

#[tokio::test]
async fn unchanged_assets_are_not_sent_again() {
    let app = app(&root("etags", &[]));
    let first = app.get("/vendor/package/app.css").await;
    let etag = first.header("etag").unwrap().to_owned();

    app.get("/vendor/package/app.css")
        .header("if-none-match", &etag)
        .await
        .assert_status(304)
        .assert_header("etag", &etag);
}

#[tokio::test]
async fn head_requests_get_the_headers_alone() {
    let response = app(&root("head", &[]))
        .request(Method::HEAD, "/vendor/package/app.css")
        .await;

    response.assert_ok().assert_header("content-length", "31");
    assert_eq!(response.text(), "");
}

#[tokio::test]
async fn missing_and_hidden_assets_are_not_found() {
    let app = app(&root("missing", &[]));

    for path in [
        "/vendor/package/missing.css",
        "/vendor/package/.hidden",
        "/vendor/package/../Cargo.toml",
        "/vendor/package/%2e%2e/Cargo.toml",
        "/vendor/other/app.css",
    ] {
        app.get(path).await.assert_not_found();
    }
}

#[tokio::test]
async fn the_applications_public_files_take_the_place_of_a_packages() {
    app(&root(
        "override-assets",
        &[("public/vendor/package/app.css", "body { color: teal; }")],
    ))
    .get("/vendor/package/app.css")
    .await
    .assert_ok()
    .assert_see("teal");
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn views_are_rendered_from_the_binary_and_link_to_versioned_assets() {
    let app = app(&root("views", &[]));
    let response = app.get("/greeting").await;
    response.assert_ok().assert_see("Hello, Taylor!");

    // The page links to the stylesheet with its hash, which may be cached for good.
    let page = response.text();
    let href = page
        .split("href=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .replace("&amp;", "&");
    assert!(
        href.starts_with("http://localhost/vendor/package/app.css?id="),
        "{href}"
    );

    app.get(href.trim_start_matches("http://localhost"))
        .await
        .assert_ok()
        .assert_header("cache-control", "public, max-age=31536000, immutable");
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn the_application_overrides_a_packages_views() {
    let root = root(
        "override-views",
        &[("resources/views/vendor/package/greeting.html", "<p>Hi, {{ name }}.</p>")],
    );

    app(&root).get("/greeting").await.assert_ok().assert_see("Hi, Taylor.");
}

#[test]
#[should_panic(expected = "`a/b` isn't an asset namespace")]
fn asset_namespaces_are_plain_names() {
    Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.assets("a/b", laravel::embed!("tests/fixtures/package/public"));
        })
        .create();
}

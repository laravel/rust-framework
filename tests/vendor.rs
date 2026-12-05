use std::collections::HashSet;
use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::Method;
use laravel::testing::MakesHttpRequests;
use rstest::rstest;

use crate::support;

use support::TempDir;

struct PackageProvider;

impl ServiceProvider for PackageProvider {
    fn register(&self, app: &mut Registrar) {
        app.views()
            .namespace("package", laravel::embed!("tests/fixtures/package/views"));

        let routing = app.routing();
        routing.assets("package", laravel::embed!("tests/fixtures/package/public"));
        routing.routes(|route| {
            route.get("/greeting", || async {
                laravel::view("package::greeting", laravel::view::data! { name => "Taylor" })
            });
        });
    }
}

fn root(name: &str, files: &[(&str, &str)]) -> TempDir {
    TempDir::with_files(&format!("vendor-{name}"), files)
}

fn app(root: &Path) -> Application {
    app_with_debug(root, false)
}

fn app_with_debug(root: &Path, debug: bool) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", if debug { "true" } else { "false" }),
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
        .assert_header_missing("vary")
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

#[rstest]
#[case::brotli("gzip, deflate, br", "br", include_bytes!("fixtures/package/public/js/app.js.br"))]
#[case::gzip("gzip, deflate", "gzip", include_bytes!("fixtures/package/public/js/app.js.gz"))]
#[case::preferred_gzip("br;q=0.5, gzip", "gzip", include_bytes!("fixtures/package/public/js/app.js.gz"))]
#[tokio::test]
async fn precompressed_assets_are_sent_to_clients_that_accept_them(
    #[case] accept_encoding: &str,
    #[case] encoding: &str,
    #[case] contents: &[u8],
    #[values(false, true)] debug: bool,
) {
    let response = app_with_debug(&root("precompressed", &[]), debug)
        .get("/vendor/package/js/app.js")
        .header("accept-encoding", accept_encoding)
        .await;

    response
        .assert_ok()
        .assert_header("content-encoding", encoding)
        .assert_header("content-type", "text/javascript")
        .assert_header("content-length", &contents.len().to_string())
        .assert_header("vary", "accept-encoding");
    assert_eq!(response.text(), String::from_utf8_lossy(contents));
}

#[rstest]
#[tokio::test]
async fn assets_are_sent_uncompressed_to_clients_that_dont_accept_compression(
    #[values(None, Some("identity"), Some("br;q=0, gzip;q=0"), Some("zstd"))] accept_encoding: Option<&str>,
) {
    let app = app(&root("uncompressed", &[]));
    let mut request = app.get("/vendor/package/js/app.js");
    if let Some(accept_encoding) = accept_encoding {
        request = request.header("accept-encoding", accept_encoding);
    }

    request
        .await
        .assert_ok()
        .assert_header_missing("content-encoding")
        .assert_header("content-length", "24")
        .assert_header("vary", "accept-encoding")
        .assert_see("console.log");
}

#[tokio::test]
async fn each_encoding_of_an_asset_has_its_own_etag() {
    let app = app(&root("encoding-etags", &[]));
    let mut etags = Vec::new();
    for accept_encoding in ["br", "gzip", "identity"] {
        let response = app
            .get("/vendor/package/js/app.js")
            .header("accept-encoding", accept_encoding)
            .await;
        let etag = response.header("etag").unwrap().to_owned();

        app.get("/vendor/package/js/app.js")
            .header("accept-encoding", accept_encoding)
            .header("if-none-match", &etag)
            .await
            .assert_status(304)
            .assert_header("etag", &etag)
            .assert_header("vary", "accept-encoding");
        etags.push(etag);
    }
    assert_eq!(etags.iter().collect::<HashSet<_>>().len(), 3, "{etags:?}");

    app.get("/vendor/package/js/app.js")
        .header("accept-encoding", "gzip")
        .header("if-none-match", &etags[0])
        .await
        .assert_ok()
        .assert_header("content-encoding", "gzip");
}

#[tokio::test]
async fn versioned_urls_of_precompressed_assets_are_cached_forever() {
    let app = app(&root("precompressed-versions", &[]));
    let url = app
        .scope(async || laravel::url::vendor_asset("package", "js/app.js"))
        .await;

    app.get(url.trim_start_matches("http://localhost"))
        .header("accept-encoding", "br")
        .await
        .assert_ok()
        .assert_header("content-encoding", "br")
        .assert_header("cache-control", "public, max-age=31536000, immutable");
}

#[tokio::test]
async fn head_requests_for_precompressed_assets_get_the_headers_alone() {
    let response = app(&root("precompressed-head", &[]))
        .request(Method::HEAD, "/vendor/package/js/app.js")
        .header("accept-encoding", "br")
        .await;

    response
        .assert_ok()
        .assert_header("content-encoding", "br")
        .assert_header("content-length", "29");
    assert_eq!(response.text(), "");
}

#[rstest]
#[tokio::test]
async fn precompressed_files_without_their_original_are_not_served_in_its_place(#[values(false, true)] debug: bool) {
    app_with_debug(&root("orphans", &[]), debug)
        .get("/vendor/package/js/orphan.js")
        .header("accept-encoding", "br")
        .await
        .assert_not_found();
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
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.assets("a/b", laravel::embed!("tests/fixtures/package/public"));
        })
        .create();
}

#[cfg(unix)]
#[test]
fn embedding_follows_symlinked_directories() {
    let embedded = laravel::embed!("tests/fixtures/embed-symlink");

    assert_eq!(embedded.get("linked/file.txt"), Some(&b"linked\n"[..]));
    assert_eq!(embedded.get("real/file.txt"), Some(&b"linked\n"[..]));
}

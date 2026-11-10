#![cfg(feature = "minijinja")]

use laravel::Application;
use laravel::config::Env;
use laravel::http::{Next, Request, Response, middleware};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::view::{data, view};

use crate::support::TempDir;

const MARKDOWN: &str = "text/markdown; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";

const VIEWS: &[(&str, &str)] = &[
    ("resources/views/docs/pricing.html", "<h1>{{ plan }}</h1>"),
    ("resources/views/docs/pricing.md", "# {{ plan }} <b>"),
    ("resources/views/about.html", "<h1>About</h1>"),
    ("resources/views/changelog.md", "# Changelog"),
    ("resources/views/sizes/md.html", "<p>Medium</p>"),
    (
        "resources/views/search.html",
        "<main>{% block results %}<li>{{ query }}</li>{% endblock %}</main>",
    ),
    ("resources/views/search.md", "# Results for {{ query }}"),
];

fn app(root: &TempDir) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .with_middleware(|middleware, _| {
            middleware.append(markdown_for_agents);
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/pricing", || async { view("docs.pricing", data! { plan => "Pro" }) });
                route.view("/about", "about");
                route.view("/changelog", "changelog");
                route.view("/sizes", "sizes.md");
                route.get("/headed", || async {
                    view("docs.pricing", data! { plan => "<script>" })
                        .with_header("content-type", "text/html; charset=utf-8")
                        .with_header("vary", "cookie")
                });
                route.get("/embedded", || async {
                    let changelog = view("changelog", ()).render()?;
                    Ok::<_, laravel::Error>(laravel::view::Html::raw(format!("<main>{}</main>", changelog.as_str())))
                });
                route.get("/search", || async {
                    view("search", data! { query => "anvils" }).fragment("results")
                });
            });
        })
        .create()
}

/// Asks for Markdown on behalf of agents that identify themselves, as a package might.
#[middleware]
async fn markdown_for_agents(mut request: Request, next: Next) -> Response {
    if request.header("x-agent").is_some() {
        request.headers_mut().insert("accept", "text/markdown".parse().unwrap());
    }

    next.run(request).await
}

fn assert_page(response: &TestResponse, content_type: &str, body: &str) {
    response.assert_ok().assert_header("content-type", content_type);
    assert_eq!(response.text(), body);
}

#[tokio::test]
async fn requests_preferring_markdown_get_the_views_markdown_template_unescaped() {
    let root = TempDir::with_files("markdown-accept", VIEWS);
    let app = app(&root);

    let agent = app
        .get("/pricing")
        .header("accept", "text/markdown, text/html;q=0.9")
        .await;
    assert_page(&agent, MARKDOWN, "# Pro <b>");
    agent.assert_header("vary", "accept");

    let browser = app
        .get("/pricing")
        .header("accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .await;
    assert_page(&browser, HTML, "<h1>Pro</h1>");
    browser.assert_header("vary", "accept");
}

#[tokio::test]
async fn global_middleware_can_ask_for_markdown_before_routing() {
    let root = TempDir::with_files("markdown-middleware", VIEWS);
    let app = app(&root);

    assert_page(&app.get("/pricing").header("x-agent", "1").await, MARKDOWN, "# Pro <b>");
}

#[tokio::test]
async fn views_without_a_markdown_template_answer_markdown_requests_with_html() {
    let root = TempDir::with_files("markdown-fallback", VIEWS);
    let app = app(&root);

    let response = app.get("/about").header("accept", "text/markdown").await;
    assert_page(&response, HTML, "<h1>About</h1>");
    response.assert_header_missing("vary");
}

#[tokio::test]
async fn view_names_whose_last_segment_is_md_still_find_their_html() {
    let root = TempDir::with_files("markdown-md-segment", VIEWS);
    let app = app(&root);

    assert_page(&app.get("/sizes").await, HTML, "<p>Medium</p>");
}

#[tokio::test]
async fn fragments_render_their_html_block_even_for_markdown_requests() {
    let root = TempDir::with_files("markdown-fragment", VIEWS);
    let app = app(&root);

    let response = app.get("/search").header("accept", "text/markdown").await;
    assert_page(&response, HTML, "<li>anvils</li>");
}

#[tokio::test]
async fn markdown_keeps_its_content_type_and_vary_over_the_views_headers() {
    let root = TempDir::with_files("markdown-headers", VIEWS);
    let app = app(&root);

    let response = app.get("/headed").header("accept", "text/markdown").await;
    assert_page(&response, MARKDOWN, "# <script> <b>");
    let vary: Vec<&str> = response
        .headers()
        .get_all("vary")
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(vary, ["cookie", "accept"]);
}

#[tokio::test]
async fn rendering_a_view_to_html_never_uses_its_unescaped_markdown() {
    let root = TempDir::with_files("markdown-render", VIEWS);
    let app = app(&root);

    app.get("/embedded").await.assert_server_error();
}

#[tokio::test]
async fn markdown_only_views_render_as_markdown() {
    let root = TempDir::with_files("markdown-only", VIEWS);
    let app = app(&root);

    let response = app.get("/changelog").await;
    assert_page(&response, MARKDOWN, "# Changelog");
    response.assert_header_missing("vary");
}

#[cfg(feature = "inertia")]
mod inertia_pages {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use laravel::Application;
    use laravel::config::Env;
    use laravel::config::session::Driver;
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::inertia::{self, Inertia, RootPage, props};
    use laravel::routing::Router;
    use laravel::testing::MakesHttpRequests;
    use laravel::view::Html;

    use super::{HTML, MARKDOWN, assert_page};

    fn vary(response: &laravel::testing::TestResponse) -> Vec<&str> {
        response
            .headers()
            .get_all("vary")
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect()
    }
    use crate::support::TempDir;

    struct HandleInertiaRequests;

    impl inertia::Middleware for HandleInertiaRequests {
        fn version(&self) -> Option<String> {
            Some("1".to_owned())
        }

        fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
            Ok(Html::raw(format!("<html>{}</html>", page.page().component)))
        }
    }

    fn app(root: &TempDir) -> Application {
        Application::configure()
            .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.session.driver = Driver::Memory;
                config.inertia.ssr = true;
            })
            .with_middleware(|middleware, _| {
                middleware.web(|web| {
                    web.append(inertia::middleware(HandleInertiaRequests));
                });
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route.get("/pricing", |inertia: Inertia| async move {
                        inertia.render("Docs/Pricing", props! { "plan" => "Pro <b>" })
                    });
                    route.inertia("/about", "About");
                });
            })
            .create()
    }

    const VIEWS: &[(&str, &str)] = &[("resources/views/pages/Docs/Pricing.md", "# {{ plan }}")];

    /// An SSR server that counts the pages it renders.
    async fn ssr_server(rendered: Arc<AtomicUsize>) -> String {
        crate::http_client::serve(axum::Router::new().route(
            "/__inertia_ssr",
            axum::routing::post(move || {
                rendered.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(serde_json::json!({ "head": [], "body": "<div id=\"app\"></div>" })) }
            }),
        ))
        .await
    }

    #[tokio::test]
    async fn markdown_pages_skip_server_side_rendering() {
        let rendered = Arc::new(AtomicUsize::new(0));
        let ssr = ssr_server(Arc::clone(&rendered)).await;
        let root = TempDir::with_files("markdown-inertia-ssr", &[VIEWS[0], ("public/hot", ssr.as_str())]);
        let app = app(&root);

        app.get("/pricing").header("accept", "text/markdown").await.assert_ok();
        assert_eq!(rendered.load(Ordering::SeqCst), 0, "the Markdown replaces the HTML");

        app.get("/pricing").header("accept", "text/html").await.assert_ok();
        app.get("/about").header("accept", "text/markdown").await.assert_ok();
        assert_eq!(
            rendered.load(Ordering::SeqCst),
            2,
            "pages answered with HTML still render"
        );
    }

    #[tokio::test]
    async fn first_visits_asking_for_markdown_get_the_components_markdown_template_with_its_props() {
        let root = TempDir::with_files("markdown-inertia", VIEWS);
        let app = app(&root);

        let agent = app.get("/pricing").header("accept", "text/markdown").await;
        assert_page(&agent, MARKDOWN, "# Pro <b>");
        assert_eq!(vary(&agent), ["X-Inertia", "accept"]);

        let browser = app.get("/pricing").header("accept", "text/html").await;
        assert_page(&browser, HTML, "<html>Docs/Pricing</html>");
        assert_eq!(vary(&browser), ["X-Inertia", "accept"]);
    }

    #[tokio::test]
    async fn components_without_a_markdown_template_answer_markdown_requests_with_html() {
        let root = TempDir::with_files("markdown-inertia-none", VIEWS);
        let app = app(&root);

        let response = app.get("/about").header("accept", "text/markdown").await;
        assert_page(&response, HTML, "<html>About</html>");
        assert_eq!(vary(&response), ["X-Inertia"]);
    }
}

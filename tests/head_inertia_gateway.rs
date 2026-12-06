#![cfg(all(feature = "inertia", feature = "minijinja"))]

use std::future::Future;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia::ssr::{Gateway, Rendered, Request};
use laravel::inertia::{self, Config, PageObject, props};
use laravel::testing::MakesHttpRequests;

use crate::support::TempDir;

const ROOT_VIEW: &str = "<html><head>{{ inertia_head }}</head><body>{{ inertia }}</body></html>";

struct InProcessRenderer;

impl Gateway for InProcessRenderer {
    fn dispatch(&self, page: &PageObject, request: &Request) -> impl Future<Output = Option<Rendered>> + Send {
        let body = format!(
            r#"<div id="app">{} rendered in process for {}</div>"#,
            page.component,
            request.path()
        );

        async move {
            Some(Rendered {
                head: vec!["<meta name=\"renderer\" content=\"in-process\">".to_owned()],
                body,
            })
        }
    }
}

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    fn configure(&self, config: Config) -> Config {
        config.ssr(InProcessRenderer)
    }
}

#[tokio::test]
async fn a_gateway_set_in_configure_renders_first_visits() {
    let root = TempDir::with_files("head-inertia-gateway", &[("resources/views/app.html", ROOT_VIEW)]);
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/dashboard", || async { inertia::render("Dashboard", props! {}) });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .create();

    let html = app.get("/dashboard").await.assert_ok().text();

    assert!(html.contains("Dashboard rendered in process for /dashboard"), "{html}");
    assert!(
        html.contains(r#"<meta name="renderer" content="in-process">"#),
        "{html}"
    );
}

//! Inertia server-side rendering with the `v8` engine. Each test writes a small bundle shaped like
//! the one `npm run build:ssr` builds: an ES module that imports Node's `http`, as Inertia's
//! server does, and exports a render function.

#![cfg(all(feature = "inertia-v8", feature = "minijinja"))]

use axum::Json;
use axum::routing::post;
use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia::{self, Inertia, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

use crate::support::{Lines, TempDir};

const ROOT_VIEW: &str = "<html><head>{{ inertia_head }}</head><body>{{ inertia }}</body></html>";

const BUNDLE: &str = r#"
import { createServer } from 'node:http';

const pages = {
    Dashboard: async (page) => {
        await Promise.resolve();

        return {
            head: ['<meta name="description" content="Rendered by V8">'],
            body: `<div id="app" data-server-rendered="true">${page.props.greeting}, ${new URL(page.url, 'http://localhost').searchParams.get('name')}</div>`,
        };
    },
    Throws: () => {
        throw new Error('The page broke.');
    },
    Endless: () => {
        for (;;) {}
    },
    Hungry: () => {
        const chunks = [];
        for (;;) {
            chunks.push(new Array(100_000).fill(chunks.length));
        }
    },
    Waits: () => new Promise(() => {}),
    Logs: () => {
        console.log('rendering the page');
        console.error('the chart has no data');

        return { head: [], body: '<div id="app">Logged</div>' };
    },
    Web: async (page) => {
        const url = new URL('/search?q=caf%C3%A9#results', 'https://example.com');
        url.searchParams.append('page', '2');
        const bytes = new TextEncoder().encode('café');
        const order = [];
        setTimeout(() => order.push('timeout'), 50);
        queueMicrotask(() => order.push('microtask'));
        const message = await new Promise((resolve) => {
            const channel = new MessageChannel();
            channel.port1.onmessage = (event) => resolve(event.data);
            channel.port2.postMessage('posted');
        });
        await new Promise((resolve) => setTimeout(resolve, 1000));
        const form = new FormData();
        form.append('name', 'Taylor');

        return {
            head: [],
            body: [
                url.href,
                url.searchParams.get('q'),
                bytes.length,
                new TextDecoder().decode(bytes),
                order.join(' '),
                message,
                form.get('name'),
                form instanceof FormData && !(page.props instanceof Blob),
                typeof page.props.big === 'bigint' ? `${page.props.big}n` : typeof page.props.big,
            ].join('|'),
        };
    },
};

// Inertia's SSR entry starts its Node server as the bundle loads...
createServer(() => {}).listen(13714);

export default async (page) => pages[page.component](page);
"#;

fn configure(root: &TempDir, env: &[(&str, &str)]) -> Application {
    let mut variables = vec![
        ("APP_BASE_PATH", root.to_str().unwrap()),
        ("INERTIA_SSR", "true"),
        ("INERTIA_SSR_ENGINE", "v8"),
    ];
    variables.extend_from_slice(env);

    Application::configure()
        .replace_env(Env::from_iter(variables))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/dashboard", |inertia: Inertia| async move {
                    inertia.render("Dashboard", props! { "greeting" => "Hello" })
                });
                route.get("/web", || async {
                    inertia::render("Web", props! { "big" => 9_007_199_254_740_993_u64 }).preserve_big_integers(true)
                });
                for component in ["Throws", "Endless", "Hungry", "Waits", "Logs"] {
                    route.get(&format!("/{}", component.to_lowercase()), move || async move {
                        inertia::render(component, props! {})
                    });
                }
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .create()
}

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

fn app(name: &str, env: &[(&str, &str)]) -> (TempDir, Application) {
    let root = TempDir::with_files(
        &format!("inertia-v8-{name}"),
        &[
            ("resources/views/app.html", ROOT_VIEW),
            ("bootstrap/ssr/app.js", BUNDLE),
        ],
    );
    let app = configure(&root, env);

    (root, app)
}

/// Whether the page rendered on the client: the root view holds only the page object.
fn rendered_on_the_client(html: &str, component: &str) -> bool {
    html.contains(&format!(r#""component":"{component}""#)) && html.contains(r#"<div id="app"></div>"#)
}

#[tokio::test]
async fn pages_render_inside_the_application() {
    let (_root, app) = app("render", &[]);

    let html = app.get("/dashboard?name=Taylor").await.assert_ok().text();

    assert_eq!(
        html,
        "<html><head><title data-inertia=\"title\">Laravel</title>\n<meta name=\"description\" content=\"Rendered by V8\"></head>\
         <body><div id=\"app\" data-server-rendered=\"true\">Hello, Taylor</div></body></html>"
    );
}

#[tokio::test]
async fn the_runtime_provides_the_web_apis_that_bundles_use() {
    let (_root, app) = app("web", &[]);

    let html = app.get("/web").await.assert_ok().text();

    assert!(
        html.contains(
            "https://example.com/search?q=caf%C3%A9&page=2#results|café|5|café|microtask timeout|posted|Taylor|true|9007199254740993n"
        ),
        "{html}"
    );
}

#[tokio::test]
async fn a_page_that_throws_renders_on_the_client() {
    let (_root, app) = app("throws", &[]);
    let (lines, _guard) = Lines::capture();

    let html = app.get("/throws").await.assert_ok().text();

    assert!(rendered_on_the_client(&html, "Throws"), "{html}");
    let error = lines
        .json()
        .into_iter()
        .find(|line| line["fields"]["message"] == "Inertia SSR failed; rendering on the client")
        .expect("the failure is logged");
    assert_eq!(error["level"], "ERROR");
    assert_eq!(error["fields"]["component"], "Throws");
    assert!(
        error["fields"]["error"]
            .as_str()
            .unwrap()
            .starts_with("Error: The page broke."),
        "{error}"
    );
}

#[tokio::test]
async fn a_page_that_never_finishes_renders_on_the_client_at_once() {
    let (_root, app) = app("waits", &[]);

    let html = app.get("/waits").await.assert_ok().text();

    assert!(rendered_on_the_client(&html, "Waits"), "{html}");
    assert!(app.get("/dashboard").await.text().contains("data-server-rendered"));
}

#[tokio::test]
async fn a_page_that_takes_too_long_is_stopped_and_renders_on_the_client() {
    let (_root, app) = app("timeout", &[("INERTIA_SSR_TIMEOUT", "1")]);

    let html = app.get("/endless").await.assert_ok().text();

    assert!(rendered_on_the_client(&html, "Endless"), "{html}");
    // The stopped isolate is replaced, so the next page renders on the server...
    assert!(app.get("/dashboard").await.text().contains("data-server-rendered"));
}

#[tokio::test]
async fn a_page_that_needs_too_much_memory_is_stopped_and_renders_on_the_client() {
    let (_root, app) = app("heap", &[("INERTIA_SSR_HEAP_LIMIT", "16")]);

    let html = app.get("/hungry").await.assert_ok().text();

    assert!(rendered_on_the_client(&html, "Hungry"), "{html}");
    assert!(app.get("/dashboard").await.text().contains("data-server-rendered"));
}

#[tokio::test]
async fn console_lines_are_logged_with_their_level() {
    let (_root, app) = app("logs", &[]);
    let (lines, _guard) = Lines::capture();

    app.get("/logs").await.assert_ok();

    let logged: Vec<_> = lines
        .json()
        .into_iter()
        .filter(|line| line["fields"]["component"] == "Logs")
        .map(|line| {
            (
                line["level"].as_str().unwrap().to_owned(),
                line["fields"]["message"].clone(),
            )
        })
        .collect();
    assert_eq!(
        logged,
        [
            ("INFO".to_owned(), json!("rendering the page")),
            ("ERROR".to_owned(), json!("the chart has no data")),
        ]
    );
}

#[tokio::test]
async fn pages_render_on_the_client_until_the_bundle_is_built() {
    let root = TempDir::with_files("inertia-v8-no-bundle", &[("resources/views/app.html", ROOT_VIEW)]);
    let app = configure(&root, &[("APP_DEBUG", "true")]);
    let (lines, _guard) = Lines::capture();

    let html = app.get("/dashboard").await.assert_ok().text();

    assert!(rendered_on_the_client(&html, "Dashboard"), "{html}");
    assert!(
        lines.json().iter().all(|line| line["level"] != "ERROR"),
        "{:?}",
        lines.json()
    );

    root.write("bootstrap/ssr/app.js", BUNDLE);

    assert!(app.get("/dashboard").await.text().contains("data-server-rendered"));
}

#[tokio::test]
async fn the_bundle_loads_again_when_it_changes_in_debug_mode() {
    let (root, app) = app("reload", &[("APP_DEBUG", "true")]);
    assert!(app.get("/dashboard?name=Taylor").await.text().contains("Hello, Taylor"));

    root.write(
        "bootstrap/ssr/app.js",
        "export default async () => ({ head: [], body: '<div id=\"app\">Rebuilt</div>' });",
    );

    assert!(app.get("/dashboard").await.text().contains("Rebuilt"));
}

#[tokio::test]
async fn the_vite_dev_server_renders_pages_while_it_runs() {
    let vite = crate::http_client::serve(axum::Router::new().route(
        "/__inertia_ssr",
        post(|| async { Json(json!({ "head": [], "body": "<div id=\"app\">Rendered by Vite</div>" })) }),
    ))
    .await;
    let (root, app) = app("vite", &[("APP_DEBUG", "true")]);
    root.write("public/hot", &vite);

    assert!(
        app.get("/dashboard")
            .await
            .assert_ok()
            .text()
            .contains("Rendered by Vite")
    );

    std::fs::remove_file(root.join("public/hot")).unwrap();

    assert!(app.get("/dashboard").await.text().contains("data-server-rendered"));
}

#[tokio::test]
async fn the_engine_is_chosen_by_the_environment() {
    let (_root, v8) = app("engine-v8", &[]);
    // No Node SSR server runs, so the `http` engine renders on the client...
    let (_root, http) = app("engine-http", &[("INERTIA_SSR_ENGINE", "http")]);

    assert!(v8.get("/dashboard").await.text().contains("data-server-rendered"));
    assert!(rendered_on_the_client(
        &http.get("/dashboard").await.text(),
        "Dashboard"
    ));
}

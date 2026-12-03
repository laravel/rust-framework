//! Server-side rendering joins the request's trace.
//!
//! Installing the logger sets the process's subscriber, so this file is its own test binary, with
//! one test.

use axum::Json;
use axum::routing::post;
use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia::{self, Inertia, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use opentelemetry_sdk::trace::SdkTracerProvider;
use serde_json::json;
use tokio::sync::mpsc;

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const CALLER: &str = "00f067aa0ba902b7";

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

/// An SSR server, mounted where the Vite dev server renders, that reports each render's `traceparent`.
async fn ssr_server() -> (String, mpsc::UnboundedReceiver<Option<String>>) {
    let (sent, received) = mpsc::unbounded_channel();
    let router = axum::Router::new().route(
        "/__inertia_ssr",
        post(move |headers: axum::http::HeaderMap| async move {
            let traceparent = headers
                .get("traceparent")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            sent.send(traceparent).unwrap();

            Json(json!({ "head": [], "body": r#"<div id="app">Rendered on the server</div>"# }))
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    (format!("http://{address}"), received)
}

#[tokio::test]
async fn server_side_renders_continue_the_request_trace() {
    let (ssr, mut renders) = ssr_server().await;
    let root = std::env::temp_dir().join(format!("laravel-opentelemetry-inertia-{}", std::process::id()));
    std::fs::create_dir_all(root.join("resources/views")).unwrap();
    std::fs::create_dir_all(root.join("public")).unwrap();
    std::fs::write(
        root.join("resources/views/app.html"),
        "<html><head>{{ inertia_head }}</head><body>{{ inertia }}</body></html>",
    )
    .unwrap();
    std::fs::write(root.join("public/hot"), &ssr).unwrap();

    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("LOG_LEVEL", "warn"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
            config.inertia.ssr = true;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/dashboard", |inertia: Inertia| async move {
                    inertia.render("Dashboard", props! {})
                });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_logging(|logging, _| {
            logging.tracer_provider(SdkTracerProvider::builder().build());
        })
        .create();
    let _logs = app.init_logging().expect("the logger installs");

    let html = app
        .get("/dashboard")
        .header("traceparent", format!("00-{TRACE}-{CALLER}-01"))
        .await
        .assert_ok()
        .text();

    assert!(html.contains("Rendered on the server"), "{html}");
    let traceparent = renders.recv().await.unwrap().expect("the render sends a traceparent");
    let [version, trace, parent, _flags] = traceparent.split('-').collect::<Vec<_>>()[..] else {
        panic!("`{traceparent}` isn't a traceparent");
    };
    assert_eq!((version, trace), ("00", TRACE));
    assert_ne!(
        parent, CALLER,
        "the render's parent is the application's span, not its caller's"
    );

    std::fs::remove_dir_all(root).unwrap();
}

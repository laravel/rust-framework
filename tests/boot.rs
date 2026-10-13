//! Booting: the context boot hooks run in, whatever starts the boot.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::axum::body::Body;
use laravel::config::Env;
use laravel::context::Context;
use laravel::testing::MakesHttpRequests;
use tower::ServiceExt;

/// Whether each `booted` callback ran in a request's context, or `None` outside the application.
type Contexts = Arc<Mutex<Vec<Option<bool>>>>;

fn app(contexts: &Contexts) -> Application {
    let contexts = Arc::clone(contexts);

    Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.health("/up").routes(|route| {
                route.get("/", || async { "Home" });
            });
        })
        .booted(move |_| {
            contexts
                .lock()
                .unwrap()
                .push(Context::current().as_ref().map(Context::is_request));
            drop(laravel::task::spawn(async {}));
        })
        .create()
}

/// Send a request straight to the router, which boots lazily, unlike the test client.
async fn first_request(app: Application, uri: &str) -> http::StatusCode {
    let request = http::Request::get(uri)
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap();

    app.into_router().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn boot_hooks_run_in_an_application_context_of_their_own_whatever_boots_first() {
    for trigger in ["a page", "a health check", "the test client", "boot"] {
        let contexts = Contexts::default();
        let app = app(&contexts);

        match trigger {
            "a page" => assert_eq!(first_request(app, "/").await, 200),
            "a health check" => assert_eq!(first_request(app, "/up").await, 200),
            "the test client" => {
                app.get("/").await.assert_ok();
            }
            _ => app.boot().await.unwrap(),
        }

        assert_eq!(*contexts.lock().unwrap(), [Some(false)], "booted by {trigger}");
    }
}

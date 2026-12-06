use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::context::Context;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

type Reported = Arc<Mutex<Vec<(String, String, Option<u64>)>>>;

struct Authenticate;

impl Middleware for Authenticate {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if let Some(user) = request.header("x-user") {
            laravel::context::add("user_id", user.parse::<u64>().unwrap());
        }

        Ok(next.run(request).await)
    }
}

fn app(reported: &Reported) -> Application {
    let reported = Arc::clone(reported);

    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/me", || async {
                    format!("{:?}", laravel::context::get::<u64>("user_id"))
                });
                route.get("/broken", || async {
                    std::fs::read("/no/such/file")?;
                    Ok::<_, laravel::Error>("read")
                });
                route.get("/degraded", || async {
                    laravel::report(std::io::Error::other("the cache is down"));
                    "served without the cache"
                });
                route.get("/spawned", || async {
                    let context = Context::current().unwrap();
                    let user = tokio::spawn(context.scope(async { laravel::context::get::<u64>("user_id") }));
                    format!("{:?}", user.await.unwrap())
                });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.append(Authenticate);
        })
        .with_errors(move |errors, _| {
            errors.report_all(move |error| {
                let location = error.location().map(ToString::to_string).unwrap_or_default();
                let user = laravel::context::get::<u64>("user_id");
                reported.lock().unwrap().push((error.to_string(), location, user));
            });
        })
        .create()
}

#[tokio::test]
async fn values_added_by_middleware_reach_the_handler() {
    let app = app(&Reported::default());

    app.get("/api/me").header("x-user", "42").await.assert_see("Some(42)");
    app.get("/api/me").await.assert_see("None");
}

#[tokio::test]
async fn failures_are_reported_in_the_requests_context() {
    let reported = Reported::default();

    app(&reported)
        .get("/api/broken")
        .header("x-user", "42")
        .await
        .assert_internal_server_error();

    let reported = reported.lock().unwrap();
    let (_, location, user) = &reported[0];
    assert!(location.starts_with("tests/context_values.rs:"), "the `?`: {location}");
    assert_eq!(*user, Some(42));
}

#[tokio::test]
async fn reported_errors_are_reported_where_they_were_reported() {
    let reported = Reported::default();

    app(&reported)
        .get("/api/degraded")
        .header("x-user", "7")
        .await
        .assert_ok()
        .assert_reported::<std::io::Error>();

    let reported = reported.lock().unwrap();
    let (error, location, user) = &reported[0];
    assert_eq!(error, "the cache is down");
    assert!(
        location.starts_with("tests/context_values.rs:"),
        "the call to `report`: {location}"
    );
    assert_eq!(*user, Some(7));
}

#[tokio::test]
async fn tasks_moved_into_the_context_share_its_values() {
    app(&Reported::default())
        .get("/api/spawned")
        .header("x-user", "42")
        .await
        .assert_see("Some(42)");
}

#[tokio::test]
async fn work_outside_requests_has_values_of_its_own() {
    let app = app(&Reported::default());

    app.scope(async || {
        laravel::context::add("job", "send-invoices");
        assert_eq!(laravel::context::get::<String>("job").as_deref(), Some("send-invoices"));
    })
    .await;

    app.scope(async || assert!(!laravel::context::has("job"))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tasks_that_share_a_context_lose_no_pushed_value_or_count() {
    app(&Reported::default())
        .scope(async || {
            let context = Context::current().unwrap();
            let tasks: Vec<_> = (0..8_u32)
                .map(|task| {
                    tokio::spawn(context.clone().scope(async move {
                        for step in 0..250 {
                            laravel::context::push("steps", task * 250 + step);
                            laravel::context::increment("count", 1);
                        }
                    }))
                })
                .collect();
            for task in tasks {
                task.await.unwrap();
            }

            let mut steps = laravel::context::get::<Vec<u32>>("steps").unwrap();
            steps.sort_unstable();
            assert_eq!(steps, (0..2000).collect::<Vec<_>>());
            assert_eq!(laravel::context::get::<i64>("count"), Some(2000));
        })
        .await;
}

#[tokio::test]
async fn stacks_counters_and_pulls_are_part_of_the_public_context() {
    use laravel::context;

    app(&Reported::default())
        .scope(async || {
            context::push("breadcrumbs", "login");
            context::push("breadcrumbs", "checkout");
            assert!(context::stack_contains("breadcrumbs", "login"));
            assert_eq!(context::pop::<String>("breadcrumbs").as_deref(), Some("checkout"));
            assert_eq!(
                context::pull::<Vec<String>>("breadcrumbs"),
                Some(vec!["login".to_owned()])
            );

            context::push_hidden("tokens", "first");
            context::push_hidden("tokens", "second");
            assert!(context::hidden_stack_contains("tokens", "first"));
            assert_eq!(context::pop_hidden::<String>("tokens").as_deref(), Some("second"));
            assert_eq!(
                context::pull_hidden::<Vec<String>>("tokens"),
                Some(vec!["first".to_owned()])
            );

            context::increment("queries", 3);
            context::decrement("queries", 1);
            assert_eq!(context::get::<i64>("queries"), Some(2));
        })
        .await;
}

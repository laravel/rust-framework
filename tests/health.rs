use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Inject;
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::health::Checks;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde_json::json;

fn configure(debug: bool, checks: impl FnOnce(&mut Checks) + 'static) -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("APP_DEBUG", if debug { "true" } else { "false" })]))
        .with_config(|config, _| config.health.timeout = Duration::from_millis(100).into())
        .with_health(move |health, _| checks(health))
        .with_routing(|routing, _| {
            routing.health("/up").ready("/ready");
        })
}

fn failing(health: &mut Checks) {
    health.check("search", || async {});
    health.check("payments", || async {
        Err::<(), _>(anyhow::anyhow!("the payments API is down").into())
    });
    health.check("mail", || async { panic!("the mailer panicked") as () });
    health.check("cache", || tokio::time::sleep(Duration::from_secs(5)));
}

#[tokio::test]
async fn ready_answers_ok_when_every_check_passes() {
    let app = configure(true, |health| {
        health.check("search", || async {});
        health.check("mail", || async { Ok(()) });
    })
    .create();

    app.get("/ready")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "status": "healthy" }));
}

#[tokio::test]
async fn failed_panicked_and_timed_out_checks_make_ready_unavailable() {
    let app = configure(true, failing).create();

    let response = app.get("/ready").await;

    response
        .assert_status(503)
        .assert_json_path("status", "unhealthy")
        .assert_json_path("errors.payments", "the payments API is down")
        .assert_json_path("errors.cache", "the check didn't finish within 100ms");
    let errors = response.json()["errors"].as_object().unwrap().clone();
    assert_eq!(errors.len(), 3);
    assert!(errors["mail"].as_str().unwrap().ends_with(": the mailer panicked"));
    app.get("/up").await.assert_ok();
}

#[tokio::test]
async fn errors_are_hidden_outside_debug_mode() {
    let app = configure(false, failing).create();

    app.get("/ready")
        .await
        .assert_status(503)
        .assert_exact_json(json!({ "status": "unhealthy" }));
}

#[tokio::test]
async fn checks_inject_services() {
    struct Payments {
        up: bool,
    }

    let app = configure(true, |health| {
        health.check("payments", |payments: Inject<Payments>| async move {
            if payments.up {
                Ok(())
            } else {
                Err(anyhow::anyhow!("the payments API is down").into())
            }
        });
    })
    .with_services(|services| {
        services.instance(Payments { up: true });
    })
    .create();

    app.get("/ready").await.assert_ok();
}

#[test]
fn a_check_injecting_an_unregistered_service_stops_the_application() {
    struct Payments;

    let error = configure(false, |health| {
        health.check("payments", |_: Inject<Payments>| async {});
    })
    .try_create()
    .unwrap_err();

    assert!(
        matches!(&error, StartupError::Health(message) if message.contains("the health check `payments` needs")),
        "{error}"
    );
}

#[test]
fn two_checks_with_one_name_stop_the_application() {
    let error = configure(false, |health| {
        health.check("search", || async {});
        health.check("search", || async {});
    })
    .try_create()
    .unwrap_err();

    assert_eq!(
        error,
        StartupError::Health("two health checks are named `search`: give each a name of its own".to_owned())
    );
}

#[test]
fn a_route_at_the_readiness_checks_path_stops_the_application() {
    let error = configure(false, |_| {})
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/ready", || async { "status page" });
            });
        })
        .try_create()
        .unwrap_err();

    assert_eq!(
        error,
        StartupError::Routes(vec![
            "`GET /ready` can't be reached, since the health check answers `/ready`: give one of them another path"
                .to_owned()
        ])
    );
}

#[tokio::test]
async fn the_health_command_runs_every_check() {
    let app = configure(false, failing).create();

    app.command("health")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("search  ")
        .assert_error_output_contains("payments failed  ")
        .assert_error_output_contains("the payments API is down")
        .assert_error_output_contains("cache failed  ");

    let app = configure(false, |health| {
        health.check("search", || async {});
    })
    .create();

    app.command("health").await.assert_successful();
}

use std::sync::Mutex;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::container::Inject;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::middleware::HandlePrecognitiveRequests;
use laravel::http::{Created, IntoResponse, Next, NoContent, Request, Response, middleware};
use laravel::routing::{Router, Routing};
use laravel::session::Session;
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::validation::{Rule, Rules, Valid, Validate, ValidatesRequest};
use serde::Deserialize;
use serde_json::json;

use crate::support::{failure, received_cookie};

/// The handlers and middleware that ran, so a test can tell that a precognitive request skipped
/// the handler.
#[derive(Default)]
struct Ran(Mutex<Vec<String>>);

impl Ran {
    fn push(&self, name: impl Into<String>) {
        self.0.lock().unwrap().push(name.into());
    }
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct NewUser {
    #[validate(required, max_length(10))]
    name: String,
    #[validate(required, email)]
    email: String,
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct NewTeam {
    #[validate(required)]
    name: String,
    members: Vec<Member>,
}

#[derive(Debug, Deserialize, Validate)]
struct Member {
    #[validate(required, max_length(10))]
    name: String,
    #[validate(required, email)]
    email: String,
}

/// A username that the rules, not the declared ones, keep from being reserved.
#[derive(Debug, Deserialize, Validate)]
struct NewAccount {
    username: String,
    #[validate(required)]
    age: u8,
}

impl ValidatesRequest for NewAccount {
    async fn authorize(_: &Request) -> laravel::Result<bool> {
        Ok(true)
    }

    async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
        Ok(rules.field("username", [Rule::not_one_of(["admin"])]))
    }
}

#[derive(Debug, Deserialize, Validate)]
struct DeleteAccount {
    #[validate(required)]
    reason: String,
}

impl ValidatesRequest for DeleteAccount {
    async fn authorize(request: &Request) -> laravel::Result<bool> {
        Ok(request.header("x-owner").is_some())
    }
}

async fn store_user(ran: Inject<Ran>, Valid(user): Valid<NewUser>) -> Created<String> {
    ran.push("store_user");

    Created(user.name)
}

async fn store_team(ran: Inject<Ran>, Valid(team): Valid<NewTeam>) -> Created<usize> {
    ran.push("store_team");

    Created(team.members.len())
}

async fn store_account(ran: Inject<Ran>, Valid(account): Valid<NewAccount>) -> Created<String> {
    ran.push("store_account");

    Created(account.username)
}

async fn delete_account(ran: Inject<Ran>, Valid(_): Valid<DeleteAccount>) -> NoContent {
    ran.push("delete_account");

    NoContent
}

#[middleware]
async fn record_precognition(ran: Inject<Ran>, request: Request, next: Next) -> Response {
    ran.push(format!("precognitive: {}", request.is_precognitive()));

    next.run(request).await
}

/// An application with the routes that `routes` registers, outside the middleware groups, and whose
/// `Ran` lists what ran.
fn app(routes: impl FnOnce(&mut Router) + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_services(|app| {
            app.instance(Ran::default());
        })
        .with_routing(move |routing, _| {
            routing.routes(routes);
        })
        .create()
}

/// An application with an in-memory session, whose web routes `routes` registers.
fn web_app(routes: impl FnOnce(&mut Router) + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
            config.session.cookie = "test_session".to_owned();
        })
        .with_services(|app| {
            app.instance(Ran::default());
        })
        .with_routing(move |routing: &mut Routing, _| {
            routing.web(routes);
        })
        .create()
}

async fn ran(app: &Application) -> Vec<String> {
    app.resolve::<Ran>().await.0.lock().unwrap().clone()
}

/// The fields that a `422` JSON response names, in order.
fn invalid_fields(response: &TestResponse) -> Vec<String> {
    response.json()["errors"]
        .as_object()
        .expect("the response's field errors")
        .keys()
        .cloned()
        .collect()
}

fn varies(response: &TestResponse) -> Vec<&str> {
    response
        .headers()
        .get_all("vary")
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect()
}

#[tokio::test]
async fn valid_input_responds_without_running_the_handler() {
    let app = app(|route| {
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
    });

    app.post("/users")
        .with_precognition()
        .json(json!({ "name": "Taylor", "email": "taylor@example.com" }))
        .await
        .assert_successful_precognition()
        .assert_header("precognition", "true")
        .assert_header("vary", "Precognition");

    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn invalid_input_responds_with_the_field_errors() {
    let app = app(|route| {
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
    });

    let response = app
        .post("/users")
        .with_precognition()
        .json(json!({ "name": "Taylor Otwell, Esq.", "email": "taylor" }))
        .await;

    response
        .assert_unprocessable()
        .assert_header("precognition", "true")
        .assert_header_missing("precognition-success")
        .assert_exact_json(json!({
            "message": "The name field must not be greater than 10 characters. (and 1 more error)",
            "errors": {
                "name": ["The name field must not be greater than 10 characters."],
                "email": ["The email field must be a valid email address."],
            },
        }));
    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn ordinary_requests_run_the_handler() {
    let app = app(|route| {
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
        route.post("/members", store_user);
    });

    app.post("/users")
        .json(json!({ "name": "Taylor", "email": "taylor@example.com" }))
        .await
        .assert_created()
        .assert_header_missing("precognition")
        .assert_header("vary", "Precognition");
    app.post("/users")
        .header("precognition", "false")
        .json(json!({ "name": "Taylor", "email": "taylor" }))
        .await
        .assert_unprocessable()
        .assert_header_missing("precognition");
    app.post("/members")
        .with_precognition()
        .json(json!({ "name": "Abigail", "email": "abigail@example.com" }))
        .await
        .assert_created()
        .assert_header_missing("precognition")
        .assert_header_missing("vary");

    assert_eq!(ran(&app).await, ["store_user", "store_user"]);
}

#[tokio::test]
async fn handlers_without_arguments_are_skipped_too() {
    let app = app(|route| {
        route
            .get("/ping", |ran: Inject<Ran>| async move { ran.push("ping") })
            .middleware(HandlePrecognitiveRequests);
        route
            .get("/pong", |ran: Inject<Ran>, _: Request| async move { ran.push("pong") })
            .middleware(HandlePrecognitiveRequests);
    });

    app.get("/ping")
        .with_precognition()
        .await
        .assert_successful_precognition();
    app.get("/pong")
        .with_precognition()
        .await
        .assert_successful_precognition();

    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn the_client_names_the_fields_to_validate() {
    let app = app(|route| {
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
    });
    let validate_only = async |fields: &str| {
        app.post("/users")
            .with_precognition()
            .header("precognition-validate-only", fields)
            .json(json!({ "name": "Taylor Otwell, Esq.", "email": "taylor" }))
            .await
    };

    let response = validate_only("email").await;
    response.assert_unprocessable().assert_header("precognition", "true");
    assert_eq!(invalid_fields(&response), ["email"]);

    let response = validate_only("name,email").await;
    assert_eq!(invalid_fields(&response), ["name", "email"]);

    validate_only("nickname").await.assert_successful_precognition();
    validate_only(" email").await.assert_successful_precognition();
    validate_only("").await.assert_successful_precognition();
    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn a_named_field_passes_while_another_field_is_invalid() {
    let app = app(|route| {
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
    });

    app.post("/users")
        .with_precognition()
        .header("precognition-validate-only", "name")
        .json(json!({ "name": "Taylor" }))
        .await
        .assert_successful_precognition()
        .assert_header("precognition", "true");
    app.post("/users")
        .with_precognition()
        .header("precognition-validate-only", "name")
        .json(json!({ "name": "Taylor", "email": 42 }))
        .await
        .assert_successful_precognition();

    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn the_rules_check_a_named_field_while_another_field_is_missing() {
    let app = app(|route| {
        route
            .post("/accounts", store_account)
            .middleware(HandlePrecognitiveRequests);
    });

    let response = app
        .post("/accounts")
        .with_precognition()
        .header("precognition-validate-only", "username")
        .json(json!({ "username": "admin" }))
        .await;

    response.assert_unprocessable();
    assert_eq!(invalid_fields(&response), ["username"]);

    app.post("/accounts")
        .with_precognition()
        .header("precognition-validate-only", "username")
        .json(json!({ "username": "taylor", "age": "unknown" }))
        .await
        .assert_successful_precognition();
}

#[tokio::test]
async fn named_fields_match_nested_fields_and_wildcards() {
    let app = app(|route| {
        route.post("/teams", store_team).middleware(HandlePrecognitiveRequests);
    });
    let validate_only = async |fields: &str| {
        app.post("/teams")
            .with_precognition()
            .header("precognition-validate-only", fields)
            .json(json!({
                "members": [
                    { "name": 123, "email": "invalid" },
                    { "name": "Abigail", "email": "also-invalid" },
                ],
            }))
            .await
    };

    let response = validate_only("members.1.email").await;
    assert_eq!(invalid_fields(&response), ["members.1.email"]);

    let response = validate_only("members.*.email").await;
    assert_eq!(invalid_fields(&response), ["members.0.email", "members.1.email"]);

    let response = validate_only("name,members.*.*").await;
    assert_eq!(
        invalid_fields(&response),
        ["name", "members.0.name", "members.0.email", "members.1.email"]
    );

    validate_only("members.*").await.assert_successful_precognition();
    validate_only("member.*.email").await.assert_successful_precognition();
    validate_only("members.1.name").await.assert_successful_precognition();
    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn unauthorized_requests_are_forbidden() {
    let app = app(|route| {
        route
            .delete("/account", delete_account)
            .middleware(HandlePrecognitiveRequests);
    });

    app.delete("/account")
        .with_precognition()
        .json(json!({ "reason": "Moving on" }))
        .await
        .assert_forbidden()
        .assert_header("precognition", "true")
        .assert_header("vary", "Precognition")
        .assert_header_missing("precognition-success");
    app.delete("/account")
        .with_precognition()
        .header("precognition-validate-only", "reason")
        .header("x-owner", "1")
        .json(json!({ "reason": "Moving on" }))
        .await
        .assert_successful_precognition();

    assert!(ran(&app).await.is_empty());
}

#[tokio::test]
async fn middleware_after_it_see_precognitive_requests() {
    let app = app(|route| {
        route
            .post("/users", store_user)
            .middleware((HandlePrecognitiveRequests, record_precognition));
    });

    app.post("/users")
        .with_precognition()
        .json(json!({ "name": "Taylor", "email": "taylor@example.com" }))
        .await
        .assert_successful_precognition();
    app.post("/users")
        .json(json!({ "name": "Taylor", "email": "taylor@example.com" }))
        .await
        .assert_created();

    assert_eq!(
        ran(&app).await,
        ["precognitive: true", "precognitive: false", "store_user"]
    );
}

#[tokio::test]
async fn responses_from_middleware_keep_their_status() {
    #[middleware]
    async fn respond_early(_request: Request, _next: Next) -> Response {
        NoContent.into_response()
    }

    let app = app(|route| {
        route
            .post("/users", store_user)
            .middleware((HandlePrecognitiveRequests, respond_early));
    });

    let response = app.post("/users").with_precognition().await;

    response
        .assert_no_content()
        .assert_header("precognition", "true")
        .assert_header_missing("precognition-success");
    assert!(
        failure(|| {
            response.assert_successful_precognition();
        })
        .contains("expected the `precognition-success` header to be `true`, but it's missing")
    );
}

#[tokio::test]
async fn the_vary_header_keeps_the_responses_own() {
    let app = app(|route| {
        route
            .get("/greeting", || async { "Hello".with_header("vary", "Accept-Language") })
            .middleware(HandlePrecognitiveRequests);
    });

    let response = app.get("/greeting").await;

    response.assert_ok();
    assert_eq!(varies(&response), ["Accept-Language", "Precognition"]);
}

#[tokio::test]
async fn precognitive_requests_leave_the_session_as_it_was() {
    let app = web_app(|route| {
        route.get("/first", || async { "first" });
        route
            .get("/check", || async { "check" })
            .middleware(HandlePrecognitiveRequests);
        route.post("/status", |session: Session| async move {
            session.flash("status", "Saved!");
        });
        route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
        route.get("/session", |session: Session| async move {
            json!({
                "previous": session.previous_url(),
                "status": session.get::<String>("status"),
            })
            .to_string()
        });
    });

    let first = app.get("/first").await;
    let check = app.get("/check").with_precognition().with_cookies_from(&first).await;
    check.assert_successful_precognition();
    assert_eq!(received_cookie(&check, "test_session"), None);
    app.get("/session")
        .with_cookies_from(&first)
        .await
        .assert_exact_json(json!({ "previous": "http://localhost/first", "status": null }));

    let flashed = app.post("/status").await;
    app.post("/users")
        .with_precognition()
        .with_cookies_from(&flashed)
        .json(json!({ "name": "Taylor", "email": "taylor@example.com" }))
        .await
        .assert_successful_precognition();
    app.get("/session")
        .with_cookies_from(&flashed)
        .await
        .assert_json_path("status", "Saved!");
}

#[cfg(feature = "inertia")]
mod inertia {
    use laravel::inertia::{self, Inertia, Page, props};

    use super::*;

    struct HandleInertiaRequests;

    impl inertia::Middleware for HandleInertiaRequests {
        fn version(&self) -> Option<String> {
            Some("1".to_owned())
        }
    }

    async fn create(inertia: Inertia) -> Page {
        inertia.render("Users/Create", props! {})
    }

    fn app() -> Application {
        Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.session.driver = Driver::Memory;
            })
            .with_services(|app| {
                app.instance(Ran::default());
            })
            .with_middleware(|middleware, _| {
                middleware.web(|web| {
                    web.append(inertia::middleware(HandleInertiaRequests));
                });
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route.get("/users/create", create);
                    route.post("/users", store_user).middleware(HandlePrecognitiveRequests);
                });
            })
            .create()
    }

    /// A request as Inertia's `useForm` sends it to validate a form with Precognition.
    fn validate(app: &Application, fields: &str, input: serde_json::Value) -> laravel::testing::TestRequest {
        app.post("/users")
            .with_precognition()
            .header("precognition-validate-only", fields)
            .header("x-requested-with", "XMLHttpRequest")
            .json(input)
    }

    #[tokio::test]
    async fn inertia_forms_validate_with_precognition() {
        let app = app();
        let page = app.get("/users/create").await;

        let response = validate(&app, "email", json!({ "name": "", "email": "taylor" }))
            .with_cookies_from(&page)
            .await;
        response
            .assert_unprocessable()
            .assert_header("precognition", "true")
            .assert_json_path("errors.email", ["The email field must be a valid email address."]);
        assert_eq!(invalid_fields(&response), ["email"]);
        assert!(varies(&response).contains(&"Precognition"));

        validate(
            &app,
            "name,email",
            json!({ "name": "Taylor", "email": "taylor@example.com" }),
        )
        .with_cookies_from(&page)
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_successful_precognition()
        .assert_header("precognition", "true");

        assert!(ran(&app).await.is_empty());
    }

    #[tokio::test]
    async fn inertia_visits_submit_the_form_as_before() {
        let app = app();

        let response = app
            .post("/users")
            .header("x-inertia", "true")
            .header("x-inertia-version", "1")
            .from("/users/create")
            .json(json!({ "name": "Taylor", "email": "taylor" }))
            .header("accept", "text/html, application/xhtml+xml")
            .await;

        response
            .assert_redirect_to("/users/create")
            .assert_header_missing("precognition")
            .assert_invalid(&["email"]);
        assert!(varies(&response).contains(&"Precognition"));

        assert!(ran(&app).await.is_empty());
    }
}

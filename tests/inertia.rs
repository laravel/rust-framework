#![cfg(feature = "inertia")]

use crate::support::received_cookie;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::{IntoResponse, Request, ResponseExt};
use laravel::inertia::{self, HttpResponse, Inertia, Props, Response, ValidationErrors, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    fn version(&self) -> Option<String> {
        Some("1".to_owned())
    }

    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        Ok(props! { "appName" => laravel::config().app.name.clone(), "path" => request.path().to_owned() })
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}

async fn home(inertia: Inertia) -> Response {
    inertia.render("Home", props! { "greeting" => "Hello" })
}

async fn store(inertia: Inertia) -> HttpResponse {
    inertia.flash("toast", "Saved!");
    inertia.back_with_errors(ValidationErrors::new().with("name", "Required."))
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.name = "Test".to_owned();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
            config.session.cookie = "test_session".to_owned();
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", home);
                route.post("/", store);
                route.inertia("/about", "About");
                route.get("/headed", |inertia: Inertia| async move {
                    inertia
                        .render("Home", props! { "greeting" => "Hello" })
                        .with_header("x-page", "home")
                        .encrypt_history(true)
                });
                route.get("/cookies", |inertia: Inertia| async move {
                    inertia
                        .render("Home", props! { "greeting" => "Hello" })
                        .with_cookie(("theme", "dark"))
                        .without_cookie("tour")
                });
                route.get("/theme", |request: Request| async move {
                    request.cookie("theme").unwrap_or_default()
                });
                route.get("/admin", || async {
                    Err::<(), _>(laravel::abort_with(403, "Admins only."))
                });
                route.get("/stats/missing", |inertia: Inertia| async move {
                    let stats = inertia::try_lazy(|| async { Err::<u32, _>(laravel::abort(404)) });

                    inertia.render("Stats", props! { "stats" => stats })
                });
                route.get("/explode", || async {
                    panic!("the handler failed");
                    #[expect(unreachable_code, reason = "the handler's response type")]
                    "unreachable"
                });
                route.get("/stats/declined", |inertia: Inertia| async move {
                    inertia.render("Stats", props! { "stats" => inertia::try_lazy(charge) })
                });
                route.get("/helpers/render", || async {
                    inertia::render("Home", props! { "greeting" => "Hi" })
                });
                route.post("/helpers/flash", || async {
                    inertia::flash("toast", "Saved with a helper!")?;
                    Ok::<_, laravel::Error>(laravel::http::Redirect::back())
                });
                route.post("/helpers/flash/unserializable", || async {
                    let positions = std::collections::HashMap::from([((1, 2), "a")]);
                    inertia::flash("positions", positions)?;
                    Ok::<_, laravel::Error>(laravel::http::Redirect::back())
                });
                route.post("/profile", || async {
                    laravel::http::Redirect::to("/status").with("status", "Profile saved!")
                });
                route.get("/status", |inertia: Inertia, request: Request| async move {
                    let status = request.session()?.get::<String>("status");
                    Ok::<_, laravel::Error>(inertia.render("Status", props! { "status" => status }))
                });
                route.get("/helpers/location", || async {
                    inertia::location("https://example.com/pay")
                });
            });
            routing.api(|route: &mut Router| {
                route.get("/helpers/render", || async { inertia::render("Home", Props::new()) });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .create()
}

#[tokio::test]
async fn renders_pages_with_shared_props() {
    let response = app()
        .get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await;

    response
        .assert_ok()
        .assert_header("x-inertia", "true")
        .assert_inertia()
        .component("Home")
        .equals("greeting", "Hello")
        .equals("appName", "Test")
        .equals("path", "/");
}

#[tokio::test]
async fn inertia_routes_render_a_page_with_only_the_shared_props() {
    let app = app();

    app.get("/about")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_ok()
        .assert_inertia()
        .component("About")
        .equals("appName", "Test")
        .equals("path", "/about")
        .missing("greeting");
    app.post("/about").await.assert_method_not_allowed();

    use laravel::testing::MakesConsoleRequests;
    app.command("route:list")
        .await
        .assert_successful()
        .assert_output_contains("inertia About");
}

#[tokio::test]
async fn outdated_assets_reload_the_page() {
    app()
        .get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", "old")
        .await
        .assert_status(409)
        .assert_header("x-inertia-location", "http://localhost/");
}

#[tokio::test]
async fn session_flash_data_survives_an_outdated_assets_reload() {
    let app = app();
    let saved = app.post("/profile").header("x-inertia", "true").await;
    let reload = app
        .get("/status")
        .header("x-inertia", "true")
        .header("x-inertia-version", "old")
        .with_cookies_from(&saved)
        .await;
    reload.assert_status(409);

    app.get("/status")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .with_cookies_from(&reload)
        .await
        .assert_inertia()
        .equals("status", "Profile saved!");
}

#[tokio::test]
async fn failed_submissions_redirect_back() {
    app()
        .post("/")
        .header("x-inertia", "true")
        .header("referer", "/")
        .await
        .assert_redirect_to("/");
}

#[tokio::test]
async fn flash_data_and_errors_survive_a_redirect_through_the_session() {
    let app = app();
    let response = app.post("/").header("x-inertia", "true").header("referer", "/").await;

    app.get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .equals("errors", serde_json::json!({ "name": "Required." }))
        .flash("toast", "Saved!");
}

#[tokio::test]
async fn errors_render_as_the_error_page() {
    app()
        .get("/admin")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_status(403)
        .assert_inertia()
        .component("Error")
        .equals("status", 403)
        .equals("message", "Admins only.")
        .equals("appName", "Test");
}

#[tokio::test]
async fn unrelated_headers_do_not_override_the_configured_error_page() {
    app()
        .get("/admin")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .header("hx-request", "true")
        .await
        .assert_status(403)
        .assert_inertia()
        .component("Error")
        .equals("status", 403)
        .equals("message", "Admins only.");
}

#[tokio::test]
async fn a_failing_prop_renders_as_any_error_does() {
    app()
        .get("/stats/missing")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_not_found()
        .assert_nothing_reported()
        .assert_inertia()
        .component("Error")
        .equals("status", 404);

    app()
        .get("/stats/declined")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_server_error()
        .assert_reported::<CardDeclined>()
        .assert_inertia()
        .component("Error")
        .equals("status", 500);
}

#[tokio::test]
async fn panics_render_as_the_error_page() {
    app()
        .get("/explode")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_server_error()
        .assert_inertia()
        .component("Error")
        .equals("status", 500)
        .equals("appName", "Test");
}

#[derive(Debug, thiserror::Error)]
#[error("Your card was declined")]
struct CardDeclined {
    code: &'static str,
}

async fn charge() -> laravel::Result<&'static str> {
    Err(CardDeclined {
        code: "insufficient_funds",
    })?
}

/// Renders a declined card as JSON where it's expected, and as an Inertia
/// page otherwise.
fn billing_app() -> Application {
    app_with(|routing| {
        routing.web(|route: &mut Router| {
            route.post("/checkout", charge);
        });
        routing.api(|route: &mut Router| {
            route.post("/charges", charge);
        });
    })
}

fn app_with(routes: impl FnOnce(&mut laravel::foundation::Routing) + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.name = "Test".to_owned();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| routes(routing))
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_exceptions(|exceptions, _| {
            exceptions
                .status::<CardDeclined>(402)
                .render(|error: &CardDeclined, request, status| {
                    if request.expects_json() {
                        let body = serde_json::json!({ "message": error.to_string(), "code": error.code });

                        return Some((status, laravel::http::Json(body)).into_response());
                    }

                    let page = request
                        .inertia()?
                        .render("Billing/CardDeclined", props! { "code" => error.code });

                    Some((status, page).into_response())
                });
        })
        .create()
}

#[tokio::test]
async fn renderers_render_errors_as_inertia_pages() {
    billing_app()
        .post("/checkout")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_status(402)
        .assert_inertia()
        .component("Billing/CardDeclined")
        .equals("code", "insufficient_funds")
        .equals("appName", "Test");
}

#[tokio::test]
async fn renderers_render_json_for_json_requests_and_api_routes() {
    let expected = serde_json::json!({ "message": "Your card was declined", "code": "insufficient_funds" });

    billing_app()
        .post("/checkout")
        .header("accept", "application/json")
        .await
        .assert_status(402)
        .assert_json(expected.clone());

    billing_app()
        .post("/api/charges")
        .await
        .assert_status(402)
        .assert_json(expected);
}

#[tokio::test]
async fn errors_still_render_as_json_for_json_requests() {
    app()
        .get("/admin")
        .header("accept", "application/json")
        .await
        .assert_status(403)
        .assert_json(serde_json::json!({ "message": "Admins only." }));
}

#[tokio::test]
async fn inertia_visits_keep_the_pages_headers() {
    let app = app();

    app.get("/headed")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_ok()
        .assert_header("x-page", "home");
}

#[tokio::test]
async fn inertia_pages_keep_response_cookies_when_the_placeholder_is_finished() {
    let app = app();
    let response = app
        .get("/cookies")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await;
    response
        .assert_ok()
        .assert_inertia()
        .component("Home")
        .equals("greeting", "Hello");
    let theme = received_cookie(&response, "theme").expect("the page carries its cookie");
    assert_ne!(theme, "dark");
    app.get("/theme").with_cookies_from(&response).await.assert_see("dark");
    assert!(response.headers().get_all("set-cookie").iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|value| value.starts_with("tour=") && value.contains("Max-Age=0"))
    }));
}

/// Shares asynchronously, fails on some paths, and shares a session value both eagerly and lazily.
struct FallibleSharing;

impl inertia::Middleware for FallibleSharing {
    fn version(&self) -> Option<String> {
        Some("1".to_owned())
    }

    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        tokio::task::yield_now().await;
        match request.path() {
            "/share/forbidden" => return Err(laravel::abort_with(403, "Banned.")),
            "/share/declined" => Err(CardDeclined { code: "expired_card" })?,
            _ => {}
        }
        let session = request.session()?.clone();

        Ok(props! {
            "eagerCount" => session.get::<Vec<String>>("cart").unwrap_or_default().len(),
            "lazyCount" => inertia::lazy(move || async move {
                session.get::<Vec<String>>("cart").unwrap_or_default().len()
            }),
        })
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}

fn sharing_app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/cart", |inertia: Inertia, request: Request| async move {
                    request.session()?.put("cart", ["Tea"]);
                    Ok::<_, laravel::Error>(inertia.render("Cart", Props::new()))
                });
                route.get("/share/{reason}", home);
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(FallibleSharing));
            });
        })
        .create()
}

#[tokio::test]
async fn lazy_shared_props_see_what_the_handler_stored() {
    sharing_app()
        .get("/cart")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_ok()
        .assert_inertia()
        .equals("eagerCount", 0)
        .equals("lazyCount", 1);
}

#[tokio::test]
async fn failing_to_share_fails_the_request_with_the_plain_error_page() {
    sharing_app()
        .get("/share/forbidden")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_status(403)
        .assert_header_missing("x-inertia")
        .assert_see("Banned.")
        .assert_nothing_reported();

    sharing_app()
        .get("/share/declined")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_server_error()
        .assert_header_missing("x-inertia")
        .assert_reported::<CardDeclined>();
}

#[tokio::test]
async fn helpers_render_flash_and_redirect_through_the_requests_inertia() {
    let app = app();

    app.get("/helpers/render")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_ok()
        .assert_inertia()
        .component("Home")
        .equals("greeting", "Hi")
        .equals("appName", "Test");

    let flashed = app
        .post("/helpers/flash")
        .header("x-inertia", "true")
        .header("referer", "/")
        .await;
    flashed.assert_redirect_to("/");
    app.get("/")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .with_cookies_from(&flashed)
        .await
        .assert_inertia()
        .flash("toast", "Saved with a helper!");

    app.get("/helpers/location")
        .header("x-inertia", "true")
        .header("x-inertia-version", "1")
        .await
        .assert_status(409)
        .assert_header("x-inertia-location", "https://example.com/pay");
}

#[tokio::test]
async fn flash_data_that_cant_be_serialized_fails_the_request() {
    let response = app()
        .post("/helpers/flash/unserializable")
        .header("x-inertia", "true")
        .header("referer", "/")
        .await;

    response.assert_server_error();
    let error = response.error().expect("the request failed").to_string();
    assert!(
        error.contains("The Inertia flash data `positions` can't be serialized"),
        "{error}"
    );
}

#[tokio::test]
async fn helpers_fail_on_routes_without_inertia() {
    let response = app().get("/api/helpers/render").await;

    response.assert_server_error();
    let error = response.error().expect("the request failed").to_string();
    assert!(
        error.contains("`laravel::inertia::render()` needs Inertia's middleware"),
        "{error}"
    );
}

//! htmx: reading its requests, fragments, redirects, `Vary`, its response
//! headers, out-of-band swaps and form errors.

#![cfg(feature = "minijinja")]

use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::htmx::{self, Htmx};
use laravel::http::ResponseExt;
use laravel::http::StatusCode;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::InvalidInput;
use laravel::view::{Html, View, data, view};
use laravel::{Application, Redirect};

use crate::support;

use support::{TempDir, WithDir};

const TASKS: &str = r#"<h1>Tasks</h1><ul id="list">{% block list %}{% for task in tasks %}<li>{{ task }}</li>{% endfor %}{% endblock %}</ul><span id="count">{% block count %}{{ tasks|length }}{% endblock %}</span>"#;

const FORM: &str = r#"{% block form %}<form><input name="email" value="{{ email }}">{% if errors.email %}<p class="error">{{ errors.email[0] }}</p>{% endif %}</form>{% endblock %}"#;

fn root() -> TempDir {
    TempDir::with_files(
        "htmx",
        &[
            ("resources/views/tasks.html", TASKS),
            ("resources/views/form.html", FORM),
            ("resources/views/head.html", "{{ htmx_config() }}"),
        ],
    )
}

fn tasks() -> Vec<&'static str> {
    vec!["Write docs", "Ship it"]
}

async fn index(htmx: Htmx) -> View {
    view("tasks", data! { tasks => tasks() }).fragment_if(htmx.is_targeting("list"), "list")
}

async fn targeted(htmx: Htmx) -> View {
    view("tasks", data! { tasks => tasks() }).fragment_if(htmx.is_targeting("list"), "list")
}

async fn store() -> View {
    view("tasks", data! { tasks => tasks() })
        .fragment("list")
        .with_oob("#count", view("tasks", data! { tasks => tasks() }).fragment("count"))
        .with_oob("beforeend:#log", Html::raw("<li>Added</li>"))
}

async fn signup(request: laravel::Request) -> (StatusCode, View) {
    let email = request.string("email").unwrap_or_default().to_owned();
    if email.contains('@') {
        return (StatusCode::OK, view("form", data! { email }).fragment("form"));
    }

    let errors = InvalidInput::new().with("email", "The email must be an email address.");
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        view("form", data! { email }).with_errors(&errors).fragment("form"),
    )
}

fn app(debug: bool) -> WithDir {
    let root = root();
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", if debug { "true" } else { "false" }),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/tasks", index);
                route.get("/tasks/store", store);
                route.get("/tasks/targeted", targeted);
                route.get("/signup", signup);
                route.get("/plain", || async { view("tasks", data! { tasks => tasks() }) });
                route.get("/rename", |htmx: Htmx| async move {
                    format!("{:?} {:?}", htmx.prompt(), htmx.current_url())
                });
                route.get("/saved", || async { Redirect::to("/tasks") });
                route.get("/redirect-with-body", || async {
                    (StatusCode::TEMPORARY_REDIRECT, "redirect body").with_header("location", "/tasks")
                });
                route.get("/saved-to-route", || async { Redirect::route(index, ()) });
                route.get("/redirected-to-route", || async {
                    laravel::url::route(index, ()).map(htmx::redirect)
                });
                route.get("/request-type", |request: laravel::Request| async move {
                    if request.htmx() { "htmx" } else { "browser" }
                });
                route.get("/optional", |htmx: Option<Htmx>| async move {
                    if htmx.is_some() { "htmx" } else { "browser" }
                });
                route.get("/head", || async { view("head", ()) });
                route.get("/headers", || async {
                    "ok".with_hx_trigger("saved")
                        .with_hx_trigger_detail("toast", "Saved!")
                        .with_hx_retarget("#main")
                        .with_hx_reswap("outerHTML")
                        .with_hx_push_url("false")
                });
                route.get("/location", || async { htmx::location("/tasks") });
                route.get("/location-to-route", || async {
                    htmx::Location::route(index, ()).map(|location| location.target("#main"))
                });
                route.get("/location-options", || async {
                    htmx::location("/tasks").target("#main").swap("outerHTML")
                });
                route.get("/refresh", || async {
                    htmx::refresh().with_hx_trigger_after_settle("done")
                });
                route.get("/accents", || async {
                    "".with_hx_trigger_detail("toast", "Tâche ajoutée — 🚀")
                        .with_hx_push_url("/tâches")
                });
                route.get("/saved-and-told", || async {
                    htmx::redirect("/tasks")
                        .with_hx_trigger("saved")
                        .with("status", "Saved!")
                });
                route.get("/retargeted", || async {
                    view("tasks", data! { tasks => tasks() })
                        .with_hx_retarget("#main")
                        .fragment("list")
                });
                route.get("/located", || async {
                    htmx::location("/tasks")
                        .with_hx_trigger("saved")
                        .with("status", "Saved!")
                        .select("#list")
                        .with_header("x-saved", "1")
                });
                route.get("/located-badly", || async {
                    let values = std::collections::HashMap::from([((1, 2), "not JSON")]);
                    htmx::location("/tasks").values(values)
                });
                route.get("/redirected", || async { htmx::redirect("/tasks") });
                route.get("/events", || async {
                    "".with_hx_trigger("a")
                        .with_hx_trigger("b")
                        .with_hx_trigger_after_swap("c")
                        .with_hx_trigger_detail("toast", "Done")
                        .with_hx_trigger("d")
                });
                route.get("/bad-selector", || async { "".with_hx_retarget("#a\nb") });
                route.get("/accented-redirect", || async { htmx::redirect("/tâches") });
                route.get("/unserializable", || async {
                    let detail = std::collections::HashMap::from([((1, 2), "a map with keys JSON can't have")]);
                    "".with_hx_trigger_detail("toast", detail)
                });
                route.get("/selectors", || async {
                    view("tasks", data! { tasks => tasks() })
                        .fragment("list")
                        .with_oob("#list li:first-child", Html::raw("First"))
                });
                route.get("/replace-count", || async {
                    view("tasks", data! { tasks => tasks() })
                        .fragment("list")
                        .with_oob("outerHTML:#count", Html::raw(r#"<span id="count">3</span>"#))
                });
            });
        })
        .create();

    WithDir::new(app, root)
}

fn vary(response: &laravel::testing::TestResponse) -> Vec<String> {
    response
        .headers()
        .get_all("vary")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn htmx_requests_get_fragments_and_everything_else_the_page() {
    let app = app(false);

    app.get("/tasks")
        .await
        .assert_ok()
        .assert_view_is("tasks")
        .assert_see("<h1>Tasks</h1>");
    app.get("/tasks")
        .htmx_target("list")
        .await
        .assert_fragment_is("list")
        .assert_dont_see("<h1>")
        .assert_see("<li>Write docs</li>");
    app.get("/tasks").htmx_boosted().await.assert_see("<h1>Tasks</h1>");
    app.get("/tasks")
        .htmx()
        .header("hx-history-restore-request", "true")
        .await
        .assert_see("<h1>Tasks</h1>");
}

#[tokio::test]
async fn fragments_go_to_requests_that_target_them() {
    let app = app(false);

    app.get("/tasks/targeted")
        .htmx_target("list")
        .await
        .assert_fragment_is("list");
    // Requests that load the page, whatever made them, get the page: an
    // HX-Location or a swap into the body has no target, or another.
    for response in [
        app.get("/tasks/targeted").await,
        app.get("/tasks/targeted").htmx().await,
        app.get("/tasks/targeted").htmx_boosted().await,
        app.get("/tasks/targeted").htmx_target("main").await,
    ] {
        response.assert_see("<h1>Tasks</h1>");
    }
    assert_eq!(vary(&app.get("/tasks/targeted").await), ["HX-Target"]);
}

#[tokio::test]
async fn responses_vary_on_the_htmx_headers_they_read() {
    let app = app(false);

    assert_eq!(vary(&app.get("/tasks").await), ["HX-Target"]);
    assert!(vary(&app.get("/plain").htmx().await).is_empty());
    assert_eq!(vary(&app.get("/rename").htmx().await), ["HX-Current-URL", "HX-Prompt"]);
}

#[tokio::test]
async fn ordinary_redirects_keep_native_http_semantics() {
    let app = app(false);

    for response in [
        app.get("/saved").await,
        app.get("/saved").htmx().await,
        app.get("/saved").htmx_boosted().await,
        app.get("/saved")
            .htmx()
            .header("hx-history-restore-request", "true")
            .await,
    ] {
        response
            .assert_status(302)
            .assert_header("location", "/tasks")
            .assert_header_missing("hx-redirect");
        assert!(vary(&response).is_empty());
    }
    app.get("/saved-to-route")
        .htmx()
        .await
        .assert_redirect_to_route(index, ());
    let response = app.get("/redirect-with-body").htmx().await;
    response
        .assert_status(307)
        .assert_header("location", "/tasks")
        .assert_header_missing("hx-redirect");
    assert_eq!(response.text(), "redirect body");
}

#[tokio::test]
async fn request_htmx_is_a_boolean_and_optional_extraction_tracks_vary() {
    let app = app(false);
    for path in ["/request-type", "/optional"] {
        for (value, expected) in [(None, "browser"), (Some("false"), "browser"), (Some("true"), "htmx")] {
            let mut request = app.get(path);
            if let Some(value) = value {
                request = request.header("hx-request", value);
            }
            let response = request.await;
            assert_eq!(response.assert_ok().text(), expected);
            assert_eq!(vary(&response), ["HX-Request"]);
        }
    }
}

#[tokio::test]
async fn htmx_redirects_match_paths_urls_and_routes() {
    let app = app(false);

    // A redirect to a route is to its full URL, which a path matches too.
    app.get("/redirected-to-route")
        .htmx()
        .await
        .assert_hx_redirect("http://localhost/tasks")
        .assert_hx_redirect("/tasks")
        .assert_hx_redirect_to_route(index, ());
    app.get("/redirected")
        .htmx()
        .await
        .assert_hx_redirect_to_route(index, ());
}

#[tokio::test]
#[should_panic(expected = "unexpected `HX-Redirect`")]
async fn htmx_redirects_elsewhere_fail_the_assertion() {
    app(false)
        .get("/redirected")
        .htmx()
        .await
        .assert_hx_redirect("/elsewhere");
}

#[tokio::test]
#[should_panic(expected = "expected `HX-Redirect` to `/tasks`, but there's none")]
async fn missing_htmx_redirects_fail_the_assertion() {
    app(false).get("/saved").await.assert_hx_redirect("/tasks");
}

#[tokio::test]
async fn response_headers_steer_htmx() {
    let app = app(false);

    app.get("/headers")
        .await
        .assert_header("hx-trigger", r#"{"saved":null,"toast":"Saved!"}"#)
        .assert_hx_trigger("toast")
        .assert_header("hx-retarget", "#main")
        .assert_header("hx-reswap", "outerHTML")
        .assert_header("hx-push-url", "false");
    app.get("/location")
        .await
        .assert_header("hx-location", "/tasks")
        .assert_hx_location("/tasks");
    app.get("/location-options")
        .await
        .assert_header(
            "hx-location",
            r##"{"target":"#main","swap":"outerHTML","path":"/tasks"}"##,
        )
        .assert_hx_location("/tasks");
    app.get("/refresh")
        .await
        .assert_header("hx-refresh", "true")
        .assert_header("hx-trigger-after-settle", "done")
        .assert_hx_trigger("done");
}

#[tokio::test]
async fn locations_are_asserted_by_path_url_or_route() {
    let app = app(false);

    app.get("/location-to-route")
        .await
        .assert_hx_location("/tasks")
        .assert_hx_location("http://localhost/tasks")
        .assert_hx_location_to_route(index, ());
    app.get("/location")
        .await
        .assert_hx_location("http://localhost/tasks")
        .assert_hx_location_to_route(index, ());
}

#[tokio::test]
#[should_panic(expected = "expected `HX-Location` to load `/elsewhere`, but it's `/tasks`")]
async fn locations_elsewhere_fail_the_assertion() {
    app(false).get("/location").await.assert_hx_location("/elsewhere");
}

#[tokio::test]
#[should_panic(expected = "expected `HX-Location` to load `/tasks`, but there's none")]
async fn missing_locations_fail_the_assertion() {
    app(false).get("/tasks").await.assert_hx_location("/tasks");
}

#[tokio::test]
async fn text_beyond_ascii_reaches_htmx_intact() {
    let app = app(false);

    // htmx reads headers as Latin-1, so JSON is escaped and URLs encoded.
    app.get("/accents")
        .await
        .assert_header(
            "hx-trigger",
            r#"{"toast":"T\u00e2che ajout\u00e9e \u2014 \ud83d\ude80"}"#,
        )
        .assert_header("hx-push-url", "/t%C3%A2ches");
    app.get("/accented-redirect")
        .htmx()
        .await
        .assert_hx_redirect("/t%C3%A2ches");
}

#[tokio::test]
async fn header_values_that_cant_be_serialized_fail_the_response() {
    app(false)
        .get("/unserializable")
        .await
        .assert_status(500)
        .assert_header_missing("hx-trigger");
}

#[tokio::test]
async fn out_of_band_content_follows_the_fragment() {
    let html = app(false).get("/tasks/store").htmx().await.assert_ok().text();

    assert_eq!(
        html,
        concat!(
            "<li>Write docs</li><li>Ship it</li>",
            r##"<div hx-swap-oob="innerHTML:#count">2</div>"##,
            r##"<div hx-swap-oob="beforeend:#log"><li>Added</li></div>"##,
        )
    );
}

#[tokio::test]
async fn out_of_band_targets_may_be_selectors_with_colons() {
    app(false)
        .get("/selectors")
        .await
        .assert_see(r#"<div hx-swap-oob="innerHTML:#list li:first-child">First</div>"#);
}

#[tokio::test]
async fn outer_html_out_of_band_content_marks_its_transport_wrapper() {
    let html = app(false).get("/replace-count").htmx().await.assert_ok().text();

    assert_eq!(
        html,
        concat!(
            "<li>Write docs</li><li>Ship it</li>",
            r##"<div data-laravel-oob hx-swap-oob="outerHTML:#count"><span id="count">3</span></div>"##,
        )
    );
}

#[tokio::test]
async fn invalid_forms_are_rendered_with_their_errors() {
    let app = app(false);

    app.get("/signup?email=taylor")
        .htmx()
        .await
        .assert_status(422)
        .assert_see(r#"value="taylor""#)
        .assert_see(r#"<p class="error">The email must be an email address.</p>"#);
    // Every view has an `errors`, so checking a field's needs no guard.
    app.get("/signup?email=taylor@example.com")
        .htmx()
        .await
        .assert_ok()
        .assert_dont_see("error");
}

#[tokio::test]
async fn htmx_is_configured_to_swap_invalid_forms_and_show_error_pages() {
    let production = app(false).get("/head").await.text();
    let debug = app(true).get("/head").await.text();

    assert!(
        production.starts_with(r#"<meta name="htmx-config" content="{&quot;historyRestoreAsHxRequest&quot;:false"#),
        "{production}"
    );
    assert!(
        production.contains("{&quot;code&quot;:&quot;422&quot;,&quot;swap&quot;:true}"),
        "{production}"
    );
    assert!(
        production.contains("{&quot;code&quot;:&quot;[45]..&quot;,&quot;swap&quot;:false,&quot;error&quot;:true}"),
        "{production}"
    );
    // Error pages open in a dialog, or replace the page after a boosted link.
    assert!(production.contains(r#"<script>"#) && production.contains("laravel:error"));
    // The CSRF token is sent from the cookie, as Axios sends it.
    assert!(production.contains(r#"event.detail.headers["X-XSRF-TOKEN"]"#));
    // outerHTML swaps use the content, not with_oob's transport wrapper.
    assert!(production.contains("htmx:oobBeforeSwap"));
    assert!(production.contains("fragment.replaceChildren(...wrapper.childNodes)"));
    // Indicator styles are the page's, so head-support's merge keeps them.
    assert!(
        production.contains("&quot;includeIndicatorStyles&quot;:false"),
        "{production}"
    );
    assert!(
        production.contains("<style>.htmx-indicator{opacity:0;visibility:hidden}"),
        "{production}"
    );
    assert_eq!(debug, production);
}

#[tokio::test]
async fn htmx_headers_chain_with_a_responses_own_methods_in_any_order() {
    let app = app(false);

    app.get("/saved-and-told")
        .htmx()
        .await
        .assert_hx_redirect("/tasks")
        .assert_hx_trigger("saved")
        .assert_session_has("status", "Saved!");
    app.get("/retargeted")
        .htmx()
        .await
        .assert_fragment_is("list")
        .assert_header("hx-retarget", "#main");
}

#[tokio::test]
async fn locations_steer_htmx_with_flash_data_and_headers() {
    let app = app(false);

    app.get("/located")
        .htmx()
        .await
        .assert_ok()
        .assert_header("hx-location", r##"{"select":"#list","path":"/tasks"}"##)
        .assert_hx_location("/tasks")
        .assert_hx_trigger("saved")
        .assert_header("x-saved", "1")
        .assert_session_has("status", "Saved!");
    app.get("/located-badly")
        .await
        .assert_status(500)
        .assert_header_missing("hx-location");
    app.get("/redirected").await.assert_ok().assert_hx_redirect("/tasks");
}

#[tokio::test]
async fn trigger_events_add_up_by_timing() {
    let response = app(false).get("/events").await;

    response
        .assert_header("hx-trigger", r#"{"a":null,"b":null,"toast":"Done","d":null}"#)
        .assert_header("hx-trigger-after-swap", "c");
}

#[tokio::test]
async fn header_values_htmx_cant_take_fail_the_response() {
    app(false)
        .get("/bad-selector")
        .await
        .assert_status(500)
        .assert_header_missing("hx-retarget");
}

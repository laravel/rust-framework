use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Json;
#[cfg(feature = "minijinja")]
use laravel::http::StatusCode;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{InvalidInput, Rule, Rules, Valid, Validate};
use laravel::{Application, Redirect, Request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize, Serialize, Validate)]
struct NewUser {
    #[validate(required, max_length = 5)]
    name: String,
    #[validate(required)]
    email: String,
    nickname: Option<String>,
}

async fn store(Valid(user): Valid<NewUser>) -> Json<NewUser> {
    Json(user)
}

async fn manual(request: Request) -> laravel::Result<Redirect> {
    let _: NewUser = request.validate().await?;
    Ok(Redirect::to("/done"))
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/users", store);
                route.get("/users", store);
                route.post("/manual", manual);
            });
            routing.web(|route: &mut Router| {
                route.post("/users", store);
                route.post("/manual", manual);
                route.get("/form", |request: Request| async move {
                    Json(json!({
                        "errors": request.session().unwrap().get::<Value>("errors"),
                        "old": request.old("name"),
                    }))
                });
                route.post("/custom", || async {
                    Redirect::back().with_errors(InvalidInput::new().with("name", "Already used."))
                });
            });
        })
        .create()
}

#[tokio::test]
async fn typed_input_normalizes_and_accepts_unicode_and_nullable_fields() {
    app()
        .post("/api/users")
        .json(&json!({ "name": " ééééé ", "email": " hi ", "nickname": " " }))
        .await
        .assert_ok()
        .assert_valid(&[])
        .assert_json(json!({ "name": "ééééé", "email": "hi", "nickname": null }));
}

#[tokio::test]
async fn query_and_form_input_use_the_same_typed_rules() {
    let app = app();
    app.get("/api/users?name=Alice&email=alice&nickname=")
        .await
        .assert_ok()
        .assert_json(json!({ "name": "Alice", "email": "alice", "nickname": null }));
    app.post("/api/users")
        .form(&[("name", "Alice"), ("email", "alice")])
        .await
        .assert_ok()
        .assert_valid(&[]);
}

#[derive(Debug, Deserialize, Validate)]
#[expect(dead_code, reason = "only validation is exercised")]
struct RequiredOption {
    #[validate(required, max_length = 2)]
    value: Option<String>,
}

#[tokio::test]
async fn required_overrides_inferred_nullable_input() {
    for body in [json!({}), json!({ "value": null }), json!({ "value": "" })] {
        let mut request = Request::from_http(
            http::Request::post("/")
                .header("content-type", "application/json")
                .body(laravel::axum::body::Body::from(body.to_string()))
                .unwrap(),
        );
        request.load_input().await.unwrap();
        assert_eq!(
            request
                .validate::<RequiredOption>()
                .await
                .unwrap_err()
                .downcast_ref::<laravel::validation::InvalidInput>()
                .unwrap()
                .clone()
                .errors()["value"],
            ["The value field is required."]
        );
    }
}

#[tokio::test]
async fn rules_and_decoding_errors_are_reported_together() {
    app()
        .post("/api/users")
        .json(&json!({ "name": "longer", "email": 123, "nickname": [] }))
        .await
        .assert_status(422)
        .assert_invalid(&["name", "email", "nickname"])
        .assert_nothing_reported()
        .assert_json(json!({
            "message": "The name field must not be greater than 5 characters. (and 2 more errors)",
            "errors": {
                "name": ["The name field must not be greater than 5 characters."],
                "email": ["The email field must be a string."],
                "nickname": ["The nickname field must be a string."],
            }
        }));
}

#[tokio::test]
async fn required_errors_do_not_cascade_and_api_forms_receive_json() {
    app()
        .post("/api/users")
        .form(&[("name", "  ")])
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": {
            "name": ["The name field is required."], "email": ["The email field is required."]
        }}));
}

#[tokio::test]
async fn browser_forms_redirect_with_errors_and_old_input_for_one_request() {
    let app = app();
    let response = app
        .post("/manual")
        .header("referer", "/form")
        .form(&[
            ("name", "longer"),
            ("email", ""),
            ("password", "secret"),
            ("password_confirmation", "secret"),
            ("current_password", "secret"),
        ])
        .await;
    response
        .assert_redirect_to("/form")
        .assert_session_has_errors(&["name", "email"])
        .assert_invalid(&["name", "email"])
        .assert_valid(&["nickname"])
        .assert_session_has("_old_input.name", "longer")
        .assert_session_missing("_old_input.password")
        .assert_session_missing("_old_input.password_confirmation")
        .assert_session_missing("_old_input.current_password");
    let next = app.get("/form").with_cookies_from(&response).await;
    next.assert_json(json!({ "old": "longer", "errors": { "email": ["The email field is required."] } }));
    app.get("/form")
        .with_cookies_from(&next)
        .await
        .assert_json(json!({ "errors": null, "old": null }));
}

#[tokio::test]
async fn unrelated_headers_do_not_bypass_the_validation_redirect() {
    app()
        .post("/manual")
        .header("referer", "/form")
        .header("hx-request", "true")
        .form(&[("name", "longer"), ("email", "")])
        .await
        .assert_redirect_to("/form")
        .assert_session_has_errors(&["name", "email"])
        .assert_session_has("_old_input.name", "longer");
}

#[tokio::test]
async fn extractor_forms_and_manual_errors_use_the_same_session_contract() {
    app()
        .post("/users")
        .form(&[("name", "longer")])
        .await
        .assert_redirect()
        .assert_session_has_errors(&["name", "email"]);
    app()
        .post("/custom")
        .await
        .assert_redirect()
        .assert_session_has_errors(&["name"]);
}

#[tokio::test]
async fn rule_semantics_and_messages_match_classic_fixtures() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation.json")).unwrap();
    for fixture in fixtures {
        let mut rules = Vec::new();
        let mut nullable = false;
        for rule in fixture["rules"].as_str().unwrap().split('|') {
            match rule {
                "required" => rules.push(Rule::Required),
                "string" => rules.push(Rule::String),
                "max:2" => rules.push(Rule::MaxLength(2)),
                "nullable" => nullable = true,
                _ => unreachable!("fixture rule"),
            }
        }
        let mut rules = Rules::new().field("value", rules);
        if nullable {
            rules = rules.nullable("value");
        }
        let errors = rules
            .validate(fixture["input"].as_object().unwrap())
            .await
            .err()
            .map(|error| {
                error
                    .downcast_ref::<laravel::validation::InvalidInput>()
                    .unwrap()
                    .clone()
            })
            .unwrap_or_default();
        assert_eq!(
            serde_json::to_value(errors).unwrap(),
            fixture["errors"],
            "{}",
            fixture["name"]
        );
    }
}

#[tokio::test]
async fn classic_presence_and_string_rules() {
    let required = Rules::new().field("value", [Rule::Required, Rule::String, Rule::MaxLength(2)]);
    for value in [
        json!({}),
        json!({"value": null}),
        json!({"value": " \t\n\r\u{0000}\u{000b}"}),
        json!({"value": []}),
        json!({"value": {}}),
    ] {
        let errors = required
            .validate(value.as_object().unwrap())
            .await
            .unwrap_err()
            .downcast_ref::<laravel::validation::InvalidInput>()
            .unwrap()
            .clone();
        assert_eq!(errors.errors()["value"], ["The value field is required."]);
    }
    let presence = Rules::new().field("value", [Rule::Required]);
    for value in [json!(0), json!(false), json!("0")] {
        presence
            .validate(json!({"value": value}).as_object().unwrap())
            .await
            .unwrap();
    }
    let string = Rules::new().field("value", [Rule::String]);
    for input in [json!({}), json!({"value": ""}), json!({"value": " \t"})] {
        string.validate(input.as_object().unwrap()).await.unwrap();
    }
    for value in [json!(null), json!(123), json!(true), json!([]), json!({})] {
        assert_eq!(
            string
                .validate(json!({"value":value}).as_object().unwrap())
                .await
                .unwrap_err()
                .downcast_ref::<laravel::validation::InvalidInput>()
                .unwrap()
                .clone()
                .errors()["value"],
            ["The value field must be a string."]
        );
    }
    string
        .nullable("value")
        .validate(json!({"value":null}).as_object().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn max_length_counts_unicode_scalars_inclusively() {
    let rules = Rules::new().field("value", [Rule::String, Rule::MaxLength(2)]);
    for text in ["éé", "🙂🙂", "e\u{301}"] {
        rules
            .validate(json!({"value":text}).as_object().unwrap())
            .await
            .unwrap();
    }
    assert!(
        rules
            .validate(json!({"value":"ééé"}).as_object().unwrap())
            .await
            .is_err()
    );
}

#[derive(Debug, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
#[expect(dead_code, reason = "only decoding is exercised")]
struct Renamed {
    #[validate(required, max_length = 2)]
    first_name: String,
    #[serde(rename(deserialize = "display"), alias = "label")]
    #[validate(required)]
    display_name: String,
    #[serde(default)]
    #[validate(required)]
    defaulted: String,
}

#[tokio::test]
async fn rules_use_serde_names_aliases_and_submitted_values_before_defaults() {
    let request = Request::from_http(
        http::Request::get("/?firstName=long&label=&defaulted=x")
            .body(laravel::axum::body::Body::empty())
            .unwrap(),
    );
    let errors = request
        .validate::<Renamed>()
        .await
        .unwrap_err()
        .downcast_ref::<laravel::validation::InvalidInput>()
        .unwrap()
        .clone();
    assert!(errors.errors().contains_key("firstName"));
    assert_eq!(errors.errors()["label"], ["The label field is required."]);
    let request = Request::from_http(
        http::Request::get("/?firstName=ok&display=x")
            .body(laravel::axum::body::Body::empty())
            .unwrap(),
    );
    assert_eq!(
        request
            .validate::<Renamed>()
            .await
            .unwrap_err()
            .downcast_ref::<laravel::validation::InvalidInput>()
            .unwrap()
            .clone()
            .errors()["defaulted"],
        ["The defaulted field is required."]
    );
}

#[derive(Debug, Deserialize)]
#[expect(dead_code, reason = "only decoding is exercised")]
struct Nested {
    items: Vec<Item>,
}
#[derive(Debug, Deserialize)]
#[expect(dead_code, reason = "only decoding is exercised")]
struct Item {
    name: String,
}
impl Validate for Nested {
    fn rules() -> Rules {
        Rules::new().field("items.0.name", [Rule::Required, Rule::String, Rule::MaxLength(2)])
    }
}

#[tokio::test]
async fn dotted_rule_and_decoding_paths_share_one_report() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/items", |Valid(_): Valid<Nested>| async { "ok" });
            });
        })
        .create();
    app.post("/api/items")
        .json(&json!({"items":[{"name":"long"},{}]}))
        .await
        .assert_invalid(&["items.0.name", "items.1.name"])
        .assert_json(json!({"errors": {
            "items.0.name": ["The items.0.name field must not be greater than 2 characters."],
            "items.1.name": ["The items.1.name field is required."]
        }}));
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn pages_and_fragments_can_render_the_same_field_errors() {
    use laravel::http::IntoResponse;
    let root = crate::support::TempDir::with_files(
        "validation",
        &[(
            "resources/views/form.html",
            r#"{% block form %}<input value="{{ old('name', 'Guest') }}">{% if errors.name %}<p>{{ errors.name[0] }}</p>{% endif %}{% endblock %}"#,
        )],
    );
    let base = root.to_path_buf();
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base;
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/form", || async { laravel::view("form", ()) });
                route.post("/form", manual);
                route.post("/fragment", |request: Request| async move {
                    match request.validate::<NewUser>().await {
                        Ok(_) => Ok("saved".into_response()),
                        Err(error) => {
                            let Some(errors) = error.downcast_ref::<laravel::validation::InvalidInput>() else {
                                return Err(error);
                            };
                            Ok((
                                StatusCode::UNPROCESSABLE_ENTITY,
                                laravel::view("form", ()).with_errors(errors).fragment("form"),
                            )
                                .into_response())
                        }
                    }
                });
            });
        })
        .create();
    app.get("/form").await.assert_see("Guest");
    let invalid = app.post("/form").form(&[("name", "longer")]).await;
    let page = app.get("/form").with_cookies_from(&invalid).await;
    page.assert_see("longer")
        .assert_see("The name field must not be greater than 5 characters.");
    app.post("/fragment")
        .form(&[("name", "")])
        .await
        .assert_status(422)
        .assert_fragment_is("form")
        .assert_see("The name field is required.");
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn inertia_redirects_and_version_reload_preserve_errors() {
    use laravel::inertia::{self, Inertia};
    struct Handle;
    impl inertia::Middleware for Handle {
        fn version(&self) -> Option<String> {
            Some("1".to_owned())
        }
    }
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/form", |inertia: Inertia| async move {
                    inertia.render("Form", inertia::props! {})
                });
                route.put("/form", store);
                route.patch("/form", store);
                route.delete("/form", store);
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(Handle));
            });
        })
        .create();
    for method in [http::Method::PUT, http::Method::PATCH, http::Method::DELETE] {
        let invalid = app
            .request(method, "/form")
            .header("x-inertia", "true")
            .header("referer", "/form")
            .form(&[("name", "longer")])
            .await;
        invalid
            .assert_status(303)
            .assert_redirect_to("/form")
            .assert_session_has_errors(&["name", "email"]);
        let reload = app
            .get("/form")
            .header("x-inertia", "true")
            .header("x-inertia-version", "old")
            .with_cookies_from(&invalid)
            .await;
        reload
            .assert_status(409)
            .assert_header("x-inertia-location", "http://localhost/form");
        let page = app
            .get("/form")
            .header("x-inertia", "true")
            .header("x-inertia-version", "1")
            .with_cookies_from(&reload)
            .await;
        page.assert_inertia().equals(
            "errors",
            json!({
                "name":"The name field must not be greater than 5 characters.", "email":"The email field is required."
            }),
        );
        app.get("/form")
            .header("x-inertia", "true")
            .header("x-inertia-version", "1")
            .with_cookies_from(&page)
            .await
            .assert_inertia()
            .equals("errors", json!({}));
    }
}

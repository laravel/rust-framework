use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
#[cfg(feature = "minijinja")]
use laravel::http::StatusCode;
use laravel::http::{Json, Redirect, Request};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Rule, Rules, Sometimes, Valid, Validate, ValidatesRequest, ValidationError, invalid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Borrow;

use crate::support::Invalid;

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct NewUser {
    #[validate(required, max_length(5))]
    name: String,
    #[validate(required)]
    email: String,
    nickname: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Address {
    #[validate(required)]
    city: String,
    country: String,
}

// Without `#[serde(default)]`, so the framework's decoder tells a missing field from an empty one...
#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct EditProfile {
    #[validate(required, max_length(5))]
    name: Sometimes<String>,
    #[validate(max_length(5))]
    bio: Sometimes<Option<String>>,
    nickname: Sometimes<String>,
    age: Sometimes<u8>,
}

async fn store(Valid(user): Valid<NewUser>) -> Json<NewUser> {
    Json(user)
}

async fn manual(request: Request) -> laravel::Result<Redirect> {
    let _: NewUser = request.validate().await?;
    Ok(Redirect::to("/done"))
}

async fn login() -> laravel::Result<Redirect> {
    invalid!(
        email => "These credentials do not match our records.",
        password => ["The password is too common.", "The password appeared in a data breach."],
        email => "Too many attempts.",
        "remember.device" => "Unknown device.",
    );
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_errors(|errors, _| {
            errors.dont_flash(["ssn", "card.cvc"]);
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/users", store);
                route.get("/users", store);
                route.post("/manual", manual);
                route.post("/login", login);
                route.post("/profile", |Valid(profile): Valid<EditProfile>| async move {
                    let missing: Vec<_> = [
                        ("name", profile.name.is_missing()),
                        ("bio", profile.bio.is_missing()),
                        ("nickname", profile.nickname.is_missing()),
                        ("age", profile.age.is_missing()),
                    ]
                    .into_iter()
                    .filter_map(|(name, missing)| missing.then_some(name))
                    .collect();
                    Json(json!({
                        "missing": missing,
                        "name": profile.name.present(),
                        "bio": profile.bio.present(),
                        "nickname": profile.nickname.present(),
                        "age": profile.age.present(),
                    }))
                });
                route.post(
                    "/addresses",
                    |Valid(address): Valid<Address>| async move { Json(address) },
                );
            });
            routing.web(|route: &mut Router| {
                route.post("/manual", manual);
                route.get("/form", |request: Request| async move {
                    Json(json!({
                        "errors": request.session().unwrap().get::<Value>("errors.default"),
                        "old": request.old::<String>("name"),
                    }))
                });
                route.post("/login", login);
            });
            routing.routes(|route: &mut Router| {
                route.post("/sessionless", store);
            });
        })
        .create()
}

#[tokio::test]
async fn typed_input_normalizes_and_accepts_unicode_and_nullable_fields() {
    app()
        .post("/api/users")
        .json(json!({ "name": " ééééé ", "email": " hi ", "nickname": " " }))
        .await
        .assert_ok()
        .assert_valid(&[])
        .assert_json(json!({ "name": "ééééé", "email": "hi", "nickname": null }));
}

#[tokio::test]
async fn valid_reads_only_the_body_and_ignores_query_parameters() {
    let app = app();
    app.get("/api/users?name=Alice&email=alice&nickname=")
        .await
        .assert_status(422)
        .assert_invalid(&["name", "email"]);
    app.post("/api/users?nickname=from_query")
        .form([("name", "Alice"), ("email", "alice")])
        .await
        .assert_ok()
        .assert_valid(&[])
        .assert_json(json!({ "name": "Alice", "email": "alice", "nickname": null }));
}

#[tokio::test]
async fn rules_and_decoding_errors_are_reported_together() {
    app()
        .post("/api/users")
        .json(json!({ "name": "longer", "email": 123, "nickname": [] }))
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
async fn blank_and_null_strings_without_rules_are_required() {
    let app = app();
    let required = json!({ "country": ["The country field is required."] });

    app.post("/api/addresses")
        .form([("city", "Paris"), ("country", "")])
        .await
        .assert_status(422)
        .assert_json_path("errors", &required);
    app.post("/api/addresses")
        .json(json!({ "city": "Paris", "country": null }))
        .await
        .assert_status(422)
        .assert_json_path("errors", &required);
    app.post("/api/addresses")
        .json(json!({ "city": "Paris", "country": 33 }))
        .await
        .assert_status(422)
        .assert_json_path("errors", json!({ "country": ["The country field must be a string."] }));
}

#[tokio::test]
async fn sometimes_fields_check_only_what_the_request_sends() {
    let app = app();

    app.post("/api/profile")
        .json(json!({}))
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "missing": ["name", "bio", "nickname", "age"],
            "name": null, "bio": null, "nickname": null, "age": null,
        }));
    app.post("/api/profile")
        .json(json!({ "bio": null }))
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "missing": ["name", "nickname", "age"],
            "name": null, "bio": null, "nickname": null, "age": null,
        }));
    app.post("/api/profile")
        .form([("name", "Ann"), ("bio", ""), ("nickname", "Tay"), ("age", "40")])
        .await
        .assert_ok()
        .assert_exact_json(json!({ "missing": [], "name": "Ann", "bio": null, "nickname": "Tay", "age": 40 }));
    app.post("/api/profile")
        .form([("name", ""), ("bio", "too long"), ("nickname", ""), ("age", "forty")])
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "name": ["The name field is required."],
                "bio": ["The bio field must not be greater than 5 characters."],
                "nickname": ["The nickname field is required."],
                "age": ["The age field must be an integer."],
            }),
        );
    app.post("/api/profile")
        .json(json!({ "name": null, "nickname": null }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "name": ["The name field is required."],
                "nickname": ["The nickname field is required."],
            }),
        );
}

#[tokio::test]
async fn nul_bytes_that_skip_rules_as_blank_dont_reach_the_handler() {
    app()
        .post("/api/profile")
        .json(json!({ "bio": "\0\0\0\0\0\0 \0" }))
        .await
        .assert_ok()
        .assert_json_path("bio", Value::Null);
}

#[tokio::test]
async fn browser_forms_redirect_with_errors_and_old_input_for_one_request() {
    let app = app();
    let response = app
        .post("/manual")
        .header("referer", "/form")
        .form([
            ("name", "longer"),
            ("email", ""),
            ("password", "secret"),
            ("password_confirmation", "secret"),
            ("current_password", "secret"),
            ("ssn", "078-05-1120"),
            ("card[name]", "Taylor"),
            ("card[cvc]", "123"),
        ])
        .await;
    response
        .assert_redirect_to("/form")
        .assert_invalid(&["name", "email"])
        .assert_valid(&["nickname"])
        .assert_session_has("_old_input.name", "longer")
        .assert_session_has("_old_input.card", json!({ "name": "Taylor" }))
        .assert_session_missing("_old_input.password")
        .assert_session_missing("_old_input.password_confirmation")
        .assert_session_missing("_old_input.current_password")
        .assert_session_missing("_old_input.ssn");
    let next = app.get("/form").with_cookies_from(&response).await;
    next.assert_json(json!({ "old": "longer", "errors": { "email": ["The email field is required."] } }));
    app.get("/form")
        .with_cookies_from(&next)
        .await
        .assert_json(json!({ "errors": null, "old": null }));
}

#[tokio::test]
async fn invalid_input_from_a_handler_redirects_like_validation_does() {
    let app = app();
    let response = app
        .post("/login")
        .header("referer", "/form")
        .form([("email", "taylor@laravel.com"), ("password", "secret")])
        .await;

    response
        .assert_redirect_to("/form")
        .assert_invalid(&["email"])
        .assert_session_has("_old_input.email", "taylor@laravel.com")
        .assert_session_missing("_old_input.password");
    app.post("/api/login")
        .json(json!({ "email": "taylor@laravel.com", "password": "secret" }))
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "These credentials do not match our records. (and 4 more errors)",
            "errors": {
                "email": ["These credentials do not match our records.", "Too many attempts."],
                "password": ["The password is too common.", "The password appeared in a data breach."],
                "remember.device": ["Unknown device."],
            },
        }));
    app.post("/api/manual")
        .json(json!({ "name": "longer" }))
        .await
        .assert_status(422);
}

#[tokio::test]
async fn unrelated_headers_do_not_bypass_the_validation_redirect() {
    app()
        .post("/manual")
        .header("referer", "/form")
        .header("hx-request", "true")
        .form([("name", "longer"), ("email", "")])
        .await
        .assert_redirect_to("/form")
        .assert_invalid(&["name", "email"])
        .assert_session_has("_old_input.name", "longer");
}

#[tokio::test]
async fn browser_forms_without_a_session_receive_the_error_page() {
    app()
        .post("/sessionless")
        .form([("name", "longer")])
        .await
        .assert_status(422)
        .assert_header("content-type", "text/html; charset=utf-8")
        .assert_see("Unprocessable Content");
}

#[tokio::test]
async fn rule_semantics_and_messages_match_classic_fixtures() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation.json")).unwrap();
    for fixture in fixtures {
        let mut rules = Vec::new();
        let mut nullable = false;
        for rule in fixture["rules"].as_str().unwrap().split('|') {
            match rule {
                "required" => rules.push(Rule::required()),
                "string" => rules.push(Rule::string()),
                "max:2" => rules.push(Rule::max_length(2)),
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
            .map(|error| error.invalid().clone())
            .unwrap_or_default();
        assert_eq!(
            serde_json::to_value(errors).unwrap(),
            fixture["errors"],
            "{}",
            fixture["name"]
        );
    }
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
#[serde(rename_all = "camelCase")]
struct Renamed {
    #[validate(required, max_length(2))]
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
    let mut request = Request::from_http(
        http::Request::post("/")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(laravel::axum::body::Body::from("firstName=long&label=&defaulted=x"))
            .unwrap(),
    );
    request.load_input().await.unwrap();
    let ValidationError::Invalid(errors) = request.validate::<Renamed>().await.unwrap_err() else {
        panic!("expected field errors");
    };
    assert!(errors.errors().contains_key("firstName"));
    assert_eq!(errors.errors()["label"], ["The label field is required."]);
    let mut request = Request::from_http(
        http::Request::post("/")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(laravel::axum::body::Body::from("firstName=ok&display=x"))
            .unwrap(),
    );
    request.load_input().await.unwrap();
    let ValidationError::Invalid(errors) = request.validate::<Renamed>().await.unwrap_err() else {
        panic!("expected field errors");
    };
    assert_eq!(errors.errors()["defaulted"], ["The defaulted field is required."]);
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
    fn declared_rules() -> Rules {
        Rules::new().field("items.0.name", [Rule::required(), Rule::string(), Rule::max_length(2)])
    }
}
impl ValidatesRequest for Nested {
    async fn authorize(_: &laravel::http::Request) -> laravel::Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn dotted_rule_and_decoding_paths_share_one_report() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/items", |Valid(_): Valid<Nested>| async { "ok" });
            });
        })
        .create();
    app.post("/api/items")
        .json(json!({"items":[{"name":"long"},{}]}))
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
            r#"{% block form %}<input value="{{ old('name', 'Guest') }}"><p>{{ error('name') }}</p>{% endblock %}"#,
        )],
    );
    let base = root.to_path_buf();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base;
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/form", || async { laravel::view("form", ()) });
                route.post("/form", manual);
                route.post("/fragment", |request: Request| async move {
                    match request.validate::<NewUser>().await {
                        Ok(_) => Ok("saved".into_response()),
                        Err(ValidationError::Invalid(errors)) => Ok((
                            StatusCode::UNPROCESSABLE_ENTITY,
                            laravel::view("form", ()).with_errors(&errors).fragment("form"),
                        )
                            .into_response()),
                        Err(ValidationError::Failed(error)) => Err(error),
                    }
                });
            });
        })
        .create();
    app.get("/form").await.assert_see("Guest");
    let invalid = app.post("/form").form([("name", "longer")]).await;
    let page = app.get("/form").with_cookies_from(&invalid).await;
    page.assert_see("longer")
        .assert_see("The name field must not be greater than 5 characters.");
    app.post("/fragment")
        .form([("name", "")])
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
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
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
            .form([("name", "longer")])
            .await;
        invalid
            .assert_status(303)
            .assert_redirect_to("/form")
            .assert_invalid(&["name", "email"]);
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

#[cfg(any(feature = "minijinja", feature = "inertia"))]
#[derive(Debug, Deserialize, Validate)]
#[validate(anyone, form = "login")]
struct Login {
    #[validate(required)]
    email: String,
}

#[cfg(any(feature = "minijinja", feature = "inertia"))]
async fn unknown_login(Valid(_): Valid<Login>) -> laravel::Result<Redirect> {
    invalid!(email => "These credentials do not match our records.");
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn named_forms_keep_each_form_on_a_page_to_its_own_errors() {
    use laravel::validation::InvalidInput;
    let root = crate::support::TempDir::with_files(
        "forms",
        &[(
            "resources/views/account.html",
            r#"login:{{ error('email', form='login') }}|register:{{ error('email') }}|count:{{ errors | length }}|reply:{{ error('email', form='reply-7') }}"#,
        )],
    );
    let base = root.to_path_buf();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base;
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/account", || async { laravel::view("account", ()) });
                route.post("/login", |Valid(login): Valid<Login>| async move { login.email });
                route.post("/check", unknown_login);
                route.post("/check-redirect", |Valid(_): Valid<Login>| async {
                    Redirect::back().with_errors(InvalidInput::new().with("email", "Unknown."))
                });
                route.post("/check-default", |Valid(_): Valid<Login>| async move {
                    Err::<(), laravel::Error>(InvalidInput::new().with("email", "Taken.").for_form("default").into())
                });
                route.post("/sign-in", login);
                route.post("/both", || async {
                    Redirect::back()
                        .with_errors(InvalidInput::new().with("email", "Taken."))
                        .with_errors(InvalidInput::new().with("email", "Unknown.").for_form("login"))
                        .with_errors(InvalidInput::new().with("email", "Locked.").for_form("login"))
                });
                route.post("/fragment", |request: Request| async move {
                    let errors = request.validate::<Login>().await.unwrap_err();
                    let ValidationError::Invalid(errors) = errors else {
                        unreachable!()
                    };
                    laravel::view("account", ()).with_errors(errors)
                });
            });
        })
        .create();

    let login = app
        .post("/login")
        .header("referer", "/account")
        .form([("email", "")])
        .await;
    login
        .assert_redirect_to("/account")
        .assert_invalid_in("login", &["email"])
        .assert_session_has("_old_input.email", Value::Null)
        .assert_valid(&[]);
    app.get("/account")
        .with_cookies_from(&login)
        .await
        .assert_see("login:The email field is required.|register:|count:0");

    let sign_in = app
        .post("/sign-in")
        .header("referer", "/account")
        .form([("email", "taylor@laravel.com"), ("_form", "sign_in")])
        .await;
    sign_in
        .assert_invalid_in("sign_in", &["email", "password"])
        .assert_valid(&[]);

    app.post("/check")
        .header("referer", "/account")
        .form([("email", "taylor@laravel.com")])
        .await
        .assert_invalid_in("login", &["email"])
        .assert_valid(&[]);
    app.post("/check-redirect")
        .header("referer", "/account")
        .form([("email", "taylor@laravel.com")])
        .await
        .assert_invalid_in("login", &["email"]);
    app.post("/check-default")
        .header("referer", "/account")
        .form([("email", "taylor@laravel.com")])
        .await
        .assert_invalid(&["email"]);

    let both = app.post("/both").header("referer", "/account").await;
    assert_eq!(
        both.session("errors"),
        Some(&json!({ "default": { "email": ["Taken."] }, "login": { "email": ["Locked."] } }))
    );
    app.get("/account")
        .with_cookies_from(&both)
        .await
        .assert_see("login:Locked.|register:Taken.|count:1");

    app.post("/fragment")
        .form([("email", "")])
        .await
        .assert_see("login:The email field is required.|register:|count:0");

    for (path, email, form, message) in [
        ("/login", "", "reply-7", "The email field is required."),
        (
            "/check",
            "taylor@example.com",
            "reply-7",
            "These credentials do not match our records.",
        ),
        ("/check-redirect", "taylor@example.com", "reply-7", "Unknown."),
        ("/check-default", "taylor@example.com", "default", "Taken."),
    ] {
        app.post(path)
            .from("/account")
            .form([("email", email), ("_form", "reply-7")])
            .await
            .assert_session_has("errors", json!({ form: { "email": [message] } }));
    }
    app.post("/fragment")
        .form([("email", ""), ("_form", "reply-7")])
        .await
        .assert_see("login:|register:|count:0|reply:The email field is required.");
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn inertia_pages_receive_a_forms_errors_under_its_name() {
    use laravel::inertia::{self, Inertia};
    struct Handle;
    impl inertia::Middleware for Handle {}
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/account", |inertia: Inertia| async move {
                    inertia.render("Account", inertia::props! {})
                });
                route.post("/login", |Valid(login): Valid<Login>| async move { login.email });
                route.post("/check", unknown_login);
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(Handle));
            });
        })
        .create();
    let invalid = app
        .post("/login")
        .header("x-inertia", "true")
        .header("referer", "/account")
        .form([("email", "")])
        .await;
    app.get("/account")
        .header("x-inertia", "true")
        .with_cookies_from(&invalid)
        .await
        .assert_inertia()
        .equals(
            "errors",
            json!({ "login": { "email": "The email field is required." } }),
        );

    let checked = app
        .post("/check")
        .header("x-inertia", "true")
        .header("referer", "/account")
        .form([("email", "taylor@laravel.com")])
        .await;
    app.get("/account")
        .header("x-inertia", "true")
        .with_cookies_from(&checked)
        .await
        .assert_inertia()
        .equals(
            "errors",
            json!({ "login": { "email": "These credentials do not match our records." } }),
        );
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct ChangePassword {
    #[validate(required, max_length(5))]
    name: String,
    #[validate(required, confirmed)]
    new_password: laravel::hash::Password,
    #[validate]
    vault: Vault,
    #[validate(each(required))]
    pins: Vec<laravel::hash::Password>,
    codes: Vec<laravel::hash::Password>,
    #[validate]
    keys: Vec<Key>,
}

#[derive(Debug, Deserialize, Validate)]
struct Vault {
    label: String,
    secret: laravel::hash::Password,
}

#[derive(Debug, Deserialize, Validate)]
struct Key {
    secret: laravel::hash::Password,
}

const SECRETS: [(&str, &str); 6] = [
    ("new_password", "hunter2-secret"),
    ("new_password_confirmation", "hunter2-secret"),
    ("vault[secret]", "vault-secret"),
    ("pins[0]", "pin-secret"),
    ("codes[0]", "code-secret"),
    ("keys[0][secret]", "key-secret"),
];

fn password_app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/password", |Valid(_): Valid<ChangePassword>| async {
                    Redirect::to("/done")
                });
                route.post("/password/taken", name_taken);
                route.post(
                    "/password/debug",
                    |input: laravel::validation::ValidRequest<ChangePassword>| async move {
                        format!("{:?}", input.request())
                    },
                );
            });
        })
        .create()
}

async fn name_taken(Valid(_): Valid<ChangePassword>) -> laravel::Result<Redirect> {
    invalid!(name => "That name is taken.");
}

fn password_form(name: &str) -> Vec<(&str, &str)> {
    [("name", name), ("vault[label]", "Home")]
        .into_iter()
        .chain(SECRETS)
        .collect()
}

#[tokio::test]
async fn password_typed_fields_are_never_flashed_whatever_their_names() {
    let app = password_app();
    let old_input =
        json!({ "name": "longer", "vault": { "label": "Home" }, "pins": {}, "codes": {}, "keys": { "0": {} } });

    app.post("/password")
        .header("referer", "/form")
        .form(password_form("longer"))
        .await
        .assert_invalid(&["name"])
        .assert_session_has("_old_input", &old_input);
    app.post("/password/taken")
        .header("referer", "/form")
        .form(password_form("Ann"))
        .await
        .assert_invalid(&["name"])
        .assert_session_has(
            "_old_input",
            json!({ "name": "Ann", "vault": { "label": "Home" }, "pins": {}, "codes": {}, "keys": { "0": {} } }),
        );
}

#[tokio::test]
async fn debug_output_of_a_validated_request_redacts_password_typed_fields() {
    let response = password_app().post("/password/debug").form(password_form("Ann")).await;
    let debug = response.assert_ok().text();

    let leaked: Vec<_> = SECRETS.iter().filter(|(_, secret)| debug.contains(secret)).collect();
    assert!(leaked.is_empty(), "the debug output shows {leaked:?}: {debug}");
    assert!(debug.contains("Home"), "the debug output hides other input: {debug}");
}

#[derive(Clone)]
struct Guest;

impl laravel::auth::Authenticatable for Guest {
    type Id = i64;

    fn auth_id(&self) -> i64 {
        0
    }

    fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

struct NoUsers;

impl laravel::auth::UserProvider for NoUsers {
    type User = Guest;

    async fn find(&self, _: &i64) -> laravel::Result<Option<Guest>> {
        Ok(None)
    }

    async fn find_for_login(&self, _: &str) -> laravel::Result<Option<Guest>> {
        Ok(None)
    }

    async fn update_password(&self, _: &Guest, _: &laravel::hash::PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &Guest, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct ConfirmSecret {
    #[validate(required, max_length(5))]
    name: String,
    #[validate(required, current_password)]
    existing_secret: String,
    #[serde(alias = "pass")]
    #[validate(required, confirmed)]
    new_secret: laravel::hash::Password,
}

#[tokio::test]
async fn current_password_alias_and_orphaned_confirmation_fields_are_never_flashed() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_services(|app| {
            app.instance(NoUsers);
        })
        .with_auth(|auth, _| {
            auth.session::<NoUsers>();
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/confirm", |Valid(_): Valid<ConfirmSecret>| async {
                    Redirect::to("/done")
                });
            });
        })
        .create();

    app.post("/confirm")
        .header("referer", "/form")
        .form([
            ("name", "longer"),
            ("existing_secret", "current-hunter2"),
            ("new_secret_confirmation", "orphan-hunter2"),
        ])
        .await
        .assert_invalid(&["name", "existing_secret", "new_secret"])
        .assert_session_has("_old_input", json!({ "name": "longer" }));

    app.post("/confirm")
        .header("referer", "/form")
        .form([
            ("name", "longer"),
            ("existing_secret", "current-hunter2"),
            ("new_secret", "new-hunter2"),
            ("pass", "alias-hunter2"),
            ("new_secret_confirmation", "new-hunter2"),
        ])
        .await
        .assert_invalid(&["name", "existing_secret"])
        .assert_session_has("_old_input", json!({ "name": "longer" }));
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct NewPost {
    #[validate(required)]
    author: Author,
    tags: Vec<Tag>,
    reviewer: Option<Author>,
    editors: Option<Vec<Option<Author>>>,
}

#[derive(Debug, Deserialize, Validate)]
struct Author {
    #[validate(required, max_length(5))]
    name: String,
}

#[derive(Debug, Deserialize, Validate)]
struct Tag {
    #[validate(max_length(3))]
    name: String,
}

#[tokio::test]
async fn fields_of_validated_types_apply_their_rules_without_an_attribute() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/posts", |Valid(post): Valid<NewPost>| async move { post.author.name });
            });
        })
        .create();

    app.post("/api/posts")
        .json(json!({
            "author": { "name": "Taylor" },
            "tags": [{ "name": "rust" }],
            "reviewer": { "name": "Abigail" },
            "editors": [null, { "name": "Jessica" }],
        }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "author.name": ["The author.name field must not be greater than 5 characters."],
                "tags.0.name": ["The tags.0.name field must not be greater than 3 characters."],
                "reviewer.name": ["The reviewer.name field must not be greater than 5 characters."],
                "editors.1.name": ["The editors.1.name field must not be greater than 5 characters."],
            }),
        );
    app.post("/api/posts")
        .json(json!({ "author": { "name": "Ann" }, "tags": [], "reviewer": null, "editors": [null] }))
        .await
        .assert_ok()
        .assert_see("Ann");
}

#[derive(Validate)]
struct Wrapper<T> {
    value: T,
}

#[derive(Validate)]
struct Bounded<T: Validate> {
    value: T,
}

#[tokio::test]
async fn a_generic_field_applies_its_types_rules_automatically() {
    let input = serde_json::from_value(json!({ "value": { "name": "Abigail" } })).unwrap();

    for rules in [Wrapper::<Author>::declared_rules(), Bounded::<Author>::declared_rules()] {
        let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
            panic!("a generic field applies its type's rules");
        };
        assert_eq!(
            errors.errors()["value.name"],
            ["The value.name field must not be greater than 5 characters."]
        );
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Priority {
    Low,
    High,
}

#[laravel::query]
#[derive(Serialize)]
struct LenientFilters {
    priority: Option<Priority>,
    assignee: Option<i64>,
    #[default]
    #[validate(max_length(10))]
    q: String,
    #[default = 1]
    #[validate(min_value(1))]
    page: u32,
    #[serde(skip_serializing)]
    status: Sometimes<String>,
    #[default]
    labels: Vec<i64>,
}

#[derive(Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct StrictFilters {
    priority: Option<Priority>,
    assignee: Option<i64>,
}

#[laravel::query]
#[derive(Serialize)]
struct TaggedFilters {
    #[default]
    #[validate(each(max_length(1)))]
    tags: Vec<String>,
    #[validate(max_length(3))]
    q: Option<String>,
}

#[laravel::query]
#[derive(Serialize)]
struct SortedFilters {
    #[serde(alias = "order")]
    #[validate(one_of("name", "created_at"))]
    sort: Option<String>,
}

#[laravel::query]
#[derive(Serialize)]
struct CallbackQuery {
    #[validate(min_length(4))]
    code: String,
    #[default = 1]
    #[validate(min_value(1))]
    page: u32,
}

fn filters_app() -> Application {
    use laravel::http::Query;

    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/lenient", |Query(filters): Query<LenientFilters>| async move {
                    Json(json!({ "filters": filters, "status": filters.status.present() }))
                });
                route.post("/strict", |Valid(filters): Valid<StrictFilters>| async move {
                    Json(filters)
                });
                route.get("/tagged", |Query(filters): Query<TaggedFilters>| async move {
                    Json(filters)
                });
                route.get("/sorted", |Query(filters): Query<SortedFilters>| async move {
                    Json(filters)
                });
                route.get(
                    "/callback",
                    |Query(query): Query<CallbackQuery>| async move { Json(query) },
                );
            });
            routing.api(|route: &mut Router| {
                route.get(
                    "/callback",
                    |Query(query): Query<CallbackQuery>| async move { Json(query) },
                );
                route.post(
                    "/query-before-body",
                    |Query(filters): Query<LenientFilters>, Valid(body): Valid<StrictFilters>| async move {
                        Json(json!({ "query": filters, "body": body }))
                    },
                );
            });
        })
        .create()
}

#[tokio::test]
async fn a_query_struct_leaves_out_lenient_fields_that_fail_and_applies_defaults() {
    let app = filters_app();

    app.get("/lenient?priority=bogus&assignee=abc&q=a+long+search&page=0&status=&labels[]=1&labels[]=x")
        .header("referer", "/projects")
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "filters": { "priority": null, "assignee": null, "q": "", "page": 1, "labels": [] },
            "status": null,
        }));
    app.get("/lenient?q=&page=abc")
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "filters": { "priority": null, "assignee": null, "q": "", "page": 1, "labels": [] },
            "status": null,
        }));
    app.get("/lenient?priority=high&assignee=7&q=crash&page=3&status=open&labels[]=3")
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "filters": { "priority": "high", "assignee": 7, "q": "crash", "page": 3, "labels": [3] },
            "status": "open",
        }));
    app.get("/lenient?priority=bogus&assignee=7")
        .await
        .assert_ok()
        .assert_json_path("filters.assignee", 7);
}

#[tokio::test]
async fn a_query_struct_leaves_out_a_failed_field_under_every_name() {
    let app = filters_app();

    app.get("/sorted?order=name")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "sort": "name" }));
    app.get("/sorted?sort=bogus&order=password")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "sort": null }));
}

#[tokio::test]
async fn a_query_struct_requires_fields_without_a_fallback_and_works_before_valid() {
    let app = filters_app();

    app.post("/strict")
        .header("referer", "/projects")
        .form([("priority", "bogus"), ("assignee", "7")])
        .await
        .assert_redirect_to("/projects")
        .assert_invalid(&["priority"]);

    app.get("/callback?code=abcd&page=abc")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "code": "abcd", "page": 1 }));

    app.get("/callback?code=&page=abc")
        .header("referer", "/login")
        .await
        .assert_status(400);

    app.get("/api/callback?code=ab&page=0")
        .await
        .assert_status(400)
        .assert_json_path(
            "errors",
            json!({ "code": ["The code field must be at least 4 characters."] }),
        );

    app.post("/api/query-before-body?q=freight&page=abc")
        .json(json!({ "priority": "high", "assignee": 42 }))
        .await
        .assert_ok()
        .assert_json_path("query.q", "freight")
        .assert_json_path("query.page", 1)
        .assert_json_path("query.priority", serde_json::Value::Null)
        .assert_json_path("body.priority", "high")
        .assert_json_path("body.assignee", 42);
}

#[tokio::test]
async fn a_query_struct_fails_with_400_when_too_many_fields_fail_to_check_the_rest() {
    let app = filters_app();
    let tags = "tags[]=xx&".repeat(1_000);

    app.get(format!("/tagged?{tags}q=far+too+long"))
        .header("referer", "/projects")
        .await
        .assert_status(400);
    app.get("/tagged?tags[]=xx&tags[]=a&q=far+too+long")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "tags": [], "q": null }));
}

/// The rules' errors for the input as JSON, or `{}` when it passes.
pub(crate) async fn errors(rules: impl Borrow<Rules>, input: impl Borrow<Value>) -> Value {
    match rules.borrow().validate(input.borrow().as_object().unwrap()).await {
        Ok(()) => json!({}),
        Err(error) => serde_json::to_value(error.invalid().errors()).unwrap(),
    }
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct TypedFormats {
    address: std::net::IpAddr,
    v4: Option<std::net::Ipv4Addr>,
    v6: std::net::Ipv6Addr,
    id: laravel::str::Uuid,
    #[validate(uuid(7))]
    v7: laravel::str::Uuid,
    key: laravel::str::Ulid,
    starts_on: laravel::time::civil::Date,
    starts_at: laravel::time::Timestamp,
    #[validate(each(required))]
    ids: Vec<laravel::str::Uuid>,
}

#[tokio::test]
async fn typed_fields_check_their_format_without_a_rule() {
    let input = json!({
        "address": "nowhere",
        "v4": "::1",
        "v6": "10.0.0.1",
        "id": "nope",
        "v7": "018f6b9e-4c3a-4b2d-9e1f-0a1b2c3d4e5f",
        "key": "nope",
        "starts_on": "2024-13-01",
        "starts_at": "tomorrow",
        "ids": ["nope"],
    });

    assert_eq!(
        errors(TypedFormats::declared_rules(), input).await,
        json!({
            "address": ["The address field must be a valid IP address."],
            "v4": ["The v4 field must be a valid IPv4 address."],
            "v6": ["The v6 field must be a valid IPv6 address."],
            "id": ["The id field must be a valid UUID."],
            "v7": ["The v7 field must be a valid UUID."],
            "key": ["The key field must be a valid ULID."],
            "starts_on": ["The starts on field must be a valid date."],
            "starts_at": ["The starts at field must be a valid date."],
            "ids.0": ["The ids.0 field must be a valid UUID."],
        })
    );
}

#[derive(Clone, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
struct ShippingAddress {
    #[serde(alias = "country")]
    country_code: String,
    #[validate(required_if(country_code, "US"))]
    postal_code: Option<String>,
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
#[serde(rename_all = "camelCase")]
struct CheckoutForm {
    #[serde(alias = "shipping")]
    shipping_address: ShippingAddress,
    #[validate(required_if(shipping_address.country_code, "US"))]
    phone_number: Option<String>,
}

#[tokio::test]
async fn field_references_name_rust_fields_and_reach_renamed_input() {
    let input = json!({ "shippingAddress": { "countryCode": "US" } });

    assert_eq!(
        errors(CheckoutForm::declared_rules(), input).await,
        json!({
            "shippingAddress.postalCode": [
                "The shipping address.postal code field is required when shipping address.country code is US."
            ],
            "phoneNumber": ["The phone number field is required when shipping address.country code is US."],
        })
    );
}

#[tokio::test]
async fn runtime_field_references_can_use_nested_aliases() {
    let rules = CheckoutForm::declared_rules().field(
        "region",
        [Rule::required_if("shipping.country", "US").message("Choose a region for US orders.")],
    );

    assert_eq!(
        errors(
            rules,
            json!({"shippingAddress": {"countryCode": "US", "postalCode": "60601"}, "phoneNumber": "555-0100"}),
        )
        .await,
        json!({"region": ["Choose a region for US orders."]}),
    );
}

mod nested_private_fields {
    use laravel::validation::{Sometimes, Validate};
    use serde::Deserialize;

    #[derive(Deserialize, Validate)]
    #[serde(rename_all = "camelCase")]
    pub struct InnerAddress {
        #[serde(alias = "country")]
        country_code: String,
    }

    #[derive(Deserialize, Validate)]
    #[serde(rename_all = "camelCase")]
    pub struct Wrapper<T: Validate> {
        inner: Option<Box<Sometimes<T>>>,
    }
}

#[tokio::test]
async fn typed_field_paths_step_through_private_nested_wrappers_and_support_per_rule_messages() {
    #[derive(Deserialize, Validate)]
    #[serde(rename_all = "camelCase")]
    struct Order {
        shipping: nested_private_fields::Wrapper<nested_private_fields::InnerAddress>,
        #[validate(
            required_if(shipping.inner.country_code, "US").message("US orders need a phone."),
            required_if(shipping.inner.country_code, "CA").message("Canadian orders need a phone."),
        )]
        phone: Option<String>,
    }

    assert_eq!(
        errors(
            Order::declared_rules(),
            json!({ "shipping": { "inner": { "countryCode": "US" } } }),
        )
        .await,
        json!({ "phone": ["US orders need a phone."] })
    );
    assert_eq!(
        errors(
            Order::declared_rules(),
            json!({ "shipping": { "inner": { "country": "CA" } } }),
        )
        .await,
        json!({ "phone": ["Canadian orders need a phone."] })
    );
    assert_eq!(
        errors(Order::declared_rules(), json!({ "shipping": {} })).await,
        json!({})
    );
}

#[tokio::test]
async fn nested_conditions_use_the_same_fields_as_decoding() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/checkout", |Valid(order): Valid<CheckoutForm>| async move {
                    order.shipping_address.country_code
                });
            });
        })
        .create();

    for input in [
        json!({"shippingAddress": {"countryCode": "US", "postalCode": "60601"}, "shippingAddress.countryCode": "CA"}),
        json!({"shipping": {"country": "US", "postalCode": "60601"}}),
    ] {
        app.post("/api/checkout")
            .json(input)
            .await
            .assert_status(422)
            .assert_invalid(&["phoneNumber"]);
    }

    app.post("/api/checkout")
        .json(json!({"shipping": {"country": "CA"}, "shipping.countryCode": "US"}))
        .await
        .assert_ok()
        .assert_see("CA");
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct Tickets {
    #[validate(invalid = "Enter a whole number of tickets.")]
    quantity: u32,
    #[validate(invalid = "That event ID isn't valid.")]
    event_id: laravel::str::Uuid,
    #[validate(invalid = "Choose at least one seat.")]
    seats: std::num::NonZeroU32,
    #[validate(uuid(7), invalid = "Not this one.")]
    order_id: laravel::str::Uuid,
    #[validate(ip.message("Enter an IP address."), invalid = "Generic.")]
    address: std::net::IpAddr,
}

#[tokio::test]
async fn invalid_messages_cover_every_check_a_field_gets_from_its_type() {
    let response = app_with_tickets()
        .post("/api/tickets")
        .json(json!({
            "quantity": "two",
            "event_id": "nope",
            "seats": "0",
            "order_id": "018f6b9e-4c3a-4b2d-9e1f-0a1b2c3d4e5f",
            "address": "nowhere",
        }))
        .await;

    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "quantity": ["Enter a whole number of tickets."],
            "event_id": ["That event ID isn't valid."],
            "seats": ["Choose at least one seat."],
            "order_id": ["The order id field must be a valid UUID."],
            "address": ["Enter an IP address."],
        })
    );
}

fn app_with_tickets() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/tickets", async |Valid(_): Valid<Tickets>| "ok");
            });
        })
        .create()
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct Register {
    #[validate(required, password, confirmed)]
    password: laravel::hash::Password,
    #[validate(password(min = 4, numbers).message("The :attribute needs a digit."))]
    pin: Option<String>,
}

#[tokio::test]
async fn passwords_meet_the_applications_defaults_or_the_fields_own_requirements() {
    use laravel::validation::PasswordRule;
    let app = Application::configure()
        .replace_env(Env::default())
        .with_services(|app| {
            app.instance(PasswordRule::min(10).letters().mixed_case().numbers().symbols());
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/register", |Valid(_): Valid<Register>| async { "ok" });
            });
        })
        .create();

    app.post("/api/register")
        .json(json!({ "password": "abc", "password_confirmation": "abc", "pin": "abcd" }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "password": [
                    "The password field must be at least 10 characters.",
                    "The password field must contain at least one uppercase and one lowercase letter.",
                    "The password field must contain at least one symbol.",
                    "The password field must contain at least one number.",
                ],
                "pin": ["The pin needs a digit."],
            }),
        );
    app.post("/api/register")
        .json(json!({ "password": "١٢٣٤٥٦٧٨٩٠", "password_confirmation": "١٢٣٤٥٦٧٨٩٠", "pin": "ab1" }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "password": [
                    "The password field must contain at least one uppercase and one lowercase letter.",
                    "The password field must contain at least one letter.",
                    "The password field must contain at least one symbol.",
                ],
                "pin": ["The pin needs a digit."],
            }),
        );
    app.post("/api/register")
        .json(json!({ "password": "Correct horse 9", "password_confirmation": "Correct horse 9", "pin": "1234" }))
        .await
        .assert_ok();

    let rules = Rules::new().field("password", [Rule::password()]);
    let input = serde_json::from_value(json!({ "password": "Short1!" })).unwrap();
    let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
        panic!("expected the default minimum of 8 characters");
    };
    assert_eq!(
        errors.errors()["password"],
        ["The password field must be at least 8 characters."]
    );
}

#[tokio::test]
async fn dotted_map_keys_keep_cross_field_rules_and_confirmation_within_their_entry() {
    #[derive(Debug, Deserialize, Validate)]
    struct ScopedLine {
        kind: String,
        #[validate(prohibited_if(kind, "free"))]
        price: Option<u32>,
        #[validate(confirmed)]
        secret: Option<laravel::hash::Password>,
        #[validate(label = "item code")]
        code: Option<String>,
        #[validate(same(code))]
        repeat_code: Option<String>,
    }

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct ScopedOrder {
        lines: std::collections::BTreeMap<String, ScopedLine>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/scoped", |Valid(_): Valid<ScopedOrder>| async { "ok" });
            });
        })
        .create();

    app.post("/api/scoped")
        .json(json!({
            "lines": {
                "a.b": {
                    "kind": "free",
                    "price": 100,
                    "secret": "s1",
                    "code": "X",
                    "repeat_code": "Y"
                },
                "a": {
                    "b": {
                        "secret_confirmation": "s1",
                        "code": "Y"
                    }
                }
            }
        }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "lines.a.b.price": ["The lines.a.b.price field is prohibited when lines.a.b.kind is free."],
                "lines.a.b.secret": ["The lines.a.b.secret field confirmation does not match."],
                "lines.a.b.repeat_code": ["The lines.a.b.repeat code field must match item code."],
                "lines.a.kind": ["The lines.a.kind field is required."],
            }),
        );

    app.post("/api/scoped")
        .form([
            ("lines[a.b][kind]", "free"),
            ("lines[a.b][price]", "100"),
            ("lines[a.b][secret]", "s1"),
            ("lines[a.b][secret_confirmation]", "s1"),
            ("lines[a.b][code]", "X"),
            ("lines[a.b][repeat_code]", "X"),
        ])
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "lines.a.b.price": ["The lines.a.b.price field is prohibited when lines.a.b.kind is free."],
            }),
        );
}

#[tokio::test]
async fn dotted_map_keys_and_nested_containers_scrub_passwords_from_old_input_and_debug() {
    #[derive(Debug, Deserialize, Validate)]
    struct Account {
        label: String,
        pin: laravel::hash::Password,
    }

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct Vaults {
        #[validate(max_length(3))]
        name: String,
        accounts: std::collections::BTreeMap<String, Account>,
        tokens: std::collections::BTreeMap<String, laravel::hash::Password>,
        matrix: Vec<Vec<laravel::hash::Password>>,
        buckets: std::collections::BTreeMap<String, Vec<laravel::hash::Password>>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/vaults", |Valid(_): Valid<Vaults>| async { Redirect::to("/done") });
                route.post(
                    "/vaults/debug",
                    |input: laravel::validation::ValidRequest<Vaults>| async move { format!("{:?}", input.request()) },
                );
            });
            routing.api(|route: &mut Router| {
                route.post("/vaults", |Valid(_): Valid<Vaults>| async { "ok" });
            });
        })
        .create();

    app.post("/vaults")
        .header("referer", "/form")
        .form([
            ("name", "longer"),
            ("accounts[foo.bar][label]", "Primary"),
            ("accounts[foo.bar][pin]", "account-secret"),
            ("tokens[x.y]", "token-secret"),
            ("matrix[0][0]", "matrix-secret"),
            ("buckets[p.q][0]", "bucket-secret"),
        ])
        .await
        .assert_invalid(&["name"])
        .assert_session_has(
            "_old_input",
            json!({
                "name": "longer",
                "accounts": { "foo.bar": { "label": "Primary" } },
                "tokens": {},
                "matrix": { "0": {} },
                "buckets": { "p.q": {} },
            }),
        );

    app.post("/vaults")
        .header("referer", "/form")
        .form([("name", "Ann"), ("tokens", "scalar-secret"), ("matrix", "flat-secret")])
        .await
        .assert_invalid(&["tokens", "matrix"])
        .assert_session_has("_old_input", json!({ "name": "Ann" }));

    let debug = app
        .post("/vaults/debug")
        .json(json!({
            "name": "Ann",
            "accounts": { "foo.bar": { "label": "Primary", "pin": "account-secret" } },
            "tokens": { "x.y": "token-secret" },
            "matrix": [["matrix-secret"]],
            "buckets": { "p.q": ["bucket-secret"] },
        }))
        .await
        .assert_ok()
        .text();
    for secret in ["account-secret", "token-secret", "matrix-secret", "bucket-secret"] {
        assert!(!debug.contains(secret), "debug output leaked {secret}: {debug}");
    }
    assert!(debug.contains("Primary"), "debug output hid non-secret input: {debug}");

    let long = "x".repeat(73);
    app.post("/api/vaults")
        .json(json!({
            "name": "Ann",
            "accounts": { "foo.bar": { "label": "Primary", "pin": "ok" } },
            "tokens": { "x.y": long },
            "matrix": [[long]],
            "buckets": { "p.q": ["ok"] },
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["tokens.x.y", "matrix.0.0"]);
}

#[tokio::test]
async fn nested_containers_and_type_aliases_run_child_rules() {
    #[derive(Debug, Deserialize, Validate)]
    struct LineItem {
        #[validate(required, min_length(3))]
        sku: String,
    }

    type LineMap = std::collections::BTreeMap<String, LineItem>;

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct NestedShipment {
        groups: Vec<Vec<LineItem>>,
        buckets: std::collections::BTreeMap<String, Vec<Option<LineItem>>>,
        boxed: Option<Box<LineItem>>,
        aliased: LineMap,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/shipments", |Valid(_): Valid<NestedShipment>| async { "ok" });
            });
        })
        .create();

    app.post("/api/shipments")
        .json(json!({
            "groups": [[{"sku": "ABC"}, {"sku": "x"}]],
            "buckets": { "west": [{"sku": "y"}, null] },
            "boxed": { "sku": "z" },
            "aliased": { "main": { "sku": "w" } },
        }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "groups.0.1.sku": ["The groups.0.1.sku field must be at least 3 characters."],
                "buckets.west.0.sku": ["The buckets.west.0.sku field must be at least 3 characters."],
                "boxed.sku": ["The boxed.sku field must be at least 3 characters."],
                "aliased.main.sku": ["The aliased.main.sku field must be at least 3 characters."],
            }),
        );
}

#[tokio::test]
async fn middleware_validation_persists_hidden_passwords_through_into_http() {
    #[derive(Debug, Deserialize, Validate)]
    struct InnerSecret {
        label: String,
        pin: laravel::hash::Password,
    }

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct MiddlewareSecret {
        accounts: std::collections::BTreeMap<String, InnerSecret>,
    }

    #[laravel::http::middleware]
    async fn check_secrets(
        mut request: Request,
        next: laravel::http::Next,
    ) -> laravel::Result<laravel::http::Response> {
        request.load_input().await?;
        let _: MiddlewareSecret = request.validate().await?;
        Ok(next.run(request).await)
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route
                    .post("/mw-redirect", |request: Request| async move {
                        Redirect::back().with_input(&request)
                    })
                    .middleware(check_secrets);
                route
                    .post("/mw-debug", |request: Request| async move { format!("{request:?}") })
                    .middleware(check_secrets);
            });
        })
        .create();

    let body = json!({
        "accounts": { "foo.bar": { "label": "Work", "pin": "mw-top-secret" } }
    });

    app.post("/mw-redirect")
        .header("referer", "/form")
        .json(body.clone())
        .await
        .assert_redirect_to("/form")
        .assert_session_has("_old_input", json!({ "accounts": { "foo.bar": { "label": "Work" } } }));

    let debug = app.post("/mw-debug").json(body).await.assert_ok().text();
    assert!(!debug.contains("mw-top-secret"), "debug leaked password: {debug}");
    assert!(debug.contains("Work"), "debug hid non-secret: {debug}");
}

#[tokio::test]
async fn runtime_dotted_rules_and_confirmations_honor_aliases_and_ignore_literal_dots() {
    #[derive(Deserialize, Validate)]
    #[serde(rename_all = "camelCase")]
    struct RestrictedCheckout {
        #[serde(alias = "shipping")]
        shipping_address: ShippingAddress,
        #[validate(required_if(shipping_address.country_code, "US"))]
        phone_number: Option<String>,
    }

    impl ValidatesRequest for RestrictedCheckout {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules.field("shippingAddress.countryCode", [Rule::not_one_of(["US"])]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/checkout", |Valid(order): Valid<RestrictedCheckout>| async move {
                    order.shipping_address.country_code
                });
            });
        })
        .create();

    for blocked in [
        json!({
            "shippingAddress": {"countryCode": "US", "postalCode": "60601"},
            "shippingAddress.countryCode": "CA",
            "phoneNumber": "555-0100"
        }),
        json!({
            "shipping": {"country": "US", "postalCode": "60601"},
            "phoneNumber": "555-0100"
        }),
    ] {
        app.post("/api/checkout").json(blocked).await.assert_status(422);
    }

    app.post("/api/checkout")
        .json(json!({"shipping": {"country": "CA"}, "shippingAddress.countryCode": "US"}))
        .await
        .assert_ok()
        .assert_see("CA");

    let dotted_required = Rules::new().field("a.b", [Rule::required()]);
    assert_eq!(
        errors(&dotted_required, json!({"a.b": "spoof"})).await,
        json!({"a.b": ["The a.b field is required."]})
    );

    let dotted_confirmed = Rules::new().field("user.secret", [Rule::confirmed()]);
    assert_eq!(
        errors(
            &dotted_confirmed,
            json!({"user": {"secret": "pw"}, "user.secret_confirmation": "pw"}),
        )
        .await,
        json!({"user.secret": ["The user.secret field confirmation does not match."]})
    );
    assert_eq!(
        errors(
            &dotted_confirmed,
            json!({"user": {"secret": "pw", "secret_confirmation": "pw"}}),
        )
        .await,
        json!({})
    );
}

#[tokio::test]
async fn submitted_at_resolves_nested_aliases_through_lists_and_maps_and_rejects_noncanonical_indices() {
    #[derive(Deserialize, Validate)]
    struct MultiShipment {
        items: Vec<ShippingAddress>,
        destinations: std::collections::BTreeMap<String, ShippingAddress>,
        items_note: Option<String>,
        map_note: Option<String>,
    }

    impl ValidatesRequest for MultiShipment {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules
                .field("items_note", [Rule::required_if("items.0.countryCode", "US")])
                .field(
                    "map_note",
                    [Rule::required_if("destinations.primary.countryCode", "US")],
                ))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/multi", |Valid(_): Valid<MultiShipment>| async { "ok" });
            });
        })
        .create();

    app.post("/api/multi")
        .json(json!({
            "items": [{"country": "US", "postalCode": "60601"}],
            "destinations": {"primary": {"country": "CA"}}
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items_note"])
        .assert_valid(&["map_note"]);

    app.post("/api/multi")
        .json(json!({
            "items": {"0": {"country": "US", "postalCode": "60601"}},
            "destinations": {"primary": {"country": "CA"}}
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items_note"]);

    app.post("/api/multi")
        .json(json!({
            "items": [{"country": "CA"}],
            "destinations": {"primary": {"country": "US", "postalCode": "60601"}}
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["map_note"])
        .assert_valid(&["items_note"]);

    for noncanonical in [
        json!({"items": {"00": {"country": "US", "postalCode": "60601"}}, "destinations": {}}),
        json!({"items": {"+0": {"country": "US", "postalCode": "60601"}}, "destinations": {}}),
    ] {
        app.post("/api/multi")
            .json(noncanonical)
            .await
            .assert_status(422)
            .assert_invalid(&["items"]);
    }
}

#[tokio::test]
async fn unbounded_generic_wrappers_validate_inner_rules_and_nested_aliases() {
    #[derive(Deserialize, Validate)]
    struct UnboundedWrapper<T> {
        inner: T,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct WrappedOrder {
        shipping: UnboundedWrapper<ShippingAddress>,
        #[validate(required_if(shipping.inner.country_code, "US"))]
        phone: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wrapped", |Valid(_): Valid<WrappedOrder>| async { "ok" });
            });
        })
        .create();

    app.post("/api/wrapped")
        .json(json!({"shipping": {"inner": {"country": "US"}}}))
        .await
        .assert_status(422)
        .assert_invalid(&["shipping.inner.postalCode", "phone"]);

    app.post("/api/wrapped")
        .json(json!({"shipping": {"inner": {"country": "US", "postalCode": "60601"}}, "phone": "555-0100"}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn each_item_rules_compose_with_validate_structs_and_scrub_passwords() {
    #[derive(Debug, Deserialize, Validate)]
    struct SecretLine {
        #[validate(required, max_length(5))]
        sku: String,
        pin: laravel::hash::Password,
    }

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct SecretOrder {
        #[validate(each(required))]
        items: Vec<Option<SecretLine>>,
        #[validate(each(required))]
        mapped: std::collections::BTreeMap<String, Option<SecretLine>>,
    }

    #[derive(Debug, Deserialize, Validate)]
    struct PlainOrder {
        items: Vec<Option<SecretLine>>,
    }

    impl ValidatesRequest for PlainOrder {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules.each_value("items", [Rule::required()]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/orders", |Valid(_): Valid<SecretOrder>| async { "ok" });
                route.post("/runtime-each", |Valid(_): Valid<PlainOrder>| async { "ok" });
            });
            routing.web(|route: &mut Router| {
                route.post("/orders", |Valid(_): Valid<SecretOrder>| async { "ok" });
            });
        })
        .create();

    let payload = json!({
        "items": [null, {"sku": "toolong", "pin": "each-secret-1"}],
        "mapped": {"primary": {"sku": "alsolong", "pin": "each-secret-2"}}
    });

    app.post("/api/orders")
        .json(payload.clone())
        .await
        .assert_status(422)
        .assert_json_path(
            "errors",
            json!({
                "items.0": ["The items.0 field is required."],
                "items.1.sku": ["The items.1.sku field must not be greater than 5 characters."],
                "mapped.primary.sku": ["The mapped.primary.sku field must not be greater than 5 characters."],
            }),
        );

    app.post("/orders")
        .header("referer", "/form")
        .json(payload)
        .header("accept", "text/html")
        .await
        .assert_redirect_to("/form")
        .assert_session_has(
            "_old_input",
            json!({
                "items": [null, {"sku": "toolong"}],
                "mapped": {"primary": {"sku": "alsolong"}}
            }),
        );

    app.post("/api/runtime-each")
        .json(json!({"items": [null, {"sku": "toolong", "pin": "each-secret-3"}]}))
        .await
        .assert_status(422)
        .assert_invalid(&["items.0", "items.1.sku"]);
}

#[tokio::test]
async fn standard_containers_validate_inner_types_and_scrub_passwords() {
    use std::borrow::Cow;
    use std::collections::{BTreeSet, VecDeque};
    use std::rc::Rc;
    use std::sync::Arc;

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Validate)]
    struct Item {
        #[validate(required, min_length(3))]
        sku: String,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct ContainerForm {
        fixed: [Item; 2],
        deque: VecDeque<Item>,
        set: BTreeSet<Item>,
        slice: Box<[Item]>,
        cow: Cow<'static, Item>,
        cow_addr: Cow<'static, ShippingAddress>,
        #[validate(required_if(cow_addr.country_code, "US"))]
        note: Option<String>,
        boxed_pw: Option<Box<laravel::hash::Password>>,
        fixed_pw: [laravel::hash::Password; 1],
    }

    #[derive(Validate)]
    struct SmartPointerHolder {
        arc: Arc<Item>,
        rc: Rc<Item>,
        arc_addr: Arc<ShippingAddress>,
        #[validate(required_if(arc_addr.country_code, "US"))]
        arc_note: Option<String>,
        arc_pw: Arc<laravel::hash::Password>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/containers", |Valid(_): Valid<ContainerForm>| async { "ok" });
            });
            routing.web(|route: &mut Router| {
                route.post("/containers", |Valid(_): Valid<ContainerForm>| async { "ok" });
            });
        })
        .create();

    let payload = json!({
        "fixed": [{"sku": "ABC"}, {"sku": "x"}],
        "deque": [{"sku": "y"}],
        "set": [{"sku": "z"}],
        "slice": [{"sku": "w"}],
        "cow": {"sku": "b"},
        "cow_addr": {"country": "US", "postalCode": "60601"},
        "boxed_pw": null,
        "boxed_pw_confirmation": "orphan-box-secret",
        "fixed_pw": ["fixed-secret"],
    });

    app.post("/api/containers")
        .json(payload.clone())
        .await
        .assert_status(422)
        .assert_invalid(&[
            "fixed.1.sku",
            "deque.0.sku",
            "set.0.sku",
            "slice.0.sku",
            "cow.sku",
            "note",
        ]);

    app.post("/containers")
        .header("referer", "/form")
        .json(payload)
        .header("accept", "text/html")
        .await
        .assert_redirect_to("/form")
        .assert_session_missing("_old_input.boxed_pw")
        .assert_session_missing("_old_input.boxed_pw_confirmation")
        .assert_session_has("_old_input.fixed_pw", json!([null]));

    assert_eq!(
        errors(
            SmartPointerHolder::declared_rules(),
            json!({
                "arc": {"sku": "a"},
                "rc": {"sku": "x"},
                "arc_addr": {"country": "US", "postalCode": "60601"},
                "arc_pw": "x".repeat(73),
            }),
        )
        .await,
        json!({
            "arc.sku": ["The arc.sku field must be at least 3 characters."],
            "rc.sku": ["The rc.sku field must be at least 3 characters."],
            "arc_note": ["The arc note field is required when arc addr.country code is US."],
            "arc_pw": ["The arc pw field must not be greater than 72 bytes."],
        })
    );
}

#[tokio::test]
async fn boolean_decoding_and_accepted_declined_rules_never_disagree() {
    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct ShippingToggle {
        express: bool,
        #[validate(required_if_accepted(express))]
        tracking: Option<String>,
        #[validate(required_if_declined(express))]
        reason: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/toggle", |Valid(toggle): Valid<ShippingToggle>| async move {
                    format!("{}", toggle.express)
                });
            });
        })
        .create();

    for ambiguous in ["TRUE", "True", "YES", "Yes", "ON", "FALSE", "False", "NO", "No", "OFF"] {
        app.post("/api/toggle")
            .json(json!({"express": ambiguous}))
            .await
            .assert_status(422)
            .assert_invalid(&["express"]);
    }

    app.post("/api/toggle")
        .json(json!({"express": "true"}))
        .await
        .assert_status(422)
        .assert_invalid(&["tracking"]);

    app.post("/api/toggle")
        .json(json!({"express": "yes", "tracking": "1Z999"}))
        .await
        .assert_ok()
        .assert_see("true");

    app.post("/api/toggle")
        .json(json!({"express": "no"}))
        .await
        .assert_status(422)
        .assert_invalid(&["reason"]);

    app.post("/api/toggle")
        .json(json!({"express": "off", "reason": "standard"}))
        .await
        .assert_ok()
        .assert_see("false");
}

#[tokio::test]
async fn typed_coercion_cannot_bypass_comparison_choice_distinct_or_membership_rules() {
    type AccountId = u64;

    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct CoercionGuard {
        from_id: AccountId,
        #[validate(different(from_id))]
        to_id: AccountId,
        #[validate(not_one_of("1", "2"))]
        blocked_id: AccountId,
        #[validate(distinct, doesnt_contain(1))]
        ids: Vec<AccountId>,
        #[validate(each(not_one_of("9")))]
        each_ids: Vec<AccountId>,
        flag_a: bool,
        #[validate(different(flag_a))]
        flag_b: bool,
        #[validate(not_one_of("true"))]
        no_true: bool,
        #[validate(distinct, doesnt_contain(true))]
        flags: Vec<bool>,
        #[validate(each(distinct, doesnt_contain(7)))]
        nested_ids: Vec<Vec<AccountId>>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/guard", |Valid(_): Valid<CoercionGuard>| async { "ok" });
            });
        })
        .create();

    let base = || {
        json!({
            "from_id": 42,
            "to_id": 99,
            "blocked_id": 5,
            "ids": [3, 4],
            "each_ids": [5],
            "flag_a": true,
            "flag_b": false,
            "no_true": false,
            "flags": [false],
            "nested_ids": [[3, 4]],
        })
    };

    app.post("/api/guard").json(base()).await.assert_ok();

    for same_as_42 in [json!("42"), json!("042"), json!("+42")] {
        let mut body = base();
        body["to_id"] = same_as_42;
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["to_id"]);
    }

    for blocked in [json!(1), json!("1"), json!("01"), json!("+1")] {
        let mut body = base();
        body["blocked_id"] = blocked;
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["blocked_id"]);
    }

    for bad_ids in [
        json!([3, "3"]),
        json!(["3", "03"]),
        json!(["3", "+3"]),
        json!(["1"]),
        json!(["01"]),
        json!(["+1"]),
    ] {
        let mut body = base();
        body["ids"] = bad_ids;
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["ids"]);
    }

    for bad_each in [json!(["09"]), json!(["+9"]), json!([9])] {
        let mut body = base();
        body["each_ids"] = bad_each;
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["each_ids.0"]);
    }

    for truthy in [json!("true"), json!("yes"), json!("on"), json!(1), json!("1")] {
        let mut body = base();
        body["flag_b"] = truthy.clone();
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["flag_b"]);

        let mut body = base();
        body["no_true"] = truthy.clone();
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["no_true"]);

        let mut body = base();
        body["flags"] = json!([truthy]);
        app.post("/api/guard")
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["flags"]);
    }

    let mut body = base();
    body["flags"] = json!([false, "no"]);
    app.post("/api/guard")
        .json(body)
        .await
        .assert_status(422)
        .assert_invalid(&["flags"]);

    let mut body = base();
    body["nested_ids"] = json!([[7, "07"]]);
    app.post("/api/guard")
        .json(body)
        .await
        .assert_status(422)
        .assert_invalid(&["nested_ids.0"]);
}

#[tokio::test]
async fn query_lenient_fallbacks_revalidate_cross_field_and_required_rules() {
    use laravel::http::Query;

    #[laravel::query]
    #[derive(Serialize)]
    struct ReportQuery {
        #[default = 10]
        #[validate(max_value(100))]
        limit: u32,
        #[validate(required, lte(limit))]
        offset: u32,
    }

    #[laravel::query]
    #[derive(Serialize)]
    struct ConditionalQuery {
        mode: String,
        #[validate(required_if(mode, "custom"))]
        filter: Option<String>,
        #[validate(required)]
        tag: Option<String>,
    }

    #[laravel::query]
    #[derive(Serialize)]
    struct FallbackWithoutQuery {
        #[validate(max_value(100))]
        max: Option<u32>,
        #[validate(required_without(max))]
        fallback: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/report", |Query(query): Query<ReportQuery>| async move { Json(query) });
                route.get("/conditional", |Query(query): Query<ConditionalQuery>| async move {
                    Json(query)
                });
                route.get(
                    "/fallback-without",
                    |Query(query): Query<FallbackWithoutQuery>| async move { Json(query) },
                );
            });
        })
        .create();

    app.get("/api/report?limit=999999&offset=500")
        .await
        .assert_status(400)
        .assert_json_path(
            "errors.offset",
            json!(["The offset field must be less than or equal to 10."]),
        );
    app.get("/api/report?limit=999999&offset=5")
        .await
        .assert_ok()
        .assert_exact_json(json!({"limit": 10, "offset": 5}));
    app.get("/api/report?limit=50&offset=25")
        .await
        .assert_ok()
        .assert_exact_json(json!({"limit": 50, "offset": 25}));

    for url in [
        "/api/conditional?mode=custom&tag=rust",
        "/api/conditional?mode=custom&filter=&tag=rust",
    ] {
        app.get(url).await.assert_status(400).assert_json_path(
            "errors.filter",
            json!(["The filter field is required when mode is custom."]),
        );
    }
    app.get("/api/conditional?mode=basic")
        .await
        .assert_status(400)
        .assert_json_path("errors.tag", json!(["The tag field is required."]));
    app.get("/api/conditional?mode=basic&tag=rust")
        .await
        .assert_ok()
        .assert_exact_json(json!({"mode": "basic", "filter": null, "tag": "rust"}));
    app.get("/api/conditional?mode=custom&filter=active&tag=rust")
        .await
        .assert_ok()
        .assert_exact_json(json!({"mode": "custom", "filter": "active", "tag": "rust"}));

    app.get("/api/fallback-without?max=abc")
        .await
        .assert_status(400)
        .assert_json_path(
            "errors.fallback",
            json!(["The fallback field is required when max is not present."]),
        );
    app.get("/api/fallback-without?max=50")
        .await
        .assert_ok()
        .assert_exact_json(json!({"max": 50, "fallback": null}));
}

#[tokio::test]
async fn serde_rename_all_lowercase_matches_serde_field_name() {
    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    #[serde(rename_all = "lowercase")]
    #[expect(
        non_snake_case,
        reason = "exercise serde rename_all lowercase on mixed-case Rust field"
    )]
    struct LowercaseInput {
        #[validate(required, min_length(5))]
        userId: String,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post(
                    "/lower",
                    |Valid(input): Valid<LowercaseInput>| async move { input.userId },
                );
            });
        })
        .create();

    app.post("/api/lower")
        .json(json!({"userId": "ab"}))
        .await
        .assert_status(422)
        .assert_invalid(&["userId"]);

    app.post("/api/lower")
        .json(json!({"userId": "abcdef"}))
        .await
        .assert_ok()
        .assert_see("abcdef");
}

#[tokio::test]
async fn unit_enum_rejects_object_wrapping_type_confusion() {
    #[derive(Debug, PartialEq, Deserialize)]
    enum Role {
        User,
        Admin,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    enum Action {
        Cancel,
        Transfer(u64),
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Payload {
        #[validate(not_one_of("Admin"))]
        role: Role,
        action: Action,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/role", |Valid(_): Valid<Payload>| async { "ok" });
            });
        })
        .create();

    for payload in [
        json!({"role": {"Admin": null}, "action": "Cancel"}),
        json!({"role": {"Admin": "anything"}, "action": "Cancel"}),
        json!({"role": {"User": null}, "action": "Cancel"}),
        json!({"role": "User", "action": {"Cancel": null}}),
        json!({"role": "Admin", "action": "Cancel"}),
    ] {
        app.post("/api/role").json(payload).await.assert_status(422);
    }

    app.post("/api/role")
        .form([("role[Admin]", "anything"), ("action", "Cancel")])
        .await
        .assert_status(422)
        .assert_invalid(&["role"]);

    app.post("/api/role")
        .json(json!({"role": "User", "action": "Cancel"}))
        .await
        .assert_ok();
    app.post("/api/role")
        .json(json!({"role": "User", "action": {"Transfer": 50}}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn aliased_and_wrapped_passwords_enforce_72_byte_limit_even_with_password_rules() {
    type Secret = laravel::hash::Password;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct PasswordForm {
        #[validate(password)]
        aliased: Option<Secret>,
        #[validate(password)]
        boxed: Option<Box<laravel::hash::Password>>,
        #[serde(default)]
        #[validate(each(password))]
        list: Vec<Secret>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/pw", |Valid(_): Valid<PasswordForm>| async { "ok" });
            });
        })
        .create();

    let too_long = format!("Aa1!{}", "a".repeat(69));
    assert_eq!(too_long.len(), 73);
    let max_ok = format!("Aa1!{}", "a".repeat(68));
    assert_eq!(max_ok.len(), 72);

    app.post("/api/pw")
        .json(json!({"aliased": too_long, "boxed": too_long, "list": [too_long]}))
        .await
        .assert_status(422)
        .assert_invalid(&["aliased", "boxed", "list.0"]);

    app.post("/api/pw")
        .json(json!({"aliased": max_ok, "boxed": max_ok, "list": [max_ok]}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn tuples_cow_slices_and_interior_mutability_wrappers_validate_and_scrub_passwords() {
    use std::borrow::Cow;
    use std::cell::{Cell, RefCell};
    use std::num::Wrapping;
    use std::sync::{Mutex, RwLock};

    #[derive(Clone, Deserialize, Validate)]
    struct SecretItem {
        #[validate(required, min_length(3))]
        code: String,
        pin: laravel::hash::Password,
    }

    #[derive(Clone, Copy, Deserialize, Validate)]
    struct CopyItem {
        #[validate(min_value(10))]
        level: u32,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct WrappedSecrets {
        hetero_tuple: (String, SecretItem),
        homo_tuple: (SecretItem, laravel::hash::Password),
        tuple_list: Vec<(u32, SecretItem)>,
        cow_slice: Cow<'static, [SecretItem]>,
        cell: Cell<CopyItem>,
        refcell: RefCell<SecretItem>,
        mutex: Mutex<SecretItem>,
        rwlock: RwLock<SecretItem>,
        wrapping: Wrapping<SecretItem>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wrapped", |Valid(_): Valid<WrappedSecrets>| async { "ok" });
            });
            routing.web(|route: &mut Router| {
                route.post("/wrapped", |Valid(_): Valid<WrappedSecrets>| async { "ok" });
            });
        })
        .create();

    let bad = json!({
        "hetero_tuple": ["tag", {"code": "x", "pin": "secret-hetero"}],
        "homo_tuple": [{"code": "y", "pin": "secret-homo-1"}, "secret-homo-2"],
        "tuple_list": [[1, {"code": "z", "pin": "secret-tlist"}]],
        "cow_slice": [{"code": "a", "pin": "secret-cow"}],
        "cell": {"level": 2},
        "refcell": {"code": "c", "pin": "secret-refcell"},
        "mutex": {"code": "d", "pin": "secret-mutex"},
        "rwlock": {"code": "e", "pin": "secret-rwlock"},
        "wrapping": {"code": "f", "pin": "secret-wrap"}
    });

    app.post("/api/wrapped")
        .json(bad.clone())
        .await
        .assert_status(422)
        .assert_invalid(&[
            "hetero_tuple.1.code",
            "homo_tuple.0.code",
            "tuple_list.0.1.code",
            "cow_slice.0.code",
            "cell.level",
            "refcell.code",
            "mutex.code",
            "rwlock.code",
            "wrapping.code",
        ]);

    let response = app
        .post("/wrapped")
        .header("referer", "/form")
        .json(bad)
        .header("accept", "text/html")
        .await;
    response.assert_redirect_to("/form");
    let old = response.session("_old_input").expect("_old_input").to_string();
    for leaked in [
        "secret-hetero",
        "secret-homo-1",
        "secret-homo-2",
        "secret-tlist",
        "secret-cow",
        "secret-refcell",
        "secret-mutex",
        "secret-rwlock",
        "secret-wrap",
    ] {
        assert!(!old.contains(leaked), "leaked {leaked} in _old_input: {old}");
    }
}

#[tokio::test]
async fn query_lenient_defaults_enforce_cross_field_rules_after_stripping() {
    use laravel::http::Query;

    #[laravel::query]
    #[derive(Serialize)]
    struct HardenedQuery {
        #[default = 10]
        #[validate(max_value(100))]
        limit: u32,
        #[validate(different(limit))]
        other_limit: u32,
        #[validate(prohibited_if(limit, 10))]
        prohibited_when_ten: Option<String>,
        #[validate(required_if(limit, 10))]
        required_when_ten: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/q", |Query(query): Query<HardenedQuery>| async move { Json(query) });
            });
        })
        .create();

    // Stripped `limit=999` falls back to default 10, so `different(limit)` rejects `other_limit=10`...
    app.get("/api/q?limit=999&other_limit=10&required_when_ten=ok")
        .await
        .assert_status(400)
        .assert_invalid(&["other_limit"]);

    // Omitted `limit` also defaults to 10...
    app.get("/api/q?other_limit=10&required_when_ten=ok")
        .await
        .assert_status(400)
        .assert_invalid(&["other_limit"]);

    // Missing `required_when_ten` fails `required_if(limit, 10)` once `limit` strips to 10...
    app.get("/api/q?limit=999&other_limit=20")
        .await
        .assert_status(400)
        .assert_invalid(&["required_when_ten"]);

    // Lenient `prohibited_when_ten` is stripped to `None` when `limit` falls back to 10, never reaching the handler...
    app.get("/api/q?limit=999&other_limit=20&required_when_ten=ok&prohibited_when_ten=YES")
        .await
        .assert_ok()
        .assert_exact_json(json!({
            "limit": 10,
            "other_limit": 20,
            "prohibited_when_ten": null,
            "required_when_ten": "ok"
        }));
}

#[tokio::test]
async fn different_and_same_ignore_object_key_order_on_nested_structs() {
    #[derive(Deserialize, Validate)]
    struct StreetAddress {
        #[validate(required)]
        city: String,
        #[validate(required)]
        zip: String,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Shipment {
        billing: StreetAddress,
        #[validate(different(billing))]
        shipping: StreetAddress,
        #[validate(same(billing))]
        confirm_billing: StreetAddress,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/ship", |Valid(_): Valid<Shipment>| async { "ok" });
            });
        })
        .create();

    app.post("/api/ship")
        .json(json!({
            "billing": {"city": "Austin", "zip": "78701"},
            "shipping": {"zip": "78701", "city": "Austin"},
            "confirm_billing": {"zip": "78701", "city": "Austin"}
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["shipping"])
        .assert_valid(&["confirm_billing"]);

    app.post("/api/ship")
        .json(json!({
            "billing": {"city": "Austin", "zip": "78701"},
            "shipping": {"zip": "60601", "city": "Chicago"},
            "confirm_billing": {"zip": "78701", "city": "Austin"}
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn canonical_form_parity_holds_for_uuid_ulid_ip_and_timestamp() {
    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct CanonicalForm {
        id_a: uuid::Uuid,
        #[validate(different(id_a), not_one_of("550e8400-e29b-41d4-a716-446655440000"))]
        id_b: uuid::Uuid,
        #[validate(distinct, doesnt_contain("550e8400-e29b-41d4-a716-446655440000"))]
        uuids: Vec<uuid::Uuid>,
        ulid_a: ulid::Ulid,
        #[validate(different(ulid_a))]
        ulid_b: ulid::Ulid,
        ip_a: std::net::IpAddr,
        #[validate(different(ip_a), not_one_of("::1"))]
        ip_b: std::net::IpAddr,
        #[validate(distinct)]
        ips: Vec<std::net::IpAddr>,
        ts_a: laravel::time::Timestamp,
        #[validate(different(ts_a))]
        ts_b: laravel::time::Timestamp,
        #[validate(required_if(ip_a, "::1"))]
        loopback_reason: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/canonical", |Valid(_): Valid<CanonicalForm>| async { "ok" });
            });
        })
        .create();

    app.post("/api/canonical")
        .json(json!({
            "id_a": "550e8400-e29b-41d4-a716-446655440000",
            "id_b": "550E8400-E29B-41D4-A716-446655440000",
            "uuids": ["550E8400-E29B-41D4-A716-446655440000", "550e8400-e29b-41d4-a716-446655440000"],
            "ulid_a": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "ulid_b": "01arz3ndektsv4rrffq69g5fav",
            "ip_a": "0:0:0:0:0:0:0:1",
            "ip_b": "0000:0000:0000:0000:0000:0000:0000:0001",
            "ips": ["::1", "0:0:0:0:0:0:0:1"],
            "ts_a": "2025-01-01T00:00:00Z",
            "ts_b": "2025-01-01T01:00:00+01:00"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["id_b", "uuids", "ulid_b", "ip_b", "ips", "ts_b", "loopback_reason"]);

    app.post("/api/canonical")
        .json(json!({
            "id_a": "550e8400-e29b-41d4-a716-446655440000",
            "id_b": "660e8400-e29b-41d4-a716-446655440000",
            "uuids": ["660e8400-e29b-41d4-a716-446655440000"],
            "ulid_a": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "ulid_b": "01ARZ3NDEKTSV4RRFFQ69G5FAW",
            "ip_a": "0:0:0:0:0:0:0:1",
            "ip_b": "127.0.0.1",
            "ips": ["::1", "127.0.0.1"],
            "ts_a": "2025-01-01T00:00:00Z",
            "ts_b": "2025-01-01T02:00:00+01:00",
            "loopback_reason": "local test"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn floats_validate_decoded_ieee_values_and_bigdecimal_keeps_precision_above_f64_max() {
    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct NumericParity {
        zero64: f64,
        one64: f64,
        #[validate(gt(zero64), different(zero64))]
        tiny64: f64,
        #[validate(lt(one64), different(one64), not_one_of("1"))]
        near_one64: f64,
        #[validate(distinct)]
        list64: Vec<f64>,
        zero32: f32,
        one32: f32,
        #[validate(gt(zero32), different(zero32))]
        tiny32: f32,
        #[validate(lt(one32), different(one32))]
        near_one32: f32,
        big_a: laravel::numeric::Decimal,
        #[validate(different(big_a))]
        big_b: laravel::numeric::Decimal,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/num", |Valid(_): Valid<NumericParity>| async { "ok" });
            });
        })
        .create();

    app.post("/api/num")
        .json(json!({
            "zero64": 0.0,
            "one64": 1.0,
            "tiny64": "1e-400",
            "near_one64": "0.99999999999999999",
            "list64": [1.0, "0.99999999999999999"],
            "zero32": 0.0,
            "one32": 1.0,
            "tiny32": "1e-50",
            "near_one32": "0.99999999",
            "big_a": "1e309",
            "big_b": "10e308"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["tiny64", "near_one64", "list64", "tiny32", "near_one32", "big_b"]);

    app.post("/api/num")
        .json(json!({
            "zero64": 0.0,
            "one64": 1.0,
            "tiny64": "1e-300",
            "near_one64": "0.5",
            "list64": [1.0, 2.0],
            "zero32": 0.0,
            "one32": 1.0,
            "tiny32": "1e-30",
            "near_one32": "0.5",
            "big_a": "1e309",
            "big_b": "1.000000000000000000000001e309"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn map_key_canonicalization_collisions_and_set_deduplication_are_enforced() {
    use std::collections::{BTreeSet, HashMap, HashSet};

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct CollectionGuards {
        #[validate(min_items(2))]
        by_u32: HashMap<u32, String>,
        #[validate(min_items(1))]
        by_i32: HashMap<i32, String>,
        #[validate(min_items(2), contains("required"))]
        by_uuid: HashMap<uuid::Uuid, String>,
        #[validate(min_items(2), contains("required"))]
        by_ip: HashMap<std::net::IpAddr, String>,
        #[validate(min_items(2))]
        tags: HashSet<String>,
        #[validate(min_items(2))]
        ids: BTreeSet<u32>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/cols", |Valid(_): Valid<CollectionGuards>| async { "ok" });
            });
        })
        .create();

    app.post("/api/cols")
        .json(json!({
            "by_u32": {"1": "a", "01": "b"},
            "by_i32": {"0": "a", "-0": "b"},
            "by_uuid": {
                "550e8400-e29b-41d4-a716-446655440000": "required",
                "550E8400-E29B-41D4-A716-446655440000": "overwritten"
            },
            "by_ip": {
                "::1": "required",
                "0:0:0:0:0:0:0:1": "overwritten"
            },
            "tags": ["rust", "rust"],
            "ids": [1, "01"]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["by_u32", "by_i32.-0", "by_uuid", "by_ip", "tags", "ids"]);

    app.post("/api/cols")
        .json(json!({
            "by_u32": {"1": "a", "2": "b"},
            "by_i32": {"0": "a", "-1": "b"},
            "by_uuid": {
                "550e8400-e29b-41d4-a716-446655440000": "required",
                "660e8400-e29b-41d4-a716-446655440000": "other"
            },
            "by_ip": {
                "::1": "required",
                "127.0.0.1": "other"
            },
            "tags": ["rust", "laravel"],
            "ids": [1, "2"]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn sparse_numeric_object_keys_cannot_bypass_index_targeted_rules() {
    #[derive(Deserialize, Validate)]
    struct IndexedOrder {
        items: Vec<String>,
        approval: Option<String>,
    }

    impl ValidatesRequest for IndexedOrder {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules
                .field("items.0", [Rule::not_one_of(["admin"])])
                .field("approval", [Rule::required_if("items.0", "vip")]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/indexed", |Valid(_): Valid<IndexedOrder>| async { "ok" });
            });
        })
        .create();

    app.post("/api/indexed")
        .json(json!({"items": {"5": "admin"}}))
        .await
        .assert_status(422)
        .assert_invalid(&["items.5"]);

    app.post("/api/indexed")
        .json(json!({"items": {"5": "vip"}}))
        .await
        .assert_status(422)
        .assert_invalid(&["approval"]);

    app.post("/api/indexed")
        .json(json!({"items": {"5": "ok", "10": "admin"}}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn aliased_nested_structs_and_collections_scrub_passwords_under_every_alias() {
    #[derive(Deserialize, Validate)]
    struct Creds {
        #[validate(required, min_length(5))]
        label: String,
        #[serde(alias = "passcode")]
        pin: laravel::hash::Password,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct AliasedSecrets {
        #[serde(alias = "creds")]
        credentials: Creds,
        #[serde(alias = "list")]
        items: Vec<Creds>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/aliased", |Valid(_): Valid<AliasedSecrets>| async { "ok" });
            });
        })
        .create();

    let response = app
        .post("/aliased")
        .header("referer", "/form")
        .json(json!({
            "credentials": {"label": "bad", "pin": "leak-1"},
            "creds": {"label": "bad", "pin": "leak-2", "passcode": "leak-3"},
            "items": [{"label": "bad", "pin": "leak-4"}],
            "list": [{"label": "bad", "pin": "leak-5"}]
        }))
        .header("accept", "text/html")
        .await;
    response.assert_redirect_to("/form");
    let old = response.session("_old_input").expect("_old_input").to_string();
    for secret in ["leak-1", "leak-2", "leak-3", "leak-4", "leak-5"] {
        assert!(!old.contains(secret), "leaked {secret} in _old_input: {old}");
    }
}

#[tokio::test]
async fn recursive_schema_aware_equality_and_hashing_cover_nested_containers_structs_and_wrappers() {
    use std::borrow::Cow;
    use std::num::{Saturating, Wrapping};
    use std::sync::atomic::{AtomicBool, AtomicU32};

    #[derive(Deserialize, Validate)]
    struct InnerRow {
        #[serde(alias = "item_id")]
        id: u32,
        active: bool,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct RecursiveParity {
        #[validate(distinct)]
        matrix: Vec<Vec<u32>>,
        #[validate(distinct)]
        rows: Vec<InnerRow>,
        billing: InnerRow,
        #[validate(different(billing))]
        shipping: InnerRow,
        wrap_a: Wrapping<u32>,
        #[validate(different(wrap_a))]
        wrap_b: Wrapping<u32>,
        sat_a: Saturating<u32>,
        #[validate(different(sat_a))]
        sat_b: Saturating<u32>,
        atomic_n_a: AtomicU32,
        #[validate(different(atomic_n_a))]
        atomic_n_b: AtomicU32,
        atomic_b_a: AtomicBool,
        #[validate(different(atomic_b_a))]
        atomic_b_b: AtomicBool,
        #[validate(distinct)]
        cow_ids: Cow<'static, [u32]>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/rec", |Valid(_): Valid<RecursiveParity>| async { "ok" });
            });
        })
        .create();

    app.post("/api/rec")
        .json(json!({
            "matrix": [[1, 2], ["01", "2"]],
            "rows": [{"id": 1, "active": true}, {"item_id": "01", "active": "yes"}],
            "billing": {"id": 1, "active": true},
            "shipping": {"active": "yes", "item_id": "01"},
            "wrap_a": 5,
            "wrap_b": "05",
            "sat_a": 7,
            "sat_b": "+7",
            "atomic_n_a": 9,
            "atomic_n_b": "09",
            "atomic_b_a": true,
            "atomic_b_b": "yes",
            "cow_ids": [3, "03"]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "matrix",
            "rows",
            "shipping",
            "wrap_b",
            "sat_b",
            "atomic_n_b",
            "atomic_b_b",
            "cow_ids",
        ]);

    app.post("/api/rec")
        .json(json!({
            "matrix": [[1, 2], [1, 3]],
            "rows": [{"id": 1, "active": true}, {"item_id": "2", "active": "yes"}],
            "billing": {"id": 1, "active": true},
            "shipping": {"active": "no", "item_id": "1"},
            "wrap_a": 5,
            "wrap_b": 6,
            "sat_a": 7,
            "sat_b": 8,
            "atomic_n_a": 9,
            "atomic_n_b": 10,
            "atomic_b_a": true,
            "atomic_b_b": "no",
            "cow_ids": [3, "4"]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn double_wrapped_option_items_still_run_implicit_each_rules_on_null() {
    #[derive(Deserialize, Validate)]
    struct Entry {
        #[validate(required)]
        name: String,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DoubleNullable {
        #[validate(each(required))]
        strings: Vec<Option<Option<String>>>,
        #[validate(each(required))]
        entries: Vec<Option<Option<Entry>>>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/dbl", |Valid(_): Valid<DoubleNullable>| async { "ok" });
            });
        })
        .create();

    app.post("/api/dbl")
        .json(json!({"strings": [null], "entries": [null]}))
        .await
        .assert_status(422)
        .assert_invalid(&["strings.0", "entries.0"]);

    app.post("/api/dbl")
        .json(json!({"strings": ["ok"], "entries": [{"name": "ok"}]}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn condition_matches_numeric_zero_and_one_against_bool_fields() {
    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct FlagConditions {
        flag: bool,
        #[validate(required_if(flag, 1))]
        when_one: Option<String>,
        #[validate(required_if(flag, 0))]
        when_zero: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/flags", |Valid(_): Valid<FlagConditions>| async { "ok" });
            });
        })
        .create();

    for truthy in [json!(true), json!("yes"), json!("on"), json!(1), json!("1")] {
        app.post("/api/flags")
            .json(json!({"flag": truthy}))
            .await
            .assert_status(422)
            .assert_invalid(&["when_one"])
            .assert_valid(&["when_zero"]);
    }

    for falsy in [json!(false), json!("no"), json!("off"), json!(0), json!("0")] {
        app.post("/api/flags")
            .json(json!({"flag": falsy}))
            .await
            .assert_status(422)
            .assert_invalid(&["when_zero"])
            .assert_valid(&["when_one"]);
    }
}

#[tokio::test]
async fn tuples_tuple_structs_and_fixed_arrays_reject_trailing_elements() {
    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only decoding is exercised")]
    struct Coords(i32, i32);

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code, reason = "only decoding is exercised")]
    enum Action {
        Move(i32, i32),
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct FixedShapes {
        pair: (String, u32),
        coords: Coords,
        fixed: [u32; 2],
        action: Action,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/fixed", |Valid(_): Valid<FixedShapes>| async { "ok" });
            });
        })
        .create();

    app.post("/api/fixed")
        .json(json!({
            "pair": ["alice", 1, "trailing"],
            "coords": [10, 20, 30],
            "fixed": [1, 2, 3],
            "action": { "move": [4, 5, 6] }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["pair", "coords", "fixed", "action"]);

    app.post("/api/fixed")
        .form([
            ("pair[0]", "alice"),
            ("pair[1]", "1"),
            ("pair[2]", "trailing"),
            ("coords[0]", "10"),
            ("coords[1]", "20"),
            ("coords[2]", "30"),
            ("fixed[0]", "1"),
            ("fixed[1]", "2"),
            ("fixed[2]", "3"),
            ("action[move][0]", "4"),
            ("action[move][1]", "5"),
            ("action[move][2]", "6"),
        ])
        .await
        .assert_status(422)
        .assert_invalid(&["pair", "coords", "fixed", "action"]);

    app.post("/api/fixed")
        .json(json!({
            "pair": ["alice", 1],
            "coords": [10, 20],
            "fixed": [1, 2],
            "action": { "move": [4, 5] }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn nested_maps_sets_tuples_and_enum_collections_preserve_canonical_schemas() {
    use std::collections::{HashMap, HashSet};
    use std::net::IpAddr;

    #[derive(Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    enum Role {
        Admin,
        Member,
    }

    #[derive(Deserialize, Validate)]
    struct Member {
        #[validate(required)]
        #[serde(alias = "n")]
        name: String,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DeepSchemas {
        #[validate(distinct)]
        uuid_maps: Vec<HashMap<uuid::Uuid, String>>,
        member_maps: Vec<HashMap<uuid::Uuid, Member>>,
        ip_maps: HashMap<String, HashMap<IpAddr, String>>,
        str_set_a: HashSet<String>,
        #[validate(different(str_set_a))]
        str_set_b: HashSet<String>,
        #[validate(distinct)]
        nested_str_sets: Vec<HashSet<String>>,
        #[validate(distinct)]
        nested_role_sets: Vec<HashSet<Role>>,
        #[validate(min_items(2))]
        set_of_lists: HashSet<Vec<String>>,
        tuple_a: (Vec<u32>, String),
        #[validate(different(tuple_a))]
        tuple_b: (Vec<u32>, String),
        #[validate(distinct)]
        set_tuples: Vec<(HashSet<String>, u32)>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/deep", |Valid(_): Valid<DeepSchemas>| async { "ok" });
            });
        })
        .create();

    app.post("/api/deep")
        .json(json!({
            "uuid_maps": [
                { "550e8400-e29b-41d4-a716-446655440000": "a" },
                { "550E8400-E29B-41D4-A716-446655440000": "a" }
            ],
            "member_maps": [
                {
                    "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" },
                    "550E8400-E29B-41D4-A716-446655440000": { "n": "Bob" }
                }
            ],
            "ip_maps": {
                "prod": {
                    "::1": "primary",
                    "0:0:0:0:0:0:0:1": "duplicate"
                }
            },
            "str_set_a": ["a", "b"],
            "str_set_b": ["b", "a", "a"],
            "nested_str_sets": [["x", "y"], ["y", "x", "y"]],
            "nested_role_sets": [["admin", "member"], ["member", "admin"]],
            "set_of_lists": [["a"], { "0": "a" }],
            "tuple_a": [[1, 2], "ok"],
            "tuple_b": [["1", "2"], "ok"],
            "set_tuples": [[["a", "b"], 1], [["b", "a"], "1"]]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "uuid_maps",
            "member_maps.0",
            "ip_maps.prod",
            "str_set_b",
            "nested_str_sets",
            "nested_role_sets",
            "set_of_lists",
            "tuple_b",
            "set_tuples",
        ]);

    app.post("/api/deep")
        .json(json!({
            "uuid_maps": [
                { "550e8400-e29b-41d4-a716-446655440000": "a" },
                { "660e8400-e29b-41d4-a716-446655440000": "a" }
            ],
            "member_maps": [
                { "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" } }
            ],
            "ip_maps": {
                "prod": { "::1": "primary", "127.0.0.1": "secondary" }
            },
            "str_set_a": ["a", "b"],
            "str_set_b": ["a", "c"],
            "nested_str_sets": [["x", "y"], ["x", "z"]],
            "nested_role_sets": [["admin"], ["member"]],
            "set_of_lists": [["a"], ["b"]],
            "tuple_a": [[1, 2], "ok"],
            "tuple_b": [[1, 3], "ok"],
            "set_tuples": [[["a", "b"], 1], [["a", "c"], 1]]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn password_scrubbing_covers_mismatched_shapes_type_aliased_tuples_cycles_and_aliased_dotted_rules() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    type CredPair = (String, Password);

    #[derive(Deserialize, Validate)]
    struct Account {
        secret: Password,
    }

    #[derive(Deserialize, Validate)]
    struct CycleNode {
        next: Option<Box<CycleNode>>,
    }

    #[derive(Deserialize, Validate)]
    struct Profile {
        #[serde(alias = "pass")]
        secret: String,
    }

    #[derive(Deserialize, Validate)]
    struct ScrubbingInput {
        #[validate(required)]
        label: String,
        creds: CredPair,
        pair: (String, Account),
        accounts: HashMap<String, Account>,
        direct: Account,
        cycle: Option<CycleNode>,
        #[serde(alias = "acct")]
        profile: Profile,
    }

    impl ValidatesRequest for ScrubbingInput {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules.field("profile.secret", [Rule::password()]))
        }
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                route.post("/scrub", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<ScrubbingInput>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let overlong = "X".repeat(73);

    // Trigger redirect with mismatched shapes, aliased dotted runtime password rules, and an overlong type-aliased tuple password.
    let response = app
        .post("/scrub")
        .header("referer", "/form")
        .form([
            ("label", ""),
            ("creds[0]", "alice"),
            ("creds[1]", overlong.as_str()),
            ("pair[0]", "bob"),
            ("pair[1][secret]", "S_TUPLE_MISMATCH"),
            ("pair[extra]", "bad"),
            ("accounts[][secret]", "S_MAP_MISMATCH"),
            ("direct[]", "S_OBJECT_MISMATCH"),
            ("profile[secret]", "S_DOTTED_PRIMARY"),
            ("acct[secret]", "S_DOTTED_ALIAS"),
            ("profile[pass]", "S_INNER_ALIAS"),
            ("acct[pass]", "S_BOTH_ALIASES"),
            ("acct[pass_confirmation]", "S_ALIAS_CONFIRM"),
        ])
        .await;
    response.assert_status(302);

    let old_input = app.get("/old").with_cookies_from(&response).await.json();
    let serialized_old = old_input.to_string();
    let debug = debug_output.lock().unwrap().clone();

    for secret in [
        overlong.as_str(),
        "S_TUPLE_MISMATCH",
        "S_MAP_MISMATCH",
        "S_OBJECT_MISMATCH",
        "S_DOTTED_PRIMARY",
        "S_DOTTED_ALIAS",
        "S_INNER_ALIAS",
        "S_BOTH_ALIASES",
        "S_ALIAS_CONFIRM",
    ] {
        assert!(
            !serialized_old.contains(secret),
            "old input leaked {secret}: {serialized_old}"
        );
        assert!(!debug.contains(secret), "Debug output leaked {secret}: {debug}");
    }

    // Verify 72-byte limit is enforced on `type CredPair = (String, Password)` even on JSON requests.
    let api_app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/scrub", |Valid(_): Valid<ScrubbingInput>| async { "ok" });
            });
        })
        .create();

    api_app
        .post("/api/scrub")
        .json(json!({
            "label": "ok",
            "creds": ["alice", overlong],
            "pair": ["bob", { "secret": "short-secret" }],
            "accounts": { "main": { "secret": "short-secret" } },
            "direct": { "secret": "short-secret" },
            "cycle": { "next": null },
            "profile": { "secret": "Str0ng!Pass123" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["creds.1"]);
}

#[tokio::test]
async fn multiple_of_handles_large_digit_strings_in_linear_time() {
    let not_divisible = format!("1{}", "2".repeat(1_800_000));
    let divisible = format!("3{}", "0".repeat(1_800_000));
    let rules = Rules::new().field("amount", [Rule::multiple_of(3)]);

    let started = std::time::Instant::now();
    let bad: serde_json::Map<String, Value> = serde_json::from_value(json!({ "amount": not_divisible })).unwrap();
    assert!(rules.validate(&bad).await.is_err());

    let good: serde_json::Map<String, Value> = serde_json::from_value(json!({ "amount": divisible })).unwrap();
    rules.validate(&good).await.unwrap();

    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "multiple_of took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn query_defaults_materialize_struct_default_options_sometimes_and_custom_default_fn() {
    use laravel::http::Query;

    #[laravel::query]
    #[serde(default)]
    struct StructDefaultQuery {
        mode: Option<String>,
        scope: Sometimes<String>,
        #[validate(prohibited_if(mode, "public"), prohibited_if(scope, "internal"))]
        secret: Option<String>,
    }

    impl Default for StructDefaultQuery {
        fn default() -> Self {
            Self {
                mode: Some("public".to_owned()),
                scope: Sometimes::Present("internal".to_owned()),
                secret: None,
            }
        }
    }

    #[laravel::query]
    #[serde(default = "custom_query_default")]
    struct CustomDefaultQuery {
        mode: Option<String>,
        #[validate(prohibited_if(mode, "public"))]
        secret: Option<String>,
    }

    fn custom_query_default() -> CustomDefaultQuery {
        CustomDefaultQuery {
            mode: Some("public".to_owned()),
            secret: None,
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/struct-default", |Query(q): Query<StructDefaultQuery>| async move {
                    Json(json!({ "mode": q.mode, "scope": q.scope.present(), "secret": q.secret }))
                });
                route.get("/custom-default", |Query(q): Query<CustomDefaultQuery>| async move {
                    Json(json!({ "mode": q.mode, "secret": q.secret }))
                });
            });
        })
        .create();

    // Missing `mode` and `scope` materialize from `Default::default()`, so `secret` is stripped.
    assert_eq!(
        app.get("/api/struct-default?secret=leaked").await.json(),
        json!({ "mode": "public", "scope": "internal", "secret": null })
    );
    // Overriding both allows `secret`.
    assert_eq!(
        app.get("/api/struct-default?mode=private&scope=external&secret=ok")
            .await
            .json(),
        json!({ "mode": "private", "scope": "external", "secret": "ok" })
    );
    // Struct-level `#[serde(default = "custom_query_default")]` also materializes its `Option` default.
    assert_eq!(
        app.get("/api/custom-default?secret=leaked").await.json(),
        json!({ "mode": "public", "secret": null })
    );
    assert_eq!(
        app.get("/api/custom-default?mode=private&secret=ok").await.json(),
        json!({ "mode": "private", "secret": "ok" })
    );
}

#[tokio::test]
async fn canonical_form_parity_covers_socket_addrs_civil_datetime_time_and_zoned_datetime() {
    use std::collections::{HashMap, HashSet};
    use std::net::{SocketAddr, SocketAddrV6};

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct ExtendedCanonical {
        addr_a: SocketAddr,
        #[validate(different(addr_a))]
        addr_b: SocketAddr,
        #[validate(min_items(2))]
        addr_set: HashSet<SocketAddrV6>,
        addr_map: HashMap<SocketAddr, String>,
        dt_a: laravel::time::civil::DateTime,
        #[validate(different(dt_a))]
        dt_b: laravel::time::civil::DateTime,
        time_a: laravel::time::civil::Time,
        #[validate(different(time_a))]
        time_b: laravel::time::civil::Time,
        zoned_a: laravel::time::ZonedDateTime,
        #[validate(different(zoned_a))]
        zoned_b: laravel::time::ZonedDateTime,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/ext-canonical", |Valid(_): Valid<ExtendedCanonical>| async { "ok" });
            });
        })
        .create();

    app.post("/api/ext-canonical")
        .json(json!({
            "addr_a": "[::1]:8080",
            "addr_b": "[0:0:0:0:0:0:0:1]:8080",
            "addr_set": ["[::1]:80", "[0:0::1]:80"],
            "addr_map": { "[::1]:80": "a", "[0:0:0:0:0:0:0:1]:80": "b" },
            "dt_a": "2025-01-01T12:00:00",
            "dt_b": "2025-01-01 12:00:00.000",
            "time_a": "12:00:00",
            "time_b": "12:00:00.000",
            "zoned_a": "2025-01-01T12:00:00Z[UTC]",
            "zoned_b": "2025-01-01T07:00:00-05:00[America/New_York]"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["addr_b", "addr_set", "addr_map", "dt_b", "time_b", "zoned_b"]);

    app.post("/api/ext-canonical")
        .json(json!({
            "addr_a": "[::1]:8080",
            "addr_b": "127.0.0.1:8080",
            "addr_set": ["[::1]:80", "[::2]:80"],
            "addr_map": { "[::1]:80": "a", "127.0.0.1:80": "b" },
            "dt_a": "2025-01-01T12:00:00",
            "dt_b": "2025-01-01T13:00:00",
            "time_a": "12:00:00",
            "time_b": "13:00:00",
            "zoned_a": "2025-01-01T12:00:00Z[UTC]",
            "zoned_b": "2025-01-01T08:00:00-05:00[America/New_York]"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn conditional_presence_rules_compare_array_and_object_expectations_canonically() {
    use std::collections::HashSet;

    #[derive(Deserialize, Validate)]
    struct Filter {
        #[serde(alias = "c")]
        code: u32,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct CompositeConditions {
        ids: Vec<u32>,
        #[validate(required_if(ids, [1, 2]))]
        reason: Option<String>,
        tags: HashSet<String>,
        #[validate(prohibited_if(tags, ["a", "b"]))]
        blocked: Option<String>,
        filter: Filter,
        #[validate(required_if(filter, json!({"code": 7})))]
        note: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/cond", |Valid(_): Valid<CompositeConditions>| async { "ok" });
            });
        })
        .create();

    app.post("/api/cond")
        .json(json!({
            "ids": ["1", "2"],
            "tags": ["b", "a", "a"],
            "blocked": "nope",
            "filter": { "c": "7" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["reason", "blocked", "note"]);

    app.post("/api/cond")
        .json(json!({
            "ids": ["1", "2"],
            "reason": "matched",
            "tags": ["a", "c"],
            "blocked": "allowed",
            "filter": { "c": "7" },
            "note": "present"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn text_rules_on_typed_numeric_fields_validate_canonical_decoded_text() {
    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct NumericText {
        #[validate(doesnt_start_with("9"))]
        account_id: u64,
        #[validate(not_regex(r"\A9"))]
        code: u64,
        #[validate(min_digits(4))]
        pin_num: u32,
        #[validate(digits(4))]
        pin_str: String,
        #[validate(doesnt_end_with("0"))]
        ratio: f64,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/num-text", |Valid(_): Valid<NumericText>| async { "ok" });
            });
        })
        .create();

    app.post("/api/num-text")
        .json(json!({
            "account_id": "+91234",
            "code": "091234",
            "pin_num": "0001",
            "pin_str": "0001",
            "ratio": "10."
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["account_id", "code", "pin_num", "ratio"])
        .assert_valid(&["pin_str"]);

    app.post("/api/num-text")
        .json(json!({
            "account_id": "12345",
            "code": "12345",
            "pin_num": "1234",
            "pin_str": "0001",
            "ratio": "10.5"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn runtime_dotted_rules_inherit_nested_comparison_and_collection_schemas() {
    use std::collections::HashSet;

    #[derive(Deserialize, Validate)]
    struct UserCreds {
        #[serde(alias = "u")]
        username: String,
        id: u32,
    }

    #[derive(Deserialize, Validate)]
    struct RuntimeDotted {
        items: Vec<UserCreds>,
        groups: Vec<HashSet<u32>>,
    }

    impl ValidatesRequest for RuntimeDotted {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules
                .field("items.0", [Rule::different("items.1")])
                .field("groups.0", [Rule::min_items(2)]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/runtime-dotted", |Valid(_): Valid<RuntimeDotted>| async { "ok" });
            });
        })
        .create();

    app.post("/api/runtime-dotted")
        .json(json!({
            "items": [
                { "username": "alice", "id": 1 },
                { "u": "alice", "id": "1" }
            ],
            "groups": [[1, "1"]]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items.0", "groups.0"]);

    app.post("/api/runtime-dotted")
        .json(json!({
            "items": [
                { "username": "alice", "id": 1 },
                { "u": "bob", "id": "2" }
            ],
            "groups": [[1, 2]]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn wrapped_and_keyed_ulids_reject_values_exceeding_128_bits() {
    use std::collections::HashMap;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct UlidContainers {
        ids: Vec<ulid::Ulid>,
        wrapped: Option<Box<ulid::Ulid>>,
        by_id: HashMap<ulid::Ulid, String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/ulids", |Valid(_): Valid<UlidContainers>| async { "ok" });
                route.post("/ulids-parse", |request: Request| async move {
                    let _ids: Vec<ulid::Ulid> = request.json()?;
                    Ok::<_, laravel::Error>("ok")
                });
            });
        })
        .create();

    let overflow = "80000000000000000000000000";
    let valid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    app.post("/api/ulids")
        .json(json!({
            "ids": [overflow],
            "wrapped": overflow,
            "by_id": { overflow: "a" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["ids.0", "wrapped", &format!("by_id.{overflow}")]);

    app.post("/api/ulids-parse")
        .json(json!([overflow]))
        .await
        .assert_status(422);

    app.post("/api/ulids")
        .json(json!({
            "ids": [valid],
            "wrapped": valid,
            "by_id": { valid: "a" }
        }))
        .await
        .assert_ok();

    app.post("/api/ulids-parse").json(json!([valid])).await.assert_ok();
}

#[tokio::test]
async fn confirmed_containers_and_nested_structs_with_passwords_scrub_confirmations() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize, Validate)]
    struct Creds {
        username: String,
        secret: Password,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct ConfirmedContainers {
        #[validate(required)]
        label: String,
        #[validate(confirmed)]
        creds: Creds,
        #[validate(confirmed)]
        bad_shape: Creds,
        #[validate(confirmed)]
        pair: (String, Password),
        #[validate(confirmed)]
        list: Vec<Password>,
        #[validate(confirmed)]
        map: HashMap<String, Password>,
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                route.post("/confirm", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<ConfirmedContainers>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let response = app
        .post("/confirm")
        .header("referer", "/form")
        .form([
            ("label", ""),
            ("creds[username]", "alice"),
            ("creds[secret]", "S_CREDS_MAIN"),
            ("creds_confirmation[username]", "alice"),
            ("creds_confirmation[secret]", "S_CREDS_CONFIRM"),
            ("bad_shape[username]", "bob"),
            ("bad_shape[secret]", "S_BAD_MAIN"),
            ("bad_shape_confirmation", "S_BAD_SHAPE_CONFIRM"),
            ("pair[0]", "carol"),
            ("pair[1]", "S_PAIR_MAIN"),
            ("pair_confirmation[0]", "carol"),
            ("pair_confirmation[1]", "S_PAIR_CONFIRM"),
            ("list[0]", "S_LIST_MAIN"),
            ("list_confirmation[0]", "S_LIST_CONFIRM"),
            ("map[primary]", "S_MAP_MAIN"),
            ("map_confirmation[primary]", "S_MAP_CONFIRM"),
        ])
        .await;
    response.assert_status(302);

    let old_input = app.get("/old").with_cookies_from(&response).await.json();
    let serialized_old = old_input.to_string();
    let debug = debug_output.lock().unwrap().clone();

    for secret in [
        "S_CREDS_MAIN",
        "S_CREDS_CONFIRM",
        "S_BAD_MAIN",
        "S_BAD_SHAPE_CONFIRM",
        "S_PAIR_MAIN",
        "S_PAIR_CONFIRM",
        "S_LIST_MAIN",
        "S_LIST_CONFIRM",
        "S_MAP_MAIN",
        "S_MAP_CONFIRM",
    ] {
        assert!(
            !serialized_old.contains(secret),
            "old input leaked {secret}: {serialized_old}"
        );
        assert!(!debug.contains(secret), "Debug output leaked {secret}: {debug}");
    }
    assert_eq!(old_input["creds"]["username"], "alice");
    assert_eq!(old_input["creds_confirmation"]["username"], "alice");
}

#[tokio::test]
async fn each_value_on_tuple_preserves_tuple_schema_passwords_and_max_bytes() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize, Validate)]
    struct TupleEach {
        #[validate(required)]
        label: String,
        creds: (String, Password),
        opt_creds: Option<(String, Option<Password>)>,
    }

    impl ValidatesRequest for TupleEach {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules
                .each_value("creds", [Rule::required()])
                .each_value("opt_creds", [Rule::min_length(3)]))
        }
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/tuple-each", |Valid(_): Valid<TupleEach>| async { "ok" });
            });
            routing.web(move |route: &mut Router| {
                route.post("/tuple-each-web", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<TupleEach>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let overlong = "P".repeat(73);

    // Overlong passwords fail to decode, so only declared rules run alongside them...
    app.post("/api/tuple-each")
        .json(json!({
            "label": "ok",
            "creds": ["", overlong],
            "opt_creds": ["ab", overlong]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["creds.1", "opt_creds.1"]);
    app.post("/api/tuple-each")
        .json(json!({
            "label": "ok",
            "creds": ["", "short-secret"],
            "opt_creds": ["abc", "short-secret"]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["creds.0"]);
    app.post("/api/tuple-each")
        .json(json!({
            "label": "ok",
            "creds": ["alice", "short-secret"],
            "opt_creds": ["ab", "short-secret"]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["opt_creds.0"]);

    app.post("/api/tuple-each")
        .json(json!({
            "label": "ok",
            "creds": ["alice", "short-secret"],
            "opt_creds": ["alice", null]
        }))
        .await
        .assert_ok();

    let response = app
        .post("/tuple-each-web")
        .header("referer", "/form")
        .form([
            ("label", ""),
            ("creds[0]", "alice"),
            ("creds[1]", "S_TUPLE_EACH_SECRET"),
            ("opt_creds[0]", "bob"),
            ("opt_creds[1]", "S_OPT_TUPLE_SECRET"),
        ])
        .await;
    response.assert_status(302);

    let old_input = app.get("/old").with_cookies_from(&response).await.json();
    let serialized_old = old_input.to_string();
    let debug = debug_output.lock().unwrap().clone();

    for secret in ["S_TUPLE_EACH_SECRET", "S_OPT_TUPLE_SECRET"] {
        assert!(!serialized_old.contains(secret), "old input leaked {secret}");
        assert!(!debug.contains(secret), "Debug leaked {secret}: {debug}");
    }
}

#[tokio::test]
async fn request_validate_hides_declared_passwords_before_authorize_and_rules_fail() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize, Validate)]
    struct DeniedForm {
        secret_phrase: Password,
    }

    impl ValidatesRequest for DeniedForm {
        async fn authorize(request: &Request) -> laravel::Result<bool> {
            let inside_debug = format!("{request:?}");
            assert!(
                !inside_debug.contains("S_DENIED_SECRET"),
                "Debug inside authorize leaked secret: {inside_debug}"
            );
            assert!(
                !inside_debug.contains("S_DENIED_CONFIRM"),
                "Debug inside authorize leaked confirmation: {inside_debug}"
            );
            Ok(false)
        }
    }

    #[derive(Deserialize, Validate)]
    struct BrokenRulesForm {
        passcode: Password,
    }

    impl ValidatesRequest for BrokenRulesForm {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, _: Rules) -> laravel::Result<Rules> {
            Err(laravel::Error::msg("rules lookup failed"))
        }
    }

    let captured_403 = Arc::new(Mutex::new(String::new()));
    let captured_500 = Arc::new(Mutex::new(String::new()));
    let c403 = captured_403.clone();
    let c500 = captured_500.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(move |route: &mut Router| {
                route.post("/denied", move |request: Request| {
                    let c403 = c403.clone();
                    async move {
                        let result = request.validate::<DeniedForm>().await;
                        *c403.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.post("/broken", move |request: Request| {
                    let c500 = c500.clone();
                    async move {
                        let result = request.validate::<BrokenRulesForm>().await;
                        *c500.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
            });
        })
        .create();

    app.post("/api/denied")
        .json(json!({
            "secret_phrase": "S_DENIED_SECRET",
            "secret_phrase_confirmation": "S_DENIED_CONFIRM"
        }))
        .await
        .assert_status(403);

    let debug_403 = captured_403.lock().unwrap().clone();
    assert!(!debug_403.contains("S_DENIED_SECRET"), "403 Debug leaked: {debug_403}");
    assert!(
        !debug_403.contains("S_DENIED_CONFIRM"),
        "403 Debug leaked confirmation: {debug_403}"
    );

    app.post("/api/broken")
        .json(json!({ "passcode": "S_BROKEN_SECRET" }))
        .await
        .assert_status(500);

    let debug_500 = captured_500.lock().unwrap().clone();
    assert!(!debug_500.contains("S_BROKEN_SECRET"), "500 Debug leaked: {debug_500}");
}

#[tokio::test]
async fn opaque_type_aliases_newtypes_and_enums_containing_password_scrub_and_enforce_max_bytes() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    enum Role {
        Admin,
        Member,
    }

    type CredPair = (Role, Password);

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only validation and scrubbing are exercised")]
    struct Secret(Password);

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code, reason = "only validation and scrubbing are exercised")]
    enum ExternalAuth {
        Pw(Password),
        Nested { secret: Password },
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    #[expect(dead_code, reason = "only validation and scrubbing are exercised")]
    enum TaggedAuth {
        Pw { secret: Password },
        Guest,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only validation and scrubbing are exercised")]
    enum UntaggedAuth {
        Code(u32),
        Pw(Password),
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct OpaquePasswords {
        #[validate(required)]
        label: String,
        #[validate(confirmed)]
        cred: CredPair,
        secret: Secret,
        ext: ExternalAuth,
        ext_nested: ExternalAuth,
        tagged: TaggedAuth,
        untagged: UntaggedAuth,
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/opaque", |Valid(_): Valid<OpaquePasswords>| async { "ok" });
            });
            routing.web(move |route: &mut Router| {
                route.post("/opaque-web", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<OpaquePasswords>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let overlong = "Z".repeat(73);

    // Every wrapped `Password` enforces the 72-byte limit.
    let invalid = app
        .post("/api/opaque")
        .json(json!({
            "label": "ok",
            "cred": ["admin", overlong],
            "cred_confirmation": ["admin", overlong],
            "secret": overlong,
            "ext": { "pw": overlong },
            "ext_nested": { "nested": { "secret": overlong } },
            "tagged": { "kind": "pw", "secret": overlong },
            "untagged": overlong
        }))
        .await;
    invalid
        .assert_status(422)
        .assert_invalid(&["cred.1", "secret", "ext", "ext_nested.secret", "tagged", "untagged"]);

    // Valid values pass.
    app.post("/api/opaque")
        .json(json!({
            "label": "ok",
            "cred": ["admin", "short-1"],
            "cred_confirmation": ["admin", "short-1"],
            "secret": "short-2",
            "ext": { "pw": "short-3" },
            "ext_nested": { "nested": { "secret": "short-4" } },
            "tagged": { "kind": "pw", "secret": "short-5" },
            "untagged": "short-6"
        }))
        .await
        .assert_ok();

    // Web redirect failure scrubs every wrapped `Password` (and `cred_confirmation`) from `_old_input` and `Debug`.
    let response = app
        .post("/opaque-web")
        .header("referer", "/form")
        .form([
            ("label", ""),
            ("cred[0]", "admin"),
            ("cred[1]", "S_CREDPAIR_SECRET"),
            ("cred_confirmation[0]", "admin"),
            ("cred_confirmation[1]", "S_CREDPAIR_CONFIRM"),
            ("secret", "S_NEWTYPE_SECRET"),
            ("ext[pw]", "S_EXT_SECRET"),
            ("ext_nested[nested][secret]", "S_EXT_NESTED_SECRET"),
            ("tagged[kind]", "pw"),
            ("tagged[secret]", "S_TAGGED_SECRET"),
            ("untagged", "S_UNTAGGED_SECRET"),
        ])
        .await;
    response.assert_status(302);

    let old_input = app.get("/old").with_cookies_from(&response).await.json();
    let serialized_old = old_input.to_string();
    let debug = debug_output.lock().unwrap().clone();

    for secret in [
        "S_CREDPAIR_SECRET",
        "S_CREDPAIR_CONFIRM",
        "S_NEWTYPE_SECRET",
        "S_EXT_SECRET",
        "S_EXT_NESTED_SECRET",
        "S_TAGGED_SECRET",
        "S_UNTAGGED_SECRET",
    ] {
        assert!(
            !serialized_old.contains(secret),
            "old input leaked {secret}: {serialized_old}"
        );
        assert!(!debug.contains(secret), "Debug leaked {secret}: {debug}");
    }
}

#[tokio::test]
async fn peel_wrappers_preserves_set_deduplication_and_map_key_kind_under_and() {
    use std::collections::{HashMap, HashSet};

    #[derive(Deserialize, Validate)]
    struct WrappedCollections {
        #[validate(each(min_items(2)))]
        sets: Vec<HashSet<u32>>,
        #[validate(each(min_items(2)))]
        set_map: HashMap<String, HashSet<u32>>,
        #[validate(each(min_items(2)))]
        uuid_maps: Vec<HashMap<uuid::Uuid, String>>,
        #[validate(each(required))]
        dotted_sets: Vec<HashSet<u32>>,
    }

    impl ValidatesRequest for WrappedCollections {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules.field("dotted_sets.0", [Rule::min_items(2)]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wrapped-colls", |Valid(_): Valid<WrappedCollections>| async { "ok" });
            });
        })
        .create();

    app.post("/api/wrapped-colls")
        .json(json!({
            "sets": [[1, "1"]],
            "set_map": { "a": [2, "2"] },
            "uuid_maps": [{
                "550e8400-e29b-41d4-a716-446655440000": "a",
                "550E8400-E29B-41D4-A716-446655440000": "b"
            }],
            "dotted_sets": [[3, "3"]]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["sets.0", "set_map.a", "uuid_maps.0", "dotted_sets.0"]);

    app.post("/api/wrapped-colls")
        .json(json!({
            "sets": [[1, "2"]],
            "set_map": { "a": [2, "3"] },
            "uuid_maps": [{
                "550e8400-e29b-41d4-a716-446655440000": "a",
                "660e8400-e29b-41d4-a716-446655440000": "b"
            }],
            "dotted_sets": [[3, "4"]]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn tuple_fields_enforce_canonical_distinct_contains_and_doesnt_contain() {
    use std::collections::HashSet;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct TupleRules {
        #[validate(distinct)]
        nums: (u32, u32),
        #[validate(distinct)]
        uuids: (uuid::Uuid, uuid::Uuid),
        #[validate(distinct)]
        sets: (HashSet<u32>, HashSet<u32>),
        #[validate(contains(1))]
        has_num: (u32, String),
        #[validate(doesnt_contain("550E8400-E29B-41D4-A716-446655440000"))]
        no_uuid: (u32, uuid::Uuid),
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/tuple-rules", |Valid(_): Valid<TupleRules>| async { "ok" });
            });
        })
        .create();

    app.post("/api/tuple-rules")
        .json(json!({
            "nums": [1, "1"],
            "uuids": [
                "550e8400-e29b-41d4-a716-446655440000",
                "550E8400-E29B-41D4-A716-446655440000"
            ],
            "sets": [[1, 2], ["2", "1"]],
            "has_num": ["2", "ok"],
            "no_uuid": [1, "550e8400-e29b-41d4-a716-446655440000"]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["nums", "uuids", "sets", "has_num", "no_uuid"]);

    app.post("/api/tuple-rules")
        .json(json!({
            "nums": [1, "2"],
            "uuids": [
                "550e8400-e29b-41d4-a716-446655440000",
                "660e8400-e29b-41d4-a716-446655440000"
            ],
            "sets": [[1, 2], ["2", "3"]],
            "has_num": ["1", "ok"],
            "no_uuid": [1, "660e8400-e29b-41d4-a716-446655440000"]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn wrapped_and_enum_ulids_reject_overflow_in_typed_deserializer() {
    use std::collections::HashMap;

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code, reason = "only typed deserialization is exercised")]
    enum UlidAction {
        ById(ulid::Ulid),
        Opt(Option<ulid::Ulid>),
        Pair(Box<ulid::Ulid>, u32),
        Named { id: Option<ulid::Ulid> },
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed deserialization is exercised")]
    struct ParsedUlids {
        opt: Option<ulid::Ulid>,
        boxed: Box<ulid::Ulid>,
        opt_box: Option<Box<ulid::Ulid>>,
        map: HashMap<Box<ulid::Ulid>, String>,
        action_by_id: UlidAction,
        action_opt: UlidAction,
        action_pair: UlidAction,
        action_named: UlidAction,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/parse-ulids", |request: Request| async move {
                    let _: ParsedUlids = request.parse()?;
                    Ok::<_, laravel::Error>("ok")
                });
            });
        })
        .create();

    let overflow = "80000000000000000000000000";
    let valid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    app.post("/api/parse-ulids")
        .json(json!({
            "opt": overflow,
            "boxed": overflow,
            "opt_box": overflow,
            "map": { overflow: "a" },
            "action_by_id": { "by_id": overflow },
            "action_opt": { "opt": overflow },
            "action_pair": { "pair": [overflow, 1] },
            "action_named": { "named": { "id": overflow } }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "opt",
            "boxed",
            "opt_box",
            &format!("map.{overflow}"),
            "action_by_id",
            "action_opt",
            "action_pair.0",
            "action_named.id",
        ]);

    app.post("/api/parse-ulids")
        .json(json!({
            "opt": null,
            "boxed": valid,
            "opt_box": valid,
            "map": { valid: "a" },
            "action_by_id": { "by_id": valid },
            "action_opt": { "opt": null },
            "action_pair": { "pair": [valid, 1] },
            "action_named": { "named": { "id": valid } }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn generic_structs_preserve_nested_map_key_kinds_and_set_schemas() {
    use std::collections::HashMap;

    #[derive(Deserialize, Validate)]
    struct Member {
        #[validate(required)]
        name: String,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Matrix<T> {
        grid: Vec<HashMap<uuid::Uuid, T>>,
        #[validate(each(min_items(2)))]
        checked: Vec<HashMap<uuid::Uuid, T>>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/matrix", |Valid(_): Valid<Matrix<Member>>| async { "ok" });
            });
        })
        .create();

    app.post("/api/matrix")
        .json(json!({
            "grid": [{
                "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" },
                "550E8400-E29B-41D4-A716-446655440000": { "name": "Bob" }
            }],
            "checked": [{
                "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" },
                "550E8400-E29B-41D4-A716-446655440000": { "name": "Bob" }
            }]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["grid.0", "checked.0"]);

    app.post("/api/matrix")
        .json(json!({
            "grid": [{
                "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" }
            }],
            "checked": [{
                "550e8400-e29b-41d4-a716-446655440000": { "name": "Alice" },
                "660e8400-e29b-41d4-a716-446655440000": { "name": "Bob" }
            }]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn query_nested_defaulted_struct_merges_missing_fields_for_cross_field_rules() {
    fn default_mode() -> String {
        "public".to_owned()
    }

    #[derive(Deserialize, serde::Serialize, Validate)]
    struct Filter {
        #[serde(default = "default_mode", alias = "m")]
        mode: String,
        #[serde(default)]
        unused: Option<String>,
    }

    impl Default for Filter {
        fn default() -> Self {
            Self {
                mode: default_mode(),
                unused: None,
            }
        }
    }

    #[laravel::query]
    struct Search {
        #[default]
        #[serde(alias = "f")]
        filter: Filter,
        #[validate(prohibited_if(filter.mode, "public"))]
        secret: String,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/search", |request: Request| async move {
                    let search: Search = request.query().await?;
                    Ok::<_, laravel::Error>(format!("{}:{}", search.filter.mode, search.secret))
                });
            });
        })
        .create();

    // Partial nested object still inherits `filter.mode = "public"`, triggering `prohibited_if`.
    app.get("/api/search?filter[unused]=1&secret=top")
        .await
        .assert_status(400);

    // Works through the outer serde alias as well.
    app.get("/api/search?f[unused]=1&secret=top").await.assert_status(400);

    // Overriding `filter.mode` via primary name or inner alias allows `secret`.
    app.get("/api/search?filter[mode]=private&secret=top")
        .await
        .assert_ok()
        .assert_see("private:top");

    app.get("/api/search?f[m]=private&secret=top")
        .await
        .assert_ok()
        .assert_see("private:top");
}

#[tokio::test]
async fn canonical_form_parity_holds_for_pathbuf_signed_duration_and_duration() {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::time::Duration;

    use laravel::time::{ExactDuration, SignedDuration};

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct CanonicalExtra {
        #[validate(min_items(2))]
        path_set: HashSet<PathBuf>,
        path_map: HashMap<PathBuf, String>,
        #[validate(distinct)]
        paths: Vec<PathBuf>,
        path_a: PathBuf,
        #[validate(different(path_a), not_one_of("a/b"))]
        path_b: PathBuf,
        #[validate(min_items(2))]
        signed_set: HashSet<SignedDuration>,
        signed_map: HashMap<SignedDuration, String>,
        signed_a: SignedDuration,
        #[validate(different(signed_a), not_one_of("PT1M"))]
        signed_b: SignedDuration,
        #[validate(min_items(2))]
        dur_set: HashSet<Duration>,
        #[validate(distinct)]
        exact_list: Vec<ExactDuration>,
        dur_a: Duration,
        #[validate(different(dur_a))]
        dur_b: ExactDuration,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/canonical-extra", |Valid(_): Valid<CanonicalExtra>| async { "ok" });
            });
        })
        .create();

    app.post("/api/canonical-extra")
        .json(json!({
            "path_set": ["a/b", "a//b", "a/./b", "a/b/"],
            "path_map": { "a/b": "1", "a/./b/": "2" },
            "paths": ["x/y", "x//y"],
            "path_a": "a/b",
            "path_b": "a/./b",
            "signed_set": ["PT60S", "PT1M"],
            "signed_map": { "PT60S": "1", "PT1M": "2" },
            "signed_a": "PT60S",
            "signed_b": "PT1M",
            "dur_set": [
                { "secs": 1, "nanos": 0 },
                { "secs": "1", "nanos": "0" },
                { "secs": 0, "nanos": 1_000_000_000 }
            ],
            "exact_list": [
                { "secs": 2, "nanos": 0 },
                { "secs": "1", "nanos": "1000000000" }
            ],
            "dur_a": { "secs": 5, "nanos": 0 },
            "dur_b": { "secs": "5", "nanos": "0" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "path_set",
            "path_map",
            "paths",
            "path_b",
            "signed_set",
            "signed_map",
            "signed_b",
            "dur_set",
            "exact_list",
            "dur_b",
        ]);

    app.post("/api/canonical-extra")
        .json(json!({
            "path_set": ["a/b", "a/c"],
            "path_map": { "a/b": "1", "a/c": "2" },
            "paths": ["x/y", "x/z"],
            "path_a": "a/b",
            "path_b": "a/c",
            "signed_set": ["PT60S", "PT61S"],
            "signed_map": { "PT60S": "1", "PT2M": "2" },
            "signed_a": "PT60S",
            "signed_b": "PT2M",
            "dur_set": [
                { "secs": 1, "nanos": 0 },
                { "secs": 2, "nanos": 0 }
            ],
            "exact_list": [
                { "secs": 1, "nanos": 0 },
                { "secs": 2, "nanos": 0 }
            ],
            "dur_a": { "secs": 5, "nanos": 0 },
            "dur_b": { "secs": 6, "nanos": 0 }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn typed_unit_and_unit_struct_reject_non_null_inputs() {
    #[derive(Deserialize)]
    struct Marker;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed deserialization is exercised")]
    struct UnitPayload {
        unit: (),
        marker: Marker,
        opt_unit: Option<()>,
        name: String,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/unit", |request: Request| async move {
                    let _: UnitPayload = request.parse()?;
                    Ok::<_, laravel::Error>("ok")
                });
            });
        })
        .create();

    for bad in [json!("not-null"), json!(123), json!(true), json!([]), json!({})] {
        app.post("/api/unit")
            .json(json!({
                "unit": bad,
                "marker": bad,
                "opt_unit": bad
            }))
            .await
            .assert_status(422)
            .assert_invalid(&["unit", "marker", "opt_unit", "name"]);
    }

    app.post("/api/unit")
        .json(json!({
            "unit": null,
            "marker": null,
            "opt_unit": null,
            "name": "ok"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn decimal_rejects_underscore_spellings_across_rules_sets_maps_and_conditionals() {
    use std::collections::{HashMap, HashSet};

    use laravel::numeric::Decimal;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    struct Price(Decimal);

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DecimalPayload {
        #[validate(not_one_of("1000"))]
        amount: Decimal,
        #[validate(min_items(2), distinct)]
        set: HashSet<Decimal>,
        map: HashMap<Decimal, String>,
        trigger: Decimal,
        #[validate(prohibited_if(trigger, "1000"))]
        secret: Option<String>,
        opt: Option<Decimal>,
        boxed: Box<Decimal>,
        list: Vec<Decimal>,
        price: Price,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/decimal", |Valid(_): Valid<DecimalPayload>| async { "ok" });
            });
        })
        .create();

    // Underscore-separated spellings must be rejected everywhere so they cannot bypass
    // `not_one_of`, `HashSet` `min_items`/`distinct`, `HashMap` colliding keys, or `prohibited_if`.
    app.post("/api/decimal")
        .json(json!({
            "amount": "1_000",
            "set": ["1_000", "1000"],
            "map": { "1_000": "a", "1000": "b" },
            "trigger": "1_000",
            "secret": "top",
            "opt": "2_500.50",
            "boxed": "3_000",
            "list": ["4_000"],
            "price": "5_000"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "amount",
            "set.0",
            "map.1_000",
            "trigger",
            "opt",
            "boxed",
            "list.0",
            "price",
        ]);

    // Standard decimal spellings still decode and enforce canonical rules.
    app.post("/api/decimal")
        .json(json!({
            "amount": "1000.00",
            "set": ["1000", "1000.0"],
            "map": { "1000": "a", "1000.0": "b" },
            "trigger": "1000.0",
            "secret": "top",
            "opt": null,
            "boxed": "3000",
            "list": ["4000.25"],
            "price": "5000"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["amount", "set", "map", "secret"]);

    app.post("/api/decimal")
        .json(json!({
            "amount": "999.99",
            "set": ["1000", "2000"],
            "map": { "1000": "a", "2000": "b" },
            "trigger": "500",
            "secret": "top",
            "opt": "2500.50",
            "boxed": "3000",
            "list": ["4000.25"],
            "price": "5000"
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn query_partial_map_and_nested_struct_defaults_match_serde_decoding() {
    use std::collections::HashMap;

    #[derive(Deserialize, Serialize, Validate)]
    struct Bounds {
        min: u32,
        #[serde(default)]
        max: u32,
    }

    #[derive(Deserialize, Serialize, Validate)]
    #[serde(default)]
    struct StructDefaultFilter {
        mode: String,
    }

    impl Default for StructDefaultFilter {
        fn default() -> Self {
            Self {
                mode: "public".to_owned(),
            }
        }
    }

    #[laravel::query]
    struct SearchBounds {
        #[default = Bounds { min: 1, max: 50 }]
        bounds: Bounds,
        #[validate(prohibited_if(bounds.max, 0))]
        flag: String,
    }

    #[laravel::query]
    struct SearchMap {
        #[default = HashMap::from([("role".to_owned(), "admin".to_owned()), ("env".to_owned(), "prod".to_owned())])]
        #[validate(min_items(2), required_keys("role"))]
        tags: HashMap<String, String>,
    }

    #[laravel::query]
    struct SearchStructDefault {
        filter: StructDefaultFilter,
        #[validate(prohibited_if(filter.mode, "public"))]
        secret: String,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/bounds", |request: Request| async move {
                    let search: SearchBounds = request.query().await?;
                    Ok::<_, laravel::Error>(format!("{}:{}:{}", search.bounds.min, search.bounds.max, search.flag))
                });
                route.get("/map", |request: Request| async move {
                    let search: SearchMap = request.query().await?;
                    Ok::<_, laravel::Error>(format!(
                        "len={}:has_role={}:role={:?}",
                        search.tags.len(),
                        search.tags.contains_key("role"),
                        search.tags.get("role")
                    ))
                });
                route.get("/struct-default", |request: Request| async move {
                    let search: SearchStructDefault = request.query().await?;
                    Ok::<_, laravel::Error>(format!("{}:{}", search.filter.mode, search.secret))
                });
            });
        })
        .create();

    // Partial nested struct `bounds[min]=5` decodes `max` via `Bounds`'s own `#[serde(default)]` = 0
    // (NOT `50` from `SearchBounds`), so `prohibited_if(bounds.max, 0)` rejects `flag`.
    app.get("/api/bounds?bounds[min]=5&flag=yes").await.assert_status(400);

    // Absent `bounds` uses `SearchBounds`'s default (`max: 50`), so `flag` is allowed.
    app.get("/api/bounds?flag=yes").await.assert_ok().assert_see("1:50:yes");

    // Explicitly supplying `bounds[max]=10` allows `flag`.
    app.get("/api/bounds?bounds[min]=5&bounds[max]=10&flag=yes")
        .await
        .assert_ok()
        .assert_see("5:10:yes");

    // Partial map `tags[only]=1` must NOT inherit default entries (`role=admin, env=prod`) from `SearchMap`
    // to falsely pass `min_items(2)` or `has_keys("role")`. Failing validation strips lenient `tags` and falls
    // back to the 2-entry default.
    app.get("/api/map?tags[only]=1")
        .await
        .assert_ok()
        .assert_see("len=2:has_role=true:role=Some(\"admin\")");

    // A submitted 2-entry map without `role` fails `has_keys("role")` (must NOT inherit `role=admin`
    // from the parent default), stripping lenient `tags` to fall back to the default.
    app.get("/api/map?tags[a]=1&tags[b]=2")
        .await
        .assert_ok()
        .assert_see("len=2:has_role=true:role=Some(\"admin\")");

    // A submitted 2-entry map with `role=guest` passes with its exact submitted entries.
    app.get("/api/map?tags[role]=guest&tags[b]=2")
        .await
        .assert_ok()
        .assert_see("len=2:has_role=true:role=Some(\"guest\")");

    // Required nested struct with struct-level `#[serde(default)]` still materializes its own default.
    app.get("/api/struct-default?filter[unused]=1&secret=top")
        .await
        .assert_status(400);
    app.get("/api/struct-default?filter[mode]=private&secret=top")
        .await
        .assert_ok()
        .assert_see("private:top");
}

#[tokio::test]
async fn query_with_serde_default_and_deny_unknown_fields_rejects_unknown_params() {
    #[laravel::query]
    #[serde(default, deny_unknown_fields)]
    struct StrictSearch {
        #[serde(alias = "p")]
        page: u32,
        q: String,
    }

    impl Default for StrictSearch {
        fn default() -> Self {
            Self {
                page: 1,
                q: String::new(),
            }
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/strict", |request: Request| async move {
                    let search: StrictSearch = request.query().await?;
                    Ok::<_, laravel::Error>(format!("{}:{}", search.page, search.q))
                });
            });
        })
        .create();

    // Unknown parameters must be rejected with 400 rather than stripped by `Lenient::All`.
    app.get("/api/strict?extra=1")
        .await
        .assert_status(400)
        .assert_invalid(&["extra"]);

    // Known fields (and aliases) remain lenient and fall back to defaults when invalid.
    app.get("/api/strict?page=abc&q=rust")
        .await
        .assert_ok()
        .assert_see("1:rust");
    app.get("/api/strict?p=abc&q=go").await.assert_ok().assert_see("1:go");
}

#[tokio::test]
async fn runtime_each_value_on_map_without_derive_each_preserves_map_and_tuple_schema() {
    use std::collections::HashMap;

    #[derive(Deserialize, Validate)]
    struct LineItem {
        #[validate(required, min_length(3))]
        sku: String,
    }

    type AliasedMap = HashMap<u32, (LineItem, String)>;

    #[derive(Deserialize, Validate)]
    struct RuntimeMapRules {
        items: HashMap<u32, (LineItem, String)>,
        labels: HashMap<String, String>,
        aliased: AliasedMap,
    }

    impl laravel::validation::ValidatesRequest for RuntimeMapRules {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            Ok(rules
                .each_value("items", [Rule::required()])
                .each_value("labels", [Rule::required(), Rule::max_length(5)])
                .each_value("aliased", [Rule::required()]))
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/runtime-maps", |Valid(_): Valid<RuntimeMapRules>| async { "ok" });
            });
        })
        .create();

    // String map keys, nested tuple `LineItem` rules, and colliding numeric map keys all stay intact.
    app.post("/api/runtime-maps")
        .json(json!({
            "items": { "1": [{ "sku": "ab" }, "note"] },
            "labels": { "home": "too-long-label" },
            "aliased": { "1": [{ "sku": "abc" }, "a"] }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items.1.0.sku", "labels.home"]);
    app.post("/api/runtime-maps")
        .json(json!({
            "items": { "1": [{ "sku": "ab" }, "note"] },
            "labels": { "home": "ok" },
            "aliased": { "1": [{ "sku": "abc" }, "a"], "01": [{ "sku": "def" }, "b"] }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items.1.0.sku", "aliased.01"]);

    // Non-canonical numeric keys on direct `items` are also rejected.
    app.post("/api/runtime-maps")
        .json(json!({
            "items": { "1": [{ "sku": "abc" }, "a"], "01": [{ "sku": "def" }, "b"] },
            "labels": { "home": "ok" },
            "aliased": { "1": [{ "sku": "abc" }, "a"] }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items.01"]);

    // Valid maps pass both runtime `each_value` and nested tuple/struct rules.
    app.post("/api/runtime-maps")
        .json(json!({
            "items": { "1": [{ "sku": "abc" }, "note"] },
            "labels": { "home": "ok" },
            "aliased": { "2": [{ "sku": "xyz" }, "ok"] }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn top_level_flatten_tag_and_untagged_scrub_passwords_from_old_input_and_debug() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct Creds {
        secret: Password,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct FlatLogin {
        email: String,
        #[serde(flatten)]
        creds: Creds,
    }

    impl Validate for FlatLogin {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for FlatLogin {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum TaggedLogin {
        Login { email: String, secret: Password },
    }

    impl Validate for TaggedLogin {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for TaggedLogin {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum UntaggedLogin {
        WithCreds { email: String, creds: Creds },
        Guest { guest: bool },
    }

    impl Validate for UntaggedLogin {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for UntaggedLogin {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    let debug_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = debug_log.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                let c1 = captured.clone();
                route.post("/flat", move |request: Request| {
                    let c1 = c1.clone();
                    async move {
                        let result = request.validate::<FlatLogin>().await;
                        c1.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c2 = captured.clone();
                route.post("/tagged", move |request: Request| {
                    let c2 = c2.clone();
                    async move {
                        let result = request.validate::<TaggedLogin>().await;
                        c2.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c3 = captured;
                route.post("/untagged", move |request: Request| {
                    let c3 = c3.clone();
                    async move {
                        let result = request.validate::<UntaggedLogin>().await;
                        c3.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let overlong = "X".repeat(73);

    // 1. Top-level `#[serde(flatten)]` with mismatched confirmation and invalid email triggers redirect.
    let response = app
        .post("/flat")
        .header("referer", "/form")
        .form([
            ("email", "not-an-email"),
            ("secret", "flat-super-secret"),
            ("secret_confirmation", "flat-confirm-typo"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("not-an-email"), "old input kept email: {old_text}");
    assert!(
        !old_text.contains("flat-super-secret"),
        "old input leaked flatten password: {old_text}"
    );
    assert!(
        !old_text.contains("flat-confirm-typo"),
        "old input leaked flatten confirmation: {old_text}"
    );

    // 2. Top-level `#[serde(tag = "kind")]` with overlong password (>72 bytes) also scrubs before failing.
    let response = app
        .post("/tagged")
        .header("referer", "/form")
        .form([
            ("kind", "login"),
            ("email", "user@example.com"),
            ("secret", overlong.as_str()),
            ("secret_confirmation", "tagged-confirm-typo"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(
        !old_text.contains(&overlong),
        "old input leaked tagged overlong password: {old_text}"
    );
    assert!(
        !old_text.contains("tagged-confirm-typo"),
        "old input leaked tagged confirmation: {old_text}"
    );

    // 3. Top-level `#[serde(untagged)]` with nested `creds` + `creds_confirmation`.
    let response = app
        .post("/untagged")
        .header("referer", "/form")
        .form([
            ("email", "not-an-email"),
            ("creds[secret]", "untagged-secret-pw"),
            ("creds_confirmation[secret]", "untagged-confirm-pw"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(
        !old_text.contains("untagged-secret-pw"),
        "old input leaked untagged password: {old_text}"
    );
    assert!(
        !old_text.contains("untagged-confirm-pw"),
        "old input leaked untagged confirmation: {old_text}"
    );

    // None of the captured `Request::Debug` outputs may contain any plaintext password or confirmation.
    let all_debug = debug_log.lock().unwrap().join("\n");
    for leaked in [
        "flat-super-secret",
        "flat-confirm-typo",
        overlong.as_str(),
        "tagged-confirm-typo",
        "untagged-secret-pw",
        "untagged-confirm-pw",
    ] {
        assert!(
            !all_debug.contains(leaked),
            "Request::Debug leaked `{leaked}`: {all_debug}"
        );
    }
}

#[tokio::test]
async fn request_json_scrubs_nested_password_confirmations_from_debug_and_form_input() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct Creds {
        secret: Password,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct Payload {
        email: String,
        creds: Creds,
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                route.post("/json-pw", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.json::<Payload>();
                        *captured.lock().unwrap() = format!("{request:?}");
                        let _ = result?;
                        laravel::validation::invalid!("email" => "Taken.");
                        #[expect(unreachable_code, reason = "`invalid!` returns early")]
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let response = app
        .post("/json-pw")
        .header("referer", "/form")
        .header("accept", "text/html")
        .header("content-type", "application/json")
        .body(
            json!({
                "email": "user@example.com",
                "creds": { "secret": "json-primary-secret" },
                "creds_confirmation": { "secret": "json-nested-confirm-secret" }
            })
            .to_string(),
        )
        .await;
    response.assert_status(302);

    let debug = debug_output.lock().unwrap().clone();
    assert!(
        !debug.contains("json-primary-secret"),
        "debug leaked primary password: {debug}"
    );
    assert!(
        !debug.contains("json-nested-confirm-secret"),
        "debug leaked nested confirmation password: {debug}"
    );

    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(
        old_text.contains("user@example.com"),
        "old input kept email: {old_text}"
    );
    assert!(
        !old_text.contains("json-primary-secret"),
        "old input leaked primary password: {old_text}"
    );
    assert!(
        !old_text.contains("json-nested-confirm-secret"),
        "old input leaked nested confirmation password: {old_text}"
    );
}

#[tokio::test]
async fn recovered_untagged_password_too_long_does_not_corrupt_sibling_errors() {
    use laravel::hash::Password;

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only error reporting is exercised")]
    enum Choice {
        WithPassword { password: Password },
        WithCode { code: String },
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only error reporting is exercised")]
    enum OtherChoice {
        Num(u32),
        Flag(bool),
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only error reporting is exercised")]
    struct SiblingPayload {
        choice: Choice,
        other: uuid::Uuid,
        other_enum: OtherChoice,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only error reporting is exercised")]
    struct FlattenedPayload {
        #[serde(flatten)]
        choice: Choice,
        other: uuid::Uuid,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/sibling", |request: Request| async move {
                    let _: SiblingPayload = request.parse()?;
                    Ok::<_, laravel::Error>("ok")
                });
                route.post("/flat-sibling", |request: Request| async move {
                    let _: FlattenedPayload = request.parse()?;
                    Ok::<_, laravel::Error>("ok")
                });
            });
        })
        .create();

    let overlong = "a".repeat(73);

    // `choice` tries `WithPassword` (>72 bytes), then recovers via `WithCode`.
    // Sibling failures on `other` and `other_enum` must report invalid, NOT password max_bytes.
    let response = app
        .post("/api/sibling")
        .json(json!({
            "choice": { "password": overlong, "code": "ok" },
            "other": "not-a-uuid",
            "other_enum": "not-num-or-bool"
        }))
        .await;
    response.assert_status(422);
    let body: Value = response.json();
    assert_eq!(body["errors"]["other"], json!(["The other field is invalid."]));
    assert_eq!(
        body["errors"]["other_enum"],
        json!(["The other enum field is invalid."])
    );

    // When `choice` itself fails every variant due to the overlong password, `choice` reports max_bytes.
    let response = app
        .post("/api/sibling")
        .json(json!({
            "choice": { "password": overlong },
            "other": "550e8400-e29b-41d4-a716-446655440000",
            "other_enum": 1
        }))
        .await;
    response.assert_status(422);
    let body: Value = response.json();
    assert_eq!(
        body["errors"]["choice"],
        json!(["The choice field must not be greater than 72 bytes."])
    );

    // Top-level flattened `choice` recovering via `WithCode` must not corrupt sibling `other`'s error.
    let response = app
        .post("/api/flat-sibling")
        .json(json!({
            "password": overlong,
            "code": "ok",
            "other": "not-a-uuid"
        }))
        .await;
    response.assert_status(422);
    let body: Value = response.json();
    let error_text = body["errors"].to_string();
    assert!(
        !error_text.contains("72 bytes"),
        "recovered flattened enum corrupted error with 72-byte message: {error_text}"
    );
}

#[tokio::test]
async fn generic_maps_and_sets_preserve_canonical_value_kind_without_extra_bounds() {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::path::PathBuf;

    #[derive(Deserialize, Validate, PartialEq, Eq, Hash)]
    struct Item {
        #[validate(required)]
        name: String,
    }

    #[derive(Deserialize, PartialEq, Eq, Hash)]
    struct CustomKey(String);

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct GenericMap<K, V>
    where
        K: Eq + std::hash::Hash,
    {
        #[validate(min_items(2))]
        items: HashMap<K, V>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct GenericOrderedMap<K, V>
    where
        K: Ord,
    {
        #[validate(min_items(2))]
        items: BTreeMap<K, V>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct GenericScalarMap<K>
    where
        K: Eq + std::hash::Hash,
    {
        #[validate(min_items(2), each(required))]
        items: HashMap<K, String>,
    }

    #[derive(Deserialize, Validate, PartialEq, Eq, Hash)]
    struct UuidEntry {
        id: uuid::Uuid,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct GenericSet<T>
    where
        T: Eq + std::hash::Hash,
    {
        #[validate(min_items(2))]
        items: HashSet<T>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/hash-uuid", |Valid(_): Valid<GenericMap<uuid::Uuid, Item>>| async {
                    "ok"
                });
                route.post("/hash-path", |Valid(_): Valid<GenericMap<PathBuf, Item>>| async {
                    "ok"
                });
                route.post("/hash-custom", |Valid(_): Valid<GenericMap<CustomKey, Item>>| async {
                    "ok"
                });
                route.post(
                    "/btree-uuid",
                    |Valid(_): Valid<GenericOrderedMap<uuid::Uuid, Item>>| async { "ok" },
                );
                route.post("/scalar-uuid", |Valid(_): Valid<GenericScalarMap<uuid::Uuid>>| async {
                    "ok"
                });
                route.post("/set-entry", |Valid(_): Valid<GenericSet<UuidEntry>>| async { "ok" });
            });
        })
        .create();

    let u1_lower = "550e8400-e29b-41d4-a716-446655440000";
    let u1_upper = "550E8400-E29B-41D4-A716-446655440000";
    let u2 = "660e8400-e29b-41d4-a716-446655440000";

    // Colliding UUID keys are rejected across HashMap, BTreeMap, and scalar-value HashMap.
    for path in ["/api/hash-uuid", "/api/btree-uuid"] {
        app.post(path)
            .json(json!({ "items": { u1_lower: { "name": "a" }, u1_upper: { "name": "b" } } }))
            .await
            .assert_status(422)
            .assert_invalid(&["items"]);
        app.post(path)
            .json(json!({ "items": { u1_lower: { "name": "a" }, u2: { "name": "b" } } }))
            .await
            .assert_ok();
    }

    app.post("/api/scalar-uuid")
        .json(json!({ "items": { u1_lower: "a", u1_upper: "b" } }))
        .await
        .assert_status(422)
        .assert_invalid(&["items"]);
    app.post("/api/scalar-uuid")
        .json(json!({ "items": { u1_lower: "a", u2: "b" } }))
        .await
        .assert_ok();

    // Colliding PathBuf keys are rejected on generic HashMap<PathBuf, Item>.
    app.post("/api/hash-path")
        .json(json!({ "items": { "a/b": { "name": "a" }, "a/./b/": { "name": "b" } } }))
        .await
        .assert_status(422)
        .assert_invalid(&["items"]);
    app.post("/api/hash-path")
        .json(json!({ "items": { "a/b": { "name": "a" }, "a/c": { "name": "b" } } }))
        .await
        .assert_ok();

    // Custom enum keys work with zero extra trait bounds.
    app.post("/api/hash-custom")
        .json(json!({ "items": { "alpha": { "name": "a" }, "beta": { "name": "b" } } }))
        .await
        .assert_ok();

    // Generic HashSet<UuidEntry> deduplicates canonical UUIDs for `min_items(2)`.
    app.post("/api/set-entry")
        .json(json!({ "items": [{ "id": u1_lower }, { "id": u1_upper }] }))
        .await
        .assert_status(422)
        .assert_invalid(&["items"]);
    app.post("/api/set-entry")
        .json(json!({ "items": [{ "id": u1_lower }, { "id": u2 }] }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn canonical_object_equality_respects_serde_defaults_and_sometimes_option() {
    use std::collections::HashSet;

    use laravel::validation::Sometimes;

    fn default_role() -> String {
        "member".to_owned()
    }

    #[derive(Deserialize, Validate, PartialEq, Eq, Hash)]
    struct DefaultedItem {
        id: u32,
        #[serde(default)]
        count: u32,
        #[serde(default = "default_role")]
        role: String,
    }

    #[derive(Deserialize, Validate, PartialEq, Eq, Hash)]
    #[serde(default)]
    struct StructDefaultedItem {
        id: u32,
        count: u32,
    }

    impl Default for StructDefaultedItem {
        fn default() -> Self {
            Self { id: 0, count: 7 }
        }
    }

    #[derive(Deserialize, Validate, PartialEq, Eq)]
    struct PatchItem {
        #[serde(default)]
        note: Sometimes<Option<String>>,
        opt: Option<String>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DefaultEqualityPayload {
        #[validate(min_items(2))]
        set: HashSet<DefaultedItem>,
        #[validate(distinct)]
        list: Vec<DefaultedItem>,
        first: DefaultedItem,
        #[validate(different(first))]
        second: DefaultedItem,
        #[validate(min_items(2))]
        struct_default_set: HashSet<StructDefaultedItem>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct SometimesEqualityPayload {
        #[validate(distinct)]
        patches: Vec<PatchItem>,
        a: PatchItem,
        #[validate(different(a))]
        b: PatchItem,
        #[validate(same(a))]
        c: PatchItem,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/defaults", |Valid(_): Valid<DefaultEqualityPayload>| async { "ok" });
                route.post("/sometimes", |Valid(_): Valid<SometimesEqualityPayload>| async { "ok" });
            });
        })
        .create();

    // 9a: Missing `#[serde(default)]` fields equal explicit default values across `HashSet`, `distinct`, `different`.
    app.post("/api/defaults")
        .json(json!({
            "set": [{ "id": 1 }, { "id": 1, "count": 0, "role": "member" }],
            "list": [{ "id": 1 }, { "id": "1", "count": "0", "role": "member" }],
            "first": { "id": 2 },
            "second": { "id": 2, "count": 0, "role": "member" },
            "struct_default_set": [{ "id": 3 }, { "id": 3, "count": 7 }]
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["set", "list", "second", "struct_default_set"]);

    app.post("/api/defaults")
        .json(json!({
            "set": [{ "id": 1 }, { "id": 1, "count": 1, "role": "member" }],
            "list": [{ "id": 1 }, { "id": 1, "count": 0, "role": "admin" }],
            "first": { "id": 2 },
            "second": { "id": 2, "count": 1, "role": "member" },
            "struct_default_set": [{ "id": 3 }, { "id": 3, "count": 8 }]
        }))
        .await
        .assert_ok();

    // 9b: `Sometimes<Option<String>>` distinguishes missing (`Sometimes::Missing`) from explicit `null`
    // (`Sometimes::Present(None)`), while plain `Option<String>` still equates missing and `null`.
    app.post("/api/sometimes")
        .json(json!({
            "patches": [{}, { "note": null }],
            "a": {},
            "b": { "note": null },
            "c": { "opt": null }
        }))
        .await
        .assert_ok();

    // Duplicate `Missing` or duplicate `Present(None)` still collide; `same(a)` fails when `c` has `note: null`.
    app.post("/api/sometimes")
        .json(json!({
            "patches": [{ "note": null }, { "note": null, "opt": null }],
            "a": {},
            "b": { "opt": null },
            "c": { "note": null }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["patches", "b", "c"]);
}

#[tokio::test]
async fn decimal_extreme_exponents_and_malformed_spellings_return_422_without_aborting() {
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

    use laravel::numeric::Decimal;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    struct Money(Decimal);

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    enum TaggedAmount {
        Fixed { value: Decimal },
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    enum UntaggedAmount {
        Exact { value: Decimal },
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    struct InnerAmount {
        flat_value: Decimal,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only typed decoding is exercised")]
    struct FlattenedAmount {
        #[serde(flatten)]
        inner: InnerAmount,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct HardenedDecimalPayload {
        #[validate(not_one_of("1000"))]
        amount: Decimal,
        #[validate(min_items(1))]
        hash_set: HashSet<Decimal>,
        hash_map: HashMap<Decimal, String>,
        #[validate(min_items(1))]
        btree_set: BTreeSet<Decimal>,
        btree_map: BTreeMap<Decimal, String>,
        money: Money,
        tagged: TaggedAmount,
        untagged: UntaggedAmount,
        flattened: FlattenedAmount,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/decimal", |Valid(_): Valid<HardenedDecimalPayload>| async { "ok" });
            });
        })
        .create();

    // 1. Extreme exponents in strings and raw JSON numbers must return 422 cleanly without SIGABRT/OOM
    //    across HashSet, HashMap, BTreeSet, BTreeMap, and serde-buffered containers.
    let extreme_json = r#"{
        "amount": 1e9223372036854775807,
        "hash_set": ["1e9223372036854775807", 1e9223372036854775807],
        "hash_map": { "1e9223372036854775807": "a" },
        "btree_set": ["1e9223372036854775807", 1e9223372036854775807],
        "btree_map": { "1e9223372036854775807": "b" },
        "money": "1e9223372036854775807",
        "tagged": { "kind": "fixed", "value": "1e9223372036854775807" },
        "untagged": { "value": "1e9223372036854775807" },
        "flattened": { "flat_value": "1e9223372036854775807" }
    }"#;
    app.post("/api/decimal")
        .header("content-type", "application/json")
        .body(extreme_json)
        .await
        .assert_status(422)
        .assert_invalid(&[
            "amount",
            "hash_set.0",
            "hash_set.1",
            "hash_map.1e9223372036854775807",
            "btree_set.0",
            "btree_set.1",
            "btree_map.1e9223372036854775807",
            "money",
            "tagged",
            "untagged",
            "flattened",
        ]);

    // 2. Malformed spellings (sign after dot, i64::MIN-scale overflow, serde-buffered underscores) are rejected.
    app.post("/api/decimal")
        .json(json!({
            "amount": ".+5",
            "hash_set": [".-5"],
            "hash_map": { "1e9223372036854775808": "a" },
            "btree_set": ["1e-9223372036854775808"],
            "btree_map": { "1e1001": "b" },
            "money": "1_000",
            "tagged": { "kind": "fixed", "value": "1_000" },
            "untagged": { "value": "1_000" },
            "flattened": { "flat_value": "1_000" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&[
            "amount",
            "hash_set.0",
            "hash_map.1e9223372036854775808",
            "btree_set.0",
            "btree_map.1e1001",
            "money",
            "tagged",
            "untagged",
            "flattened",
        ]);

    // 3. Valid decimals still decode cleanly across every container and buffered path.
    app.post("/api/decimal")
        .json(json!({
            "amount": "999.99",
            "hash_set": ["1.5", "2.5"],
            "hash_map": { "10.0": "a", "20.0": "b" },
            "btree_set": ["1e309"],
            "btree_map": { "1e-1000": "tiny" },
            "money": "42.50",
            "tagged": { "kind": "fixed", "value": "19.99" },
            "untagged": { "value": "19.99" },
            "flattened": { "flat_value": "19.99" }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn serde_buffered_password_failure_paths_scrub_old_input_and_request_debug() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct Creds {
        secret_pass: Password,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct AccountWithFlatten {
        username: String,
        #[serde(flatten)]
        creds: Creds,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct SignupFlatten {
        email: String,
        account: AccountWithFlatten,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind")]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum TaggedAuth {
        Login { username: String, secret_pass: Password },
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct TaggedWrapper {
        email: String,
        auth: TaggedAuth,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum UntaggedAuth {
        Login { username: String, secret_pass: Password },
        Token { token: String },
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct UntaggedWrapper {
        email: String,
        auth: UntaggedAuth,
    }

    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    struct TopFlatten {
        email: String,
        #[serde(flatten)]
        creds: Creds,
    }

    impl Validate for TopFlatten {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for TopFlatten {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind")]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum TopTagged {
        Login { email: String, secret_pass: Password },
    }

    impl Validate for TopTagged {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for TopTagged {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only password scrubbing is exercised")]
    enum TopUntagged {
        Login { email: String, secret_pass: Password },
        Guest { guest: bool },
    }

    impl Validate for TopUntagged {
        fn declared_rules() -> Rules {
            Rules::new().field("email", [Rule::required(), Rule::email()])
        }
    }

    impl laravel::validation::ValidatesRequest for TopUntagged {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    let debug_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = debug_log.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                let c1 = captured.clone();
                route.post("/nested-flatten", move |request: Request| {
                    let c1 = c1.clone();
                    async move {
                        let result = request.validate::<SignupFlatten>().await;
                        c1.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c2 = captured.clone();
                route.post("/tagged-wrapper", move |request: Request| {
                    let c2 = c2.clone();
                    async move {
                        let result = request.validate::<TaggedWrapper>().await;
                        c2.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c3 = captured.clone();
                route.post("/untagged-wrapper", move |request: Request| {
                    let c3 = c3.clone();
                    async move {
                        let result = request.validate::<UntaggedWrapper>().await;
                        c3.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c4 = captured.clone();
                route.post("/top-flatten", move |request: Request| {
                    let c4 = c4.clone();
                    async move {
                        let result = request.validate::<TopFlatten>().await;
                        c4.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c5 = captured.clone();
                route.post("/top-tagged", move |request: Request| {
                    let c5 = c5.clone();
                    async move {
                        let result = request.validate::<TopTagged>().await;
                        c5.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                let c6 = captured;
                route.post("/top-untagged", move |request: Request| {
                    let c6 = c6.clone();
                    async move {
                        let result = request.validate::<TopUntagged>().await;
                        c6.lock().unwrap().push(format!("{request:?}"));
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    // 3a. Nested `#[serde(flatten)]` with missing sibling field (`username`).
    let response = app
        .post("/nested-flatten")
        .header("referer", "/form")
        .form([
            ("email", "keep3a@example.com"),
            ("account[secret_pass]", "LeakFlatten3a!"),
            ("account[secret_pass_confirmation]", "LeakFlattenConfirm3a!"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("keep3a@example.com"), "kept email: {old_text}");
    assert!(!old_text.contains("LeakFlatten3a!"), "leaked 3a secret: {old_text}");
    assert!(
        !old_text.contains("LeakFlattenConfirm3a!"),
        "leaked 3a confirmation: {old_text}"
    );

    // 3b. `#[serde(tag = "kind")]` with earlier mistyped sibling field (`username: 123`).
    let response = app
        .post("/tagged-wrapper")
        .header("referer", "/form")
        .header("accept", "text/html")
        .header("content-type", "application/json")
        .body(
            json!({
                "email": "keep3b-tag@example.com",
                "auth": {
                    "kind": "Login",
                    "username": 123,
                    "secret_pass": "LeakTagged3b!",
                    "secret_pass_confirmation": "LeakTaggedConfirm3b!"
                }
            })
            .to_string(),
        )
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("keep3b-tag@example.com"), "kept email: {old_text}");
    assert!(
        !old_text.contains("LeakTagged3b!"),
        "leaked 3b tagged secret: {old_text}"
    );
    assert!(
        !old_text.contains("LeakTaggedConfirm3b!"),
        "leaked 3b tagged confirmation: {old_text}"
    );

    // 3b (untagged). `#[serde(untagged)]` with earlier mistyped sibling field (`username: 123`).
    let response = app
        .post("/untagged-wrapper")
        .header("referer", "/form")
        .header("accept", "text/html")
        .header("content-type", "application/json")
        .body(
            json!({
                "email": "keep3b-untag@example.com",
                "auth": {
                    "username": 123,
                    "secret_pass": "LeakUntagged3b!",
                    "secret_pass_confirmation": "LeakUntaggedConfirm3b!"
                }
            })
            .to_string(),
        )
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("keep3b-untag@example.com"), "kept email: {old_text}");
    assert!(
        !old_text.contains("LeakUntagged3b!"),
        "leaked 3b untagged secret: {old_text}"
    );
    assert!(
        !old_text.contains("LeakUntaggedConfirm3b!"),
        "leaked 3b untagged confirmation: {old_text}"
    );

    // 3c. Top-level `#[serde(flatten)]`, `#[serde(tag)]`, and `#[serde(untagged)]` with empty/null
    //     primary password and non-empty `*_confirmation`.
    let response = app
        .post("/top-flatten")
        .header("referer", "/form")
        .form([
            ("email", "not-an-email"),
            ("secret_pass", ""),
            ("secret_pass_confirmation", "LeakTopFlattenConfirm3c!"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("not-an-email"), "kept email: {old_text}");
    assert!(
        !old_text.contains("LeakTopFlattenConfirm3c!"),
        "leaked 3c flatten confirmation: {old_text}"
    );

    let response = app
        .post("/top-tagged")
        .header("referer", "/form")
        .form([
            ("kind", "Login"),
            ("email", "not-an-email"),
            ("secret_pass", ""),
            ("secret_pass_confirmation", "LeakTopTaggedConfirm3c!"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("not-an-email"), "kept email: {old_text}");
    assert!(
        !old_text.contains("LeakTopTaggedConfirm3c!"),
        "leaked 3c tagged confirmation: {old_text}"
    );

    let response = app
        .post("/top-untagged")
        .header("referer", "/form")
        .form([
            ("email", "not-an-email"),
            ("secret_pass", ""),
            ("secret_pass_confirmation", "LeakTopUntaggedConfirm3c!"),
        ])
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    let old_text = old.to_string();
    assert!(old_text.contains("not-an-email"), "kept email: {old_text}");
    assert!(
        !old_text.contains("LeakTopUntaggedConfirm3c!"),
        "leaked 3c untagged confirmation: {old_text}"
    );

    // None of the captured `Request::Debug` outputs may contain any leaked secret or confirmation.
    let all_debug = debug_log.lock().unwrap().join("\n");
    for secret in [
        "LeakFlatten3a!",
        "LeakFlattenConfirm3a!",
        "LeakTagged3b!",
        "LeakTaggedConfirm3b!",
        "LeakUntagged3b!",
        "LeakUntaggedConfirm3b!",
        "LeakTopFlattenConfirm3c!",
        "LeakTopTaggedConfirm3c!",
        "LeakTopUntaggedConfirm3c!",
    ] {
        assert!(
            !all_debug.contains(secret),
            "Request::Debug leaked `{secret}`: {all_debug}"
        );
    }
}

#[tokio::test]
async fn type_aliases_holding_non_known_value_kind_leaves_preserve_structural_schemas() {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;
    use uuid::Uuid;

    #[derive(Deserialize, PartialEq, Eq, Hash)]
    enum Role {
        Admin,
        User,
    }

    type NestedUuidMap = HashMap<String, HashMap<Uuid, Role>>;
    type RolePair = (Role, Uuid);
    type CredPair = (Role, Password);

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct AliasPayload {
        nested: NestedUuidMap,
        pair: RolePair,
        #[validate(different(pair))]
        other_pair: RolePair,
        #[validate(distinct)]
        pairs: Vec<RolePair>,
        #[validate(min_items(2))]
        pair_set: HashSet<RolePair>,
        cred: CredPair,
    }

    let debug_log = Arc::new(Mutex::new(String::new()));
    let captured = debug_log.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/alias", |Valid(_): Valid<AliasPayload>| async { "ok" });
            });
            routing.web(move |route: &mut Router| {
                route.post("/alias-web", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<AliasPayload>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    let lower = "550e8400-e29b-41d4-a716-446655440000";
    let upper = "550E8400-E29B-41D4-A716-446655440000";
    let other_uuid = "660e8400-e29b-41d4-a716-446655440000";

    // Colliding inner UUID keys, canonical RolePair equality/distinct/set deduplication, and >72-byte CredPair password.
    let response = app
        .post("/api/alias")
        .json(json!({
            "nested": { "team": { (lower): "Admin", (upper): "User" } },
            "pair": ["Admin", lower],
            "other_pair": ["Admin", upper],
            "pairs": [["Admin", lower], ["Admin", upper]],
            "pair_set": [["Admin", lower], ["Admin", upper]],
            "cred": ["Admin", "X".repeat(73)]
        }))
        .await;
    response
        .assert_status(422)
        .assert_invalid(&["nested.team", "other_pair", "pairs", "pair_set", "cred.1"]);

    // CredPair password is scrubbed from old input and Request::Debug on web redirect.
    let response = app
        .post("/alias-web")
        .header("referer", "/form")
        .header("accept", "text/html")
        .header("content-type", "application/json")
        .body(
            json!({
                "nested": { "team": { (lower): "Admin" } },
                "pair": ["Admin", lower],
                "other_pair": ["Admin", upper],
                "pairs": [["Admin", lower]],
                "pair_set": [["Admin", lower], ["User", other_uuid]],
                "cred": ["Admin", "AliasSecretPass!"]
            })
            .to_string(),
        )
        .await;
    response.assert_status(302);
    let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
    assert!(
        !old.to_string().contains("AliasSecretPass!"),
        "old input leaked CredPair password: {old}"
    );
    assert!(
        !debug_log.lock().unwrap().contains("AliasSecretPass!"),
        "Request::Debug leaked CredPair password"
    );

    // Distinct valid values succeed.
    app.post("/api/alias")
        .json(json!({
            "nested": { "team": { (lower): "Admin", (other_uuid): "User" } },
            "pair": ["Admin", lower],
            "other_pair": ["Admin", other_uuid],
            "pairs": [["Admin", lower], ["User", lower]],
            "pair_set": [["Admin", lower], ["Admin", other_uuid]],
            "cred": ["Admin", "valid-secret"]
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn query_top_level_sometimes_option_preserves_present_none_vs_missing() {
    use laravel::http::Query;
    use laravel::validation::Sometimes;

    fn present_none() -> Sometimes<Option<String>> {
        Sometimes::Present(None)
    }

    #[laravel::query]
    struct PresentNoneQuery {
        #[serde(default = "present_none")]
        #[validate(present)]
        present_note: Sometimes<Option<String>>,
        #[serde(default = "present_none")]
        #[validate(missing_with(other))]
        conflict_note: Sometimes<Option<String>>,
        #[serde(default)]
        #[validate(missing_with(other))]
        absent_note: Sometimes<Option<String>>,
        #[serde(default = "present_none")]
        trigger: Sometimes<Option<String>>,
        #[validate(missing_with(trigger))]
        blocked: Option<String>,
        other: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/sometimes", |Query(q): Query<PresentNoneQuery>| async move {
                    Json(json!({
                        "present_note_is_present": q.present_note.present().is_some(),
                        "absent_note_is_present": q.absent_note.present().is_some(),
                    }))
                });
            });
        })
        .create();

    // Without `other` or `blocked`, `present_note` satisfies `present` via `Sometimes::Present(None)`
    // while `absent_note` stays `Sometimes::Missing`.
    let ok = app.get("/api/sometimes").await.assert_ok().json();
    assert_eq!(
        ok,
        json!({ "present_note_is_present": true, "absent_note_is_present": false })
    );

    // When `other` is submitted, `conflict_note` (default `Sometimes::Present(None)`) triggers
    // `missing_with(other)` while `absent_note` (default `Sometimes::Missing`) does not.
    let response = app.get("/api/sometimes?other=yes").await;
    response.assert_status(400);
    let errors = response.json()["errors"].clone();
    assert!(
        errors.get("conflict_note").is_some(),
        "expected conflict_note error: {errors}"
    );
    assert!(
        errors.get("absent_note").is_none(),
        "unexpected absent_note error: {errors}"
    );

    // When `blocked` is submitted (lenient Option), `trigger` (default `Sometimes::Present(None)`)
    // causes `missing_with(trigger)` to strip `blocked` back to None instead of letting it pass!
    #[laravel::query]
    struct RequiredBlockedQuery {
        #[serde(default = "present_none")]
        trigger: Sometimes<Option<String>>,
        #[validate(missing_with(trigger))]
        blocked: String,
    }

    let app2 = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/blocked", |Query(_): Query<RequiredBlockedQuery>| async { "ok" });
            });
        })
        .create();

    let response = app2.get("/api/blocked?blocked=forbidden").await;
    response.assert_status(400);
    assert!(
        response.json()["errors"].get("blocked").is_some(),
        "expected blocked error: {}",
        response.json()
    );
}

#[tokio::test]
async fn query_nested_unserializable_default_cannot_bypass_cross_field_rules() {
    use laravel::http::Query;

    #[derive(Default, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum NonSerScope {
        #[default]
        Public,
        Private,
    }

    #[derive(Default, Deserialize)]
    struct NonSerExtra(#[expect(dead_code, reason = "only deserialized")] String);

    #[derive(Deserialize, Validate)]
    struct InnerWithRule {
        #[serde(default)]
        scope: NonSerScope,
        #[validate(prohibited_if(scope, "public"))]
        admin_only: Option<String>,
    }

    #[laravel::query]
    struct SearchWithInnerRule {
        inner: InnerWithRule,
    }

    #[derive(Deserialize, Validate)]
    struct InnerUnreferenced {
        #[serde(default)]
        extra: NonSerExtra,
        name: String,
    }

    #[laravel::query]
    struct SearchUnreferenced {
        inner: InnerUnreferenced,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/guarded", |Query(_): Query<SearchWithInnerRule>| async { "ok" });
                route.get("/unreferenced", |Query(_): Query<SearchUnreferenced>| async { "ok" });
            });
        })
        .create();

    // Absent nested defaulted field referenced by `prohibited_if` without `Serialize` fails loudly
    // (500 operational error) instead of silently bypassing `prohibited_if`.
    let response = app.get("/api/guarded?inner[admin_only]=secret").await;
    response.assert_status(500);

    // Unreferenced nested non-`Serialize` default still works normally.
    app.get("/api/unreferenced?inner[name]=hello").await.assert_ok();
}

#[tokio::test]
async fn recovered_untagged_password_too_long_inside_tagged_parent_does_not_poison_sibling() {
    use laravel::hash::Password;

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only typed decoding error attribution is exercised")]
    enum Choice {
        WithPassword { password: Password },
        WithCode { password: String },
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only typed decoding error attribution is exercised")]
    enum StrictChoice {
        WithPassword { password: Password },
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    #[expect(dead_code, reason = "only typed decoding error attribution is exercised")]
    enum OtherChoice {
        Number(u32),
        Flag(bool),
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind")]
    #[expect(dead_code, reason = "only typed decoding error attribution is exercised")]
    enum Action {
        Verify { choice: Choice, other: OtherChoice },
        Strict { choice: StrictChoice, other: OtherChoice },
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct ActionForm {
        action: Action,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/action", |Valid(_): Valid<ActionForm>| async { "ok" });
            });
        })
        .create();

    let overlong = "X".repeat(73);

    // 1. `Choice::WithPassword` fails PasswordTooLong, `Choice::WithCode` recovers, then `other`
    //    fails `UntaggedMismatch`: must report generic invalid error, NOT PasswordTooLong.
    let response = app
        .post("/api/action")
        .json(json!({
            "action": {
                "kind": "Verify",
                "choice": { "password": overlong },
                "other": "not-a-number-or-bool"
            }
        }))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({ "action": ["The action field is invalid."] })
    );

    // 2. When `StrictChoice` genuinely fails PasswordTooLong (no fallback) and `other` is valid,
    //    must report PasswordTooLong.
    let response = app
        .post("/api/action")
        .json(json!({
            "action": {
                "kind": "Strict",
                "choice": { "password": overlong },
                "other": 42
            }
        }))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({ "action": ["The action field must not be greater than 72 bytes."] })
    );

    // 3. When `StrictChoice` genuinely fails PasswordTooLong and `other` is also invalid, shortening
    //    the password advances past `StrictChoice` into `OtherChoice`, so `StrictChoice`'s
    //    PasswordTooLong is still reported accurately.
    let response = app
        .post("/api/action")
        .json(json!({
            "action": {
                "kind": "Strict",
                "choice": { "password": overlong },
                "other": "bad"
            }
        }))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({ "action": ["The action field must not be greater than 72 bytes."] })
    );
}

#[tokio::test]
async fn spoofed_serde_json_private_number_maps_are_rejected_across_direct_and_buffered_paths() {
    use laravel::numeric::Decimal;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DirectDecimal {
        #[validate(min_value(10))]
        amount: Decimal,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DirectJsonNumber {
        amount: serde_json::Number,
    }

    #[derive(Deserialize)]
    struct AmountInner {
        amount: Decimal,
    }

    #[derive(Deserialize)]
    struct FlattenedDecimal {
        #[serde(flatten)]
        inner: AmountInner,
    }

    impl Validate for FlattenedDecimal {
        fn declared_rules() -> Rules {
            Rules::new()
        }
    }

    impl laravel::validation::ValidatesRequest for FlattenedDecimal {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind")]
    enum TaggedDecimal {
        Pay { amount: Decimal },
    }

    impl Validate for TaggedDecimal {
        fn declared_rules() -> Rules {
            Rules::new()
        }
    }

    impl laravel::validation::ValidatesRequest for TaggedDecimal {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum UntaggedDecimal {
        Pay { amount: Decimal },
    }

    impl Validate for UntaggedDecimal {
        fn declared_rules() -> Rules {
            Rules::new()
        }
    }

    impl laravel::validation::ValidatesRequest for UntaggedDecimal {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/direct", |Valid(d): Valid<DirectDecimal>| async move {
                    d.amount.to_string()
                });
                route.post("/number", |Valid(d): Valid<DirectJsonNumber>| async move {
                    d.amount.to_string()
                });
                route.post("/flat", |Valid(d): Valid<FlattenedDecimal>| async move {
                    d.inner.amount.to_string()
                });
                route.post("/tagged", |Valid(d): Valid<TaggedDecimal>| async move {
                    let TaggedDecimal::Pay { amount } = d;
                    amount.to_string()
                });
                route.post("/untagged", |Valid(d): Valid<UntaggedDecimal>| async move {
                    let UntaggedDecimal::Pay { amount } = d;
                    amount.to_string()
                });
            });
        })
        .create();

    let raw_spoof = r#"{"amount":{"$serde_json::private::Number":"19.99"}}"#;
    let escaped_spoof = r#"{"amount":{"\u0024serde_json::private::Number":"19.99"}}"#;
    let tagged_spoof = r#"{"kind":"Pay","amount":{"$serde_json::private::Number":"19.99"}}"#;
    let tagged_escaped = r#"{"kind":"Pay","amount":{"\u0024serde_json::private::Number":"19.99"}}"#;

    for (endpoint, body) in [
        ("/api/direct", raw_spoof),
        ("/api/direct", escaped_spoof),
        ("/api/number", raw_spoof),
        ("/api/number", escaped_spoof),
        ("/api/flat", raw_spoof),
        ("/api/flat", escaped_spoof),
        ("/api/tagged", tagged_spoof),
        ("/api/tagged", tagged_escaped),
        ("/api/untagged", raw_spoof),
        ("/api/untagged", escaped_spoof),
    ] {
        app.post(endpoint)
            .header("content-type", "application/json")
            .body(body)
            .await
            .assert_status(422);
    }

    // Form-encoded spoof must also be rejected.
    app.post("/api/direct")
        .form([("amount[$serde_json::private::Number]", "19.99")])
        .await
        .assert_status(422);

    // Genuine decimal JSON values still succeed.
    app.post("/api/direct")
        .json(json!({ "amount": "19.99" }))
        .await
        .assert_ok();
    app.post("/api/direct")
        .json(json!({ "amount": 19.99 }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn missing_or_null_password_fields_still_scrub_confirmation_from_old_input_and_debug() {
    use std::sync::{Arc, Mutex};

    use laravel::hash::Password;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct NestedSecrets {
        secret: Password,
        opt_secret: Option<Password>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct ConfirmSecretsForm {
        #[validate(required)]
        label: String,
        #[validate(confirmed)]
        secret: Password,
        #[validate(confirmed)]
        opt_secret: Option<Password>,
        nested: NestedSecrets,
    }

    let debug_output = Arc::new(Mutex::new(String::new()));
    let captured = debug_output.clone();

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(move |route: &mut Router| {
                route.post("/secrets", move |request: Request| {
                    let captured = captured.clone();
                    async move {
                        let result = request.validate::<ConfirmSecretsForm>().await;
                        *captured.lock().unwrap() = format!("{request:?}");
                        result?;
                        Ok::<_, laravel::Error>("ok")
                    }
                });
                route.get("/old", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(Json(session.get::<Value>("_old_input").unwrap_or(Value::Null)))
                });
            });
        })
        .create();

    // Primary `secret` is missing, `opt_secret` is null/empty, and nested `secret` is missing:
    // none of their `*_confirmation` values may leak to `_old_input` or `Request::Debug`.
    let response = app
        .post("/secrets")
        .header("referer", "/form")
        .form([
            ("label", ""),
            ("secret_confirmation", "LEAK_MISSING_PRIMARY"),
            ("opt_secret", ""),
            ("opt_secret_confirmation", "LEAK_NULL_OPT"),
            ("nested[secret_confirmation]", "LEAK_NESTED_MISSING"),
            ("nested[opt_secret_confirmation]", "LEAK_NESTED_OPT"),
        ])
        .await;
    response.assert_status(302);

    let old_input = app.get("/old").with_cookies_from(&response).await.json().to_string();
    let debug = debug_output.lock().unwrap().clone();

    for secret in [
        "LEAK_MISSING_PRIMARY",
        "LEAK_NULL_OPT",
        "LEAK_NESTED_MISSING",
        "LEAK_NESTED_OPT",
    ] {
        assert!(!old_input.contains(secret), "old input leaked {secret}: {old_input}");
        assert!(!debug.contains(secret), "Debug output leaked {secret}: {debug}");
    }
}

#[tokio::test]
async fn unserializable_serde_defaults_compare_canonically_in_sets_lists_and_different() {
    use std::collections::HashSet;

    #[derive(Deserialize, Default, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    enum UnserializableRole {
        #[default]
        Guest,
        Admin,
    }

    #[derive(Deserialize, Validate, PartialEq, Eq, Hash)]
    struct DefaultedMember {
        id: u32,
        #[serde(default)]
        role: UnserializableRole,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct DefaultedCollections {
        #[validate(min_items(2))]
        set: HashSet<DefaultedMember>,
        #[validate(distinct)]
        list: Vec<DefaultedMember>,
        primary: DefaultedMember,
        #[validate(different(primary))]
        secondary: DefaultedMember,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/defaulted", |Valid(_): Valid<DefaultedCollections>| async { "ok" });
            });
        })
        .create();

    app.post("/api/defaulted")
        .json(json!({
            "set": [{ "id": 1 }, { "id": 1, "role": "guest" }],
            "list": [{ "id": 1 }, { "id": 1, "role": "guest" }],
            "primary": { "id": 7 },
            "secondary": { "id": 7, "role": "guest" }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["set", "list", "secondary"]);

    app.post("/api/defaulted")
        .json(json!({
            "set": [{ "id": 1 }, { "id": 1, "role": "admin" }],
            "list": [{ "id": 1 }, { "id": 1, "role": "admin" }],
            "primary": { "id": 7 },
            "secondary": { "id": 7, "role": "admin" }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn mixed_validated_and_plain_enum_tuples_behind_type_aliases_run_child_rules() {
    use std::collections::HashMap;
    use uuid::Uuid;

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum PlainStatus {
        Draft,
        Published,
    }

    #[derive(Deserialize, Validate)]
    struct LineItem {
        #[validate(required, min_length(3))]
        sku: String,
    }

    type TaggedLine = (LineItem, PlainStatus);
    type TaggedLineMap = HashMap<Uuid, TaggedLine>;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct MixedTupleForm {
        direct: TaggedLine,
        list: Vec<TaggedLine>,
        by_id: TaggedLineMap,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/mixed-tuple", |Valid(_): Valid<MixedTupleForm>| async { "ok" });
            });
        })
        .create();

    let id = "550e8400-e29b-41d4-a716-446655440000";
    let id_upper = "550E8400-E29B-41D4-A716-446655440000";

    app.post("/api/mixed-tuple")
        .json(json!({
            "direct": [{ "sku": "ab" }, "draft"],
            "list": [[{ "sku": "ok1" }, "published"], [{ "sku": "x" }, "draft"]],
            "by_id": {
                id: [{ "sku": "abc" }, "draft"],
                id_upper: [{ "sku": "def" }, "published"]
            }
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["direct.0.sku", "list.1.0.sku", "by_id"]);

    app.post("/api/mixed-tuple")
        .json(json!({
            "direct": [{ "sku": "abc" }, "draft"],
            "list": [[{ "sku": "ok1" }, "published"]],
            "by_id": { id: [{ "sku": "abc" }, "draft"] }
        }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn query_non_serialize_defaults_enforce_self_and_cross_field_rules_without_serialize_bound() {
    use laravel::http::Query;

    #[derive(Deserialize, Default, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum NonSerMode {
        #[default]
        Public,
        Private,
    }

    #[laravel::query]
    struct StrictDefaultQuery {
        #[default]
        #[validate(one_of("private"))]
        mode: NonSerMode,
    }

    #[laravel::query]
    struct CrossFieldNonSerQuery {
        #[default]
        mode: NonSerMode,
        #[validate(prohibited_if(mode, "public"))]
        secret_filter: Option<String>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/strict-default", |Query(_): Query<StrictDefaultQuery>| async { "ok" });
                route.get("/cross-default", |Query(q): Query<CrossFieldNonSerQuery>| async move {
                    format!("{:?}", q.secret_filter)
                });
            });
        })
        .create();

    // Unsubmitted non-Serialize default fails its own `one_of("private")` rule with 400 (no Serialize bound!).
    app.get("/api/strict-default")
        .await
        .assert_status(400)
        .assert_invalid(&["mode"]);
    app.get("/api/strict-default?mode=private").await.assert_ok();

    // Cross-field `prohibited_if(mode, "public")` reads the decoded non-Serialize default `NonSerMode::Public`.
    // Because `secret_filter` is `Option<String>` (lenient), failing `prohibited_if` strips it back to `None`.
    let resp = app.get("/api/cross-default?secret_filter=admin").await;
    resp.assert_ok();
    assert_eq!(resp.text(), "None");
    let resp = app.get("/api/cross-default?mode=private&secret_filter=admin").await;
    resp.assert_ok();
    assert_eq!(resp.text(), "Some(\"admin\")");
}

#[tokio::test]
async fn wrapping_ulids_and_decimals_enforce_overflow_and_grammar() {
    use std::num::Wrapping;

    use laravel::numeric::Decimal;

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct WrappedTargets {
        wrapped: Wrapping<ulid::Ulid>,
        opt_wrapped: Option<Wrapping<ulid::Ulid>>,
        amount: Wrapping<Decimal>,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wrapped-ulids", |Valid(_): Valid<WrappedTargets>| async { "ok" });
            });
        })
        .create();

    let overflow = "80000000000000000000000000";
    let valid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    app.post("/api/wrapped-ulids")
        .json(json!({
            "wrapped": overflow,
            "opt_wrapped": overflow,
            "amount": "1_000.00"
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["wrapped", "opt_wrapped", "amount"]);

    app.post("/api/wrapped-ulids")
        .json(json!({ "wrapped": valid, "opt_wrapped": valid, "amount": "1000.00" }))
        .await
        .assert_ok();
}

#[tokio::test]
async fn validates_request_rules_can_inspect_decoded_self_fields() {
    #[derive(Deserialize, Validate)]
    struct WebhookInput {
        #[validate(required, one_of("http", "queue"))]
        kind: String,
        #[validate(required)]
        target: String,
        port: Option<u16>,
    }

    impl laravel::validation::ValidatesRequest for WebhookInput {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(&self, _: &Request, rules: Rules) -> laravel::Result<Rules> {
            if self.kind == "http" {
                Ok(rules
                    .field("target", [Rule::url(["https"])])
                    .field("port", [Rule::required(), Rule::min_value(1)]))
            } else {
                Ok(rules.field("target", [Rule::alpha_dash()]))
            }
        }
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/webhooks", |Valid(w): Valid<WebhookInput>| async move { w.target });
            });
        })
        .create();

    app.post("/api/webhooks")
        .json(json!({ "kind": "http", "target": "http://insecure.example.com" }))
        .await
        .assert_status(422)
        .assert_invalid(&["target", "port"]);

    let resp = app
        .post("/api/webhooks")
        .json(json!({ "kind": "http", "target": "https://hooks.example.com", "port": 443 }))
        .await;
    resp.assert_ok();
    assert_eq!(resp.text(), "https://hooks.example.com");

    app.post("/api/webhooks")
        .json(json!({ "kind": "queue", "target": "not a queue!" }))
        .await
        .assert_status(422)
        .assert_invalid(&["target"]);

    let resp = app
        .post("/api/webhooks")
        .json(json!({ "kind": "queue", "target": "billing-events" }))
        .await;
    resp.assert_ok();
    assert_eq!(resp.text(), "billing-events");
}

mod decode_first_projection {
    use std::collections::{HashMap, HashSet};

    use laravel::Application;
    use laravel::config::Env;
    use laravel::config::session::Driver;
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::http::{Json, Request};
    use laravel::routing::Router;
    use laravel::testing::MakesHttpRequests;
    use laravel::validation::{Validate, ValidatesRequest};
    use serde::Deserialize;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    async fn submit<T: DeserializeOwned + ValidatesRequest + Send + 'static>(body: Value) -> (u16, Value) {
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.session.driver = Driver::Memory;
            })
            .with_routing(|routing, _| {
                routing.api(|route: &mut Router| {
                    route.post("/check", |request: Request| async move {
                        request.validate::<T>().await?;
                        Ok::<_, laravel::Error>(Json(json!("ok")))
                    });
                });
            })
            .create();
        let response = app.post("/api/check").json(&body).await;
        (response.status().as_u16(), response.json())
    }

    #[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    enum Plain {
        A,
        #[serde(alias = "b2")]
        B,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Unordered {
        #[serde(alias = "r")]
        Red,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Compared {
        #[validate(distinct)]
        colors: Option<Vec<Unordered>>,
        #[validate(not_one_of("red"))]
        color: Option<Unordered>,
        other: Option<(Unordered, u32)>,
        #[validate(different(other))]
        pair: Option<(Unordered, u32)>,
    }

    #[derive(Debug, Deserialize)]
    struct Tag(#[expect(dead_code, reason = "only validation runs")] String);

    #[derive(Debug, Deserialize, PartialEq, Eq, Hash)]
    struct Code(String);

    #[derive(Debug, Deserialize, PartialEq)]
    struct Amount(u32);

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Opaque {
        #[validate(distinct, max_items(2))]
        triples: Vec<(Plain, u32, u32)>,
        #[validate(each(min_length(3)))]
        tags: Vec<Tag>,
        #[validate(each(min_length(3)))]
        named: HashMap<String, Tag>,
        #[validate(min_length(3), one_of("abc", "abcd"))]
        code: Code,
        #[validate(each(min_length(3)))]
        codes: HashSet<Code>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Amounts {
        #[validate(distinct)]
        amounts: Vec<Amount>,
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Groups {
        #[validate(distinct)]
        sets: Vec<HashSet<u32>>,
        #[validate(distinct)]
        maps: Vec<HashMap<String, u32>>,
        set: HashSet<u32>,
    }

    fn errors(body: &Value) -> Vec<String> {
        let mut keys: Vec<String> = body["errors"]
            .as_object()
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    }

    #[tokio::test]
    async fn opaque_items_keep_their_container_shape_and_text_rules_read_their_input() {
        let _ = Plain::B;
        let valid = json!({
            "triples": [["a", 1, 1], ["b", 2, 2]],
            "tags": ["abcd"],
            "named": {"x": "abcd"},
            "code": "abc",
            "codes": ["abcd", "efgh"],
        });
        assert_eq!(submit::<Opaque>(valid).await, (200, json!("ok")));

        let (status, body) = submit::<Opaque>(json!({
            "triples": [["a", 1, 1], ["a", "1", 1]],
            "tags": ["ab"],
            "named": {"x": "ab"},
            "code": "ab",
            "codes": ["abcd", "ab"],
        }))
        .await;
        assert_eq!(status, 422);
        assert_eq!(errors(&body), ["code", "codes.1", "named.x", "tags.0", "triples"]);
        assert_eq!(
            body["errors"]["triples"],
            json!(["The triples field has a duplicate value."])
        );
        assert_eq!(
            body["errors"]["code"],
            json!([
                "The code field must be at least 3 characters.",
                "The selected code is invalid."
            ])
        );
    }

    #[tokio::test]
    async fn distinct_names_item_types_without_hash_instead_of_comparing_every_pair() {
        let (status, _) = submit::<Amounts>(json!({"amounts": [1, 2]})).await;
        assert_eq!(status, 500);
    }

    #[tokio::test]
    async fn rules_that_compare_values_need_partial_eq_on_their_type() {
        // An alias such as "r" decodes to the same value as "red", which no input comparison sees...
        for body in [
            json!({"colors": ["red", "r"]}),
            json!({"color": "r"}),
            json!({"other": ["red", 1], "pair": ["r", 1]}),
        ] {
            let (status, _) = submit::<Compared>(body).await;
            assert_eq!(status, 500);
        }
        let (status, body) = submit::<Opaque>(json!({
            "triples": [["b", 1, 1], ["b2", 1, 1]],
            "tags": [], "named": {}, "code": "abc", "codes": [],
        }))
        .await;
        assert_eq!((status, errors(&body)), (422, vec!["triples".to_owned()]));
    }

    #[tokio::test]
    async fn large_sets_and_maps_validate_in_linear_time() {
        let items: Vec<u32> = (0..20_000).collect();
        let map: serde_json::Map<String, Value> = items.iter().map(|i| (format!("k{i}"), json!(i))).collect();
        let started = std::time::Instant::now();
        let (status, body) = submit::<Groups>(json!({
            "sets": [items, items],
            "maps": [map, map],
            "set": items,
        }))
        .await;
        assert_eq!(status, 422);
        assert_eq!(errors(&body), ["maps", "sets"]);
        assert!(started.elapsed().as_secs() < 10, "took {:?}", started.elapsed());
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Internal {
        Login {
            #[expect(dead_code, reason = "only scrubbing runs")]
            secret: laravel::hash::Password,
        },
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum External {
        Login {
            #[expect(dead_code, reason = "only scrubbing runs")]
            secret: laravel::hash::Password,
        },
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Untagged {
        Login {
            #[expect(dead_code, reason = "only scrubbing runs")]
            attempts: u32,
            #[expect(dead_code, reason = "only scrubbing runs")]
            secret: laravel::hash::Password,
        },
    }

    #[derive(Deserialize, Validate)]
    #[validate(anyone)]
    struct Login {
        #[validate(email)]
        email: String,
        internal: Option<Internal>,
        external: Option<External>,
        untagged: Option<Untagged>,
    }

    #[tokio::test]
    async fn nested_enums_that_fail_to_decode_still_scrub_their_passwords() {
        use std::sync::{Arc, Mutex};

        let debug = Arc::new(Mutex::new(String::new()));
        let captured = debug.clone();
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.session.driver = Driver::Memory;
            })
            .with_routing(move |routing, _| {
                routing.web(move |route: &mut Router| {
                    route.post("/login", move |request: Request| {
                        let captured = captured.clone();
                        async move {
                            let result = request.validate::<Login>().await;
                            captured.lock().unwrap().push_str(&format!("{request:?}"));
                            result?;
                            Ok::<_, laravel::Error>("ok")
                        }
                    });
                    route.get("/old", |request: Request| async move {
                        Ok::<_, laravel::Error>(Json(request.session()?.get::<Value>("_old_input")))
                    });
                });
            })
            .create();

        for (form, secret) in [
            (
                vec![("internal[kind]", "bogus"), ("internal[secret]", "internal-bad-tag")],
                "internal-bad-tag",
            ),
            (vec![("internal[secret]", "internal-no-tag")], "internal-no-tag"),
            (
                vec![("external[bogus][secret]", "external-bad-key")],
                "external-bad-key",
            ),
            (
                vec![("untagged[attempts]", "x"), ("untagged[secret]", "untagged-no-match")],
                "untagged-no-match",
            ),
        ] {
            let mut form = form;
            form.push(("email", "not-an-email"));
            let response = app.post("/login").header("referer", "/form").form(&form).await;
            response.assert_status(302);
            let old: Value = app.get("/old").with_cookies_from(&response).await.assert_ok().json();
            assert_eq!(old["email"], "not-an-email");
            assert!(!old.to_string().contains(secret), "old input leaked `{secret}`: {old}");
            assert!(
                !debug.lock().unwrap().contains(secret),
                "Request::Debug leaked `{secret}`"
            );
        }
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Shipment {
        method: String,
        weight: u32,
        notes: Option<String>,
    }

    impl ValidatesRequest for Shipment {
        async fn authorize(_: &Request) -> laravel::Result<bool> {
            Ok(true)
        }

        async fn rules(
            &self,
            _: &Request,
            rules: laravel::validation::Rules,
        ) -> laravel::Result<laravel::validation::Rules> {
            // A placeholder `0` or `""` for a field that failed would add this rule...
            let unusual = self.weight == 0 || self.method.is_empty();
            Ok(if unusual {
                rules.field("notes", [laravel::validation::Rule::required()])
            } else {
                rules
            })
        }
    }

    #[tokio::test]
    async fn request_rules_never_read_a_field_that_failed_to_decode() {
        for (body, failed) in [
            (json!({"method": "air", "weight": "heavy"}), "weight"),
            (json!({"method": 5, "weight": 3}), "method"),
            (json!({"weight": 3}), "method"),
        ] {
            let (status, response) = submit::<Shipment>(body).await;
            assert_eq!(status, 422);
            assert_eq!(errors(&response), [failed]);
        }
        let (status, response) = submit::<Shipment>(json!({"method": "air", "weight": 0})).await;
        assert_eq!((status, errors(&response)), (422, vec!["notes".to_owned()]));
    }
}

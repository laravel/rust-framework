#[cfg(feature = "minijinja")]
use crate::support;

use laravel::Application;
use laravel::config::{Env, session::Driver};
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::{Json, Request};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Field, Rule, RuleError, Rules, Valid, Validate, ValidationRule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Input {
    #[serde(alias = "email")]
    #[validate(
        required,
        max_length = 2,
        label = "email address",
        messages(
            required = "Please enter your :attribute.",
            max_length = "Your :attribute allows :max characters."
        )
    )]
    name: String,
    #[validate(
        max_items = 1,
        label = "tag list",
        messages(max_items = "Choose at most :max :attribute.", array = "Send a :attribute."),
        each(
            required,
            max_length = 2,
            label = "tag",
            messages(
                required = "Tag #:position cannot be blank.",
                max_length = ":Attribute #:position allows :max characters."
            )
        )
    )]
    tags: Option<Vec<Option<String>>>,
    #[validate(
        label = "age in years",
        messages(integer = "Enter a whole :attribute.", between = ":attribute must be :min–:max.")
    )]
    age: Option<u8>,
    #[validate(label = "delivery method")]
    delivery: Option<String>,
    #[validate(required_if("delivery", "ship"), label = "shipping address")]
    address: Option<String>,
    #[validate(required_with("delivery", "address"), label = "contact number")]
    contact: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Child {
    #[serde(alias = "nickname")]
    #[validate(
        required,
        label = "display name",
        messages(required = ":Attribute #:position is required.")
    )]
    name: String,
    #[validate(label = "item count")]
    quantity: u8,
    #[serde(alias = "kind")]
    #[validate(label = "shipping mode")]
    mode: Option<String>,
    #[validate(required_if("mode", "ship"), label = "street address")]
    street: Option<String>,
    #[validate(each(required, messages(required = "Tag #:position is required.")))]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Parent {
    #[serde(alias = "members")]
    #[validate]
    children: Option<Vec<Child>>,
    #[serde(alias = "home")]
    #[validate]
    child: Option<Child>,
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
                route.post("/messages", |Valid(input): Valid<Input>| async { Json(input) });
                route.post("/children", |Valid(input): Valid<Parent>| async { Json(input) });
            });
            routing.web(|route: &mut Router| {
                route.post("/messages", |Valid(input): Valid<Input>| async { Json(input) });
            });
        })
        .create()
}

#[tokio::test]
async fn collection_and_entry_messages_have_independent_scopes() {
    let response = app()
        .post("/api/messages")
        .json(&json!({"email": "abc", "tags": ["", "long"], "age": "bad"}))
        .await;
    response.assert_status(422).assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "email": ["Your email address allows 2 characters."],
            "tags": ["Choose at most 1 tag list."],
            "tags.0": ["Tag #1 cannot be blank."],
            "tags.1": ["Tag #2 allows 2 characters."],
            "age": ["Enter a whole age in years."]
        })
    );
}

#[tokio::test]
async fn labels_apply_to_default_messages_and_conditional_references() {
    let response = app()
        .post("/api/messages")
        .json(&json!({"name": "ok", "delivery": "ship"}))
        .await;
    assert_eq!(
        response.json()["errors"],
        json!({
            "address": ["The shipping address field is required when delivery method is ship."],
            "contact": ["The contact number field is required when delivery method / shipping address is present."]
        })
    );
    let response = app()
        .post("/api/messages")
        .json(&json!({"name": "ok", "tags": "bad", "age": 256}))
        .await;
    assert_eq!(
        response.json()["errors"],
        json!({
            "tags": ["Send a tag list."], "age": ["age in years must be 0–255."]
        })
    );
}

#[tokio::test]
async fn child_labels_follow_aliases_and_original_sparse_form_keys() {
    let response = app()
        .post("/api/children")
        .form(&[
            ("members[7][nickname]", ""),
            ("members[7][quantity]", "bad"),
            ("members[2][nickname]", "ok"),
            ("members[2][quantity]", "bad"),
            ("home[nickname]", "ok"),
            ("home[quantity]", "bad"),
        ])
        .await;
    response.assert_status(422).assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "members.7.nickname": ["Display name #8 is required."],
            "members.7.quantity": ["The item count field must be an integer."],
            "members.2.quantity": ["The item count field must be an integer."],
            "home.quantity": ["The item count field must be an integer."]
        })
    );
}

#[tokio::test]
async fn customized_errors_are_flashed_without_changing_keys_or_old_input() {
    let response = app()
        .post("/messages")
        .header("referer", "/form")
        .form(&[("email", ""), ("tags[7]", "")])
        .await;
    response.assert_redirect_to("/form").assert_nothing_reported();
    assert_eq!(
        response.session("errors"),
        Some(&json!({
            "email": ["Please enter your email address."], "tags.7": ["Tag #8 cannot be blank."]
        }))
    );
    response.assert_session_has("_old_input", json!({"email": null, "tags": {"7": null}}));
}

#[tokio::test]
async fn decoding_messages_use_metadata_but_parse_keeps_its_defaults() {
    #[derive(Debug, Deserialize, Validate)]
    #[expect(dead_code, reason = "only validation is exercised")]
    struct Decode {
        #[validate(label = "account number", messages(required = "Supply your :attribute."))]
        number: u32,
        #[validate(messages(boolean = "Pick yes or no.", required = "Pick something."))]
        enabled: bool,
        #[validate(messages(string = "Send text."))]
        text: String,
        #[validate(each(label = "score", messages(integer = ":Attribute #:position must be whole.")))]
        scores: Vec<u32>,
    }
    let mut request = Request::from_http(
        http::Request::post("/")
            .header("content-type", "application/json")
            .body(laravel::axum::body::Body::from(
                json!({"enabled": "bad", "text": 4, "scores": ["bad"]}).to_string(),
            ))
            .unwrap(),
    );
    request.load_input().await.unwrap();
    assert_eq!(
        serde_json::to_value(
            request
                .validate::<Decode>()
                .await
                .unwrap_err()
                .downcast_ref::<laravel::validation::InvalidInput>()
                .unwrap()
                .clone()
        )
        .unwrap(),
        json!({
            "number": ["Supply your account number."], "enabled": ["Pick yes or no."],
            "text": ["Send text."], "scores.0": ["Score #1 must be whole."]
        })
    );
    let error = request.parse::<Decode>().unwrap_err();
    let invalid = error.downcast_ref::<laravel::validation::InvalidInput>().unwrap();
    assert_eq!(invalid.errors()["number"], ["The number field is required."]);
    assert_eq!(invalid.errors()["text"], ["The text field must be a string."]);
}

#[tokio::test]
async fn labels_and_parameters_are_literal_and_custom_errors_keep_their_wording() {
    struct Custom;
    impl ValidationRule for Custom {
        async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
            Err(RuleError::invalid(format!("{}: literal :attribute", field.label())))
        }
    }
    let rules = Rules::new()
        .label("name", "name :max")
        .field("name", [Rule::MaxLength(1), Rule::custom(Custom)])
        .message(
            "name",
            "max_length",
            ":Attribute / :ATTRIBUTE / :attribute / :max / :unknown",
        );
    assert_eq!(
        rules
            .validate(json!({"name": "long"}).as_object().unwrap())
            .await
            .unwrap_err()
            .downcast_ref::<laravel::validation::InvalidInput>()
            .unwrap()
            .clone()
            .errors()["name"],
        [
            "Name :max / NAME :MAX / name :max / 1 / :unknown",
            "name :max: literal :attribute"
        ]
    );
    let rules = Rules::new()
        .field("value", [Rule::required_if("other", ":attribute")])
        .label("other", "mode :value");
    assert_eq!(
        rules
            .validate(json!({"other": ":attribute"}).as_object().unwrap())
            .await
            .unwrap_err()
            .downcast_ref::<laravel::validation::InvalidInput>()
            .unwrap()
            .clone()
            .errors()["value"],
        ["The value field is required when mode :value is :attribute."]
    );
}

#[tokio::test]
async fn parent_and_entry_required_overrides_do_not_leak_or_change_nullable_behavior() {
    #[derive(Validate)]
    #[expect(dead_code, reason = "only rules are exercised")]
    struct Tags {
        #[validate(
            required,
            messages(required = "Choose tags."),
            each(required, messages(required = "Fill tag #:position."))
        )]
        tags: Option<Vec<Option<String>>>,
    }
    let rules = Tags::rules();
    assert_eq!(
        rules
            .validate(json!({"tags": []}).as_object().unwrap())
            .await
            .unwrap_err()
            .downcast_ref::<laravel::validation::InvalidInput>()
            .unwrap()
            .clone()
            .errors()["tags"],
        ["Choose tags."]
    );
    let errors = rules
        .validate(json!({"tags": [null]}).as_object().unwrap())
        .await
        .unwrap_err()
        .downcast_ref::<laravel::validation::InvalidInput>()
        .unwrap()
        .clone();
    assert_eq!(
        serde_json::to_value(errors).unwrap(),
        json!({"tags.0": ["Fill tag #1."]})
    );
    assert!(
        Input::rules()
            .validate(json!({"name": "ok", "tags": null}).as_object().unwrap())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn builtin_message_overrides_and_labels_match_classic_fixtures() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-messages.json")).unwrap();
    for fixture in fixtures {
        let mut rules = match fixture["kind"].as_str().unwrap() {
            "scalar" => Rules::new()
                .nullable("value")
                .field("value", [Rule::Required, Rule::String, Rule::MaxLength(2)]),
            "string" => Rules::new().nullable("value").field("value", [Rule::String]),
            "if" => Rules::new()
                .nullable("value")
                .field("value", [Rule::required_if("other", "ship")]),
            "with" => Rules::new()
                .nullable("value")
                .field("value", [Rule::required_with(["other", "second"])]),
            "min" => Rules::new().nullable("tags").field("tags", [Rule::MinItems(2)]),
            "prohibited" => Rules::new()
                .nullable("value")
                .field("value", [Rule::prohibited_if("other", "ship")]),
            "confirmed" => Rules::new().nullable("value").field("value", [Rule::Confirmed]),
            "list" => Rules::new()
                .nullable("tags")
                .field("tags", [Rule::MaxItems(1)])
                .each_value("tags", [Rule::Required, Rule::String, Rule::MaxLength(2)])
                .nullable_items("tags"),
            _ => unreachable!(),
        };
        if let Some(labels) = fixture["labels"].as_object() {
            for (name, label) in labels {
                rules = if let Some(name) = name.strip_suffix(".*") {
                    rules.item_label(name, label.as_str().unwrap())
                } else {
                    rules.label(name, label.as_str().unwrap())
                };
            }
        }
        if let Some(messages) = fixture["messages"].as_object() {
            for (key, message) in messages {
                let (name, rule) = key.rsplit_once('.').unwrap();
                let rule = if rule == "min" {
                    "min_items"
                } else if rule == "max" {
                    if name == "tags" { "max_items" } else { "max_length" }
                } else {
                    rule
                };
                rules = if let Some(name) = name.strip_suffix(".*") {
                    rules.item_message(name, rule, message.as_str().unwrap())
                } else {
                    rules.message(name, rule, message.as_str().unwrap())
                };
            }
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
async fn inferred_decoder_failures_keep_their_message_identities_on_replay() {
    #[derive(Debug, Deserialize)]
    enum Choice {
        Yes,
    }
    #[derive(Debug, Deserialize, Validate)]
    #[expect(dead_code, reason = "only validation is exercised")]
    struct Decode {
        #[validate(messages(character = "One character, please."))]
        letter: char,
        #[validate(messages(numeric = "Send a number."))]
        amount: f64,
        #[validate(messages(finite = "Number is too large."))]
        small: f32,
        #[validate(messages(selected = "Choose yes."))]
        choice: Choice,
        #[validate(messages(invalid = "Choose a nonzero value."))]
        nonzero: std::num::NonZeroU32,
        #[validate(messages(required = "Pick something."))]
        enabled: bool,
    }
    let mut request = Request::from_http(
        http::Request::post("/")
            .header("content-type", "application/json")
            .body(laravel::axum::body::Body::from(
                json!({
                    "letter": "xx", "amount": "NaN", "small": "1e40", "choice": "No", "nonzero": 0, "enabled": null
                })
                .to_string(),
            ))
            .unwrap(),
    );
    request.load_input().await.unwrap();
    assert_eq!(
        serde_json::to_value(
            request
                .validate::<Decode>()
                .await
                .unwrap_err()
                .downcast_ref::<laravel::validation::InvalidInput>()
                .unwrap()
                .clone()
        )
        .unwrap(),
        json!({
            "letter": ["One character, please."], "amount": ["Send a number."], "small": ["Number is too large."],
            "choice": ["Choose yes."], "nonzero": ["Choose a nonzero value."], "enabled": ["Pick something."]
        })
    );
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn customized_messages_reach_inertia_page_errors() {
    use laravel::inertia::{self, Inertia};
    struct Handle;
    impl inertia::Middleware for Handle {}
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
                route.post("/form", |Valid(input): Valid<Input>| async { Json(input) });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(Handle));
            });
        })
        .create();
    let invalid = app
        .post("/form")
        .header("x-inertia", "true")
        .header("referer", "/form")
        .form(&[("email", ""), ("tags[7]", "")])
        .await;
    invalid.assert_redirect_to("/form").assert_nothing_reported();
    app.get("/form")
        .header("x-inertia", "true")
        .with_cookies_from(&invalid)
        .await
        .assert_inertia()
        .equals(
            "errors",
            json!({"email": "Please enter your email address.", "tags.7": "Tag #8 cannot be blank."}),
        );
}

#[tokio::test]
async fn child_condition_labels_and_nested_positions_use_the_declaring_scope() {
    let response = app()
        .post("/api/children")
        .form(&[
            ("members[7][name]", "ok"),
            ("members[7][quantity]", "1"),
            ("members[7][kind]", "ship"),
            ("members[7][tags][2]", ""),
            ("members[2][name]", "ok"),
            ("members[2][quantity]", "1"),
            ("members[2][kind]", "pickup"),
            ("home[name]", "ok"),
            ("home[quantity]", "1"),
            ("home[kind]", "ship"),
        ])
        .await;
    assert_eq!(
        response.json()["errors"],
        json!({
            "members.7.street": ["The street address field is required when shipping mode is ship."],
            "members.7.tags.2": ["Tag #8 is required."],
            "home.street": ["The street address field is required when shipping mode is ship."]
        })
    );
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn customized_messages_render_in_htmx_form_fragments() {
    use laravel::http::{IntoResponse, StatusCode};
    let root = support::TempDir::with_files(
        "validation-messages",
        &[(
            "resources/views/form.html",
            "{% block form %}<p>{{ errors.email[0] }}</p>{% endblock %}",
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
                route.post("/form", |request: Request| async move {
                    match request.validate::<Input>().await {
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
    app.post("/form")
        .htmx()
        .form(&[("email", "")])
        .await
        .assert_status(422)
        .assert_fragment_is("form")
        .assert_see("Please enter your email address.")
        .assert_nothing_reported();
}

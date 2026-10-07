use laravel::validation::{InvalidInput, Rule, Rules};
use serde_json::{Value, json};

fn fixture_rule(name: &str, args: &Value) -> Rule {
    let reference = || args[0].as_str().unwrap().to_owned();
    let values = || {
        args.as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    match name {
        "filled" => Rule::Filled,
        "present" => Rule::Present,
        "missing" => Rule::Missing,
        "prohibited" => Rule::Prohibited,
        "accepted" => Rule::Accepted,
        "declined" => Rule::Declined,
        "ascii" => Rule::Ascii,
        "alpha" => Rule::Alpha,
        "alpha_dash" => Rule::AlphaDash,
        "alpha_num" => Rule::AlphaNum,
        "lowercase" => Rule::Lowercase,
        "uppercase" => Rule::Uppercase,
        "hex_color" => Rule::HexColor,
        "ip" => Rule::Ip,
        "ipv4" => Rule::Ipv4,
        "ipv6" => Rule::Ipv6,
        "mac_address" => Rule::MacAddress,
        "json" => Rule::Json,
        "uuid" => Rule::Uuid,
        "ulid" => Rule::Ulid,
        "base64" => Rule::Base64,
        "min_length" => Rule::MinLength(args[0].as_u64().unwrap() as usize),
        "digits" => Rule::Digits(args[0].as_u64().unwrap() as usize),
        "min_digits" => Rule::MinDigits(args[0].as_u64().unwrap() as usize),
        "max_digits" => Rule::MaxDigits(args[0].as_u64().unwrap() as usize),
        "accepted_if" => Rule::AcceptedIf {
            field: reference(),
            value: args[1].clone(),
        },
        "declined_if" => Rule::DeclinedIf {
            field: reference(),
            value: args[1].clone(),
        },
        "present_if" => Rule::PresentIf {
            field: reference(),
            value: args[1].clone(),
        },
        "present_unless" => Rule::PresentUnless {
            field: reference(),
            value: args[1].clone(),
        },
        "missing_if" => Rule::MissingIf {
            field: reference(),
            value: args[1].clone(),
        },
        "missing_unless" => Rule::MissingUnless {
            field: reference(),
            value: args[1].clone(),
        },
        "required_unless" => Rule::RequiredUnless {
            field: reference(),
            value: args[1].clone(),
        },
        "prohibited_unless" => Rule::ProhibitedUnless {
            field: reference(),
            value: args[1].clone(),
        },
        "required_if_accepted" => Rule::RequiredIfAccepted(reference()),
        "required_if_declined" => Rule::RequiredIfDeclined(reference()),
        "prohibited_if_accepted" => Rule::ProhibitedIfAccepted(reference()),
        "prohibited_if_declined" => Rule::ProhibitedIfDeclined(reference()),
        "same" => Rule::Same(reference()),
        "different" => Rule::Different(reference()),
        "required_with_all" => Rule::RequiredWithAll(values()),
        "required_without" => Rule::RequiredWithout(values()),
        "required_without_all" => Rule::RequiredWithoutAll(values()),
        "present_with" => Rule::PresentWith(values()),
        "present_with_all" => Rule::PresentWithAll(values()),
        "missing_with" => Rule::MissingWith(values()),
        "missing_with_all" => Rule::MissingWithAll(values()),
        "prohibits" => Rule::Prohibits(values()),
        "starts_with" => Rule::StartsWith(values()),
        "ends_with" => Rule::EndsWith(values()),
        "doesnt_start_with" => Rule::DoesntStartWith(values()),
        "doesnt_end_with" => Rule::DoesntEndWith(values()),
        "one_of" => Rule::OneOf(values()),
        "not_one_of" => Rule::NotOneOf(values()),
        "digits_between" => Rule::DigitsBetween(args[0].as_u64().unwrap() as usize, args[1].as_u64().unwrap() as usize),
        "required" => Rule::Required,
        "string" => Rule::String,
        "confirmed" => Rule::Confirmed,
        "max_length" => Rule::MaxLength(args[0].as_u64().unwrap() as usize),
        "required_if" => Rule::RequiredIf {
            field: reference(),
            value: args[1].clone(),
        },
        "prohibited_if" => Rule::ProhibitedIf {
            field: reference(),
            value: args[1].clone(),
        },
        "required_with" => Rule::RequiredWith(values()),
        _ => panic!("unknown fixture rule {name}"),
    }
}

#[tokio::test]
async fn catalog_rules_and_default_messages_match_classic() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-catalog.json")).unwrap();
    let mut failures = Vec::new();
    for fixture in fixtures {
        let name = fixture["rule"].as_str().unwrap();
        let mut rules = Rules::new();
        if matches!(name, "min_length" | "max_length") {
            rules = rules.field("test_value", [Rule::String]);
        }
        rules = rules.field("test_value", [fixture_rule(name, &fixture["args"])]);
        if fixture["nullable"] == true {
            rules = rules.nullable("test_value");
        }
        for (name, label) in fixture["labels"].as_object().unwrap() {
            rules = rules.label(name, label.as_str().unwrap());
        }
        let errors = match rules.validate(fixture["input"].as_object().unwrap()).await {
            Ok(()) => json!({}),
            Err(error) => serde_json::to_value(error.downcast_ref::<InvalidInput>().unwrap()).unwrap(),
        };
        if errors != fixture["errors"] {
            failures.push(format!(
                "{}: actual {} expected {}",
                fixture["name"], errors, fixture["errors"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Signup {
    #[validate(required, ascii, alpha_dash, lowercase, min_length = 3, max_length = 20)]
    username: String,
    #[validate(accepted, label = "terms of service")]
    terms: bool,
    #[validate(declined)]
    marketing: bool,
    #[validate(one_of("ship", "pickup"))]
    delivery: String,
    #[validate(required_unless("delivery", "pickup"), starts_with("Street ", "Road "))]
    address: Option<String>,
    #[validate(
        present,
        each(
            bail,
            ascii,
            alpha_num,
            min_length = 2,
            messages(ascii = "Tag :position must be ASCII.")
        )
    )]
    tags: Option<Vec<String>>,
    #[validate(missing)]
    admin: Option<Value>,
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/signup", |Valid(input): Valid<Signup>| async { Json(input) });
                route.post("/shipments", |Valid(input): Valid<Shipments>| async { Json(input) });
            });
        })
        .create()
}

#[tokio::test]
async fn signup_rules_validate_json_and_form_input() {
    let app = app();
    app.post("/api/signup")
        .json(&json!({"username":"taylor", "terms":true, "marketing":false, "delivery":"ship", "address":"Street 1", "tags":["rust"]}))
        .await.assert_ok();
    let response = app
        .post("/api/signup")
        .form(&[
            ("username", "taylor"),
            ("terms", "on"),
            ("marketing", "off"),
            ("delivery", "pickup"),
            ("tags[7]", "rust"),
        ])
        .await;
    response.assert_ok();
    assert_eq!(response.json()["terms"], true);
    assert_eq!(response.json()["marketing"], false);
    assert_eq!(response.json()["tags"], json!(["rust"]));

    let response = app.post("/api/signup")
        .json(&json!({"username":"ab", "terms":false, "marketing":true, "delivery":"ship", "tags":{"7":"é", "2":"a"}, "admin":null}))
        .await;
    response.assert_status(422);
    response.assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "username":["The username field must be at least 3 characters."],
            "terms":["The terms of service field must be accepted."],
            "marketing":["The marketing field must be declined."],
            "address":["The address field is required unless delivery is in pickup."],
            "tags.7":["Tag 8 must be ASCII."],
            "tags.2":["The tags.2 field must be at least 2 characters."],
            "admin":["The admin field must be missing."]
        })
    );
}

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Shipment {
    #[serde(rename = "delivery", alias = "method")]
    #[validate(label = "delivery method", one_of("ship", "pickup"))]
    mode: String,
    #[validate(required_if_accepted("insured"), digits_between(2, 4))]
    insurance_code: Option<String>,
    insured: Option<bool>,
    #[validate(required_unless("delivery", "pickup"), label = "shipping address")]
    address: Option<String>,
    #[validate(present_with("delivery"))]
    instructions: Option<String>,
    #[validate(missing_with("instructions"))]
    internal_note: Option<Value>,
    #[validate(same("address"))]
    repeated_address: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Shipments {
    #[validate]
    shipments: Vec<Shipment>,
}

#[tokio::test]
async fn references_resolve_aliases_in_each_sparse_entry_and_use_labels() {
    let response = app()
        .post("/api/shipments")
        .json(&json!({"shipments":{
            "7":{"method":"ship", "insured":true, "instructions":null, "internal_note":null},
            "2":{"delivery":"pickup", "instructions":null},
            "9":{"delivery":"ship", "address":"here", "instructions":"call", "repeated_address":"elsewhere"}
        }}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "shipments.7.insurance_code":["The shipments.7.insurance code field is required when shipments.7.insured is accepted."],
            "shipments.7.address":["The shipping address field is required unless delivery method is in pickup."],
            "shipments.7.internal_note":["The shipments.7.internal note field must be missing when shipments.7.instructions is present."],
            "shipments.9.repeated_address":["The shipments.9.repeated address field must match shipping address."]
        })
    );
}

#[derive(Deserialize, Validate)]
#[expect(dead_code, reason = "compile coverage for every built-in attribute and message name")]
struct Catalog {
    #[validate(filled, messages(filled = "Custom :attribute."))]
    filled: Option<Value>,
    #[validate(present, messages(present = "Custom :attribute."))]
    present: Option<Value>,
    #[validate(missing, messages(missing = "Custom :attribute."))]
    missing: Option<Value>,
    #[validate(prohibited, messages(prohibited = "Custom :attribute."))]
    prohibited: Option<Value>,
    #[validate(accepted, messages(accepted = "Custom :attribute."))]
    accepted: Option<Value>,
    #[validate(declined, messages(declined = "Custom :attribute."))]
    declined: Option<Value>,
    #[validate(ascii, messages(ascii = "Custom :attribute."))]
    ascii: Option<Value>,
    #[validate(alpha, messages(alpha = "Custom :attribute."))]
    alpha: Option<Value>,
    #[validate(alpha_dash, messages(alpha_dash = "Custom :attribute."))]
    alpha_dash: Option<Value>,
    #[validate(alpha_num, messages(alpha_num = "Custom :attribute."))]
    alpha_num: Option<Value>,
    #[validate(lowercase, messages(lowercase = "Custom :attribute."))]
    lowercase: Option<Value>,
    #[validate(uppercase, messages(uppercase = "Custom :attribute."))]
    uppercase: Option<Value>,
    #[validate(hex_color, messages(hex_color = "Custom :attribute."))]
    hex_color: Option<Value>,
    #[validate(ip, messages(ip = "Custom :attribute."))]
    ip: Option<Value>,
    #[validate(ipv4, messages(ipv4 = "Custom :attribute."))]
    ipv4: Option<Value>,
    #[validate(ipv6, messages(ipv6 = "Custom :attribute."))]
    ipv6: Option<Value>,
    #[validate(mac_address, messages(mac_address = "Custom :attribute."))]
    mac_address: Option<Value>,
    #[validate(json, messages(json = "Custom :attribute."))]
    json: Option<Value>,
    #[validate(uuid, messages(uuid = "Custom :attribute."))]
    uuid: Option<Value>,
    #[validate(ulid, messages(ulid = "Custom :attribute."))]
    ulid: Option<Value>,
    #[validate(base64, messages(base64 = "Custom :attribute."))]
    base64: Option<Value>,
    #[validate(min_length = 3, messages(min_length = "Custom :attribute."))]
    min_length: Option<Value>,
    #[validate(digits = 3, messages(digits = "Custom :attribute."))]
    digits: Option<Value>,
    #[validate(min_digits = 3, messages(min_digits = "Custom :attribute."))]
    min_digits: Option<Value>,
    #[validate(max_digits = 3, messages(max_digits = "Custom :attribute."))]
    max_digits: Option<Value>,
    #[validate(accepted_if("other", "value"), messages(accepted_if = "Custom :attribute."))]
    accepted_if: Option<Value>,
    #[validate(declined_if("other", "value"), messages(declined_if = "Custom :attribute."))]
    declined_if: Option<Value>,
    #[validate(present_if("other", "value"), messages(present_if = "Custom :attribute."))]
    present_if: Option<Value>,
    #[validate(present_unless("other", "value"), messages(present_unless = "Custom :attribute."))]
    present_unless: Option<Value>,
    #[validate(missing_if("other", "value"), messages(missing_if = "Custom :attribute."))]
    missing_if: Option<Value>,
    #[validate(missing_unless("other", "value"), messages(missing_unless = "Custom :attribute."))]
    missing_unless: Option<Value>,
    #[validate(required_unless("other", "value"), messages(required_unless = "Custom :attribute."))]
    required_unless: Option<Value>,
    #[validate(
        prohibited_unless("other", "value"),
        messages(prohibited_unless = "Custom :attribute.")
    )]
    prohibited_unless: Option<Value>,
    #[validate(required_if_accepted("other"), messages(required_if_accepted = "Custom :attribute."))]
    required_if_accepted: Option<Value>,
    #[validate(required_if_declined("other"), messages(required_if_declined = "Custom :attribute."))]
    required_if_declined: Option<Value>,
    #[validate(
        prohibited_if_accepted("other"),
        messages(prohibited_if_accepted = "Custom :attribute.")
    )]
    prohibited_if_accepted: Option<Value>,
    #[validate(
        prohibited_if_declined("other"),
        messages(prohibited_if_declined = "Custom :attribute.")
    )]
    prohibited_if_declined: Option<Value>,
    #[validate(same("other"), messages(same = "Custom :attribute."))]
    same: Option<Value>,
    #[validate(different("other"), messages(different = "Custom :attribute."))]
    different: Option<Value>,
    #[validate(required_with_all("other"), messages(required_with_all = "Custom :attribute."))]
    required_with_all: Option<Value>,
    #[validate(required_without("other"), messages(required_without = "Custom :attribute."))]
    required_without: Option<Value>,
    #[validate(required_without_all("other"), messages(required_without_all = "Custom :attribute."))]
    required_without_all: Option<Value>,
    #[validate(present_with("other"), messages(present_with = "Custom :attribute."))]
    present_with: Option<Value>,
    #[validate(present_with_all("other"), messages(present_with_all = "Custom :attribute."))]
    present_with_all: Option<Value>,
    #[validate(missing_with("other"), messages(missing_with = "Custom :attribute."))]
    missing_with: Option<Value>,
    #[validate(missing_with_all("other"), messages(missing_with_all = "Custom :attribute."))]
    missing_with_all: Option<Value>,
    #[validate(prohibits("other"), messages(prohibits = "Custom :attribute."))]
    prohibits: Option<Value>,
    #[validate(starts_with("other"), messages(starts_with = "Custom :attribute."))]
    starts_with: Option<Value>,
    #[validate(ends_with("other"), messages(ends_with = "Custom :attribute."))]
    ends_with: Option<Value>,
    #[validate(doesnt_start_with("other"), messages(doesnt_start_with = "Custom :attribute."))]
    doesnt_start_with: Option<Value>,
    #[validate(doesnt_end_with("other"), messages(doesnt_end_with = "Custom :attribute."))]
    doesnt_end_with: Option<Value>,
    #[validate(one_of("other"), messages(one_of = "Custom :attribute."))]
    one_of: Option<Value>,
    #[validate(not_one_of("other"), messages(not_one_of = "Custom :attribute."))]
    not_one_of: Option<Value>,
    #[validate(digits_between(2, 4), messages(digits_between = "Custom :attribute."))]
    digits_between: Option<Value>,
}

#[test]
fn all_catalog_attributes_and_message_names_compile() {
    let _ = Catalog::rules();
}

#[tokio::test]
async fn choice_messages_use_the_renamed_rule_keys() {
    let input = json!({"one_of": "unknown", "not_one_of": "other"});
    let error = Catalog::rules().validate(input.as_object().unwrap()).await.unwrap_err();
    let invalid = error.downcast_ref::<laravel::validation::InvalidInput>().unwrap();
    assert_eq!(invalid.errors()["one_of"], ["Custom one of."]);
    assert_eq!(invalid.errors()["not_one_of"], ["Custom not one of."]);
}

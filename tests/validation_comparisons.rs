use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Field, InvalidInput, Rule, RuleError, Rules, Valid, Validate, ValidationRule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn comparison(name: &str, other: &str) -> Rule {
    match name {
        "gt" => Rule::gt(other),
        "gte" => Rule::gte(other),
        "lt" => Rule::lt(other),
        "lte" => Rule::lte(other),
        _ => unreachable!(),
    }
}

async fn errors(rules: Rules, input: Value) -> Value {
    match rules.validate(input.as_object().unwrap()).await {
        Ok(()) => json!({}),
        Err(error) => serde_json::to_value(error.downcast_ref::<InvalidInput>().unwrap().errors()).unwrap(),
    }
}

#[tokio::test]
async fn numeric_field_comparisons_and_complete_messages_match_classic() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-comparisons.json")).unwrap();
    let mut failures = Vec::new();
    for fixture in fixtures {
        let rule = fixture["rule"].as_str().unwrap();
        let mut rules = Rules::new()
            .field("maximum", [comparison(rule, "minimum")])
            .label("maximum", "Maximum price")
            .label("minimum", "Minimum price");
        if fixture["nullable"] == true {
            rules = rules.nullable("maximum");
        }
        let actual = errors(rules, fixture["input"].clone()).await;
        if actual != fixture["errors"] {
            failures.push(format!(
                "{rule} {} nullable={}: {actual} != {}",
                fixture["input"], fixture["nullable"], fixture["errors"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[derive(Debug, Deserialize, Serialize, Validate)]
struct PriceRange {
    #[serde(alias = "low")]
    #[validate(required, label = "Minimum price")]
    minimum: u64,
    #[validate(required, gte("minimum"), label = "Maximum price")]
    maximum: u64,
    #[validate(lte("maximum"))]
    discount: Option<f64>,
    #[validate(gt("minimum"))]
    above: Option<f64>,
    #[validate(lt("maximum"))]
    below: Option<f64>,
    #[serde(default)]
    #[validate(each(gt("minimum"), messages(gt = "Entry :position must exceed :other (:value).")))]
    samples: Vec<Option<f64>>,
}

#[derive(Deserialize, Serialize, Validate)]
struct Catalog {
    minimum: u64,
    #[validate]
    price: PriceRange,
    #[validate]
    ranges: Vec<PriceRange>,
}

#[derive(Deserialize, Serialize, Validate)]
struct Limits {
    #[validate(label = "Price floor")]
    floor: u64,
}

#[derive(Deserialize, Serialize, Validate)]
struct Offer {
    #[serde(alias = "prices")]
    #[validate]
    limits: Limits,
    #[validate(gte("limits.floor"), messages(gte = ":attribute must meet :other (:value)."))]
    amount: u64,
}

#[derive(Deserialize, Serialize, Validate)]
struct DefaultRange {
    #[serde(default)]
    minimum: u64,
    #[validate(gte("minimum"))]
    maximum: u64,
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/ranges", |Valid(input): Valid<PriceRange>| async { Json(input) });
                route.post("/catalogs", |Valid(input): Valid<Catalog>| async { Json(input) });
                route.post("/offers", |Valid(input): Valid<Offer>| async { Json(input) });
                route.post("/defaults", |Valid(input): Valid<DefaultRange>| async { Json(input) });
            });
        })
        .create()
}

#[tokio::test]
async fn comparisons_accept_json_and_forms_and_keep_nullable_entries() {
    let app = app();
    let response = app
        .post("/api/ranges")
        .json(
            &json!({"minimum": 5, "maximum": 5, "discount": 5, "above": 6, "below": 4,
            "samples": [null, 6]}),
        )
        .await;
    response.assert_ok();
    assert_eq!(response.json()["samples"], json!([null, 6.0]));

    let response = app
        .post("/api/ranges")
        .form(&[
            ("low", "9007199254740992"),
            ("maximum", "9007199254740993"),
            ("above", "9007199254740992.000000000000000001"),
            ("samples[7]", "9007199254740994"),
        ])
        .await;
    response.assert_ok();
    assert_eq!(response.json()["minimum"], json!(9007199254740992_u64));
    // Rules see the submitted decimal digits before the f64 field is decoded.
    assert_eq!(response.json()["above"], json!(9007199254740992.0));
}

#[tokio::test]
async fn comparisons_report_defaults_custom_entry_messages_and_original_sparse_keys() {
    let response = app()
        .post("/api/ranges")
        .form(&[
            ("minimum", "10"),
            ("maximum", "5"),
            ("discount", "6"),
            ("above", "10"),
            ("below", "5"),
            ("samples[7]", "10"),
        ])
        .await;
    response.assert_status(422);
    response.assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "maximum": ["The Maximum price field must be greater than or equal to 10."],
            "discount": ["The discount field must be less than or equal to 5."],
            "above": ["The above field must be greater than 10."],
            "below": ["The below field must be less than 5."],
            "samples.7": ["Entry 8 must exceed Minimum price (10)."]
        })
    );
}

#[tokio::test]
async fn comparisons_use_submitted_references_and_keep_required_and_integer_decoding_checks() {
    let app = app();
    let response = app
        .post("/api/ranges")
        .json(&json!({"minimum": false, "maximum": 1}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "minimum": ["The Minimum price field must be an integer."],
            "maximum": ["The Maximum price field must be greater than or equal to Minimum price."]
        })
    );

    let response = app
        .post("/api/ranges")
        .json(&json!({"minimum": 1, "maximum": 1.5}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "maximum": ["The Maximum price field must be an integer."]
        })
    );

    let response = app
        .post("/api/ranges")
        .json(&json!({"minimum": 1, "maximum": null}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "maximum": ["The Maximum price field is required."]
        })
    );

    let response = app.post("/api/defaults").json(&json!({"maximum": 1})).await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "maximum": ["The maximum field must be greater than or equal to minimum."]
        })
    );
}

#[tokio::test]
async fn nested_objects_and_sparse_lists_compare_only_their_own_siblings() {
    let app = app();
    let response = app
        .post("/api/catalogs")
        .json(&json!({"minimum": 100,
            "price": {"minimum": 1, "maximum": 2, "above": 2},
            "ranges": [{"minimum": 5, "maximum": 5}, {"minimum": 10, "maximum": 11}]}))
        .await;
    response.assert_ok();

    let response = app
        .post("/api/catalogs")
        .form(&[
            ("minimum", "100"),
            ("price[minimum]", "1"),
            ("price[maximum]", "2"),
            ("ranges[2][low]", "5"),
            ("ranges[2][maximum]", "5"),
            ("ranges[7][low]", "10"),
            ("ranges[7][maximum]", "9"),
            ("ranges[7][samples][3]", "10"),
        ])
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "ranges.7.maximum": ["The Maximum price field must be greater than or equal to 10."],
            "ranges.7.samples.3": ["Entry 8 must exceed Minimum price (10)."]
        })
    );
}

#[tokio::test]
async fn dotted_references_resolve_parent_aliases_labels_and_primary_name_precedence() {
    let app = app();
    let response = app
        .post("/api/offers")
        .form(&[("prices[floor]", "10"), ("amount", "9")])
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({"amount": ["amount must meet Price floor (10)."]})
    );

    // A primary name wins even when its alias contains a stricter bound.
    let input = json!({"minimum": 1, "low": 10, "maximum": 5});
    assert_eq!(errors(PriceRange::rules(), input).await, json!({}));
    let input = json!({"limits": {"floor": 1}, "prices": {"floor": 10}, "amount": 5});
    assert_eq!(errors(Offer::rules(), input).await, json!({}));
}

#[tokio::test]
async fn invalid_references_fail_without_becoming_zero_lengths_or_literal_bounds() {
    for rule in ["gt", "gte", "lt", "lte"] {
        for reference in [
            None,
            Some(json!(null)),
            Some(json!(false)),
            Some(json!(true)),
            Some(json!("")),
            Some(json!("text")),
            Some(json!("NaN")),
            Some(json!("inf")),
            Some(json!([])),
            Some(json!({"value": 0})),
        ] {
            let mut input = json!({"value": 1});
            if let Some(reference) = reference {
                input["other"] = reference;
            }
            let message = format!("{} requires Other amount.", rule);
            let rules = Rules::new()
                .field("value", [comparison(rule, "other")])
                .label("other", "Other amount")
                .message("value", rule, format!("{rule} requires :value."));
            assert_eq!(errors(rules, input).await, json!({"value": [message]}));
        }
        // A numeric-looking reference is a field path, never an inline bound.
        let input = json!({"value": 5});
        assert_ne!(
            errors(Rules::new().field("value", [comparison(rule, "1")]), input).await,
            json!({})
        );
    }
    let input = json!({"value": 5, "1": 4});
    assert_eq!(
        errors(Rules::new().field("value", [Rule::gt("1")]), input).await,
        json!({})
    );
}

#[tokio::test]
async fn precise_comparisons_handle_large_integers_tiny_fractions_and_negative_values() {
    for (left, right, ordering) in [
        (
            u128::MAX.to_string(),
            (u128::MAX - 1).to_string(),
            std::cmp::Ordering::Greater,
        ),
        (
            i128::MIN.to_string(),
            (i128::MIN + 1).to_string(),
            std::cmp::Ordering::Less,
        ),
        (
            "9007199254740993.000000000000000001".into(),
            "9007199254740993".into(),
            std::cmp::Ordering::Greater,
        ),
        ("1e-1000000".into(), "0".into(), std::cmp::Ordering::Greater),
        ("-1e-1000000".into(), "0".into(), std::cmp::Ordering::Less),
        ("-0.0000e1000000".into(), "0".into(), std::cmp::Ordering::Equal),
        (
            "9.007199254740993e15".into(),
            "9007199254740993.0".into(),
            std::cmp::Ordering::Equal,
        ),
    ] {
        for (rule, valid) in [
            ("gt", ordering.is_gt()),
            ("gte", ordering.is_ge()),
            ("lt", ordering.is_lt()),
            ("lte", ordering.is_le()),
        ] {
            let input = json!({"value": left, "other": right});
            let result = errors(Rules::new().field("value", [comparison(rule, "other")]), input.clone()).await;
            assert_eq!(result == json!({}), valid, "{rule}: {input} => {result}");
        }
    }
}

struct Probe(Arc<AtomicUsize>);

impl ValidationRule for Probe {
    async fn validate(&self, _: &Field<'_>) -> Result<(), RuleError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn numeric_failures_keep_the_numeric_key_and_bail_skips_later_service_checks() {
    let input = json!({"value": "text", "other": 5});
    let rules = Rules::new()
        .field("value", [Rule::gte("other")])
        .message("value", "numeric", "Enter a number.");
    assert_eq!(errors(rules, input).await, json!({"value": ["Enter a number."]}));

    let calls = Arc::new(AtomicUsize::new(0));
    let rules = Rules::new().field(
        "value",
        [Rule::gt("other"), Rule::custom(Probe(calls.clone())), Rule::Bail],
    );
    assert_ne!(errors(rules, json!({"value": 5, "other": 5})).await, json!({}));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Parameters are inserted literally, without interpreting placeholder-like labels.
    let rules = Rules::new()
        .field("value", [Rule::gte("other")])
        .label("other", ":attribute")
        .message("value", "gte", "Compare :other with :value.");
    assert_eq!(
        errors(rules, json!({"value": 1})).await,
        json!({"value": ["Compare :attribute with :attribute."]})
    );
}

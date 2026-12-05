use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{LocalizedDecimal, Sometimes, Valid, Validate};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Amounts {
    #[validate(required, decimal(2), min_value(0), max_value(2000), multiple_of(0.05))]
    amount: LocalizedDecimal,
    optional: Option<LocalizedDecimal>,
    #[serde(default, skip_serializing)]
    later: Sometimes<LocalizedDecimal>,
    #[serde(default)]
    lines: Vec<LocalizedDecimal>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_LOCALE", "de")]))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/amounts", |Valid(input): Valid<Amounts>| async move { Json(input) });
            });
        })
        .create()
}

#[tokio::test]
async fn localized_input_validates_exact_values_and_serializes_canonical_decimals() {
    let app = app();
    let response = app
        .post("/api/amounts")
        .json(json!({"amount":"1.234,50", "optional": null,
        "lines":["9.007.199.254.740.993,12", "0,10"]}))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["amount"], "1234.50");
    assert_eq!(response.json()["lines"][0], "9007199254740993.12");
    let response = app.post("/api/amounts").form([("amount", "1.234,50")]).await;
    response.assert_ok();
    assert_eq!(response.json()["amount"], "1234.50");
    let response = app
        .post("/api/amounts")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(r#"{"amount":1234.50,"lines":[9007199254740993]}"#)
        .await;
    response.assert_ok();
    assert_eq!(response.json()["lines"][0], "9007199254740993");
    app.post("/api/amounts")
        .json(json!({"amount":"0,00"}))
        .await
        .assert_ok();
}

#[tokio::test]
async fn localized_input_reports_invalid_nested_values_and_numeric_rule_failures() {
    let app = app();
    for input in [
        json!({"amount":"1.234,51"}),
        json!({"amount":"-1,00"}),
        json!({"amount":"2.001,00"}),
        json!({"amount":"1,000"}),
        json!({"amount":"12.34,50"}),
        json!({"amount":{"$serde_json::private::Number":"1.00"}}),
    ] {
        let response = app.post("/api/amounts").json(input).await;
        response.assert_status(422);
        assert!(response.json()["errors"]["amount"].is_array(), "{}", response.text());
    }
    let response = app
        .post("/api/amounts")
        .json(json!({"amount":"1,00", "lines":["1,00", "bad"]}))
        .await;
    response.assert_status(422);
    assert!(response.json()["errors"]["lines.1"].is_array());
}

#[tokio::test]
async fn localized_form_errors_preserve_original_input() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("APP_LOCALE", "de")
        .with_routing(|routing, _| {
            routing.web(|r| {
                r.post("/amounts", |Valid(input): Valid<Amounts>| async move { Json(input) });
            });
        })
        .create();
    let response = app
        .post("/amounts")
        .header("referer", "http://localhost/amounts")
        .form([("amount", "1.234,51")])
        .await;
    response
        .assert_redirect()
        .assert_session_has("_old_input.amount", "1.234,51");
}

#[tokio::test]
async fn localized_wrappers_and_explicit_parsing_do_not_change_canonical_decimal_input() {
    use laravel::http::Request;
    use laravel::numeric::Decimal;
    #[derive(Debug, Deserialize, Validate)]
    #[validate(anyone)]
    struct Mixed {
        canonical: Decimal,
        wrapped: Box<LocalizedDecimal>,
        optional: Option<LocalizedDecimal>,
        later: Sometimes<LocalizedDecimal>,
    }
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_LOCALE", "de")]))
        .with_routing(|routing, _| {
            routing.api(|r| {
                r.post("/mixed", |request: Request| async move {
                    let input = request.parse::<Mixed>()?;
                    let Sometimes::Present(later) = input.later else {
                        panic!("the input included later")
                    };
                    Ok::<_, laravel::Error>(Json(json!({"canonical": input.canonical, "wrapped": input.wrapped,
                        "optional": input.optional, "later": later.into_inner()})))
                });
            });
        })
        .create();
    let response = app
        .post("/api/mixed")
        .json(json!({"canonical":"1234.50", "wrapped":"1.234,50", "optional":"0,10", "later":"1,25"}))
        .await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({"canonical":"1234.50", "wrapped":"1234.50", "optional":"0.10", "later":"1.25"})
    );
}

#[tokio::test]
async fn buffered_serde_input_respects_the_decimal_object_guard() {
    app()
        .scope(async || {
            let localized: LocalizedDecimal = serde_json::from_str(r#""1.234,50""#).unwrap();
            assert_eq!(localized.into_inner().to_string(), "1234.50");
            for object in [
                r#"{"$serde_json::private::Number":"1234.50"}"#,
                r#"{"$serde_json::private::RawValue":"1234.50"}"#,
            ] {
                let spoofed = serde_json::from_str::<LocalizedDecimal>(object);
                assert!(spoofed.is_err(), "buffered object input must not impersonate a number");
            }
        })
        .await;
}

#[tokio::test]
async fn arabic_localized_input_accepts_latin_keyboard_digits_and_preserves_errors() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_LOCALE", "ar_SA")]))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/amounts", |Valid(input): Valid<Amounts>| async move { Json(input) });
            });
        })
        .create();
    for amount in ["1234٫00", "١٢٣٤٫٠٠", "1٢3٤٫0٠", "1٬٢٣4٫٥0"] {
        let response = app
            .post("/api/amounts")
            .json(json!({"amount": amount, "optional": "0٫١0", "lines": ["1٢"]}))
            .await;
        response.assert_ok();
        assert_eq!(response.json()["optional"], "0.10");
        assert_eq!(response.json()["lines"][0], "12");
        let response = app.post("/api/amounts").form([("amount", amount)]).await;
        response.assert_ok();
    }
    let response = app
        .post("/api/amounts")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(r#"{"amount":1234.50,"lines":[9007199254740993]}"#)
        .await;
    response.assert_ok();
    assert_eq!(response.json()["amount"], "1234.50");
    assert_eq!(response.json()["lines"][0], "9007199254740993");
    let response = app
        .post("/api/amounts")
        .json(json!({"amount": "1234٫00", "lines": ["1", "12.5"]}))
        .await;
    response.assert_status(422);
    assert!(response.json()["errors"]["lines.1"].is_array());
}

#[tokio::test]
async fn thai_localized_input_accepts_native_digits_and_preserves_canonical_json_numbers() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_LOCALE", "th-TH")]))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/amounts", |Valid(input): Valid<Amounts>| async move { Json(input) });
            });
        })
        .create();
    for amount in ["๑,๒๓๔.๕๐", "1,๒3๔.5๐", "1234.50"] {
        let response = app
            .post("/api/amounts")
            .json(json!({"amount": amount, "optional": "๐.๑๐", "lines": ["๑๒.๐๐", "๙๐๐๗๑๙๙๒๕๔๗๔๐๙๙๓.๑๒"]}))
            .await;
        response.assert_ok();
        assert_eq!(response.json()["amount"], "1234.50");
        assert_eq!(response.json()["optional"], "0.10");
        assert_eq!(response.json()["lines"][0], "12.00");
        assert_eq!(response.json()["lines"][1], "9007199254740993.12");
        let response = app.post("/api/amounts").form([("amount", amount)]).await;
        response.assert_ok();
        assert_eq!(response.json()["amount"], "1234.50");
        assert!(response.json()["optional"].is_null());
    }
    let response = app
        .post("/api/amounts")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(r#"{"amount":1234.50,"lines":[9007199254740993.12]}"#)
        .await;
    response.assert_ok();
    assert_eq!(response.json()["amount"], "1234.50");
    assert_eq!(response.json()["lines"][0], "9007199254740993.12");
    let response = app
        .post("/api/amounts")
        .json(json!({"amount": "๑๒๓.๐๐", "lines": ["๑.๐๐", "๑๒,๓๔.๕๐"]}))
        .await;
    response.assert_status(422);
    assert!(response.json()["errors"]["lines.1"].is_array());
    let response = app.post("/api/amounts").json(json!({"amount": "๑,๒๓๔.๕๑"})).await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"]["amount"],
        json!(["The amount field must be a multiple of 0.05."])
    );
}

#[tokio::test]
async fn thai_form_errors_preserve_the_original_native_digit_input() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("APP_LOCALE", "th")
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/amounts", |Valid(input): Valid<Amounts>| async move { Json(input) });
            });
        })
        .create();
    // Parses successfully, then fails the existing multiple_of(0.05) validation rule.
    app.post("/amounts")
        .header("referer", "http://localhost/amounts")
        .form([("amount", "๑,๒๓๔.๕๑")])
        .await
        .assert_redirect()
        .assert_session_has("_old_input.amount", "๑,๒๓๔.๕๑");
}

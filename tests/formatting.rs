use laravel::format::{DateStyle, Formatter};
use laravel::numeric::Decimal;

fn decimal(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[test]
fn numbers_are_localized_without_losing_precision() {
    for (locale, expected) in [
        ("en", "1,234.50"),
        ("de", "1.234,50"),
        ("fr", "1\u{202f}234,50"),
        ("cs", "1\u{a0}234,50"),
        ("pt_BR", "1.234,50"),
    ] {
        assert_eq!(
            Formatter::new(locale).unwrap().number(&decimal("1234.5"), 2).unwrap(),
            expected,
            "{locale}"
        );
    }
    let f = Formatter::new("en").unwrap();
    assert_eq!(
        f.number(&decimal("9007199254740993.125"), 3).unwrap(),
        "9,007,199,254,740,993.125"
    );
    assert_eq!(f.number(&decimal("1.245"), 2).unwrap(), "1.24");
    assert_eq!(f.number(&decimal("1.255"), 2).unwrap(), "1.26");
    assert_eq!(f.number(&decimal("-1234.5"), 2).unwrap(), "-1,234.50");
    assert_eq!(f.number(&decimal("0"), 2).unwrap(), "0.00");
    assert!(f.number(&decimal("1"), 1025).is_err());
    assert!(Formatter::new("not a locale!").is_err());
}

#[test]
fn currencies_percentages_and_dates_use_locale_patterns() {
    let de = Formatter::new("de").unwrap();
    assert_eq!(de.currency(&decimal("1234.5"), "EUR").unwrap(), "1.234,50\u{a0}€");
    assert_eq!(
        Formatter::new("en-IE")
            .unwrap()
            .currency(&decimal("1234.5"), "EUR")
            .unwrap(),
        "€1,234.50"
    );
    assert_eq!(
        Formatter::new("tr")
            .unwrap()
            .currency(&decimal("1234.5"), "TRY")
            .unwrap(),
        "₺1.234,50"
    );
    assert_eq!(
        Formatter::new("en-US")
            .unwrap()
            .currency(&decimal("1234.5"), "JPY")
            .unwrap(),
        "¥1,234"
    );
    assert_eq!(
        Formatter::new("en-US")
            .unwrap()
            .currency(&decimal("1.2345"), "KWD")
            .unwrap(),
        "KWD\u{a0}1.234"
    );
    assert!(de.currency(&decimal("1"), "EURO").is_err());
    assert_eq!(de.percent(&decimal("12.5"), 1).unwrap(), "12,5\u{a0}%");
    assert_eq!(
        Formatter::new("tr").unwrap().percent(&decimal("12.5"), 1).unwrap(),
        "%12,5"
    );
    let date = "2026-10-05".parse().unwrap();
    assert_eq!(de.date(date, DateStyle::Long).unwrap(), "5. Oktober 2026");
    assert_eq!(de.date(date, DateStyle::Short).unwrap(), "05.10.26");
    assert_eq!(de.date(date, DateStyle::Medium).unwrap(), "05.10.2026");
}

#[test]
fn parsing_checks_grouping_and_keeps_exact_decimal_values() {
    let de = Formatter::new("de").unwrap();
    assert_eq!(de.parse_number("1.234,50").unwrap().to_string(), "1234.50");
    assert_eq!(de.parse_number("-1234,50").unwrap().to_string(), "-1234.50");
    for invalid in [
        "1,234.50", "12.34,50", "1.234,5x", "1e3", "", "€1,00", "12%", "NaN", "1,,2", "1.",
    ] {
        assert!(de.parse_number(invalid).is_err(), "{invalid}");
    }
    let fr = Formatter::new("fr").unwrap();
    for separator in [" ", "\u{a0}", "\u{202f}"] {
        assert_eq!(
            fr.parse_number(&format!("1{separator}234,50")).unwrap(),
            decimal("1234.50")
        );
    }
    assert!(de.parse_number(&"9".repeat(1025)).is_err());
    assert_eq!(
        Formatter::new("en-IN").unwrap().parse_number("12,34,567.89").unwrap(),
        decimal("1234567.89")
    );
    assert!(Formatter::new("en-IN").unwrap().parse_number("1,234,567.89").is_err());
}

#[tokio::test]
async fn locale_is_captured_and_concurrent_requests_do_not_share_it() {
    use laravel::{Application, config::Env, lang};
    let app = Application::configure().replace_env(Env::default()).create();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let check = |locale: &'static str, expected: &'static str, barrier: std::sync::Arc<tokio::sync::Barrier>| {
        app.scope(async move || {
            lang::set_locale(locale);
            let formatter = Formatter::current().unwrap();
            barrier.wait().await;
            assert_eq!(formatter.number(&decimal("1234.5"), 2).unwrap(), expected);
            assert_eq!(lang::locale(), locale);
            lang::set_locale("cs");
            assert_eq!(formatter.number(&decimal("1234.5"), 2).unwrap(), expected);
        })
    };
    tokio::join!(
        check("de", "1.234,50", barrier.clone()),
        check("en", "1,234.50", barrier)
    );
}

#[test]
fn parser_recognizes_icu_digits_and_format_parse_round_trips() {
    let arabic = Formatter::new("ar-u-nu-arab").unwrap();
    assert_eq!(arabic.parse_number("١٬٢٣٤٫٥٠").unwrap(), decimal("1234.50"));
    for locale in ["en", "de", "fr", "cs", "en-IN", "ar-u-nu-arab"] {
        let formatter = Formatter::new(locale).unwrap();
        for text in ["0.00", "1234.50", "-1234567.89", "9007199254740993.12"] {
            let value = decimal(text);
            let formatted = formatter.number(&value, 2).unwrap();
            assert_eq!(
                formatter.parse_number(&formatted).unwrap(),
                value,
                "{locale}: {formatted}"
            );
        }
    }
}

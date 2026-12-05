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
        "1,234.50", "1,234.5", "1 234,5", "12.34,50", "1.234,5x", "1e3", "", "€1,00", "12%", "NaN", "1,,2", "1.",
    ] {
        assert!(de.parse_number(invalid).is_err(), "{invalid}");
    }
    assert!(de.parse_number(&format!("{}1", "\u{200e}".repeat(3000))).is_err());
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

#[test]
fn keyboard_minus_signs_and_direction_marks_are_accepted() {
    for locale in ["sv", "fi", "nb", "lt", "sl", "et", "hr", "eu", "ar-SA-u-nu-latn"] {
        let f = Formatter::new(locale).unwrap();
        for sign in ["-", "−", "\u{200e}-", "\u{200f}−", "\u{61c}-"] {
            assert_eq!(
                f.parse_number(&format!("{sign}1234")).unwrap(),
                decimal("-1234"),
                "{locale}"
            );
        }
        for invalid in ["--1", "−-1", "1-2", "-", "−", "\u{200b}-1", "\u{2066}-1"] {
            assert!(f.parse_number(invalid).is_err(), "{locale}: {invalid}");
        }
        let output = f.number(&decimal("-1234.5"), 1).unwrap();
        assert_eq!(f.parse_number(&output).unwrap(), decimal("-1234.5"));
    }
}

#[test]
fn arabic_locales_accept_ascii_and_selected_digits_only() {
    let f = Formatter::new("ar_SA").unwrap();
    for input in ["1234", "١٢٣٤", "1٢3٤"] {
        assert_eq!(f.parse_number(input).unwrap(), decimal("1234"));
    }
    assert_eq!(f.parse_number("1٬٢٣4٫٥0").unwrap(), decimal("1234.50"));
    for input in ["1234.5", "۱۲۳۴", "1,234", "١٢٬٣٤"] {
        assert!(f.parse_number(input).is_err(), "{input}");
    }
}

#[test]
fn grouping_policies_preserve_locale_patterns_and_parsing() {
    use laravel::format::GroupingStrategy;
    let strategies = [
        GroupingStrategy::Auto,
        GroupingStrategy::Always,
        GroupingStrategy::Never,
        GroupingStrategy::Min2,
    ];
    assert_eq!(GroupingStrategy::default(), GroupingStrategy::Auto);
    for locale in ["it", "hu", "bg", "lv", "es", "pl"] {
        let original = Formatter::new(locale).unwrap();
        for strategy in strategies {
            let f = Formatter::new(locale).unwrap().with_grouping(strategy).unwrap();
            for value in ["1234.50", "12345", "-1234.50", "0"] {
                let value = decimal(value);
                let output = f.number(&value, 2).unwrap();
                assert_eq!(f.parse_number(&output).unwrap(), value, "{locale}: {strategy:?}");
                assert_eq!(f.parse_number("1234").unwrap(), original.parse_number("1234").unwrap());
                if strategy == GroupingStrategy::Auto {
                    assert_eq!(output, original.number(&value, 2).unwrap());
                    assert_eq!(
                        f.currency(&value, "EUR").unwrap(),
                        original.currency(&value, "EUR").unwrap()
                    );
                    assert_eq!(f.percent(&value, 2).unwrap(), original.percent(&value, 2).unwrap());
                }
            }
        }
    }
    for (strategy, expected) in [
        (GroupingStrategy::Auto, "1234,50"),
        (GroupingStrategy::Always, "1.234,50"),
        (GroupingStrategy::Never, "1234,50"),
        (GroupingStrategy::Min2, "1234,50"),
    ] {
        let f = Formatter::new("it").unwrap().with_grouping(strategy).unwrap();
        assert_eq!(f.number(&decimal("1234.5"), 2).unwrap(), expected);
        let grouped = strategy == GroupingStrategy::Always;
        assert_eq!(
            f.currency(&decimal("1234.5"), "EUR").unwrap(),
            format!("{expected}\u{a0}€")
        );
        assert_eq!(f.percent(&decimal("1234.5"), 2).unwrap(), format!("{expected}%"));
        assert_eq!(
            f.number(&decimal("12345"), 0).unwrap(),
            if strategy == GroupingStrategy::Never {
                "12345"
            } else {
                "12.345"
            }
        );
        assert_eq!(f.parse_number("1.234,50").unwrap(), decimal("1234.50"));
        assert!(f.parse_number("12.34,50").is_err());
        assert_eq!(grouped, f.number(&decimal("1234"), 0).unwrap().contains('.'));
    }
    for (locale, expected) in [
        ("en-IN", "12,34,567.50"),
        ("fr", "1\u{202f}234\u{202f}567,50"),
        ("ar_SA", "١٬٢٣٤٬٥٦٧٫٥٠"),
    ] {
        let f = Formatter::new(locale)
            .unwrap()
            .with_grouping(GroupingStrategy::Always)
            .unwrap();
        assert_eq!(f.number(&decimal("1234567.5"), 2).unwrap(), expected);
    }
    let f = Formatter::new("en")
        .unwrap()
        .with_grouping(GroupingStrategy::Never)
        .unwrap();
    for (code, expected) in [("JPY", "¥1234"), ("EUR", "€1234.50"), ("KWD", "KWD\u{a0}1234.500")] {
        assert_eq!(f.currency(&decimal("1234.5"), code).unwrap(), expected);
    }
}

#[test]
fn thai_locales_with_latin_digits_accept_native_and_mixed_input() {
    for locale in ["th", "th_TH", "th-TH", "th-u-nu-latn", "th-TH-u-ca-gregory"] {
        let formatter = Formatter::new(locale).unwrap();
        for (input, canonical) in [
            ("๑๒๓", "123"),
            ("๐๑๒๓๔๕๖๗๘๙", "123456789"),
            ("๑,๒๓๔.๕๐", "1234.50"),
            ("1,๒3๔.5๐", "1234.50"),
            ("-๑,๒๓๔.๕๐", "-1234.50"),
            ("−๑๒๓.๕๐", "-123.50"),
            ("๐.๐๐", "0"),
            ("๙,๐๐๗,๑๙๙,๒๕๔,๗๔๐,๙๙๓.๑๒", "9007199254740993.12"),
        ] {
            let parsed = formatter.parse_number(input).unwrap();
            assert_eq!(parsed.to_string(), canonical, "{locale}: {input}");
        }
        assert_eq!(formatter.number(&decimal("1234.50"), 2).unwrap(), "1,234.50");
        for input in ["๑๒,๓๔.๕๐", "๑.๒๓๔,๕๐", "๑,๒๓๔٫๕๐", "--๑", "๑-๒", "๑๒๓x", "١٢٣", "१२३"]
        {
            assert!(formatter.parse_number(input).is_err(), "{locale}: {input}");
        }
        assert!(formatter.parse_number(&"๑".repeat(1025)).is_err());
        assert!(
            formatter
                .parse_number(&format!("{}๑", "\u{200e}".repeat(3000)))
                .is_err()
        );
    }
}

#[test]
fn thai_digit_acceptance_respects_the_language_and_selected_numbering_system() {
    for locale in ["en", "en-TH", "de", "ar_SA", "th-u-nu-arab"] {
        let formatter = Formatter::new(locale).unwrap();
        assert!(formatter.parse_number("๑๒๓").is_err(), "{locale}");
        assert!(formatter.parse_number("๑,๒๓๔.๕๐").is_err(), "{locale}");
    }
    let arabic = Formatter::new("th-u-nu-arab").unwrap();
    let arabic_output = arabic.number(&decimal("1234.50"), 2).unwrap();
    assert!(arabic_output.contains('١'));
    assert_eq!(arabic.parse_number(&arabic_output).unwrap().to_string(), "1234.50");
    assert_eq!(arabic.parse_number("1234").unwrap().to_string(), "1234");
    let thai = Formatter::new("th-u-nu-thai").unwrap();
    assert_eq!(thai.parse_number("๑,๒๓๔.๕๐").unwrap().to_string(), "1234.50");
    assert_eq!(thai.parse_number("1,234.50").unwrap().to_string(), "1234.50");
    assert_eq!(thai.number(&decimal("1234.50"), 2).unwrap(), "๑,๒๓๔.๕๐");
}

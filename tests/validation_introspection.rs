use laravel::validation::{Rule, Rules, Schema, Validate};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct Address {
    #[validate(required, max_length(100))]
    city: String,
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct Order {
    #[validate(required, one_of("ship", "pickup"))]
    delivery: String,
    #[validate(required_if(delivery, "ship"), nested)]
    address: Option<Address>,
    #[validate(max_items(3), each(min_length(2)))]
    tags: Vec<String>,
    #[validate(between(1, 10))]
    quantity: u32,
}

fn described(rules: &[Rule]) -> Vec<(&'static str, Vec<Value>)> {
    rules.iter().map(|rule| (rule.name(), rule.parameters())).collect()
}

#[test]
fn a_derived_input_describes_its_fields_rules_and_nested_shapes() {
    let rules = Order::declared_rules();
    let fields: Vec<_> = rules.fields().collect();
    let names: Vec<_> = fields.iter().map(|field| field.name()).collect();
    assert_eq!(names, ["delivery", "address", "tags", "quantity"]);

    let [delivery, address, tags, quantity] = fields.as_slice() else {
        unreachable!();
    };

    assert_eq!(
        described(delivery.rules()),
        [
            ("required", vec![]),
            ("string", vec![]),
            ("one_of", vec![json!(["ship", "pickup"])])
        ]
    );
    assert!(!delivery.is_nullable());
    assert!(delivery.schema().is_none());

    assert_eq!(
        described(address.rules())[0],
        ("required_if", vec![json!("delivery"), json!("ship")])
    );
    assert!(address.is_nullable());
    let Some(Schema::Object(address_rules)) = address.schema() else {
        panic!("an `Option<Address>` is an object on a nullable field");
    };
    let city = address_rules.fields().next().unwrap();
    assert_eq!(city.name(), "city");
    assert_eq!(
        described(city.rules()),
        [
            ("required", vec![]),
            ("string", vec![]),
            ("max_length", vec![json!(100)])
        ]
    );

    assert!(described(tags.rules()).contains(&("max_items", vec![json!(3)])));
    let Some(Schema::List(item)) = tags.schema() else {
        panic!("a `Vec<String>` with `each` rules is a list");
    };
    let Schema::Values(item_rules) = *item else {
        panic!("a list of strings has value rules");
    };
    assert!(described(&item_rules).contains(&("min_length", vec![json!(2)])));

    assert!(described(quantity.rules()).contains(&("between", vec![json!(1), json!(10)])));
}

#[test]
fn rules_built_by_hand_describe_their_settings() {
    let rules = Rules::new()
        .field("email", [Rule::required(), Rule::email()])
        .alias("email", "mail")
        .nullable("nickname")
        .sometimes("bio")
        .field("bio", [Rule::max_length(500)]);

    let fields: Vec<_> = rules.fields().collect();
    let [email, nickname, bio] = fields.as_slice() else {
        unreachable!();
    };

    assert_eq!(email.aliases(), ["mail"]);
    assert_eq!(described(email.rules()), [("required", vec![]), ("email", vec![])]);
    assert!(!email.is_nullable() && !email.is_sometimes());
    assert!(nickname.is_nullable() && nickname.rules().is_empty());
    assert!(bio.is_sometimes());
}

struct Odd;

impl laravel::validation::ValidationRule for Odd {
    async fn validate(&self, _: &laravel::validation::Field<'_>) -> Result<(), laravel::validation::RuleError> {
        Ok(())
    }
}

struct Slug;

impl laravel::validation::ValidationRule for Slug {
    async fn validate(&self, _: &laravel::validation::Field<'_>) -> Result<(), laravel::validation::RuleError> {
        Ok(())
    }

    fn name(&self) -> &'static str {
        "slug"
    }
}

#[test]
fn custom_rules_name_themselves() {
    assert_eq!(Rule::custom(Slug).name(), "slug");
    assert_eq!(Rule::custom(Odd).name(), "custom");
}

#[cfg(feature = "database")]
#[test]
fn database_rules_name_their_check() {
    use laravel::validation::DatabaseRules;

    assert_eq!(Rule::from(Rule::unique_in::<String>("posts", "slug")).name(), "unique");
    assert_eq!(Rule::from(Rule::exists_in::<i64>("categories", "id")).name(), "exists");
}

#[test]
fn fields_have_their_labels() {
    let rules = Rules::new()
        .field("email", [Rule::required()])
        .label("email", "email address")
        .field("name", [Rule::required()]);

    let labels: Vec<_> = rules.fields().map(|field| field.label()).collect();
    assert_eq!(labels, [Some("email address"), None]);
}

/// Packages match on rule names, so each one must stay the name of its constructor.
#[test]
fn every_rule_is_named_after_its_constructor() {
    macro_rules! named {
        ($($constructor:ident($($argument:expr),*)),* $(,)?) => {
            $(assert_eq!(Rule::$constructor($($argument),*).name(), stringify!($constructor));)*
        };
    }

    named!(
        bail(),
        string(),
        min_length(1),
        max_length(1),
        one_of(["a"]),
        not_one_of(["a"]),
        confirmed(),
        same("a"),
        different("a"),
        alpha(),
        alpha_num(),
        alpha_dash(),
        ascii(),
        lowercase(),
        uppercase(),
        starts_with(["a"]),
        ends_with(["a"]),
        doesnt_start_with(["a"]),
        doesnt_end_with(["a"]),
        digits(1),
        digits_between(1, 2),
        min_digits(1),
        max_digits(1),
        min_value(1),
        max_value(1),
        between(1, 2),
        gt("a"),
        gte("a"),
        lt("a"),
        lte("a"),
        decimal(1),
        decimal_between(1, 2),
        multiple_of(2),
        date(),
        datetime(),
        timezone(),
        after("a"),
        after_or_equal("a"),
        after_today(),
        today_or_after(),
        before_today(),
        today_or_before(),
        before("a"),
        before_or_equal("a"),
        date_equals("a"),
        email(),
        url(["https"]),
        uuid(None),
        ulid(),
        ip(),
        ipv4(),
        ipv6(),
        mac_address(),
        hex_color(),
        json(),
        base64(),
        required(),
        filled(),
        present(),
        missing(),
        prohibited(),
        accepted(),
        declined(),
        current_password(),
        password(),
        file(),
        image(),
        mimes(["png"]),
        extensions(["png"]),
        min_kilobytes(1),
        max_kilobytes(1),
        required_if("a", "b"),
        required_unless("a", "b"),
        required_with(["a"]),
        required_with_all(["a"]),
        required_without(["a"]),
        required_without_all(["a"]),
        required_if_accepted("a"),
        required_if_declined("a"),
        prohibited_if("a", "b"),
        prohibited_unless("a", "b"),
        prohibited_if_accepted("a"),
        prohibited_if_declined("a"),
        prohibits(["a"]),
        accepted_if("a", "b"),
        declined_if("a", "b"),
        present_if("a", "b"),
        present_unless("a", "b"),
        present_with(["a"]),
        present_with_all(["a"]),
        missing_if("a", "b"),
        missing_unless("a", "b"),
        missing_with(["a"]),
        missing_with_all(["a"]),
        min_items(1),
        max_items(1),
        distinct(),
        contains(["a"]),
        doesnt_contain(["a"]),
        list(),
        allowed_keys(["a"]),
        required_keys(["a"]),
        custom(Odd),
    );
    assert_eq!(Rule::date_format(["%Y-%m-%d"]).unwrap().name(), "date_format");
    assert_eq!(Rule::regex("a").unwrap().name(), "regex");
    assert_eq!(Rule::not_regex("a").unwrap().name(), "not_regex");
}

#[test]
fn rules_name_their_constructors_and_arguments() {
    let cases = [
        (Rule::uuid(None), "uuid", vec![Value::Null]),
        (Rule::uuid(4), "uuid", vec![json!(4)]),
        (Rule::regex(r"\A[a-z]+\z").unwrap(), "regex", vec![json!(r"\A[a-z]+\z")]),
        (Rule::url(["https"]), "url", vec![json!(["https"])]),
        (Rule::max_value(u128::MAX), "max_value", vec![json!(u128::MAX)]),
        (Rule::max_value(f64::NAN), "max_value", vec![json!("NaN")]),
        (Rule::min_value(0.5), "min_value", vec![json!(0.5)]),
        (Rule::decimal_between(1, 2), "decimal_between", vec![json!(1), json!(2)]),
        (Rule::contains(["a", "b"]), "contains", vec![json!(["a", "b"])]),
        (Rule::password(), "password", vec![]),
        (Rule::date(), "date", vec![]),
    ];

    for (rule, name, parameters) in cases {
        assert_eq!((rule.name(), rule.parameters()), (name, parameters));
    }
}

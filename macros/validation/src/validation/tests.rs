use super::builtins::BUILTINS;
use super::entries::{DECODING_MESSAGES, FIELD_SETTINGS};
use super::settings::STRUCT_SETTINGS;
use super::*;

#[test]
fn custom_rules_are_paths_and_expressions_including_names_starting_with_builtins() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(ascii::Identifier, Slug, slug(50), rules::slug, Slug::new().max_length(5), unique_slug("users"))]
            name: String,
        }
    ))
    .unwrap()
    .to_string();
    for expected in [
        "Rule :: custom (ascii :: Identifier)",
        "Rule :: custom (Slug)",
        "Rule :: custom (slug (50))",
        "Rule :: custom (rules :: slug)",
        "Rule :: custom (Slug :: new () . max_length (5))",
        "Rule :: custom (unique_slug (\"users\"))",
    ] {
        assert!(result.contains(expected), "{expected}");
    }
}

#[test]
fn named_custom_rules_bind_messages_in_either_order_and_across_attributes() {
    for attributes in [
        quote!(#[validate(required, phone = PhoneNumberRule, messages(phone = "Invalid phone."))]),
        quote!(#[validate(required, messages(phone = "Invalid phone."), phone = PhoneNumberRule)]),
        quote!(#[validate(required, messages(phone = "Invalid phone."))] #[validate(phone = PhoneNumberRule)]),
        quote!(#[validate(required, phone = PhoneNumberRule)] #[validate(messages(phone = "Invalid phone."))]),
    ] {
        let result = expand(syn::parse2(quote!(struct Input { #attributes value: String })).unwrap())
            .unwrap()
            .to_string();
        assert!(
            result.contains("Rule :: custom_named (\"phone\" , PhoneNumberRule)"),
            "{result}"
        );
        assert!(
            result.contains(". message (\"value\" , \"phone\" , \"Invalid phone.\")"),
            "{result}"
        );
    }
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(phone = rules::phone().region("US"), max_lenght = CustomRule, min = CustomRule)]
            value: String,
        }
    ))
    .unwrap()
    .to_string();
    assert!(result.contains("Rule :: custom_named (\"phone\" , rules :: phone () . region (\"US\"))"));
    assert!(result.contains("Rule :: custom_named (\"max_lenght\" , CustomRule)"));
    assert!(result.contains("Rule :: custom_named (\"min\" , CustomRule)"));
}

#[test]
fn named_custom_rules_and_messages_have_independent_field_and_item_scopes() {
    for entries in [
        quote!(phone = ItemPhone, messages(phone = "Invalid item.")),
        quote!(messages(phone = "Invalid item."), phone = ItemPhone),
    ] {
        let result = expand(
            syn::parse2(quote!(
                struct Input {
                    #[validate(messages(phone = "Invalid list."), phone = ListPhone, each(#entries))]
                    values: Vec<String>,
                }
            ))
            .unwrap(),
        )
        .unwrap()
        .to_string();
        assert!(result.contains("Rule :: custom_named (\"phone\" , ListPhone)"));
        assert!(result.contains("Rule :: custom_named (\"phone\" , ItemPhone)"));
        assert!(result.contains(". message (\"values\" , \"phone\" , \"Invalid list.\")"));
        assert!(result.contains(". item_message (\"values\" , \"phone\" , \"Invalid item.\")"));
    }
    for (attributes, expected) in [
        (
            quote!(#[validate(phone = Phone, each(messages(phone = "Invalid.")))]),
            "unknown validation message `phone`",
        ),
        (
            quote!(#[validate(messages(phone = "Invalid."), each(phone = Phone))]),
            "unknown validation message `phone`",
        ),
        (
            quote!(#[validate(phone = Phone, phone = OtherPhone)]),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(phone = Phone)] #[validate(phone = OtherPhone)]),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(each(phone = Phone, phone = OtherPhone))]),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(messages(phoen = "Invalid."))] #[validate(phone = Phone)]),
            "unknown validation message `phoen`; did you mean `phone`?",
        ),
        (
            quote!(#[validate(each(messages(phoen = "Invalid."), phone = Phone))]),
            "unknown validation message `phoen`; did you mean `phone`?",
        ),
        (
            quote!(#[validate(phone = Phone, messages(phone = "a", phone = "b"))]),
            "duplicate validation message",
        ),
    ] {
        let error = expand(syn::parse2(quote!(struct Input { #attributes values: Vec<String> })).unwrap())
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some(expected), "{attributes}");
    }
}

#[test]
fn named_custom_rules_cannot_use_reserved_names() {
    for name in BUILTINS
        .iter()
        .map(|rule| rule.name)
        .chain(DECODING_MESSAGES)
        .chain(FIELD_SETTINGS)
        .chain(STRUCT_SETTINGS)
    {
        for spelling in [name.to_owned(), format!("r#{name}")] {
            let ident: syn::Ident = syn::parse_str(&spelling).unwrap();
            let result = expand(syn::parse_quote!(
                struct Input {
                    #[validate(#ident = CustomRule)]
                    value: String,
                }
            ));
            assert!(result.is_err(), "{spelling}");
        }
    }
}

#[test]
fn database_rules_bind_the_field_type_and_default_to_the_rust_field_name() {
    let result = expand(syn::parse_quote!(
        #[serde(rename_all = "camelCase")]
        struct Input {
            #[validate(unique("users", ignore = user))]
            email_address: Option<String>,
            #[validate(unique("teams", "name", ignore = route::<Team>("team")))]
            name: String,
            #[validate(unique("users", "handle", ignore = user("uuid")))]
            handle: String,
            #[validate(each(exists("app.tags", "id")))]
            tag_ids: Vec<Option<i64>>,
            #[validate(exists("teams", "id", filter = col("archived_at").is_null()))]
            team_id: i64,
            #[validate(unique("members", "email", filter = col("active"), ignore = user))]
            member_email: String,
        }
    ))
    .unwrap()
    .to_string();
    for expected in [
        "DatabaseRules > :: unique_in :: < String > (\"users\" , \"email_address\") . ignore_user ()",
        "DatabaseRules > :: unique_in :: < String > (\"teams\" , \"name\") . ignore_route :: < Team > (\"team\")",
        "DatabaseRules > :: exists_in :: < i64 > (\"app.tags\" , \"id\")",
        "DatabaseRules > :: unique_in :: < String > (\"users\" , \"handle\") . ignore_user () . ignore_column (\"uuid\")",
        "DatabaseRules > :: exists_in :: < i64 > (\"teams\" , \"id\") . filter (col (\"archived_at\") . is_null ())",
        "DatabaseRules > :: unique_in :: < String > (\"members\" , \"email\") . ignore_user () . filter (col (\"active\"))",
    ] {
        assert!(result.contains(expected), "{expected} in {result}");
    }
}

#[test]
fn database_rules_take_a_typed_column() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(unique(Team::name, ignore = route("team")))]
            name: String,
            #[validate(each(exists(Label::id, filter = Label::project_id.eq(route::<Project>("project")))))]
            label_ids: Vec<i64>,
        }
    ))
    .unwrap()
    .to_string();
    for expected in [
        "validation :: __unique_field :: < String , _ , _ > (Team :: name) . __ignore_route_of (Team :: name , \"team\")",
        "validation :: __exists_field :: < i64 , _ , _ > (Label :: id)",
        "Label :: project_id . eq (__laravel_route_0)",
    ] {
        assert!(result.contains(expected), "{expected}\n{result}");
    }

    let error = expand(syn::parse_quote!(
        struct Input {
            #[validate(unique(Team::name, "name"))]
            name: String,
        }
    ))
    .err()
    .map(|error| error.to_string());
    assert!(error.is_some_and(|error| error.starts_with("expected `unique(Model::column)`")));
}

#[test]
fn a_database_filter_reads_the_keys_of_route_models() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(each(exists("labels", "id", filter = col("project_id").eq(route::<Project>("project")))))]
            label_ids: Vec<i64>,
        }
    ))
    .unwrap()
    .to_string();
    assert!(
        result.contains("route_key :: < Project > (__laravel_request , \"project\") . await ?"),
        "{result}"
    );
    assert!(
        result.contains("col (\"project_id\") . eq (__laravel_route_0)"),
        "{result}"
    );

    for filter in [
        quote!(col("project_id").eq(route("project"))),
        quote!(col("project_id").eq(route::<Project>(parameter))),
    ] {
        let error = expand(syn::parse_quote!(
            struct Input {
                #[validate(exists("labels", "id", filter = #filter))]
                label_id: i64,
            }
        ))
        .err()
        .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some(
                "name the model that the route parameter binds, as in `route::<Project>(\"project\")`, which is the \
                 model's key"
            ),
            "{filter}"
        );
    }
}

#[test]
fn database_rules_need_a_column_name_the_database_accepts() {
    let error = expand(syn::parse_quote!(
        struct Input {
            #[validate(unique("cafes"))]
            café: String,
        }
    ))
    .err()
    .map(|error| error.to_string());

    assert_eq!(
        error.as_deref(),
        Some("`café` isn't a column name; name the column, as in `unique(\"table\", \"column\")`")
    );
    assert!(
        expand(syn::parse_quote!(
            struct Input {
                #[validate(unique("cafes", "name"))]
                café: String,
            }
        ))
        .is_ok(),
        "an explicit column doesn't need the field's name"
    );
}

#[test]
fn database_rules_on_a_list_point_to_each() {
    for (attribute, ty, expected) in [
        (
            quote!(#[validate(exists("tags", "id"))]),
            quote!(Vec<i64>),
            "`exists` checks one value; check each item of a list with `each(exists(..))`",
        ),
        (
            quote!(#[validate(required, unique("tags", "name"))]),
            quote!(Option<Vec<String>>),
            "`unique` checks one value; check each item of a list with `each(unique(..))`",
        ),
    ] {
        let error = expand(syn::parse2(quote!(struct Input { #attribute value: #ty })).unwrap())
            .err()
            .map(|error| error.to_string());

        assert_eq!(error.as_deref(), Some(expected));
    }
}

#[test]
fn serialize_only_renames_keep_the_deserialize_name() {
    let result = expand(syn::parse_quote!(
        #[serde(rename_all(deserialize = "camelCase"))]
        #[serde(rename_all(serialize = "SCREAMING_SNAKE_CASE"))]
        struct Input {
            #[serde(rename(deserialize = "mail"))]
            #[serde(rename(serialize = "email_address"))]
            #[validate(required)]
            email: String,
            #[validate(required)]
            first_name: String,
        }
    ))
    .unwrap()
    .to_string();

    assert!(result.contains(". field (\"mail\""), "{result}");
    assert!(result.contains(". field (\"firstName\""), "{result}");
}

#[test]
fn misuse_names_the_expected_syntax_or_the_intended_rule() {
    for (attribute, expected) in [
        (
            quote!(#[validate(requird)]),
            "validation rule `requird` doesn't exist; did you mean `required`?",
        ),
        (
            quote!(#[validate(emial)]),
            "validation rule `emial` doesn't exist; did you mean `email`?",
        ),
        (
            quote!(#[validate(max_lenght)]),
            "validation rule `max_lenght` doesn't exist; did you mean `max_length`?",
        ),
        (
            quote!(#[validate(min)]),
            "validation rule `min` doesn't exist; use `min_length`, `min_items` or `min_value`",
        ),
        (
            quote!(#[validate(length = 40)]),
            "validation rule `length` doesn't exist",
        ),
        (
            quote!(#[validate(max_lenght = 40)]),
            "validation rule `max_lenght` doesn't exist; did you mean `max_length`?",
        ),
        (
            quote!(#[validate(size = "large")]),
            "validation rule `size` doesn't exist",
        ),
        (
            quote!(#[validate(in("a"))]),
            "validation rule `in` doesn't exist; use `one_of`",
        ),
        (
            quote!(#[validate(nullable)]),
            "validation rule `nullable` doesn't exist; declare the field as `Option<T>`",
        ),
        (
            quote!(#[validate(sometimes)]),
            "validation rule `sometimes` doesn't exist; declare the field as `Sometimes<T>`",
        ),
        (
            quote!(#[validate(unique)]),
            "expected `unique(Model::column)`, `unique(\"table\")`, or `unique(\"table\", \"column\")`, and optionally `ignore = user`, `ignore = user(\"column\")`, `ignore = route::<Model>(\"parameter\")`, or `filter = col(\"active\").eq(true)`",
        ),
        (
            quote!(#[validate(exists("users", ignore = user))]),
            "expected `exists(Model::column)`, `exists(\"table\")`, or `exists(\"table\", \"column\")`, and optionally `filter = col(\"active\").eq(true)`",
        ),
        (
            quote!(#[validate(exists("users", filter = col("a"), filter = col("b")))]),
            "expected `exists(Model::column)`, `exists(\"table\")`, or `exists(\"table\", \"column\")`, and optionally `filter = col(\"active\").eq(true)`",
        ),
        (
            quote!(#[validate(unique("users; DROP TABLE users"))]),
            "expected a table or column name, optionally qualified, such as `users` or `app.users`",
        ),
        (
            quote!(#[validate(unique("users", ignore = request))]),
            "expected `user` or `route::<Model>(\"parameter\")`",
        ),
        (
            quote!(#[validate(unique("teams", ignore = route("team")))]),
            "name the model that the route parameter binds, as in `route::<Team>(\"team\")`",
        ),
        (
            quote!(#[validate(unique("users", ignore = user("")))]),
            "expected a table or column name, optionally qualified, such as `users` or `app.users`",
        ),
        (
            quote!(#[validate(unique("users", 5))]),
            "expected `unique(Model::column)`, `unique(\"table\")`, or `unique(\"table\", \"column\")`, and optionally `ignore = user`, `ignore = user(\"column\")`, `ignore = route::<Model>(\"parameter\")`, or `filter = col(\"active\").eq(true)`",
        ),
        (quote!(#[validate(foo)]), "validation rule `foo` doesn't exist"),
        (
            quote!(#[validate(Slug::RULE = 3)]),
            "custom rules must be Rust expressions, such as `Slug::new()`",
        ),
        (quote!(#[validate(max_length)]), "expected `max_length = 10`"),
        (quote!(#[validate(max_length = "10")]), "expected `max_length = 10`"),
        (quote!(#[validate(max_length(10))]), "expected `max_length = 10`"),
        (
            quote!(#[validate(required_if("delivery"))]),
            "expected `required_if(\"other_field\", value)`",
        ),
        (
            quote!(#[validate(required_if(delivery, "ship"))]),
            "expected `required_if(\"other_field\", value)`",
        ),
        (quote!(#[validate(same("a", "b"))]), "expected `same(\"other_field\")`"),
        (quote!(#[validate(one_of = "a")]), "expected `one_of(\"value\", ...)`"),
        (quote!(#[validate(between(1))]), "expected `between(1, 10)`"),
        (
            quote!(#[validate(digits_between(2))]),
            "expected `digits_between(2, 4)`",
        ),
        (
            quote!(#[validate(decimal(1, 2, 3))]),
            "expected `decimal(2)` or `decimal(2, 4)`",
        ),
        (quote!(#[validate(email("dns"))]), "`email` takes no arguments"),
        (quote!(#[validate(uuid(7))]), "expected `uuid` or `uuid = 7`"),
        (
            quote!(#[validate(url = "https")]),
            "expected `url` or `url(\"https\", ...)`",
        ),
        (quote!(#[validate(regex)]), "expected `regex = r\"...\"`"),
        (quote!(#[validate(nested(Address))]), "`nested` takes no arguments"),
        (quote!(#[validate(each = "a")]), "expected `each` or `each(rule, ...)`"),
        (quote!(#[validate(label("x"))]), "expected `label = \"...\"`"),
        (quote!(#[validate(label = 3)]), "expected `label = \"...\"`"),
        (
            quote!(#[validate(messages)]),
            "expected `messages(rule = \"...\", ...)`",
        ),
        (quote!(#[validate(messages(required))]), "expected `required = \"...\"`"),
        (
            quote!(#[validate(messages(requird = "a"))]),
            "unknown validation message `requird`; did you mean `required`?",
        ),
        (
            quote!(#[validate(messages(bail = "a"))]),
            "unknown validation message `bail`",
        ),
        (
            quote!(#[validate(form = "login")]),
            "`form` configures the struct, so it belongs in `#[validate(..)]` above the struct",
        ),
        (
            quote!(#[validate(required, anyone)]),
            "`anyone` configures the struct, so it belongs in `#[validate(..)]` above the struct",
        ),
        (
            quote!(#[validate(authorize(PostPolicy::update))]),
            "`authorize` configures the struct, so it belongs in `#[validate(..)]` above the struct",
        ),
    ] {
        let error = expand(syn::parse2(quote!(struct Input { #attribute value: String })).unwrap()).err();
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(expected),
            "{attribute}"
        );
    }
}

#[test]
fn struct_level_misuse_names_the_struct_settings() {
    for (attribute, expected) in [
        (
            quote!(#[validate(anyon)]),
            "unknown struct setting `anyon`; did you mean `anyone`?",
        ),
        (
            quote!(#[validate(forms = "login")]),
            "unknown struct setting `forms`; did you mean `form`?",
        ),
        (
            quote!(#[validate(authorise(PostPolicy::update))]),
            "unknown struct setting `authorise`; did you mean `authorize`?",
        ),
        (
            quote!(#[validate(trusted)]),
            "unknown struct setting `trusted`; the struct takes `form = \"...\"`, `anyone`, `authenticated`, `authorize(...)`, or `lenient`",
        ),
        (quote!(#[validate(lenient, lenient)]), "the input is already lenient"),
        (quote!(#[validate(required)]), "validation rules belong on input fields"),
        (quote!(#[validate(nested)]), "validation rules belong on input fields"),
        (quote!(#[validate(Slug)]), "validation rules belong on input fields"),
    ] {
        let error = expand(syn::parse2(quote!(#attribute struct Input { value: String })).unwrap()).err();
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(expected),
            "{attribute}"
        );
    }
}

#[test]
fn a_lenient_input_needs_every_field_to_be_able_to_be_left_out() {
    let expanded = expand(
        syn::parse2(quote!(
            #[validate(anyone, lenient)]
            struct Filters {
                status: Option<Status>,
                assignee: Sometimes<Option<i64>>,
                #[serde(default)]
                labels: Vec<i64>,
                #[serde(skip)]
                page_size: u32,
            }
        ))
        .unwrap(),
    )
    .unwrap()
    .to_string();
    assert!(expanded.contains("fn lenient () -> bool { true }"), "{expanded}");

    let defaulted = quote!(
        #[validate(lenient)]
        #[serde(default)]
        struct Filters {
            labels: Vec<i64>,
        }
    );
    assert!(expand(syn::parse2(defaulted).unwrap()).is_ok());

    let error = expand(
        syn::parse2(quote!(
            #[validate(lenient)]
            struct Filters {
                labels: Vec<i64>,
            }
        ))
        .unwrap(),
    )
    .err()
    .map(|error| error.to_string());
    assert_eq!(
        error.as_deref(),
        Some(
            "a lenient input leaves out a field that fails, so `labels` must be an `Option` or a `Sometimes`, or \
             have `#[serde(default)]`"
        )
    );
}

#[test]
fn date_formats_are_checked_at_compile_time_and_date_references_reject_wildcards() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(timezone)]
            zone: String,
            starts_at: String,
            #[validate(date_equals("starts_at"))]
            ends_at: String,
            #[validate(
                date_format("%d/%m/%Y", "%Y-%m-%dT%H:%M", "%H:%M",),
                messages(date_format = "Use :format.")
            )]
            text: String,
            #[validate(each(timezone, date_equals("ends_at"), date_format("%F")))]
            values: Vec<String>,
        }
    ))
    .unwrap()
    .to_string();
    assert!(result.contains("Rule :: timezone ()"));
    assert!(result.contains("Rule :: date_equals"));
    assert!(result.contains("Rule :: date_format"));
    for attribute in [
        quote!(#[validate(date_format())]),
        quote!(#[validate(date_format("%"))]),
        quote!(#[validate(date_format("%K"))]),
        quote!(#[validate(date_format("%Y-%m"))]),
        quote!(#[validate(date_format("%m %H"))]),
        quote!(#[validate(date_format("%M"))]),
        quote!(#[validate(date_format("literal"))]),
        quote!(#[validate(date_format("%Z"))]),
        quote!(#[validate(date_format = "%F")]),
        quote!(#[validate(date_equals("items.*.date"))]),
        quote!(#[validate(date_equals(""))]),
        quote!(#[validate(timezone("US"))]),
    ] {
        assert!(expand(syn::parse2(quote!(struct Input { #attribute value: String })).unwrap()).is_err());
    }
}

#[test]
fn collection_shape_rules_use_literal_keys_and_validate_declarations() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(list, each(required))]
            tags: Vec<String>,
            #[validate(
                allowed_keys("theme", "a.b", "*", "", "x,y"),
                required_keys("theme"),
                messages(allowed_keys = "Unexpected :unexpected.", required_keys = "Missing keys.")
            )]
            preferences: std::collections::BTreeMap<String, String>,
            #[validate(each(list, required_keys("0")))]
            groups: Vec<Vec<String>>,
            #[validate(list::Custom)]
            name: String,
        }
    ))
    .unwrap()
    .to_string();
    for expected in [
        "Rule :: list ()",
        "Rule :: allowed_keys",
        "Rule :: required_keys",
        "list :: Custom",
    ] {
        assert!(result.contains(expected));
    }
    for attribute in [
        quote!(#[validate(list())]),
        quote!(#[validate(list = true)]),
        quote!(#[validate(allowed_keys())]),
        quote!(#[validate(required_keys())]),
        quote!(#[validate(allowed_keys(0))]),
        quote!(#[validate(required_keys = "theme")]),
        quote!(#[validate(each(required_keys()))]),
        quote!(#[validate(list, list)]),
    ] {
        assert!(expand(syn::parse2(quote!(struct Input { #attribute value: Vec<String> })).unwrap()).is_err());
    }
}

#[test]
fn collection_membership_accepts_typed_values_and_rejects_empty_declarations() {
    let result = expand(syn::parse_quote!(
        struct Input {
            #[validate(contains("editor", "reviewer"), doesnt_contain("admin"))]
            roles: Vec<String>,
            #[validate(contains(1, -2, 1.0, true, serde_json::Value::Null,))]
            values: Vec<serde_json::Value>,
            #[validate(each(contains("a"), messages(contains = "Missing a.")))]
            groups: Vec<serde_json::Value>,
            #[validate(contains::Custom)]
            name: String,
        }
    ))
    .unwrap()
    .to_string();
    assert!(result.contains("Rule :: contains"));
    assert!(result.contains("Rule :: doesnt_contain"));
    assert!(result.contains("Rule :: custom (contains :: Custom)"));
    for attribute in [
        quote!(#[validate(contains())]),
        quote!(#[validate(doesnt_contain())]),
        quote!(#[validate(contains)]),
        quote!(#[validate(doesnt_contain = "admin")]),
        quote!(#[validate(each(contains()))]),
        quote!(#[validate(contains("a"), contains("b"))]),
    ] {
        assert!(expand(syn::parse2(quote!(struct Input { #attribute value: Vec<String> })).unwrap()).is_err());
    }
}

#[test]
fn patterns_are_checked_at_compile_time_and_cached_in_generated_rules() {
    let result = expand(
        syn::parse2(quote!(
            struct Input {
                #[validate(uuid = 7)]
                id: uuid::Uuid,
                #[validate(regex = r"\A[A-Z]+\z", not_regex = "ADMIN", messages(regex = "Bad code."))]
                code: String,
                #[validate(each(uuid = 0, regex = "a|b", messages(not_regex = "Bad entry.")))]
                ids: Vec<String>,
            }
        ))
        .unwrap(),
    )
    .unwrap()
    .to_string();
    assert!(result.contains("Rule :: uuid (7u8)"));
    assert!(result.contains("Rule :: uuid (0u8)"));
    assert_eq!(result.matches("static RULE").count(), 3);
    assert!(result.contains("LazyLock"));
    assert!(result.contains("RULE . clone ()"));
    for attribute in [
        quote!(#[validate(uuid = 9)]),
        quote!(#[validate(uuid = -1)]),
        quote!(#[validate(uuid = "7")]),
        quote!(#[validate(regex)]),
        quote!(#[validate(regex = "[")]),
        quote!(#[validate(not_regex = "(?=admin)")]),
        quote!(#[validate(regex = r"(a)\1")]),
        quote!(#[validate(regex = PATTERN)]),
        quote!(#[validate(each(regex = "["))]),
    ] {
        assert!(expand(syn::parse2(quote!(struct Input { #attribute value: String })).unwrap()).is_err());
    }
}

#[test]
fn rejects_rules_it_cannot_apply_reliably() {
    for (field, expected) in [
        (
            quote!(#[validate(accepted, accepted)] value: bool),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(present_with())] value: Option<String>),
            "expected `present_with(\"other_field\", ...)`",
        ),
        (
            quote!(#[validate(missing_if("items.*.name", "x"))] value: Option<String>),
            "use a concrete input path relative to the current object",
        ),
        (
            quote!(#[validate(same("other", "another"))] value: Option<String>),
            "expected `same(\"other_field\")`",
        ),
        (quote!(#[validate(gt(1))] value: u32), "expected `gt(\"other_field\")`"),
        (
            quote!(#[validate(date("Y-m-d"))] value: String),
            "`date` takes no arguments",
        ),
        (
            quote!(#[validate(datetime("rfc3339"))] value: String),
            "`datetime` takes no arguments",
        ),
        (
            quote!(#[validate(decimal())] value: String),
            "expected `decimal(2)` or `decimal(2, 4)`",
        ),
        (
            quote!(#[validate(decimal(4, 2))] value: String),
            "expected inclusive decimal bounds with min <= max",
        ),
        (
            quote!(#[validate(decimal(1, 2, 3))] value: String),
            "expected `decimal(2)` or `decimal(2, 4)`",
        ),
        (
            quote!(#[validate(decimal(-1))] value: String),
            "expected `decimal(2)` or `decimal(2, 4)`",
        ),
        (
            quote!(#[validate(multiple_of = "0.01")] value: String),
            "expected a finite numeric literal",
        ),
        (
            quote!(#[validate(after(""))] value: String),
            "use a concrete input path relative to the current object",
        ),
        (
            quote!(#[validate(after_or_equal("entries.*.starts_on"))] value: String),
            "use a concrete input path relative to the current object",
        ),
        (
            quote!(#[validate(before(2024))] value: String),
            "expected `before(\"other_field\")`",
        ),
        (
            quote!(#[validate(before_or_equal("first", "second"))] value: String),
            "expected `before_or_equal(\"other_field\")`",
        ),
        (
            quote!(#[validate(gte("items.*.minimum"))] value: u32),
            "use a concrete input path relative to the current object",
        ),
        (quote!(#[validate(lt())] value: u32), "expected `lt(\"other_field\")`"),
        (
            quote!(#[validate(lte("first", "second"))] value: u32),
            "expected `lte(\"other_field\")`",
        ),
        (
            quote!(#[validate(min_value = "1")] value: u32),
            "expected a finite numeric literal",
        ),
        (
            quote!(#[validate(max_value = true)] value: u32),
            "expected a finite numeric literal",
        ),
        (
            quote!(#[validate(min_value = 1e400)] value: f64),
            "expected a finite numeric literal",
        ),
        (quote!(#[validate(between(1))] value: u32), "expected `between(1, 10)`"),
        (
            quote!(#[validate(between(1, 2, 3))] value: u32),
            "expected `between(1, 10)`",
        ),
        (
            quote!(#[validate(between("1", 2))] value: u32),
            "expected a finite numeric literal",
        ),
        (
            quote!(#[validate(url())] value: String),
            "expected `url` or `url(\"https\", ...)`",
        ),
        (
            quote!(#[validate(url(""))] value: String),
            "expected a scheme such as `https`, without `://`",
        ),
        (
            quote!(#[validate(url("https://"))] value: String),
            "expected a scheme such as `https`, without `://`",
        ),
        (
            quote!(#[validate(url("1http"))] value: String),
            "expected a scheme such as `https`, without `://`",
        ),
        (
            quote!(#[validate(url("http", "http scheme"))] value: String),
            "expected a scheme such as `https`, without `://`",
        ),
        (
            quote!(#[validate(email("dns"))] value: String),
            "`email` takes no arguments",
        ),
        (
            quote!(#[validate(one_of())] value: String),
            "expected `one_of(\"value\", ...)`",
        ),
        (
            quote!(#[validate(digits_between(4, 2))] value: String),
            "expected inclusive digit bounds with min <= max",
        ),
        (
            quote!(#[validate(min_length = -1)] value: String),
            "expected `min_length = 10`",
        ),
        (
            quote!(#[validate(present_if("other", "a", "b"))] value: Option<String>),
            "expected `present_if(\"other_field\", value)`",
        ),
        (
            quote!(#[validate(messages(one_of = "a", one_of = "b"))] value: String),
            "duplicate validation message",
        ),
        (
            quote!(#[validate(bail, bail)] name: String),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(each(bail, bail))] names: Vec<String>),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(messages(bail = "No."))] name: String),
            "unknown validation message `bail`",
        ),
        (
            quote!(#[validate(label = "a", label = "b")] name: String),
            "duplicate validation label",
        ),
        (
            quote!(#[validate(messages(required = "a", required = "b"))] name: String),
            "duplicate validation message",
        ),
        (
            quote!(#[validate(messages(unknown = "a"))] name: String),
            "unknown validation message `unknown`",
        ),
        (
            quote!(#[validate(messages(required = 3))] name: String),
            "expected `required = \"...\"`",
        ),
        (
            quote!(#[validate(label = "a")] #[validate(label = "b")] name: String),
            "duplicate validation label",
        ),
        (
            quote!(#[validate(messages(required = "a"))] #[validate(messages(required = "b"))] name: String),
            "duplicate validation message",
        ),
        (
            quote!(#[validate(each(messages(typo = "a")))] tags: Vec<String>),
            "unknown validation message `typo`",
        ),
        (
            quote!(#[validate(each(label = "a", label = "b"))] tags: Vec<String>),
            "duplicate validation label",
        ),
        (
            quote!(#[serde(skip)] #[validate(label = "a")] name: String),
            "a skipped input field cannot have validation rules",
        ),
        (
            quote!(#[validate(email = 3)] email: String),
            "`email` takes no arguments",
        ),
        (
            quote!(#[validate(required, required)] name: String),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(max_length = -1)] name: String),
            "expected `max_length = 10`",
        ),
        (quote!(#[validate(each)] value: String), "`each` requires a `Vec` field"),
        (
            quote!(#[validate(each, each)] values: Vec<Item>),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[validate(each(required, required))] values: Vec<String>),
            "duplicate validation rule",
        ),
        (
            quote!(#[validate(each(each))] values: Vec<Vec<String>>),
            "use a validated item struct for nested `each` rules",
        ),
        (
            quote!(#[serde(skip)] #[validate(each)] values: Vec<Item>),
            "a skipped input field cannot have validation rules",
        ),
        (
            quote!(#[validate(nested, each)] values: Vec<Item>),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[validate(nested, nested)] value: Item),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[validate] #[validate] value: Item),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[validate] #[validate(nested)] value: Item),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[validate] #[validate(each)] values: Vec<Item>),
            "a field takes one `nested`, `each`, or bare `#[validate]`",
        ),
        (
            quote!(#[serde(skip)] #[validate] value: Item),
            "a skipped input field cannot have validation rules",
        ),
        (
            quote!(#[validate(each(nested))] values: Vec<Item>),
            "use a validated item struct for nested `each` rules",
        ),
        (
            quote!(#[validate(required_if("mode"))] value: Option<String>),
            "expected `required_if(\"other_field\", value)`",
        ),
        (
            quote!(#[validate(required_if("mode", "a", "b"))] value: Option<String>),
            "expected `required_if(\"other_field\", value)`",
        ),
        (
            quote!(#[validate(required_with())] value: Option<String>),
            "expected `required_with(\"other_field\", ...)`",
        ),
        (
            quote!(#[validate(required_with("items.*.name"))] value: Option<String>),
            "use a concrete input path relative to the current object",
        ),
        (
            quote!(#[validate(min_items = -1)] values: Vec<String>),
            "expected `min_items = 10`",
        ),
        (
            quote!(#[validate(distinct, distinct)] values: Vec<String>),
            "duplicate validation rule",
        ),
        (
            quote!(#[serde(skip)] #[validate(nested)] value: Item),
            "a skipped input field cannot have validation rules",
        ),
        (
            quote!(#[serde(flatten)] fields: Fields),
            "`Validate` can't infer input rules for this serde transformation; implement `Validate` manually",
        ),
        (
            quote!(#[serde(deserialize_with = "custom")] name: String),
            "`Validate` can't infer input rules for this serde transformation; implement `Validate` manually",
        ),
        (
            quote!(#[serde(skip)] #[validate(required)] name: String),
            "a skipped input field cannot have validation rules",
        ),
    ] {
        let error = expand(syn::parse2(quote!(struct Input { #field })).unwrap()).err();
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(expected),
            "{field}"
        );
    }
    for input in [
        quote!(
            enum Input {
                One,
            }
        ),
        quote!(
            struct Input(String);
        ),
    ] {
        let error = expand(syn::parse2(input).unwrap()).err();
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some("`Validate` requires a struct with named fields")
        );
    }
}

#[test]
fn a_sometimes_field_checks_its_value_only_when_present() {
    let result = expand(syn::parse_quote!(
        struct EditProfile {
            #[validate(required, max_length = 255)]
            name: Sometimes<String>,
            #[validate(max_length = 1000)]
            bio: laravel::validation::Sometimes<Option<String>>,
        }
    ))
    .unwrap()
    .to_string();
    assert!(result.contains(". sometimes (\"name\")"), "{result}");
    assert!(!result.contains(". nullable (\"name\")"), "{result}");
    assert!(
        result.contains(". nullable (\"bio\") . sometimes (\"bio\")"),
        "{result}"
    );
    assert!(
        result.contains("Children :: < String >"),
        "the rules check the type inside `Sometimes`: {result}"
    );
}

#[test]
fn references_name_rust_fields_and_reject_unknown_ones() {
    let result = expand(syn::parse_quote!(
        #[serde(rename_all = "camelCase")]
        struct Input {
            shipping_country: String,
            #[validate(required_if("shipping_country", "US"))]
            phone_number: Option<String>,
        }
    ))
    .unwrap()
    .to_string();
    assert!(result.contains("__input_path (\"shipping_country\")"), "{result}");
    assert!(
        result.contains("\"shipping_country\" => (\"shippingCountry\""),
        "{result}"
    );

    let error = expand(syn::parse_quote!(
        #[serde(rename_all = "camelCase")]
        struct Input {
            shipping_country: String,
            #[validate(required_if("shippingCountry", "US"))]
            phone_number: Option<String>,
        }
    ))
    .err()
    .map(|error| error.to_string());
    assert_eq!(
        error.as_deref(),
        Some("`shippingCountry` isn't a field of this struct; name the Rust field; did you mean `shipping_country`?")
    );
}

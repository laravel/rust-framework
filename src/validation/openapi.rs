//! Validation rules as JSON Schema constraints, for the OpenAPI document.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::rules::Kind;
use super::{Children, Each, Number, Rule, Rules};
use crate::openapi::referenced;

impl Rules {
    /// Add the rules that JSON Schema can express to an input type's schema, and to the schemas of
    /// the types it nests. Rules that compare fields and custom rules are left out.
    pub(crate) fn constrain(&self, schema: &mut Value, definitions: &mut Map<String, Value>) {
        self.constrain_object(schema, definitions, &mut HashSet::new());
    }

    fn constrain_object(&self, schema: &mut Value, definitions: &mut Map<String, Value>, seen: &mut HashSet<String>) {
        // A named type's rules belong on its definition, which each use refers to...
        if let Some(name) = referenced(schema).map(str::to_owned) {
            if !seen.insert(name.clone()) {
                return;
            }
            let Some(mut definition) = definitions.get_mut(&name).map(std::mem::take) else {
                return;
            };
            self.constrain_object(&mut definition, definitions, seen);
            definitions.insert(name, definition);
            return;
        }

        for (name, definition) in &self.0 {
            let Some(field) = schema
                .get_mut("properties")
                .and_then(|properties| properties.get_mut(name))
            else {
                continue;
            };

            for rule in &definition.rules {
                constrain_value(field, rule);
            }
            match &definition.children {
                Some(Children::Nested(rules)) => rules().constrain_object(nullable_target(field), definitions, seen),
                Some(Children::Each(each)) => {
                    if let Some(items) = field.get_mut("items") {
                        match each {
                            Each::Typed(rules) => rules().constrain_object(nullable_target(items), definitions, seen),
                            Each::Values(rules) => rules.iter().for_each(|rule| constrain_value(items, rule)),
                        }
                    }
                }
                None => {}
            }

            if definition.rules.iter().any(|rule| matches!(rule.0, Kind::Required)) {
                require(schema, name);
            }
        }
    }
}

/// Add a rule's constraints to a value's schema. A constraint applies only to values of its type, so
/// `maxLength` beside a nullable string's `null` still holds.
fn constrain_value(schema: &mut Value, rule: &Rule) {
    let Value::Object(schema) = schema else {
        return;
    };

    let constraints = match &rule.0 {
        Kind::MinLength(length) => vec![("minLength", json!(length))],
        Kind::MaxLength(length) => vec![("maxLength", json!(length))],
        Kind::MinValue(bound) => vec![("minimum", number(bound))],
        Kind::MaxValue(bound) => vec![("maximum", number(bound))],
        Kind::Between { min, max } => vec![("minimum", number(min)), ("maximum", number(max))],
        Kind::MultipleOf(divisor) => vec![("multipleOf", number(divisor))],
        Kind::MinItems(count) => vec![("minItems", json!(count))],
        Kind::MaxItems(count) => vec![("maxItems", json!(count))],
        Kind::Distinct => vec![("uniqueItems", json!(true))],
        Kind::Email => vec![("format", json!("email"))],
        Kind::UrlSchemes(_) => vec![("format", json!("uri"))],
        Kind::Uuid(_) => vec![("format", json!("uuid"))],
        Kind::Ipv4 => vec![("format", json!("ipv4"))],
        Kind::Ipv6 => vec![("format", json!("ipv6"))],
        Kind::Date => vec![("format", json!("date"))],
        Kind::DateTime => vec![("format", json!("date-time"))],
        Kind::Regex(pattern) => vec![(
            "pattern",
            ecma_pattern(pattern.as_str()).map_or(Value::Null, Value::String),
        )],
        Kind::OneOf(choices) => {
            let mut choices: Vec<Value> = choices.iter().map(|choice| choice_value(schema, choice)).collect();
            if has_type(schema, "null") {
                choices.push(Value::Null);
            }
            vec![("enum", Value::Array(choices))]
        }
        _ => Vec::new(),
    };

    // A constraint JSON Schema can't express, such as a nonfinite bound, is left out...
    for (keyword, value) in constraints {
        if !value.is_null() {
            schema.insert(keyword.to_owned(), value);
        }
    }
}

/// A pattern in JSON Schema's syntax, ECMAScript's: `\A` and `\z` become `^` and `$`. A pattern with
/// inline flags, such as `(?i)`, has none, since ECMAScript lacks them.
fn ecma_pattern(pattern: &str) -> Option<String> {
    let flagged = pattern
        .match_indices("(?")
        .any(|(index, _)| pattern[index + 2..].starts_with(|next: char| next.is_ascii_alphabetic() || next == '-'));

    (!flagged).then(|| pattern.replace(r"\A", "^").replace(r"\z", "$"))
}

fn number(number: &Number) -> Value {
    match serde_json::from_str(&number.to_string()) {
        Ok(number @ Value::Number(_)) => number,
        _ => Value::Null,
    }
}

/// A choice as a value of the field's type, since rules compare text: `"1"` is `1` for a number.
fn choice_value(schema: &Map<String, Value>, choice: &str) -> Value {
    match serde_json::from_str::<Value>(choice) {
        Ok(number @ Value::Number(_)) if has_type(schema, "integer") || has_type(schema, "number") => number,
        Ok(flag @ Value::Bool(_)) if has_type(schema, "boolean") => flag,
        _ => Value::String(choice.to_owned()),
    }
}

fn has_type(schema: &Map<String, Value>, kind: &str) -> bool {
    match schema.get("type") {
        Some(Value::String(declared)) => declared == kind,
        Some(Value::Array(declared)) => declared.iter().any(|declared| declared == kind),
        _ => false,
    }
}

/// The schema to constrain for a nested type: its reference, inside an optional field's `anyOf`.
fn nullable_target(schema: &mut Value) -> &mut Value {
    let position = schema
        .get("anyOf")
        .and_then(Value::as_array)
        .and_then(|variants| variants.iter().position(|variant| referenced(variant).is_some()));

    match position {
        Some(position) => &mut schema["anyOf"][position],
        None => schema,
    }
}

fn require(schema: &mut Value, name: &str) {
    let Value::Object(schema) = schema else {
        return;
    };
    if let Value::Array(required) = schema.entry("required").or_insert_with(|| json!([]))
        && !required.iter().any(|existing| existing == name)
    {
        required.push(Value::String(name.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constrained(rules: &Rules, mut schema: Value) -> Value {
        rules.constrain(&mut schema, &mut Map::new());
        schema
    }

    #[test]
    fn rules_become_constraints() {
        let rules = Rules::new()
            .field(
                "name",
                [
                    Rule::required(),
                    Rule::string(),
                    Rule::min_length(2),
                    Rule::max_length(100),
                ],
            )
            .field("email", [Rule::email()])
            .field("rating", [Rule::between(0, 5)])
            .field("tags", [Rule::max_items(3), Rule::distinct()])
            .field("code", [Rule::regex(r"\A[A-Z]{3}\z").unwrap()]);
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "email": { "type": ["string", "null"] },
                "rating": { "type": "integer" },
                "tags": { "type": "array", "items": { "type": "string" } },
                "code": { "type": "string" },
            },
        });

        assert_eq!(
            constrained(&rules, schema),
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 2, "maxLength": 100 },
                    "email": { "type": ["string", "null"], "format": "email" },
                    "rating": { "type": "integer", "minimum": 0, "maximum": 5 },
                    "tags": { "type": "array", "items": { "type": "string" }, "maxItems": 3, "uniqueItems": true },
                    "code": { "type": "string", "pattern": "^[A-Z]{3}$" },
                },
                "required": ["name"],
            })
        );
    }

    #[test]
    fn choices_take_the_fields_type() {
        let rules = Rules::new()
            .field("size", [Rule::one_of(["1", "2"])])
            .field("color", [Rule::one_of(["red"])]);
        let schema = json!({
            "properties": {
                "size": { "type": "integer" },
                "color": { "type": ["string", "null"] },
            },
        });

        let schema = constrained(&rules, schema);

        assert_eq!(schema["properties"]["size"]["enum"], json!([1, 2]));
        assert_eq!(schema["properties"]["color"]["enum"], json!(["red", null]));
    }

    #[test]
    fn rules_for_list_entries_constrain_the_items() {
        let rules = Rules::new().each_value("tags", [Rule::max_length(20)]);
        let schema = json!({ "properties": { "tags": { "type": "array", "items": { "type": "string" } } } });

        assert_eq!(
            constrained(&rules, schema)["properties"]["tags"]["items"],
            json!({ "type": "string", "maxLength": 20 })
        );
    }

    #[test]
    fn patterns_with_inline_flags_are_left_out() {
        assert_eq!(ecma_pattern(r"^(?:ab)+$").as_deref(), Some("^(?:ab)+$"));
        assert_eq!(ecma_pattern(r"(?i)admin"), None);
        assert_eq!(ecma_pattern(r"(?i:admin)"), None);
    }
}

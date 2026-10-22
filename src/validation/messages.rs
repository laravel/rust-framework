use indexmap::IndexMap;

use crate::str::Str;

/// Presentation is independent of which rules a field runs.
#[derive(Clone, Debug, Default)]
pub(super) struct Presentation {
    pub label: Option<String>,
    pub messages: IndexMap<String, String>,
}

/// A failure's identity and parameters, before choosing its wording.
#[derive(Clone, Debug)]
pub struct Message {
    rule: &'static str,
    parameters: Vec<(&'static str, String)>,
}

impl Message {
    pub(crate) const fn new(rule: &'static str) -> Self {
        Self {
            rule,
            parameters: Vec::new(),
        }
    }

    pub(crate) fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.parameters.push((name, value.into()));
        self
    }

    pub(crate) fn default_message(&self, path: &str) -> String {
        self.render(path, &Presentation::default())
    }

    pub(super) fn render(&self, path: &str, presentation: &Presentation) -> String {
        let template = presentation
            .messages
            .get(self.rule)
            .map_or_else(|| default(self.rule), String::as_str);
        let attribute = presentation.label.clone().unwrap_or_else(|| display_name(path));
        let index = path.split('.').find_map(|part| part.parse::<usize>().ok());
        let mut parameters = self.parameters.clone();
        parameters.push(("attribute", attribute.clone()));
        parameters.push(("Attribute", capitalize(&attribute)));
        parameters.push(("ATTRIBUTE", attribute.to_uppercase()));
        if let Some(index) = index {
            parameters.push(("index", index.to_string()));
            parameters.push(("position", (index as u128 + 1).to_string()));
        }

        replace_placeholders(template, &parameters)
    }
}

/// A path without a label, as words: `lastName` and `last_name` are both `last name`.
pub(super) fn display_name(path: &str) -> String {
    path.snake().replace('_', " ")
}

// Scan once so labels and submitted values remain literal, even when they resemble placeholders...
fn replace_placeholders(template: &str, parameters: &[(&str, String)]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let name = &rest[..end];
        if let Some((_, value)) = parameters.iter().find(|(key, _)| *key == name) {
            output.push_str(value);
        } else {
            output.push(':');
            output.push_str(name);
        }
        rest = &rest[end..];
    }
    output.push_str(rest);
    output
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn default(rule: &str) -> &'static str {
    match rule {
        "min_value" => "The :attribute field must be at least :min.",
        "max_value" => "The :attribute field must not be greater than :max.",
        "decimal" => "The :attribute field must have :decimal decimal places.",
        "multiple_of" => "The :attribute field must be a multiple of :value.",
        "gt" => "The :attribute field must be greater than :value.",
        "gte" => "The :attribute field must be greater than or equal to :value.",
        "lt" => "The :attribute field must be less than :value.",
        "lte" => "The :attribute field must be less than or equal to :value.",
        "date" | "datetime" => "The :attribute field must be a valid date.",
        "timezone" => "The :attribute field must be a valid timezone.",
        "date_format" => "The :attribute field must match the format :format.",
        "date_equals" => "The :attribute field must be a date equal to :date.",
        "after" => "The :attribute field must be a date after :date.",
        "after_or_equal" => "The :attribute field must be a date after or equal to :date.",
        "before" => "The :attribute field must be a date before :date.",
        "before_or_equal" => "The :attribute field must be a date before or equal to :date.",
        "min_length" => "The :attribute field must be at least :min characters.",
        "filled" => "The :attribute field must have a value.",
        "present" => "The :attribute field must be present.",
        "missing" => "The :attribute field must be missing.",
        "accepted" => "The :attribute field must be accepted.",
        "declined" => "The :attribute field must be declined.",
        "ascii" => "The :attribute field must only contain single-byte alphanumeric characters and symbols.",
        "alpha" => "The :attribute field must only contain letters.",
        "alpha_dash" => "The :attribute field must only contain letters, numbers, dashes, and underscores.",
        "alpha_num" => "The :attribute field must only contain letters and numbers.",
        "lowercase" => "The :attribute field must be lowercase.",
        "uppercase" => "The :attribute field must be uppercase.",
        "email" => "The :attribute field must be a valid email address.",
        "url" => "The :attribute field must be a valid URL.",
        "hex_color" => "The :attribute field must be a valid hexadecimal color.",
        "ip" => "The :attribute field must be a valid IP address.",
        "ipv4" => "The :attribute field must be a valid IPv4 address.",
        "ipv6" => "The :attribute field must be a valid IPv6 address.",
        "mac_address" => "The :attribute field must be a valid MAC address.",
        "json" => "The :attribute field must be a valid JSON string.",
        "uuid" => "The :attribute field must be a valid UUID.",
        "ulid" => "The :attribute field must be a valid ULID.",
        "regex" | "not_regex" => "The :attribute field format is invalid.",
        "base64" => "The :attribute field must be a valid Base64 string.",
        "digits" => "The :attribute field must be :digits digits.",
        "min_digits" => "The :attribute field must have at least :min digits.",
        "max_digits" => "The :attribute field must not have more than :max digits.",
        "accepted_if" => "The :attribute field must be accepted when :other is :value.",
        "declined_if" => "The :attribute field must be declined when :other is :value.",
        "present_if" => "The :attribute field must be present when :other is :value.",
        "present_unless" => "The :attribute field must be present unless :other is :value.",
        "missing_if" => "The :attribute field must be missing when :other is :value.",
        "missing_unless" => "The :attribute field must be missing unless :other is :value.",
        "required_unless" => "The :attribute field is required unless :other is in :values.",
        "prohibited_unless" => "The :attribute field is prohibited unless :other is in :values.",
        "required_with_all" => "The :attribute field is required when :values are present.",
        "required_without" => "The :attribute field is required when :values is not present.",
        "required_without_all" => "The :attribute field is required when none of :values are present.",
        "present_with" => "The :attribute field must be present when :values is present.",
        "present_with_all" => "The :attribute field must be present when :values are present.",
        "missing_with" => "The :attribute field must be missing when :values is present.",
        "missing_with_all" => "The :attribute field must be missing when :values are present.",
        "prohibits" => "The :attribute field prohibits :other from being present.",
        "starts_with" => "The :attribute field must start with one of the following: :values.",
        "ends_with" => "The :attribute field must end with one of the following: :values.",
        "doesnt_start_with" => "The :attribute field must not start with one of the following: :values.",
        "doesnt_end_with" => "The :attribute field must not end with one of the following: :values.",
        "one_of" | "not_one_of" | "selected" => "The selected :attribute is invalid.",
        "required_if_accepted" => "The :attribute field is required when :other is accepted.",
        "required_if_declined" => "The :attribute field is required when :other is declined.",
        "prohibited_if_accepted" => "The :attribute field is prohibited when :other is accepted.",
        "prohibited_if_declined" => "The :attribute field is prohibited when :other is declined.",
        "same" => "The :attribute field must match :other.",
        "different" => "The :attribute field and :other must be different.",
        "digits_between" => "The :attribute field must be between :min and :max digits.",
        "required" => "The :attribute field is required.",
        "string" => "The :attribute field must be a string.",
        "max_length" => "The :attribute field must not be greater than :max characters.",
        "min_items" => "The :attribute field must have at least :min items.",
        "max_items" => "The :attribute field must not have more than :max items.",
        "list" => "The :attribute field must be a list.",
        "allowed_keys" => "The :attribute field must only contain the following keys: :values.",
        "required_keys" => "The :attribute field must contain entries for: :values.",
        "contains" => "The :attribute field is missing a required value.",
        "doesnt_contain" => "The :attribute field must not contain any of the following: :values.",
        "distinct" => "The :attribute field has a duplicate value.",
        "required_if" => "The :attribute field is required when :other is :value.",
        "required_with" => "The :attribute field is required when :values is present.",
        "prohibited_if" => "The :attribute field is prohibited when :other is :value.",
        "confirmed" => "The :attribute field confirmation does not match.",
        "array" => "The :attribute field must be an array.",
        "integer" => "The :attribute field must be an integer.",
        "between" => "The :attribute field must be between :min and :max.",
        "numeric" => "The :attribute field must be a number.",
        "finite" => "The :attribute field must be a finite number.",
        "boolean" => "The :attribute field must be true or false.",
        "character" => "The :attribute field must be a single character.",
        "prohibited" => "The :attribute field is prohibited.",
        _ => "The :attribute field is invalid.",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_templates_match_classic_for_every_builtin_and_equivalent_decoder_error() {
        let defaults: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../tests/fixtures/validation-default-messages.json")).unwrap();
        for (rule, template) in defaults {
            assert_eq!(super::default(&rule), template, "{rule}");
        }
    }
}

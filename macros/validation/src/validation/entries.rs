//! The entries of a field's `#[validate(..)]` attributes, and the rules they collect.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, LitStr, Token, Type};

use super::builtins::{Arguments, BUILTINS, Builtin, check_identifier};
use super::optional;
use super::settings::STRUCT_SETTINGS;
use crate::syntax::{is_named, type_argument};

/// Whether rules check a field or each item of a list field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Field,
    Item,
}

/// The value that rules check.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) scope: Scope,
    pub(super) field: &'a syn::Field,
    /// The checked value's type, without `Option`.
    pub(super) ty: &'a Type,
    /// The Rust names of the struct's fields, which rules that name another field may reference.
    pub(super) fields: &'a [String],
}

impl Target<'_> {
    /// The column a database rule checks unless it names one: the field's Rust name.
    pub(super) fn column(self) -> syn::Result<String> {
        let ident = self.field.ident.as_ref().expect("named field");
        let column = ident.to_string().trim_start_matches("r#").to_owned();
        check_identifier(&LitStr::new(&column, ident.span())).map_err(|_| {
            syn::Error::new(
                ident.span(),
                format!("`{column}` isn't a column name; name the column, as in `unique(\"table\", \"column\")`"),
            )
        })?;
        Ok(column)
    }
}

/// What validates a field's children.
pub(super) enum Children {
    /// `nested`: the field's type validates it as an object.
    Nested,
    /// `each`: the item type validates each item of the list.
    Each,
    /// `each(rule, ...)`: these rules validate each item of the list.
    Values(Vec<Entry>),
}

pub(super) enum Entry {
    Builtin(&'static Builtin, syn::Ident, TokenStream),
    Custom(Expr),
    NamedCustom(syn::Ident, Expr),
    Children(Span, Children),
    Label(LitStr),
    Messages(Vec<MessageEntry>),
}

impl Entry {
    /// Parse comma-separated entries whose rules check `target`.
    pub(super) fn parse_list(input: ParseStream<'_>, target: Target<'_>) -> syn::Result<Vec<Self>> {
        let mut entries = Vec::new();
        while !input.is_empty() {
            entries.push(Self::parse(input, target)?);
            if input.is_empty() {
                break;
            }
            input.parse::<Token![,]>()?;
        }
        Ok(entries)
    }

    fn parse(input: ParseStream<'_>, target: Target<'_>) -> syn::Result<Self> {
        let lookahead = input.fork();
        if let Ok(ident) = lookahead.call(syn::Ident::parse_any)
            && !lookahead.peek(Token![::])
        {
            let ident = ident.unraw();
            let name = ident.to_string();
            if let Some(rule) = BUILTINS.iter().find(|rule| rule.name == name) {
                input.call(syn::Ident::parse_any)?;
                let tokens = rule.arguments.parse(&ident, input, target)?;
                return Ok(Self::Builtin(rule, ident, tokens));
            }
            if let Some(entry) = Self::parse_setting(&ident, input, target)? {
                return Ok(entry);
            }
            if STRUCT_SETTINGS.contains(&name.as_str()) {
                return Err(syn::Error::new(
                    ident.span(),
                    format!("`{name}` configures the struct, so it belongs in `#[validate(..)]` above the struct"),
                ));
            }
            if lookahead.peek(Token![=]) && !lookahead.peek(Token![==]) {
                if DECODING_MESSAGES.contains(&name.as_str()) {
                    return Err(syn::Error::new_spanned(
                        ident,
                        format!("`{name}` is reserved and cannot name a custom validation rule"),
                    ));
                }
                input.call(syn::Ident::parse_any)?;
                input.parse::<Token![=]>()?;
                let rule: Expr = input.parse()?;
                // A literal is never a custom rule, so `length = 40` meant a built-in rule.
                if matches!(rule, Expr::Lit(_)) {
                    return Err(unknown_rule(&ident));
                }
                return Ok(Self::NamedCustom(ident, rule));
            }
            // `in` is a keyword, so it can't start a custom rule's expression.
            if name == "in" {
                return Err(unknown_rule(&ident));
            }
        }
        let expression: Expr = input.parse()?;
        if let Some(name) = unknown_rule_name(&expression) {
            return Err(unknown_rule(name));
        }
        if let Expr::Assign(assign) = &expression {
            return Err(match unknown_rule_name(&assign.left) {
                Some(name) => unknown_rule(name),
                None => syn::Error::new_spanned(
                    expression,
                    "custom rules must be Rust expressions, such as `Slug::new()`",
                ),
            });
        }
        Ok(Self::Custom(expression))
    }

    fn parse_setting(ident: &syn::Ident, input: ParseStream<'_>, target: Target<'_>) -> syn::Result<Option<Self>> {
        let usage = |message: &str| syn::Error::new(ident.span(), message);
        let bare = |input: ParseStream<'_>| input.is_empty() || input.peek(Token![,]);
        let entry = match ident.to_string().as_str() {
            "nested" | "each" if target.scope == Scope::Item => {
                return Err(syn::Error::new_spanned(
                    target.field,
                    "use a validated item struct for nested `each` rules",
                ));
            }
            "nested" => {
                input.call(syn::Ident::parse_any)?;
                if !bare(input) {
                    return Err(usage("`nested` takes no arguments"));
                }
                Self::Children(ident.span(), Children::Nested)
            }
            "each" => {
                input.call(syn::Ident::parse_any)?;
                if !bare(input) && !input.peek(syn::token::Paren) {
                    return Err(usage("expected `each` or `each(rule, ...)`"));
                }
                let item = type_argument(target.ty, "Vec")
                    .ok_or_else(|| syn::Error::new_spanned(target.field, "`each` requires a `Vec` field"))?;
                if bare(input) {
                    return Ok(Some(Self::Children(ident.span(), Children::Each)));
                }
                let content;
                syn::parenthesized!(content in input);
                let items = Target {
                    scope: Scope::Item,
                    ty: optional(item).1,
                    ..target
                };
                Self::Children(ident.span(), Children::Values(Self::parse_list(&content, items)?))
            }
            "label" => {
                input.call(syn::Ident::parse_any)?;
                let expected = "expected `label = \"...\"`";
                input.parse::<Token![=]>().map_err(|_| usage(expected))?;
                Self::Label(
                    input
                        .parse()
                        .map_err(|error: syn::Error| syn::Error::new(error.span(), expected))?,
                )
            }
            "messages" => {
                input.call(syn::Ident::parse_any)?;
                if !input.peek(syn::token::Paren) {
                    return Err(usage("expected `messages(rule = \"...\", ...)`"));
                }
                let content;
                syn::parenthesized!(content in input);
                let messages = content.parse_terminated(MessageEntry::parse, Token![,])?;
                Self::Messages(messages.into_iter().collect())
            }
            _ => return Ok(None),
        };
        Ok(Some(entry))
    }
}

fn unknown_rule_name(expression: &Expr) -> Option<&syn::Ident> {
    let Expr::Path(path) = expression else {
        return None;
    };
    let ident = path.path.get_ident()?;
    (path.qself.is_none() && ident.to_string().starts_with(|c: char| c.is_ascii_lowercase())).then_some(ident)
}

/// The error for a rule name that's neither a built-in rule nor a field setting.
fn unknown_rule(ident: &syn::Ident) -> syn::Error {
    let name = ident.to_string();
    // A two-letter name, such as `in`, is one edit from unrelated rules, such as `ip`...
    let candidates = BUILTINS.iter().map(|rule| rule.name).chain(FIELD_SETTINGS);
    let help = match (
        rule_alternative(&name),
        closest(&name, candidates).filter(|_| name.len() > 2),
    ) {
        (Some(alternative), _) => format!("; {alternative}"),
        (None, Some(candidate)) => format!("; did you mean `{candidate}`?"),
        (None, None) => String::new(),
    };
    syn::Error::new(ident.span(), format!("validation rule `{name}` doesn't exist{help}"))
}

/// What to write instead of a rule from other validation libraries that has no built-in here.
fn rule_alternative(name: &str) -> Option<&'static str> {
    Some(match name {
        "min" => "use `min_length`, `min_items` or `min_value`",
        "max" => "use `max_length`, `max_items` or `max_value`",
        "in" => "use `one_of`",
        "not_in" => "use `not_one_of`",
        "nullable" => "declare the field as `Option<T>`",
        "sometimes" => "declare the field as `Sometimes<T>`",
        "integer" | "numeric" => "declare the field with a numeric type, such as `u32` or `f64`",
        "boolean" => "declare the field as `bool`",
        "array" => "declare the field as a `Vec` or map",
        _ => return None,
    })
}

pub(super) fn closest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    candidates
        .map(|candidate| (distance(name, candidate), candidate))
        .filter(|(distance, candidate)| *distance <= (candidate.len() / 3).max(1))
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

fn distance(left: &str, right: &str) -> usize {
    let (left, right): (Vec<char>, Vec<char>) = (left.chars().collect(), right.chars().collect());
    let mut rows = vec![(0..=right.len()).collect::<Vec<_>>()];
    for i in 1..=left.len() {
        let mut row = vec![i; right.len() + 1];
        for j in 1..=right.len() {
            let substitution = rows[i - 1][j - 1] + usize::from(left[i - 1] != right[j - 1]);
            row[j] = substitution.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                row[j] = row[j].min(rows[i - 2][j - 2] + 1);
            }
        }
        rows.push(row);
    }
    rows[left.len()][right.len()]
}

pub(super) const FIELD_SETTINGS: [&str; 4] = ["nested", "each", "label", "messages"];

pub(super) struct MessageEntry {
    rule: syn::Ident,
    text: LitStr,
}

pub(super) const DECODING_MESSAGES: [&str; 10] = [
    "array",
    "integer",
    "between",
    "numeric",
    "finite",
    "boolean",
    "character",
    "selected",
    "invalid",
    "max_bytes",
];

/// The messages of each requirement that the `password` rule checks.
const PASSWORD_MESSAGES: [&str; 4] = [
    "password_letters",
    "password_mixed_case",
    "password_numbers",
    "password_symbols",
];

impl Parse for MessageEntry {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let rule = input.call(syn::Ident::parse_any)?.unraw();
        let name = rule.to_string();
        let usage = |span| syn::Error::new(span, format!("expected `{name} = \"...\"`"));
        input.parse::<Token![=]>().map_err(|_| usage(rule.span()))?;
        let text = input.parse().map_err(|error: syn::Error| usage(error.span()))?;
        Ok(Self { rule, text })
    }
}

#[derive(Default)]
pub(super) struct ParsedRules {
    rules: Vec<TokenStream>,
    pub(super) builtins: std::collections::HashSet<&'static str>,
    custom_names: Vec<String>,
    required_position: usize,
    pub(super) children: Option<Children>,
    label: Option<LitStr>,
    messages: Vec<MessageEntry>,
}

impl ParsedRules {
    /// Collect a field's or an item's entries.
    pub(super) fn new(entries: impl IntoIterator<Item = Entry>) -> syn::Result<Self> {
        let mut parsed = Self::default();
        for entry in entries {
            match entry {
                Entry::Builtin(rule, ident, tokens) => {
                    let repeatable = matches!(rule.arguments, Arguments::Conditional | Arguments::References);
                    if !parsed.builtins.insert(rule.name) && !repeatable {
                        return Err(syn::Error::new_spanned(ident, "duplicate validation rule"));
                    }
                    parsed.rules.push(tokens);
                    if rule.implicit {
                        parsed.required_position = parsed.rules.len();
                    }
                }
                Entry::Custom(expression) => parsed
                    .rules
                    .push(quote!(::laravel::validation::Rule::custom(#expression))),
                Entry::NamedCustom(ident, expression) => {
                    let name = ident.to_string();
                    if parsed.custom_names.contains(&name) {
                        return Err(syn::Error::new_spanned(ident, "duplicate validation rule"));
                    }
                    parsed
                        .rules
                        .push(quote!(::laravel::validation::Rule::custom_named(#name, #expression)));
                    parsed.custom_names.push(name);
                }
                Entry::Label(label) => {
                    if parsed.label.is_some() {
                        return Err(syn::Error::new_spanned(label, "duplicate validation label"));
                    }
                    parsed.label = Some(label);
                }
                Entry::Messages(messages) => {
                    for message in messages {
                        if parsed.messages.iter().any(|existing| existing.rule == message.rule) {
                            return Err(syn::Error::new_spanned(message.rule, "duplicate validation message"));
                        }
                        parsed.messages.push(message);
                    }
                }
                Entry::Children(span, children) => {
                    if parsed.children.is_some() {
                        return Err(syn::Error::new(
                            span,
                            "a field takes one `nested`, `each`, or bare `#[validate]`",
                        ));
                    }
                    parsed.children = Some(children);
                }
            }
        }
        parsed.check_messages()?;
        Ok(parsed)
    }

    /// Whether the entries declared nothing for the value.
    pub(super) fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.children.is_none() && self.label.is_none() && self.messages.is_empty()
    }

    fn check_messages(&self) -> syn::Result<()> {
        for message in &self.messages {
            let name = message.rule.to_string();
            let rules = BUILTINS
                .iter()
                .map(|rule| rule.name)
                .filter(|name| *name != "bail")
                .chain(DECODING_MESSAGES)
                .chain(PASSWORD_MESSAGES)
                .chain(self.custom_names.iter().map(String::as_str));
            if !rules.clone().any(|known| known == name) {
                let help = closest(&name, rules).map_or_else(String::new, |known| format!("; did you mean `{known}`?"));
                return Err(syn::Error::new_spanned(
                    &message.rule,
                    format!("unknown validation message `{name}`{help}"),
                ));
            }
        }
        Ok(())
    }

    /// The rules for a value of type `ty` as a list `Rules::field` accepts, with the type check that a `String`
    /// or `Password` needs after the presence rules. An empty list names its type, which Rust can't infer from
    /// no elements.
    pub(super) fn rule_list(&self, ty: &Type) -> TokenStream {
        let mut rules = self.rules.clone();
        if is_named(ty, "Password") {
            rules.insert(
                self.required_position,
                quote!(::laravel::validation::Rule::__password()),
            );
        } else if is_named(ty, "String") && !self.builtins.contains("string") {
            rules.insert(
                self.required_position,
                quote!(::laravel::validation::Rule::__string_type()),
            );
        } else if let Some((rule, check)) = format_check(ty)
            && !self.builtins.contains(rule)
        {
            rules.insert(self.required_position, check);
        }
        if rules.is_empty() {
            quote!(::std::iter::empty::<::laravel::validation::Rule>())
        } else {
            quote!([#(#rules),*])
        }
    }

    pub(super) fn presentation(&self, name: &str, scope: Scope) -> TokenStream {
        let (label_method, message_method) = match scope {
            Scope::Field => (quote!(label), quote!(message)),
            Scope::Item => (quote!(item_label), quote!(item_message)),
        };
        let label = self.label.as_ref().map(|label| quote!(.#label_method(#name, #label)));
        let messages = self.messages.iter().map(|message| {
            let rule = message.rule.to_string();
            let text = &message.text;
            quote!(.#message_method(#name, #rule, #text))
        });
        quote!(#label #(#messages)*)
    }
}

/// The format rule a field of a parsed type implies, such as `ip` for an `IpAddr`, so that input the type can't
/// parse fails with the format's message rather than a generic one.
fn format_check(ty: &Type) -> Option<(&'static str, TokenStream)> {
    const FORMATS: [(&str, &str); 7] = [
        ("IpAddr", "ip"),
        ("Ipv4Addr", "ipv4"),
        ("Ipv6Addr", "ipv6"),
        ("Uuid", "uuid"),
        ("Ulid", "ulid"),
        ("Date", "date"),
        ("Timestamp", "datetime"),
    ];

    let (_, rule) = FORMATS.into_iter().find(|(name, _)| is_named(ty, name))?;
    let constructor = format_ident!("{rule}");
    let arguments = (rule == "uuid").then(|| quote!(::std::option::Option::<u8>::None));

    Some((
        rule,
        quote!(::laravel::validation::Rule::#constructor(#arguments).__implied_by_type()),
    ))
}

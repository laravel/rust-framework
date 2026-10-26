use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, LitInt, LitStr, Token, Type};

use crate::syntax::option_inner;

#[derive(Default)]
struct Names {
    rename: Option<String>,
    rename_all: Option<LitStr>,
    aliases: Vec<String>,
    skip: bool,
}

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    let form = form(&input.attrs)?;
    let container = names(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input,
            "`Validate` requires a struct with named fields",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            &input,
            "`Validate` requires a struct with named fields",
        ));
    };
    let mut declarations = Vec::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        let (nullable, ty) = option_inner(&field.ty).map_or((false, &field.ty), |ty| (true, ty));
        let mut parsed = ParsedRules::default();
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
            if matches!(&attr.meta, syn::Meta::Path(_)) {
                let entry = if list_item(ty).is_some() {
                    Entry::Each(attr.path().span(), None)
                } else {
                    Entry::Nested(attr.path().span())
                };
                parsed.extend([entry])?;
            } else {
                parsed
                    .extend(attr.parse_args_with(syn::punctuated::Punctuated::<Entry, Token![,]>::parse_terminated)?)?;
            }
        }
        let has_rules = !parsed.rules.is_empty()
            || parsed.each.is_some()
            || parsed.nested
            || parsed.label.is_some()
            || !parsed.messages.is_empty();
        if names_field.skip {
            if has_rules {
                return Err(syn::Error::new_spanned(
                    field,
                    "a skipped input field cannot have validation rules",
                ));
            }
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let original = ident.to_string().trim_start_matches("r#").to_owned();
        let field_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        if field_name.contains('.') || names_field.aliases.iter().any(|alias| alias.contains('.')) {
            return Err(syn::Error::new_spanned(
                field,
                "`Validate` doesn't support literal dotted input names",
            ));
        }
        parsed.infer_string(ty);
        if parsed.nested && parsed.each.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "use `nested` for an object or `each` for a list, not both",
            ));
        }
        let nested = if parsed.nested {
            add_bound(ty, &input.ident, &mut input.generics);
            quote!(.nested::<#ty>(#field_name))
        } else {
            quote!()
        };
        let each = if let Some(entries) = parsed.each.take() {
            let item = list_item(ty).ok_or_else(|| syn::Error::new_spanned(field, "`each` requires a `Vec` field"))?;
            let (nullable_item, item) = option_inner(item).map_or((false, item), |item| (true, item));
            let each = match entries {
                None => {
                    add_bound(item, &input.ident, &mut input.generics);
                    quote!(.each::<#item>(#field_name))
                }
                Some(entries) => {
                    let mut entries = ParsedRules::default().with_entries(entries)?;
                    if entries.each.is_some() || entries.nested {
                        return Err(syn::Error::new_spanned(
                            field,
                            "use a validated item struct for nested `each` rules",
                        ));
                    }
                    entries.infer_string(item);
                    let presentation = entries.presentation(&field_name, true);
                    let rules = entries.rules;
                    quote!(.each_value(#field_name, [#(#rules),*]) #presentation)
                }
            };
            let nullable_item = nullable_item.then(|| quote!(.nullable_items(#field_name)));
            quote!(#each #nullable_item)
        } else {
            quote!()
        };
        let presentation = parsed.presentation(&field_name, false);
        let rules = parsed.rules;
        let nullable = nullable.then(|| quote!(.nullable(#field_name)));
        let aliases = names_field
            .aliases
            .iter()
            .map(|alias| quote!(.alias(#field_name, #alias)));
        declarations.push(quote! {
            .field(#field_name, [#(#rules),*]) #nullable #(#aliases)* #nested #each #presentation
        });
    }
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::laravel::validation::Validate for #name #ty_generics #where_clause {
            fn rules() -> ::laravel::validation::Rules {
                ::laravel::validation::Rules::new() #(#declarations)*
            }
            #form
        }
    })
}

fn form(attrs: &[Attribute]) -> syn::Result<Option<TokenStream>> {
    let mut form = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
        let rules_error = || syn::Error::new_spanned(attr, "validation rules belong on input fields");
        let syn::Meta::List(list) = &attr.meta else {
            return Err(rules_error());
        };
        list.parse_nested_meta(|meta| {
            if !meta.path.is_ident("form") {
                return Err(rules_error());
            }
            if form.is_some() {
                return Err(meta.error("the form is already named"));
            }
            let name = meta.value()?.parse::<LitStr>()?;
            if name.value().is_empty() {
                return Err(syn::Error::new_spanned(name, "the form needs a name"));
            }
            form = Some(name);
            Ok(())
        })?;
    }
    Ok(form.map(|form| {
        quote! {
            fn form() -> &'static str {
                #form
            }
        }
    }))
}

enum Entry {
    Builtin(syn::Ident, TokenStream, bool),
    Nested(Span),
    Custom(Expr),
    Each(Span, Option<Vec<Entry>>),
    Label(LitStr),
    Messages(Vec<MessageEntry>),
}

impl Parse for Entry {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let lookahead = input.fork();
        if let Ok(ident) = lookahead.call(syn::Ident::parse_any)
            && !lookahead.peek(Token![::])
        {
            let name = ident.to_string();
            if let Some((variant, kind, implicit)) = builtin(&name) {
                input.call(syn::Ident::parse_any)?;
                let variant = syn::Ident::new(variant, ident.span());
                let tokens = kind.parse(&ident, &variant, input)?;
                return Ok(Self::Builtin(ident, tokens, implicit));
            }
            if let Some(entry) = Self::parse_setting(&ident, input)? {
                return Ok(entry);
            }
            if let Some(alternative) = rule_alternative(&name)
                && (name == "in" || !lookahead.peek(syn::token::Paren))
            {
                return Err(syn::Error::new(
                    ident.span(),
                    format!("unknown validation rule `{name}`; {alternative}"),
                ));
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
}

impl Entry {
    fn parse_setting(ident: &syn::Ident, input: ParseStream<'_>) -> syn::Result<Option<Self>> {
        let usage = |message: &str| syn::Error::new(ident.span(), message);
        let bare = |input: ParseStream<'_>| input.is_empty() || input.peek(Token![,]);
        let entry = match ident.to_string().as_str() {
            "nested" => {
                input.call(syn::Ident::parse_any)?;
                if !bare(input) {
                    return Err(usage("`nested` takes no arguments"));
                }
                Self::Nested(ident.span())
            }
            "each" => {
                input.call(syn::Ident::parse_any)?;
                if bare(input) {
                    return Ok(Some(Self::Each(ident.span(), None)));
                }
                if !input.peek(syn::token::Paren) {
                    return Err(usage("expected `each` or `each(rule, ...)`"));
                }
                let content;
                syn::parenthesized!(content in input);
                let entries = content.parse_terminated(Entry::parse, Token![,])?;
                Self::Each(ident.span(), Some(entries.into_iter().collect()))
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

fn unknown_rule(ident: &syn::Ident) -> syn::Error {
    let name = ident.to_string();
    let help = match closest(&name, BUILTINS.iter().map(|(name, ..)| *name).chain(SETTINGS)) {
        Some(candidate) => format!("did you mean `{candidate}`?"),
        None => "custom rules are types or expressions, such as `Slug` or `Slug::new()`".to_owned(),
    };
    syn::Error::new(ident.span(), format!("unknown validation rule `{name}`; {help}"))
}

fn rule_alternative(name: &str) -> Option<&'static str> {
    Some(match name {
        "min" => "use `min_length`, `min_items` or `min_value`",
        "max" => "use `max_length`, `max_items` or `max_value`",
        "in" => "use `one_of`",
        "not_in" => "use `not_one_of`",
        "nullable" => "declare the field as `Option<T>`",
        "integer" | "numeric" => "declare the field with a numeric type, such as `u32` or `f64`",
        "boolean" => "declare the field as `bool`",
        "array" => "declare the field as a `Vec` or map",
        "unique" | "exists" => "check the database in a custom `ValidationRule`",
        _ => return None,
    })
}

fn closest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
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

fn numeric_literal(input: ParseStream<'_>) -> syn::Result<Expr> {
    let expression: Expr = input.parse()?;
    let value = match &expression {
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => unary.expr.as_ref(),
        value => value,
    };
    if let Expr::Lit(literal) = value {
        match &literal.lit {
            syn::Lit::Int(value) => {
                if value.suffix().is_empty() {
                    let negative = matches!(expression, Expr::Unary(_));
                    let suffix = if negative { "i128" } else { "u128" };
                    let value = LitInt::new(&format!("{}{suffix}", value.base10_digits()), value.span());
                    return syn::parse2(if negative { quote!(-#value) } else { quote!(#value) });
                }
                return Ok(expression);
            }
            syn::Lit::Float(value) if value.base10_parse::<f64>()?.is_finite() => return Ok(expression),
            _ => {}
        }
    }
    Err(syn::Error::new_spanned(expression, "expected a finite numeric literal"))
}

#[derive(Clone, Copy)]
enum Arguments {
    Bare,
    Uuid,
    Pattern,
    DateFormats,
    Count,
    Range,
    Conditional,
    Reference,
    References,
    Choices,
    Values,
    Schemes,
    Number,
    Bounds,
    Places,
}

impl Arguments {
    fn usage(self, name: &str) -> String {
        match self {
            Self::Bare => format!("`{name}` takes no arguments"),
            Self::Uuid => format!("expected `{name}` or `{name} = 7`"),
            Self::Pattern => format!("expected `{name} = r\"...\"`"),
            Self::DateFormats => format!("expected `{name}(\"%Y-%m-%d\", ...)`"),
            Self::Count | Self::Number => format!("expected `{name} = 10`"),
            Self::Range => format!("expected `{name}(2, 4)`"),
            Self::Conditional => format!("expected `{name}(\"other_field\", value)`"),
            Self::Reference => format!("expected `{name}(\"other_field\")`"),
            Self::References => format!("expected `{name}(\"other_field\", ...)`"),
            Self::Choices => format!("expected `{name}(\"value\", ...)`"),
            Self::Values => format!("expected `{name}(value, ...)`"),
            Self::Schemes => format!("expected `{name}` or `{name}(\"https\", ...)`"),
            Self::Bounds => format!("expected `{name}(1, 10)`"),
            Self::Places => format!("expected `{name}(2)` or `{name}(2, 4)`"),
        }
    }

    fn parse(self, ident: &syn::Ident, variant: &syn::Ident, input: ParseStream<'_>) -> syn::Result<TokenStream> {
        let rule = quote!(::laravel::validation::Rule);
        let usage = |span| syn::Error::new(span, self.usage(&ident.to_string()));
        let fix = |error: syn::Error| usage(error.span());
        let assigned = input.peek(Token![=]);
        let listed = input.peek(syn::token::Paren);
        let span = input
            .cursor()
            .group(proc_macro2::Delimiter::Parenthesis)
            .map_or_else(|| input.span(), |(_, group, _)| group.join());
        if !assigned && !listed && matches!(self, Self::Bare | Self::Uuid | Self::Schemes) {
            return Ok(quote!(#rule::#variant));
        }
        if matches!(self, Self::Bare) {
            return Err(usage(span));
        }
        let expects_assignment = matches!(self, Self::Uuid | Self::Pattern | Self::Count | Self::Number);
        if assigned != expects_assignment || (!assigned && !listed) {
            return Err(usage(ident.span()));
        }

        if assigned {
            input.parse::<Token![=]>()?;
            return Ok(match self {
                Self::Uuid => {
                    let version: LitInt = input.parse().map_err(fix)?;
                    let version: u8 = version.base10_parse().map_err(fix)?;
                    if version > 8 {
                        return Err(syn::Error::new(ident.span(), "expected UUID version 0 through 8"));
                    }
                    quote!(#rule::uuid(#version))
                }
                Self::Pattern => {
                    let pattern: LitStr = input.parse().map_err(fix)?;
                    regex::Regex::new(&pattern.value())
                        .map_err(|error| syn::Error::new_spanned(&pattern, error.to_string()))?;
                    quote!({
                        static RULE: ::std::sync::LazyLock<::laravel::validation::Rule> =
                            ::std::sync::LazyLock::new(|| {
                                #rule::#ident(#pattern).expect("validation pattern checked at compile time")
                            });
                        RULE.clone()
                    })
                }
                Self::Count => {
                    let count: LitInt = input.parse().map_err(fix)?;
                    let count: usize = count.base10_parse().map_err(fix)?;
                    quote!(#rule::#variant(#count))
                }
                _ => {
                    let value = numeric_literal(input)?;
                    quote!(#rule::#variant((#value).into()))
                }
            });
        }

        let content;
        syn::parenthesized!(content in input);
        Ok(match self {
            Self::DateFormats | Self::Schemes | Self::Reference | Self::References | Self::Choices => {
                let values: Vec<LitStr> = content
                    .parse_terminated(|input| input.parse::<LitStr>(), Token![,])
                    .map_err(fix)?
                    .into_iter()
                    .collect();
                if values.is_empty() || (matches!(self, Self::Reference) && values.len() != 1) {
                    return Err(usage(span));
                }
                match self {
                    Self::DateFormats => {
                        values.iter().try_for_each(check_date_format)?;
                        quote!(#rule::DateFormat(::std::vec![#(#values.into()),*]))
                    }
                    Self::Schemes => {
                        values.iter().try_for_each(check_scheme)?;
                        quote!(#rule::url([#(#values),*]))
                    }
                    Self::Reference => {
                        check_reference(&values[0])?;
                        let value = &values[0];
                        quote!(#rule::#variant(#value.into()))
                    }
                    Self::References => {
                        values.iter().try_for_each(check_reference)?;
                        quote!(#rule::#variant(::std::vec![#(#values.into()),*]))
                    }
                    _ => quote!(#rule::#variant(::std::vec![#(#values.into()),*])),
                }
            }
            Self::Conditional => {
                let whole = |_| usage(span);
                let other: LitStr = content.parse().map_err(whole)?;
                content.parse::<Token![,]>().map_err(whole)?;
                let value: Expr = content.parse().map_err(whole)?;
                content.parse::<Option<Token![,]>>()?;
                if !content.is_empty() {
                    return Err(usage(span));
                }
                check_reference(&other)?;
                quote!(#rule::#variant { field: #other.into(), value: (#value).into() })
            }
            Self::Values => {
                let values = content.parse_terminated(Expr::parse, Token![,]).map_err(fix)?;
                if values.is_empty() {
                    return Err(usage(span));
                }
                let values = values.iter();
                quote!(#rule::#variant(::std::vec![#((#values).into()),*]))
            }
            Self::Bounds => {
                let bounds: Vec<Expr> = content
                    .parse_terminated(numeric_literal, Token![,])?
                    .into_iter()
                    .collect();
                let [min, max] = bounds.as_slice() else {
                    return Err(usage(span));
                };
                quote!(#rule::between(#min, #max))
            }
            _ => {
                let counts: Vec<usize> = content
                    .parse_terminated(|input| input.parse::<LitInt>()?.base10_parse::<usize>(), Token![,])
                    .map_err(fix)?
                    .into_iter()
                    .collect();
                match (self, counts.as_slice()) {
                    (Self::Places, [places]) => quote!(#rule::decimal(#places)),
                    (Self::Places, [min, max]) if min <= max => quote!(#rule::decimal_between(#min, #max)),
                    (Self::Places, [_, _]) => {
                        return Err(syn::Error::new(
                            span,
                            "expected inclusive decimal bounds with min <= max",
                        ));
                    }
                    (Self::Range, [min, max]) if min <= max => quote!(#rule::#variant(#min, #max)),
                    (Self::Range, [_, _]) => {
                        return Err(syn::Error::new(span, "expected inclusive digit bounds with min <= max"));
                    }
                    _ => return Err(usage(span)),
                }
            }
        })
    }
}

fn check_scheme(scheme: &LitStr) -> syn::Result<()> {
    let value = scheme.value();
    if !value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    {
        return Err(syn::Error::new_spanned(
            scheme,
            "expected a scheme such as `https`, without `://`",
        ));
    }
    Ok(())
}

const SETTINGS: [&str; 4] = ["nested", "each", "label", "messages"];

fn builtin(name: &str) -> Option<(&'static str, Arguments, bool)> {
    BUILTINS
        .iter()
        .find(|(builtin, ..)| *builtin == name)
        .map(|&(_, variant, arguments, implicit)| (variant, arguments, implicit))
}

const BUILTINS: &[(&str, &str, Arguments, bool)] = {
    use Arguments::*;
    &[
        ("bail", "Bail", Bare, false),
        ("required", "Required", Bare, true),
        ("string", "String", Bare, false),
        ("min_value", "MinValue", Number, false),
        ("max_value", "MaxValue", Number, false),
        ("between", "Between", Bounds, false),
        ("decimal", "Decimal", Places, false),
        ("multiple_of", "MultipleOf", Number, false),
        ("gt", "Gt", Reference, false),
        ("gte", "Gte", Reference, false),
        ("lt", "Lt", Reference, false),
        ("lte", "Lte", Reference, false),
        ("date", "Date", Bare, false),
        ("datetime", "DateTime", Bare, false),
        ("timezone", "Timezone", Bare, false),
        ("date_equals", "DateEquals", Reference, false),
        ("date_format", "DateFormat", DateFormats, false),
        ("after", "After", Reference, false),
        ("after_or_equal", "AfterOrEqual", Reference, false),
        ("before", "Before", Reference, false),
        ("before_or_equal", "BeforeOrEqual", Reference, false),
        ("max_length", "MaxLength", Count, false),
        ("min_items", "MinItems", Count, false),
        ("max_items", "MaxItems", Count, false),
        ("list", "List", Bare, false),
        ("allowed_keys", "AllowedKeys", Choices, false),
        ("required_keys", "RequiredKeys", Choices, false),
        ("contains", "Contains", Values, false),
        ("doesnt_contain", "DoesntContain", Values, false),
        ("distinct", "Distinct", Bare, false),
        ("confirmed", "Confirmed", Bare, false),
        ("required_if", "RequiredIf", Conditional, true),
        ("prohibited_if", "ProhibitedIf", Conditional, false),
        ("required_with", "RequiredWith", References, true),
        ("filled", "Filled", Bare, true),
        ("present", "Present", Bare, true),
        ("missing", "Missing", Bare, true),
        ("prohibited", "Prohibited", Bare, false),
        ("accepted", "Accepted", Bare, true),
        ("declined", "Declined", Bare, true),
        ("ascii", "Ascii", Bare, false),
        ("alpha", "Alpha", Bare, false),
        ("alpha_dash", "AlphaDash", Bare, false),
        ("alpha_num", "AlphaNum", Bare, false),
        ("lowercase", "Lowercase", Bare, false),
        ("uppercase", "Uppercase", Bare, false),
        ("email", "Email", Bare, false),
        ("url", "Url", Schemes, false),
        ("hex_color", "HexColor", Bare, false),
        ("ip", "Ip", Bare, false),
        ("ipv4", "Ipv4", Bare, false),
        ("ipv6", "Ipv6", Bare, false),
        ("mac_address", "MacAddress", Bare, false),
        ("json", "Json", Bare, false),
        ("uuid", "Uuid", Uuid, false),
        ("ulid", "Ulid", Bare, false),
        ("regex", "Regex", Pattern, false),
        ("not_regex", "NotRegex", Pattern, false),
        ("base64", "Base64", Bare, false),
        ("min_length", "MinLength", Count, false),
        ("digits", "Digits", Count, false),
        ("min_digits", "MinDigits", Count, false),
        ("max_digits", "MaxDigits", Count, false),
        ("accepted_if", "AcceptedIf", Conditional, true),
        ("declined_if", "DeclinedIf", Conditional, true),
        ("present_if", "PresentIf", Conditional, true),
        ("present_unless", "PresentUnless", Conditional, true),
        ("missing_if", "MissingIf", Conditional, true),
        ("missing_unless", "MissingUnless", Conditional, true),
        ("required_unless", "RequiredUnless", Conditional, true),
        ("prohibited_unless", "ProhibitedUnless", Conditional, false),
        ("required_if_accepted", "RequiredIfAccepted", Reference, true),
        ("required_if_declined", "RequiredIfDeclined", Reference, true),
        ("prohibited_if_accepted", "ProhibitedIfAccepted", Reference, false),
        ("prohibited_if_declined", "ProhibitedIfDeclined", Reference, false),
        ("same", "Same", Reference, false),
        ("different", "Different", Reference, false),
        ("required_with_all", "RequiredWithAll", References, true),
        ("required_without", "RequiredWithout", References, true),
        ("required_without_all", "RequiredWithoutAll", References, true),
        ("present_with", "PresentWith", References, true),
        ("present_with_all", "PresentWithAll", References, true),
        ("missing_with", "MissingWith", References, true),
        ("missing_with_all", "MissingWithAll", References, true),
        ("prohibits", "Prohibits", References, false),
        ("starts_with", "StartsWith", Choices, false),
        ("ends_with", "EndsWith", Choices, false),
        ("doesnt_start_with", "DoesntStartWith", Choices, false),
        ("doesnt_end_with", "DoesntEndWith", Choices, false),
        ("one_of", "OneOf", Choices, false),
        ("not_one_of", "NotOneOf", Choices, false),
        ("digits_between", "DigitsBetween", Range, false),
    ]
};

struct MessageEntry {
    rule: syn::Ident,
    text: LitStr,
}

const DECODING_MESSAGES: [&str; 9] = [
    "array",
    "integer",
    "between",
    "numeric",
    "finite",
    "boolean",
    "character",
    "selected",
    "invalid",
];

impl Parse for MessageEntry {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let rule = input.call(syn::Ident::parse_any)?;
        let name = rule.to_string();
        let rules = BUILTINS
            .iter()
            .map(|(name, ..)| *name)
            .filter(|name| *name != "bail")
            .chain(DECODING_MESSAGES);
        if !rules.clone().any(|known| known == name) {
            let help = closest(&name, rules).map_or_else(String::new, |known| format!("; did you mean `{known}`?"));
            return Err(syn::Error::new_spanned(
                rule,
                format!("unknown validation message `{name}`{help}"),
            ));
        }
        let usage = |span| syn::Error::new(span, format!("expected `{name} = \"...\"`"));
        input.parse::<Token![=]>().map_err(|_| usage(rule.span()))?;
        let text = input.parse().map_err(|error: syn::Error| usage(error.span()))?;
        Ok(Self { rule, text })
    }
}

#[derive(Default)]
struct ParsedRules {
    rules: Vec<TokenStream>,
    builtins: std::collections::HashSet<String>,
    required_position: usize,
    nested: bool,
    each: Option<Option<Vec<Entry>>>,
    label: Option<LitStr>,
    messages: Vec<MessageEntry>,
}

impl ParsedRules {
    fn presentation(&self, name: &str, item: bool) -> TokenStream {
        let label_method = if item { quote!(item_label) } else { quote!(label) };
        let message_method = if item { quote!(item_message) } else { quote!(message) };
        let label = self.label.as_ref().map(|label| quote!(.#label_method(#name, #label)));
        let messages = self.messages.iter().map(|message| {
            let rule = message.rule.to_string();
            let text = &message.text;
            quote!(.#message_method(#name, #rule, #text))
        });
        quote!(#label #(#messages)*)
    }

    fn with_entries(mut self, entries: impl IntoIterator<Item = Entry>) -> syn::Result<Self> {
        self.extend(entries)?;
        Ok(self)
    }

    fn extend(&mut self, entries: impl IntoIterator<Item = Entry>) -> syn::Result<()> {
        for entry in entries {
            match entry {
                Entry::Builtin(name, tokens, implicit) => {
                    let repeated = matches!(
                        builtin(&name.to_string()),
                        Some((_, Arguments::Conditional | Arguments::References, _))
                    );
                    if !self.builtins.insert(name.to_string()) && !repeated {
                        return Err(syn::Error::new_spanned(name, "duplicate validation rule"));
                    }
                    self.rules.push(tokens);
                    if implicit {
                        self.required_position = self.rules.len();
                    }
                }
                Entry::Nested(span) => {
                    if self.nested {
                        return Err(syn::Error::new(span, "duplicate nested rule"));
                    }
                    self.nested = true;
                }
                Entry::Custom(expression) => self
                    .rules
                    .push(quote!(::laravel::validation::Rule::custom(#expression))),
                Entry::Label(label) => {
                    if self.label.is_some() {
                        return Err(syn::Error::new_spanned(label, "duplicate validation label"));
                    }
                    self.label = Some(label);
                }
                Entry::Messages(messages) => {
                    for message in messages {
                        if self.messages.iter().any(|existing| existing.rule == message.rule) {
                            return Err(syn::Error::new_spanned(message.rule, "duplicate validation message"));
                        }
                        self.messages.push(message);
                    }
                }
                Entry::Each(span, entries) => {
                    if self.each.is_some() {
                        return Err(syn::Error::new(span, "duplicate each rule"));
                    }
                    self.each = Some(entries);
                }
            }
        }
        Ok(())
    }

    fn infer_string(&mut self, ty: &Type) {
        let Type::Path(path) = ty else { return };
        let Some(segment) = path.path.segments.last() else {
            return;
        };

        if segment.ident == "Password" {
            self.rules.insert(
                self.required_position,
                quote!(::laravel::validation::Rule::custom(
                    ::laravel::validation::__PasswordType
                )),
            );
        } else if segment.ident == "String" && !self.builtins.contains("string") {
            self.rules.insert(
                self.required_position,
                quote!(::laravel::validation::Rule::custom(::laravel::validation::__StringType)),
            );
        }
    }
}

fn check_date_format(format: &LitStr) -> syn::Result<()> {
    let value = format.value();
    let check = || -> Result<(), jiff::Error> {
        let sample = jiff::fmt::strtime::format(&value, jiff::Timestamp::UNIX_EPOCH)?;
        let parsed = jiff::fmt::strtime::BrokenDownTime::parse(&value, &sample)?;
        let has_date = parsed.year().is_some()
            || parsed.iso_week_year().is_some()
            || parsed.month().is_some()
            || parsed.day().is_some()
            || parsed.day_of_year().is_some()
            || parsed.iso_week().is_some()
            || parsed.weekday().is_some();
        if !has_date && parsed.hour().is_none() {
            return Err(jiff::Error::from_args(format_args!(
                "expected a complete date or a time with an hour"
            )));
        }
        let time = parsed.to_time()?;
        let mut normalized = if has_date {
            jiff::fmt::strtime::BrokenDownTime::from(jiff::civil::DateTime::from_parts(parsed.to_date()?, time))
        } else {
            jiff::fmt::strtime::BrokenDownTime::from(time)
        };
        normalized.set_offset(parsed.offset());
        if has_date && parsed.offset().is_some() {
            parsed.to_timestamp()?;
        }
        if normalized.to_string(&value)? != sample {
            return Err(jiff::Error::from_args(format_args!(
                "date format cannot reproduce its parsed text"
            )));
        }
        Ok(())
    };
    check().map_err(|error| syn::Error::new_spanned(format, error.to_string()))
}

fn check_reference(name: &LitStr) -> syn::Result<()> {
    let value = name.value();
    if value
        .split('.')
        .any(|segment| segment.is_empty() || segment.contains('*'))
    {
        return Err(syn::Error::new_spanned(
            name,
            "use a concrete input path relative to the current object",
        ));
    }
    Ok(())
}

fn add_bound(ty: &Type, name: &syn::Ident, generics: &mut syn::Generics) {
    if depends_on_generics(ty, generics)
        && !contains(quote!(#ty), name)
        && !contains(quote!(#ty), &syn::Ident::new("Self", proc_macro2::Span::call_site()))
    {
        generics
            .make_where_clause()
            .predicates
            .push(syn::parse_quote!(#ty: ::laravel::validation::Validate));
    }
}

fn contains(tokens: TokenStream, ident: &syn::Ident) -> bool {
    tokens.into_iter().any(|token| match token {
        proc_macro2::TokenTree::Ident(value) => value == *ident,
        proc_macro2::TokenTree::Group(group) => contains(group.stream(), ident),
        _ => false,
    })
}

fn depends_on_generics(ty: &Type, generics: &syn::Generics) -> bool {
    generics.params.iter().any(|parameter| match parameter {
        syn::GenericParam::Type(parameter) => contains(quote!(#ty), &parameter.ident),
        syn::GenericParam::Const(parameter) => contains(quote!(#ty), &parameter.ident),
        syn::GenericParam::Lifetime(_) => false,
    })
}

fn list_item(ty: &Type) -> Option<&Type> {
    if let Type::Path(path) = ty
        && let Some(segment) = path.path.segments.last()
        && segment.ident == "Vec"
        && let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments
        && let Some(syn::GenericArgument::Type(ty)) = arguments.args.first()
    {
        return Some(ty);
    }
    None
}

fn names(attrs: &[Attribute]) -> syn::Result<Names> {
    let mut names = Names::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
                let mut value = None;
                if meta.input.peek(Token![=]) {
                    value = Some(meta.value()?.parse::<LitStr>()?);
                } else {
                    meta.parse_nested_meta(|meta| {
                        let text = meta.value()?.parse::<LitStr>()?;
                        if meta.path.is_ident("deserialize") {
                            value = Some(text);
                        }
                        Ok(())
                    })?;
                }
                if let Some(value) = value {
                    if meta.path.is_ident("rename") {
                        names.rename = Some(value.value());
                    } else {
                        names.rename_all = Some(value);
                    }
                }
            } else if meta.path.is_ident("alias") {
                names.aliases.push(meta.value()?.parse::<LitStr>()?.value());
            } else if meta.path.is_ident("skip") || meta.path.is_ident("skip_deserializing") {
                names.skip = true;
            } else if ["flatten", "deserialize_with", "with", "from", "try_from", "transparent"]
                .iter()
                .any(|name| meta.path.is_ident(name))
            {
                return Err(meta.error(
                    "`Validate` can't infer input rules for this serde transformation; implement `Validate` manually",
                ));
            } else if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|meta| {
                    let _: Expr = meta.value()?.parse()?;
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }
    Ok(names)
}

fn rename(name: &str, case: Option<&LitStr>) -> syn::Result<String> {
    let Some(case) = case else {
        return Ok(name.to_owned());
    };
    let pascal = || {
        name.split('_')
            .map(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect::<String>()
    };
    Ok(match case.value().as_str() {
        "snake_case" | "lowercase" => name.to_owned(),
        "UPPERCASE" => name.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let value = pascal();
            let mut chars = value.chars();
            chars
                .next()
                .map(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
        "SCREAMING_SNAKE_CASE" => name.to_ascii_uppercase(),
        "kebab-case" => name.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => name.to_ascii_uppercase().replace('_', "-"),
        _ => {
            return Err(syn::Error::new(case.span(), "unsupported serde rename_all convention"));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_rules_are_paths_and_expressions_including_names_starting_with_builtins() {
        let result = expand(syn::parse_quote!(
            struct Input {
                #[validate(ascii::Identifier, Slug, slug(50), rules::slug, Slug::new().max_length(5), unique("users"))]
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
            "Rule :: custom (unique (\"users\"))",
        ] {
            assert!(result.contains(expected), "{expected}");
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
                "unknown validation rule `requird`; did you mean `required`?",
            ),
            (
                quote!(#[validate(emial)]),
                "unknown validation rule `emial`; did you mean `email`?",
            ),
            (
                quote!(#[validate(max_lenght = 10)]),
                "unknown validation rule `max_lenght`; did you mean `max_length`?",
            ),
            (
                quote!(#[validate(min = 3)]),
                "unknown validation rule `min`; use `min_length`, `min_items` or `min_value`",
            ),
            (
                quote!(#[validate(in("a"))]),
                "unknown validation rule `in`; use `one_of`",
            ),
            (
                quote!(#[validate(nullable)]),
                "unknown validation rule `nullable`; declare the field as `Option<T>`",
            ),
            (
                quote!(#[validate(unique)]),
                "unknown validation rule `unique`; check the database in a custom `ValidationRule`",
            ),
            (
                quote!(#[validate(foo)]),
                "unknown validation rule `foo`; custom rules are types or expressions, such as `Slug` or `Slug::new()`",
            ),
            (
                quote!(#[validate(Slug = 3)]),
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
    fn date_formats_are_checked_at_compile_time_and_date_references_reject_wildcards() {
        let result = expand(syn::parse_quote!(
            struct Input {
                #[validate(timezone)]
                zone: String,
                #[validate(date_equals("starts_at"))]
                ends_at: String,
                #[validate(
                    date_format("%d/%m/%Y", "%Y-%m-%dT%H:%M", "%H:%M",),
                    messages(date_format = "Use :format.")
                )]
                text: String,
                #[validate(each(timezone, date_equals("date"), date_format("%F")))]
                values: Vec<String>,
            }
        ))
        .unwrap()
        .to_string();
        assert!(result.contains("Rule :: Timezone"));
        assert!(result.contains("Rule :: DateEquals"));
        assert!(result.contains("Rule :: DateFormat"));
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
            "Rule :: List",
            "Rule :: AllowedKeys",
            "Rule :: RequiredKeys",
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
        assert!(result.contains("Rule :: Contains"));
        assert!(result.contains("Rule :: DoesntContain"));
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
        for input in [
            quote!(
                struct Input {
                    #[validate(accepted, accepted)]
                    value: bool,
                }
            ),
            quote!(
                struct Input {
                    #[validate(present_with())]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(missing_if("items.*.name", "x"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(same("other", "another"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(gt(1))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(date("Y-m-d"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(datetime("rfc3339"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(decimal())]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(decimal(4, 2))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(decimal(1, 2, 3))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(decimal(-1))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(multiple_of = "0.01")]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(after(""))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(after_or_equal("entries.*.starts_on"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(before(2024))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(before_or_equal("first", "second"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(gte("items.*.minimum"))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(lt())]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(lte("first", "second"))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(min_value = "1")]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(max_value = true)]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(min_value = 1e400)]
                    value: f64,
                }
            ),
            quote!(
                struct Input {
                    #[validate(between(1))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(between(1, 2, 3))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(between("1", 2))]
                    value: u32,
                }
            ),
            quote!(
                struct Input {
                    #[validate(url())]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(url(""))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(url("https://"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(url("1http"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(url("http", "http scheme"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(email("dns"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(one_of())]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(digits_between(4, 2))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(min_length = -1)]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(present_if("other", "a", "b"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(one_of = "a", one_of = "b"))]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(bail, bail)]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(bail, bail))]
                    names: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(bail = "No."))]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(label = "a", label = "b")]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(required = "a", required = "b"))]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(unknown = "a"))]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(required = 3))]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(label = "a")]
                    #[validate(label = "b")]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(messages(required = "a"))]
                    #[validate(messages(required = "b"))]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(messages(typo = "a")))]
                    tags: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(label = "a", label = "b"))]
                    tags: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[serde(skip)]
                    #[validate(label = "a")]
                    name: String,
                }
            ),
            quote!(
                enum Input {
                    One,
                }
            ),
            quote!(
                struct Input(String);
            ),
            quote!(
                struct Input {
                    #[validate(email = 3)]
                    email: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(required, required)]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(max_length = -1)]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each)]
                    value: String,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each, each)]
                    values: Vec<Item>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(required, required))]
                    values: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(each))]
                    values: Vec<Vec<String>>,
                }
            ),
            quote!(
                struct Input {
                    #[serde(skip)]
                    #[validate(each)]
                    values: Vec<Item>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(nested, each)]
                    values: Vec<Item>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(nested, nested)]
                    value: Item,
                }
            ),
            quote!(
                struct Input {
                    #[validate]
                    #[validate]
                    value: Item,
                }
            ),
            quote!(
                struct Input {
                    #[validate]
                    #[validate(nested)]
                    value: Item,
                }
            ),
            quote!(
                struct Input {
                    #[validate]
                    #[validate(each)]
                    values: Vec<Item>,
                }
            ),
            quote!(
                struct Input {
                    #[serde(skip)]
                    #[validate]
                    value: Item,
                }
            ),
            quote!(
                struct Input {
                    #[validate(each(nested))]
                    values: Vec<Item>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(required_if("mode"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(required_if("mode", "a", "b"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(required_with())]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(required_with("items.*.name"))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(min_items = -1)]
                    values: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[validate(distinct, distinct)]
                    values: Vec<String>,
                }
            ),
            quote!(
                struct Input {
                    #[serde(skip)]
                    #[validate(nested)]
                    value: Item,
                }
            ),
            quote!(
                struct Input {
                    #[serde(flatten)]
                    fields: Fields,
                }
            ),
            quote!(
                struct Input {
                    #[serde(deserialize_with = "custom")]
                    name: String,
                }
            ),
            quote!(
                struct Input {
                    #[serde(skip)]
                    #[validate(required)]
                    name: String,
                }
            ),
        ] {
            assert!(expand(syn::parse2(input).unwrap()).is_err());
        }
    }
}

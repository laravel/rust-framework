use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, LitInt, LitStr, Token, Type};

#[derive(Default)]
struct Names {
    rename: Option<String>,
    rename_all: Option<String>,
    aliases: Vec<String>,
    skip: bool,
}

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    if let Some(attr) = input.attrs.iter().find(|attr| attr.path().is_ident("validate")) {
        return Err(syn::Error::new_spanned(attr, "validation rules belong on input fields"));
    }
    let container = names(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input,
            "Validate requires a struct with named fields",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            &input,
            "Validate requires a struct with named fields",
        ));
    };
    let mut declarations = Vec::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        let (nullable, ty) = inner(&field.ty);
        let mut parsed = ParsedRules::default();
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
            if matches!(&attr.meta, syn::Meta::Path(_)) {
                let entry = if list_item(ty).is_some() {
                    Entry::Each(None)
                } else {
                    Entry::Nested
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
            None => rename(&original, container.rename_all.as_deref())?,
        };
        if field_name.contains('.') || names_field.aliases.iter().any(|alias| alias.contains('.')) {
            return Err(syn::Error::new_spanned(
                field,
                "literal dotted input names are not supported by Validate",
            ));
        }
        parsed.infer_string(ty);
        if parsed.nested && parsed.each.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "use nested for an object or each for a list, not both",
            ));
        }
        let nested = if parsed.nested {
            add_bound(ty, &input.ident, &mut input.generics);
            quote!(.nested::<#ty>(#field_name))
        } else {
            quote!()
        };
        let each = if let Some(entries) = parsed.each.take() {
            let item = list_item(ty).ok_or_else(|| syn::Error::new_spanned(field, "each requires a Vec field"))?;
            let (nullable_item, item) = inner(item);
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
                            "use a validated item struct for nested each rules",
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
        }
    })
}

enum Entry {
    Builtin(syn::Ident, TokenStream, bool),
    Nested,
    Custom(Expr),
    Each(Option<Vec<Entry>>),
    Label(LitStr),
    Messages(Vec<MessageEntry>),
}

impl syn::parse::Parse for Entry {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let lookahead = input.fork();
        if let Ok(ident) = lookahead.call(syn::Ident::parse_any) {
            if !lookahead.peek(Token![::])
                && let Some((variant, kind, implicit)) = builtin(&ident.to_string())
            {
                let ident = input.call(syn::Ident::parse_any)?;
                let variant = syn::Ident::new(variant, ident.span());
                let tokens = match kind {
                    Arguments::Bare => quote!(::laravel::validation::Rule::#variant),
                    Arguments::Uuid => {
                        if input.peek(Token![=]) {
                            let _: Token![=] = input.parse()?;
                            let version: LitInt = input.parse()?;
                            let version: u8 = version.base10_parse()?;
                            if version > 8 {
                                return Err(syn::Error::new(ident.span(), "expected UUID version 0 through 8"));
                            }
                            quote!(::laravel::validation::Rule::uuid(#version))
                        } else {
                            quote!(::laravel::validation::Rule::#variant)
                        }
                    }
                    Arguments::Pattern => {
                        let _: Token![=] = input.parse()?;
                        let pattern: LitStr = input.parse()?;
                        regex::Regex::new(&pattern.value())
                            .map_err(|error| syn::Error::new_spanned(&pattern, error.to_string()))?;
                        let constructor = syn::Ident::new(&ident.to_string(), ident.span());
                        quote!({
                            static RULE: ::std::sync::LazyLock<::laravel::validation::Rule> =
                                ::std::sync::LazyLock::new(|| {
                                    ::laravel::validation::Rule::#constructor(#pattern)
                                        .expect("validation pattern checked at compile time")
                                });
                            RULE.clone()
                        })
                    }
                    Arguments::DateFormats => {
                        let content;
                        syn::parenthesized!(content in input);
                        let formats = content.parse_terminated(|input| input.parse::<LitStr>(), Token![,])?;
                        if formats.is_empty() {
                            return Err(content.error("expected at least one date format"));
                        }
                        for format in &formats {
                            check_date_format(format)?;
                        }
                        let formats: Vec<_> = formats.iter().collect();
                        quote!(::laravel::validation::Rule::DateFormat(vec![#(#formats.into()),*]))
                    }
                    Arguments::Schemes => {
                        if input.peek(syn::token::Paren) {
                            let content;
                            syn::parenthesized!(content in input);
                            let schemes = content.parse_terminated(|input| input.parse::<LitStr>(), Token![,])?;
                            if schemes.is_empty() {
                                return Err(content.error("expected at least one URL scheme"));
                            }
                            for scheme in &schemes {
                                let value = scheme.value();
                                if !value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                                    || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
                                {
                                    return Err(syn::Error::new_spanned(
                                        scheme,
                                        "expected a scheme such as https, without ://",
                                    ));
                                }
                            }
                            let schemes: Vec<_> = schemes.iter().collect();
                            quote!(::laravel::validation::Rule::url([#(#schemes),*]))
                        } else {
                            quote!(::laravel::validation::Rule::#variant)
                        }
                    }
                    Arguments::Number => {
                        let _: Token![=] = input.parse()?;
                        let value = numeric_literal(input)?;
                        quote!(::laravel::validation::Rule::#variant((#value).into()))
                    }
                    Arguments::Bounds => {
                        let content;
                        syn::parenthesized!(content in input);
                        let min = numeric_literal(&content)?;
                        let _: Token![,] = content.parse()?;
                        let max = numeric_literal(&content)?;
                        if content.peek(Token![,]) {
                            let _: Token![,] = content.parse()?;
                        }
                        if !content.is_empty() {
                            return Err(content.error("expected two numeric bounds"));
                        }
                        quote!(::laravel::validation::Rule::between(#min, #max))
                    }
                    Arguments::Count => {
                        let _: Token![=] = input.parse()?;
                        let count: LitInt = input.parse()?;
                        let count: usize = count.base10_parse()?;
                        quote!(::laravel::validation::Rule::#variant(#count))
                    }
                    Arguments::Range => {
                        let content;
                        syn::parenthesized!(content in input);
                        let min: LitInt = content.parse()?;
                        let _: Token![,] = content.parse()?;
                        let max: LitInt = content.parse()?;
                        let min: usize = min.base10_parse()?;
                        let max: usize = max.base10_parse()?;
                        if content.peek(Token![,]) {
                            let _: Token![,] = content.parse()?;
                        }
                        if !content.is_empty() || min > max {
                            return Err(content.error("expected inclusive digit bounds with min <= max"));
                        }
                        quote!(::laravel::validation::Rule::#variant(#min, #max))
                    }
                    Arguments::Places => {
                        let content;
                        syn::parenthesized!(content in input);
                        let counts = content.parse_terminated(|input| input.parse::<LitInt>(), Token![,])?;
                        if !(1..=2).contains(&counts.len()) {
                            return Err(content.error("expected one decimal count or two inclusive bounds"));
                        }
                        let min: usize = counts[0].base10_parse()?;
                        if counts.len() == 1 {
                            quote!(::laravel::validation::Rule::decimal(#min))
                        } else {
                            let max: usize = counts[1].base10_parse()?;
                            if min > max {
                                return Err(content.error("expected inclusive decimal bounds with min <= max"));
                            }
                            quote!(::laravel::validation::Rule::decimal_between(#min, #max))
                        }
                    }
                    Arguments::Values => {
                        let content;
                        syn::parenthesized!(content in input);
                        let values = content.parse_terminated(|input| input.parse::<Expr>(), Token![,])?;
                        if values.is_empty() {
                            return Err(content.error("expected at least one value"));
                        }
                        let values: Vec<_> = values.iter().collect();
                        quote!(::laravel::validation::Rule::#variant(vec![#((#values).into()),*]))
                    }
                    Arguments::References | Arguments::Choices | Arguments::Reference => {
                        let content;
                        syn::parenthesized!(content in input);
                        let values = content.parse_terminated(|input| input.parse::<LitStr>(), Token![,])?;
                        if values.is_empty() {
                            return Err(content.error("expected at least one value"));
                        }
                        if matches!(kind, Arguments::Reference) && values.len() != 1 {
                            return Err(content.error("expected one field reference"));
                        }
                        if !matches!(kind, Arguments::Choices) {
                            for value in &values {
                                check_reference(value)?;
                            }
                        }
                        let values: Vec<_> = values.iter().collect();
                        if matches!(kind, Arguments::Reference) {
                            let value = values[0];
                            quote!(::laravel::validation::Rule::#variant(#value.into()))
                        } else {
                            quote!(::laravel::validation::Rule::#variant(vec![#(#values.into()),*]))
                        }
                    }
                    Arguments::Conditional => {
                        let content;
                        syn::parenthesized!(content in input);
                        let other: LitStr = content.parse()?;
                        check_reference(&other)?;
                        let _: Token![,] = content.parse()?;
                        let value: Expr = content.parse()?;
                        if content.peek(Token![,]) {
                            let _: Token![,] = content.parse()?;
                        }
                        if !content.is_empty() {
                            return Err(content.error("expected one comparison value"));
                        }
                        quote!(::laravel::validation::Rule::#variant { field: #other.into(), value: (#value).into() })
                    }
                };
                return Ok(Self::Builtin(ident, tokens, implicit));
            }
            let bare = lookahead.is_empty() || lookahead.peek(Token![,]);
            match ident.to_string().as_str() {
                "nested" if bare => {
                    let _: syn::Ident = input.parse()?;
                    return Ok(Self::Nested);
                }
                "label" if lookahead.peek(Token![=]) => {
                    let _: syn::Ident = input.parse()?;
                    let _: Token![=] = input.parse()?;
                    return Ok(Self::Label(input.parse()?));
                }
                "messages" if lookahead.peek(syn::token::Paren) => {
                    let _: syn::Ident = input.parse()?;
                    let content;
                    syn::parenthesized!(content in input);
                    let messages = content.parse_terminated(MessageEntry::parse, Token![,])?;
                    return Ok(Self::Messages(messages.into_iter().collect()));
                }
                "each" if bare || lookahead.peek(syn::token::Paren) => {
                    let _: syn::Ident = input.parse()?;
                    if bare {
                        return Ok(Self::Each(None));
                    }
                    let content;
                    syn::parenthesized!(content in input);
                    let entries = content.parse_terminated(Entry::parse, Token![,])?;
                    return Ok(Self::Each(Some(entries.into_iter().collect())));
                }
                _ => {}
            }
        }
        let expression: Expr = input.parse()?;
        if matches!(expression, Expr::Assign(_)) {
            return Err(syn::Error::new_spanned(
                expression,
                "custom rules must be Rust expressions, such as Slug::new()",
            ));
        }
        Ok(Self::Custom(expression))
    }
}

fn numeric_literal(input: syn::parse::ParseStream<'_>) -> syn::Result<Expr> {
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

fn builtin(name: &str) -> Option<(&'static str, Arguments, bool)> {
    use Arguments::*;
    Some(match name {
        "bail" => ("Bail", Bare, false),
        "required" => ("Required", Bare, true),
        "string" => ("String", Bare, false),
        "min_value" => ("MinValue", Number, false),
        "max_value" => ("MaxValue", Number, false),
        "between" => ("Between", Bounds, false),
        "decimal" => ("Decimal", Places, false),
        "multiple_of" => ("MultipleOf", Number, false),
        "gt" => ("Gt", Reference, false),
        "gte" => ("Gte", Reference, false),
        "lt" => ("Lt", Reference, false),
        "lte" => ("Lte", Reference, false),
        "date" => ("Date", Bare, false),
        "datetime" => ("DateTime", Bare, false),
        "timezone" => ("Timezone", Bare, false),
        "date_equals" => ("DateEquals", Reference, false),
        "date_format" => ("DateFormat", DateFormats, false),
        "after" => ("After", Reference, false),
        "after_or_equal" => ("AfterOrEqual", Reference, false),
        "before" => ("Before", Reference, false),
        "before_or_equal" => ("BeforeOrEqual", Reference, false),
        "max_length" => ("MaxLength", Count, false),
        "min_items" => ("MinItems", Count, false),
        "max_items" => ("MaxItems", Count, false),
        "list" => ("List", Bare, false),
        "allowed_keys" => ("AllowedKeys", Choices, false),
        "required_keys" => ("RequiredKeys", Choices, false),
        "contains" => ("Contains", Values, false),
        "doesnt_contain" => ("DoesntContain", Values, false),
        "distinct" => ("Distinct", Bare, false),
        "confirmed" => ("Confirmed", Bare, false),
        "required_if" => ("RequiredIf", Conditional, true),
        "prohibited_if" => ("ProhibitedIf", Conditional, false),
        "required_with" => ("RequiredWith", References, true),
        "filled" => ("Filled", Bare, true),
        "present" => ("Present", Bare, true),
        "missing" => ("Missing", Bare, true),
        "prohibited" => ("Prohibited", Bare, false),
        "accepted" => ("Accepted", Bare, true),
        "declined" => ("Declined", Bare, true),
        "ascii" => ("Ascii", Bare, false),
        "alpha" => ("Alpha", Bare, false),
        "alpha_dash" => ("AlphaDash", Bare, false),
        "alpha_num" => ("AlphaNum", Bare, false),
        "lowercase" => ("Lowercase", Bare, false),
        "uppercase" => ("Uppercase", Bare, false),
        "email" => ("Email", Bare, false),
        "url" => ("Url", Schemes, false),
        "hex_color" => ("HexColor", Bare, false),
        "ip" => ("Ip", Bare, false),
        "ipv4" => ("Ipv4", Bare, false),
        "ipv6" => ("Ipv6", Bare, false),
        "mac_address" => ("MacAddress", Bare, false),
        "json" => ("Json", Bare, false),
        "uuid" => ("Uuid", Uuid, false),
        "ulid" => ("Ulid", Bare, false),
        "regex" => ("Regex", Pattern, false),
        "not_regex" => ("NotRegex", Pattern, false),
        "base64" => ("Base64", Bare, false),
        "min_length" => ("MinLength", Count, false),
        "digits" => ("Digits", Count, false),
        "min_digits" => ("MinDigits", Count, false),
        "max_digits" => ("MaxDigits", Count, false),
        "accepted_if" => ("AcceptedIf", Conditional, true),
        "declined_if" => ("DeclinedIf", Conditional, true),
        "present_if" => ("PresentIf", Conditional, true),
        "present_unless" => ("PresentUnless", Conditional, true),
        "missing_if" => ("MissingIf", Conditional, true),
        "missing_unless" => ("MissingUnless", Conditional, true),
        "required_unless" => ("RequiredUnless", Conditional, true),
        "prohibited_unless" => ("ProhibitedUnless", Conditional, false),
        "required_if_accepted" => ("RequiredIfAccepted", Reference, true),
        "required_if_declined" => ("RequiredIfDeclined", Reference, true),
        "prohibited_if_accepted" => ("ProhibitedIfAccepted", Reference, false),
        "prohibited_if_declined" => ("ProhibitedIfDeclined", Reference, false),
        "same" => ("Same", Reference, false),
        "different" => ("Different", Reference, false),
        "required_with_all" => ("RequiredWithAll", References, true),
        "required_without" => ("RequiredWithout", References, true),
        "required_without_all" => ("RequiredWithoutAll", References, true),
        "present_with" => ("PresentWith", References, true),
        "present_with_all" => ("PresentWithAll", References, true),
        "missing_with" => ("MissingWith", References, true),
        "missing_with_all" => ("MissingWithAll", References, true),
        "prohibits" => ("Prohibits", References, false),
        "starts_with" => ("StartsWith", Choices, false),
        "ends_with" => ("EndsWith", Choices, false),
        "doesnt_start_with" => ("DoesntStartWith", Choices, false),
        "doesnt_end_with" => ("DoesntEndWith", Choices, false),
        "one_of" => ("OneOf", Choices, false),
        "not_one_of" => ("NotOneOf", Choices, false),
        "digits_between" => ("DigitsBetween", Range, false),
        _ => return None,
    })
}

struct MessageEntry {
    rule: syn::Ident,
    text: LitStr,
}

impl syn::parse::Parse for MessageEntry {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let rule = input.call(syn::Ident::parse_any)?;
        let name = rule.to_string();
        if name == "bail"
            || (builtin(&name).is_none()
                && !matches!(
                    name.as_str(),
                    "array"
                        | "integer"
                        | "between"
                        | "numeric"
                        | "finite"
                        | "boolean"
                        | "character"
                        | "selected"
                        | "invalid"
                ))
        {
            return Err(syn::Error::new_spanned(rule, "unknown built-in validation message"));
        }
        let _: Token![=] = input.parse()?;
        Ok(Self {
            rule,
            text: input.parse()?,
        })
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
                Entry::Nested => unique(&mut self.nested, "nested")?,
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
                Entry::Each(entries) => {
                    if self.each.is_some() {
                        return Err(syn::Error::new(proc_macro2::Span::call_site(), "duplicate each rule"));
                    }
                    self.each = Some(entries);
                }
            }
        }
        Ok(())
    }

    fn infer_string(&mut self, ty: &Type) {
        if matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "String"))
            && !self.builtins.contains("string")
        {
            self.rules
                .insert(self.required_position, quote!(::laravel::validation::Rule::String));
        }
    }
}

fn unique(seen: &mut bool, name: &str) -> syn::Result<()> {
    if *seen {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!("duplicate {name} rule"),
        ));
    }
    *seen = true;
    Ok(())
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

fn inner(ty: &Type) -> (bool, &Type) {
    if let Type::Path(path) = ty
        && let Some(segment) = path.path.segments.last()
        && segment.ident == "Option"
        && let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments
        && let Some(syn::GenericArgument::Type(ty)) = arguments.args.first()
    {
        return (true, ty);
    }
    (false, ty)
}

fn names(attrs: &[Attribute]) -> syn::Result<Names> {
    let mut names = Names::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
                let mut value = None;
                if meta.input.peek(Token![=]) {
                    value = Some(meta.value()?.parse::<LitStr>()?.value());
                } else {
                    meta.parse_nested_meta(|meta| {
                        let text = meta.value()?.parse::<LitStr>()?.value();
                        if meta.path.is_ident("deserialize") {
                            value = Some(text);
                        }
                        Ok(())
                    })?;
                }
                if meta.path.is_ident("rename") {
                    names.rename = value;
                } else {
                    names.rename_all = value;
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
                    "Validate cannot infer input rules for this serde transformation; implement Validate manually",
                ));
            } else if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                // Serde's bound syntax doesn't change the submitted field names.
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

fn rename(name: &str, case: Option<&str>) -> syn::Result<String> {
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
    Ok(match case {
        None | Some("snake_case") | Some("lowercase") => name.to_owned(),
        Some("UPPERCASE") => name.to_ascii_uppercase(),
        Some("PascalCase") => pascal(),
        Some("camelCase") => {
            let value = pascal();
            let mut chars = value.chars();
            chars
                .next()
                .map(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
        Some("SCREAMING_SNAKE_CASE") => name.to_ascii_uppercase(),
        Some("kebab-case") => name.replace('_', "-"),
        Some("SCREAMING-KEBAB-CASE") => name.to_ascii_uppercase().replace('_', "-"),
        Some(_) => {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "unsupported serde rename_all convention",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_rule_paths_can_start_with_a_builtin_name() {
        let result = expand(syn::parse_quote!(
            struct Input {
                #[validate(ascii::Identifier)]
                name: String,
            }
        ))
        .unwrap()
        .to_string();
        assert!(result.contains("Rule :: custom (ascii :: Identifier)"));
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

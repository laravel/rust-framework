//! `impl TypeScript` for a type, following its Serde attributes so the TypeScript type matches the
//! JSON that Serde reads or writes. `#[derive(Wayfinder)]` and the macros that describe their
//! types for `wayfinder:generate`, such as `#[model]`, share it.

use proc_macro2::{Ident, TokenStream};
use quote::quote;
use syn::ext::IdentExt as _;
use syn::{
    Attribute, Data, DataEnum, DeriveInput, Expr, ExprLit, Fields, GenericParam, ItemStruct, Lit, LitStr, Meta, Type,
    parse_quote,
};

use crate::{option_inner, sometimes_inner};

/// What a type's TypeScript describes.
#[derive(Default)]
pub struct Options {
    /// The type is request input, which Serde deserializes: fields that may be left out, such as
    /// an `Option` or a field with `#[serde(default)]`, are optional.
    pub input: bool,
    /// Model relation fields, which the JSON has only when they're loaded, by their idents.
    pub relations: Vec<Ident>,
    /// More items to expand when the `wayfinder` feature is on, such as the handler arguments
    /// the type registers.
    pub extra: TokenStream,
    /// The struct's `#[wayfinder(..)]` attributes, which an attribute macro took off its item with
    /// [`take`].
    pub attrs: Vec<Attribute>,
    /// The fields marked `#[wayfinder(ignore)]`, which an attribute macro took off its item with
    /// [`take`].
    pub ignored: Vec<Ident>,
}

/// Take the `#[wayfinder(..)]` attributes off a struct and its fields, as an attribute macro must
/// before it emits the struct, since no derive on it declares them.
///
/// # Errors
///
/// Fails for a field's `#[wayfinder(..)]` that isn't `ignore`.
pub fn take(item: &mut ItemStruct) -> syn::Result<Options> {
    let wayfinder = |attr: &Attribute| attr.path().is_ident("wayfinder");
    let mut options = Options {
        attrs: item.attrs.iter().filter(|attr| wayfinder(attr)).cloned().collect(),
        ..Options::default()
    };
    item.attrs.retain(|attr| !wayfinder(attr));
    for field in &mut item.fields {
        if Wayfinder::of(&field.attrs, false)?.ignore
            && let Some(ident) = &field.ident
        {
            options.ignored.push(ident.clone());
        }
        field.attrs.retain(|attr| !wayfinder(attr));
    }
    Ok(options)
}

/// Whether one of the item's derives already describes it for `wayfinder:generate`, such as
/// `db::Json` on a struct that is also request input, so an attribute macro on it mustn't again.
#[must_use]
pub fn derived(attrs: &[Attribute]) -> bool {
    attrs.iter().filter(|attr| attr.path().is_ident("derive")).any(|attr| {
        attr.parse_args_with(syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated)
            .is_ok_and(|paths| {
                paths.iter().any(|path| {
                    path.segments.last().is_some_and(|last| {
                        ["Json", "Embed", "Enum", "Newtype", "Wayfinder"]
                            .iter()
                            .any(|name| last.ident == name)
                    })
                })
            })
    })
}

/// What a `#[wayfinder(..)]` attribute says: `rename = ".."` gives a type another name in
/// TypeScript, and `ignore` leaves a type, a field, or a variant out.
#[derive(Default)]
struct Wayfinder {
    rename: Option<String>,
    ignore: bool,
    /// The type is the props that the application's Inertia middleware shares with every page.
    shared: bool,
}

impl Wayfinder {
    /// Read the attributes of a type, or of a field or variant, which can't be renamed here
    /// because Serde names them.
    fn of<'a>(attrs: impl IntoIterator<Item = &'a Attribute>, of_type: bool) -> syn::Result<Self> {
        let mut wayfinder = Self::default();
        for attr in attrs.into_iter().filter(|attr| attr.path().is_ident("wayfinder")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("ignore") {
                    wayfinder.ignore = true;
                    return Ok(());
                }
                if meta.path.is_ident("shared") && of_type {
                    wayfinder.shared = true;
                    return Ok(());
                }
                if !meta.path.is_ident("rename") {
                    return Err(meta.error(if of_type {
                        "`wayfinder` takes `rename = \"..\"`, `ignore`, or `shared`"
                    } else {
                        "`wayfinder` takes `ignore` on a field or variant"
                    }));
                }
                if !of_type {
                    return Err(meta.error(
                        "a field or variant has the name Serde gives it: rename it with `#[serde(rename = \"..\")]`",
                    ));
                }
                let value = meta.value()?.parse::<LitStr>()?;
                if syn::parse_str::<Ident>(&value.value()).is_err() {
                    return Err(syn::Error::new_spanned(
                        value,
                        "a TypeScript type's name is an identifier",
                    ));
                }
                wayfinder.rename = Some(value.value());
                Ok(())
            })?;
        }
        Ok(wayfinder)
    }
}

/// `impl TypeScript` for the type, wrapped in `::laravel::__wayfinder!` so that it expands only
/// when the application enables the `wayfinder` feature. A type without generics is declared under
/// its module path and listed for `wayfinder:generate`, whether or not a route uses it, unless it's
/// marked `#[wayfinder(ignore)]`.
pub fn expand(input: &DeriveInput, options: &Options) -> syn::Result<TokenStream> {
    let container = Serde::of(&input.attrs, options.input)?;
    let name = &input.ident;
    let docs = docs(&input.attrs);
    let generic = !input.generics.params.is_empty();

    let mut generics = input.generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(param) = param {
            param.bounds.push(parse_quote!(::laravel::wayfinder::TypeScript));
        }
    }
    generics
        .make_where_clause()
        .predicates
        .push(parse_quote!(Self: 'static));
    let (implementation, types, constraints) = generics.split_for_impl();

    let (body, fields) = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(_) if container.transparent => (transparent(&data.fields), None),
            Fields::Named(named) => {
                let tag = container.tag.as_ref().map(|tag| {
                    (
                        tag.clone(),
                        container.rename.clone().unwrap_or_else(|| name.to_string()),
                    )
                });
                let shape = shape(named.named.iter(), &container, options, tag.as_ref())?;
                let object = quote! {{
                    let (__fields, __flattened) = #shape;
                    ::laravel::wayfinder::__private::object(&__fields, &__flattened)
                }};
                let fields = quote! {{
                    let (__fields, __flattened) = #shape;
                    __flattened.is_empty().then_some(__fields)
                }};
                (object, Some(fields))
            }
            Fields::Unnamed(_) | Fields::Unit => (transparent(&data.fields), None),
        },
        Data::Enum(data) => (enumeration(data, &container, options)?, None),
        Data::Union(_) => return Err(syn::Error::new_spanned(name, "`Wayfinder` doesn't support unions")),
    };

    let wayfinder = Wayfinder::of(input.attrs.iter().chain(&options.attrs), true)?;
    if wayfinder.shared && (generic || wayfinder.ignore) {
        return Err(syn::Error::new_spanned(
            name,
            "the shared props are one type that `wayfinder:generate` writes, so they can't be generic or ignored",
        ));
    }
    let name_text = wayfinder.rename.unwrap_or_else(|| name.unraw().to_string());
    // An ignored type isn't declared, so the types that refer to it have `unknown` in its place...
    let typescript = if wayfinder.ignore {
        quote!(::std::string::String::from("unknown"))
    } else if generic {
        quote!(#body)
    } else if let Data::Enum(data) = &input.data
        && unit_enum(data, &container)
    {
        let variants = data
            .variants
            .iter()
            .filter(|variant| {
                !Serde::of(&variant.attrs, options.input).is_ok_and(|serde| serde.skip)
                    && !Wayfinder::of(&variant.attrs, false).is_ok_and(|wayfinder| wayfinder.ignore)
            })
            .map(|variant| {
                let ident = variant.ident.unraw().to_string();
                let json = variant_name(variant, &container, options.input);
                quote!((#ident, ::laravel::wayfinder::__private::literal(#json)))
            });
        quote! {
            __types.declare_enum::<Self>(::core::concat!(::core::module_path!(), "::", #name_text), #docs, &[#(#variants),*])
        }
    } else {
        quote! {
            __types.declare::<Self>(::core::concat!(::core::module_path!(), "::", #name_text), #docs, |__types| #body)
        }
    };
    let fields = fields.map(|fields| {
        quote! {
            fn __fields(__types: &mut ::laravel::wayfinder::Types) -> ::core::option::Option<::std::vec::Vec<::laravel::wayfinder::__Field>> {
                #[allow(unused_imports)]
                use ::laravel::wayfinder::__private::{Typed as _, Untyped as _};
                #fields
            }
        }
    });
    let declared = (!generic && !wayfinder.ignore).then(|| {
        quote! {
            ::laravel::__inventory::submit! {
                ::laravel::wayfinder::__Declared {
                    describe: <#name as ::laravel::wayfinder::TypeScript>::typescript,
                }
            }
        }
    });
    let extra = &options.extra;
    // The shared props may be returned from the Inertia middleware's `share`, with or without
    // the `wayfinder` feature, and type every page's shared props when it's on...
    let shared = wayfinder.shared.then(|| {
        quote! {
            ::laravel::__inertia! {
                impl ::laravel::inertia::Shared for #name {}
            }

            ::laravel::__wayfinder! {
                ::laravel::__inventory::submit! {
                    ::laravel::wayfinder::__Shared {
                        path: ::core::concat!(::core::module_path!(), "::", #name_text),
                        describe: <#name as ::laravel::wayfinder::TypeScript>::typescript,
                    }
                }
            }
        }
    });

    Ok(quote! {
        #shared

        ::laravel::__wayfinder! {
            impl #implementation ::laravel::wayfinder::TypeScript for #name #types #constraints {
                fn typescript(__types: &mut ::laravel::wayfinder::Types) -> ::std::string::String {
                    #[allow(unused_imports)]
                    use ::laravel::wayfinder::__private::{Typed as _, Untyped as _};
                    #typescript
                }

                #fields
            }

            #declared
            #extra
        }
    })
}

/// A tuple struct is its field, as Serde writes a newtype, or a tuple of its fields, and a unit
/// struct is `null`.
fn transparent(fields: &Fields) -> TokenStream {
    let types: Vec<TokenStream> = fields.iter().map(|field| describe(&field.ty)).collect();
    match types.as_slice() {
        [] => quote!(::std::string::String::from("null")),
        [only] => only.clone(),
        types => quote!(::std::format!("[{}]", [#(#types),*].join(", "))),
    }
}

/// The TypeScript of a field's type, or `unknown` when it doesn't implement `TypeScript`.
fn describe(ty: &Type) -> TokenStream {
    quote!((&::laravel::wayfinder::__private::Probe::<#ty>::new()).__typescript(__types))
}

/// An expression for the fields of a struct with named fields, or a struct variant, and the
/// types of its flattened fields: `(Vec<__Field>, Vec<String>)`.
fn shape<'a>(
    fields: impl Iterator<Item = &'a syn::Field>,
    container: &Serde,
    options: &Options,
    tag: Option<&(String, String)>,
) -> syn::Result<TokenStream> {
    let mut pushes = Vec::new();
    if let Some((tag, value)) = tag {
        pushes.push(quote! {
            __fields.push(::laravel::wayfinder::__Field {
                rust: ::std::string::String::new(),
                name: ::std::string::String::from(#tag),
                ty: ::laravel::wayfinder::__private::literal(#value),
                optional: false,
                docs: ::std::string::String::new(),
            });
        });
    }

    for field in fields {
        let ident = field.ident.as_ref().expect("named fields have names");
        let ty = &field.ty;
        let rust = ident.unraw().to_string();
        let docs = docs(&field.attrs);

        if options.ignored.contains(ident) || Wayfinder::of(&field.attrs, false)?.ignore {
            continue;
        }
        if options.relations.contains(ident) {
            let described = describe(ty);
            pushes.push(quote! {
                __fields.push(::laravel::wayfinder::__Field {
                    rust: ::std::string::String::from(#rust),
                    name: ::std::string::String::from(#rust),
                    ty: #described,
                    optional: true,
                    docs: ::std::string::String::from(#docs),
                });
            });
            continue;
        }

        let serde = Serde::of(&field.attrs, options.input)?;
        if serde.skip {
            continue;
        }
        if serde.flatten {
            let described = describe(ty);
            pushes.push(quote! {
                let __flattened_ty = #described;
                match (&::laravel::wayfinder::__private::Probe::<#ty>::new()).__fields(__types) {
                    ::core::option::Option::Some(__inner) => __fields.extend(__inner),
                    ::core::option::Option::None => __flattened.push(__flattened_ty),
                }
            });
            continue;
        }

        let name = serde
            .rename
            .clone()
            .unwrap_or_else(|| rename(&rust, container.rename_all.as_deref(), Case::Field));
        let optional = sometimes_inner(ty).is_some()
            || serde.skip_if
            || (options.input && (serde.default || container.default || option_inner(ty).is_some()));
        let described = if serde.custom {
            quote!(::std::string::String::from(
                "unknown /* serialized with a custom function */"
            ))
        } else {
            describe(ty)
        };
        pushes.push(quote! {
            __fields.push(::laravel::wayfinder::__Field {
                rust: ::std::string::String::from(#rust),
                name: ::std::string::String::from(#name),
                ty: #described,
                optional: #optional,
                docs: ::std::string::String::from(#docs),
            });
        });
    }

    Ok(quote! {{
        let mut __fields: ::std::vec::Vec<::laravel::wayfinder::__Field> = ::std::vec::Vec::new();
        #[allow(unused_mut)]
        let mut __flattened: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
        #(#pushes)*
        (__fields, __flattened)
    }})
}

/// Whether Serde writes every variant of the enum as a string: unit variants, externally tagged.
fn unit_enum(data: &DataEnum, container: &Serde) -> bool {
    container.tag.is_none()
        && !container.untagged
        && data
            .variants
            .iter()
            .all(|variant| matches!(variant.fields, Fields::Unit))
}

fn variant_name(variant: &syn::Variant, container: &Serde, input: bool) -> String {
    Serde::of(&variant.attrs, input)
        .ok()
        .and_then(|serde| serde.rename)
        .unwrap_or_else(|| {
            rename(
                &variant.ident.unraw().to_string(),
                container.rename_all.as_deref(),
                Case::Variant,
            )
        })
}

/// The union of an enum's variants, in the representation its Serde attributes choose.
fn enumeration(data: &DataEnum, container: &Serde, options: &Options) -> syn::Result<TokenStream> {
    let mut variants = Vec::new();
    for variant in &data.variants {
        let serde = Serde::of(&variant.attrs, options.input)?;
        if serde.skip || Wayfinder::of(&variant.attrs, false)?.ignore {
            continue;
        }
        let name = variant_name(variant, container, options.input);
        let literal = quote!(::laravel::wayfinder::__private::literal(#name));
        let inner_container = Serde {
            rename_all: serde.rename_all.clone(),
            ..Serde::default()
        };
        // An internally tagged struct variant has its tag as its first field...
        let tag_field = match (&container.tag, &container.content, container.untagged) {
            (Some(tag), None, false) => Some((tag.clone(), name.clone())),
            _ => None,
        };
        if let (Fields::Named(named), Some(tag_field)) = (&variant.fields, &tag_field) {
            let shape = shape(named.named.iter(), &inner_container, options, Some(tag_field))?;
            variants.push(quote! {{
                let (__fields, __flattened) = #shape;
                ::laravel::wayfinder::__private::object(&__fields, &__flattened)
            }});
            continue;
        }
        let content = match &variant.fields {
            Fields::Unit => None,
            Fields::Named(named) => {
                let shape = shape(named.named.iter(), &inner_container, options, None)?;
                Some(quote! {{
                    let (__fields, __flattened) = #shape;
                    ::laravel::wayfinder::__private::object(&__fields, &__flattened)
                }})
            }
            Fields::Unnamed(_) => Some(transparent(&variant.fields)),
        };

        let described = match (&container.tag, &container.content, container.untagged, content) {
            (_, _, true, None) => quote!(::std::string::String::from("null")),
            (_, _, true, Some(content)) => content,
            (None, _, false, None) => literal,
            (None, _, false, Some(content)) => {
                quote!(::std::format!("{{ {}: {} }}", ::laravel::wayfinder::__private::key(#name), #content))
            }
            (Some(tag), _, false, None) => quote!(::std::format!("{{ {}: {} }}", #tag, #literal)),
            (Some(tag), Some(content_key), false, Some(content)) => quote! {
                ::std::format!("{{ {}: {}; {}: {} }}", #tag, #literal, #content_key, #content)
            },
            (Some(tag), None, false, Some(content)) => {
                quote!(::std::format!("{{ {}: {} }} & {}", #tag, #literal, #content))
            }
        };
        variants.push(described);
    }

    Ok(quote!(::laravel::wayfinder::__private::union(&[#(#variants),*])))
}

/// The Serde attributes that change a type's JSON.
#[derive(Default, Clone)]
struct Serde {
    rename: Option<String>,
    rename_all: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    transparent: bool,
    default: bool,
    skip: bool,
    skip_if: bool,
    flatten: bool,
    /// `with`, `serialize_with`, or `deserialize_with`, whose JSON only the function knows.
    custom: bool,
}

impl Serde {
    /// Read the `#[serde(..)]` attributes, for the direction that `input` chooses: what Serde
    /// deserializes, or what it serializes.
    fn of(attrs: &[Attribute], input: bool) -> syn::Result<Self> {
        let mut serde = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                let key = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
                match key.as_str() {
                    "rename" => serde.rename = directional(&meta, input)?,
                    "rename_all" => serde.rename_all = directional(&meta, input)?,
                    "tag" => serde.tag = Some(meta.value()?.parse::<LitStr>()?.value()),
                    "content" => serde.content = Some(meta.value()?.parse::<LitStr>()?.value()),
                    "untagged" => serde.untagged = true,
                    "transparent" => serde.transparent = true,
                    "flatten" => serde.flatten = true,
                    "skip" => serde.skip = true,
                    "skip_serializing" if !input => serde.skip = true,
                    "skip_deserializing" if input => serde.skip = true,
                    "skip_serializing_if" => {
                        meta.value()?.parse::<LitStr>()?;
                        serde.skip_if = !input;
                    }
                    "default" => {
                        if meta.input.peek(syn::Token![=]) {
                            meta.value()?.parse::<LitStr>()?;
                        }
                        serde.default = true;
                    }
                    "with" => {
                        meta.value()?.parse::<LitStr>()?;
                        serde.custom = true;
                    }
                    "serialize_with" | "deserialize_with" => {
                        let direction = key == "deserialize_with";
                        meta.value()?.parse::<LitStr>()?;
                        serde.custom |= direction == input;
                    }
                    _ => skip(&meta)?,
                }
                Ok(())
            })?;
        }
        Ok(serde)
    }
}

/// The value of an option that may name both directions, as `rename = ".."` and
/// `rename(serialize = "..", deserialize = "..")` do.
fn directional(meta: &syn::meta::ParseNestedMeta<'_>, input: bool) -> syn::Result<Option<String>> {
    if meta.input.peek(syn::Token![=]) {
        return Ok(Some(meta.value()?.parse::<LitStr>()?.value()));
    }
    let mut value = None;
    let wanted = if input { "deserialize" } else { "serialize" };
    meta.parse_nested_meta(|inner| {
        let text = inner.value()?.parse::<LitStr>()?.value();
        if inner.path.is_ident(wanted) {
            value = Some(text);
        }
        Ok(())
    })?;
    Ok(value)
}

/// Skip an option that doesn't change the JSON's shape, such as `alias = ".."` or `bound(..)`.
fn skip(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(syn::Token![=]) {
        meta.value()?.parse::<Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.input.parse::<proc_macro2::TokenTree>()?;
    }
    Ok(())
}

/// The documentation comment of an item or field.
#[must_use]
pub fn docs(attrs: &[Attribute]) -> String {
    attrs
        .iter()
        .filter_map(|attr| match &attr.meta {
            Meta::NameValue(meta) if meta.path.is_ident("doc") => match &meta.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(text), ..
                }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a name is a field's, written in `snake_case`, or a variant's, written in `PascalCase`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Field,
    Variant,
}

/// Rename a field or variant as Serde's `rename_all` does.
fn rename(name: &str, rule: Option<&str>, case: Case) -> String {
    let Some(rule) = rule else {
        return name.to_owned();
    };
    let snake = match case {
        Case::Field => name.to_owned(),
        Case::Variant => {
            let mut snake = String::new();
            for (index, ch) in name.char_indices() {
                if index > 0 && ch.is_uppercase() {
                    snake.push('_');
                }
                snake.push(ch.to_ascii_lowercase());
            }
            snake
        }
    };
    let pascal = || -> String {
        if case == Case::Variant {
            return name.to_owned();
        }
        let mut pascal = String::new();
        let mut capitalize = true;
        for ch in name.chars() {
            if ch == '_' {
                capitalize = true;
            } else if capitalize {
                pascal.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                pascal.push(ch);
            }
        }
        pascal
    };

    match rule {
        "lowercase" => match case {
            Case::Field => name.to_owned(),
            Case::Variant => name.to_ascii_lowercase(),
        },
        "UPPERCASE" => match case {
            Case::Field => name.to_ascii_uppercase(),
            Case::Variant => name.to_ascii_uppercase(),
        },
        "PascalCase" => pascal(),
        "camelCase" => {
            let pascal = pascal();
            let mut chars = pascal.chars();
            chars
                .next()
                .map(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
        "snake_case" => snake,
        "SCREAMING_SNAKE_CASE" => snake.to_ascii_uppercase(),
        "kebab-case" => snake.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake.replace('_', "-").to_ascii_uppercase(),
        _ => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_follow_serde() {
        for (name, rule, case, expected) in [
            ("created_at", "camelCase", Case::Field, "createdAt"),
            ("created_at", "PascalCase", Case::Field, "CreatedAt"),
            ("created_at", "SCREAMING-KEBAB-CASE", Case::Field, "CREATED-AT"),
            ("created_at", "lowercase", Case::Field, "created_at"),
            ("InReview", "snake_case", Case::Variant, "in_review"),
            ("InReview", "camelCase", Case::Variant, "inReview"),
            ("InReview", "lowercase", Case::Variant, "inreview"),
            ("InReview", "kebab-case", Case::Variant, "in-review"),
            ("InReview", "SCREAMING_SNAKE_CASE", Case::Variant, "IN_REVIEW"),
        ] {
            assert_eq!(rename(name, Some(rule), case), expected, "{name} {rule}");
        }
    }
}

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Type};

use crate::syntax::{option_inner, serde_default, sometimes_inner, type_argument};
use entries::{Children, Entry, ParsedRules, Scope, Target};
use names::{names, rename};
use settings::{Settings, settings};

mod builtins;
mod entries;
mod names;
mod settings;
#[cfg(test)]
mod tests;

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    let Settings { form, authorize } = settings(&input.attrs)?;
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
    // Every input field's Rust name, input name, and type, so rules may name other fields by Rust
    // name and reach into nested structs...
    let mut paths = Vec::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        if names_field.skip {
            continue;
        }
        let original = field
            .ident
            .as_ref()
            .expect("named field")
            .to_string()
            .trim_start_matches("r#")
            .to_owned();
        let input_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        let (_, ty) = optional(sometimes_inner(&field.ty).unwrap_or(&field.ty));
        paths.push((original, input_name, ty));
    }
    let rust_names: Vec<String> = paths.iter().map(|(original, _, _)| original.clone()).collect();

    let mut declarations = Vec::new();
    let mut validated_only = Vec::new();
    let mut detects_children = false;
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        let sometimes_field = sometimes_inner(&field.ty);
        let (nullable, ty) = optional(sometimes_field.unwrap_or(&field.ty));
        let keyed = collection_item(ty).is_some_and(|(keyed, _)| keyed);
        let item = collection_item(ty).map(|(_, item)| optional(item));
        let target = Target {
            scope: Scope::Field,
            field,
            ty,
            fields: &rust_names,
        };
        let mut entries = Vec::new();
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
            if matches!(&attr.meta, syn::Meta::Path(_)) {
                let children = if item.is_some() {
                    Children::Each
                } else {
                    Children::Nested
                };
                entries.push(Entry::Children(attr.path().span(), children));
            } else {
                entries.extend(attr.parse_args_with(|input: ParseStream<'_>| Entry::parse_list(input, target))?);
            }
        }
        let parsed = ParsedRules::new(entries)?;
        if names_field.skip {
            if !parsed.is_empty() {
                return Err(syn::Error::new_spanned(
                    field,
                    "a skipped input field cannot have validation rules",
                ));
            }
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        if parsed.builtins.contains("current_password") {
            validated_only.push(ident);
        }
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
        if let Some(lookup) = ["unique", "exists"]
            .into_iter()
            .find(|rule| parsed.builtins.contains(*rule))
            && collection_item(option_inner(ty).unwrap_or(ty)).is_some()
        {
            return Err(syn::Error::new_spanned(
                field,
                format!("`{lookup}` checks one value; check each entry of a list or map with `each({lookup}(..))`"),
            ));
        }
        let presentation = parsed.presentation(&field_name, Scope::Field);
        let rules = parsed.rule_list(ty);
        let nullable = nullable.then(|| quote!(.nullable(#field_name)));
        let sometimes = sometimes_field.is_some().then(|| quote!(.sometimes(#field_name)));
        let aliases = names_field
            .aliases
            .iter()
            .map(|alias| quote!(.alias(#field_name, #alias)));
        let keyed = keyed.then(|| quote!(.keyed(#field_name)));
        let field_rules = quote!(rules.field(#field_name, #rules) #nullable #sometimes #(#aliases)*);
        let nullable_items = item
            .is_some_and(|(nullable_item, _)| nullable_item)
            .then(|| quote!(.nullable_items(#field_name)));
        declarations.push(match (parsed.children, item) {
            // Without `nested` or `each`, the field's type supplies its schema when it implements `Validate`
            // (including `Vec<T>`, `Option<T>`, `Box<T>`, `HashMap`/`BTreeMap`/`IndexMap`, and type aliases).
            (None, _) => {
                detects_children = true;
                let children = quote!(::laravel::validation::__private::Children);
                quote!(let rules = #field_rules #presentation; let rules = (&#children::<#ty>::NEW).schema(rules, #field_name);)
            }
            (Some(Children::Nested), _) => {
                add_bound(ty, &input.ident, &mut input.generics);
                quote!(let rules = #field_rules .nested::<#ty>(#field_name) #presentation;)
            }
            (Some(Children::Each), Some((_, item))) => {
                add_bound(item, &input.ident, &mut input.generics);
                quote!(let rules = #field_rules #keyed .each::<#item>(#field_name) #nullable_items #presentation;)
            }
            (Some(Children::Values(entries)), Some((_, item))) => {
                let entries = ParsedRules::new(entries)?;
                let item_presentation = entries.presentation(&field_name, Scope::Item);
                let item_rules = entries.rule_list(item);
                quote! {
                    let rules = #field_rules #keyed .each_value(#field_name, #item_rules) #item_presentation
                        #nullable_items #presentation;
                }
            }
            (Some(Children::Each | Children::Values(_)), None) => unreachable!("`each` parses only on a list"),
        });
    }
    // A current password field is often only validated, so validating it counts as reading it.
    let reads = (!validated_only.is_empty())
        .then(|| quote!(let _ = |__laravel_input: &Self| { #(let _ = &__laravel_input.#validated_only;)* };));
    let detection = detects_children.then(|| {
        quote!(
            use ::laravel::validation::__private::{ValidatedChildren as _, UnvalidatedChildren as _};
        )
    });
    let input_arms: Vec<_> = paths
        .iter()
        .map(|(original, input_name, ty)| {
            quote! {
                #original => (
                    #input_name,
                    rest.map(|rest| (&::laravel::validation::__private::Children::<#ty>::NEW).input_path(rest)),
                ),
            }
        })
        .collect();
    let input_path = (!input_arms.is_empty()).then(|| {
        quote! {
                fn __input_path(path: &str) -> ::std::string::String {
                    use ::laravel::validation::__private::{ValidatedChildren as _, UnvalidatedChildren as _};
                    let (first, rest) = match path.split_once('.') {
                        ::std::option::Option::Some((first, rest)) => (first, ::std::option::Option::Some(rest)),
                        ::std::option::Option::None => (path, ::std::option::Option::None),
                    };
                    let (name, rest) = match first {
                        #(#input_arms)*
                        _ => return path.to_owned(),
                    };
                    match rest {
                        ::std::option::Option::Some(rest) => ::std::format!("{name}.{rest}"),
                        ::std::option::Option::None => name.to_owned(),
                    }
                }
        }
    });
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let authorize = authorize.map(|authorize| authorize.implementation(&input));
    Ok(quote! {
        impl #impl_generics ::laravel::validation::Validate for #name #ty_generics #where_clause {
            fn declared_rules() -> ::laravel::validation::Rules {
                #reads
                #detection
                let rules = ::laravel::validation::Rules::new();
                #(#declarations)*
                rules
            }

            #form

            #input_path
        }

        #authorize
    })
}

pub(crate) fn expand_query(input: DeriveInput) -> syn::Result<TokenStream> {
    let Settings { form, authorize } = settings(&input.attrs)?;
    if form.is_some() || authorize.is_some() {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "query structs don't use form authorization or form names",
        ));
    }
    let container = names(&input.attrs)?;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input,
            "`#[laravel::query]` requires a struct with named fields",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            &input,
            "`#[laravel::query]` requires a struct with named fields",
        ));
    };

    let lenient = if serde_default(&input.attrs) {
        quote!(::laravel::validation::__private::Lenient::All)
    } else {
        let mut lenient_fields = Vec::new();
        for field in &fields.named {
            let names_field = names(&field.attrs)?;
            if names_field.skip {
                continue;
            }
            let has_fallback = option_inner(&field.ty).is_some()
                || sometimes_inner(&field.ty).is_some()
                || serde_default(&field.attrs);
            if !has_fallback {
                continue;
            }
            let original = field
                .ident
                .as_ref()
                .expect("named field")
                .to_string()
                .trim_start_matches("r#")
                .to_owned();
            let field_name = match names_field.rename {
                Some(name) => name,
                None => rename(&original, container.rename_all.as_ref())?,
            };
            lenient_fields.push(field_name);
        }
        quote!(::laravel::validation::__private::Lenient::Fields(&[#(#lenient_fields),*]))
    };

    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::laravel::http::QueryInput for #name #ty_generics #where_clause {
            fn __lenient() -> ::laravel::validation::__private::Lenient {
                #lenient
            }
        }
    })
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

/// The item type of a list or map field, such as `Line` in `Vec<Line>` or
/// `BTreeMap<String, Line>`, and whether the field is a map, whose item rules check the value
/// under every key.
pub(super) fn collection_item(ty: &Type) -> Option<(bool, &Type)> {
    if let Some(item) = type_argument(ty, "Vec") {
        return Some((false, item));
    }
    let syn::Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if !["HashMap", "BTreeMap", "IndexMap"]
        .iter()
        .any(|map| segment.ident == map)
    {
        return None;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.iter().nth(1)? {
        syn::GenericArgument::Type(value) => Some((true, value)),
        _ => None,
    }
}

/// Whether the type is an `Option`, and the type it holds.
fn optional(ty: &Type) -> (bool, &Type) {
    option_inner(ty).map_or((false, ty), |inner| (true, inner))
}

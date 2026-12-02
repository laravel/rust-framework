//! `#[laravel::input]`: a request input struct, with the derives it needs.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, Fields, ItemStruct, Meta, MetaNameValue, Path};

use crate::syntax::{serde_default, sometimes_inner};

/// The input's arguments: the model it fills, if any.
pub(crate) struct Input {
    fills: Option<Path>,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self { fills: None });
        }
        match input.parse::<Meta>()? {
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(model),
                ..
            }) if path.is_ident("fills") && input.is_empty() => Ok(Self {
                fills: Some(model.path),
            }),
            option => Err(syn::Error::new_spanned(
                option,
                "`input` takes `fills = Model`, such as `#[laravel::input(fills = User)]`",
            )),
        }
    }
}

pub(crate) fn expand(input: Input, mut item: ItemStruct) -> syn::Result<TokenStream> {
    let typescript_attrs = crate::syntax::typescript::take(&mut item.attrs);
    let Fields::Named(fields) = &mut item.fields else {
        return Err(syn::Error::new_spanned(
            &item.ident,
            "`input` requires a struct with named fields",
        ));
    };
    // Request extractors decode a missing field as `Missing`, but `serde_json` and others need a serde default...
    if !serde_default(&item.attrs) {
        for field in fields.named.iter_mut() {
            if sometimes_inner(&field.ty).is_some() && !serde_default(&field.attrs) {
                field.attrs.push(syn::parse_quote!(#[serde(default)]));
            }
        }
    }
    // `Valid<Self>` names a type only when the input says who may submit it, which makes the
    // `Validate` derive implement `ValidatesRequest`...
    let extractors: &[&str] = if says_who(&item.attrs) {
        &["validation::Valid", "validation::ValidRequest"]
    } else {
        &[]
    };
    let typescript = typescript(&item, typescript_attrs, extractors, "Body")?;
    let fill = input
        .fills
        .map(|model| quote!(#[derive(::laravel::model::Fill)] #[fills(#model)]));

    Ok(quote! {
        #[derive(::laravel::validation::__private::serde::Deserialize, ::laravel::validation::Validate)]
        #[serde(crate = "::laravel::validation::__private::serde")]
        #fill
        #item
        #typescript
    })
}

/// Whether a struct-level `#[validate(..)]` says who may submit the input.
fn says_who(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("validate"))
        .any(|attr| {
            let mut who = false;
            let _ = attr.parse_nested_meta(|meta| {
                who |= ["anyone", "authenticated", "authorize"]
                    .iter()
                    .any(|setting| meta.path.is_ident(setting));
                // Skip the setting's value or arguments, such as `form = ".."` or `authorize(..)`...
                if meta.input.peek(syn::Token![=]) {
                    meta.value()?.parse::<syn::Expr>()?;
                } else if meta.input.peek(syn::token::Paren) {
                    meta.input.parse::<proc_macro2::TokenTree>()?;
                }
                Ok(())
            });
            who
        })
}

/// The input's TypeScript for `wayfinder:generate`, and the handler arguments that receive it as
/// the route's `role`, such as `Valid<Self>` for the request body.
pub(crate) fn typescript(
    item: &ItemStruct,
    attrs: Vec<syn::Attribute>,
    extractors: &[&str],
    role: &str,
) -> syn::Result<TokenStream> {
    let name = &item.ident;
    let role = syn::Ident::new(role, proc_macro2::Span::call_site());
    let extra = item.generics.params.is_empty().then(|| {
        let extractors = extractors.iter().map(|path| {
            let path: syn::Path = syn::parse_str(&format!("::laravel::{path}")).expect("extractor paths parse");
            quote! {
                ::laravel::__inventory::submit! {
                    ::laravel::wayfinder::__Argument {
                        type_id: ::core::any::TypeId::of::<#path<#name>>,
                        describe: |__types| ::laravel::wayfinder::__Role::#role(
                            <#name as ::laravel::wayfinder::TypeScript>::typescript(__types),
                        ),
                    }
                }
            }
        });
        quote!(#(#extractors)*)
    });
    let options = crate::syntax::typescript::Options {
        input: true,
        extra: extra.unwrap_or_default(),
        attrs,
        ..Default::default()
    };
    crate::syntax::typescript::expand(&item.clone().into(), &options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_str(args: &str, item: &str) -> syn::Result<String> {
        expand(syn::parse_str(args)?, syn::parse_str(item)?).map(|tokens| tokens.to_string())
    }

    #[test]
    fn an_input_derives_its_traits_and_defaults_its_sometimes_fields() {
        let expanded = expand_str(
            "fills = User",
            "#[validate(authenticated)] pub struct EditProfile { pub name: String, pub bio: Sometimes<Option<String>>, \
             #[serde(default = \"none\")] pub nickname: Sometimes<String> }",
        )
        .unwrap();

        assert!(
            expanded.contains("# [derive (:: laravel :: model :: Fill)] # [fills (User)]"),
            "{expanded}"
        );
        assert!(expanded.contains("# [validate (authenticated)]"), "{expanded}");
        assert_eq!(expanded.matches("# [serde (default)]").count(), 1, "{expanded}");
        assert!(expanded.contains("# [serde (default)] pub bio"), "{expanded}");
    }

    #[test]
    fn invalid_inputs_have_actionable_errors() {
        for (args, item, message) in [
            (
                "model = User",
                "struct Edit { name: String }",
                "`input` takes `fills = Model`",
            ),
            (
                "fills = User, x",
                "struct Edit { name: String }",
                "`input` takes `fills = Model`",
            ),
            ("", "struct Edit(String);", "requires a struct with named fields"),
        ] {
            let error = expand_str(args, item).unwrap_err().to_string();
            assert!(error.contains(message), "{args} {item}: {error}");
        }
    }
}

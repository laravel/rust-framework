use proc_macro2::{TokenStream, TokenTree};
use quote::quote;
use syn::{Attribute, Expr, ExprLit, FnArg, ItemFn, Lit, Meta, ReturnType, Type};

use crate::{NoArguments, syntax};

/// Describe a handler for the OpenAPI document from its doc comment, arguments, and return type.
pub(crate) fn expand(_: NoArguments, function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "`openapi::operation` requires a safe async function without generic parameters",
    )?;

    let mut inputs = Vec::new();
    for input in &signature.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "`openapi::operation` requires a function without `self`",
            ));
        };
        // A type that can't be named, such as `impl Trait`, describes nothing...
        if !names_impl_trait(&argument.ty) {
            inputs.push(&*argument.ty);
        }
    }
    let output = match &signature.output {
        ReturnType::Type(_, ty) if !names_impl_trait(ty) => Some(&**ty),
        _ => None,
    };

    let private = quote!(::laravel::openapi::__private);
    let summary = documentation(&function.attrs);
    let summary = match summary {
        Some(summary) => quote!(::std::option::Option::Some(#summary)),
        None => quote!(::std::option::Option::None),
    };
    let inputs = inputs
        .iter()
        .map(|ty| quote!((&&#private::Probe::<#ty>::new()).describe_input(__laravel_operation);));
    let output = output.map(|ty| quote!((&&#private::Probe::<#ty>::new()).describe_output(__laravel_operation);));
    let name = &signature.ident;

    Ok(quote! {
        #function

        const _: () = {
            #[allow(unused_imports)]
            use #private::{DescribeInput as _, DescribeOutput as _, Undescribed as _};

            fn __laravel_describe(__laravel_operation: &mut #private::Operation<'_>) {
                __laravel_operation.summarize(#summary);
                #(#inputs)*
                #output
            }

            ::laravel::__inventory::submit! {
                #private::Described {
                    handler: || #private::handler_id(&#name),
                    describe: __laravel_describe,
                }
            }
        };
    })
}

/// The doc comment, with each line's leading space removed.
fn documentation(attributes: &[Attribute]) -> Option<String> {
    let lines: Vec<String> = attributes
        .iter()
        .filter_map(|attribute| match &attribute.meta {
            Meta::NameValue(meta) if meta.path.is_ident("doc") => match &meta.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(text), ..
                }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
        .flat_map(|text| {
            text.split('\n')
                .map(|line| line.strip_prefix(' ').unwrap_or(line).trim_end().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    let text = lines.join("\n").trim().to_owned();

    (!text.is_empty()).then_some(text)
}

fn names_impl_trait(ty: &Type) -> bool {
    fn contains_impl(tokens: TokenStream) -> bool {
        tokens.into_iter().any(|token| match token {
            TokenTree::Ident(ident) => ident == "impl",
            TokenTree::Group(group) => contains_impl(group.stream()),
            _ => false,
        })
    }

    contains_impl(quote!(#ty))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(source: &str) -> String {
        expand(NoArguments, syn::parse_str(source).unwrap())
            .unwrap()
            .to_string()
    }

    #[test]
    fn doc_comments_are_kept_without_their_leading_spaces() {
        let function: ItemFn =
            syn::parse_str("/// Create a user.\n///\n/// The user can sign in at once.\nasync fn store() {}").unwrap();

        assert_eq!(
            documentation(&function.attrs).as_deref(),
            Some("Create a user.\n\nThe user can sign in at once.")
        );
    }

    #[test]
    fn arguments_and_the_return_type_are_described() {
        let expanded = expanded("async fn store(Valid(user): Valid<NewUser>, request: Request) -> Json<User> {}");

        assert!(expanded.contains("Probe :: < Valid < NewUser > >"), "{expanded}");
        assert!(expanded.contains("Probe :: < Request >"), "{expanded}");
        assert!(
            expanded.contains("Probe :: < Json < User > > :: new ()) . describe_output"),
            "{expanded}"
        );
    }

    #[test]
    fn types_that_cant_be_named_are_left_out() {
        let expanded = expanded("async fn show(id: impl Into<u64>) -> laravel::Result<impl IntoResponse> {}");

        assert!(!expanded.contains("describe_input"), "{expanded}");
        assert!(!expanded.contains("describe_output"), "{expanded}");
    }

    #[test]
    fn methods_and_generic_handlers_are_rejected() {
        for (source, message) in [
            ("async fn show(&self) {}", "without `self`"),
            ("async fn show<T>() {}", "without generic parameters"),
            ("fn show() {}", "async function"),
        ] {
            let error = expand(NoArguments, syn::parse_str(source).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{source}: {error}");
        }
    }
}

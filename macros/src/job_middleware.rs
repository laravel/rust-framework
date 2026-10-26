use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, ReturnType, Type};

use crate::syntax::{self, is_dependency, is_named, is_reference_to};

pub(crate) fn expand(mut function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "job middleware must be a safe async function without generic parameters",
    )?;

    for input in &signature.inputs {
        if let FnArg::Receiver(receiver) = input {
            return Err(syn::Error::new_spanned(
                receiver,
                "a job middleware function can't take `self`",
            ));
        }
    }
    let Some(position) = signature
        .inputs
        .iter()
        .position(|input| matches!(input, FnArg::Typed(argument) if is_named(&argument.ty, "Next")))
    else {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            "a job middleware function takes `next: Next`, with services and an `&Attempt` before it and parameters after",
        ));
    };
    let types: Vec<&Type> = signature
        .inputs
        .iter()
        .filter_map(|input| match input {
            FnArg::Typed(argument) => Some(&*argument.ty),
            FnArg::Receiver(_) => None,
        })
        .collect();
    let (resolved, parameters) = (&types[..position], &types[position + 1..]);

    let ReturnType::Type(_, output) = &signature.output else {
        return Err(syn::Error::new_spanned(
            signature,
            "a job middleware function returns `laravel::Result<()>`, usually from `next.run().await`",
        ));
    };

    let mut attempt = false;
    let mut resolve = Vec::new();
    let mut arguments = Vec::new();
    for (index, ty) in resolved.iter().enumerate() {
        if is_reference_to(ty, "Attempt") {
            if std::mem::replace(&mut attempt, true) {
                return Err(syn::Error::new_spanned(
                    ty,
                    "job middleware take at most one `&Attempt`",
                ));
            }
            arguments.push(quote!(__laravel_attempt));
        } else if is_dependency(ty) {
            let binding = format_ident!("__laravel_dependency_{index}");
            resolve.push(quote_spanned! {ty.span()=>
                let #binding: #ty = <#ty as ::laravel::queue::__Dependency>::resolve(__laravel_attempt.name()).await?;
            });
            arguments.push(quote!(#binding));
        } else {
            return Err(syn::Error::new_spanned(
                ty,
                "before `next`, job middleware take `Inject<T>` services, `Section<T>` config sections and an \
                 `&Attempt`: put parameters after `next`",
            ));
        }
    }

    let name = signature.ident.clone();
    let visibility = std::mem::replace(&mut function.vis, syn::Visibility::Inherited);
    let (documentation, attributes): (Vec<_>, Vec<_>) = std::mem::take(&mut function.attrs)
        .into_iter()
        .partition(|attribute| attribute.path().is_ident("doc"));
    let conditions: Vec<TokenStream> = attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
        .map(|attribute| quote!(#attribute))
        .collect();
    function.attrs = attributes;

    let fields: Vec<_> = (0..parameters.len())
        .map(|index| format_ident!("__laravel_parameter_{index}"))
        .collect();
    let (definition, destructure) = if parameters.is_empty() {
        (
            quote! {
                #[derive(Debug, Clone, Copy, Default)]
                #visibility struct #name;
            },
            quote!(),
        )
    } else {
        (
            quote! {
                #visibility struct #name(#(#visibility #parameters),*);
            },
            quote!(let Self(#(#fields),*) = self;),
        )
    };
    let call = quote_spanned! {output.span()=>
        let __laravel_output: ::laravel::Result<()> = #name(#(#arguments,)* __laravel_next, #(#fields),*).await;
    };

    Ok(quote! {
        #(#documentation)*
        #(#conditions)*
        #[allow(non_camel_case_types)]
        #definition

        #(#conditions)*
        impl ::laravel::queue::Middleware for #name {
            async fn handle(
                self,
                __laravel_attempt: &::laravel::queue::Attempt,
                __laravel_next: ::laravel::queue::Next,
            ) -> ::laravel::Result<()> {
                #function

                #destructure
                #(#resolve)*
                #call
                __laravel_output
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            ("fn check(next: Next) -> Result<()> {}", "safe async function"),
            ("async fn check<T>(next: Next) -> Result<()> {}", "without generic"),
            (
                "async fn check(attempt: &Attempt) -> Result<()> {}",
                "takes `next: Next`",
            ),
            ("async fn check(next: Next) {}", "returns `laravel::Result<()>`"),
            (
                "async fn check(account_id: i64, next: Next) -> Result<()> {}",
                "put parameters after `next`",
            ),
            (
                "async fn check(a: &Attempt, b: &Attempt, next: Next) -> Result<()> {}",
                "at most one `&Attempt`",
            ),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}

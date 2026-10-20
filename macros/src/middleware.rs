use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, ReturnType, Type};

/// Expand `#[middleware]`: a struct named after the function, whose `Middleware::handle`
/// extracts the arguments before `request` from the request, then calls it. Arguments after
/// `next` are parameters: the struct's fields, cloned for each request.
pub(crate) fn expand(mut function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if signature.asyncness.is_none()
        || signature.unsafety.is_some()
        || signature.constness.is_some()
        || signature.abi.is_some()
        || !signature.generics.params.is_empty()
        || signature.generics.where_clause.is_some()
        || signature.variadic.is_some()
    {
        return Err(syn::Error::new_spanned(
            signature,
            "`middleware` requires a safe async function without generic parameters",
        ));
    }

    let mut types = Vec::new();
    for input in &signature.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "a middleware function can't take `self`",
            ));
        };
        types.push(&*argument.ty);
    }
    let Some(position) = types
        .windows(2)
        .position(|pair| is_named(pair[0], "Request") && is_named(pair[1], "Next"))
    else {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            "a middleware function takes `request: Request, next: Next`, with extracted arguments \
             before them and parameters after",
        ));
    };
    let (extracted, parameters) = (&types[..position], &types[position + 2..]);

    let output = match &signature.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => {
            return Err(syn::Error::new_spanned(
                signature,
                "a middleware function returns `Response` or `laravel::Result<Response>`",
            ));
        }
    };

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

    let bindings: Vec<_> = (0..extracted.len())
        .map(|index| format_ident!("__laravel_argument_{index}"))
        .collect();
    let extractions = extracted.iter().zip(&bindings).map(|(ty, binding)| {
        quote_spanned! {ty.span()=>
            let #binding = match ::laravel::http::middleware::__extract::<#ty>(&mut __laravel_request).await {
                ::std::result::Result::Ok(value) => value,
                ::std::result::Result::Err(rejection) => return ::std::result::Result::Ok(*rejection),
            };
        }
    });
    let fields: Vec<_> = (0..parameters.len()).map(syn::Index::from).collect();
    let parameter_bindings: Vec<_> = (0..parameters.len())
        .map(|index| format_ident!("__laravel_parameter_{index}"))
        .collect();
    let clones = parameters
        .iter()
        .zip(&fields)
        .zip(&parameter_bindings)
        .map(|((ty, field), binding)| {
            quote_spanned! {ty.span()=>
                #[allow(clippy::clone_on_copy)]
            let #binding: #ty = ::std::clone::Clone::clone(&self.#field);
            }
        });
    let call = quote_spanned! {output=>
        ::laravel::http::middleware::__MiddlewareResult::into_result(
            #name(#(#bindings,)* __laravel_request, __laravel_next, #(#parameter_bindings),*).await
        )
    };
    // Parameters are tuple fields, so the struct's constructor reads as a call: `ensure_role(Role::Editor)`...
    let definition = if parameters.is_empty() {
        quote! {
            #[derive(Debug, Clone, Copy, Default)]
            #visibility struct #name;
        }
    } else {
        quote! {
            #[derive(Clone)]
            #visibility struct #name(#(#visibility #parameters),*);
        }
    };

    Ok(quote! {
        #(#documentation)*
        #(#conditions)*
        #[allow(non_camel_case_types)]
        #definition

        #(#conditions)*
        impl ::laravel::http::Middleware for #name {
            async fn handle(
                &self,
                __laravel_request: ::laravel::http::Request,
                __laravel_next: ::laravel::http::Next,
            ) -> ::laravel::Result<::laravel::http::Response> {
                #function

                #(#clones)*
                let mut __laravel_request = __laravel_request;
                #(#extractions)*
                #call
            }
        }
    })
}

/// Whether the type is written as a path ending in `name`, such as `laravel::http::Next`.
fn is_named(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            (
                "fn check(request: Request, next: Next) -> Result<Response> {}",
                "safe async function",
            ),
            (
                "async fn check<T>(request: Request, next: Next) -> Result<Response> {}",
                "without generic",
            ),
            (
                "async fn check(request: Request) -> Result<Response> {}",
                "takes `request: Request, next: Next`",
            ),
            (
                "async fn check(next: Next, request: Request) -> Result<Response> {}",
                "takes `request: Request, next: Next`",
            ),
            (
                "async fn check(request: Request, next: Next) {}",
                "returns `Response` or",
            ),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }

    #[test]
    fn leading_arguments_are_extracted_in_order() {
        let function = syn::parse_str(
            "pub async fn check(user: CurrentUser, config: Section<Admin>, request: Request, next: Next) -> Result<Response> { todo!() }",
        )
        .unwrap();
        let expanded = expand(function).unwrap().to_string();

        let user = expanded.find("__extract :: < CurrentUser >").unwrap();
        let config = expanded.find("__extract :: < Section < Admin > >").unwrap();
        assert!(user < config, "{expanded}");
        assert!(expanded.contains("pub struct check"), "{expanded}");
    }
}

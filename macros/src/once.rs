use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{FnArg, ItemFn, Type};

/// Expand `#[once]`: the function's body moves into an inner function, which the outer one
/// calls through `laravel::once_for`, keyed by its arguments.
pub(crate) fn expand(function: ItemFn) -> syn::Result<TokenStream> {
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
            "`once` requires a safe async function without generic parameters",
        ));
    }

    let mut parameters = Vec::new();
    let mut bindings = Vec::new();
    for (index, input) in signature.inputs.iter().enumerate() {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "`once` remembers results by the function's arguments, so it can't take `self`",
            ));
        };
        if has_reference(&argument.ty) {
            return Err(syn::Error::new_spanned(
                &argument.ty,
                "`once` remembers results by the function's arguments, which must be owned values, such as a `String` rather than a `&str`",
            ));
        }
        let binding = format_ident!("__laravel_argument_{index}");
        let ty = &argument.ty;
        parameters.push(quote!(#binding: #ty));
        bindings.push(binding);
    }

    let attributes = &function.attrs;
    let visibility = &function.vis;
    let name = &signature.ident;
    let output = &signature.output;
    let inputs = &signature.inputs;
    let body = &function.block;

    let compute = quote! {
        async fn __laravel_compute(#inputs) #output #body
    };
    let call = if bindings.is_empty() {
        quote!(::laravel::once(|| __laravel_compute()).await)
    } else {
        quote!(::laravel::once_for((#(#bindings,)*), |(#(#bindings,)*)| __laravel_compute(#(#bindings),*)).await)
    };

    Ok(quote! {
        #(#attributes)*
        #visibility async fn #name(#(#parameters),*) #output {
            #compute

            #call
        }
    })
}

/// Whether the type borrows for less than `'static`, which a remembered result's key can't.
fn has_reference(ty: &Type) -> bool {
    match ty {
        Type::Reference(reference) => {
            !reference
                .lifetime
                .as_ref()
                .is_some_and(|lifetime| lifetime.ident == "static")
                || has_reference(&reference.elem)
        }
        Type::Path(path) => path.path.segments.iter().any(|segment| match &segment.arguments {
            syn::PathArguments::AngleBracketed(arguments) => arguments.args.iter().any(|argument| match argument {
                syn::GenericArgument::Type(ty) => has_reference(ty),
                syn::GenericArgument::Lifetime(lifetime) => lifetime.ident != "static",
                _ => false,
            }),
            _ => false,
        }),
        Type::Tuple(tuple) => tuple.elems.iter().any(has_reference),
        Type::Slice(slice) => has_reference(&slice.elem),
        Type::Array(array) => has_reference(&array.elem),
        Type::Paren(inner) => has_reference(&inner.elem),
        Type::Group(inner) => has_reference(&inner.elem),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            ("fn team() -> Team {}", "safe async function"),
            ("async fn team<T>() -> T {}", "without generic parameters"),
            ("async fn team(&self) -> Team {}", "can't take `self`"),
            ("async fn user(name: &str) -> User {}", "owned values"),
            ("async fn user(names: Vec<&str>) -> User {}", "owned values"),
            ("async fn user(name: Cow<'_, str>) -> User {}", "owned values"),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }

    #[test]
    fn static_borrows_are_owned_enough() {
        for input in [
            "async fn user(name: &'static str) -> User {}",
            "async fn user(name: Cow<'static, str>) -> User {}",
        ] {
            assert!(expand(syn::parse_str(input).unwrap()).is_ok(), "{input}");
        }
    }

    #[test]
    fn arguments_are_the_key() {
        let expanded = expand(syn::parse_str("async fn user(id: u64, (a, b): (u8, u8)) -> User { todo!() }").unwrap())
            .unwrap()
            .to_string();

        assert!(
            expanded.contains("async fn user (__laravel_argument_0 : u64 , __laravel_argument_1 : (u8 , u8))"),
            "{expanded}"
        );
        assert!(
            expanded.contains("once_for ((__laravel_argument_0 , __laravel_argument_1 ,)"),
            "{expanded}"
        );
        assert!(
            expanded.contains("async fn __laravel_compute (id : u64 , (a , b) : (u8 , u8))"),
            "{expanded}"
        );

        let expanded = expand(syn::parse_str("async fn team() -> Team { todo!() }").unwrap())
            .unwrap()
            .to_string();
        assert!(
            expanded.contains(":: laravel :: once (|| __laravel_compute ())"),
            "{expanded}"
        );
    }
}

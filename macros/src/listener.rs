use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemFn;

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
            "`listener` requires a safe async function without generic parameters",
        ));
    }
    if signature.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            signature,
            "a listener requires an `Event<T>` as its first argument",
        ));
    }
    let name = &signature.ident;
    let conditions = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"));
    Ok(quote! {
        #function
        #(#conditions)*
        ::laravel::event::__inventory::submit! {
            ::laravel::event::__Registration {
                crate_name: env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |events| { events.listen(#name); },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_signatures_have_actionable_errors() {
        for (input, message) in [
            ("fn example() {}", "safe async function"),
            ("async unsafe fn example(e: Event<E>) {}", "safe async function"),
            ("async fn example<T>(e: Event<T>) {}", "without generic parameters"),
            ("async fn example() {}", "first argument"),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}

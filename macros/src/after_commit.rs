use proc_macro2::TokenStream;
use quote::quote;
use syn::DeriveInput;

pub(crate) fn expand(event: DeriveInput) -> syn::Result<TokenStream> {
    if !event.generics.params.is_empty() || event.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &event.generics,
            "`after_commit` requires an event type without generic parameters",
        ));
    }
    let name = &event.ident;

    // The compiler evaluates `cfg` and `cfg_attr` before expanding this, so an excluded event never arrives...
    Ok(quote! {
        #event
        ::laravel::event::__inventory::submit! {
            ::laravel::event::__AfterCommit {
                type_id: || ::std::any::TypeId::of::<#name>(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generic_events_have_actionable_errors() {
        for input in ["struct Example<T>(T);", "struct Example<'a>(&'a str);"] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains("without generic parameters"), "{error}");
        }
    }
}

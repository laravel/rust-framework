use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemStruct, spanned::Spanned};

pub(crate) fn expand(item: ItemStruct) -> syn::Result<TokenStream> {
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            item.generics.span(),
            "`#[stateful_handler]` requires a struct without generic parameters",
        ));
    }

    let name = &item.ident;

    Ok(quote! {
        #item

        impl ::laravel::routing::StatefulHandler for #name {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_implements_stateful_handler() {
        let item: ItemStruct = syn::parse_str("struct HomeController { users: Arc<UserService> }").unwrap();
        let output = expand(item).unwrap().to_string();
        assert!(output.contains("impl :: laravel :: routing :: StatefulHandler for HomeController"));
    }

    #[test]
    fn generics_are_rejected() {
        let item: ItemStruct = syn::parse_str("struct HomeController<T>(T);").unwrap();
        let error = expand(item).unwrap_err().to_string();
        assert!(error.contains("without generic parameters"), "{error}");
    }
}

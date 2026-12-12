use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemFn;
use syn::ext::IdentExt as _;
use syn::parse::{Parse, ParseStream};

/// The `ignore` that `#[wayfinder(ignore)]` takes.
pub(crate) struct Ignore;

impl Parse for Ignore {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let ident: Option<syn::Ident> = input.parse()?;
        match ident {
            Some(ident) if ident == "ignore" && input.is_empty() => Ok(Self),
            _ => Err(input.error("`wayfinder` takes `ignore`, such as `#[laravel::wayfinder(ignore)]`")),
        }
    }
}

/// The handler, and the registration that leaves it out of `wayfinder:generate`.
pub(crate) fn expand(Ignore: Ignore, function: ItemFn) -> syn::Result<TokenStream> {
    let name = function.sig.ident.unraw().to_string();
    Ok(quote! {
        #function

        ::laravel::__wayfinder! {
            ::laravel::__inventory::submit! {
                ::laravel::wayfinder::__Ignored {
                    handler: ::core::concat!(::core::module_path!(), "::", #name),
                }
            }
        }
    })
}

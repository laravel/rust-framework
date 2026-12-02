//! `#[mcp::server]`: turns a server configuration function into a typed `McpServer` handle.

use laravel_rust_macro_support::{is_plain, take_visibility_and_docs};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemFn, ReturnType};

use crate::{documentation, take_cfgs};

pub(crate) fn expand(mut function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if signature.asyncness.is_some()
        || !is_plain(signature)
        || !matches!(signature.output, ReturnType::Default)
    {
        return Err(syn::Error::new_spanned(
            signature,
            "a server function is a plain function such as `fn server(server: &mut Server)`",
        ));
    }
    let name = signature.ident.clone();
    let call = match signature.inputs.len() {
        1 => quote!(#name(__laravel_server)),
        2 => quote!(#name(__laravel_server, __laravel_config)),
        _ => {
            return Err(syn::Error::new_spanned(
                &signature.inputs,
                "a server function takes `&mut Server`, and optionally `&Config`",
            ));
        }
    };
    let (visibility, docs) = take_visibility_and_docs(&mut function);
    let instructions = documentation(&docs);
    let cfgs = take_cfgs(&mut function.attrs);

    Ok(quote! {
        #(#docs)*
        #(#cfgs)*
        #[allow(non_camel_case_types)]
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::default::Default)]
        #visibility struct #name;

        #(#cfgs)*
        impl ::laravel::mcp::McpServer for #name {
            const MODULE: &'static str = ::core::module_path!();
            const VERSION: &'static str = ::core::env!("CARGO_PKG_VERSION");
            const INSTRUCTIONS: &'static str = #instructions;

            fn configure(
                __laravel_server: &mut ::laravel::mcp::Server,
                __laravel_config: &::laravel::config::Config,
            ) {
                #function
                let _ = &__laravel_config;
                #call
            }
        }
    })
}

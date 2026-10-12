use proc_macro2::TokenStream;
use quote::quote;
use syn::{DeriveInput, parse_quote};

pub fn expand(input: DeriveInput) -> TokenStream {
    let name = input.ident;
    let mut generics = input.generics;
    let types = {
        let (_, types, _) = generics.split_for_impl();
        quote! { #types }
    };
    generics.make_where_clause().predicates.push(parse_quote! {
        #name #types: ::laravel::db::__Serialize
    });
    let (implementation, _, constraints) = generics.split_for_impl();

    quote! {
        impl #implementation ::laravel::db::JsonElement for #name #types #constraints {}
        impl #implementation ::laravel::db::__Nullable for #name #types #constraints {
            fn null() -> ::laravel::db::Value<'static> {
                ::laravel::db::Value::Json(None)
            }
        }
        impl #implementation ::core::convert::From<#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: #name #types) -> Self { Self::json(value) }
        }
        impl #implementation ::core::convert::From<&#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: &#name #types) -> Self { Self::json(value) }
        }
        impl #implementation ::core::convert::From<&&#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: &&#name #types) -> Self { Self::json(*value) }
        }
    }
}

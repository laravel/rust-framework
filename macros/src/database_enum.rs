use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`db::Enum` requires a fieldless enum",
        ));
    };
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                "`db::Enum` requires fieldless variants; use `db::Json` for associated data",
            ));
        }
    }

    let name = input.ident;
    let (implementation, types, constraints) = input.generics.split_for_impl();

    Ok(quote! {
        impl #implementation ::laravel::db::JsonElement for #name #types #constraints {}
        impl #implementation ::laravel::db::__Nullable for #name #types #constraints {
            fn null() -> ::laravel::db::Value<'static> {
                ::laravel::db::Value::Text(None)
            }
        }
        impl #implementation ::core::convert::From<#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: #name #types) -> Self { Self::__enum(&value) }
        }
        impl #implementation ::core::convert::From<&#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: &#name #types) -> Self { Self::__enum(value) }
        }
        impl #implementation ::core::convert::From<&&#name #types>
            for ::laravel::db::Value<'_> #constraints
        {
            fn from(value: &&#name #types) -> Self { Self::__enum(*value) }
        }
        impl #implementation ::laravel::db::__DecodeSealed for #name #types #constraints {}
        impl #implementation ::laravel::db::Decode for #name #types #constraints {
            fn decode(row: &::laravel::db::AnyRow, index: usize) -> ::laravel::db::sqlx::Result<Self> {
                ::laravel::db::__decode_enum(row, index)
            }
        }
    })
}

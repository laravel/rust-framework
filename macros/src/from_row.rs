use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr, parse_quote};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    for attr in &input.attrs {
        if attr.path().is_ident("db") {
            return Err(syn::Error::new_spanned(
                attr,
                "FromRow does not support container #[db] attributes",
            ));
        }
    }
    let Data::Struct(data) = input.data else {
        return Err(syn::Error::new_spanned(
            input.ident,
            "FromRow requires a named-field struct",
        ));
    };
    let Fields::Named(fields) = data.fields else {
        return Err(syn::Error::new_spanned(
            input.ident,
            "FromRow requires a named-field struct",
        ));
    };
    let name = input.ident;
    let mut generics = input.generics;
    let mut assignments = Vec::new();
    for field in fields.named {
        let ident = field.ident.as_ref().unwrap();
        let field_name = ident.to_string();
        let mut column = LitStr::new(field_name.strip_prefix("r#").unwrap_or(&field_name), ident.span());
        let mut renamed = false;
        for attr in &field.attrs {
            if !attr.path().is_ident("db") {
                continue;
            }
            if renamed {
                return Err(syn::Error::new_spanned(attr, "duplicate FromRow #[db] attribute"));
            }
            attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("rename") {
                    return Err(meta.error("FromRow supports only #[db(rename = \"column\")]"));
                }
                if renamed {
                    return Err(meta.error("duplicate FromRow rename"));
                }
                column = meta.value()?.parse()?;
                renamed = true;
                Ok(())
            })?;
            if !renamed {
                return Err(syn::Error::new_spanned(attr, "expected #[db(rename = \"column\")]"));
            }
        }
        let ty = &field.ty;
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: ::laravel::db::Decode));
        assignments.push(quote!(#ident: row.try_get::<#ty>(#column)?));
    }
    let (implementation, types, constraints) = generics.split_for_impl();

    Ok(quote! {
        impl #implementation ::laravel::db::FromRow for #name #types #constraints {
            fn from_row(row: &::laravel::db::AnyRow) -> ::laravel::Result<Self> {
                Ok(Self { #(#assignments),* })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_shapes_and_attributes() {
        for input in [
            quote!(
                enum Record {
                    One,
                }
            ),
            quote!(
                struct Record(i64);
            ),
            quote!(
                struct Record;
            ),
            quote!(
                #[db(rename = "records")]
                struct Record {
                    id: i64,
                }
            ),
            quote!(
                struct Record {
                    #[db(default)]
                    id: i64,
                }
            ),
            quote!(
                struct Record {
                    #[db(rename = "a", rename = "b")]
                    id: i64,
                }
            ),
            quote!(
                struct Record {
                    #[db]
                    id: i64,
                }
            ),
            quote!(
                struct Record {
                    #[db(rename = 1)]
                    id: i64,
                }
            ),
        ] {
            assert!(expand(syn::parse2(input).unwrap()).is_err());
        }
    }
}

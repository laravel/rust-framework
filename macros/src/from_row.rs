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
        let mut json = false;
        let mut nullable = false;
        for attr in &field.attrs {
            if !attr.path().is_ident("db") {
                continue;
            }
            let mut populated = false;
            attr.parse_nested_meta(|meta| {
                populated = true;
                if meta.path.is_ident("rename") {
                    if renamed {
                        return Err(meta.error("duplicate FromRow rename"));
                    }
                    column = meta.value()?.parse()?;
                    renamed = true;
                } else if meta.path.is_ident("json") {
                    if json {
                        return Err(meta.error("duplicate FromRow json"));
                    }
                    json = true;
                    if meta.input.peek(syn::token::Paren) {
                        meta.parse_nested_meta(|option| {
                            if !option.path.is_ident("nullable") || nullable {
                                return Err(option.error("expected a single nullable option"));
                            }
                            nullable = true;
                            Ok(())
                        })?;
                        if !nullable {
                            return Err(meta.error("expected json(nullable)"));
                        }
                    }
                } else {
                    return Err(meta.error("FromRow supports #[db(rename = \"column\")] and #[db(json)]"));
                }
                Ok(())
            })?;
            if !populated {
                return Err(syn::Error::new_spanned(attr, "expected rename or json"));
            }
        }
        let ty = &field.ty;
        let decoded = if nullable {
            let inner = match ty {
                syn::Type::Path(path) => path.path.segments.last().and_then(|segment| {
                    if segment.ident != "Option" {
                        return None;
                    }
                    match &segment.arguments {
                        syn::PathArguments::AngleBracketed(arguments) if arguments.args.len() == 1 => {
                            match arguments.args.first() {
                                Some(syn::GenericArgument::Type(inner)) => Some(inner),
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                }),
                _ => None,
            }
            .ok_or_else(|| syn::Error::new_spanned(ty, "json(nullable) requires an Option<T> field"))?;
            quote!(::core::option::Option<::laravel::db::Json<#inner>>)
        } else if json {
            quote!(::laravel::db::Json<#ty>)
        } else {
            quote!(#ty)
        };
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#decoded: ::laravel::db::Decode));
        let unwrap = if nullable {
            Some(quote!(.map(|value| value.0)))
        } else {
            json.then(|| quote!(.0))
        };
        assignments.push(quote!(#ident: row.try_get::<#decoded>(#column)? #unwrap));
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
            quote!(
                struct Record {
                    #[db(json, json)]
                    value: String,
                }
            ),
            quote!(
                struct Record {
                    #[db(json)]
                    #[db(json)]
                    value: String,
                }
            ),
            quote!(
                struct Record {
                    #[db(json = true)]
                    value: String,
                }
            ),
            quote!(
                struct Record {
                    #[db(json(unknown))]
                    value: String,
                }
            ),
            quote!(
                struct Record {
                    #[db(json(nullable))]
                    value: String,
                }
            ),
            quote!(
                struct Record {
                    #[db(json(nullable, nullable))]
                    value: Option<String>,
                }
            ),
            quote!(
                struct Record {
                    #[db(json())]
                    value: Option<String>,
                }
            ),
        ] {
            assert!(expand(syn::parse2(input).unwrap()).is_err());
        }
    }
}

//! `#[model(searchable)]` and the `#[search(..)]` marks on a model's fields.

use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Field, Ident, LitInt, LitStr, Meta};

use crate::model::Column;

/// `searchable` or `searchable(index = "..")` in `#[model(..)]`.
#[derive(Default)]
pub(crate) struct Searchable {
    index: Option<LitStr>,
}

impl Searchable {
    pub(crate) fn parse(meta: &Meta) -> syn::Result<Self> {
        let mut searchable = Self::default();
        if let Meta::List(list) = meta {
            list.parse_nested_meta(|option| {
                if !option.path.is_ident("index") {
                    return Err(option.error("`searchable` takes `index`, as in `searchable(index = \"articles\")`"));
                }
                if searchable.index.is_some() {
                    return Err(option.error("`index` is given twice"));
                }
                searchable.index = Some(option.value()?.parse()?);
                Ok(())
            })?;
        }

        Ok(searchable)
    }
}

/// How a search matches a marked field as text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Matching {
    Contains,
    Prefix,
    FullText,
}

/// A field's `#[search(..)]` mark.
pub(crate) struct Mark {
    span: Span,
    text: Option<Matching>,
    weight: Option<LitInt>,
    filter: bool,
    sort: bool,
}

const MARKS: &str = "`prefix`, `full_text`, `weight = 3`, `filter`, or `sort`";

impl Mark {
    /// Read and remove the field's `#[search(..)]` attribute.
    pub(crate) fn take(field: &mut Field) -> syn::Result<Option<Self>> {
        let Some(position) = field.attrs.iter().position(|attr| attr.path().is_ident("search")) else {
            return Ok(None);
        };
        let attr = field.attrs.remove(position);
        if let Some(again) = field.attrs.iter().find(|attr| attr.path().is_ident("search")) {
            return Err(syn::Error::new_spanned(
                again,
                "a field takes one `#[search(..)]`; combine the marks",
            ));
        }
        let mut mark = Self {
            span: attr.span(),
            text: None,
            weight: None,
            filter: false,
            sort: false,
        };
        let mut matches_text = matches!(attr.meta, Meta::Path(_));
        if let Meta::List(list) = &attr.meta {
            list.parse_nested_meta(|option| {
                let name = option.path.get_ident().map(ToString::to_string).unwrap_or_default();
                let repeated = || option.error(format!("`{name}` is given twice"));
                match name.as_str() {
                    "prefix" | "full_text" => {
                        if mark.text.is_some() {
                            return Err(option.error("a field takes one of `prefix` and `full_text`"));
                        }
                        mark.text = Some(if name == "prefix" {
                            Matching::Prefix
                        } else {
                            Matching::FullText
                        });
                    }
                    "weight" => {
                        if mark.weight.is_some() {
                            return Err(repeated());
                        }
                        let weight: LitInt = option.value()?.parse()?;
                        if weight.base10_parse::<u32>()? == 0 {
                            return Err(syn::Error::new_spanned(
                                &weight,
                                "`weight` is a whole number of at least 1",
                            ));
                        }
                        mark.weight = Some(weight);
                        matches_text = true;
                    }
                    "filter" if mark.filter => return Err(repeated()),
                    "filter" => mark.filter = true,
                    "sort" if mark.sort => return Err(repeated()),
                    "sort" => mark.sort = true,
                    _ => return Err(option.error(format!("unknown search mark: expected {MARKS}"))),
                }
                Ok(())
            })?;
        }
        if matches_text && mark.text.is_none() {
            mark.text = Some(Matching::Contains);
        }
        if mark.text.is_none() && !mark.filter && !mark.sort {
            return Err(syn::Error::new(
                mark.span,
                format!("`#[search(..)]` needs a mark: write `#[search]` to match the field as text, or {MARKS}"),
            ));
        }

        Ok(Some(mark))
    }

    pub(crate) const fn span(&self) -> Span {
        self.span
    }
}

/// The searchable model's declaration, its `search` method, and its registration.
pub(crate) fn expand(
    name: &Ident,
    vis: &syn::Visibility,
    table: &LitStr,
    searchable: &Searchable,
    marked: &[(&Column, Mark)],
    key: &Column,
) -> syn::Result<TokenStream> {
    if !marked.iter().any(|(_, mark)| mark.text.is_some()) {
        return Err(syn::Error::new_spanned(
            name,
            "`#[model(searchable)]` needs a field that a search matches as text: mark one with `#[search]`, \
             `#[search(prefix)]`, or `#[search(full_text)]`",
        ));
    }
    let index = searchable.index.clone().unwrap_or_else(|| table.clone());
    let fields = marked.iter().map(|(column, mark)| {
        let Column { ty, name, .. } = column;
        let text = match mark.text {
            None => quote!(::core::option::Option::None),
            Some(Matching::Contains) => quote!(::core::option::Option::Some(::laravel::search::Text::Contains)),
            Some(Matching::Prefix) => quote!(::core::option::Option::Some(::laravel::search::Text::Prefix)),
            Some(Matching::FullText) => quote!(::core::option::Option::Some(::laravel::search::Text::FullText)),
        };
        let weight = mark.weight.as_ref().map_or_else(|| quote!(1), |weight| quote!(#weight));
        let (filter, sort) = (mark.filter, mark.sort);
        quote_spanned! {ty.span()=>
            ::laravel::search::Field {
                name: #name,
                kind: <#ty as ::laravel::search::__FieldType>::KIND,
                optional: <#ty as ::laravel::search::__FieldType>::OPTIONAL,
                text: #text,
                weight: #weight,
                filter: #filter,
                sort: #sort,
            }
        }
    });
    // A search matches the key by equality, so only other text fields must hold text...
    let texts = marked
        .iter()
        .filter(|(column, mark)| mark.text.is_some() && column.ident != key.ident)
        .map(|(column, _)| {
            let ty = &column.ty;
            quote_spanned!(ty.span()=> ::laravel::search::__text::<#ty>();)
        });
    let doc = format!(
        "Start a search of the `{}` index for `terms`.\n\nNarrow the search with `filter`, then run it with `get`, \
         `first`, `keys`, `paginate`, or `simple_paginate`.",
        index.value()
    );

    Ok(quote! {
        impl ::laravel::search::__Declared for #name {
            const __INDEX: &'static str = #index;
            const __FIELDS: &'static [::laravel::search::Field] = &[#(#fields),*];
        }

        const _: () = { #(#texts)* };

        impl #name {
            #[doc = #doc]
            #vis fn search(terms: impl ::core::convert::Into<::std::string::String>) -> ::laravel::search::Query<Self> {
                ::laravel::search::Query::__new(terms)
            }
        }

        ::laravel::__inventory::submit! {
            ::laravel::search::__Registration::new::<#name>()
        }
    })
}

/// The error for `#[model(searchable)]` when the `search` feature is off.
pub(crate) fn disabled(span: Span) -> TokenStream {
    quote_spanned! {span=>
        ::core::compile_error!("`#[model(searchable)]` needs the `search` feature: enable it on `laravel-rust`, as in `laravel-rust = { version = \"0.1\", features = [\"search\"] }`");
    }
}

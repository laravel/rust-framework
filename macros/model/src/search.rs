//! `#[model(searchable)]` and the `#[search(..)]` marks on a model's fields.

use proc_macro2::{Span, TokenStream};
use quote::ToTokens as _;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt as _;
use syn::spanned::Spanned;
use syn::{Field, Ident, LitInt, LitStr, Meta};

use crate::model::Column;

/// `searchable`, `searchable(index = "..")`, or `searchable(document = PostDocument)` in
/// `#[model(..)]`.
#[derive(Default)]
pub(crate) struct Searchable {
    index: Option<LitStr>,
    document: Option<syn::Path>,
}

impl Searchable {
    pub(crate) fn parse(meta: &Meta) -> syn::Result<Self> {
        let mut searchable = Self::default();
        if let Meta::List(list) = meta {
            list.parse_nested_meta(|option| {
                if option.path.is_ident("index") {
                    if searchable.index.is_some() {
                        return Err(option.error("`index` is given twice"));
                    }
                    searchable.index = Some(option.value()?.parse()?);
                } else if option.path.is_ident("document") {
                    if searchable.document.is_some() {
                        return Err(option.error("`document` is given twice"));
                    }
                    searchable.document = Some(option.value()?.parse()?);
                } else {
                    return Err(option.error(
                        "`searchable` takes `index` and `document`, as in `searchable(index = \"articles\")` or \
                         `searchable(document = PostDocument)`",
                    ));
                }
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
#[derive(Clone)]
pub(crate) struct Mark {
    span: Span,
    text: Option<Matching>,
    weight: Option<LitInt>,
    filter: bool,
    sort: bool,
    /// The dimensions of `#[search(embedding, dimensions = N)]`.
    embedding: Option<LitInt>,
}

const MARKS: &str = "`text`, `prefix`, `full_text`, `weight = 3`, `filter`, `sort`, or `embedding, dimensions = 1536`";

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

        Self::parse(&attr).map(Some)
    }

    /// Read a field's `#[search(..)]` attribute.
    pub(crate) fn parse(attr: &syn::Attribute) -> syn::Result<Self> {
        let mut mark = Self {
            span: attr.span(),
            text: None,
            weight: None,
            filter: false,
            sort: false,
            embedding: None,
        };
        let mut embedding = None;
        let mut dimensions = None;
        let mut matches_text = matches!(attr.meta, Meta::Path(_));
        let mut text_mark = false;
        if let Meta::List(list) = &attr.meta {
            list.parse_nested_meta(|option| {
                let name = option.path.get_ident().map(ToString::to_string).unwrap_or_default();
                let repeated = || option.error(format!("`{name}` is given twice"));
                match name.as_str() {
                    "text" if text_mark => return Err(repeated()),
                    "text" => {
                        text_mark = true;
                        matches_text = true;
                    }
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
                    "embedding" if embedding.is_some() => return Err(repeated()),
                    "embedding" => embedding = Some(option.path.span()),
                    "dimensions" => {
                        if dimensions.is_some() {
                            return Err(repeated());
                        }
                        let value: LitInt = option.value()?.parse()?;
                        if value.base10_parse::<u32>()? == 0 {
                            return Err(syn::Error::new_spanned(
                                &value,
                                "`dimensions` is a whole number of at least 1",
                            ));
                        }
                        dimensions = Some(value);
                    }
                    _ => return Err(option.error(format!("unknown search mark: expected {MARKS}"))),
                }
                Ok(())
            })?;
        }
        match (embedding, dimensions) {
            (Some(_), Some(dimensions)) => {
                if matches_text || mark.text.is_some() || mark.filter || mark.sort {
                    return Err(syn::Error::new(
                        mark.span,
                        "`embedding` marks the field that holds the row's embedding, which a search doesn't match, \
                         weigh, filter, or sort by: write `#[search(embedding, dimensions = N)]` alone",
                    ));
                }
                mark.embedding = Some(dimensions);
                return Ok(mark);
            }
            (Some(span), None) => {
                return Err(syn::Error::new(
                    span,
                    "`embedding` needs the vector column's dimensions, such as \
                     `#[search(embedding, dimensions = 1536)]`",
                ));
            }
            (None, Some(dimensions)) => {
                return Err(syn::Error::new_spanned(
                    dimensions,
                    "`dimensions` gives an embedding's dimensions: write `#[search(embedding, dimensions = 1536)]`",
                ));
            }
            (None, None) => {}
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

        Ok(mark)
    }

    pub(crate) const fn span(&self) -> Span {
        self.span
    }
}

/// A marked field: its Rust name, type, column name, and mark.
pub(crate) struct Marked<'a> {
    pub(crate) ident: &'a Ident,
    pub(crate) ty: &'a TokenStream,
    pub(crate) name: &'a LitStr,
    pub(crate) mark: Mark,
}

/// The `Field` declarations of the marked fields, checks that the text fields hold text, and the
/// body of `__fields`, which reads each marked field's value.
fn declare(marked: &[Marked<'_>]) -> (Vec<TokenStream>, Vec<TokenStream>, TokenStream) {
    let fields = marked
        .iter()
        .map(|Marked { ty, name, mark, .. }| {
            if let Some(dimensions) = &mark.embedding {
                return quote_spanned! {ty.span()=>
                    ::laravel::search::Field {
                        name: #name,
                        kind: ::laravel::search::Kind::Vector { dimensions: #dimensions },
                        optional: true,
                        text: ::core::option::Option::None,
                        weight: 1,
                        filter: false,
                        sort: false,
                    }
                };
            }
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
        })
        .collect();
    let texts = marked
        .iter()
        .filter(|marked| marked.mark.text.is_some())
        .map(|Marked { ty, .. }| quote_spanned!(ty.span()=> ::laravel::search::__text::<#ty>();))
        .collect();
    let values = marked.iter().map(|Marked { ident, ty, name, mark }| {
        let json = if mark.embedding.is_some() {
            quote_spanned!(ty.span()=> <#ty as ::laravel::search::__Embedding>::__json(&self.#ident))
        } else {
            quote_spanned!(ty.span()=> <#ty as ::laravel::search::__FieldType>::__json(&self.#ident))
        };
        quote! {
            values.insert(::std::string::String::from(#name), #json);
        }
    });
    let body = quote! {
        let mut values = ::laravel::search::__Values::new();
        #(#values)*
        values
    };

    (fields, texts, body)
}

/// The error for a text mark on the model's key, which a search doesn't match.
fn key_marked_text(span: Span, model: &Ident, key: &Ident) -> syn::Error {
    syn::Error::new(
        span,
        format!(
            "`{key}` is `{model}`'s key, which a search doesn't match as text: remove its `#[search]`, `prefix`, or \
             `full_text` mark, and look a row up by its key in your handler when a query is an ID"
        ),
    )
}

fn needs_text(span: &impl quote::ToTokens, what: &str) -> syn::Error {
    syn::Error::new_spanned(
        span,
        format!(
            "{what} needs a field that a search matches as text: mark one with `#[search]`, `#[search(prefix)]`, \
             or `#[search(full_text)]`"
        ),
    )
}

/// The searchable model's declaration, its `search` method, and its registration.
pub(crate) fn expand(
    name: &Ident,
    vis: &syn::Visibility,
    table: &LitStr,
    searchable: &Searchable,
    marked: &[Marked<'_>],
    key: &Column,
) -> syn::Result<TokenStream> {
    let index = searchable.index.clone().unwrap_or_else(|| table.clone());
    let (key_ty, key_name) = (&key.ty, &key.name);
    if let Some(on_key) = marked
        .iter()
        .find(|marked| marked.ident == &key.ident && marked.mark.text.is_some())
    {
        // The model expands as if its key were unmarked, so code that uses the model compiles
        // and the mark's error is the only one.
        let error = key_marked_text(on_key.mark.span, name, &key.ident).into_compile_error();
        let rest: Vec<Marked<'_>> = marked
            .iter()
            .filter(|marked| marked.ident != &key.ident)
            .map(|marked| Marked {
                mark: marked.mark.clone(),
                ..*marked
            })
            .collect();
        let expanded = expand(name, vis, table, searchable, &rest, key).unwrap_or_else(syn::Error::into_compile_error);
        return Ok(quote!(#expanded #error));
    }
    let mut embeddings = marked.iter().filter(|marked| marked.mark.embedding.is_some());
    if let (Some(first), Some(second)) = (embeddings.next(), embeddings.next()) {
        return Err(syn::Error::new(
            second.mark.span,
            format!(
                "a model has one embedding field, and `{}` is already marked `embedding`; remove this mark",
                first.ident
            ),
        ));
    }
    let declared = if let Some(document) = &searchable.document {
        if let Some(marked) = marked.iter().find(|marked| marked.mark.embedding.is_none()) {
            return Err(syn::Error::new(
                marked.mark.span,
                "a model with a search document carries only an `embedding` mark: move this mark to the document's \
                 field",
            ));
        }
        let document_fields = quote!(<#document as ::laravel::search::__Document>::__FIELDS);
        let document_values = quote! {
            ::laravel::search::__Document::__fields(&<#document as ::core::convert::From<&Self>>::from(self))
        };
        // The embedding stays on the model's vector column, after the document's fields.
        let (fields, body) = if marked.is_empty() {
            (document_fields, document_values)
        } else {
            let (embedding, _, values) = declare(marked);
            (
                quote! {{
                    const DOCUMENT: &[::laravel::search::Field] = #document_fields;
                    const FIELDS: [::laravel::search::Field; DOCUMENT.len() + 1] =
                        ::laravel::search::__with_embedding(DOCUMENT, #(#embedding)*);
                    &FIELDS
                }},
                quote! {
                    let mut document = #document_values;
                    document.extend({ #values });
                    document
                },
            )
        };
        let document_name = document
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        quote! {
            impl ::laravel::search::__Declared for #name {
                const __INDEX: &'static str = #index;
                const __KEY: ::laravel::search::Kind = <#key_ty as ::laravel::search::__FieldType>::KIND;
                const __KEY_NAME: &'static str = #key_name;
                const __FIELDS: &'static [::laravel::search::Field] = #fields;
                const __DOCUMENT: ::core::option::Option<&'static str> = ::core::option::Option::Some(#document_name);

                fn __fields(&self) -> ::laravel::search::__Values {
                    #body
                }
            }

            // The document's text fields aren't the model's key, and hold text...
            const _: () = <#document as ::laravel::search::__Checked<#name>>::__CHECKED;
        }
    } else {
        if !marked.iter().any(|marked| marked.mark.text.is_some()) {
            return Err(needs_text(name, "`#[model(searchable)]`"));
        }
        let (fields, texts, body) = declare(marked);
        quote! {
            impl ::laravel::search::__Declared for #name {
                const __INDEX: &'static str = #index;
                const __KEY: ::laravel::search::Kind = <#key_ty as ::laravel::search::__FieldType>::KIND;
                const __KEY_NAME: &'static str = #key_name;
                const __FIELDS: &'static [::laravel::search::Field] = &[#(#fields),*];
                const __DOCUMENT: ::core::option::Option<&'static str> = ::core::option::Option::None;

                fn __fields(&self) -> ::laravel::search::__Values {
                    #body
                }
            }

            const _: () = { #(#texts)* };
        }
    };
    let doc = format!(
        "Start a search of the `{}` index for `terms`.\n\nNarrow the search with `filter`, then run it with `get`, \
         `first`, `keys`, `paginate`, or `simple_paginate`.",
        index.value()
    );

    Ok(quote! {
        #declared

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

/// `#[derive(search::Document)]`: a search document's marked fields, under their field names.
pub(crate) fn derive_document(item: syn::DeriveInput) -> syn::Result<TokenStream> {
    let syn::Data::Struct(syn::DataStruct {
        fields: syn::Fields::Named(named),
        ..
    }) = &item.data
    else {
        return Err(syn::Error::new_spanned(
            &item.ident,
            "`#[derive(search::Document)]` goes on a struct with named fields",
        ));
    };
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "`#[derive(search::Document)]` requires a struct without generic parameters",
        ));
    }
    let mut parsed = Vec::new();
    for field in &named.named {
        let mut marks = field.attrs.iter().filter(|attr| attr.path().is_ident("search"));
        let Some(attr) = marks.next() else {
            continue;
        };
        if let Some(again) = marks.next() {
            return Err(syn::Error::new_spanned(
                again,
                "a field takes one `#[search(..)]`; combine the marks",
            ));
        }
        let ident = field.ident.as_ref().expect("named fields have names");
        let name = LitStr::new(&ident.unraw().to_string(), ident.span());
        let ty = field.ty.to_token_stream();
        let mark = Mark::parse(attr)?;
        if mark.embedding.is_some() {
            return Err(syn::Error::new(
                mark.span,
                "a search document can't hold an embedding: a sync stores it in the model's own \
                 `Option<db::Vector>` column, so mark that field `#[search(embedding, dimensions = N)]` on the model",
            ));
        }
        parsed.push((ident, ty, name, mark));
    }
    let marked: Vec<Marked<'_>> = parsed
        .iter()
        .map(|(ident, ty, name, mark)| Marked {
            ident,
            ty,
            name,
            mark: mark.clone(),
        })
        .collect();
    if !marked.iter().any(|marked| marked.mark.text.is_some()) {
        return Err(needs_text(&item.ident, "a search document"));
    }
    let (fields, _, body) = declare(&marked);
    let name = &item.ident;
    // Each check panics at its field, and only the model knows its key, so the model evaluates
    // them. The key's error replaces the text error of a key such as a `Uuid`.
    let checks = marked
        .iter()
        .filter(|marked| marked.mark.text.is_some())
        .map(|Marked { ident, ty, name, .. }| {
            let key = format!(
                "`{ident}` is the model's key, which a search doesn't match as text: remove its `#[search]`, \
                 `prefix`, or `full_text` mark, and look a row up by its key in your handler when a query is an ID"
            );
            let text = format!(
                "`#[search]` matches text, and `{ident}` isn't text: match a `String` field as text, or mark a field \
                 of another type `#[search(filter)]` or `#[search(sort)]`"
            );
            quote_spanned! {ident.span()=>
                if ::laravel::search::__is_key::<__M>(#name) {
                    ::core::panic!(#key);
                } else if !::laravel::search::__is_text::<#ty>() {
                    ::core::panic!(#text);
                }
            }
        });

    Ok(quote! {
        impl ::laravel::search::__Document for #name {
            const __FIELDS: &'static [::laravel::search::Field] = &[#(#fields),*];

            fn __fields(&self) -> ::laravel::search::__Values {
                #body
            }
        }

        impl<__M: ::laravel::search::__Declared> ::laravel::search::__Checked<__M> for #name {
            const __CHECKED: () = { #(#checks)* };
        }
    })
}

/// The error for `#[model(searchable)]` when the `search` feature is off.
pub(crate) fn disabled(span: Span) -> TokenStream {
    quote_spanned! {span=>
        ::core::compile_error!("`#[model(searchable)]` needs the `search` feature: enable it on `laravel-rust`, as in `laravel-rust = { version = \"0.1\", features = [\"search\"] }`");
    }
}

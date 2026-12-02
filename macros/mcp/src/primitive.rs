//! `#[mcp::tool]`, `#[mcp::prompt]`, `#[mcp::resource]`, and `#[mcp::app]`: turn an async
//! function into a compile-time typed MCP primitive handle.

use laravel_rust_macro_support::{is_named, option_inner, require_async, take_visibility_and_docs, type_argument};
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, ExprLit, FnArg, ItemFn, Lit, LitStr, Meta, Pat, PatType, ReturnType, Token, Type};

use crate::{documentation, take_cfgs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Tool,
    Prompt,
    Resource,
    App,
}

impl Kind {
    const fn attr(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Prompt => "prompt",
            Self::Resource => "resource",
            Self::App => "app",
        }
    }

    const fn allowed_options(self) -> &'static [&'static str] {
        match self {
            Self::Tool => &[
                "name",
                "title",
                "read_only",
                "destructive",
                "idempotent",
                "open_world",
                "meta",
                "when",
                "renders",
                "visible_to",
            ],
            Self::Prompt => &["name", "title", "meta", "when"],
            Self::Resource => &[
                "name",
                "title",
                "mime_type",
                "audience",
                "priority",
                "last_modified",
                "meta",
                "when",
            ],
            Self::App => &[
                "name",
                "title",
                "meta",
                "when",
                "connect_domains",
                "resource_domains",
                "frame_domains",
                "base_uri_domains",
                "permissions",
                "libraries",
                "prefers_border",
                "domain",
            ],
        }
    }
}

pub(crate) struct Options {
    uri: Option<LitStr>,
    options: Vec<Meta>,
}

impl Parse for Options {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let uri = if input.peek(LitStr) {
            let uri = input.parse()?;
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
            Some(uri)
        } else {
            None
        };
        let options = Punctuated::<Meta, Token![,]>::parse_terminated(input)?
            .into_iter()
            .collect();
        Ok(Self { uri, options })
    }
}

enum Param {
    Input {
        ident: syn::Ident,
        ty: Box<Type>,
        attrs: Vec<Attribute>,
        complete: Option<Box<Expr>>,
    },
    Valid(Box<Type>),
    Extractor(Box<Type>),
}

const EXTRACTORS: [&str; 6] = ["Inject", "Section", "Auth", "Authenticated", "Progress", "Request"];

fn is_extractor(ty: &Type) -> bool {
    let check = option_inner(ty).unwrap_or(ty);
    EXTRACTORS.iter().any(|name| is_named(check, name))
}

fn parse_params(function: &mut ItemFn) -> syn::Result<Vec<Param>> {
    let mut params = Vec::new();
    for input in &mut function.sig.inputs {
        let FnArg::Typed(PatType { attrs, pat, ty, .. }) = input else {
            return Err(syn::Error::new_spanned(input, "an MCP function can't take `self`"));
        };
        let marked = attrs.iter().any(|a| a.path().is_ident("extract"));
        attrs.retain(|a| !a.path().is_ident("extract"));
        let (field_attrs, kept): (Vec<_>, Vec<_>) = std::mem::take(attrs).into_iter().partition(|a| {
            ["doc", "validate", "serde", "schemars", "complete"]
                .iter()
                .any(|name| a.path().is_ident(name))
        });
        *attrs = kept;
        let ty = (**ty).clone();

        if let Some(inner) = type_argument(&ty, "Valid") {
            if !field_attrs.is_empty() {
                return Err(syn::Error::new_spanned(
                    &field_attrs[0],
                    "a `Valid<T>` input is documented on `T`'s fields",
                ));
            }
            params.push(Param::Valid(Box::new(inner.clone())));
            continue;
        }
        if marked || is_extractor(&ty) {
            if !field_attrs.is_empty() {
                return Err(syn::Error::new_spanned(
                    &field_attrs[0],
                    "only input parameters take doc comments, `#[validate(..)]`, `#[serde(..)]`, or `#[complete(..)]`",
                ));
            }
            params.push(Param::Extractor(Box::new(ty)));
            continue;
        }
        if matches!(ty, Type::Reference(_)) {
            return Err(syn::Error::new_spanned(
                &ty,
                "MCP input parameters must be owned types (for example `String` instead of `&str`), or mark custom extractors with `#[extract]`",
            ));
        }
        let Pat::Ident(pattern) = &**pat else {
            return Err(syn::Error::new_spanned(
                pat,
                "an MCP input parameter must be a plain identifier",
            ));
        };
        let mut complete = None;
        let mut attrs = Vec::new();
        for attr in field_attrs {
            if attr.path().is_ident("complete") {
                complete = Some(Box::new(attr.parse_args::<Expr>()?));
            } else {
                attrs.push(attr);
            }
        }
        params.push(Param::Input {
            ident: pattern.ident.clone(),
            ty: Box::new(ty),
            attrs,
            complete,
        });
    }

    let valid = params.iter().filter(|p| matches!(p, Param::Valid(_))).count();
    let plain = params.iter().any(|p| matches!(p, Param::Input { .. }));
    if valid > 1 || (valid == 1 && plain) {
        return Err(syn::Error::new_spanned(
            &function.sig.inputs,
            "an MCP function takes plain input parameters or one `Valid<T>`, not both",
        ));
    }
    Ok(params)
}

fn kebab(name: &str) -> String {
    name.trim_start_matches("r#").replace('_', "-")
}

fn expr_list(value: &Expr) -> syn::Result<Vec<Tokens>> {
    let Expr::Array(array) = value else {
        return Err(syn::Error::new_spanned(value, "expected a list `[..]`"));
    };
    Ok(array.elems.iter().map(|el| quote!(#el)).collect())
}

fn variants(value: &Expr, path: Tokens) -> syn::Result<Vec<Tokens>> {
    let Expr::Array(array) = value else {
        return Err(syn::Error::new_spanned(value, "expected a list `[..]`"));
    };
    array
        .elems
        .iter()
        .map(|el| match el {
            Expr::Path(variant) => Ok(quote!(#path::#variant)),
            other => Err(syn::Error::new_spanned(other, "expected a variant name")),
        })
        .collect()
}

fn bool_opt(meta: &Meta) -> syn::Result<bool> {
    match meta {
        Meta::Path(_) => Ok(true),
        Meta::NameValue(nv) => match &nv.value {
            Expr::Lit(ExprLit { lit: Lit::Bool(b), .. }) => Ok(b.value),
            other => Err(syn::Error::new_spanned(other, "expected `true` or `false`")),
        },
        Meta::List(list) => Err(syn::Error::new_spanned(list, "expected `true` or `false`")),
    }
}

fn value_opt(meta: &Meta) -> syn::Result<&Expr> {
    match meta {
        Meta::NameValue(nv) => Ok(&nv.value),
        other => Err(syn::Error::new_spanned(other, "expected `option = value`")),
    }
}

/// Parses `{name}` and `{name:field}` placeholders from a resource URI template, returning the
/// wire URI template (with `:field` stripped) and each `(name, field)` pair.
fn parse_template(raw: &str) -> (String, Vec<(String, Option<String>)>) {
    let mut wire = String::with_capacity(raw.len());
    let mut vars = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        wire.push_str(&rest[..start]);
        let inner = &rest[start + 1..start + len];
        let (name, field) = match inner.split_once(':') {
            Some((name, field)) => (name.to_owned(), Some(field.to_owned())),
            None => (inner.to_owned(), None),
        };
        wire.push('{');
        wire.push_str(&name);
        wire.push('}');
        vars.push((name, field));
        rest = &rest[start + len + 1..];
    }
    wire.push_str(rest);
    (wire, vars)
}

pub(crate) fn expand(kind: Kind, options: Options, mut function: ItemFn) -> syn::Result<Tokens> {
    require_async(
        &function.sig,
        format_args!(
            "`#[mcp::{}]` goes on a safe async function without generic parameters",
            kind.attr()
        ),
    )?;
    let uri = match (kind, &options.uri) {
        (Kind::Tool | Kind::Prompt, Some(uri)) => {
            return Err(syn::Error::new_spanned(uri, format!("a {} takes no URI", kind.attr())));
        }
        (Kind::Resource | Kind::App, None) => {
            return Err(syn::Error::new_spanned(
                &function.sig.ident,
                format!(
                    "a {} needs a URI, such as `#[mcp::{}(\"weather://guidelines\")]`",
                    kind.attr(),
                    kind.attr()
                ),
            ));
        }
        (_, uri) => uri.clone(),
    };
    if kind == Kind::App && uri.as_ref().is_some_and(|u| !u.value().starts_with("ui://")) {
        return Err(syn::Error::new_spanned(uri, "an app's URI starts with `ui://`"));
    }

    let ident = function.sig.ident.clone();
    let (visibility, docs) = take_visibility_and_docs(&mut function);
    let description = documentation(&docs);
    let cfgs = take_cfgs(&mut function.attrs);
    let params = parse_params(&mut function)?;
    let output = match &function.sig.output {
        ReturnType::Type(_, ty) => quote!(#ty),
        ReturnType::Default => quote!(()),
    };

    let (wire_uri, template_vars) = uri.as_ref().map(|u| parse_template(&u.value())).unwrap_or_default();

    let default_name = kebab(&ident.to_string());
    let mut name_expr: Tokens = quote!(#default_name);
    let mut builder_ops = Vec::new();
    let mut app_ops = Vec::new();

    for option in &options.options {
        let key = option.path().get_ident().map(ToString::to_string).unwrap_or_default();
        if !kind.allowed_options().contains(&key.as_str()) {
            return Err(syn::Error::new_spanned(
                option.path(),
                format!(
                    "`{key}` isn't an option of `#[mcp::{}]`; it takes {}",
                    kind.attr(),
                    kind.allowed_options().join(", ")
                ),
            ));
        }
        match key.as_str() {
            "name" => {
                let v = value_opt(option)?;
                name_expr = quote!(#v);
            }
            "title" | "meta" | "mime_type" | "priority" | "last_modified" | "when" | "renders" => {
                let v = value_opt(option)?;
                let method = format_ident!("{key}");
                builder_ops.push(quote!(.#method(#v)));
            }
            "read_only" => {
                if bool_opt(option)? {
                    builder_ops.push(quote!(.read_only()));
                }
            }
            "idempotent" => {
                if bool_opt(option)? {
                    builder_ops.push(quote!(.idempotent()));
                }
            }
            "destructive" => {
                let flag = bool_opt(option)?;
                builder_ops.push(quote!(.destructive(#flag)));
            }
            "open_world" => {
                let flag = bool_opt(option)?;
                builder_ops.push(quote!(.open_world(#flag)));
            }
            "visible_to" => {
                let vals = variants(value_opt(option)?, quote!(::laravel::mcp::Visibility))?;
                builder_ops.push(quote!(.visible_to([#(#vals),*])));
            }
            "audience" => {
                let vals = variants(value_opt(option)?, quote!(::laravel::mcp::Role))?;
                builder_ops.push(quote!(.audience([#(#vals),*])));
            }
            "connect_domains" | "resource_domains" | "frame_domains" | "base_uri_domains" => {
                let vals = expr_list(value_opt(option)?)?;
                let method = format_ident!("{key}");
                app_ops.push(quote!(.#method([#(#vals),*])));
            }
            "permissions" => {
                let vals = variants(value_opt(option)?, quote!(::laravel::mcp::Permission))?;
                app_ops.push(quote!(.permissions([#(#vals),*])));
            }
            "libraries" => {
                let vals = variants(value_opt(option)?, quote!(::laravel::mcp::Library))?;
                app_ops.push(quote!(.libraries([#(#vals),*])));
            }
            "prefers_border" => {
                let flag = bool_opt(option)?;
                app_ops.push(quote!(.prefers_border(#flag)));
            }
            "domain" => match value_opt(option)? {
                Expr::Lit(ExprLit { lit: Lit::Bool(b), .. }) if !b.value => {
                    app_ops.push(quote!(.without_domain()));
                }
                domain => app_ops.push(quote!(.domain(#domain))),
            },
            _ => unreachable!("checked above"),
        }
    }

    let completions: Vec<Tokens> = params
        .iter()
        .filter_map(|p| match p {
            Param::Input {
                ident,
                complete: Some(complete),
                ..
            } => {
                let arg = ident.to_string();
                Some(quote!(.complete(#arg, #complete)))
            }
            _ => None,
        })
        .collect();
    if kind == Kind::Tool && !completions.is_empty() {
        return Err(syn::Error::new_spanned(
            &ident,
            "only prompts and resources complete their arguments",
        ));
    }

    let primitive_ty = match kind {
        Kind::Tool => quote!(::laravel::mcp::Tool),
        Kind::Prompt => quote!(::laravel::mcp::Prompt),
        Kind::Resource | Kind::App => quote!(::laravel::mcp::Resource),
    };
    let mut builder = match kind {
        Kind::Resource | Kind::App => quote!(#primitive_ty::new(#wire_uri).name(#name_expr)),
        Kind::Tool | Kind::Prompt => quote!(#primitive_ty::new(#name_expr)),
    };
    if !description.is_empty() {
        builder = quote!(#builder.description(#description));
    }
    builder = quote!(#builder #(#builder_ops)* #(#completions)*);
    if kind == Kind::App {
        builder = quote!(#builder.app(::laravel::mcp::AppMeta::new() #(#app_ops)*));
    }

    let mut input_struct = quote!();
    let mut bindings = Vec::new();
    let mut call_args = Vec::new();

    let built = match kind {
        Kind::Tool | Kind::Prompt => {
            let valid = params.iter().find_map(|p| match p {
                Param::Valid(ty) => Some(ty.clone()),
                _ => None,
            });
            let fields: Vec<Tokens> = params
                .iter()
                .filter_map(|p| match p {
                    Param::Input { ident, ty, attrs, .. } => Some(quote!(#(#attrs)* pub #ident: #ty)),
                    _ => None,
                })
                .collect();

            let schema_expr = if let Some(ty) = &valid {
                quote!(::laravel::mcp::__input_schema::<#ty>())
            } else if fields.is_empty() {
                quote!(::laravel::mcp::__empty_schema())
            } else {
                let input_ident = format_ident!("__LaravelMcpInput");
                input_struct = quote! {
                    #[derive(
                        ::laravel::validation::__private::serde::Deserialize,
                        ::laravel::validation::Validate,
                        ::laravel::mcp::schemars::JsonSchema,
                    )]
                    #[serde(crate = "::laravel::validation::__private::serde")]
                    #[schemars(crate = "::laravel::mcp::schemars")]
                    #[validate(anyone)]
                    struct #input_ident { #(#fields,)* }
                };
                bindings.push(quote! {
                    let __laravel_input: #input_ident =
                        ::laravel::mcp::__input(&__laravel_parts, __laravel_arguments).await?;
                });
                quote!(::laravel::mcp::__input_schema::<#input_ident>())
            };

            for (index, param) in params.iter().enumerate() {
                match param {
                    Param::Input { ident, .. } => call_args.push(quote!(__laravel_input.#ident)),
                    Param::Valid(ty) => {
                        let b = format_ident!("__laravel_arg_{index}");
                        bindings.push(quote! {
                            let #b = ::laravel::mcp::__valid::<#ty>(&__laravel_parts, __laravel_arguments).await?;
                        });
                        call_args.push(quote!(#b));
                    }
                    Param::Extractor(ty) => {
                        let b = format_ident!("__laravel_arg_{index}");
                        bindings.push(quote! {
                            let #b = ::laravel::mcp::__extract::<#ty>(&mut __laravel_parts).await?;
                        });
                        call_args.push(quote!(#b));
                    }
                }
            }

            let (extra, into) = match kind {
                Kind::Tool => (
                    quote! {
                        .__input_schema(#schema_expr)
                        .__output_schema(<#output as ::laravel::mcp::IntoToolResult>::__output_schema())
                    },
                    quote!(::laravel::mcp::IntoToolResult::__into_tool_result),
                ),
                _ => (
                    quote!(.__schema_arguments(#schema_expr)),
                    quote!(::laravel::mcp::IntoMessages::__into_messages),
                ),
            };
            quote! {
                #builder #extra
                    .__handle(|mut __laravel_parts, __laravel_arguments| {
                        ::std::boxed::Box::pin(async move {
                            let _ = (&mut __laravel_parts, &__laravel_arguments);
                            #(#bindings)*
                            #into(#ident(#(#call_args),*).await)
                        })
                    })
            }
        }
        Kind::Resource | Kind::App => {
            for (var, _) in &template_vars {
                if !params
                    .iter()
                    .any(|p| matches!(p, Param::Input { ident, .. } if ident == var))
                {
                    return Err(syn::Error::new_spanned(
                        uri.as_ref(),
                        format!("the URI's `{{{var}}}` has no parameter named `{var}`"),
                    ));
                }
            }
            for (index, param) in params.iter().enumerate() {
                let b = format_ident!("__laravel_arg_{index}");
                match param {
                    Param::Input { ident, ty, .. } => {
                        let var = ident.to_string();
                        let Some((_, field)) = template_vars.iter().find(|(v, _)| v == &var) else {
                            return Err(syn::Error::new_spanned(
                                ident,
                                format!(
                                    "`{var}` isn't a variable of the URI; a resource's other parameters are extractors, such as `Inject<T>`"
                                ),
                            ));
                        };
                        let field_expr = match field {
                            Some(f) => quote!(::core::option::Option::Some(#f)),
                            None => quote!(::core::option::Option::None),
                        };
                        bindings.push(quote! {
                            let #b: #ty = {
                                #[allow(unused_imports)]
                                use ::laravel::mcp::{__BindModel as _, __BindValue as _};
                                let __laravel_value = __laravel_captures
                                    .iter()
                                    .find(|(k, _)| k == #var)
                                    .map(|(_, v)| v.clone())
                                    .unwrap_or_default();
                                (&&::laravel::mcp::__Bind::<#ty>::new())
                                    .__bind(#var, __laravel_value, #field_expr)
                                    .await?
                            };
                        });
                    }
                    Param::Extractor(ty) => {
                        bindings.push(quote! {
                            let #b = ::laravel::mcp::__extract::<#ty>(&mut __laravel_parts).await?;
                        });
                    }
                    Param::Valid(ty) => {
                        return Err(syn::Error::new_spanned(
                            ty,
                            "a resource takes no input; its parameters are URI variables and extractors",
                        ));
                    }
                }
                call_args.push(quote!(#b));
            }
            quote! {
                #builder
                    .__handle(|mut __laravel_parts, __laravel_read, __laravel_captures| {
                        ::std::boxed::Box::pin(async move {
                            let _ = (&mut __laravel_parts, &__laravel_captures);
                            #(#bindings)*
                            ::laravel::mcp::IntoContents::__into_contents(#ident(#(#call_args),*).await, &__laravel_read)
                        })
                    })
            }
        }
    };

    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));

    let impls = match kind {
        Kind::Tool | Kind::Prompt => {
            let (def_trait, def_fn, target_ty) = if kind == Kind::Tool {
                (quote!(ToolDefinition), quote!(into_tool), quote!(Tool))
            } else {
                (quote!(PromptDefinition), quote!(into_prompt), quote!(Prompt))
            };
            quote! {
                #(#cfgs)*
                impl ::laravel::mcp::Named for #ident {
                    const NAME: &'static str = #name_expr;
                }
                #(#cfgs)*
                impl ::laravel::mcp::#def_trait for #ident {
                    fn #def_fn(self) -> ::laravel::mcp::#target_ty {
                        #input_struct
                        #function
                        #built
                    }
                }
                #(#cfgs)*
                impl ::core::convert::From<#ident> for ::laravel::mcp::#target_ty {
                    fn from(item: #ident) -> Self {
                        ::laravel::mcp::#def_trait::#def_fn(item)
                    }
                }
            }
        }
        Kind::Resource | Kind::App => {
            let app_impl = (kind == Kind::App).then(|| {
                quote! {
                    #(#cfgs)*
                    impl ::laravel::mcp::AppDefinition for #ident {}
                }
            });
            quote! {
                #(#cfgs)*
                impl ::laravel::mcp::ResourceDefinition for #ident {
                    const URI: &'static str = #wire_uri;
                    fn into_resource(self) -> ::laravel::mcp::Resource {
                        #function
                        #built
                    }
                }
                #app_impl
                #(#cfgs)*
                impl ::core::convert::From<#ident> for ::laravel::mcp::Resource {
                    fn from(resource: #ident) -> Self {
                        ::laravel::mcp::ResourceDefinition::into_resource(resource)
                    }
                }
            }
        }
    };

    Ok(quote! {
        #(#docs)*
        #(#cfgs)*
        #[allow(non_camel_case_types)]
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::default::Default)]
        #visibility struct #ident;

        #impls
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_primitives_have_actionable_errors() {
        for (kind, options, input, expected) in [
            (Kind::Tool, "", "fn work() {}", "safe async function"),
            (Kind::Tool, "\"x://y\"", "async fn work() {}", "takes no URI"),
            (Kind::Resource, "", "async fn read() {}", "needs a URI"),
            (
                Kind::App,
                "\"weather://x\"",
                "async fn page() {}",
                "starts with `ui://`",
            ),
            (Kind::Tool, "cache = 5", "async fn work() {}", "isn't an option"),
            (
                Kind::Tool,
                "",
                "async fn work(a: String, Valid(b): Valid<Import>) {}",
                "not both",
            ),
            (Kind::Tool, "", "async fn work(a: &str) {}", "must be owned types"),
            (
                Kind::Resource,
                "\"w://cities/{city}\"",
                "async fn city() {}",
                "no parameter named `city`",
            ),
            (
                Kind::Resource,
                "\"w://cities\"",
                "async fn city(city: String) {}",
                "isn't a variable",
            ),
            (
                Kind::Tool,
                "",
                "async fn work(#[complete(f)] a: String) {}",
                "only prompts and resources",
            ),
        ] {
            let options: Options = syn::parse_str(options).unwrap();
            let error = expand(kind, options, syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(expected), "{input}: {error}");
        }
    }
}

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, ExprLit, FnArg, ImplItem, ImplItemFn, ItemImpl, Lit, Meta, ReturnType, Token, Type};

use crate::syntax::{self, is_dependency, is_reference_to};

#[derive(Default)]
pub(crate) struct Options {
    pub(crate) name: Option<syn::LitStr>,
    pub(crate) setters: Vec<TokenStream>,
    pub(crate) debounce_for: bool,
    pub(crate) max_wait: Option<proc_macro2::Span>,
}

const OPTIONS: &str =
    "`name`, `queue`, `tries`, `max_errors`, `backoff`, `timeout`, `retry_for`, `debounce_for` or `max_wait`";

impl Parse for Options {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut options = Self::default();
        let mut seen = Vec::new();
        for option in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            let Meta::NameValue(option) = option else {
                return Err(syn::Error::new_spanned(
                    option,
                    format!("expected an option such as `tries = 3`: {OPTIONS}"),
                ));
            };
            let key = option.path.get_ident().map(ToString::to_string).unwrap_or_default();
            if seen.contains(&key) {
                return Err(syn::Error::new_spanned(&option.path, format!("`{key}` is given twice")));
            }
            let value = &option.value;
            match key.as_str() {
                "name" => options.name = Some(string(value, "name")?),
                "queue" => {
                    let queue = string(value, "queue")?;
                    options.setters.push(quote!(.queue(#queue)));
                }
                "tries" => {
                    let tries = count(value, "tries = 3")?;
                    options.setters.push(quote!(.tries(#tries)));
                }
                "max_errors" => {
                    let errors = count(value, "max_errors = 3")?;
                    options.setters.push(quote!(.max_errors(#errors)));
                }
                "backoff" => {
                    let delays = match value {
                        Expr::Array(array) => array.elems.iter().collect(),
                        delay => vec![delay],
                    };
                    options
                        .setters
                        .push(quote_spanned!(value.span()=> .backoff([#(#delays),*])));
                }
                "timeout" => options.setters.push(quote_spanned!(value.span()=> .timeout(#value))),
                "retry_for" => options.setters.push(quote_spanned!(value.span()=> .retry_for(#value))),
                "debounce_for" => {
                    options.debounce_for = true;
                    options
                        .setters
                        .push(quote_spanned!(value.span()=> .debounce_for(#value)));
                }
                "max_wait" => {
                    options.max_wait = Some(option.path.span());
                    options.setters.push(quote_spanned!(value.span()=> .max_wait(#value)));
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        &option.path,
                        format!("unknown job option: expected {OPTIONS}"),
                    ));
                }
            }
            seen.push(key);
        }

        Ok(options)
    }
}

fn count<'a>(value: &'a Expr, example: &str) -> syn::Result<&'a syn::LitInt> {
    match value {
        Expr::Lit(ExprLit {
            lit: Lit::Int(count), ..
        }) if count.base10_parse::<u32>()? > 0 => Ok(count),
        _ => {
            let option = example.split(' ').next().unwrap_or_default();
            Err(syn::Error::new_spanned(
                value,
                format!("`{option}` is a whole number of at least 1, such as `{example}`"),
            ))
        }
    }
}

pub(crate) fn string(value: &Expr, option: &str) -> syn::Result<syn::LitStr> {
    match value {
        Expr::Lit(ExprLit {
            lit: Lit::Str(value), ..
        }) if !value.value().is_empty() => Ok(syn::LitStr::new(&value.value(), value.span())),
        _ => Err(syn::Error::new_spanned(
            value,
            format!("`{option}` is a string, such as `{option} = \"podcasts\"`"),
        )),
    }
}

enum Parameter<'a> {
    Attempt,
    Error,
    Dependency(&'a Type),
}

pub(crate) fn expand(options: Options, implementation: ItemImpl) -> syn::Result<TokenStream> {
    if implementation.trait_.is_some()
        || !implementation.generics.params.is_empty()
        || implementation.generics.where_clause.is_some()
    {
        return Err(syn::Error::new_spanned(
            &implementation,
            "`job` requires an inherent impl without generic parameters",
        ));
    }
    let ty = &implementation.self_ty;
    let Type::Path(path) = &**ty else {
        return Err(syn::Error::new_spanned(
            ty,
            "`job` goes on the impl of a named struct or enum",
        ));
    };
    let ident = &path.path.segments.last().expect("a type path has a segment").ident;

    let handler = method(&implementation, "handle")?
        .ok_or_else(|| syn::Error::new_spanned(&implementation.self_ty, "a job requires an async `handle` method"))?;
    let handle = call(ty, handler, false)?;
    let failed = method(&implementation, "failed")?
        .map(|failed| {
            let call = call(ty, failed, true)?;
            Ok::<_, syn::Error>(quote! {
                async fn failed(
                    self,
                    __laravel_error: &::laravel::Error,
                    __laravel_attempt: &::laravel::queue::Attempt,
                ) -> ::laravel::Result<()> {
                    #call
                }
            })
        })
        .transpose()?;
    let middleware = middleware(ty, &implementation)?;
    let debounce_id = debounce_id(ty, &implementation, &options)?;

    let name = options.name.map_or_else(
        || quote!(::std::concat!(::std::module_path!(), "::", ::std::stringify!(#ident))),
        |name| quote!(#name),
    );
    let setters = &options.setters;
    let conditions: Vec<_> = implementation
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
        .collect();

    Ok(quote! {
        #implementation

        #(#conditions)*
        impl ::laravel::queue::Job for #ty {
            const NAME: &'static str = #name;

            fn options() -> ::laravel::queue::JobOptions {
                #[allow(unused_imports)]
                use ::laravel::time::ToSpan as _;

                ::laravel::queue::JobOptions::new() #(#setters)*
            }

            #middleware

            #debounce_id

            async fn handle(self, __laravel_attempt: &::laravel::queue::Attempt) -> ::laravel::Result<()> {
                #handle
            }

            #failed
        }

        #(#conditions)*
        impl #ty {
            /// Dispatch this job to its queue: await the returned dispatch to push it.
            /// See [`laravel::queue::dispatch`](::laravel::queue::dispatch).
            #[track_caller]
            pub fn dispatch(self) -> ::laravel::queue::PendingDispatch<Self> {
                ::laravel::queue::dispatch(self)
            }

            /// Run this job straight away in this process, returning its error.
            /// See [`laravel::queue::dispatch_sync`](::laravel::queue::dispatch_sync).
            #[track_caller]
            pub fn dispatch_sync(self) -> impl ::std::future::Future<Output = ::laravel::Result<()>> + ::std::marker::Send {
                ::laravel::queue::dispatch_sync(self)
            }
        }

        #(#conditions)*
        ::laravel::queue::__inventory::submit! {
            ::laravel::queue::__Registration::new::<#ty>()
        }
    })
}

fn call(ty: &Type, method: &ImplItemFn, failed: bool) -> syn::Result<TokenStream> {
    let name = &method.sig.ident;
    let mut attempt = false;
    let mut error = false;
    let mut resolve = Vec::new();
    let mut arguments = Vec::new();
    for (index, argument) in method.sig.inputs.iter().skip(1).enumerate() {
        let FnArg::Typed(argument) = argument else {
            unreachable!("only the first argument can be a receiver")
        };
        let parameter = if is_reference_to(&argument.ty, "Attempt") {
            Parameter::Attempt
        } else if failed && is_reference_to(&argument.ty, "Error") {
            Parameter::Error
        } else if is_dependency(&argument.ty) {
            Parameter::Dependency(&argument.ty)
        } else {
            let expected = if failed {
                "`failed` takes an `&laravel::Error`, `Inject<T>` services, `Section<T>` config sections and an `&Attempt`"
            } else {
                "`handle` takes `Inject<T>` services, `Section<T>` config sections and an `&Attempt`: a job's data belongs in its fields"
            };
            return Err(syn::Error::new_spanned(&argument.ty, expected));
        };

        match parameter {
            Parameter::Attempt => {
                if std::mem::replace(&mut attempt, true) {
                    return Err(syn::Error::new_spanned(
                        argument,
                        format!("`{name}` takes at most one `&Attempt`"),
                    ));
                }
                arguments.push(quote!(__laravel_attempt));
            }
            Parameter::Error => {
                if std::mem::replace(&mut error, true) {
                    return Err(syn::Error::new_spanned(
                        argument,
                        "`failed` takes at most one `&laravel::Error`",
                    ));
                }
                arguments.push(quote!(__laravel_error));
            }
            Parameter::Dependency(dependency) => {
                let binding = format_ident!("__laravel_dependency_{index}");
                resolve.push(quote_spanned! {dependency.span()=>
                    let #binding: #dependency =
                        <#dependency as ::laravel::queue::__Dependency>::resolve(<Self as ::laravel::queue::Job>::NAME).await?;
                });
                arguments.push(quote!(#binding));
            }
        }
    }

    let output = match &method.sig.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => method.sig.ident.span(),
    };
    let result = quote_spanned! {output=> ::laravel::queue::JobResult::into_result(__laravel_output)};

    Ok(quote! {
        #(#resolve)*
        let __laravel_output = <#ty>::#name(self, #(#arguments),*).await;
        #result
    })
}

fn middleware(ty: &Type, implementation: &ItemImpl) -> syn::Result<Option<TokenStream>> {
    let Some(method) = borrowing_method(implementation, "middleware")? else {
        return Ok(None);
    };
    let output = match &method.sig.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => method.sig.ident.span(),
    };
    let group = quote_spanned! {output=> ::laravel::queue::IntoMiddleware::into_group(__laravel_middleware)};

    Ok(Some(quote! {
        fn middleware(&self) -> ::laravel::queue::MiddlewareGroup {
            let __laravel_middleware = <#ty>::middleware(self);
            #group
        }
    }))
}

fn debounce_id(ty: &Type, implementation: &ItemImpl, options: &Options) -> syn::Result<Option<TokenStream>> {
    let method = borrowing_method(implementation, "debounce_id")?;
    if !options.debounce_for {
        if let Some(max_wait) = options.max_wait {
            return Err(syn::Error::new(
                max_wait,
                "`max_wait` limits how long a debounced job waits: add `debounce_for`",
            ));
        }
        if let Some(method) = method {
            return Err(syn::Error::new_spanned(
                &method.sig.ident,
                "`debounce_id` tells a debounced job's dispatches apart: add `debounce_for` to `#[job(..)]`",
            ));
        }
    }
    let Some(method) = method else {
        return Ok(None);
    };
    let output = match &method.sig.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => method.sig.ident.span(),
    };
    let id = quote_spanned! {output=> ::std::string::ToString::to_string(&__laravel_id)};

    Ok(Some(quote! {
        fn debounce_id(&self) -> ::std::string::String {
            let __laravel_id = <#ty>::debounce_id(self);
            #id
        }
    }))
}

fn borrowing_method<'a>(implementation: &'a ItemImpl, name: &str) -> syn::Result<Option<&'a ImplItemFn>> {
    let Some(method) = implementation.items.iter().find_map(|item| match item {
        ImplItem::Fn(method) if method.sig.ident == name => Some(method),
        _ => None,
    }) else {
        return Ok(None);
    };

    let signature = &method.sig;
    let takes_only_self = matches!(
        signature.inputs.first(),
        Some(FnArg::Receiver(receiver)) if receiver.reference.is_some() && receiver.mutability.is_none() && receiver.colon_token.is_none()
    ) && signature.inputs.len() == 1;
    if signature.asyncness.is_some() || !syntax::is_plain(signature) || !takes_only_self {
        return Err(syn::Error::new_spanned(
            signature,
            format!("`{name}` must be a safe, non-async method without generic parameters, taking only `&self`"),
        ));
    }

    Ok(Some(method))
}

pub(crate) fn method<'a>(implementation: &'a ItemImpl, name: &str) -> syn::Result<Option<&'a ImplItemFn>> {
    let Some(method) = implementation.items.iter().find_map(|item| match item {
        ImplItem::Fn(method) if method.sig.ident == name => Some(method),
        _ => None,
    }) else {
        return Ok(None);
    };

    let signature = &method.sig;
    syntax::require_async(
        signature,
        format!("`{name}` must be a safe async method without generic parameters"),
    )?;
    if !matches!(signature.inputs.first(), Some(FnArg::Receiver(receiver)) if receiver.reference.is_none() && receiver.colon_token.is_none())
    {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            format!("`{name}` must consume `self`"),
        ));
    }

    Ok(Some(method))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(options: &str, input: &str) -> String {
        let options = match syn::parse_str::<Options>(options) {
            Ok(options) => options,
            Err(error) => return error.to_string(),
        };
        expand(options, syn::parse_str(input).unwrap()).unwrap_err().to_string()
    }

    #[test]
    fn invalid_jobs_have_actionable_errors() {
        for (options, input, expected) in [
            ("", "impl Example {}", "requires an async `handle`"),
            ("", "impl Example { fn handle(self) {} }", "safe async method"),
            ("", "impl Example { async fn handle(&self) {} }", "consume `self`"),
            (
                "",
                "impl<T> Example<T> { async fn handle(self) {} }",
                "without generic parameters",
            ),
            ("", "impl Job for Example { async fn handle(self) {} }", "inherent impl"),
            (
                "",
                "impl Example { async fn handle(self, id: i64) {} }",
                "belongs in its fields",
            ),
            (
                "",
                "impl Example { async fn handle(self, a: &Attempt, b: &Attempt) {} }",
                "at most one `&Attempt`",
            ),
            (
                "",
                "impl Example { async fn handle(self) {} async fn failed(self, a: &Error, b: &Error) {} }",
                "at most one `&laravel::Error`",
            ),
            (
                "",
                "impl Example { async fn handle(self, error: &Error) {} }",
                "belongs in its fields",
            ),
            ("tries = 0", "impl Example { async fn handle(self) {} }", "at least 1"),
            (
                "max_errors = 0",
                "impl Example { async fn handle(self) {} }",
                "`max_errors` is a whole number of at least 1",
            ),
            (
                "tries = \"3\"",
                "impl Example { async fn handle(self) {} }",
                "at least 1",
            ),
            (
                "queue = podcasts",
                "impl Example { async fn handle(self) {} }",
                "is a string",
            ),
            (
                "name = \"\"",
                "impl Example { async fn handle(self) {} }",
                "is a string",
            ),
            (
                "retries = 3",
                "impl Example { async fn handle(self) {} }",
                "unknown job option",
            ),
            (
                "tries = 1, tries = 2",
                "impl Example { async fn handle(self) {} }",
                "given twice",
            ),
            (
                "",
                "impl Example { async fn handle(self) {} async fn middleware(&self) -> Throttle { Throttle } }",
                "non-async method",
            ),
            (
                "",
                "impl Example { async fn handle(self) {} fn middleware(self) -> Throttle { Throttle } }",
                "taking only `&self`",
            ),
            (
                "",
                "impl Example { async fn handle(self) {} fn middleware(&self, key: &str) -> Throttle { Throttle } }",
                "taking only `&self`",
            ),
            (
                "after_commit",
                "impl Example { async fn handle(self) {} }",
                "expected an option",
            ),
            (
                "max_wait = 2.minutes()",
                "impl Example { async fn handle(self) {} }",
                "add `debounce_for`",
            ),
            (
                "",
                "impl Example { async fn handle(self) {} fn debounce_id(&self) -> i64 { 1 } }",
                "add `debounce_for`",
            ),
            (
                "debounce_for = 30.seconds()",
                "impl Example { async fn handle(self) {} fn debounce_id(self) -> i64 { 1 } }",
                "`debounce_id` must be a safe, non-async method",
            ),
        ] {
            let error = error(options, input);
            assert!(error.contains(expected), "{options} {input}: {error}");
        }
    }

    #[test]
    fn options_become_setters_and_names_default_to_the_type_path() {
        let options: Options = syn::parse_str(
            "queue = \"podcasts\", tries = 3, max_errors = 2, backoff = [1.seconds(), 5.seconds()], timeout = 2.minutes(), \
             debounce_for = 30.seconds(), max_wait = 2.minutes()",
        )
        .unwrap();
        let expanded = expand(
            options,
            syn::parse_str("impl Example { async fn handle(self) {} }").unwrap(),
        )
        .unwrap()
        .to_string();
        for expected in [
            ". queue (\"podcasts\")",
            ". tries (3)",
            ". max_errors (2)",
            ". backoff ([1 . seconds () , 5 . seconds ()])",
            ". timeout (2 . minutes ())",
            ". debounce_for (30 . seconds ())",
            ". max_wait (2 . minutes ())",
            "stringify ! (Example)",
        ] {
            assert!(expanded.contains(expected), "{expected}: {expanded}");
        }
    }
}

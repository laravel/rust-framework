use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Expr, FnArg, GenericArgument, ImplItem, ImplItemFn, Item, ItemFn, ItemImpl, Meta, PathArguments, ReturnType,
    Signature, Token, Type,
};

use crate::job::{self, string};
use crate::syntax::{self, is_dependency, is_reference_to};

const OPTIONS: &str = "`after_commit`, or `queued` with `connection`, `delay`, `name`, `queue`, `tries`, \
     `max_errors`, `backoff`, `timeout`, `retry_for`, `debounce_for` or `max_wait`";

const JOB_OPTIONS: [&str; 9] = [
    "name",
    "queue",
    "tries",
    "max_errors",
    "backoff",
    "timeout",
    "retry_for",
    "debounce_for",
    "max_wait",
];

#[derive(Default)]
pub(crate) struct Args {
    after_commit: bool,
    queued: Option<Queued>,
}

struct Queued {
    job: job::Options,
    connection: Option<syn::LitStr>,
    delay: Option<Expr>,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut after_commit = None;
        let mut queued = None;
        let mut connection = None;
        let mut delay = None;
        let mut job_options = Vec::new();
        for option in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            let key = option.path().get_ident().map(ToString::to_string).unwrap_or_default();
            let span = option.path().span();
            let given = match option {
                Meta::Path(_) if key == "after_commit" => after_commit.replace(span).is_some(),
                Meta::Path(_) if key == "queued" => queued.replace(span).is_some(),
                Meta::NameValue(option) if key == "connection" => {
                    connection.replace(string(&option.value, "connection")?).is_some()
                }
                Meta::NameValue(option) if key == "delay" => delay.replace(option.value).is_some(),
                Meta::NameValue(_) if JOB_OPTIONS.contains(&key.as_str()) => {
                    job_options.push(option);
                    false
                }
                option => {
                    return Err(syn::Error::new_spanned(
                        option,
                        format!("unknown listener option: expected {OPTIONS}"),
                    ));
                }
            };
            if given {
                return Err(syn::Error::new(span, format!("`{key}` is given twice")));
            }
        }

        if queued.is_none() {
            let queue_option = job_options
                .first()
                .map(|option| option.path().span())
                .or_else(|| connection.as_ref().map(syn::LitStr::span))
                .or_else(|| delay.as_ref().map(Spanned::span));
            if let Some(span) = queue_option {
                return Err(syn::Error::new(
                    span,
                    "queue options apply to queued listeners: add `queued`, as in `#[listener(queued, tries = 3)]`",
                ));
            }
            return Ok(Self {
                after_commit: after_commit.is_some(),
                queued: None,
            });
        }
        if let Some(after_commit) = after_commit {
            return Err(syn::Error::new(
                after_commit,
                "queued listeners already wait for the database transaction to commit: remove `after_commit`",
            ));
        }
        let job = syn::parse2(quote!(#(#job_options),*))?;

        Ok(Self {
            after_commit: false,
            queued: Some(Queued { job, connection, delay }),
        })
    }
}

pub(crate) fn expand(args: Args, item: Item) -> syn::Result<TokenStream> {
    match (args.queued, item) {
        (Some(queued), Item::Fn(function)) => expand_queued_function(queued, function),
        (Some(queued), Item::Impl(implementation)) => expand_queued_impl(queued, implementation),
        (None, Item::Fn(function)) => expand_function(args.after_commit, function),
        (None, Item::Impl(implementation)) => Err(syn::Error::new_spanned(
            implementation.impl_token,
            "a listener impl runs on the queue: add `queued`, as in `#[listener(queued)]`",
        )),
        (_, item) => Err(syn::Error::new_spanned(
            item,
            "`listener` goes on an async function, or with `queued` on the impl of a listener struct",
        )),
    }
}

fn expand_function(after_commit: bool, function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    check_function(signature)?;
    if signature.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            signature,
            "a listener requires an `Event<T>` as its first argument",
        ));
    }
    let name = &signature.ident;
    let listen = if after_commit {
        quote!(listen_after_commit)
    } else {
        quote!(listen)
    };

    Ok(quote! {
        #function
        ::laravel::event::__inventory::submit! {
            ::laravel::event::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |events| { events.#listen(#name); },
            }
        }
    })
}

fn expand_queued_function(queued: Queued, mut function: ItemFn) -> syn::Result<TokenStream> {
    check_function(&function.sig)?;
    let event = event_type(&function.sig)?;
    if let Some(max_wait) = queued.job.max_wait.filter(|_| !queued.job.debounce_for) {
        return Err(syn::Error::new(
            max_wait,
            "`max_wait` limits how long a debounced listener waits: add `debounce_for`",
        ));
    }
    let (resolve, arguments) = resolve_arguments(&function.sig, false)?;
    let name = function.sig.ident.clone();
    let result = into_result(&function.sig);

    let visibility = std::mem::replace(&mut function.vis, syn::Visibility::Inherited);
    let (documentation, attributes): (Vec<_>, Vec<_>) = std::mem::take(&mut function.attrs)
        .into_iter()
        .partition(|attribute| attribute.path().is_ident("doc"));
    let conditions: Vec<TokenStream> = attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
        .map(|attribute| quote!(#attribute))
        .collect();
    function.attrs = attributes;
    let ty: Type = syn::parse_quote!(#name);
    let listener = listener_impl(
        &queued,
        &ty,
        event,
        &quote! {
            async fn handle(
                __laravel_event: ::laravel::event::Event<Self::Event>,
                __laravel_attempt: &::laravel::queue::Attempt,
            ) -> ::laravel::Result<()> {
                #function

                #(#resolve)*
                let __laravel_output = #name(__laravel_event, #(#arguments),*).await;
                #result
            }
        },
    );
    let registration = registration(&ty);

    Ok(quote! {
        #(#documentation)*
        #(#conditions)*
        #[expect(non_camel_case_types, reason = "queued listeners keep their function's name")]
        #[derive(Debug, Clone, Copy, Default)]
        #visibility struct #name;

        #(#conditions)*
        #listener

        #(#conditions)*
        #registration
    })
}

fn expand_queued_impl(queued: Queued, implementation: ItemImpl) -> syn::Result<TokenStream> {
    if implementation.trait_.is_some()
        || !implementation.generics.params.is_empty()
        || implementation.generics.where_clause.is_some()
    {
        return Err(syn::Error::new_spanned(
            &implementation,
            "a queued listener impl must be an inherent impl without generic parameters",
        ));
    }
    let ty = &*implementation.self_ty;
    if !matches!(ty, Type::Path(_)) {
        return Err(syn::Error::new_spanned(
            ty,
            "`listener` goes on the impl of a unit struct",
        ));
    }

    let handle = function(&implementation, "handle", true)?.ok_or_else(|| {
        syn::Error::new_spanned(
            ty,
            "a queued listener requires an async `handle` function taking the `Event<T>`",
        )
    })?;
    let event = event_type(&handle.sig)?;
    let (resolve, arguments) = resolve_arguments(&handle.sig, false)?;
    let result = into_result(&handle.sig);
    let mut methods = vec![quote! {
        async fn handle(
            __laravel_event: ::laravel::event::Event<Self::Event>,
            __laravel_attempt: &::laravel::queue::Attempt,
        ) -> ::laravel::Result<()> {
            #(#resolve)*
            let __laravel_output = <#ty>::handle(__laravel_event, #(#arguments),*).await;
            #result
        }
    }];

    if let Some(failed) = function(&implementation, "failed", true)? {
        if failed.sig.inputs.is_empty() {
            return Err(syn::Error::new_spanned(
                &failed.sig,
                "`failed` takes the `Event<T>` as its first argument",
            ));
        }
        let (resolve, arguments) = resolve_arguments(&failed.sig, true)?;
        let result = into_result(&failed.sig);
        methods.push(quote! {
            async fn failed(
                __laravel_event: ::laravel::event::Event<Self::Event>,
                __laravel_error: &::laravel::Error,
                __laravel_attempt: &::laravel::queue::Attempt,
            ) -> ::laravel::Result<()> {
                #(#resolve)*
                let __laravel_output = <#ty>::failed(__laravel_event, #(#arguments),*).await;
                #result
            }
        });
    }
    if function(&implementation, "should_queue", false)?.is_some() {
        methods.push(quote! {
            fn should_queue(__laravel_event: &Self::Event) -> bool {
                <#ty>::should_queue(__laravel_event)
            }
        });
    }
    if let Some(middleware) = function(&implementation, "middleware", false)? {
        let group = quote_spanned! {output_span(&middleware.sig)=>
            ::laravel::queue::IntoMiddleware::into_group(__laravel_middleware)
        };
        methods.push(quote! {
            fn middleware(__laravel_event: &Self::Event) -> ::laravel::queue::MiddlewareGroup {
                let __laravel_middleware = <#ty>::middleware(__laravel_event);
                #group
            }
        });
    }
    let debounce_id = function(&implementation, "debounce_id", false)?;
    if !queued.job.debounce_for {
        if let Some(max_wait) = queued.job.max_wait {
            return Err(syn::Error::new(
                max_wait,
                "`max_wait` limits how long a debounced listener waits: add `debounce_for`",
            ));
        }
        if let Some(debounce_id) = debounce_id {
            return Err(syn::Error::new_spanned(
                &debounce_id.sig.ident,
                "`debounce_id` tells a debounced listener's jobs apart: add `debounce_for` to `#[listener(..)]`",
            ));
        }
    }
    if let Some(debounce_id) = debounce_id {
        let id = quote_spanned! {output_span(&debounce_id.sig)=> ::std::string::ToString::to_string(&__laravel_id)};
        methods.push(quote! {
            fn debounce_id(__laravel_event: &Self::Event) -> ::std::string::String {
                let __laravel_id = <#ty>::debounce_id(__laravel_event);
                #id
            }
        });
    }

    let conditions: Vec<_> = implementation
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
        .collect();
    let listener = listener_impl(&queued, ty, event, &quote!(#(#methods)*));
    let registration = registration(ty);

    Ok(quote! {
        #implementation

        #(#conditions)*
        #listener

        #(#conditions)*
        #registration
    })
}

fn listener_impl(queued: &Queued, ty: &Type, event: &Type, methods: &TokenStream) -> TokenStream {
    let Type::Path(path) = ty else {
        unreachable!("callers pass a listener's type path")
    };
    let ident = &path.path.segments.last().expect("a type path has a segment").ident;
    let name = queued.job.name.as_ref().map_or_else(
        || quote!(::std::concat!(::std::module_path!(), "::", ::std::stringify!(#ident))),
        |name| quote!(#name),
    );
    let setters = &queued.job.setters;
    let connection = queued.connection.as_ref().map(|connection| {
        quote! {
            fn connection() -> ::std::option::Option<&'static str> {
                ::std::option::Option::Some(#connection)
            }
        }
    });
    let delay = queued.delay.as_ref().map(|delay| {
        let delay = quote_spanned! {delay.span()=> ::std::convert::Into::<::laravel::queue::Delay>::into(#delay)};
        quote! {
            fn delay() -> ::std::option::Option<::laravel::queue::Delay> {
                #[allow(unused_imports)]
                use ::laravel::time::ToSpan as _;

                ::std::option::Option::Some(#delay)
            }
        }
    });

    quote! {
        impl ::laravel::event::QueuedListener for #ty {
            type Event = #event;

            const NAME: &'static str = #name;

            fn options() -> ::laravel::queue::JobOptions {
                #[allow(unused_imports)]
                use ::laravel::time::ToSpan as _;

                ::laravel::queue::JobOptions::new() #(#setters)*
            }

            #connection

            #delay

            #methods
        }
    }
}

fn registration(ty: &Type) -> TokenStream {
    quote! {
        ::laravel::queue::__inventory::submit! {
            ::laravel::queue::__Registration::new::<::laravel::event::Queued<#ty>>()
        }
        ::laravel::event::__inventory::submit! {
            ::laravel::event::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: ::std::any::type_name::<#ty>,
                register: |events| { events.listen(#ty); },
            }
        }
    }
}

fn check_function(signature: &Signature) -> syn::Result<()> {
    syntax::require_async(
        signature,
        "`listener` requires a safe async function without generic parameters",
    )?;

    Ok(())
}

fn function<'a>(implementation: &'a ItemImpl, name: &str, asynchronous: bool) -> syn::Result<Option<&'a ImplItemFn>> {
    let Some(function) = implementation.items.iter().find_map(|item| match item {
        ImplItem::Fn(function) if function.sig.ident == name => Some(function),
        _ => None,
    }) else {
        return Ok(None);
    };

    let signature = &function.sig;
    if signature.asyncness.is_some() != asynchronous || !syntax::is_plain(signature) {
        let kind = if asynchronous { "an async" } else { "a non-async" };
        return Err(syn::Error::new_spanned(
            signature,
            format!("`{name}` must be {kind} function without generic parameters"),
        ));
    }
    if let Some(FnArg::Receiver(receiver)) = signature.inputs.first() {
        return Err(syn::Error::new_spanned(
            receiver,
            format!("`{name}` takes the event instead of `self`: a queued listener's data is its event"),
        ));
    }
    if !asynchronous && signature.inputs.len() != 1 {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            format!("`{name}` takes only a reference to the event, such as `event: &OrderPlaced`"),
        ));
    }

    Ok(Some(function))
}

fn event_type(signature: &Signature) -> syn::Result<&Type> {
    let error = || {
        syn::Error::new_spanned(
            &signature.inputs,
            "a queued listener takes an `Event<T>` as its first argument, for a serializable event `T`",
        )
    };
    let Some(FnArg::Typed(argument)) = signature.inputs.first() else {
        return Err(error());
    };
    let Type::Path(path) = &*argument.ty else {
        return Err(error());
    };
    let segment = path.path.segments.last().ok_or_else(error)?;
    match &segment.arguments {
        PathArguments::AngleBracketed(arguments) if segment.ident == "Event" && arguments.args.len() == 1 => {
            match arguments.args.first() {
                Some(GenericArgument::Type(event)) => Ok(event),
                _ => Err(error()),
            }
        }
        _ => Err(error()),
    }
}

fn resolve_arguments(signature: &Signature, failed: bool) -> syn::Result<(Vec<TokenStream>, Vec<TokenStream>)> {
    let name = &signature.ident;
    let mut attempt = false;
    let mut error = false;
    let mut resolve = Vec::new();
    let mut arguments = Vec::new();
    for (index, argument) in signature.inputs.iter().enumerate().skip(1) {
        let FnArg::Typed(argument) = argument else {
            unreachable!("only the first argument can be a receiver")
        };
        let ty = &*argument.ty;
        if is_reference_to(ty, "Attempt") {
            if std::mem::replace(&mut attempt, true) {
                return Err(syn::Error::new_spanned(
                    argument,
                    format!("`{name}` takes at most one `&Attempt`"),
                ));
            }
            arguments.push(quote!(__laravel_attempt));
        } else if failed && is_reference_to(ty, "Error") {
            if std::mem::replace(&mut error, true) {
                return Err(syn::Error::new_spanned(
                    argument,
                    "`failed` takes at most one `&laravel::Error`",
                ));
            }
            arguments.push(quote!(__laravel_error));
        } else if is_dependency(ty) {
            let binding = format_ident!("__laravel_dependency_{index}");
            resolve.push(quote_spanned! {ty.span()=>
                let #binding: #ty = <#ty as ::laravel::queue::__Dependency>::resolve(
                    <Self as ::laravel::event::QueuedListener>::NAME,
                ).await?;
            });
            arguments.push(quote!(#binding));
        } else {
            let expected = if failed {
                "after the event, `failed` takes an `&laravel::Error`, `Inject<T>` services, `Section<T>` config \
                 sections and an `&Attempt`"
            } else {
                "after the event, a queued listener takes `Inject<T>` services, `Section<T>` config sections and an \
                 `&Attempt`"
            };
            return Err(syn::Error::new_spanned(ty, expected));
        }
    }

    Ok((resolve, arguments))
}

fn into_result(signature: &Signature) -> TokenStream {
    quote_spanned! {output_span(signature)=> ::laravel::queue::JobResult::into_result(__laravel_output)}
}

fn output_span(signature: &Signature) -> Span {
    match &signature.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => signature.ident.span(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(args: &str, input: &str) -> String {
        let args = match syn::parse_str::<Args>(args) {
            Ok(args) => args,
            Err(error) => return error.to_string(),
        };
        expand(args, syn::parse_str(input).unwrap()).unwrap_err().to_string()
    }

    #[test]
    fn invalid_signatures_have_actionable_errors() {
        for (args, input, message) in [
            ("", "fn example() {}", "safe async function"),
            ("", "async unsafe fn example(e: Event<E>) {}", "safe async function"),
            ("", "async fn example<T>(e: Event<T>) {}", "without generic parameters"),
            ("", "async fn example() {}", "first argument"),
            ("queued", "async fn example() {}", "`Event<T>` as its first argument"),
            (
                "queued",
                "async fn example(e: E) {}",
                "`Event<T>` as its first argument",
            ),
            (
                "queued",
                "async fn example(e: Event<E>, id: i64) {}",
                "takes `Inject<T>` services",
            ),
            (
                "queued",
                "async fn example(e: Event<E>, a: &Attempt, b: &Attempt) {}",
                "at most one `&Attempt`",
            ),
            (
                "queued",
                "async fn example(e: Event<E>, error: &Error) {}",
                "takes `Inject<T>`",
            ),
            ("", "impl Example {}", "add `queued`"),
            ("queued", "impl Example {}", "requires an async `handle`"),
            (
                "queued",
                "impl Example { fn handle(e: Event<E>) {} }",
                "must be an async function",
            ),
            (
                "queued",
                "impl Example { async fn handle(self) {} }",
                "instead of `self`",
            ),
            (
                "queued",
                "impl<T> Example<T> { async fn handle(e: Event<E>) {} }",
                "without generic parameters",
            ),
            (
                "queued",
                "impl Example { async fn handle(e: Event<E>) {} async fn should_queue(e: &E) -> bool { true } }",
                "must be a non-async function",
            ),
            (
                "queued",
                "impl Example { async fn handle(e: Event<E>) {} fn middleware(e: &E, f: &F) {} }",
                "takes only a reference to the event",
            ),
            (
                "queued",
                "impl Example { async fn handle(e: Event<E>) {} async fn failed(e: Event<E>, a: &Error, b: &Error) {} }",
                "at most one `&laravel::Error`",
            ),
            (
                "queued",
                "impl Example { async fn handle(e: Event<E>) {} fn debounce_id(e: &E) -> i64 { 1 } }",
                "add `debounce_for`",
            ),
            (
                "queued, max_wait = 2.minutes()",
                "async fn example(e: Event<E>) {}",
                "add `debounce_for`",
            ),
            ("", "struct Example;", "goes on an async function"),
        ] {
            let error = error(args, input);
            assert!(error.contains(message), "{args} {input}: {error}");
        }
    }

    #[test]
    fn options_are_checked_against_queued() {
        for (args, message) in [
            ("tries = 3", "add `queued`"),
            ("connection = \"redis\"", "add `queued`"),
            ("queued, after_commit", "remove `after_commit`"),
            ("queued, queued", "given twice"),
            ("queued, delay = 1, delay = 2", "given twice"),
            ("queued, retries = 3", "unknown listener option"),
            ("after", "unknown listener option"),
            ("after_commit = true", "unknown listener option"),
            ("queued, connection = redis", "is a string"),
            ("queued, tries = 0", "at least 1"),
        ] {
            let error = syn::parse_str::<Args>(args).err().unwrap();
            assert!(error.to_string().contains(message), "{args}: {error}");
        }
    }

    #[test]
    fn listener_impls_are_named_after_their_type_not_its_path() {
        let args: Args = syn::parse_str("queued").unwrap();
        let expanded = expand(
            args,
            syn::parse_str("impl listeners::RewardGiftCard { async fn handle(e: Event<E>) {} }").unwrap(),
        )
        .unwrap()
        .to_string();
        assert!(expanded.contains("stringify ! (RewardGiftCard)"), "{expanded}");
    }

    #[test]
    fn after_commit_listeners_register_with_listen_after_commit() {
        let args: Args = syn::parse_str("after_commit").unwrap();
        let expanded = expand(args, syn::parse_str("async fn example(e: Event<E>) {}").unwrap()).unwrap();
        assert!(expanded.to_string().contains("listen_after_commit"), "{expanded}");
    }

    #[test]
    fn queued_listeners_carry_their_options() {
        let args: Args =
            syn::parse_str("queued, connection = \"redis\", queue = \"emails\", delay = 10.minutes(), tries = 3")
                .unwrap();
        let expanded = expand(
            args,
            syn::parse_str("async fn send_receipt(e: Event<OrderPlaced>) {}").unwrap(),
        )
        .unwrap()
        .to_string();
        for expected in [
            "struct send_receipt ;",
            "type Event = OrderPlaced ;",
            "Some (\"redis\")",
            "into (10 . minutes ())",
            ". queue (\"emails\")",
            ". tries (3)",
            "Queued < send_receipt >",
        ] {
            assert!(expanded.contains(expected), "{expected}: {expanded}");
        }
    }
}

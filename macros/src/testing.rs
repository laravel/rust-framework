use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{FnArg, Ident, ItemFn, Path, Token};

pub(crate) struct Args {
    app: Option<Path>,
    browser: bool,
}

impl Parse for Args {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self {
            app: None,
            browser: false,
        };
        while !input.is_empty() {
            let name: Ident = input.parse()?;
            if (name == "browser" && args.browser) || (name == "app" && args.app.is_some()) {
                return Err(syn::Error::new(name.span(), format!("duplicate `{name}` argument")));
            }
            if name == "browser" && !args.browser {
                args.browser = true;
            } else if name == "app" && args.app.is_none() {
                input.parse::<Token![=]>()?;
                args.app = Some(input.parse()?);
            } else {
                return Err(syn::Error::new(
                    name.span(),
                    "expected `browser` or `app = path::to::factory`",
                ));
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(args)
    }
}

pub(crate) fn expand(args: Args, function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if !signature.generics.params.is_empty() || signature.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            signature,
            "tests cannot have generic parameters",
        ));
    }
    if signature.constness.is_some() || signature.unsafety.is_some() || signature.abi.is_some() {
        return Err(syn::Error::new_spanned(
            signature,
            "tests must be safe, non-const Rust functions",
        ));
    }
    if signature.inputs.len() > 1 || signature.inputs.iter().any(|arg| matches!(arg, FnArg::Receiver(_))) {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            "tests take no arguments or one `Application` argument",
        ));
    }
    let application = !signature.inputs.is_empty();
    if args.browser && (!application || signature.asyncness.is_none()) {
        return Err(syn::Error::new_spanned(
            signature,
            "browser tests are `async` and take an `Application` argument",
        ));
    }
    if args.app.is_some() && !application {
        return Err(syn::Error::new_spanned(
            signature,
            "an application factory requires an `Application` argument",
        ));
    }
    if !application && signature.asyncness.is_none() {
        return Ok(quote! {
            #[::core::prelude::v1::test]
            #function
        });
    }

    let ItemFn { attrs, vis, sig, block } = function;
    let name = &sig.ident;
    let output = &sig.output;
    let await_test = sig.asyncness.as_ref().map(|_| quote! { .await });
    let factory = args
        .app
        .map_or_else(|| quote! { ::app::testing::create }, |path| quote! { #path });
    if args.browser {
        return Ok(quote! {
            #(#attrs)*
            #[::core::prelude::v1::test]
            #vis fn #name() #output {
                #sig #block
                ::laravel::testing::browser::__run(
                    ::core::concat!(::core::module_path!(), "::", ::core::stringify!(#name)),
                    #factory,
                    |application: ::laravel::Application| #name(application),
                )
            }
        });
    }
    let run = if application {
        quote! {
            let application: ::laravel::Application = #factory();
            application.scope(async { #name(application.clone()) #await_test }).await
        }
    } else {
        quote! { #name().await }
    };

    Ok(quote! {
        #(#attrs)*
        #[::core::prelude::v1::test]
        #vis fn #name() #output {
            #sig #block
            ::laravel::testing::__run(async { #run })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expansion(args: &str, function: &str) -> syn::Result<TokenStream> {
        expand(syn::parse_str(args)?, syn::parse_str(function)?)
    }

    #[test]
    fn synchronous_units_keep_their_body() {
        let tokens = expansion("", "fn addition() { assert_eq!(1 + 1, 2); }").unwrap();
        let function: ItemFn = syn::parse2(tokens).unwrap();
        assert!(function.sig.asyncness.is_none());
        assert!(
            function
                .block
                .stmts
                .iter()
                .all(|stmt| !matches!(stmt, syn::Stmt::Item(_)))
        );
    }

    #[test]
    fn browser_tests_leave_the_application_scope_to_the_runner() {
        let tokens = expansion("browser, app = crate::create", "async fn example(app: Application) {}")
            .unwrap()
            .to_string();

        assert!(tokens.contains("testing :: browser :: __run"), "{tokens}");
        assert!(!tokens.contains("scope"), "{tokens}");
    }

    #[test]
    fn wrappers_preserve_return_types_and_test_attributes() {
        let tokens = expansion(
            "app = crate::create,",
            "#[ignore] async fn example(_app: Application) -> Result<(), String> { Ok(()) }",
        )
        .unwrap();
        let function: ItemFn = syn::parse2(tokens).unwrap();
        assert!(function.sig.inputs.is_empty());
        assert!(matches!(function.sig.output, syn::ReturnType::Type(..)));
        assert!(function.attrs.iter().any(|attr| attr.path().is_ident("ignore")));
    }

    #[test]
    fn invalid_signatures_have_actionable_errors() {
        for (args, function, expected) in [
            (
                "flavor = current_thread",
                "async fn example() {}",
                "expected `browser` or `app =",
            ),
            (
                "browser",
                "fn example(app: Application) {}",
                "browser tests are `async`",
            ),
            ("browser", "async fn example() {}", "browser tests are `async`"),
            (
                "browser, browser",
                "async fn example(app: Application) {}",
                "duplicate `browser` argument",
            ),
            ("app = create", "fn example() {}", "requires an `Application` argument"),
            (
                "",
                "fn example(a: Application, b: Application) {}",
                "one `Application` argument",
            ),
            ("", "fn example<T>() {}", "generic parameters"),
            ("", "unsafe fn example() {}", "safe, non-const Rust functions"),
        ] {
            let error = match expansion(args, function) {
                Err(error) => error,
                Ok(_) => panic!("invalid test was accepted: {function}"),
            };
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}

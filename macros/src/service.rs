use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, FnArg, ItemFn, ReturnType, Type};

use crate::syntax;

pub(crate) fn expand_singleton(args: TokenStream, function: ItemFn) -> syn::Result<TokenStream> {
    let mut contracts = Vec::new();
    syn::meta::parser(|meta| {
        if meta.path.is_ident("as") {
            contracts.push(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("expected `as = dyn Trait`"))
        }
    })
    .parse2(args)?;
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "`singleton` requires a safe async function without generic parameters",
    )?;
    if matches!(signature.output, ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            signature,
            "a service function returns `laravel::Result<T>`, where `T` is the service",
        ));
    }

    let mut dependencies = Vec::new();
    for input in &signature.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(input, "a service function can't take `self`"));
        };
        dependencies.push(dependency(&argument.ty));
    }

    let name = &signature.ident;
    // The attribute's hygiene at the return type, where rustc reports the mismatch without suggesting an edit...
    let output = Span::call_site().located_at(syntax::output_span(signature));
    let build = quote_spanned! {output=>
        let __laravel_service = #name(#(#dependencies),*).await;
        let __laravel_service: ::laravel::Result<_> = __laravel_service;
        __laravel_service
    };
    let register = register(build, &contracts, false);

    Ok(quote! {
        #function
        ::laravel::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |__laravel_app| { #register },
            }
        }
    })
}

pub(crate) fn expand_derive(input: DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`Service` requires a struct without generic parameters",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`Service` can only be derived for a struct",
        ));
    };

    let mut contracts = Vec::new();
    let mut transient = false;
    for attribute in input
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("service"))
    {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("transient") {
                transient = true;
            } else if meta.path.is_ident("as") {
                contracts.push(meta.value()?.parse()?);
            } else {
                return Err(meta.error("expected `transient` or `as = dyn Trait`"));
            }
            Ok(())
        })?;
    }

    let name = &input.ident;
    let fields = match &data.fields {
        Fields::Unit => quote!(),
        Fields::Named(fields) => {
            let fields = fields
                .named
                .iter()
                .map(|field| {
                    let ident = &field.ident;
                    let value = field_value(field)?;
                    Ok(quote!(#ident: #value))
                })
                .collect::<syn::Result<Vec<_>>>()?;
            quote!({ #(#fields),* })
        }
        Fields::Unnamed(fields) => {
            let fields = fields
                .unnamed
                .iter()
                .map(field_value)
                .collect::<syn::Result<Vec<_>>>()?;
            quote!((#(#fields),*))
        }
    };
    let register = register(quote!(::laravel::Result::Ok(#name #fields)), &contracts, transient);

    Ok(quote! {
        ::laravel::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name::<#name>(),
                register: |__laravel_app| { #register },
            }
        }
    })
}

fn field_value(field: &syn::Field) -> syn::Result<TokenStream> {
    let mut default = false;
    for attribute in field
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("service"))
    {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("default") {
                default = true;
                Ok(())
            } else {
                Err(meta.error("a `Service` field only accepts `#[service(default)]`"))
            }
        })?;
    }

    Ok(if default {
        quote_spanned!(field.ty.span()=> ::std::default::Default::default())
    } else {
        dependency(&field.ty)
    })
}

fn dependency(ty: &Type) -> TokenStream {
    quote_spanned!(ty.span()=> <#ty as ::laravel::container::__Dependency>::resolve(&__laravel_container).await?)
}

fn register(build: TokenStream, contracts: &[Type], transient: bool) -> TokenStream {
    let contracts = contracts.iter().map(
        |contract| quote_spanned!(contract.span()=> .__contract::<#contract>(|__laravel_service| __laravel_service)),
    );

    quote! {
        __laravel_app.__service(
            |__laravel_container: ::laravel::container::Container| async move { #build },
            #transient,
        )
            #(#contracts)*;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            ("fn stripe() -> Result<Stripe> {}", "safe async function"),
            ("async unsafe fn stripe() -> Result<Stripe> {}", "safe async function"),
            ("async fn stripe<T>() -> Result<T> {}", "without generic parameters"),
            ("async fn stripe() {}", "returns `laravel::Result<T>`"),
        ] {
            let error = expand_singleton(TokenStream::new(), syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn a_function_that_doesnt_return_a_result_is_reported_at_its_return_type() {
        let input = "async fn stripe(mailer: Inject<Mailer>) -> Stripe { todo!() }";
        let output = expand_singleton(TokenStream::new(), syn::parse_str(input).unwrap()).unwrap();

        let mut columns = syntax::columns(output, "__laravel_service");
        columns.dedup();
        assert_eq!(columns, [input.find("Stripe").unwrap()]);
    }

    #[test]
    fn contracts_are_registered_as_views_of_the_service() {
        let function = || syn::parse_str("async fn stripe() -> Result<Stripe> { todo!() }").unwrap();
        let expanded = expand_singleton(quote!(as = dyn Billing, as = dyn Payments), function())
            .unwrap()
            .to_string();
        assert!(expanded.contains("__contract :: < dyn Billing >"), "{expanded}");
        assert!(expanded.contains("__contract :: < dyn Payments >"), "{expanded}");

        for input in [quote!(dyn Billing), quote!(as dyn Billing), quote!(default)] {
            assert!(expand_singleton(input.clone(), function()).is_err(), "{input}");
        }
    }

    #[test]
    fn invalid_structs_have_actionable_errors() {
        for (input, message) in [
            ("struct Checkout<T>(T);", "without generic parameters"),
            ("enum Checkout { A }", "only be derived for a struct"),
            (
                "struct Checkout { #[service(skip)] mailer: Arc<Mailer> }",
                "only accepts `#[service(default)]`",
            ),
            (
                "#[service(default)] struct Checkout;",
                "expected `transient` or `as = dyn Trait`",
            ),
        ] {
            let error = expand_derive(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, FnArg, ItemFn, ReturnType, Token, Type};

/// The trait contracts a service is also registered under: empty, or `as = dyn Trait`, repeated.
#[derive(Default)]
pub(crate) struct Contracts(Vec<Type>);

impl Parse for Contracts {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut contracts = Vec::new();
        for contract in Punctuated::<Contract, Token![,]>::parse_terminated(input)? {
            contracts.push(contract.0);
        }
        Ok(Self(contracts))
    }
}

struct Contract(Type);

impl Parse for Contract {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if !input.peek(Token![as]) {
            return Err(input.error("expected `as = dyn Trait`"));
        }
        input.parse::<Token![as]>()?;
        input.parse::<Token![=]>()?;
        Ok(Self(input.parse()?))
    }
}

/// Expand `#[singleton]`: keep the function, and register it for discovery as its service's factory.
pub(crate) fn expand_singleton(contracts: Contracts, function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if signature.asyncness.is_none()
        || signature.unsafety.is_some()
        || signature.constness.is_some()
        || signature.abi.is_some()
        || !signature.generics.params.is_empty()
        || signature.generics.where_clause.is_some()
        || signature.variadic.is_some()
    {
        return Err(syn::Error::new_spanned(
            signature,
            "`singleton` requires a safe async function without generic parameters",
        ));
    }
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
    let register = register(quote!(#name(#(#dependencies),*).await), &contracts.0, false);

    Ok(quote! {
        #function
        ::laravel::container::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |app| { #register },
            }
        }
    })
}

/// Expand `#[derive(Service)]`: register the struct for discovery, built from its resolved fields.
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
        attribute.parse_args_with(|input: ParseStream| {
            while !input.is_empty() {
                if input.peek(Token![as]) {
                    contracts.push(input.parse::<Contract>()?.0);
                } else {
                    let option: syn::Ident = input.parse()?;
                    if option != "transient" {
                        return Err(syn::Error::new_spanned(
                            option,
                            "expected `transient` or `as = dyn Trait`",
                        ));
                    }
                    if transient {
                        return Err(syn::Error::new_spanned(
                            option,
                            "`transient` may only be specified once",
                        ));
                    }
                    transient = true;
                }

                if !input.is_empty() {
                    input.parse::<Token![,]>()?;
                }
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
        ::laravel::container::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name::<#name>(),
                register: |app| { #register },
            }
        }
    })
}

/// A field's value: resolved from the container, or its type's default with `#[service(default)]`.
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

/// Resolve one dependency from the factory's `resolver`, spanned to its type so a type that
/// can't be injected is reported where it's written.
fn dependency(ty: &Type) -> TokenStream {
    quote_spanned!(ty.span()=> <#ty as ::laravel::container::__Dependency>::resolve(&resolver).await?)
}

/// Register a service built by `build`, and each contract with the same lifetime.
fn register(build: TokenStream, contracts: &[Type], transient: bool) -> TokenStream {
    let contracts = contracts
        .iter()
        .map(|contract| quote_spanned!(contract.span()=> .__contract::<#contract>(|service| service)));

    quote! {
        app.__service(|resolver: ::laravel::container::Resolver| async move { #build }, #transient)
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
            let error = expand_singleton(Contracts::default(), syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn contracts_are_registered_as_views_of_the_service() {
        let contracts: Contracts = syn::parse_str("as = dyn Billing, as = dyn Payments").unwrap();
        let function = syn::parse_str("async fn stripe() -> Result<Stripe> { todo!() }").unwrap();
        let expanded = expand_singleton(contracts, function).unwrap().to_string();
        assert!(expanded.contains("__contract :: < dyn Billing >"), "{expanded}");
        assert!(expanded.contains("__contract :: < dyn Payments >"), "{expanded}");

        for input in ["dyn Billing", "as dyn Billing", "default"] {
            assert!(syn::parse_str::<Contracts>(input).is_err(), "{input}");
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
            (
                "#[service(transient, transient)] struct Checkout;",
                "`transient` may only be specified once",
            ),
            (
                "#[service(transient)] #[service(transient)] struct Checkout;",
                "`transient` may only be specified once",
            ),
        ] {
            let error = expand_derive(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}

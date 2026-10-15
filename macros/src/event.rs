use proc_macro2::TokenStream;
use quote::quote;
use syn::DeriveInput;

pub(crate) fn expand(event: DeriveInput) -> syn::Result<TokenStream> {
    let after_commit = after_commit(&event)?;
    let name = &event.ident;
    let (impl_generics, type_generics, where_clause) = event.generics.split_for_impl();
    if after_commit && (!event.generics.params.is_empty() || where_clause.is_some()) {
        return Err(syn::Error::new_spanned(
            &event.generics,
            "`#[event(after_commit)]` requires an event type without generic parameters",
        ));
    }
    let predicates = where_clause.map(|clause| &clause.predicates);
    let held = after_commit.then(|| {
        quote! {
            ::laravel::event::__inventory::submit! {
                ::laravel::event::__AfterCommit {
                    type_id: || ::std::any::TypeId::of::<#name>(),
                }
            }
        }
    });

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #name #type_generics
        where
            Self: ::std::marker::Send + ::std::marker::Sync + 'static,
            #predicates
        {
            /// Dispatch this event to its listeners, awaiting each in turn.
            /// See [`laravel::event::dispatch`](::laravel::event::dispatch).
            #[track_caller]
            pub fn dispatch(self) -> impl ::std::future::Future<Output = ::laravel::Result<()>> + ::std::marker::Send {
                ::laravel::event::dispatch(self)
            }

            /// Dispatch this event in a background task, without waiting for its listeners.
            /// See [`laravel::event::dispatch_background`](::laravel::event::dispatch_background).
            #[track_caller]
            pub fn dispatch_background(self) -> ::laravel::Result<()> {
                ::laravel::event::dispatch_background(self)
            }
        }

        #held
    })
}

/// Whether the event is marked `#[event(after_commit)]`.
fn after_commit(event: &DeriveInput) -> syn::Result<bool> {
    let mut after_commit = false;
    for attribute in event
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("event"))
    {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("after_commit") {
                after_commit = true;
                Ok(())
            } else {
                Err(meta.error("expected `after_commit`"))
            }
        })?;
    }

    Ok(after_commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_events_cant_wait_for_commit() {
        for input in [
            "#[event(after_commit)] struct Example<T>(T);",
            "#[event(after_commit)] struct Example<'a>(&'a str);",
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains("without generic parameters"), "{error}");
        }
        assert!(expand(syn::parse_str("struct Example<T>(T);").unwrap()).is_ok());
    }

    #[test]
    fn unknown_options_are_errors() {
        let error = expand(syn::parse_str("#[event(after_comit)] struct Example;").unwrap()).unwrap_err();
        assert!(error.to_string().contains("expected `after_commit`"), "{error}");
    }
}

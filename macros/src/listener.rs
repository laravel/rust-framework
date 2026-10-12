use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemFn;
use syn::parse::{Parse, ParseStream};

/// The listener's options: empty, or `after_commit`.
#[derive(Default)]
pub(crate) struct Args {
    after_commit: bool,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self::default());
        }
        let option: syn::Ident = input.parse()?;
        if option != "after_commit" || !input.is_empty() {
            return Err(syn::Error::new(option.span(), "`listener` only accepts `after_commit`"));
        }
        Ok(Self { after_commit: true })
    }
}

pub(crate) fn expand(args: Args, function: ItemFn) -> syn::Result<TokenStream> {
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
            "`listener` requires a safe async function without generic parameters",
        ));
    }
    if signature.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            signature,
            "a listener requires an `Event<T>` as its first argument",
        ));
    }
    let name = &signature.ident;
    let listen = if args.after_commit {
        quote!(listen_after_commit)
    } else {
        quote!(listen)
    };
    let conditions = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"));
    Ok(quote! {
        #function
        #(#conditions)*
        ::laravel::event::__inventory::submit! {
            ::laravel::event::__Registration {
                crate_name: env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |events| { events.#listen(#name); },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_signatures_have_actionable_errors() {
        for (input, message) in [
            ("fn example() {}", "safe async function"),
            ("async unsafe fn example(e: Event<E>) {}", "safe async function"),
            ("async fn example<T>(e: Event<T>) {}", "without generic parameters"),
            ("async fn example() {}", "first argument"),
        ] {
            let error = expand(Args::default(), syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn after_commit_listeners_register_with_listen_after_commit() {
        let args: Args = syn::parse_str("after_commit").unwrap();
        let expanded = expand(args, syn::parse_str("async fn example(e: Event<E>) {}").unwrap()).unwrap();
        assert!(expanded.to_string().contains("listen_after_commit"), "{expanded}");
        for input in ["after", "after_commit, after_commit", "after_commit = true"] {
            let error = syn::parse_str::<Args>(input).err().unwrap();
            assert!(error.to_string().contains("only accepts `after_commit`"), "{error}");
        }
    }
}

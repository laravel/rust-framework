use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{ItemStruct, Path, Token};

pub(crate) struct StatefulHandlerArgs {
    crate_path: Path,
}

impl Default for StatefulHandlerArgs {
    fn default() -> Self {
        Self {
            crate_path: syn::parse_quote!(::laravel),
        }
    }
}

impl Parse for StatefulHandlerArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self::default());
        }

        if input.peek(Token![crate]) {
            input.parse::<Token![crate]>()?;
        } else {
            let ident: syn::Ident = input.parse()?;
            if ident != "crate" {
                return Err(syn::Error::new_spanned(ident, "expected `crate = ...`"));
            }
        }

        input.parse::<Token![=]>()?;

        let crate_path = if input.peek(syn::LitStr) {
            let lit: syn::LitStr = input.parse()?;
            lit.parse::<Path>()?
        } else {
            input.parse::<Path>()?
        };

        if !input.is_empty() {
            return Err(syn::Error::new(
                input.span(),
                "unexpected arguments; expected `crate = ...`",
            ));
        }

        Ok(Self { crate_path })
    }
}

pub(crate) fn expand(args: StatefulHandlerArgs, item: ItemStruct) -> syn::Result<TokenStream> {
    // `StatefulHandler` requires `'static`, which a struct with a lifetime parameter can't promise.
    if let Some(lifetime) = item.generics.lifetimes().next() {
        return Err(syn::Error::new_spanned(
            lifetime,
            "`#[stateful_handler]` can't be used on a struct with lifetime parameters: \
             the container hands out `Arc<Self>`, so the controller must be `'static`",
        ));
    }

    let name = &item.ident;
    let crate_path = &args.crate_path;
    let (impl_generics, type_generics, where_clause) = item.generics.split_for_impl();

    Ok(quote! {
        #item

        impl #impl_generics #crate_path::routing::StatefulHandler for #name #type_generics #where_clause {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_str(args: &str, item: &str) -> syn::Result<String> {
        let args: StatefulHandlerArgs = syn::parse_str(args)?;
        let item: ItemStruct = syn::parse_str(item).unwrap();
        expand(args, item).map(|output| output.to_string())
    }

    fn args_error(args: &str) -> String {
        match syn::parse_str::<StatefulHandlerArgs>(args) {
            Ok(_) => panic!("`{args}` should not parse"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn it_implements_stateful_handler_and_keeps_the_struct_unchanged() {
        let output = expand_str("", "#[derive(Debug)] pub struct HomeController;").unwrap();
        assert!(
            output.starts_with("# [derive (Debug)] pub struct HomeController ;"),
            "{output}"
        );
        assert!(output.contains("impl :: laravel :: routing :: StatefulHandler for HomeController"));
    }

    #[test]
    fn generics_and_where_clauses_are_preserved() {
        let output = expand_str(
            "",
            "struct Controller<T: Clone, const N: usize = 1> where T: Send { value: T }",
        )
        .unwrap();
        assert!(
            output.contains(
                "impl < T : Clone , const N : usize > :: laravel :: routing :: StatefulHandler \
                 for Controller < T , N > where T : Send { }"
            ),
            "{output}"
        );
    }

    #[test]
    fn lifetime_parameters_are_rejected() {
        let error = expand_str("", "struct Controller<'a>(&'a str);")
            .unwrap_err()
            .to_string();
        assert!(error.contains("lifetime parameters"), "{error}");
        assert!(error.contains("'static"), "{error}");
    }

    #[test]
    fn crate_path_can_be_overridden() {
        for args in ["crate = ::my_laravel", "crate = \"::my_laravel\""] {
            let output = expand_str(args, "struct HomeController;").unwrap();
            assert!(
                output.contains("impl :: my_laravel :: routing :: StatefulHandler for HomeController"),
                "{args}: {output}"
            );
        }

        let output = expand_str("crate = framework", "struct HomeController;").unwrap();
        assert!(output.contains("impl framework :: routing :: StatefulHandler for HomeController"));
    }

    #[test]
    fn malformed_arguments_are_rejected() {
        assert!(args_error("path = ::laravel").contains("expected `crate = ...`"));
        assert!(args_error("crate").contains("expected `=`"));
        assert!(args_error("crate =").contains("expected"));
        assert!(args_error("crate = ::laravel, extra").contains("unexpected arguments"));
        assert!(args_error("crate = 42").contains("expected"));
        assert!(args_error("\"crate\"").contains("expected"));
    }
}

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{Ident, UseTree};

const ACTIONS: [&str; 7] = ["index", "create", "store", "show", "edit", "update", "destroy"];

/// Expand `resource!(photos::{index, show})`: a `Resource` with each named handler as the action
/// of the same name.
pub(crate) fn expand(tree: UseTree) -> syn::Result<TokenStream> {
    let mut module = Vec::new();
    let mut tree = &tree;
    let handlers: Vec<&Ident> = loop {
        match tree {
            UseTree::Path(path) => {
                module.push(&path.ident);
                tree = &path.tree;
            }
            UseTree::Name(name) => break vec![&name.ident],
            UseTree::Group(group) => {
                break group
                    .items
                    .iter()
                    .map(|item| match item {
                        UseTree::Name(name) => Ok(&name.ident),
                        other => Err(syn::Error::new_spanned(
                            other,
                            "list the module's handlers by their action names, such as `photos::{index, show}`",
                        )),
                    })
                    .collect::<syn::Result<_>>()?;
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "name the module's handlers by their action names, such as `photos::{index, show}`",
                ));
            }
        }
    };
    if module.is_empty() {
        return Err(syn::Error::new_spanned(
            handlers[0],
            "name the handlers' module, such as `photos::{index, show}`",
        ));
    }

    let mut seen = Vec::new();
    let mut actions = Vec::new();
    for handler in handlers {
        let name = handler.to_string();
        if !ACTIONS.contains(&name.as_str()) {
            return Err(syn::Error::new_spanned(
                handler,
                format!(
                    "`{name}` isn't a resource action: they're `index`, `create`, `store`, `show`, `edit`, `update` and `destroy`. Register other handlers with `route.get(..)` and the like"
                ),
            ));
        }
        if seen.contains(&name) {
            return Err(syn::Error::new_spanned(handler, format!("`{name}` is listed twice")));
        }
        seen.push(name);
        actions.push(quote_spanned!(handler.span()=> .#handler(#(#module::)*#handler)));
    }

    Ok(quote! {
        ::laravel::routing::Resource::new() #(#actions)*
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handlers_become_their_actions() {
        let expanded = expand(syn::parse_str("http::handlers::photos::{index, show}").unwrap())
            .unwrap()
            .to_string();
        assert_eq!(
            expanded,
            ":: laravel :: routing :: Resource :: new () . index (http :: handlers :: photos :: index) . show (http :: handlers :: photos :: show)"
        );

        let single = expand(syn::parse_str("photos::index").unwrap()).unwrap().to_string();
        assert!(single.ends_with(". index (photos :: index)"), "{single}");
    }

    #[test]
    fn invalid_lists_have_actionable_errors() {
        for (input, message) in [
            ("photos::{index, publish}", "`publish` isn't a resource action"),
            ("photos::{index, index}", "listed twice"),
            ("photos::{index as list}", "by their action names"),
            ("photos::*", "by their action names"),
            ("photos::{admin::index}", "by their action names"),
            ("index", "name the handlers' module"),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}

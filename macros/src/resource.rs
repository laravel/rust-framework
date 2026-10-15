use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::{Ident, UseTree};

const ACTIONS: [&str; 7] = ["index", "create", "store", "show", "edit", "update", "destroy"];

/// Which router method the macro registers with.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Resource,
    Singleton,
}

/// Expand `resource!(photos)` or `resource!(photos::{index, show})` into a registration on the
/// caller's `route`, named after the module.
pub(crate) fn expand(kind: Kind, tree: UseTree) -> syn::Result<TokenStream> {
    let macro_name = match kind {
        Kind::Resource => "resource",
        Kind::Singleton => "singleton",
    };
    let mut path = Vec::new();
    let mut tree = &tree;
    let listed: Option<Vec<&Ident>> = loop {
        match tree {
            UseTree::Path(segment) => {
                path.push(&segment.ident);
                tree = &segment.tree;
            }
            UseTree::Name(name) => {
                path.push(&name.ident);
                break None;
            }
            UseTree::Group(group) => {
                break Some(
                    group
                        .items
                        .iter()
                        .map(|item| match item {
                            UseTree::Name(name) => Ok(&name.ident),
                            other => Err(syn::Error::new_spanned(
                                other,
                                "list the module's handlers by their action names, such as `photos::{index, show}`",
                            )),
                        })
                        .collect::<syn::Result<_>>()?,
                );
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    format!(
                        "name the handlers' module, such as `{macro_name}!(photos)`, or list its actions, such as `{macro_name}!(photos::{{index, show}})`"
                    ),
                ));
            }
        }
    };
    let name = name(&path).ok_or_else(|| {
        syn::Error::new_spanned(
            path.last().expect("a use tree names at least one segment"),
            format!("name the handlers' module, such as `{macro_name}!(photos)`"),
        )
    })?;
    let resource = match listed {
        Some(handlers) => listed_actions(&path, handlers)?,
        None => found_actions(&path),
    };
    let route = Ident::new("route", Span::call_site());
    let method = format_ident!("{macro_name}");

    Ok(quote! {
        #route.#method(#name, #resource)
    })
}

/// The resource's name from its module's path: the segments after any `crate`, `self` or `super`
/// and the last `handlers`, joined with dots, so `handlers::photos::comments` is `photos.comments`.
fn name(path: &[&Ident]) -> Option<String> {
    let segments: Vec<String> = path.iter().map(ToString::to_string).collect();
    let start = segments
        .iter()
        .rposition(|segment| segment == "handlers")
        .map_or(0, |handlers| handlers + 1);
    let segments: Vec<String> = segments[start..]
        .iter()
        .skip_while(|segment| ["crate", "self", "super"].contains(&segment.as_str()))
        .map(|segment| segment.replace('_', "-"))
        .collect();
    if segments.is_empty()
        || segments
            .iter()
            .any(|segment| ["crate", "self", "super"].contains(&segment.as_str()))
    {
        return None;
    }

    Some(segments.join("."))
}

/// A `Resource` with each listed handler as the action of the same name.
fn listed_actions(module: &[&Ident], handlers: Vec<&Ident>) -> syn::Result<TokenStream> {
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

/// A `Resource` with every handler the module has that's named after an action.
fn found_actions(module: &[&Ident]) -> TokenStream {
    // A glob import in an inner block shadows the outer placeholders, so each name is the
    // module's handler if it has one, and a placeholder that adds nothing if not...
    let names: Vec<Ident> = ACTIONS.iter().map(|action| format_ident!("{action}")).collect();
    let variants: Vec<Ident> = ACTIONS
        .iter()
        .map(|action| format_ident!("{}{}", action[..1].to_uppercase(), &action[1..]))
        .collect();

    quote! {
        {
            #(
                #[allow(non_upper_case_globals, dead_code)]
                const #names: ::laravel::routing::__Missing = ::laravel::routing::__Missing;
            )*
            {
                #[allow(unused_imports)]
                use #(#module)::*::*;
                #[allow(unused_imports)]
                use ::laravel::routing::{__AddAction as _, __SkipAction as _};

                let resource = ::laravel::routing::Resource::new();
                #(
                    let resource = (&::laravel::routing::__Probe(#names))
                        .__action(resource, ::laravel::routing::Action::#variants);
                )*
                resource
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_handlers_become_their_actions_on_the_callers_router() {
        let expanded = expand(
            Kind::Resource,
            syn::parse_str("http::handlers::photos::{index, show}").unwrap(),
        )
        .unwrap()
        .to_string();
        assert_eq!(
            expanded,
            "route . resource (\"photos\" , :: laravel :: routing :: Resource :: new () . index (http :: handlers :: photos :: index) . show (http :: handlers :: photos :: show))"
        );
    }

    #[test]
    fn names_nest_the_modules_after_the_handlers_module() {
        for (input, expected) in [
            ("photos", "photos"),
            ("photos::comments", "photos.comments"),
            ("crate::http::handlers::photos::comments", "photos.comments"),
            ("laravel_omega_package::handlers::photos", "photos"),
            ("self::admin::users::{index}", "admin.users"),
            ("super::blog_posts", "blog-posts"),
        ] {
            let expanded = expand(Kind::Resource, syn::parse_str(input).unwrap())
                .unwrap()
                .to_string();
            assert!(
                expanded.starts_with(&format!("route . resource (\"{expected}\" ,")),
                "{input}: {expanded}"
            );
        }
    }

    #[test]
    fn names_come_from_the_module_with_dashes_for_underscores() {
        let expanded = expand(Kind::Singleton, syn::parse_str("handlers::blog_posts").unwrap())
            .unwrap()
            .to_string();
        assert!(
            expanded.starts_with("route . singleton (\"blog-posts\" ,"),
            "{expanded}"
        );
        assert!(expanded.contains("use handlers :: blog_posts :: * ;"), "{expanded}");
    }

    #[test]
    fn invalid_input_has_actionable_errors() {
        for (input, message) in [
            ("photos::{index, publish}", "`publish` isn't a resource action"),
            ("photos::{index, index}", "listed twice"),
            ("photos::{index as list}", "by their action names"),
            ("photos::*", "name the handlers' module"),
            ("photos::{admin::index}", "by their action names"),
            ("super", "name the handlers' module"),
            ("crate::http::handlers", "name the handlers' module"),
            ("photos::super::comments", "name the handlers' module"),
        ] {
            let error = expand(Kind::Resource, syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}

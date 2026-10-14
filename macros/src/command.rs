use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{FnArg, ImplItem, ImplItemFn, ItemImpl, ReturnType, Type};

pub(crate) fn expand(implementation: ItemImpl) -> syn::Result<TokenStream> {
    if implementation.trait_.is_some()
        || !implementation.generics.params.is_empty()
        || implementation.generics.where_clause.is_some()
    {
        return Err(syn::Error::new_spanned(
            &implementation,
            "`command` requires an inherent impl without generic parameters",
        ));
    }

    let handler = handler(&implementation)?;
    let signature = &handler.sig;

    let mut console = false;
    let mut application = false;
    let mut resolve = Vec::new();
    let mut arguments = Vec::new();
    for (index, argument) in signature.inputs.iter().skip(1).enumerate() {
        let FnArg::Typed(argument) = argument else {
            unreachable!("only the first argument can be a receiver")
        };
        let ty = &argument.ty;
        if is_console(ty) {
            if console {
                return Err(syn::Error::new_spanned(
                    argument,
                    "`handle` takes at most one `&mut Console`",
                ));
            }
            console = true;
            arguments.push(quote! { __laravel_console });
        } else if is_application(ty) {
            if application {
                return Err(syn::Error::new_spanned(
                    argument,
                    "`handle` takes at most one `&Application`",
                ));
            }
            application = true;
            arguments.push(quote! { __laravel_application });
        } else {
            let name = format_ident!("__laravel_dependency_{index}");
            resolve.push(quote! {
                let #name: #ty = <#ty as ::laravel::console::__Dependency>::resolve().await?;
            });
            arguments.push(quote! { #name });
        }
    }

    let ty = &implementation.self_ty;
    let conditions = implementation
        .attrs
        .iter()
        .chain(&handler.attrs)
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"));

    // Report an unsupported return type at the handler's signature rather than at the attribute...
    let output = match &signature.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => signature.ident.span(),
    };
    let result = quote_spanned! {output=> ::laravel::console::CommandResult::into_result(__laravel_output)};

    Ok(quote! {
        #implementation

        #(#conditions)*
        impl ::laravel::console::Command for #ty {
            async fn handle(
                self,
                __laravel_application: &::laravel::Application,
                __laravel_console: &mut ::laravel::console::Console,
            ) -> ::laravel::Result<u8> {
                #(#resolve)*
                let __laravel_output = <#ty>::handle(self, #(#arguments),*).await;
                #result
            }
        }
    })
}

/// The impl's `handle` method, which must be a safe, non-generic async method consuming `self`.
fn handler(implementation: &ItemImpl) -> syn::Result<&ImplItemFn> {
    let handler = implementation
        .items
        .iter()
        .find_map(|item| match item {
            ImplItem::Fn(method) if method.sig.ident == "handle" => Some(method),
            _ => None,
        })
        .ok_or_else(|| syn::Error::new_spanned(implementation, "a command requires an async `handle` method"))?;

    let signature = &handler.sig;
    if signature.asyncness.is_none()
        || signature.unsafety.is_some()
        || signature.constness.is_some()
        || signature.abi.is_some()
        || !signature.generics.params.is_empty()
        || signature.generics.where_clause.is_some()
    {
        return Err(syn::Error::new_spanned(
            signature,
            "`handle` must be a safe async method without generic parameters",
        ));
    }

    if !matches!(signature.inputs.first(), Some(FnArg::Receiver(receiver)) if receiver.reference.is_none() && receiver.colon_token.is_none())
    {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            "`handle` must consume `self`",
        ));
    }

    Ok(handler)
}

fn is_console(ty: &Type) -> bool {
    is_reference_to(ty, true, "Console")
}

fn is_application(ty: &Type) -> bool {
    is_reference_to(ty, false, "Application")
}

fn is_reference_to(ty: &Type, mutable: bool, name: &str) -> bool {
    matches!(ty, Type::Reference(reference) if reference.mutability.is_some() == mutable
        && matches!(&*reference.elem, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_handlers_have_actionable_errors() {
        for (input, expected) in [
            ("impl Example {}", "requires an async `handle`"),
            ("impl Example { fn handle(self) {} }", "safe async method"),
            ("impl Example { async fn handle(&self) {} }", "consume `self`"),
            (
                "impl<T> Example<T> { async fn handle(self) {} }",
                "without generic parameters",
            ),
            (
                "impl Example { async fn handle(self, a: &mut Console, b: &mut Console) {} }",
                "at most one",
            ),
            (
                "impl Example { async fn handle(self, a: &Application, b: &Application) {} }",
                "at most one",
            ),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, FnArg, ImplItem, ImplItemFn, ItemFn, ItemImpl, LitStr, Meta, Pat, ReturnType, Token, Type};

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

/// A function command's options: its name, then any of clap's `#[command(..)]` options.
pub(crate) struct Options {
    name: Option<LitStr>,
    rest: Punctuated<Meta, Token![,]>,
}

impl Parse for Options {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name = if input.peek(LitStr) {
            let name = input.parse()?;
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
            Some(name)
        } else {
            None
        };

        Ok(Self {
            name,
            rest: Punctuated::parse_terminated(input)?,
        })
    }
}

impl Options {
    pub(crate) fn is_empty(&self) -> bool {
        self.name.is_none() && self.rest.is_empty()
    }

    fn names_command(&self) -> bool {
        self.name.is_some()
            || self
                .rest
                .iter()
                .any(|option| matches!(option, Meta::NameValue(value) if value.path.is_ident("name")))
    }
}

/// What a function command's parameter becomes.
enum Parameter<'a> {
    Console,
    Application,
    Dependency(&'a Type),
    Argument(&'a syn::Ident),
}

/// Expand `#[command("name")]` on an async function: a clap struct of the same name built from
/// its arguments, whose `Command::handle` calls the function.
pub(crate) fn expand_function(options: Options, mut function: ItemFn) -> syn::Result<TokenStream> {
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
            "a command function must be a safe async function without generic parameters",
        ));
    }
    if !options.names_command() {
        return Err(syn::Error::new_spanned(
            &signature.ident,
            "a command needs a name, such as `#[command(\"mail:send\")]`",
        ));
    }

    let name = function.sig.ident.clone();
    let module = format_ident!("__laravel_command_{name}");
    let visibility = &function.vis;
    let visibility = quote!(#visibility);

    // The struct takes the function's documentation, and the clap attributes written after `#[command]`...
    let documentation: Vec<TokenStream> = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"))
        .map(|attribute| quote!(#attribute))
        .collect();
    let (groups, attributes): (Vec<_>, Vec<_>) = std::mem::take(&mut function.attrs)
        .into_iter()
        .partition(|attribute| attribute.path().is_ident("group"));
    function.attrs = attributes;
    let conditions: Vec<TokenStream> = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr"))
        .map(|attribute| quote!(#attribute))
        .collect();

    let mut console = false;
    let mut application = false;
    let mut fields = Vec::new();
    let mut parameters = Vec::new();
    for input in &mut function.sig.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(input, "a command function can't take `self`"));
        };
        let field_attributes: Vec<Attribute> = std::mem::take(&mut argument.attrs)
            .into_iter()
            .filter(|attribute| {
                ["doc", "arg", "command", "clap", "value"]
                    .iter()
                    .any(|name| attribute.path().is_ident(name))
            })
            .collect();
        let ty = &*argument.ty;

        let parameter = if is_console(ty) {
            if std::mem::replace(&mut console, true) {
                return Err(syn::Error::new_spanned(
                    argument,
                    "a command takes at most one `&mut Console`",
                ));
            }
            Parameter::Console
        } else if is_application(ty) {
            if std::mem::replace(&mut application, true) {
                return Err(syn::Error::new_spanned(
                    argument,
                    "a command takes at most one `&Application`",
                ));
            }
            Parameter::Application
        } else if is_dependency(ty) {
            Parameter::Dependency(ty)
        } else {
            let Pat::Ident(pattern) = &*argument.pat else {
                return Err(syn::Error::new_spanned(
                    &argument.pat,
                    "a command's argument is named by a plain identifier, which becomes its name on the command line",
                ));
            };
            let ident = &pattern.ident;
            fields.push(quote! { #(#field_attributes)* pub #ident: #ty });
            Parameter::Argument(ident)
        };
        if !field_attributes.is_empty() && !matches!(parameter, Parameter::Argument(_)) {
            return Err(syn::Error::new_spanned(
                &field_attributes[0],
                "only the command's own arguments take documentation and `#[arg(..)]`",
            ));
        }
        parameters.push(parameter);
    }

    let mut resolve = Vec::new();
    let arguments: Vec<_> = parameters
        .iter()
        .enumerate()
        .map(|(index, parameter)| match parameter {
            Parameter::Console => quote!(__laravel_console),
            Parameter::Application => quote!(__laravel_application),
            Parameter::Dependency(ty) => {
                let binding = format_ident!("__laravel_dependency_{index}");
                resolve.push(quote_spanned! {ty.span()=>
                    let #binding: #ty = <#ty as ::laravel::console::__Dependency>::resolve().await?;
                });
                quote!(#binding)
            }
            Parameter::Argument(ident) => quote!(__laravel_arguments.#ident),
        })
        .collect();

    let output = match &function.sig.output {
        ReturnType::Type(_, output) => output.span(),
        ReturnType::Default => function.sig.ident.span(),
    };
    let result = quote_spanned! {output=> ::laravel::console::CommandResult::into_result(__laravel_output)};

    let command_name = options.name.iter().map(|name| quote!(name = #name));
    let rest = options.rest.iter();
    let path = quote!(#module::#name);
    let registration = registration(&path, &conditions);

    // A command's arguments are its command line, so long parameter lists are expected...
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));

    Ok(quote! {
        #function

        #(#conditions)*
        #[allow(unused_imports)]
        #visibility use #module::#name;

        #(#conditions)*
        #[doc(hidden)]
        mod #module {
            #[allow(unused_imports)]
            use super::*;
            use ::laravel::console::clap;

            #(#documentation)*
            #[derive(clap::Parser)]
            #[command(#(#command_name,)* #(#rest),*)]
            #(#groups)*
            #[allow(non_camel_case_types)]
            pub struct #name {
                #(#fields,)*
            }

            impl ::laravel::console::Command for #name {
                async fn handle(
                    self,
                    __laravel_application: &::laravel::Application,
                    __laravel_console: &mut ::laravel::console::Console,
                ) -> ::laravel::Result<u8> {
                    let __laravel_arguments = self;
                    #(#resolve)*
                    let __laravel_output = super::#name(#(#arguments),*).await;
                    #result
                }
            }
        }

        #registration
    })
}

/// Register a command type for discovery in its crate.
fn registration(ty: &TokenStream, conditions: &[TokenStream]) -> TokenStream {
    quote! {
        #(#conditions)*
        ::laravel::console::__inventory::submit! {
            ::laravel::console::__Registration {
                crate_name: env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name::<#ty>(),
                definition: || <#ty as ::laravel::console::clap::CommandFactory>::command(),
                register: |commands| { commands.add::<#ty>(); },
            }
        }
    }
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

/// Whether the type is a service or config section the command receives, rather than an argument.
fn is_dependency(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "Inject" || segment.ident == "Section"))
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

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (options, input, expected) in [
            ("\"work\"", "fn work() {}", "safe async function"),
            ("\"work\"", "async fn work<T>() {}", "without generic parameters"),
            ("", "async fn work() {}", "needs a name"),
            ("about = \"Work\"", "async fn work() {}", "needs a name"),
            ("\"work\"", "async fn work((a, b): (u8, u8)) {}", "plain identifier"),
            (
                "\"work\"",
                "async fn work(a: &mut Console, b: &mut Console) {}",
                "at most one",
            ),
            (
                "\"work\"",
                "async fn work(/// Docs.\n mailer: Inject<Mailer>) {}",
                "only the command's own arguments",
            ),
        ] {
            let options: Options = syn::parse_str(options).unwrap();
            let error = expand_function(options, syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(expected), "{input}: {error}");
        }
    }

    #[test]
    fn options_are_passed_to_clap_after_the_name() {
        let options: Options = syn::parse_str("\"mail:send\", visible_alias = \"mail\", hide = true").unwrap();
        let function = syn::parse_str(
            "async fn send(/// The user.\n user: u64, #[arg(long)] queue: String, mailer: Inject<Mailer>) {}",
        )
        .unwrap();
        let expanded = expand_function(options, function).unwrap().to_string();

        assert!(
            expanded.contains("# [command (name = \"mail:send\" , visible_alias = \"mail\" , hide = true)]"),
            "{expanded}"
        );
        assert!(
            expanded.contains("# [doc = \" The user.\"] pub user : u64"),
            "{expanded}"
        );
        assert!(expanded.contains("# [arg (long)] pub queue : String"), "{expanded}");
        assert!(!expanded.contains("pub mailer"), "{expanded}");
    }
}

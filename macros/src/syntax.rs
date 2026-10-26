//! Syntax checks that several macros share.

use std::fmt::Display;

use syn::{GenericArgument, PathArguments, Signature, Type};

/// Fail with `message` at the signature unless the function is async, safe, not `const`, and has
/// no ABI, generic parameters or variadic arguments.
pub(crate) fn require_async(signature: &Signature, message: impl Display) -> syn::Result<()> {
    if signature.asyncness.is_none() || !is_plain(signature) {
        return Err(syn::Error::new_spanned(signature, message));
    }

    Ok(())
}

/// Whether the function is safe, not `const`, and has no ABI, generic parameters or variadic arguments.
pub(crate) fn is_plain(signature: &Signature) -> bool {
    signature.unsafety.is_none()
        && signature.constness.is_none()
        && signature.abi.is_none()
        && signature.generics.params.is_empty()
        && signature.generics.where_clause.is_none()
        && signature.variadic.is_none()
}

/// The `T` in `Option<T>`.
pub(crate) fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };

    match arguments.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// Whether the type's path ends in `name`, such as `laravel::http::Next` for `Next`.
pub(crate) fn is_named(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == name))
}

/// Whether the type is a shared reference to a type named `name`.
pub(crate) fn is_reference_to(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Reference(reference) if reference.mutability.is_none() && is_named(&reference.elem, name))
}

/// Whether the type is a mutable reference to a type named `name`.
pub(crate) fn is_mut_reference_to(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Reference(reference) if reference.mutability.is_some() && is_named(&reference.elem, name))
}

/// Whether the argument is resolved from the container: `Inject<T>` or `Section<T>`.
pub(crate) fn is_dependency(ty: &Type) -> bool {
    is_named(ty, "Inject") || is_named(ty, "Section")
}

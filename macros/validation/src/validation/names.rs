//! The input names that serde deserializes each field from, mirroring serde's rename rules.

use syn::{Attribute, Expr, LitStr, Token};

use crate::syntax::{rename_field, serde_name};

#[derive(Default)]
pub(super) struct Names {
    pub(super) rename: Option<String>,
    pub(super) rename_all: Option<LitStr>,
    pub(super) aliases: Vec<String>,
    pub(super) skip: bool,
}

pub(super) fn names(attrs: &[Attribute]) -> syn::Result<Names> {
    let mut names = Names::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
                if let Some(value) = serde_name(&meta, true)? {
                    if meta.path.is_ident("rename") {
                        names.rename = Some(value.value());
                    } else {
                        names.rename_all = Some(value);
                    }
                }
            } else if meta.path.is_ident("alias") {
                names.aliases.push(meta.value()?.parse::<LitStr>()?.value());
            } else if meta.path.is_ident("skip") || meta.path.is_ident("skip_deserializing") {
                names.skip = true;
            } else if ["flatten", "deserialize_with", "with", "from", "try_from", "transparent"]
                .iter()
                .any(|name| meta.path.is_ident(name))
            {
                return Err(meta.error(
                    "`Validate` doesn't support this serde attribute; declare the fields directly, or give the field its own type that derives `Newtype`",
                ));
            } else if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|meta| {
                    let _: Expr = meta.value()?.parse()?;
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }
    Ok(names)
}

pub(super) fn rename(name: &str, case: Option<&LitStr>) -> syn::Result<String> {
    let Some(case) = case else {
        return Ok(name.to_owned());
    };
    rename_field(name, &case.value())
        .ok_or_else(|| syn::Error::new(case.span(), "unsupported serde rename_all convention"))
}

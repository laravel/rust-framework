use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, GenericArgument, LitStr, Path, PathArguments, Token, Type};

/// Expand `#[derive(Section)]`: the section's `Default` and `from_env`, and its registration for discovery.
pub(crate) fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`Section` requires a struct without generic parameters",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`Section` can only be derived for a struct",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`Section` requires a struct with named fields",
        ));
    };

    let fields = named.named.iter().map(Field::parse).collect::<syn::Result<Vec<_>>>()?;
    let defaults = fields.iter().map(Field::default_value);
    let reads = fields.iter().map(Field::read);
    let table = fields.iter().map(Field::row);
    let name = &input.ident;

    // The compiler evaluates `cfg` and `cfg_attr` before expanding this, so an excluded section never arrives...
    Ok(quote! {
        impl ::std::default::Default for #name {
            fn default() -> Self {
                Self { #(#defaults),* }
            }
        }

        impl #name {
            /// Read the section from the environment, over its defaults.
            ///
            /// | Field | Variable | Default |
            /// | --- | --- | --- |
            #(#[doc = #table])*
            ///
            /// Invalid and missing required values are recorded in `env`, and stop the
            /// application from starting.
            pub fn from_env(env: &::laravel::config::Env) -> Self {
                let default = <Self as ::std::default::Default>::default();

                Self { #(#reads),* }
            }
        }

        ::laravel::config::__inventory::submit! {
            ::laravel::config::__Registration {
                crate_name: env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name::<#name>(),
                configure: |config, env| { config.set(#name::from_env(env)); },
            }
        }
    })
}

/// One field of a section: where it's read from and what it defaults to.
struct Field<'a> {
    ident: &'a syn::Ident,
    ty: &'a Type,
    env: Option<EnvAttribute>,
    default: Option<Expr>,
}

impl<'a> Field<'a> {
    fn parse(field: &'a syn::Field) -> syn::Result<Self> {
        let mut env: Option<EnvAttribute> = None;
        let mut default = None;
        for attribute in &field.attrs {
            if attribute.path().is_ident("env") {
                if env.is_some() {
                    return Err(syn::Error::new_spanned(attribute, "a field takes one `#[env(..)]`"));
                }
                env = Some(attribute.parse_args()?);
            } else if attribute.path().is_ident("section") {
                attribute.parse_nested_meta(|meta| {
                    if meta.path.is_ident("default") {
                        default = Some(meta.value()?.parse()?);
                        Ok(())
                    } else {
                        Err(meta.error("a section's field only accepts `#[section(default = ..)]`"))
                    }
                })?;
            }
        }

        if let Some(env) = &mut env {
            if let Some(expression) = env.default.take() {
                if default.is_some() {
                    return Err(syn::Error::new_spanned(
                        expression,
                        "the field's default is given twice",
                    ));
                }
                default = Some(expression);
            }
            env.check(&field.ty, default.as_ref())?;
        }

        Ok(Self {
            ident: field.ident.as_ref().expect("named fields have names"),
            ty: &field.ty,
            env,
            default,
        })
    }

    /// The field's default, as `Default` builds it.
    fn default_value(&self) -> TokenStream {
        let ident = &self.ident;
        let ty = self.ty;
        let Some(default) = &self.default else {
            return quote_spanned!(ty.span()=> #ident: ::std::default::Default::default());
        };

        let unit = self.env.as_ref().and_then(|env| env.unit.as_ref());
        // A string literal becomes the field's own type, such as a `String` or a `PathBuf`...
        let value = match (unit, default) {
            (Some(Unit::Seconds), _) => quote!(::std::time::Duration::from_secs(#default)),
            (Some(Unit::Minutes), _) => quote!(::std::time::Duration::from_mins(#default)),
            (
                None,
                Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(_), ..
                }),
            ) => quote!(::std::convert::Into::into(#default)),
            (None, _) => quote!(#default),
        };
        let value = if option_inner(ty).is_some() {
            quote!(::std::option::Option::Some(#value))
        } else {
            value
        };

        quote_spanned!(default.span()=> #ident: #value)
    }

    /// The field's value in `from_env`: read from the environment, or else its default.
    fn read(&self) -> TokenStream {
        let ident = &self.ident;
        let Some(env) = &self.env else {
            return quote!(#ident: default.#ident);
        };

        let optional = option_inner(self.ty);
        let value_ty = optional.unwrap_or(self.ty);
        if env.required {
            let name = &env.names[0];
            return quote_spanned!(self.ty.span()=> #ident: env.require::<#value_ty>(#name));
        }

        let value = match &env.with {
            Some(with) => quote_spanned!(with.span()=> #with(env)),
            None => {
                let mut reads = env.names.iter().map(|name| env.read(name, value_ty));
                let first = reads
                    .next()
                    .expect("an `env` attribute without `with` names a variable");
                reads.fold(first, |value, fallback| quote!(#value.or_else(|| #fallback)))
            }
        };

        if optional.is_some() {
            quote!(#ident: #value.or(default.#ident))
        } else {
            quote!(#ident: #value.unwrap_or(default.#ident))
        }
    }

    /// The field's row in `from_env`'s table of variables.
    fn row(&self) -> String {
        let variable = self.env.as_ref().map_or_else(String::new, EnvAttribute::describe);
        let default = match &self.default {
            Some(default) => {
                let text = match default {
                    Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(text),
                        ..
                    }) => text.value(),
                    other => compact(&quote!(#other)),
                };
                let unit = match self.env.as_ref().and_then(|env| env.unit.as_ref()) {
                    Some(Unit::Seconds) => " seconds",
                    Some(Unit::Minutes) => " minutes",
                    None => "",
                };
                format!("`{text}`{unit}")
            }
            None if option_inner(self.ty).is_some() || is_vec(self.ty) => "none".to_owned(),
            None => "the type's default".to_owned(),
        };

        format!("| `{}` | {variable} | {default} |", self.ident)
    }
}

/// `#[env("NAME", "FALLBACK", required, seconds, separator = ",", with = path, default = ..)]`.
struct EnvAttribute {
    names: Vec<LitStr>,
    required: bool,
    unit: Option<Unit>,
    separator: Option<LitStr>,
    with: Option<Path>,
    default: Option<Expr>,
}

enum Unit {
    Seconds,
    Minutes,
}

impl Unit {
    fn parser(&self) -> TokenStream {
        match self {
            Self::Seconds => quote!(::laravel::config::__Seconds),
            Self::Minutes => quote!(::laravel::config::__Minutes),
        }
    }
}

impl Parse for EnvAttribute {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut attribute = Self {
            names: Vec::new(),
            required: false,
            unit: None,
            separator: None,
            with: None,
            default: None,
        };

        while !input.is_empty() {
            if input.peek(LitStr) {
                attribute.names.push(input.parse()?);
            } else {
                let option: syn::Ident = input.parse()?;
                match option.to_string().as_str() {
                    "required" => attribute.required = true,
                    "seconds" | "minutes" if attribute.unit.is_some() => {
                        return Err(syn::Error::new(option.span(), "a field takes one unit"));
                    }
                    "seconds" => attribute.unit = Some(Unit::Seconds),
                    "minutes" => attribute.unit = Some(Unit::Minutes),
                    "separator" => {
                        input.parse::<Token![=]>()?;
                        attribute.separator = Some(input.parse()?);
                    }
                    "with" => {
                        input.parse::<Token![=]>()?;
                        attribute.with = Some(input.parse()?);
                    }
                    "default" => {
                        input.parse::<Token![=]>()?;
                        attribute.default = Some(input.parse()?);
                    }
                    _ => {
                        return Err(syn::Error::new(
                            option.span(),
                            "`env` accepts variable names, then `required`, `seconds`, `minutes`, \
                             `separator = \"..\"`, `with = function` or `default = ..`",
                        ));
                    }
                }
            }

            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        Ok(attribute)
    }
}

impl EnvAttribute {
    /// Reject combinations that can't work, where they're written.
    fn check(&self, ty: &Type, default: Option<&Expr>) -> syn::Result<()> {
        let span = ty.span();
        let error = |message: &str| Err(syn::Error::new(span, message));

        if self.names.is_empty() && self.with.is_none() {
            return error("`env` names a variable, such as `#[env(\"APP_NAME\")]`, or a function with `with = ..`");
        }
        if self.with.is_some() && (!self.names.is_empty() || self.unit.is_some() || self.separator.is_some()) {
            return error(
                "`with = ..` reads the field itself, so it can't be combined with variable names, units or a separator",
            );
        }
        if self.unit.is_some() && self.separator.is_some() {
            return error("a field can't have both a unit and a separator");
        }
        if self.required {
            if self.names.len() != 1 || self.with.is_some() {
                return error("a required field names exactly one variable");
            }
            if default.is_some() || option_inner(ty).is_some() {
                return error("a required field has no default and isn't an `Option`");
            }
            if self.unit.is_some() || self.separator.is_some() {
                return error("a required field is read as its type, without a unit or separator");
            }
        }

        Ok(())
    }

    /// Read one variable as the field's value type, through its unit or separator.
    fn read(&self, name: &LitStr, value_ty: &Type) -> TokenStream {
        match (&self.unit, &self.separator) {
            (Some(unit), _) => {
                let unit = unit.parser();
                quote!(env.get::<#unit>(#name).map(|duration| duration.0))
            }
            (None, Some(separator)) => quote!(
                env.get::<::std::string::String>(#name).map(|list| ::laravel::config::__split(&list, #separator))
            ),
            (None, None) => quote_spanned!(value_ty.span()=> env.get::<#value_ty>(#name)),
        }
    }

    /// How the table describes where the field is read from.
    fn describe(&self) -> String {
        let mut text = match &self.with {
            Some(with) => format!("read by `{}`", compact(&quote!(#with))),
            None => self
                .names
                .iter()
                .map(|name| format!("`{}`", name.value()))
                .collect::<Vec<_>>()
                .join(", then "),
        };
        match &self.unit {
            Some(Unit::Seconds) => text.push_str(", in seconds"),
            Some(Unit::Minutes) => text.push_str(", in minutes"),
            None => {}
        }
        if let Some(separator) = &self.separator {
            match separator.value().as_str() {
                "," => text.push_str(", comma-separated"),
                other => text.push_str(&format!(", separated by `{other}`")),
            }
        }
        if self.required {
            text.push_str(", required");
        }

        text
    }
}

/// Tokens as they'd be written, without the spaces `to_string` puts between them.
fn compact(tokens: &TokenStream) -> String {
    let mut text = tokens.to_string();
    for (spaced, written) in [
        (" :: ", "::"),
        (" : ", ": "),
        (" (", "("),
        ("( ", "("),
        (" )", ")"),
        (" ,", ","),
        (" . ", "."),
        ("! ", "!"),
        ("& ", "&"),
    ] {
        text = text.replace(spaced, written);
    }

    text
}

/// `T` when the field is written as `Option<T>`.
fn option_inner(ty: &Type) -> Option<&Type> {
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

/// Whether the field is written as a `Vec`.
fn is_vec(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "Vec"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(input: &str) -> String {
        expand(syn::parse_str(input).unwrap()).unwrap_err().to_string()
    }

    #[test]
    fn invalid_sections_have_actionable_errors() {
        for (input, message) in [
            ("struct Config<T> { value: T }", "without generic parameters"),
            ("enum Config { A }", "only be derived for a struct"),
            ("struct Config(String);", "named fields"),
            ("struct Config { #[env] key: String }", "expected attribute arguments"),
            ("struct Config { #[env(required)] key: String }", "names a variable"),
            (
                "struct Config { #[env(\"KEY\", requird)] key: String }",
                "`env` accepts variable names",
            ),
            (
                "struct Config { #[env(\"KEY\", required, default = \"\")] key: String }",
                "has no default",
            ),
            (
                "struct Config { #[env(\"KEY\", required)] key: Option<String> }",
                "isn't an `Option`",
            ),
            (
                "struct Config { #[env(\"A\", \"B\", required)] key: String }",
                "exactly one variable",
            ),
            (
                "struct Config { #[env(\"A\", with = read)] key: String }",
                "can't be combined",
            ),
            (
                "struct Config { #[env(\"A\", seconds, minutes)] wait: Duration }",
                "one unit",
            ),
            (
                "struct Config { #[env(\"A\", default = 1)] #[section(default = 2)] key: u8 }",
                "given twice",
            ),
            (
                "struct Config { #[section(skip)] key: u8 }",
                "only accepts `#[section(default = ..)]`",
            ),
        ] {
            let error = error(input);
            assert!(error.contains(message), "{input}: {error}");
        }
    }

    #[test]
    fn the_table_describes_each_field() {
        let input = r#"
            struct Server {
                #[env("SERVER_HOST", default = "127.0.0.1")]
                host: String,
                #[env("SERVER_SHUTDOWN_TIMEOUT", seconds, default = 20)]
                shutdown_timeout: Duration,
                #[env("RUST_LOG", "LOG_LEVEL")]
                level: Option<String>,
                #[env("APP_PREVIOUS_KEYS", separator = ",")]
                previous_keys: Vec<String>,
                #[env("STRIPE_KEY", required)]
                stripe_key: String,
                #[env(with = cookie_from_app_name)]
                cookie: String,
                #[section(default = PathBuf::from("storage"))]
                files: PathBuf,
            }
        "#;
        let expanded = expand(syn::parse_str(input).unwrap()).unwrap().to_string();

        for row in [
            "| `host` | `SERVER_HOST` | `127.0.0.1` |",
            "| `shutdown_timeout` | `SERVER_SHUTDOWN_TIMEOUT`, in seconds | `20` seconds |",
            "| `level` | `RUST_LOG`, then `LOG_LEVEL` | none |",
            "| `previous_keys` | `APP_PREVIOUS_KEYS`, comma-separated | none |",
            "| `stripe_key` | `STRIPE_KEY`, required | the type's default |",
            "| `cookie` | read by `cookie_from_app_name` | the type's default |",
            "| `files` |  | `PathBuf::from(\\\"storage\\\")` |",
        ] {
            assert!(expanded.contains(row), "{row}\n{expanded}");
        }
    }
}

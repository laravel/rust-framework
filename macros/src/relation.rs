use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Field, Ident, LitStr, Meta, Token, Type, parse_quote};

use crate::model::{Column, snake_case};
use crate::syntax;

/// Which of serde's traits a model derives, with the `rename_all` rule of each.
#[derive(Clone, Copy)]
pub(crate) struct Serde {
    pub(crate) serialize: Option<Rename>,
    pub(crate) deserialize: Option<Rename>,
}

/// A serde `rename_all` rule, as it renames a snake_case field.
#[derive(Clone, Copy)]
pub(crate) enum Rename {
    None,
    Upper,
    Pascal,
    Camel,
    Kebab,
    ScreamingKebab,
}

impl Rename {
    /// The rule that serde names `rule`, such as `camelCase`.
    pub(crate) fn parse(rule: &LitStr) -> syn::Result<Self> {
        Ok(match rule.value().as_str() {
            "lowercase" | "snake_case" => Self::None,
            "UPPERCASE" | "SCREAMING_SNAKE_CASE" => Self::Upper,
            "PascalCase" => Self::Pascal,
            "camelCase" => Self::Camel,
            "kebab-case" => Self::Kebab,
            "SCREAMING-KEBAB-CASE" => Self::ScreamingKebab,
            _ => return Err(syn::Error::new_spanned(rule, "unknown serde `rename_all` rule")),
        })
    }

    /// `field` renamed as serde renames a field.
    fn apply(self, field: &str) -> String {
        match self {
            Self::None => field.to_owned(),
            Self::Upper => field.to_ascii_uppercase(),
            Self::Pascal | Self::Camel => {
                let mut renamed = String::with_capacity(field.len());
                let mut capitalize = matches!(self, Self::Pascal);
                for character in field.chars() {
                    if character == '_' {
                        capitalize = true;
                    } else if capitalize {
                        renamed.push(character.to_ascii_uppercase());
                        capitalize = false;
                    } else {
                        renamed.push(character);
                    }
                }
                renamed
            }
            Self::Kebab => field.replace('_', "-"),
            Self::ScreamingKebab => field.to_ascii_uppercase().replace('_', "-"),
        }
    }
}

/// What a relation attribute declares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    BelongsTo,
    HasOne,
    HasMany,
    BelongsToMany,
}

impl Kind {
    const ALL: [Self; 4] = [Self::BelongsTo, Self::HasOne, Self::HasMany, Self::BelongsToMany];

    fn of(field: &Field) -> Option<(Self, &syn::Attribute)> {
        field
            .attrs
            .iter()
            .find_map(|attr| Self::of_attr(attr).map(|kind| (kind, attr)))
    }

    fn of_attr(attr: &syn::Attribute) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| attr.path().is_ident(kind.attribute()))
    }

    const fn attribute(self) -> &'static str {
        match self {
            Self::BelongsTo => "belongs_to",
            Self::HasOne => "has_one",
            Self::HasMany => "has_many",
            Self::BelongsToMany => "belongs_to_many",
        }
    }

    const fn field_type(self) -> &'static str {
        match self {
            Self::BelongsTo => "BelongsTo",
            Self::HasOne => "HasOne",
            Self::HasMany => "HasMany",
            Self::BelongsToMany => "BelongsToMany",
        }
    }

    const fn options(self) -> &'static [&'static str] {
        match self {
            Self::BelongsTo => &["foreign_key", "owner_key"],
            Self::HasOne | Self::HasMany => &["foreign_key", "local_key"],
            Self::BelongsToMany => &["table", "parent_column", "related_column"],
        }
    }
}

/// A relation field, such as `#[has_many] pub posts: HasMany<Post>`.
pub(crate) struct Relation {
    ident: Ident,
    vis: TokenStream,
    ty: TokenStream,
    kind: Kind,
    /// The related model, without the `Option` of a relation that can be empty.
    related: TokenStream,
    /// The related model's name, such as `BlogPost`.
    related_name: String,
    optional: bool,
    options: Vec<(String, LitStr)>,
    serde: Serde,
}

/// A marker trait's impl for a relation, such as `impl __BelongsTo<User> for Post {}`.
pub(crate) struct Marker {
    marker: &'static str,
    /// The related model's path, as its segments.
    path: Vec<String>,
    pub(crate) tokens: TokenStream,
}

impl Marker {
    /// Whether `other` implements the same trait for the same model, which may be written as a
    /// longer path, such as `User` and `crate::models::User`. Two impls of one would conflict.
    pub(crate) fn repeats(&self, other: &Self) -> bool {
        self.marker == other.marker && (self.path.ends_with(&other.path) || other.path.ends_with(&self.path))
    }
}

impl Relation {
    /// The relation that `field` declares, if it has a relation attribute, which this removes. When
    /// the model derives serde's traits, it marks the field to flatten into the model's map
    /// through the functions that [`Self::serde`] generates.
    pub(crate) fn of(field: &mut Field, model: &Ident, serde: Serde) -> syn::Result<Option<Self>> {
        let Some((kind, attr)) = Kind::of(field) else {
            return Ok(None);
        };
        let options = options(kind, attr)?;
        if field.attrs.iter().filter(|attr| Kind::of_attr(attr).is_some()).count() > 1 {
            return Err(syn::Error::new_spanned(
                &field.ty,
                "a relation field takes one relation attribute",
            ));
        }
        field.attrs.retain(|attr| Kind::of_attr(attr).is_none());

        let ident = field.ident.clone().expect("named fields have names");
        let (related, related_name, optional) = related(&field.ty, kind)?;
        let field_name = ident.unraw().to_string();
        reject_rename(field, &field_name)?;
        if serde.serialize.is_some() || serde.deserialize.is_some() {
            let serialize = serde.serialize.map(|_| {
                let path = format!("{model}::__serialize_{field_name}");
                quote!(serialize_with = #path,)
            });
            let deserialize = serde.deserialize.map(|_| {
                let path = format!("{model}::__deserialize_{field_name}");
                quote!(deserialize_with = #path,)
            });
            field
                .attrs
                .push(parse_quote!(#[serde(flatten, #serialize #deserialize)]));
        }

        Ok(Some(Self {
            ident,
            vis: field.vis.to_token_stream(),
            ty: field.ty.to_token_stream(),
            kind,
            related,
            related_name,
            optional,
            options,
            serde,
        }))
    }

    /// The functions that serialize the field as the entries `posts` and `posts_count` of the
    /// model's map, and read them back, for the serde traits the model derives.
    pub(crate) fn serde(&self, model: &Ident) -> TokenStream {
        let Self { ident, ty, serde, .. } = self;
        let field = ident.unraw().to_string();
        let keys = |rename: Rename| {
            [
                LitStr::new(&rename.apply(&field), ident.span()),
                LitStr::new(&rename.apply(&format!("{field}_count")), ident.span()),
            ]
        };
        let serialize = serde.serialize.map(|rename| {
            let keys = keys(rename);
            let function = format_ident!("__serialize_{field}");
            quote! {
                #[doc(hidden)]
                fn #function<S: ::laravel::model::__serde::Serializer>(
                    __laravel_field: &#ty,
                    __laravel_serializer: S,
                ) -> ::core::result::Result<S::Ok, S::Error> {
                    __laravel_field.__serialize(&[#(#keys),*], __laravel_serializer)
                }
            }
        });
        let deserialize = serde.deserialize.map(|rename| {
            let keys = keys(rename);
            let function = format_ident!("__deserialize_{field}");
            let name = self.name(model);
            quote! {
                #[doc(hidden)]
                fn #function<'de, D: ::laravel::model::__serde::Deserializer<'de>>(
                    __laravel_deserializer: D,
                ) -> ::core::result::Result<#ty, D::Error> {
                    <#ty>::__deserialize(__laravel_deserializer, #name, &[#(#keys),*])
                }
            }
        });

        quote!(#serialize #deserialize)
    }

    /// The field's value in a model read from a row: not loaded.
    pub(crate) fn unloaded(&self, model: &Ident) -> TokenStream {
        let Self { ident, ty, .. } = self;
        let name = self.name(model);
        quote_spanned!(ty.span()=> #ident: <#ty>::__named(#name))
    }

    /// The static that holds the relation's definition, the relation method, and the arm of
    /// `Model::__relation` that finds the definition by the method.
    pub(crate) fn expand(
        &self,
        model: &Ident,
        columns: &[Column],
        key: &Column,
    ) -> syn::Result<(TokenStream, TokenStream, TokenStream)> {
        let Self {
            ident,
            vis,
            ty,
            related,
            ..
        } = self;
        let definition = self.definition(model, columns, key)?;
        let field = ident.unraw().to_string();
        let static_name = self.static_name(model);
        let lint = static_name.to_string().chars().any(char::is_lowercase).then(|| {
            quote!(#[expect(
                non_upper_case_globals,
                reason = "named as the model and field are written, which snake-casing could make alike"
            )])
        });
        let relation = quote!(::laravel::model::AnyRelation<#model, #related>);

        let definition = quote! {
            #[doc(hidden)]
            #lint
            static #static_name: &'static dyn #relation = &#definition;
        };
        let method = if self.kind == Kind::BelongsToMany {
            let doc =
                format!("The `{field}` relation: a query of the related models, and the writes to its join table.");
            quote! {
                #[doc = #doc]
                #vis fn #ident(&self) -> ::laravel::model::ManyToMany<Self, #related> {
                    ::laravel::model::ManyToMany::__new(#static_name, self)
                }
            }
        } else {
            let doc = format!("The `{field}` relation: a query of this model's related rows.");
            quote! {
                #[doc = #doc]
                #vis fn #ident(&self) -> ::laravel::db::Builder<#related> {
                    <dyn #relation>::query(#static_name, self)
                }
            }
        };
        let lookup = quote_spanned! {ty.span()=>
            if __laravel_method == ::laravel::model::__method_id(&Self::#ident) {
                return ::core::option::Option::Some(&#static_name);
            }
        };

        Ok((definition, method, lookup))
    }

    /// The relation's setters on the model's create builder and, for a `#[belongs_to]` relation,
    /// its update builder. A `#[belongs_to]` setter takes the related model. The others take creates
    /// of related models, which the create makes after the row.
    pub(crate) fn setters(&self, model: &Ident, columns: &[Column]) -> syn::Result<(TokenStream, Option<TokenStream>)> {
        let Self {
            ident, vis, related, ..
        } = self;
        let field = ident.unraw().to_string();
        let create = quote!(<#related as ::laravel::model::Model>::Create);
        Ok(match self.kind {
            Kind::BelongsTo => {
                let foreign = &self.foreign_key(columns)?.ident;
                let owner = self.owner()?;
                let doc = format!(
                    "Set `{}` to the key of the `{field}` model, or of the one that a create of it makes first.",
                    foreign.unraw()
                );
                let name = self.name(model);
                let setter = quote! {
                    #[doc = #doc]
                    #vis fn #ident(self, #ident: impl ::laravel::model::IntoParent<#related>) -> Self {
                        Self(self.0.belongs_to(
                            #model::#foreign,
                            #owner,
                            #ident,
                            |__laravel_model| &mut __laravel_model.#ident,
                            #name,
                        ))
                    }
                };
                let doc = format!(
                    "Set `{}` to the key of the `{field}` model, and hold the model in `{field}`.",
                    foreign.unraw()
                );
                let update = quote! {
                    #[doc = #doc]
                    #vis fn #ident(self, #ident: impl ::core::borrow::Borrow<#related>) -> Self {
                        Self(self.0.belongs_to(
                            #model::#foreign,
                            #owner,
                            ::core::borrow::Borrow::borrow(&#ident),
                            |__laravel_model| &mut __laravel_model.#ident,
                            #name,
                        ))
                    }
                };
                (setter, Some(update))
            }
            Kind::HasOne => {
                let doc = format!("Create the `{field}` model after the row.");
                let setter = quote! {
                    #[doc = #doc]
                    #vis fn #ident(self, #ident: #create) -> Self {
                        Self(self.0.children(#model::#ident, [#ident]))
                    }
                };
                (setter, None)
            }
            Kind::HasMany | Kind::BelongsToMany => {
                let doc = format!("Create the `{field}` models after the row.");
                let setter = quote! {
                    #[doc = #doc]
                    #vis fn #ident(self, #ident: impl ::core::iter::IntoIterator<Item = #create>) -> Self {
                        Self(self.0.children(#model::#ident, #ident))
                    }
                };
                (setter, None)
            }
        })
    }

    /// For a `#[belongs_to]` relation, the lookup that `Model::__inverse` runs to find it from its
    /// related model and foreign key.
    pub(crate) fn inverse_lookup(&self, model: &Ident, columns: &[Column]) -> syn::Result<Option<TokenStream>> {
        if self.kind != Kind::BelongsTo {
            return Ok(None);
        }
        let related = &self.related;
        let foreign = &self.foreign_key(columns)?.name;
        let static_name = self.static_name(model);
        Ok(Some(quote! {
            if __laravel_parent == ::core::any::TypeId::of::<#related>() && __laravel_column == #foreign {
                return ::core::option::Option::Some(&#static_name);
            }
        }))
    }

    /// The traits that mark the model as having a relation of this kind to the related model, such
    /// as `__BelongsTo<User>`, which factories' bounds check.
    pub(crate) fn markers(&self, model: &Ident) -> Vec<Marker> {
        let markers = match self.kind {
            Kind::BelongsTo => vec!["__BelongsTo"],
            Kind::HasOne => vec!["__Has"],
            Kind::HasMany => vec!["__Has", "__HasMany"],
            Kind::BelongsToMany => vec![],
        };
        let related = &self.related;
        // The path's segments without its leading `crate`, `self`, and `super`, so `User` and
        // `crate::models::User` compare alike...
        let path: Vec<String> = related
            .to_string()
            .split("::")
            .map(|segment| segment.trim().to_owned())
            .filter(|segment| !matches!(segment.as_str(), "" | "crate" | "self" | "super"))
            .map(|segment| if segment == "Self" { model.to_string() } else { segment })
            .collect();
        markers
            .into_iter()
            .map(|marker| {
                let trait_name = format_ident!("{marker}");
                Marker {
                    marker,
                    path: path.clone(),
                    tokens: quote!(impl ::laravel::model::#trait_name<#related> for #model {}),
                }
            })
            .collect()
    }

    fn static_name(&self, model: &Ident) -> Ident {
        format_ident!("__LARAVEL_{model}_{}", self.ident.unraw().to_string())
    }

    /// The column that a `#[belongs_to]` relation's setter sets.
    pub(crate) fn sets_column<'a>(&self, columns: &'a [Column]) -> Option<&'a Column> {
        match self.kind {
            Kind::BelongsTo => self.foreign_key(columns).ok(),
            Kind::HasOne | Kind::HasMany | Kind::BelongsToMany => None,
        }
    }

    pub(crate) fn ident(&self) -> &Ident {
        &self.ident
    }

    /// The relation's name in messages, such as `User::posts`.
    fn name(&self, model: &Ident) -> LitStr {
        LitStr::new(&format!("{model}::{}", self.ident.unraw()), self.ident.span())
    }

    fn option(&self, name: &str) -> Option<&LitStr> {
        self.options
            .iter()
            .find(|(option, _)| option == name)
            .map(|(_, value)| value)
    }

    /// A `Definition` constructor call for this relation.
    fn definition(&self, model: &Ident, columns: &[Column], key: &Column) -> syn::Result<TokenStream> {
        let Self { ident, ty, related, .. } = self;
        let name = self.name(model);
        let parent = snake_case(&model.to_string());
        let related_name = snake_case(&self.related_name);
        let definition = quote!(::laravel::model::Definition::<#model, #related, _, #ty>);
        let field = quote!(|__laravel_model| &mut __laravel_model.#ident);
        let key_of = |column: &Column| {
            let ident = &column.ident;
            quote!(|__laravel_model| ::laravel::model::ForeignKey::key(&__laravel_model.#ident))
        };

        Ok(match self.kind {
            Kind::BelongsTo => {
                let foreign = self.foreign_key(columns)?;
                let foreign_name = &foreign.name;
                let parent_key = key_of(foreign);
                let owner = self.owner()?;
                let foreign = &foreign.ident;
                quote! {
                    #definition::belongs_to(
                        #name,
                        #foreign_name,
                        #parent_key,
                        #owner,
                        #field,
                        |__laravel_create, __laravel_parent| {
                            __laravel_create.belongs_to(
                                #model::#foreign,
                                #owner,
                                __laravel_parent,
                                |__laravel_model| &mut __laravel_model.#ident,
                                #name,
                            )
                        },
                    )
                }
            }
            Kind::HasOne | Kind::HasMany => {
                let local = match self.option("local_key") {
                    Some(local) => columns
                        .iter()
                        .find(|column| column.ident.unraw() == local.value())
                        .ok_or_else(|| {
                            syn::Error::new_spanned(local, format!("no field is named `{}`", local.value()))
                        })?,
                    None => key,
                };
                let foreign = match self.option("foreign_key") {
                    Some(foreign) => syntax::field_ident(foreign)?,
                    None => Ident::new(&format!("{parent}_id"), ident.span()),
                };
                let local_name = &local.name;
                let local_ty = &local.ty;
                let parent_key = key_of(local);
                quote! {
                    ::laravel::model::Definition::<#model, #related, #local_ty, #ty>::has(
                        #name, #local_name, #parent_key, #related::#foreign, #field,
                    )
                }
            }
            Kind::BelongsToMany => {
                let option = |name: &str, default: String| {
                    let value = self.option(name).map_or(default, LitStr::value);
                    LitStr::new(&value, ident.span())
                };
                let mut names = [parent.clone(), related_name.clone()];
                names.sort();
                let table = option("table", names.join("_"));
                let parent_column = option("parent_column", format!("{parent}_id"));
                let related_column = option("related_column", format!("{related_name}_id"));
                if parent_column.value() == related_column.value() {
                    return Err(syn::Error::new_spanned(
                        ident,
                        format!(
                            "`{}` gives both of its join table's columns the name `{}`; name the related model's \
                             column, such as `#[belongs_to_many(related_column = \"friend_id\")]`",
                            ident.unraw(),
                            parent_column.value()
                        ),
                    ));
                }
                let key_ident = &key.ident;
                let model_trait = quote!(::laravel::model::Model);
                quote! {
                    ::laravel::model::Definition::<#model, #related, <#model as #model_trait>::Key, #ty>::belongs_to_many(
                        #name,
                        ::laravel::model::JoinTable {
                            table: #table,
                            parent_column: #parent_column,
                            related_column: #related_column,
                        },
                        <#model as #model_trait>::META.key.name(),
                        |__laravel_model| ::core::option::Option::Some(&__laravel_model.#key_ident),
                        <#related as #model_trait>::META.key.name(),
                        #field,
                    )
                }
            }
        })
    }

    /// For the `#[belongs_to]` relation that scopes route bindings to its related model, the
    /// statement of `RouteModel::__find_in_route` that narrows `query` to the rows of the related
    /// model that an earlier route parameter names.
    pub(crate) fn route_scope(&self, columns: &[Column], relations: &[Self]) -> syn::Result<Option<TokenStream>> {
        if !self.scopes_bindings(relations) {
            return Ok(None);
        }
        let foreign = &self.foreign_key(columns)?.name;
        let owner = self.owner()?;

        Ok(Some(quote! {
            let __laravel_query = ::laravel::model::__owned_by(__laravel_query, #foreign, #owner, __laravel_parents).await?;
        }))
    }

    /// Whether this relation scopes route bindings to its related model. Of the model's
    /// `#[belongs_to]` relations to one model, only one does: the one named after that model, such
    /// as `user` for `User`, or else the first.
    fn scopes_bindings(&self, relations: &[Self]) -> bool {
        if self.kind != Kind::BelongsTo {
            return false;
        }
        let mut rivals = relations
            .iter()
            .filter(|other| other.kind == Kind::BelongsTo && other.related_name == self.related_name);
        let parameter = snake_case(&self.related_name);
        let scoping = rivals
            .clone()
            .find(|other| other.ident.unraw() == parameter)
            .or_else(|| rivals.next());

        scoping.is_some_and(|scoping| std::ptr::eq(scoping, self))
    }

    /// The related model's column that a `#[belongs_to]` relation's foreign key holds.
    fn owner(&self) -> syn::Result<TokenStream> {
        let related = &self.related;
        Ok(match self.option("owner_key") {
            Some(owner) => {
                let owner = syntax::field_ident(owner)?;
                quote!(#related::#owner)
            }
            None => quote!(<#related as ::laravel::model::Model>::META.key),
        })
    }

    /// The column that a `#[belongs_to]` relation's foreign key is in, checked against whether
    /// the relation can be empty.
    fn foreign_key<'a>(&self, columns: &'a [Column]) -> syn::Result<&'a Column> {
        let field = self.ident.unraw().to_string();
        let (name, span) = match self.option("foreign_key") {
            Some(foreign) => (foreign.value(), foreign.span()),
            None => (format!("{field}_id"), self.ident.span()),
        };
        let foreign = columns
            .iter()
            .find(|column| column.ident.unraw() == name)
            .ok_or_else(|| {
                syn::Error::new(
                    span,
                    format!(
                        "`#[belongs_to]` on `{field}` needs its foreign key field `{name}`; add the field, or name \
                         another with `#[belongs_to(foreign_key = \"..\")]`"
                    ),
                )
            })?;
        let related = &self.related_name;
        match (self.optional, foreign.optional) {
            (false, true) => Err(syn::Error::new_spanned(
                &self.ty,
                format!(
                    "`{name}` is an `Option`, so `{field}` can be empty; declare the field `BelongsTo<Option<{related}>>`"
                ),
            )),
            (true, false) => Err(syn::Error::new_spanned(
                &self.ty,
                format!(
                    "`{name}` isn't an `Option`, so `{field}` always has a row; declare the field `BelongsTo<{related}>`"
                ),
            )),
            _ => Ok(foreign),
        }
    }
}

/// The options of a relation attribute, such as `#[has_many(foreign_key = "author_id")]`.
fn options(kind: Kind, attr: &syn::Attribute) -> syn::Result<Vec<(String, LitStr)>> {
    let mut options: Vec<(String, LitStr)> = Vec::new();
    if let Meta::Path(_) = attr.meta {
        return Ok(options);
    }
    attr.parse_nested_meta(|meta| {
        let option = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
        if !kind.options().contains(&option.as_str()) {
            let names: Vec<String> = kind.options().iter().map(|name| format!("`{name}`")).collect();
            return Err(meta.error(format!("`#[{}]` takes {}", kind.attribute(), names.join(", "))));
        }
        if options.iter().any(|(existing, _)| *existing == option) {
            return Err(meta.error(format!("`{option}` is given twice")));
        }
        options.push((option, meta.value()?.parse()?));
        Ok(())
    })?;

    Ok(options)
}

/// Fail for `#[serde(rename)]`, which serde ignores on the flattened field that holds a relation.
fn reject_rename(field: &Field, name: &str) -> syn::Result<()> {
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        let metas = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
        if metas.iter().any(|meta| meta.path().is_ident("rename")) {
            return Err(syn::Error::new_spanned(
                attr,
                format!(
                    "a relation serializes as the entries `{name}` and `{name}_count` of the model's map, so \
                     `#[serde(rename)]` can't rename it: rename the field, or the model's keys with \
                     `#[serde(rename_all = \"..\")]`"
                ),
            ));
        }
    }
    Ok(())
}

/// The related model of a relation field's type, its name, and whether the relation can be empty.
fn related(ty: &Type, kind: Kind) -> syn::Result<(TokenStream, String, bool)> {
    let wrong = || {
        let expected = match kind {
            Kind::BelongsTo | Kind::HasOne => format!("`{0}<Model>` or `{0}<Option<Model>>`", kind.field_type()),
            Kind::HasMany | Kind::BelongsToMany => format!("`{}<Model>`", kind.field_type()),
        };
        syn::Error::new_spanned(ty, format!("a `#[{}]` field's type is {expected}", kind.attribute()))
    };
    let inner = syntax::type_argument(ty, kind.field_type()).ok_or_else(wrong)?;
    let (related, optional) = match syntax::option_inner(inner) {
        Some(_) if matches!(kind, Kind::HasMany | Kind::BelongsToMany) => return Err(wrong()),
        Some(related) => (related, true),
        None => (inner, false),
    };
    let Type::Path(path) = related else { return Err(wrong()) };
    let name = path
        .path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default();

    Ok((related.to_token_stream(), name, optional))
}

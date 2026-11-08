use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Field, Fields, Ident, ItemStruct, LitStr, Meta, Path, Token};

use crate::relation::{Marker, Relation, Rename, Serde};
use crate::syntax;

/// `#[model(table = "..", connection = "..", route_key = "..", hooks)]`.
#[derive(Default)]
pub(crate) struct Options {
    table: Option<LitStr>,
    connection: Option<LitStr>,
    route_key: Option<LitStr>,
    /// The application implements `Hooks` for the model.
    hooks: bool,
}

impl Parse for Options {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut options = Self::default();
        for option in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            let option = match option {
                Meta::NameValue(option) => option,
                Meta::Path(path) if path.is_ident("hooks") => {
                    if options.hooks {
                        return Err(syn::Error::new_spanned(path, "`hooks` is given twice"));
                    }
                    options.hooks = true;
                    continue;
                }
                option => {
                    return Err(syn::Error::new_spanned(
                        option,
                        "expected an option such as `table = \"people\"`: `table`, `connection`, `route_key` or `hooks`",
                    ));
                }
            };
            let key = option.path.get_ident().map(ToString::to_string).unwrap_or_default();
            let slot = match key.as_str() {
                "table" => &mut options.table,
                "connection" => &mut options.connection,
                "route_key" => &mut options.route_key,
                _ => {
                    return Err(syn::Error::new_spanned(
                        &option.path,
                        "`#[model]` takes `table`, `connection`, `route_key` and `hooks`",
                    ));
                }
            };
            if slot.is_some() {
                return Err(syn::Error::new_spanned(&option.path, format!("`{key}` is given twice")));
            }
            *slot = Some(syntax::string(&option.value, &key)?);
        }

        Ok(options)
    }
}

/// The methods `#[model]` adds to the struct, the methods of its builders besides the setters, and
/// the `factory` that `#[factory]` adds.
/// A field can't share their names.
const GENERATED: &[&str] = &[
    "query",
    "all",
    "find",
    "find_or_fail",
    "find_many",
    "first_where",
    "create",
    "destroy",
    "first_or_create",
    "update_or_create",
    "upsert",
    "update",
    "increment",
    "decrement",
    "delete",
    "fresh",
    "refresh",
    "load",
    "load_missing",
    "without_relations",
    "delete_quietly",
    "fill",
    "quietly",
    "factory",
];

/// A field that's a column of the model's table.
pub(crate) struct Column {
    pub(crate) ident: Ident,
    pub(crate) ty: TokenStream,
    pub(crate) name: LitStr,
    /// Whether the field's type is an `Option`.
    pub(crate) optional: bool,
    is_key: bool,
    /// Whether the field is marked `#[default]`, so the database has a value for it.
    default: bool,
}

pub(crate) fn expand(options: Options, mut item: ItemStruct) -> syn::Result<TokenStream> {
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "`#[model]` requires a struct without generic parameters",
        ));
    }
    let Fields::Named(fields) = &mut item.fields else {
        return Err(syn::Error::new_spanned(
            &item.ident,
            "`#[model]` requires a struct with named fields",
        ));
    };
    let serde = derives_serde(&item.attrs)?;
    let mut columns = Vec::new();
    let mut relations = Vec::new();
    for field in &mut fields.named {
        check_name(field)?;
        match Relation::of(field, &item.ident, serde)? {
            Some(relation) => relations.push(relation),
            None => columns.push(Column::of(field)?),
        }
    }
    let key = key(&columns, &item.ident)?;

    let name = &item.ident;
    let vis = &item.vis;
    let name_text = name.to_string();
    let snake = snake_case(&name_text);
    let table = options
        .table
        .unwrap_or_else(|| LitStr::new(&plural(&snake), name.span()));
    let connection = match &options.connection {
        Some(connection) => quote!(::core::option::Option::Some(#connection)),
        None => quote!(::core::option::Option::None),
    };
    let route_key = match &options.route_key {
        Some(route_key) => columns
            .iter()
            .find(|column| column.ident.unraw() == route_key.value())
            .ok_or_else(|| syn::Error::new_spanned(route_key, format!("no field is named `{}`", route_key.value())))?,
        None => key,
    };
    let parameter = LitStr::new(&snake, name.span());
    let hooks = (!options.hooks).then(|| quote!(impl ::laravel::model::Hooks for #name {}));

    let key_ident = &key.ident;
    let key_ty = &key.ty;
    let route_key_ident = &route_key.ident;
    let route_key_name = &route_key.name;
    let route_key_ty = &route_key.ty;
    let fields_meta = columns.iter().map(|column| {
        let Column { ident, ty, name, .. } = column;
        let required = column.required(key);
        let relations = setters(column, &columns, &relations);
        let field = ident.unraw().to_string();
        quote_spanned!(ty.span()=> ::laravel::model::Field::<Self> {
            name: #name,
            field: #field,
            value: |__laravel_model| ::laravel::model::__value::<#ty>(&__laravel_model.#ident),
            required: #required,
            relations: &[#(#relations),*],
        })
    });
    let created_at = stamp(&columns, "created_at");
    let updated_at = stamp(&columns, "updated_at");
    let decoded = columns
        .iter()
        .map(|Column { ident, ty, name, .. }| quote_spanned!(ty.span()=> #ident: __laravel_row.try_get::<#ty>(#name)?))
        .chain(relations.iter().map(|relation| relation.unloaded(name)));
    let mut definitions = Vec::new();
    let mut methods = Vec::new();
    let mut lookups = Vec::new();
    let mut inverse_lookups = Vec::new();
    let mut markers: Vec<Marker> = Vec::new();
    let mut create_setters = Vec::new();
    let mut update_setters = Vec::new();
    for relation in &relations {
        let (definition, method, lookup) = relation.expand(name, &columns, key)?;
        definitions.push(definition);
        methods.push(method);
        methods.push(relation.serde(name));
        lookups.push(lookup);
        inverse_lookups.extend(relation.inverse_lookup(name, &columns)?);
        for marker in relation.markers(name) {
            if !markers.iter().any(|known| known.repeats(&marker)) {
                markers.push(marker);
            }
        }
        let (create, update) = relation.setters(name, &columns)?;
        create_setters.push(create);
        update_setters.extend(update);
    }
    for Column {
        ident,
        ty,
        name: column,
        ..
    } in &columns
    {
        let doc = format!("Set `{}`.", column.value());
        create_setters.push(quote_spanned! {ty.span()=>
            #[doc = #doc]
            #vis fn #ident(self, value: impl ::laravel::model::FillValue<#ty>) -> Self {
                Self(self.0.set(#name::#ident, value))
            }
        });
        update_setters.push(quote_spanned! {ty.span()=>
            #[doc = #doc]
            #vis fn #ident(self, value: impl ::laravel::model::UpdateValue<#ty>) -> Self {
                Self(::laravel::model::UpdateValue::__update(value, #name::#ident, self.0))
            }
        });
    }
    let required = required(&columns, &relations, key, options.hooks);
    let builders = builders(name, vis, &create_setters, &update_setters);
    let create_builder = format_ident!("{name}Create");
    let update_builder = format_ident!("{name}Update");
    let lookup = (!relations.is_empty()).then(|| {
        quote! {
            fn __relation(
                __laravel_method: ::core::any::TypeId,
            ) -> ::core::option::Option<&'static dyn ::core::any::Any> {
                #(#lookups)*
                ::core::option::Option::None
            }
        }
    });
    let inverse = (!inverse_lookups.is_empty()).then(|| {
        quote! {
            fn __inverse(
                __laravel_parent: ::core::any::TypeId,
                __laravel_column: &str,
            ) -> ::core::option::Option<&'static dyn ::core::any::Any> {
                #(#inverse_lookups)*
                ::core::option::Option::None
            }
        }
    });
    let markers = markers.into_iter().map(|marker| marker.tokens);

    let relation_idents: Vec<&Ident> = relations.iter().map(Relation::ident).collect();
    let column_idents: Vec<&Ident> = columns.iter().map(|column| &column.ident).collect();
    let unloaded: Vec<TokenStream> = relations.iter().map(|relation| relation.unloaded(name)).collect();
    let loaded_flags: Vec<Ident> = relation_idents
        .iter()
        .map(|ident| format_ident!("__loaded_{}", ident.unraw()))
        .collect();
    let result = quote!(::laravel::Result);
    let future = quote!(impl ::core::future::Future);
    let send = quote!(::core::marker::Send);

    let mut scopes = Vec::new();
    for relation in &relations {
        scopes.extend(relation.route_scope(&columns, &relations)?);
    }
    let find_in_route = (!scopes.is_empty()).then(|| {
        quote! {
            fn __find_in_route(
                __laravel_key: #route_key_ty,
                __laravel_parents: &[(::std::string::String, ::std::string::String)],
            ) -> #future<Output = #result<::core::option::Option<Self>>> + #send {
                async move {
                    let __laravel_query = ::laravel::model::__route_key_query::<Self>(__laravel_key);
                    #(#scopes)*
                    __laravel_query.first().await
                }
            }
        }
    });
    let constants = columns.iter().map(|Column { ident, ty, name, .. }| {
        let lint = ident.unraw().to_string().chars().any(char::is_lowercase).then(
            || quote!(#[expect(non_upper_case_globals, reason = "a column's constant is named after its field")]),
        );
        let doc = format!("The `{}` column.", name.value());
        quote_spanned! {ty.span()=>
            #[doc = #doc]
            #lint
            #vis const #ident: ::laravel::model::Column<Self, #ty> =
                ::laravel::model::Column::__new(
                    #name,
                    |__laravel_model| &__laravel_model.#ident,
                    |__laravel_model| &mut __laravel_model.#ident,
                );
        }
    });

    Ok(quote! {
        #item

        #(#definitions)*

        #builders

        impl ::laravel::model::Model for #name {
            type Key = #key_ty;
            type Create = #create_builder;

            const META: ::laravel::model::Meta<Self> = ::laravel::model::Meta {
                name: #name_text,
                table: #table,
                connection: #connection,
                key: Self::#key_ident,
                route_key: #route_key_name,
                columns: &[#(#fields_meta),*],
                created_at: #created_at,
                updated_at: #updated_at,
            };

            #lookup

            #inverse

            fn __without_relations(&self) -> Self {
                Self::without_relations(self)
            }
        }

        #hooks

        #(#markers)*

        impl ::laravel::model::IntoKeys<#name> for #name {
            fn __push_keys(self, __laravel_keys: &mut ::laravel::model::JoinRows<#name>) {
                __laravel_keys.push(::core::clone::Clone::clone(&self.#key_ident));
            }
        }

        impl ::laravel::model::IntoKeys<#name> for &#name {
            fn __push_keys(self, __laravel_keys: &mut ::laravel::model::JoinRows<#name>) {
                __laravel_keys.push(::core::clone::Clone::clone(&self.#key_ident));
            }
        }

        impl ::laravel::model::IntoKeys<#name> for #key_ty {
            fn __push_keys(self, __laravel_keys: &mut ::laravel::model::JoinRows<#name>) {
                __laravel_keys.push(self);
            }
        }

        impl ::laravel::model::IntoKeys<#name> for &#key_ty {
            fn __push_keys(self, __laravel_keys: &mut ::laravel::model::JoinRows<#name>) {
                __laravel_keys.push(::core::clone::Clone::clone(self));
            }
        }

        impl ::laravel::db::FromRow for #name {
            fn from_row(__laravel_row: &::laravel::db::AnyRow) -> #result<Self> {
                ::core::result::Result::Ok(Self { #(#decoded),* })
            }
        }

        impl #name {
            #(#constants)*

            #[doc(hidden)]
            #vis const __REQUIRED: ::core::option::Option<&'static [(&'static str, &'static [&'static str])]> = #required;

            #(#methods)*

            /// Start a query on the model's table.
            #vis fn query() -> ::laravel::db::Builder<Self> {
                ::laravel::model::__query()
            }

            /// Every row of the table.
            #[track_caller]
            #vis fn all() -> #future<Output = #result<::std::vec::Vec<Self>>> + #send {
                Self::query().get()
            }

            /// The row whose key is `key`, or `None`. The key may be owned or borrowed.
            #[track_caller]
            #vis fn find(
                key: impl ::core::borrow::Borrow<#key_ty> + ::laravel::db::IntoExpr,
            ) -> #future<Output = #result<::core::option::Option<Self>>> + #send {
                Self::query().find(key)
            }

            /// The row whose key is `key`, or a `ModelNotFound` error, a 404. The key may be owned
            /// or borrowed.
            #[track_caller]
            #vis fn find_or_fail(
                key: impl ::core::borrow::Borrow<#key_ty> + ::laravel::db::IntoExpr,
            ) -> #future<Output = #result<Self>> + #send {
                Self::query().find_or_fail(key)
            }

            /// The rows whose keys are in `keys`. The keys may be owned or borrowed.
            #[track_caller]
            #vis fn find_many(
                keys: impl ::core::iter::IntoIterator<Item: ::core::borrow::Borrow<#key_ty> + ::laravel::db::IntoExpr>,
            ) -> #future<Output = #result<::std::vec::Vec<Self>>> + #send {
                Self::query().find_many(keys)
            }

            /// The first row that meets `condition`, or `None`.
            #[track_caller]
            #vis fn first_where(
                condition: impl ::laravel::db::IntoCondition,
            ) -> #future<Output = #result<::core::option::Option<Self>>> + #send {
                Self::query().filter(condition).first()
            }

            /// Start a create of a row. Set its columns, then await it to insert the row and
            /// return the model as the database stored it.
            #[track_caller]
            #vis fn create() -> #create_builder {
                #create_builder(::laravel::model::CreateBuilder::new())
            }

            /// Find the models whose keys are in `keys`, then delete each one as `delete` does, with
            /// its `deleting` hook and `Deleted` event. Returns how many rows were deleted. The
            /// keys may be owned or borrowed.
            #[track_caller]
            #vis fn destroy(
                keys: impl ::core::iter::IntoIterator<Item: ::core::borrow::Borrow<#key_ty> + ::laravel::db::IntoExpr>,
            ) -> #future<Output = #result<u64>> + #send {
                ::laravel::model::__destroy::<Self>(keys)
            }

            /// The first row that meets `condition`, or a new row when none does. The new row takes
            /// the `column = value` comparisons that `condition` joins with `&`, and `values`
            /// replaces them. `eq(None)` and `is_null()` give the column NULL. When the insert
            /// violates a unique index, because another request inserted the row after the lookup,
            /// it returns that row. Without a unique index, both requests insert a row. Inside a
            /// transaction, the insert runs in a savepoint, so the violation doesn't end the
            /// transaction.
            #[track_caller]
            #vis fn first_or_create(
                condition: impl ::laravel::db::IntoCondition,
                values: impl ::laravel::model::IntoCreate<Self>,
            ) -> #future<Output = #result<Self>> + #send {
                ::laravel::model::__first_or_create(condition, values)
            }

            /// The first row that meets `condition`, updated with the columns of `values`, or a new
            /// row when none does. The new row takes the `column = value` comparisons that
            /// `condition` joins with `&`, and `values` replaces them. When the insert violates a
            /// unique index, it updates the first row that meets `condition` instead, unless the
            /// create also creates related models, when it returns the database error.
            #[track_caller]
            #vis fn update_or_create(
                condition: impl ::laravel::db::IntoCondition,
                values: impl ::laravel::model::IntoCreate<Self>,
            ) -> #future<Output = #result<Self>> + #send {
                ::laravel::model::__update_or_create(condition, values)
            }

            /// Insert `rows`, and update the `updates` columns of rows that conflict on the
            /// `unique_by` columns instead. Returns the number of affected rows, and MySQL counts an
            /// updated row twice. It runs no hooks and dispatches no events. A row that creates a
            /// related model fails before any query runs.
            #[track_caller]
            #vis fn upsert<V: ::laravel::model::IntoCreate<Self>>(
                rows: impl ::core::iter::IntoIterator<Item = V>,
                unique_by: impl ::laravel::model::Columns<Self>,
                updates: impl ::laravel::model::Columns<Self>,
            ) -> #future<Output = #result<u64>> + #send {
                ::laravel::model::__upsert(rows, unique_by, updates)
            }

            /// Start an update of the model. Set its columns, then await it to write the columns
            /// that changed. When the write fails, the model keeps the changes, and `refresh`
            /// reloads its row.
            #[track_caller]
            #vis fn update(&mut self) -> #update_builder<'_> {
                #update_builder(::laravel::model::UpdateBuilder::new(self))
            }

            /// Start an update that adds `amount` to `column`, as `column = column + amount` in the
            /// database, and in this model.
            #[track_caller]
            #vis fn increment<T>(&mut self, column: ::laravel::model::Column<Self, T>, amount: T) -> #update_builder<'_>
            where
                T: ::core::ops::Add<Output = T> + ::laravel::db::IntoExpr + ::core::clone::Clone + #send
                    + ::core::marker::Sync + 'static,
            {
                self.update().increment(column, amount)
            }

            /// Start an update that subtracts `amount` from `column`, as `column = column - amount`
            /// in the database, and in this model.
            #[track_caller]
            #vis fn decrement<T>(&mut self, column: ::laravel::model::Column<Self, T>, amount: T) -> #update_builder<'_>
            where
                T: ::core::ops::Sub<Output = T> + ::laravel::db::IntoExpr + ::core::clone::Clone + #send
                    + ::core::marker::Sync + 'static,
            {
                self.update().decrement(column, amount)
            }

            /// Delete the model's row.
            #[track_caller]
            #vis fn delete(self) -> #future<Output = #result<()>> + #send {
                ::laravel::model::__delete(self)
            }

            /// Delete the model's row without dispatching `Deleted`.
            #[track_caller]
            #vis fn delete_quietly(self) -> #future<Output = #result<()>> + #send {
                ::laravel::model::without_events(::laravel::model::__delete(self))
            }

            /// The model's row as the database has it now, or `None` when it's gone.
            #[track_caller]
            #vis fn fresh(&self) -> #future<Output = #result<::core::option::Option<Self>>> + #send + use<> {
                ::laravel::model::__fresh(self)
            }

            /// Reload the model from its row, and reload the relations that were loaded, or fail
            /// with `ModelNotFound` when the row is gone and leave the model as it was.
            #[track_caller]
            #vis fn refresh(&mut self) -> #future<Output = #result<()>> + #send + '_ {
                let __laravel_fresh = ::laravel::model::__refresh(self);
                #(let #loaded_flags = self.#relation_idents.is_loaded();)*
                async move {
                    let mut __laravel_fresh = __laravel_fresh.await?;
                    #(
                        if #loaded_flags {
                            __laravel_fresh.load(Self::#relation_idents).await?;
                        }
                    )*
                    *self = __laravel_fresh;
                    ::core::result::Result::Ok(())
                }
            }

            /// A copy of the model with its columns, and no relationships loaded or counted.
            #[must_use]
            #vis fn without_relations(&self) -> Self {
                Self {
                    #(#column_idents: ::core::clone::Clone::clone(&self.#column_idents),)*
                    #(#unloaded,)*
                }
            }

            /// Load `relations` into this model: one relation, or a tuple of them.
            #[track_caller]
            #vis fn load(
                &mut self,
                relations: impl ::laravel::model::IntoEager<Self>,
            ) -> ::core::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = #result<()>> + #send + '_>> {
                ::laravel::model::__load(::core::slice::from_mut(self), relations)
            }

            /// Load `relations` into this model when it doesn't hold them yet, as
            /// `ModelList::load_missing` does.
            #[track_caller]
            #vis fn load_missing(
                &mut self,
                relations: impl ::laravel::model::IntoEager<Self>,
            ) -> ::core::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = #result<()>> + #send + '_>> {
                ::laravel::model::ModelList::load_missing(::core::slice::from_mut(self), relations)
            }
        }

        impl ::laravel::url::RouteParam for #name {
            fn to_route_param(&self) -> ::std::string::String {
                ::laravel::url::RouteParam::to_route_param(&self.#route_key_ident)
            }
        }

        impl ::laravel::routing::RouteModel for #name {
            const PARAMETER: &'static str = #parameter;
            type Key = #route_key_ty;

            fn find(__laravel_key: #route_key_ty) -> #future<Output = #result<::core::option::Option<Self>>> + #send {
                ::laravel::model::__find_by_route_key(__laravel_key)
            }

            #find_in_route
        }

        impl<S: #send + ::core::marker::Sync> ::laravel::axum::extract::FromRequestParts<S> for #name {
            type Rejection = ::laravel::Error;

            fn from_request_parts(
                __laravel_parts: &mut ::laravel::axum::http::request::Parts,
                _: &S,
            ) -> #future<Output = #result<Self>> + #send {
                ::laravel::model::__bind::<Self>(__laravel_parts)
            }
        }
    })
}

impl Column {
    /// Read and remove the field's `#[key]`, `#[column("..")]`, and `#[default]` attributes.
    fn of(field: &mut Field) -> syn::Result<Self> {
        let ident = field.ident.clone().expect("named fields have names");
        let mut is_key = false;
        let mut default = false;
        let mut name = None;
        let mut error = None;
        field.attrs.retain(|attr| {
            let result = if attr.path().is_ident("key") {
                attr.meta.require_path_only().map(|_| is_key = true)
            } else if attr.path().is_ident("column") {
                attr.parse_args::<LitStr>().map(|column| name = Some(column))
            } else if attr.path().is_ident("default") {
                attr.meta.require_path_only().map(|_| default = true)
            } else {
                return true;
            };
            if let Err(cause) = result {
                error.get_or_insert(cause);
            }
            false
        });
        if let Some(error) = error {
            return Err(error);
        }

        let field_name = ident.unraw().to_string();
        Ok(Self {
            name: name.unwrap_or_else(|| LitStr::new(&field_name, ident.span())),
            ty: field.ty.to_token_stream(),
            optional: syntax::option_inner(&field.ty).is_some(),
            ident,
            is_key,
            default,
        })
    }

    /// Whether a create must give the column a value: it isn't an `Option`, a `#[default]`
    /// column, the key, or a timestamp.
    fn required(&self, key: &Self) -> bool {
        !self.optional
            && !self.default
            && self.ident != key.ident
            && self.ident != "created_at"
            && self.ident != "updated_at"
    }
}

/// For `create!`'s compile-time check, each required column with the fields that set it: its own,
/// and a `#[belongs_to]` relation's. `None` for a model with `hooks`, whose `creating` hook can set
/// columns, and the key unless it's a `String`, which the database or Rust doesn't generate.
fn required(columns: &[Column], relations: &[Relation], key: &Column, hooks: bool) -> TokenStream {
    if hooks {
        return quote!(::core::option::Option::None);
    }
    let required = columns
        .iter()
        .filter(|column| column.required(key) || (column.ident == key.ident && column.ty.to_string() == "String"))
        .map(|column| {
            let field = column.ident.unraw().to_string();
            let setters = setters(column, columns, relations);
            let name = &column.name;
            quote!((#name, &[#field, #(#setters),*]))
        });

    quote!(::core::option::Option::Some(&[#(#required),*]))
}

/// The names of the `#[belongs_to]` relations that set `column`.
fn setters(column: &Column, columns: &[Column], relations: &[Relation]) -> Vec<String> {
    relations
        .iter()
        .filter(|relation| {
            relation
                .sets_column(columns)
                .is_some_and(|set| set.ident == column.ident)
        })
        .map(|relation| relation.ident().unraw().to_string())
        .collect()
}

/// The model's create and update builders, such as `PostCreate` and `PostUpdate`.
fn builders(
    name: &Ident,
    vis: &syn::Visibility,
    create_setters: &[TokenStream],
    update_setters: &[TokenStream],
) -> TokenStream {
    let create = format_ident!("{name}Create");
    let update = format_ident!("{name}Update");
    let create_doc = format!(
        "A create of a `{name}`, which `{name}::create()` and `create!` return, with a setter per column. Await it \
         to insert the row and return the model."
    );
    let update_doc = format!(
        "An update of a `{name}`, which `update` and `update!` return, with a setter per column. Await it to write \
         the columns that changed."
    );
    let model = quote!(::laravel::model);
    let result = quote!(::laravel::Result);

    quote! {
        #[doc = #create_doc]
        #[must_use = "a create does nothing until it's awaited"]
        #vis struct #create(#model::CreateBuilder<#name>);

        impl #create {
            #(#create_setters)*

            /// Set the columns that `input` fills. A later setter replaces its values.
            #vis fn fill(self, input: impl #model::Fill<#name>) -> Self {
                Self(self.0.fill(input))
            }

            /// Create without dispatching model events. Hooks still run.
            #vis fn quietly(self) -> Self {
                Self(self.0.quietly())
            }
        }

        impl ::core::convert::From<#model::CreateBuilder<#name>> for #create {
            fn from(__laravel_create: #model::CreateBuilder<#name>) -> Self {
                Self(__laravel_create)
            }
        }

        impl ::core::convert::From<#create> for #model::CreateBuilder<#name> {
            fn from(__laravel_create: #create) -> Self {
                __laravel_create.0
            }
        }

        impl ::core::future::IntoFuture for #create {
            type Output = #result<#name>;
            type IntoFuture = <#model::CreateBuilder<#name> as ::core::future::IntoFuture>::IntoFuture;

            fn into_future(self) -> Self::IntoFuture {
                ::core::future::IntoFuture::into_future(self.0)
            }
        }

        impl ::core::fmt::Debug for #create {
            fn fmt(&self, __laravel_formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Debug::fmt(&self.0, __laravel_formatter)
            }
        }

        impl #model::IntoCreate<#name> for #create {
            fn __into_create(
                self,
                _location: &'static ::core::panic::Location<'static>,
            ) -> #model::CreateBuilder<#name> {
                self.0
            }
        }

        impl #model::IntoParent<#name> for #create {
            fn __parent(self) -> #model::Parent<#name> {
                #model::Parent::__create(self.0)
            }
        }

        #[doc = #update_doc]
        #[must_use = "an update does nothing until it's awaited"]
        #vis struct #update<'a>(#model::UpdateBuilder<'a, #name>);

        impl #update<'_> {
            #(#update_setters)*

            /// Set the columns that `input` fills. A later setter replaces its values.
            #vis fn fill(self, input: impl #model::Fill<#name>) -> Self {
                Self(self.0.fill(input))
            }

            /// Add `amount` to `column`, as `column = column + amount` in the database, and to the
            /// model, after the other columns are set.
            #vis fn increment<T>(self, column: #model::Column<#name, T>, amount: T) -> Self
            where
                T: ::core::ops::Add<Output = T> + ::laravel::db::IntoExpr + ::core::clone::Clone
                    + ::core::marker::Send + ::core::marker::Sync + 'static,
            {
                Self(self.0.increment(column, amount))
            }

            /// Subtract `amount` from `column`, as `column = column - amount` in the database, and
            /// from the model, after the other columns are set.
            #vis fn decrement<T>(self, column: #model::Column<#name, T>, amount: T) -> Self
            where
                T: ::core::ops::Sub<Output = T> + ::laravel::db::IntoExpr + ::core::clone::Clone
                    + ::core::marker::Send + ::core::marker::Sync + 'static,
            {
                Self(self.0.decrement(column, amount))
            }

            /// Update without dispatching `Updated`. The `updating` hook still runs.
            #vis fn quietly(self) -> Self {
                Self(self.0.quietly())
            }
        }

        impl<'a> ::core::future::IntoFuture for #update<'a> {
            type Output = #result<()>;
            type IntoFuture = <#model::UpdateBuilder<'a, #name> as ::core::future::IntoFuture>::IntoFuture;

            fn into_future(self) -> Self::IntoFuture {
                ::core::future::IntoFuture::into_future(self.0)
            }
        }

        impl ::core::fmt::Debug for #update<'_> {
            fn fmt(&self, __laravel_formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Debug::fmt(&self.0, __laravel_formatter)
            }
        }
    }
}

/// Fail when a field has the name of a method that `#[model]` generates.
fn check_name(field: &Field) -> syn::Result<()> {
    let ident = field.ident.as_ref().expect("named fields have names");
    let field_name = ident.unraw().to_string();
    if GENERATED.contains(&field_name.as_str()) {
        return Err(syn::Error::new_spanned(
            ident,
            format!(
                "`{field_name}` is the name of a method that `#[model]` generates; rename the field and keep \
                 its column with `#[column(\"{field_name}\")]`"
            ),
        ));
    }

    Ok(())
}

/// Which of serde's `Serialize` and `Deserialize` the struct derives, and the `rename_all` rule
/// that serde applies to its fields for each.
fn derives_serde(attrs: &[Attribute]) -> syn::Result<Serde> {
    let (mut serialize, mut deserialize) = (false, false);
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("derive")) {
        let derives = attr.parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)?;
        for segment in derives.iter().filter_map(|derive| derive.segments.last()) {
            serialize |= segment.ident == "Serialize";
            deserialize |= segment.ident == "Deserialize";
        }
    }
    let (mut serialize_rule, mut deserialize_rule) = (Rename::None, Rename::None);
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("rename_all") {
                if meta.input.peek(Token![=]) {
                    meta.value()?.parse::<syn::Expr>()?;
                } else if !meta.input.is_empty() && !meta.input.peek(Token![,]) {
                    meta.input.parse::<proc_macro2::Group>()?;
                }
                return Ok(());
            }
            if meta.input.peek(Token![=]) {
                let rule = Rename::parse(&meta.value()?.parse()?)?;
                (serialize_rule, deserialize_rule) = (rule, rule);
                return Ok(());
            }
            meta.parse_nested_meta(|direction| {
                let rule = Rename::parse(&direction.value()?.parse()?)?;
                if direction.path.is_ident("serialize") {
                    serialize_rule = rule;
                } else if direction.path.is_ident("deserialize") {
                    deserialize_rule = rule;
                }
                Ok(())
            })
        })?;
    }

    Ok(Serde {
        serialize: serialize.then_some(serialize_rule),
        deserialize: deserialize.then_some(deserialize_rule),
    })
}

/// The field marked `#[key]`, or the `id` field.
fn key<'a>(columns: &'a [Column], name: &Ident) -> syn::Result<&'a Column> {
    let mut marked = columns.iter().filter(|column| column.is_key);
    match (marked.next(), marked.next()) {
        (Some(_), Some(second)) => Err(syn::Error::new_spanned(
            &second.ident,
            "a model has one key; mark only one field `#[key]`",
        )),
        (Some(key), None) => Ok(key),
        (None, _) => columns.iter().find(|column| column.ident == "id").ok_or_else(|| {
            syn::Error::new_spanned(
                name,
                "a model needs a key: add an `id` field, or mark the key field `#[key]`",
            )
        }),
    }
}

/// The `Stamp` for the field named `field`, if the model has one.
fn stamp(columns: &[Column], field: &str) -> TokenStream {
    match columns.iter().find(|column| column.ident == field) {
        Some(Column { ident, ty, name, .. }) => quote_spanned! {ty.span()=>
            ::core::option::Option::Some(::laravel::model::Stamp::<Self> {
                name: #name,
                set: |__laravel_model, __laravel_now| __laravel_model.#ident = ::laravel::model::__stamp(__laravel_now),
            })
        },
        None => quote!(::core::option::Option::None),
    }
}

/// `BlogPost` as `blog_post`.
pub(crate) fn snake_case(name: &str) -> String {
    let mut snake = String::with_capacity(name.len() + 4);
    for (index, character) in name.chars().enumerate() {
        if character.is_uppercase() && index > 0 {
            snake.push('_');
        }
        snake.extend(character.to_lowercase());
    }

    snake
}

/// The plural of a snake_case name's last word, as `laravel::str` forms it: `blog_post` as `blog_posts`.
fn plural(snake: &str) -> String {
    let (stem, word) = snake.rsplit_once('_').map_or(("", snake), |(stem, word)| (stem, word));
    let word = pluralizer::pluralize(word, 2, false);
    if stem.is_empty() {
        word
    } else {
        format!("{stem}_{word}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_plural_snake_case_names() {
        for (name, table) in [
            ("User", "users"),
            ("BlogPost", "blog_posts"),
            ("Category", "categories"),
            ("Box", "boxes"),
            ("Match", "matches"),
            ("Wish", "wishes"),
            ("Key", "keys"),
            ("Person", "people"),
        ] {
            assert_eq!(plural(&snake_case(name)), table, "{name}");
        }
    }

    #[test]
    fn invalid_models_have_actionable_errors() {
        for (options, input, message) in [
            ("", "struct User(i64);", "requires a struct with named fields"),
            ("", "struct User<T> { id: T }", "without generic parameters"),
            ("", "struct User { name: String }", "a model needs a key"),
            (
                "",
                "struct User { id: i64, delete_quietly: bool }",
                "`delete_quietly` is the name of a method",
            ),
            (
                "",
                "struct User { #[key] a: i64, #[key] b: i64 }",
                "mark only one field `#[key]`",
            ),
            ("", "struct User { id: i64, find: String }", "#[column(\"find\")]"),
            (
                "",
                "struct User { id: i64, #[column] name: String }",
                "expected attribute arguments",
            ),
            ("", "struct User { #[key = 1] id: i64 }", "unexpected token"),
            ("table = 1", "struct User { id: i64 }", "`table` is a string"),
            (
                "tables = \"users\"",
                "struct User { id: i64 }",
                "takes `table`, `connection`, `route_key` and `hooks`",
            ),
            (
                "table = \"a\", table = \"b\"",
                "struct User { id: i64 }",
                "`table` is given twice",
            ),
            ("hooks, hooks", "struct User { id: i64 }", "`hooks` is given twice"),
            (
                "hooks = true",
                "struct User { id: i64 }",
                "takes `table`, `connection`, `route_key` and `hooks`",
            ),
            (
                "route_key = \"slug\"",
                "struct User { id: i64 }",
                "no field is named `slug`",
            ),
            (
                "",
                "struct Post { id: i64, #[belongs_to] user: BelongsTo<User> }",
                "needs its foreign key field `user_id`",
            ),
            (
                "",
                "struct Post { id: i64, user_id: Option<i64>, #[belongs_to] user: BelongsTo<User> }",
                "declare the field `BelongsTo<Option<User>>`",
            ),
            (
                "",
                "struct Post { id: i64, user_id: i64, #[belongs_to] user: BelongsTo<Option<User>> }",
                "declare the field `BelongsTo<User>`",
            ),
            (
                "",
                "struct User { id: i64, #[has_many] posts: Vec<Post> }",
                "a `#[has_many]` field's type is `HasMany<Model>`",
            ),
            (
                "",
                "struct User { id: i64, #[has_many] posts: HasMany<Option<Post>> }",
                "a `#[has_many]` field's type is `HasMany<Model>`",
            ),
            (
                "",
                "struct User { id: i64, #[has_many(owner_key = \"id\")] posts: HasMany<Post> }",
                "`#[has_many]` takes `foreign_key`, `local_key`",
            ),
            (
                "",
                "struct User { id: i64, #[has_one] #[has_many] posts: HasMany<Post> }",
                "takes one relation attribute",
            ),
            (
                "",
                "struct User { id: i64, #[has_many(local_key = \"uuid\")] posts: HasMany<Post> }",
                "no field is named `uuid`",
            ),
            (
                "",
                "struct User { id: i64, #[has_many] load: HasMany<Post> }",
                "#[column(\"load\")]",
            ),
            (
                "",
                "struct User { id: i64, #[belongs_to_many] friends: BelongsToMany<User> }",
                "`friends` gives both of its join table's columns the name `user_id`",
            ),
            (
                "",
                "struct User { id: i64, #[belongs_to_many(related_column = \"user_id\")] friends: BelongsToMany<User> }",
                "`friends` gives both of its join table's columns the name `user_id`",
            ),
            (
                "",
                "struct User { id: i64, #[has_many] #[serde(default, rename(serialize = \"articles\"))] posts: HasMany<Post> }",
                "a relation serializes as the entries `posts` and `posts_count` of the model's map, so \
                 `#[serde(rename)]` can't rename it: rename the field, or the model's keys with \
                 `#[serde(rename_all = \"..\")]`",
            ),
        ] {
            let error = syn::parse_str::<Options>(options)
                .and_then(|options| expand(options, syn::parse_str(input).unwrap()))
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{input}: {error}");
        }
    }
}

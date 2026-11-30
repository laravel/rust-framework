use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Type};

use crate::syntax::{option_inner, serde_default, sometimes_inner, type_argument};
use builtins::field_method_ident;
use entries::{Children, Entry, ItemSettings, ParsedRules, Scope, Target};
use names::{names, rename};
use settings::{Settings, settings};

mod builtins;
mod entries;
mod names;
mod settings;
#[cfg(test)]
mod tests;

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    let Settings { form, authorize } = settings(&input.attrs)?;
    let container = names(&input.attrs)?;
    let Data::Struct(syn::DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input,
            "`Validate` requires a struct with named fields",
        ));
    };
    let struct_default = serde_default_path(&input.attrs);
    // Every input field's Rust identifier, Rust name, input name, type, and attributes, so rules may
    // reference other fields by Rust name and step into nested structs at compile time...
    let mut paths = Vec::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        if names_field.skip {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let original = ident.to_string().trim_start_matches("r#").to_owned();
        let input_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        paths.push((ident, original, input_name, &field.ty, field.attrs.as_slice()));
    }
    let rust_names: Vec<String> = paths.iter().map(|(_, original, _, _, _)| original.clone()).collect();
    let field_methods = paths
        .iter()
        .map(|(ident, original, input_name, field_ty, field_attrs)| {
            let method = field_method_ident(ident)?;
            let check_method = format_ident!("__laravel_query_default_{original}", span = ident.span());
            let field_default = serde_default_path(field_attrs);
            let has_materializable_default = matches!(field_default, Some(Some(_)))
                || (matches!(field_default, Some(None))
                    && option_inner(field_ty).is_none()
                    && sometimes_inner(field_ty).is_none())
                || struct_default.is_some();
            let default_serialize_ty = sometimes_inner(field_ty).unwrap_or(field_ty);
            let query_default_check = if has_materializable_default {
                quote! {
                    pub fn #check_method<__LaravelCheck>(self)
                    where
                        __LaravelCheck: ::laravel::validation::__private::QueryDefaultCheck<#default_serialize_ty>,
                    {}
                }
            } else {
                quote! {
                    pub fn #check_method<__LaravelCheck>(self) {}
                }
            };
            Ok(quote! {
                pub fn #method(
                    self,
                    __laravel_path: &mut ::laravel::validation::__private::FieldPath,
                ) -> ::laravel::validation::__private::FieldNav<#field_ty> {
                    __laravel_path.push(#input_name);
                    ::laravel::validation::__private::FieldNav::NEW
                }

                #query_default_check
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let name = &input.ident;
    let fields_ident = format_ident!("{name}Fields");

    let mut declarations = Vec::new();
    let mut validated_only = Vec::new();
    let mut detects_children = false;
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        let sometimes_field = sometimes_inner(&field.ty);
        let (nullable, ty) = optional(sometimes_field.unwrap_or(&field.ty));
        let keyed = collection_item(ty).is_some_and(|(keyed, _)| keyed);
        let list = collection_item(ty).is_some_and(|(keyed, _)| !keyed);
        let item = collection_item(ty).map(|(_, item)| optional(item));
        let target = Target {
            scope: Scope::Field,
            field,
            ty,
            fields: &rust_names,
        };
        let mut entries = Vec::new();
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
            if matches!(&attr.meta, syn::Meta::Path(_)) {
                let children = if item.is_some() {
                    Children::Each(ItemSettings::default())
                } else {
                    Children::Nested
                };
                entries.push(Entry::Children(attr.path().span(), children));
            } else {
                entries.extend(attr.parse_args_with(|input: ParseStream<'_>| Entry::parse_list(input, target))?);
            }
        }
        let parsed = ParsedRules::new(entries)?;
        if names_field.skip {
            if !parsed.is_empty() {
                return Err(syn::Error::new_spanned(
                    field,
                    "a skipped input field cannot have validation rules",
                ));
            }
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        if parsed.builtins.contains("current_password") {
            validated_only.push(ident);
        }
        let original = ident.to_string().trim_start_matches("r#").to_owned();
        let field_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        if field_name.contains('.') || names_field.aliases.iter().any(|alias| alias.contains('.')) {
            return Err(syn::Error::new_spanned(
                field,
                "`Validate` doesn't support literal dotted input names",
            ));
        }
        if let Some(lookup) = ["unique", "exists"]
            .into_iter()
            .find(|rule| parsed.builtins.contains(*rule))
            && collection_item(option_inner(ty).unwrap_or(ty)).is_some()
        {
            return Err(syn::Error::new_spanned(
                field,
                format!("`{lookup}` checks one value; check each entry of a list or map with `each({lookup}(..))`"),
            ));
        }
        let presentation = parsed.presentation(&field_name);
        let rules = parsed.rule_list(ty);
        let nullable = nullable.then(|| quote!(.nullable(#field_name)));
        let sometimes = sometimes_field.is_some().then(|| quote!(.sometimes(#field_name)));
        let aliases = names_field
            .aliases
            .iter()
            .map(|alias| quote!(.alias(#field_name, #alias)));
        let keyed = keyed.then(|| quote!(.keyed(#field_name)));
        let list = list.then(|| quote!(.__list(#field_name)));
        let field_rules = quote!(rules.field(#field_name, #rules) #nullable #sometimes #(#aliases)* #keyed #list);
        let nullable_items = item
            .is_some_and(|(nullable_item, _)| nullable_item)
            .then(|| quote!(.nullable_items(#field_name)));
        let kind_of = quote!(::laravel::validation::__private::KindOf);
        let set_of = quote!(::laravel::validation::__private::SetOf);
        let map_key_of = quote!(::laravel::validation::__private::MapKeyOf);
        let container_schema = container_schema_expr(ty).map(|expr| {
            quote! {
                let rules = ::laravel::validation::__private::set_value_schema(rules, #field_name, || {
                    use ::laravel::validation::__private::{
                        RawKind as _, TypedKind as _, UnvalidatedChildren as _, ValidatedChildren as _,
                    };
                    ::core::option::Option::Some(#expr)
                });
            }
        });
        let field_default = serde_default_path(&field.attrs);
        let default_value_expr = field_default_value_expr(
            ident,
            &field.ty,
            &field_name,
            sometimes_field.is_some(),
            field_default.as_ref(),
            struct_default.as_ref(),
        );
        let apply_kind = quote! {
            let rules = (&#kind_of::<#ty>::NEW).apply(rules, #field_name);
            #container_schema
            #default_value_expr
            let rules = (&#set_of::<#ty>::NEW).apply_set(rules, #field_name);
            let rules = (&#map_key_of::<#ty>::NEW).apply_map_key(rules, #field_name);
        };
        declarations.push(match (parsed.children, item) {
            // Generic fields require `Validate` directly so they can never silently skip child rules or aliases...
            (None, _) if depends_on_type_generics(ty, &input.generics) => {
                add_bound(ty, &input.ident, &mut input.generics);
                quote!(let rules = #field_rules .nested::<#ty>(#field_name) #presentation; #apply_kind)
            }
            (None, _) => {
                detects_children = true;
                let children = quote!(::laravel::validation::__private::Children);
                quote!(let rules = #field_rules #presentation; #apply_kind let rules = (&#children::<#ty>::NEW).schema(rules, #field_name);)
            }
            (Some(Children::Nested), _) => {
                add_bound(ty, &input.ident, &mut input.generics);
                quote!(let rules = #field_rules .nested::<#ty>(#field_name) #presentation; #apply_kind)
            }
            (Some(Children::Each(item_settings)), Some((_, item))) => {
                let item_presentation = item_settings.presentation(&field_name);
                add_bound(item, &input.ident, &mut input.generics);
                quote!(let rules = #field_rules .each::<#item>(#field_name) #item_presentation #nullable_items #presentation; #apply_kind)
            }
            (Some(Children::Values(entries, item_settings)), Some((_, item))) => {
                let entries = ParsedRules::new(entries)?;
                let item_presentation = item_settings.presentation(&field_name);
                let item_rules = entries.rule_list(item);
                let item_schema = if depends_on_type_generics(item, &input.generics) {
                    add_bound(item, &input.ident, &mut input.generics);
                    quote!(let rules = rules.each::<#item>(#field_name);)
                } else {
                    detects_children = true;
                    let children = quote!(::laravel::validation::__private::Children);
                    quote!(let rules = (&#children::<#item>::NEW).each_schema(rules, #field_name);)
                };
                quote! {
                    let rules = #field_rules .each_value(#field_name, #item_rules) #item_presentation
                        #nullable_items #presentation;
                    #apply_kind
                    let rules = (&#kind_of::<#item>::NEW).apply_each_item(rules, #field_name);
                    #item_schema
                }
            }
            (Some(Children::Each(_) | Children::Values(_, _)), None) => unreachable!("`each` parses only on a list"),
        });
    }
    // Emit `ValidateFields` after collecting bounds so generic fields share the exact `Validate` bounds...
    let fields_impl = {
        let (fields_impl_generics, fields_ty_generics, fields_where_clause) = input.generics.split_for_impl();
        quote! {
            const _: () = {
                #[allow(dead_code, non_camel_case_types, private_interfaces)]
                pub struct #fields_ident #fields_impl_generics (
                    ::core::marker::PhantomData<fn() -> #name #fields_ty_generics>,
                ) #fields_where_clause;

                #[allow(private_interfaces)]
                impl #fields_impl_generics ::core::fmt::Debug for #fields_ident #fields_ty_generics #fields_where_clause {
                    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                        f.write_str(::core::stringify!(#fields_ident))
                    }
                }

                #[allow(
                    dead_code,
                    non_snake_case,
                    private_interfaces,
                    clippy::unused_self,
                    clippy::wrong_self_convention
                )]
                impl #fields_impl_generics #fields_ident #fields_ty_generics #fields_where_clause {
                    #(#field_methods)*
                }

                #[allow(private_interfaces)]
                impl #fields_impl_generics ::laravel::validation::__private::ValidateFields for #name #fields_ty_generics #fields_where_clause {
                    type Fields = #fields_ident #fields_ty_generics;

                    fn fields() -> Self::Fields {
                        #fields_ident(::core::marker::PhantomData)
                    }
                }
            };
        }
    };
    // A current password field is often only validated, so validating it counts as reading it.
    let reads = (!validated_only.is_empty())
        .then(|| quote!(let _ = |__laravel_input: &Self| { #(let _ = &__laravel_input.#validated_only;)* };));
    let detection = detects_children.then(|| {
        quote!(
            use ::laravel::validation::__private::{ValidatedChildren as _, UnvalidatedChildren as _};
        )
    });
    let kind_detection = (!declarations.is_empty()).then(|| {
        quote!(
            use ::laravel::validation::__private::{
                KnownMapKey as _, KnownSet as _, NotSet as _, RawKind as _, RawMapKey as _, TypedKind as _,
            };
        )
    });
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let authorize = authorize.map(|authorize| authorize.implementation(&input));
    Ok(quote! {
        impl #impl_generics ::laravel::validation::Validate for #name #ty_generics #where_clause {
            fn declared_rules() -> ::laravel::validation::Rules {
                #reads
                #detection
                #kind_detection
                let rules = ::laravel::validation::Rules::new();
                #(#declarations)*
                rules
            }

            #form
        }

        impl #impl_generics ::laravel::validation::__private::KnownValueKind for #name #ty_generics #where_clause {
            const VALUE: ::laravel::validation::__private::ValueKind = ::laravel::validation::__private::ValueKind::Raw;

            fn value_schema() -> ::core::option::Option<::laravel::validation::__private::Schema> {
                ::core::option::Option::Some(<Self as ::laravel::validation::Validate>::__schema())
            }
        }

        #fields_impl

        #authorize
    })
}

pub(crate) fn expand_query(mut input: DeriveInput) -> syn::Result<TokenStream> {
    let Settings { form, authorize } = settings(&input.attrs)?;
    if form.is_some() || authorize.is_some() {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "query structs don't use form authorization or form names",
        ));
    }
    let container = names(&input.attrs)?;
    let Data::Struct(syn::DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input,
            "`#[laravel::query]` requires a struct with named fields",
        ));
    };

    let struct_default = serde_default_path(&input.attrs);
    let struct_has_default = struct_default.is_some();
    let lenient = if struct_has_default {
        quote!(::laravel::validation::__private::Lenient::All)
    } else {
        let mut lenient_fields = Vec::new();
        for field in &fields.named {
            let names_field = names(&field.attrs)?;
            if names_field.skip {
                continue;
            }
            let has_fallback = option_inner(&field.ty).is_some()
                || sometimes_inner(&field.ty).is_some()
                || serde_default(&field.attrs);
            if !has_fallback {
                continue;
            }
            let original = field
                .ident
                .as_ref()
                .expect("named field")
                .to_string()
                .trim_start_matches("r#")
                .to_owned();
            let field_name = match names_field.rename {
                Some(name) => name,
                None => rename(&original, container.rename_all.as_ref())?,
            };
            lenient_fields.push(field_name);
        }
        quote!(::laravel::validation::__private::Lenient::Fields(&[#(#lenient_fields),*]))
    };

    let mut rust_names = Vec::new();
    for field in &fields.named {
        if names(&field.attrs)?.skip {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        rust_names.push(ident.to_string().trim_start_matches("r#").to_owned());
    }
    let mut referenced = std::collections::HashSet::new();
    let mut nested_referenced: Vec<Vec<syn::Ident>> = Vec::new();
    let mut field_types_by_rust_name: std::collections::HashMap<String, &Type> = std::collections::HashMap::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        if names_field.skip {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let original = ident.to_string().trim_start_matches("r#").to_owned();
        field_types_by_rust_name.insert(original.clone(), &field.ty);
        let field_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        let (_, ty) = optional(sometimes_inner(&field.ty).unwrap_or(&field.ty));
        let target = Target {
            scope: Scope::Field,
            field,
            ty,
            fields: &rust_names,
        };
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("validate")) {
            if matches!(&attr.meta, syn::Meta::Path(_)) {
                continue;
            }
            if let Ok(entries) = attr.parse_args_with(|input: ParseStream<'_>| Entry::parse_list(input, target)) {
                collect_entry_references(
                    &entries,
                    &original,
                    &field_name,
                    &mut referenced,
                    &mut nested_referenced,
                );
            }
        }
    }

    let mut nested_default_checks = Vec::new();
    let mut seen_nested = std::collections::HashSet::new();
    for segments in &nested_referenced {
        let key: Vec<String> = segments
            .iter()
            .map(|seg| seg.to_string().trim_start_matches("r#").to_owned())
            .collect();
        if !seen_nested.insert(key.clone()) {
            continue;
        }
        let Some(root_ty) = field_types_by_rust_name.get(&key[0]) else {
            continue;
        };
        if depends_on_type_generics(root_ty, &input.generics) {
            continue;
        }
        // Check every nested segment along the referenced path so defaulted nested fields must derive `Serialize`...
        for depth in 2..=segments.len() {
            let prefix_steps = segments[..depth - 1]
                .iter()
                .map(|segment| {
                    let method = field_method_ident(segment)?;
                    Ok(quote::quote_spanned! {segment.span()=>
                        let __laravel_field = __laravel_field.next().#method(&mut __laravel_path);
                    })
                })
                .collect::<syn::Result<Vec<_>>>()?;
            let leaf = &segments[depth - 1];
            let leaf_raw = leaf.to_string();
            let leaf_raw = leaf_raw.trim_start_matches("r#");
            let check_method = format_ident!("__laravel_query_default_{leaf_raw}", span = leaf.span());
            nested_default_checks.push(quote::quote_spanned! {leaf.span()=>
                let _ = || {
                    let mut __laravel_path = ::laravel::validation::__private::FieldPath::new();
                    let __laravel_field = ::laravel::validation::__private::FieldNav::<Self>::NEW;
                    #(#prefix_steps)*
                    __laravel_field.next().#check_method::<()>();
                };
            });
        }
    }

    let mut default_entries = Vec::new();
    let mut needs_struct_default = false;
    let mut default_bounds: Vec<TokenStream> = Vec::new();
    let mut serialize_bounds: Vec<TokenStream> = Vec::new();
    for field in &fields.named {
        let names_field = names(&field.attrs)?;
        if names_field.skip {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let original = ident.to_string().trim_start_matches("r#").to_owned();
        let field_name = match names_field.rename {
            Some(name) => name,
            None => rename(&original, container.rename_all.as_ref())?,
        };
        let field_ty = &field.ty;
        let is_referenced = referenced.contains(&original) || referenced.contains(&field_name);
        let serialize_ty = sometimes_inner(field_ty).unwrap_or(field_ty);
        match serde_default_path(&field.attrs) {
            Some(Some(path)) => {
                if is_referenced && depends_on_type_generics(serialize_ty, &input.generics) {
                    serialize_bounds.push(quote!(#serialize_ty));
                }
                let insert = emit_default_insert(quote!(__laravel_value), field_ty, &field_name, is_referenced);
                default_entries.push(quote! {
                    let __laravel_value: #field_ty = #path();
                    #insert
                });
            }
            Some(None) => {
                if option_inner(field_ty).is_some() || sometimes_inner(field_ty).is_some() {
                    continue;
                }
                if depends_on_type_generics(field_ty, &input.generics) {
                    default_bounds.push(quote!(#field_ty));
                }
                if is_referenced && depends_on_type_generics(serialize_ty, &input.generics) {
                    serialize_bounds.push(quote!(#serialize_ty));
                }
                let insert = emit_default_insert(quote!(__laravel_value), field_ty, &field_name, is_referenced);
                default_entries.push(quote! {
                    let __laravel_value: #field_ty = ::core::default::Default::default();
                    #insert
                });
            }
            None if struct_has_default => {
                needs_struct_default = true;
                if is_referenced && depends_on_type_generics(serialize_ty, &input.generics) {
                    serialize_bounds.push(quote!(#serialize_ty));
                }
                let insert = emit_default_insert(
                    quote!(__laravel_struct_default.#ident),
                    field_ty,
                    &field_name,
                    is_referenced,
                );
                default_entries.push(insert);
            }
            None => {}
        }
    }

    let name = &input.ident;
    if input.generics.type_params().next().is_some() {
        let where_clause = input.generics.make_where_clause();
        where_clause
            .predicates
            .push(syn::parse_quote!(Self: ::laravel::validation::Validate));
        if needs_struct_default && matches!(struct_default, Some(None)) {
            where_clause
                .predicates
                .push(syn::parse_quote!(Self: ::core::default::Default));
        }
        for bound_ty in default_bounds {
            where_clause
                .predicates
                .push(syn::parse_quote!(#bound_ty: ::core::default::Default));
        }
        for bound_ty in serialize_bounds {
            where_clause
                .predicates
                .push(syn::parse_quote!(#bound_ty: ::laravel::validation::__private::QueryDefault));
        }
    }
    let defaults_method = (!default_entries.is_empty()).then(|| {
        let struct_default_init = match (&struct_default, needs_struct_default) {
            (Some(Some(path)), true) => Some(quote!(let __laravel_struct_default: Self = #path();)),
            (Some(None), true) => {
                Some(quote!(let __laravel_struct_default = <Self as ::core::default::Default>::default();))
            }
            _ => None,
        };
        quote! {
            fn __defaults() -> ::laravel::validation::InputObject {
                #[allow(unused_imports)]
                use ::laravel::validation::__private::{KnownDefaultInput as _, UnknownDefaultInput as _};
                let mut __laravel_defaults = ::laravel::validation::InputObject::new();
                #struct_default_init
                #(#default_entries)*
                __laravel_defaults
            }
        }
    });
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::laravel::http::QueryInput for #name #ty_generics #where_clause {
            fn __lenient() -> ::laravel::validation::__private::Lenient {
                #(#nested_default_checks)*
                #lenient
            }

            #defaults_method
        }
    })
}

/// Parses `#[serde(default)]` (`Some(None)`) or `#[serde(default = "path")]` (`Some(Some(path))`).
fn serde_default_path(attrs: &[syn::Attribute]) -> Option<Option<syn::ExprPath>> {
    let mut found = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        let Ok(metas) =
            attr.parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        else {
            continue;
        };
        for meta in metas {
            if !meta.path().is_ident("default") {
                continue;
            }
            match meta {
                syn::Meta::Path(_) => found = Some(None),
                syn::Meta::NameValue(syn::MetaNameValue {
                    value:
                        syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Str(path),
                            ..
                        }),
                    ..
                }) => {
                    if let Ok(path) = path.parse::<syn::ExprPath>() {
                        found = Some(Some(path));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

fn collect_entry_references(
    entries: &[Entry],
    rust_name: &str,
    field_name: &str,
    out: &mut std::collections::HashSet<String>,
    nested: &mut Vec<Vec<syn::Ident>>,
) {
    for entry in entries {
        match entry {
            Entry::Builtin(rule, _, _, refs) => {
                for path in refs {
                    if let Some(first) = path.first() {
                        out.insert(first.to_string().trim_start_matches("r#").to_owned());
                    }
                    if path.len() >= 2 {
                        nested.push(path.clone());
                    }
                }
                if rule.name == "confirmed" {
                    out.insert(format!("{rust_name}_confirmation"));
                    out.insert(format!("{field_name}_confirmation"));
                }
            }
            Entry::Children(_, Children::Values(inner, _)) => {
                collect_entry_references(inner, rust_name, field_name, out, nested);
            }
            Entry::Custom(_, _) | Entry::Children(_, _) | Entry::Label(_) | Entry::Invalid(_) => {}
        }
    }
}

fn field_default_value_expr(
    ident: &syn::Ident,
    field_ty: &Type,
    field_name: &str,
    is_sometimes: bool,
    field_default: Option<&Option<syn::ExprPath>>,
    struct_default: Option<&Option<syn::ExprPath>>,
) -> Option<TokenStream> {
    let convert_value = |expr: TokenStream| {
        if is_sometimes {
            quote! {
                match (#expr).present() {
                    ::core::option::Option::Some(__laravel_present) => {
                        (&::laravel::validation::__private::DefaultInput(__laravel_present)).to_default_value_nullable()
                    }
                    ::core::option::Option::None => ::laravel::validation::__private::DefaultValue::Absent,
                }
            }
        } else {
            quote! {
                (&::laravel::validation::__private::DefaultInput(&#expr)).to_default_value()
            }
        }
    };
    match (field_default, struct_default) {
        (Some(Some(path)), _) => {
            let convert = convert_value(quote!(__laravel_value));
            Some(quote! {
                let rules = ::laravel::validation::__private::set_default_value(rules, #field_name, || {
                    #[allow(unused_imports)]
                    use ::laravel::validation::__private::{KnownDefaultInput as _, UnknownDefaultInput as _};
                    let __laravel_value: #field_ty = #path();
                    #convert
                });
            })
        }
        (Some(None), _) => {
            if option_inner(field_ty).is_some() || is_sometimes {
                None
            } else {
                Some(quote! {
                    let rules = ::laravel::validation::__private::set_default_value(rules, #field_name, || {
                        #[allow(unused_imports)]
                        use ::laravel::validation::__private::{KnownDefaultValue as _, UnknownDefaultValue as _};
                        (&::laravel::validation::__private::DefaultValueOf::<#field_ty>::NEW).default_input()
                    });
                })
            }
        }
        (None, Some(Some(path))) => {
            let convert = convert_value(quote!(__laravel_default.#ident));
            Some(quote! {
                let rules = ::laravel::validation::__private::set_default_value(rules, #field_name, || {
                    #[allow(unused_imports)]
                    use ::laravel::validation::__private::{KnownDefaultInput as _, UnknownDefaultInput as _};
                    let __laravel_default: Self = #path();
                    #convert
                });
            })
        }
        (None, Some(None)) => {
            let convert = convert_value(quote!(__laravel_default.#ident));
            Some(quote! {
                let rules = ::laravel::validation::__private::set_default_value(rules, #field_name, || {
                    #[allow(unused_imports)]
                    use ::laravel::validation::__private::{
                        KnownDefaultInput as _, KnownStructDefault as _, UnknownDefaultInput as _,
                        UnknownStructDefault as _,
                    };
                    let ::core::option::Option::Some(__laravel_default) =
                        (&::laravel::validation::__private::StructDefaultOf::<Self>::NEW).make_default()
                    else {
                        return ::laravel::validation::__private::DefaultValue::Unserializable;
                    };
                    #convert
                });
            })
        }
        (None, None) => None,
    }
}

fn emit_default_insert(value_expr: TokenStream, field_ty: &Type, field_name: &str, is_referenced: bool) -> TokenStream {
    if sometimes_inner(field_ty).is_some() {
        let converted = if is_referenced {
            quote!(::laravel::validation::__private::serialize_query_default_nullable(
                __laravel_present
            ))
        } else {
            quote!((&::laravel::validation::__private::DefaultInput(__laravel_present)).to_input_value_nullable())
        };
        quote! {
            if let ::core::option::Option::Some(__laravel_present) = (#value_expr).present() {
                if let ::core::option::Option::Some(__laravel_input) = #converted {
                    __laravel_defaults.insert(::std::string::String::from(#field_name), __laravel_input);
                }
            }
        }
    } else {
        let converted = if is_referenced {
            quote!(::laravel::validation::__private::serialize_query_default(&#value_expr))
        } else {
            quote!((&::laravel::validation::__private::DefaultInput(&#value_expr)).to_input_value())
        };
        quote! {
            if let ::core::option::Option::Some(__laravel_input) = #converted {
                __laravel_defaults.insert(::std::string::String::from(#field_name), __laravel_input);
            }
        }
    }
}

/// Builds a `Schema` expression when `ty` is or wraps a syntactic container (tuple, array, slice,
/// list, set, or map), preserving nested map key kinds, set semantics, tuple schemas, and leaf
/// `KnownValueKind` / `Validate` schemas even when leaf types are plain user enums.
fn container_schema_expr(ty: &Type) -> Option<TokenStream> {
    if let Type::Tuple(tuple) = ty {
        if tuple.elems.is_empty() {
            return None;
        }
        let elements = tuple.elems.iter().map(schema_expr);
        return Some(quote!(::laravel::validation::__private::Schema::Tuple(
            ::std::vec![#(#elements),*]
        )));
    }
    if let Type::Array(array) = ty {
        let inner = schema_expr(&array.elem);
        return Some(quote!(::laravel::validation::__private::Schema::List(::std::boxed::Box::new(#inner))));
    }
    if let Type::Slice(slice) = ty {
        let inner = schema_expr(&slice.elem);
        return Some(quote!(::laravel::validation::__private::Schema::List(::std::boxed::Box::new(#inner))));
    }
    if let Some(inner) = option_inner(ty) {
        let inner = container_schema_expr(inner)?;
        return Some(quote!(::laravel::validation::__private::Schema::nullable(#inner)));
    }
    for transparent in [
        "Box",
        "Arc",
        "Rc",
        "Cell",
        "RefCell",
        "Mutex",
        "RwLock",
        "Wrapping",
        "Saturating",
        "Sometimes",
    ] {
        if let Some(inner) = type_argument(ty, transparent) {
            return container_schema_expr(inner);
        }
    }
    if let Some(inner) = cow_inner(ty) {
        return container_schema_expr(inner);
    }
    for list in ["Vec", "VecDeque", "LinkedList", "BinaryHeap"] {
        if let Some(inner) = type_argument(ty, list) {
            let inner = schema_expr(inner);
            return Some(quote!(::laravel::validation::__private::Schema::List(::std::boxed::Box::new(#inner))));
        }
    }
    for set in ["HashSet", "BTreeSet", "IndexSet"] {
        if let Some(inner) = type_argument(ty, set) {
            let inner = schema_expr(inner);
            return Some(quote!(::laravel::validation::__private::Schema::Set(::std::boxed::Box::new(#inner))));
        }
    }
    let syn::Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if ["HashMap", "BTreeMap", "IndexMap"]
        .iter()
        .any(|map| segment.ident == map)
        && let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments
        && let (Some(syn::GenericArgument::Type(key)), Some(syn::GenericArgument::Type(value))) =
            (arguments.args.first(), arguments.args.iter().nth(1))
    {
        let inner = schema_expr(value);
        return Some(quote! {
            ::laravel::validation::__private::Schema::Map(
                (&::laravel::validation::__private::KindOf::<#key>::NEW).value_kind(),
                ::std::boxed::Box::new(#inner),
            )
        });
    }
    None
}

fn schema_expr(ty: &Type) -> TokenStream {
    if let Some(inner) = option_inner(ty) {
        let inner = schema_expr(inner);
        return quote!(::laravel::validation::__private::Schema::nullable(#inner));
    }
    for transparent in [
        "Box",
        "Arc",
        "Rc",
        "Cell",
        "RefCell",
        "Mutex",
        "RwLock",
        "Wrapping",
        "Saturating",
        "Sometimes",
    ] {
        if let Some(inner) = type_argument(ty, transparent) {
            return schema_expr(inner);
        }
    }
    if let Some(inner) = cow_inner(ty) {
        return schema_expr(inner);
    }
    container_schema_expr(ty).unwrap_or_else(|| {
        quote! {
            (&::laravel::validation::__private::KindOf::<#ty>::NEW)
                .value_schema()
                .or_else(|| (&::laravel::validation::__private::Children::<#ty>::NEW).element_schema())
                .unwrap_or(::laravel::validation::__private::Schema::Value(
                    ::laravel::validation::__private::ValueKind::Raw,
                ))
        }
    })
}

fn cow_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if segment.ident != "Cow" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    arguments.args.iter().find_map(|arg| match arg {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    })
}

fn add_bound(ty: &Type, name: &syn::Ident, generics: &mut syn::Generics) {
    if depends_on_type_generics(ty, generics)
        && !contains(quote!(#ty), name)
        && !contains(quote!(#ty), &syn::Ident::new("Self", proc_macro2::Span::call_site()))
    {
        generics
            .make_where_clause()
            .predicates
            .push(syn::parse_quote!(#ty: ::laravel::validation::Validate));
    }
}

fn contains(tokens: TokenStream, ident: &syn::Ident) -> bool {
    tokens.into_iter().any(|token| match token {
        proc_macro2::TokenTree::Ident(value) => value == *ident,
        proc_macro2::TokenTree::Group(group) => contains(group.stream(), ident),
        _ => false,
    })
}

fn depends_on_type_generics(ty: &Type, generics: &syn::Generics) -> bool {
    generics.params.iter().any(|parameter| match parameter {
        syn::GenericParam::Type(parameter) => contains(quote!(#ty), &parameter.ident),
        syn::GenericParam::Const(_) | syn::GenericParam::Lifetime(_) => false,
    })
}

/// The item type of a list, set, array, or map field, such as `Line` in `Vec<Line>`, `[Line; 2]`,
/// or `BTreeMap<String, Line>`, and whether the field is a map, whose item rules check the value
/// under every key.
pub(super) fn collection_item(ty: &Type) -> Option<(bool, &Type)> {
    if let Type::Array(array) = ty {
        return Some((false, &array.elem));
    }
    for wrapper in ["Box", "Arc", "Rc"] {
        if let Some(Type::Slice(slice)) = type_argument(ty, wrapper) {
            return Some((false, &slice.elem));
        }
    }
    if let Some(Type::Slice(slice)) = cow_inner(ty) {
        return Some((false, &slice.elem));
    }
    for list in [
        "Vec",
        "VecDeque",
        "LinkedList",
        "HashSet",
        "BTreeSet",
        "IndexSet",
        "BinaryHeap",
    ] {
        if let Some(item) = type_argument(ty, list) {
            return Some((false, item));
        }
    }
    let syn::Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if !["HashMap", "BTreeMap", "IndexMap"]
        .iter()
        .any(|map| segment.ident == map)
    {
        return None;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.iter().nth(1)? {
        syn::GenericArgument::Type(value) => Some((true, value)),
        _ => None,
    }
}

/// Whether the type is an `Option`, and the type it holds.
fn optional(ty: &Type) -> (bool, &Type) {
    option_inner(ty).map_or((false, ty), |inner| (true, inner))
}

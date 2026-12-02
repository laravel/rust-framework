//! The TypeScript side of Rust types, which `wayfinder:generate` writes for the frontend.
//!
//! A type implements [`TypeScript`] to describe itself as a TypeScript type. `#[model]`,
//! `#[derive(Enum)]`, `#[derive(Newtype)]`, `#[derive(db::Json)]`, `#[derive(db::Embed)]`,
//! `#[laravel::input]`, and `#[laravel::query]` implement it for you, and `#[derive(TypeScript)]`
//! implements it for any other type that derives `Serialize` or `Deserialize`. Each follows the
//! type's Serde attributes, so the TypeScript type matches the JSON that Serde reads and writes.
//!
//! A named type is declared in `types.d.ts` under its Rust module path, so `app::models::Post`
//! is `app.models.Post`.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;

/// A Rust type's TypeScript type.
///
/// Derive it with `#[derive(TypeScript)]`. To write it by hand, return a TypeScript type
/// expression, and declare named types with [`Types::declare`]:
///
/// ```
/// use laravel::wayfinder::{TypeScript, Types};
///
/// struct Cents(u64);
///
/// impl TypeScript for Cents {
///     fn typescript(_: &mut Types) -> String {
///         "number".to_owned()
///     }
/// }
/// ```
pub trait TypeScript: 'static {
    /// The TypeScript type expression, such as `string` or `app.models.Post[]`.
    fn typescript(types: &mut Types) -> String;

    /// The fields of a struct with named fields, as the JSON names them.
    #[doc(hidden)]
    fn __fields(_types: &mut Types) -> Option<Vec<__Field>> {
        None
    }
}

/// The named types that TypeScript types refer to, which `wayfinder:generate` declares in
/// `types.d.ts`.
#[derive(Debug, Default)]
pub struct Types {
    declarations: Vec<Declaration>,
    by_type: HashMap<TypeId, usize>,
}

/// A named type, as `export type Post = { .. }` declares it in its module's namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The Rust path of the type, such as `app::models::Post`.
    pub path: String,
    /// The type's documentation comment.
    pub docs: String,
    /// The TypeScript type it names.
    pub body: String,
    /// For an enum of unit variants, each variant's name and its TypeScript literal, which
    /// `wayfinder:generate` writes as constants the frontend can compare values with.
    pub constants: Option<Vec<(String, String)>>,
}

impl Declaration {
    /// The type's name, such as `Post`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.path.rsplit("::").next().unwrap_or(&self.path)
    }

    /// The module path of the namespace the type is declared in, such as `["app", "models"]`.
    #[must_use]
    pub fn namespace(&self) -> Vec<&str> {
        let mut segments: Vec<_> = self.path.split("::").collect();
        segments.pop();
        segments
    }
}

impl Types {
    /// A reference to the named type `T`, declared at `path`, such as `app::models::Post`, with
    /// the body that `body` returns. The body is described only the first time, so a type may
    /// refer to itself, as a tree's children do.
    pub fn declare<T: 'static>(
        &mut self,
        path: &'static str,
        docs: &str,
        body: impl FnOnce(&mut Self) -> String,
    ) -> String {
        self.declare_with::<T>(path, docs, None, body)
    }

    /// A reference to the enum `T`, declared at `path` as the union of its variants' literals,
    /// with a constant for each variant.
    pub fn declare_enum<T: 'static>(&mut self, path: &'static str, docs: &str, variants: &[(&str, String)]) -> String {
        let literals: Vec<String> = variants.iter().map(|(_, literal)| literal.clone()).collect();
        let constants = variants
            .iter()
            .map(|(name, literal)| ((*name).to_owned(), literal.clone()))
            .collect();

        self.declare_with::<T>(path, docs, Some(constants), |_| __private::union(&literals))
    }

    fn declare_with<T: 'static>(
        &mut self,
        path: &'static str,
        docs: &str,
        constants: Option<Vec<(String, String)>>,
        body: impl FnOnce(&mut Self) -> String,
    ) -> String {
        let reference = path.replace("::", ".");
        if self.by_type.contains_key(&TypeId::of::<T>()) {
            return reference;
        }

        let index = self.declarations.len();
        self.by_type.insert(TypeId::of::<T>(), index);
        self.declarations.push(Declaration {
            path: path.to_owned(),
            docs: docs.to_owned(),
            body: String::new(),
            constants,
        });
        self.declarations[index].body = body(self);

        reference
    }

    /// Declare a named alias for a type expression at `path`, such as the request body of a
    /// handler at `app::http::handlers::posts::store::Request`. A later alias at the same path
    /// is ignored.
    pub fn alias(&mut self, path: String, docs: &str, body: String) -> String {
        let reference = path.replace("::", ".");
        if !self.declarations.iter().any(|declaration| declaration.path == path) {
            self.declarations.push(Declaration {
                path,
                docs: docs.to_owned(),
                body,
                constants: None,
            });
        }
        reference
    }

    /// Declare every type that a macro listed for `wayfinder:generate`, such as each model and
    /// enum, whether or not a route uses it.
    pub fn declare_all(&mut self) {
        for declared in inventory::iter::<__Declared> {
            (declared.describe)(self);
        }
    }

    /// The declarations, in the order they were declared.
    #[must_use]
    pub fn declarations(&self) -> &[Declaration] {
        &self.declarations
    }

    /// The contents of `types.d.ts`: each declaration in its module's nested namespace, sorted by
    /// path.
    #[must_use]
    pub fn render(&self) -> String {
        #[derive(Default)]
        struct Namespace<'a> {
            children: BTreeMap<&'a str, Namespace<'a>>,
            types: BTreeMap<&'a str, &'a Declaration>,
        }

        fn write(output: &mut String, namespace: &Namespace<'_>, depth: usize) {
            let indent = "    ".repeat(depth);
            let mut first = true;
            for (name, declaration) in &namespace.types {
                if !std::mem::take(&mut first) {
                    output.push('\n');
                }
                comment(output, &declaration.docs, &indent);
                let body = declaration.body.replace('\n', &format!("\n{indent}"));
                let _ = writeln!(output, "{indent}export type {name} = {body};");
            }
            for (name, child) in &namespace.children {
                if !std::mem::take(&mut first) {
                    output.push('\n');
                }
                let _ = writeln!(output, "{indent}export namespace {name} {{");
                write(output, child, depth + 1);
                let _ = writeln!(output, "{indent}}}");
            }
        }

        let mut root = Namespace::default();
        for declaration in &self.declarations {
            let mut namespace = &mut root;
            for segment in declaration.namespace() {
                namespace = namespace.children.entry(segment).or_default();
            }
            namespace.types.insert(declaration.name(), declaration);
        }

        let mut output = String::new();
        write(&mut output, &root, 0);
        output
    }
}

/// Write a documentation comment, as `/** .. */`, when there is one.
pub(crate) fn comment(output: &mut String, docs: &str, indent: &str) {
    if docs.trim().is_empty() {
        return;
    }
    let _ = writeln!(output, "{indent}/**");
    for line in docs.trim().lines() {
        let line = line.strip_prefix(' ').unwrap_or(line).trim_end();
        let _ = writeln!(output, "{indent} *{}{line}", if line.is_empty() { "" } else { " " });
    }
    let _ = writeln!(output, "{indent} */");
}

/// A field of a struct with named fields.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct __Field {
    /// The field's name in Rust, or nothing for a field that Serde adds, such as a tag.
    pub rust: String,
    /// The field's name in JSON.
    pub name: String,
    pub ty: String,
    pub optional: bool,
    pub docs: String,
}

/// What a handler argument tells `wayfinder:generate` about its route, registered by the macro
/// of the argument's type.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Argument {
    pub type_id: fn() -> TypeId,
    pub describe: fn(&mut Types) -> __Role,
}

#[doc(hidden)]
#[derive(Debug)]
pub enum __Role {
    /// A model that a route parameter names, such as the post in `/posts/{post}`.
    Binding {
        parameter: &'static str,
        /// The JSON name of the field that the parameter holds by default.
        key: &'static str,
        fields: Vec<__Field>,
    },
    /// The request body.
    Body(String),
    /// The query string.
    Query(String),
    /// The route parameters, from `Params<T>`.
    Params(Vec<__Field>),
}

inventory::collect!(__Argument);

/// A named type that `wayfinder:generate` declares whether or not a route uses it, such as a
/// model or an enum.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Declared {
    pub describe: fn(&mut Types) -> String,
}

inventory::collect!(__Declared);

#[doc(hidden)]
pub mod __private {
    use std::fmt::Write as _;
    use std::marker::PhantomData;

    use super::{__Field, TypeScript, Types};

    /// Describes a field's type when it implements [`TypeScript`], and as `unknown` otherwise.
    /// Call the methods on `&Probe<T>`: `Typed` takes `&self`, so method resolution prefers it to
    /// `Untyped`, which takes `&&self`.
    #[derive(Debug)]
    pub struct Probe<T>(PhantomData<T>);

    impl<T> Probe<T> {
        #[must_use]
        pub const fn new() -> Self {
            Self(PhantomData)
        }
    }

    impl<T> Default for Probe<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    pub trait Typed {
        fn __typescript(&self, types: &mut Types) -> String;
        fn __fields(&self, types: &mut Types) -> Option<Vec<__Field>>;
    }

    impl<T: TypeScript> Typed for Probe<T> {
        fn __typescript(&self, types: &mut Types) -> String {
            T::typescript(types)
        }

        fn __fields(&self, types: &mut Types) -> Option<Vec<__Field>> {
            T::__fields(types)
        }
    }

    pub trait Untyped {
        fn __typescript(&self, types: &mut Types) -> String;
        fn __fields(&self, types: &mut Types) -> Option<Vec<__Field>>;
    }

    impl<T> Untyped for &Probe<T> {
        fn __typescript(&self, _: &mut Types) -> String {
            format!(
                "unknown /* `{}` doesn't implement `TypeScript` */",
                std::any::type_name::<T>()
            )
        }

        fn __fields(&self, _: &mut Types) -> Option<Vec<__Field>> {
            None
        }
    }

    /// An object type with the fields, one per line, then the types of flattened fields.
    #[must_use]
    pub fn object(fields: &[__Field], flattened: &[String]) -> String {
        let mut object = String::new();
        if !fields.is_empty() || flattened.is_empty() {
            object.push_str("{\n");
            for field in fields {
                super::comment(&mut object, &field.docs, "    ");
                let optional = if field.optional { "?" } else { "" };
                let ty = field.ty.replace('\n', "\n    ");
                let _ = writeln!(object, "    {}{optional}: {ty};", key(&field.name));
            }
            object.push('}');
        }
        for flattened in flattened {
            if !object.is_empty() {
                object.push_str(" & ");
            }
            object.push_str(flattened);
        }
        object
    }

    /// A union of the variants.
    #[must_use]
    pub fn union(variants: &[String]) -> String {
        match variants {
            [] => "never".to_owned(),
            variants => variants.join(" | "),
        }
    }

    /// A TypeScript string literal.
    #[must_use]
    pub fn literal(text: &str) -> String {
        serde_json::to_string(text).expect("strings serialize")
    }

    /// An object key, quoted unless it's an identifier.
    #[must_use]
    pub fn key(name: &str) -> String {
        let mut chars = name.chars();
        let identifier = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '$')
            && chars.all(|next| next.is_ascii_alphanumeric() || next == '_' || next == '$');
        if identifier { name.to_owned() } else { literal(name) }
    }

    /// Wrap a union in parentheses, so `T[]` applies to all of it.
    #[must_use]
    pub fn grouped(ty: String) -> String {
        if ty.contains(" | ") || ty.contains(" & ") {
            format!("({ty})")
        } else {
            ty
        }
    }
}

macro_rules! primitive {
    ($ty:literal: $($rust:ty),*) => {
        $(impl TypeScript for $rust {
            fn typescript(_: &mut Types) -> String {
                $ty.to_owned()
            }
        })*
    };
}

primitive!("boolean": bool);
primitive!("number": i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);
primitive!("string": char, String, &'static str, std::path::PathBuf, uuid::Uuid, ulid::Ulid);
primitive!(
    "string": jiff::Timestamp,
    jiff::Span,
    jiff::SignedDuration,
    jiff::civil::Date,
    jiff::civil::DateTime,
    jiff::civil::Time
);
primitive!("null": ());
primitive!("unknown": serde_json::Value);

impl<T: TypeScript> TypeScript for Option<T> {
    fn typescript(types: &mut Types) -> String {
        format!("{} | null", T::typescript(types))
    }
}

/// A `Sometimes` field is optional, as the derives write it, and holds `T` when present.
impl<T: TypeScript> TypeScript for crate::validation::Sometimes<T> {
    fn typescript(types: &mut Types) -> String {
        T::typescript(types)
    }
}

macro_rules! wrapper {
    ($($wrapper:ident),*) => {
        $(impl<T: TypeScript> TypeScript for $wrapper<T> {
            fn typescript(types: &mut Types) -> String {
                T::typescript(types)
            }

            fn __fields(types: &mut Types) -> Option<Vec<__Field>> {
                T::__fields(types)
            }
        })*
    };
}

wrapper!(Box, Arc, Rc);

macro_rules! list {
    ($($list:ty),*) => {
        $(impl<T: TypeScript> TypeScript for $list {
            fn typescript(types: &mut Types) -> String {
                format!("{}[]", __private::grouped(T::typescript(types)))
            }
        })*
    };
}

list!(Vec<T>, VecDeque<T>, HashSet<T>, BTreeSet<T>, indexmap::IndexSet<T>);

impl<T: TypeScript, const N: usize> TypeScript for [T; N] {
    fn typescript(types: &mut Types) -> String {
        format!("{}[]", __private::grouped(T::typescript(types)))
    }
}

macro_rules! map {
    ($($map:ty),*) => {
        $(impl<K: TypeScript, V: TypeScript> TypeScript for $map {
            fn typescript(types: &mut Types) -> String {
                // JSON objects have string keys, whatever the Rust key...
                let _ = K::typescript(types);
                format!("Record<string, {}>", V::typescript(types))
            }
        })*
    };
}

map!(HashMap<K, V>, BTreeMap<K, V>, indexmap::IndexMap<K, V>);

macro_rules! tuple {
    ($($name:ident),+) => {
        impl<$($name: TypeScript),+> TypeScript for ($($name,)+) {
            fn typescript(types: &mut Types) -> String {
                let items: Vec<String> = vec![$($name::typescript(types)),+];
                format!("[{}]", items.join(", "))
            }
        }
    };
}

tuple!(A);
tuple!(A, B);
tuple!(A, B, C);
tuple!(A, B, C, D);
tuple!(A, B, C, D, E);
tuple!(A, B, C, D, E, F);

#[cfg(test)]
mod tests {
    use super::*;

    struct Post;
    struct Status;
    struct Node;

    impl TypeScript for Post {
        fn typescript(types: &mut Types) -> String {
            types.declare::<Self>("app::models::Post", "A blog post.", |types| {
                let status = Status::typescript(types);
                __private::object(
                    &[__Field {
                        rust: "status".to_owned(),
                        name: "status".to_owned(),
                        ty: status,
                        optional: false,
                        docs: String::new(),
                    }],
                    &[],
                )
            })
        }
    }

    impl TypeScript for Status {
        fn typescript(types: &mut Types) -> String {
            types.declare_enum::<Self>(
                "app::enums::Status",
                "",
                &[
                    ("Draft", "\"draft\"".to_owned()),
                    ("Published", "\"published\"".to_owned()),
                ],
            )
        }
    }

    impl TypeScript for Node {
        fn typescript(types: &mut Types) -> String {
            types.declare::<Self>("app::Node", "", |types| {
                format!("{{ children: {}[] }}", Node::typescript(types))
            })
        }
    }

    #[test]
    fn declarations_render_in_nested_namespaces_sorted_by_path() {
        let mut types = Types::default();
        assert_eq!(
            <Vec<Option<Post>>>::typescript(&mut types),
            "(app.models.Post | null)[]"
        );
        assert_eq!(Node::typescript(&mut types), "app.Node");

        assert_eq!(
            types.render(),
            r#"export namespace app {
    export type Node = { children: app.Node[] };

    export namespace enums {
        export type Status = "draft" | "published";
    }

    export namespace models {
        /**
         * A blog post.
         */
        export type Post = {
            status: app.enums.Status;
        };
    }
}
"#
        );
    }
}

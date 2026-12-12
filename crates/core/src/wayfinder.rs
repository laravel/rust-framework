//! Descriptions of the data an application accepts and returns. Named types refer to one
//! declaration, even when they refer to each other.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

/// Describe a Rust type in terms of the values it sends or receives.
///
/// Derive `Wayfinder` for ordinary structs and enums. For a custom serializer, describe the
/// value it writes:
///
/// ```
/// use laravel::wayfinder::{Describe, Type, Types};
///
/// struct Cents(u64);
///
/// impl Describe for Cents {
///     fn describe(_: &mut Types) -> Type {
///         Type::Integer
///     }
/// }
/// ```
pub trait Describe: 'static {
    /// The shape of the value, registering any named types it refers to in `types`.
    fn describe(types: &mut Types) -> Type;
}

/// A value on the wire. A field's optionality is independent of whether its value may be null.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    /// A JSON boolean.
    Boolean,
    /// A whole number.
    Integer,
    /// A number that may have a fractional part.
    Number,
    /// A string.
    String,
    /// One specific string, such as the tag of an enum variant.
    Literal(&'static str),
    /// Only `null`.
    Null,
    /// A value or `null`.
    Nullable(Box<Self>),
    /// An array of values of the same type.
    Array(Box<Self>),
    /// An array with a type for each position.
    Tuple(Vec<Self>),
    /// An object with arbitrary string keys.
    Map(Box<Self>),
    /// An object with named fields.
    Object(Vec<Field>),
    /// A unit enum's Rust names and serialized values.
    Enum(Vec<(&'static str, &'static str)>),
    /// A value matching at least one of the alternatives.
    Union(Vec<Self>),
    /// A value matching every description, such as an object with flattened fields.
    Intersection(Vec<Self>),
    /// A named declaration in the same registry.
    Reference(TypeId),
    /// A value whose representation the application hasn't described.
    Unknown,
}

/// A field of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The Rust field, or an empty string for a synthetic field such as a tag.
    pub rust: &'static str,
    /// The name on the wire.
    pub name: &'static str,
    /// The type when the field is present.
    pub ty: Type,
    /// Whether the field may be absent.
    pub optional: bool,
    /// Documentation from the field.
    pub docs: &'static str,
}

impl Field {
    /// A required field without a corresponding Rust field, such as an enum tag.
    #[must_use]
    pub const fn required(name: &'static str, ty: Type) -> Self {
        Self {
            rust: "",
            name,
            ty,
            optional: false,
            docs: "",
        }
    }
}

/// The named types reached while describing an application.
#[derive(Debug, Default)]
pub struct Types(HashMap<TypeId, Declaration>);

/// A named type, including its module path and documentation.
#[derive(Debug)]
pub struct Declaration {
    /// The fully qualified name.
    pub path: &'static str,
    /// Documentation from the type.
    pub docs: &'static str,
    /// The shape of the value.
    pub body: Type,
}

impl Types {
    /// Declare `T` once. Register its name before describing its fields so recursive references
    /// resolve to the same declaration.
    pub fn declare<T: 'static>(
        &mut self,
        path: &'static str,
        docs: &'static str,
        body: impl FnOnce(&mut Self) -> Type,
    ) -> Type {
        let id = TypeId::of::<T>();
        if let std::collections::hash_map::Entry::Vacant(entry) = self.0.entry(id) {
            entry.insert(Declaration {
                path,
                docs,
                body: Type::Unknown,
            });
            let body = body(self);
            self.0.insert(id, Declaration { path, docs, body });
        }
        Type::Reference(id)
    }

    /// Include each named type that a macro registered, even when no route refers to it.
    pub fn declare_all(&mut self) {
        for declared in inventory::iter::<__Declared> {
            (declared.describe)(self);
        }
    }

    /// The named types in this description.
    pub fn declarations(&self) -> impl Iterator<Item = &Declaration> {
        self.0.values()
    }

    /// Resolve a named reference in this description.
    #[must_use]
    pub fn get(&self, id: TypeId) -> Option<&Declaration> {
        self.0.get(&id)
    }

    /// The fields of an inline or named object.
    #[must_use]
    pub fn fields<'a>(&'a self, ty: &'a Type) -> Option<&'a [Field]> {
        let body = match ty {
            Type::Reference(id) => &self.get(*id)?.body,
            other => other,
        };
        match body {
            Type::Object(fields) => Some(fields),
            _ => None,
        }
    }
}

/// What a handler argument tells `wayfinder:generate` about its route, registered by the macro
/// of the argument's type.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Argument {
    pub extractors: fn() -> &'static [TypeId],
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
        model: Type,
    },
    /// The query string.
    Query(Type),
    Input(Type),
    /// The route parameters, from `Params<T>`.
    Params(Type),
}

inventory::collect!(__Argument);

/// A named type that `wayfinder:generate` declares whether or not a route uses it, such as a
/// model or an enum.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Declared {
    pub describe: fn(&mut Types) -> Type,
}

inventory::collect!(__Declared);

/// The type marked `#[wayfinder(shared)]`, which the Inertia middleware shares with every page.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Shared {
    pub path: &'static str,
    pub describe: fn(&mut Types) -> Type,
}

inventory::collect!(__Shared);

/// An event that broadcasts the payload its `pub` fields make, by the name it broadcasts as.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Event {
    pub name: &'static str,
    pub path: &'static str,
    pub describe: fn(&mut Types) -> Type,
}

inventory::collect!(__Event);

/// A handler that `#[laravel::wayfinder(ignore)]` leaves out of `wayfinder:generate`, by its path,
/// such as `app::handlers::webhooks::stripe`.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Ignored {
    pub handler: &'static str,
}

inventory::collect!(__Ignored);

#[doc(hidden)]
pub mod __private {
    use std::marker::PhantomData;

    use super::{Describe, Type, Types};

    /// Describes a field's type when it implements [`Describe`], and as `unknown` otherwise.
    /// Calling on `&Probe<T>` prefers its implementation over borrowing again for `&&Probe<T>`.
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

    pub trait Inspect {
        fn describe(self, types: &mut Types) -> Type;
    }

    impl<T: Describe> Inspect for &Probe<T> {
        fn describe(self, types: &mut Types) -> Type {
            T::describe(types)
        }
    }

    impl<T> Inspect for &&Probe<T> {
        fn describe(self, _: &mut Types) -> Type {
            Type::Unknown
        }
    }
}

macro_rules! primitive {
    ($ty:ident: $($rust:ty),*) => {
        $(impl Describe for $rust {
            fn describe(_: &mut Types) -> Type {
                Type::$ty
            }
        })*
    };
}

primitive!(Boolean: bool);
primitive!(Integer: i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);
primitive!(Number: f32, f64);
primitive!(String: char, String, &'static str, std::path::PathBuf, uuid::Uuid, ulid::Ulid);
primitive!(
    String: jiff::Timestamp,
    jiff::Span,
    jiff::SignedDuration,
    jiff::civil::Date,
    jiff::civil::DateTime,
    jiff::civil::Time
);
primitive!(Null: ());
primitive!(Unknown: serde_json::Value);

impl<T: Describe> Describe for Option<T> {
    fn describe(types: &mut Types) -> Type {
        Type::Nullable(Box::new(T::describe(types)))
    }
}

/// A `Sometimes` field is optional, as the derives write it, and holds `T` when present.
impl<T: Describe> Describe for crate::validation::Sometimes<T> {
    fn describe(types: &mut Types) -> Type {
        T::describe(types)
    }
}

macro_rules! wrapper {
    ($($wrapper:ident),*) => {
        $(impl<T: Describe> Describe for $wrapper<T> {
            fn describe(types: &mut Types) -> Type {
                T::describe(types)
            }

        })*
    };
}

wrapper!(Box, Arc, Rc);

macro_rules! list {
    ($($list:ty),*) => {
        $(impl<T: Describe> Describe for $list {
            fn describe(types: &mut Types) -> Type {
                Type::Array(Box::new(T::describe(types)))
            }
        })*
    };
}

list!(
    &'static [T],
    Vec<T>,
    VecDeque<T>,
    HashSet<T>,
    BTreeSet<T>,
    indexmap::IndexSet<T>
);

impl<T: Describe, const N: usize> Describe for [T; N] {
    fn describe(types: &mut Types) -> Type {
        Type::Array(Box::new(T::describe(types)))
    }
}

macro_rules! map {
    ($($map:ty),*) => {
        $(impl<K: 'static, V: Describe> Describe for $map {
            fn describe(types: &mut Types) -> Type {
                Type::Map(Box::new(V::describe(types)))
            }
        })*
    };
}

map!(HashMap<K, V>, BTreeMap<K, V>, indexmap::IndexMap<K, V>);

macro_rules! tuple {
    ($($name:ident),+) => {
        impl<$($name: Describe),+> Describe for ($($name,)+) {
            fn describe(types: &mut Types) -> Type {
                Type::Tuple(vec![$($name::describe(types)),+])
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

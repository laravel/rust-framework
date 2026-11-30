//! `laravel::validation`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::future::Future;
use std::num::{Saturating, Wrapping};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};

use axum::body::Body;
use axum::extract::FromRequest;

use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::http::Request;
pub use crate::http::input::{InputObject, InputValue};

pub(crate) mod invalid_input;
#[doc(inline)]
pub use crate::__invalid as invalid;
pub use invalid_input::InvalidInput;

mod validation_error;
pub use validation_error::ValidationError;

mod addresses;
#[doc(hidden)]
pub use addresses::valid_email;
mod canonical;
mod collections;
mod passwords;
pub use laravel_core::validation::Sometimes;
pub use passwords::PasswordRule;
mod dates;
mod files;
#[doc(hidden)]
pub mod messages;
mod numeric;
pub use numeric::Number;
mod presence;
mod query;
pub use query::{Lenient, Query, QueryInput};
mod request;
mod responses;
mod rules;
mod text;
#[doc(hidden)]
pub mod typed;
pub use messages::Message;
use messages::Presentation;
/// The [regex](https://docs.rs/regex) crate that [`Rule::regex`] uses. Use it to compile a pattern
/// yourself and pass it to `Rule::from`, or to name the error type that `Rule::regex` returns.
pub use regex;
#[doc(hidden)]
pub use rules::DatabaseRule;
pub use rules::{Rule, RuleValue};

mod rule_error;
pub use rule_error::RuleError;

/// How a typed field's submitted values decode, so comparison and membership rules match the
/// values the handler receives rather than raw JSON or form spellings.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueKind {
    #[default]
    Raw,
    Numeric,
    F32,
    F64,
    Bool,
    Uuid,
    Ulid,
    Ip,
    SocketAddr,
    Timestamp,
    Date,
    DateTime,
    Time,
    ZonedDateTime,
    Path,
    SignedDuration,
    Duration,
}

#[doc(hidden)]
#[derive(Debug)]
pub enum Schema {
    /// A struct with named fields and their validation rules.
    Object(Rules),
    /// A list whose every item matches the inner schema.
    List(Box<Self>),
    /// A set whose distinct items match the inner schema.
    Set(Box<Self>),
    /// A map whose keys normalize by `ValueKind` and whose every entry value matches the inner schema.
    Map(ValueKind, Box<Self>),
    /// A tuple whose positional elements match their corresponding schemas.
    Tuple(Vec<Self>),
    /// A nullable wrapper (`Option<T>`) around an inner schema.
    Nullable(Box<Self>),
    /// Item-level rules followed by an inner schema (such as `each(required)` on `Vec<LineItem>`).
    And(Vec<Rule>, Box<Self>),
    /// Leaf value rules (such as from `each(rule, ...)` or `Rules::each_value`).
    Values(Vec<Rule>),
    /// A typed leaf carrying only its canonical [`ValueKind`] for equality and hashing.
    Value(ValueKind),
    /// A [`Password`](crate::hash::Password) leaf, scrubbed from old input and limited to 72 bytes.
    Password,
}

impl Schema {
    /// Wraps `inner` in [`Schema::Nullable`], collapsing redundant nested `Nullable` layers.
    #[must_use]
    pub fn nullable(inner: Self) -> Self {
        match inner {
            Self::Nullable(_) => inner,
            other => Self::Nullable(Box::new(other)),
        }
    }
}

#[doc(hidden)]
pub mod __private {
    //! How the derive applies a field type's own rules when the type implements `Validate`, and
    //! detects typed numeric/boolean fields for comparison and membership parity. The derive calls
    //! `(&Children::<T>::NEW).schema(..)` and `(&KindOf::<T>::NEW).apply(..)`: method lookup tries
    //! `T` before `&T`, so the specialized impl wins when it exists and the fallback leaves the
    //! rules unchanged for any other type...

    use std::borrow::Cow;
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
    use std::ffi::{OsStr, OsString};
    use std::marker::PhantomData;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    use std::num::{
        NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8, NonZeroU16, NonZeroU32,
        NonZeroU64, NonZeroU128, NonZeroUsize, Saturating, Wrapping,
    };
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{
        AtomicBool, AtomicI8, AtomicI16, AtomicI32, AtomicIsize, AtomicU8, AtomicU16, AtomicU32, AtomicUsize,
    };
    #[cfg(target_has_atomic = "64")]
    use std::sync::atomic::{AtomicI64, AtomicU64};
    use std::sync::{Arc, Mutex, RwLock};

    use indexmap::{IndexMap, IndexSet};

    use super::{InputValue, Rules, Schema, Validate, ValueKind};

    /// The serde crate that `#[laravel::input]` derives `Deserialize` from.
    pub use serde;

    /// A `contains(..)` argument, as JSON...
    pub fn value(value: impl Into<super::RuleValue>) -> serde_json::Value {
        value.into().into_json()
    }

    #[derive(Debug)]
    pub struct Children<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> Children<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait ValidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn element_schema(&self) -> Option<Schema>;
    }

    impl<T: Validate + ?Sized> ValidatedChildren for Children<T> {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.nested::<T>(name)
        }

        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.each::<T>(name)
        }

        fn element_schema(&self) -> Option<Schema> {
            Some(T::__schema())
        }
    }

    pub trait UnvalidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn element_schema(&self) -> Option<Schema> {
            None
        }
    }

    impl<T: ?Sized> UnvalidatedChildren for &Children<T> {
        fn schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }

        fn each_schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }
    }

    #[derive(Debug)]
    pub struct KindOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> KindOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait KnownValueKind {
        const VALUE: ValueKind;
        const ITEM: ValueKind = ValueKind::Raw;

        fn value_schema() -> Option<Schema> {
            Some(Schema::Value(Self::VALUE))
        }
    }

    macro_rules! numeric_kind {
        ($($kind:ty),+ $(,)?) => {
            $(
                impl KnownValueKind for $kind {
                    const VALUE: ValueKind = ValueKind::Numeric;
                }
            )+
        };
    }

    numeric_kind!(
        i8,
        i16,
        i32,
        i64,
        i128,
        isize,
        u8,
        u16,
        u32,
        u64,
        u128,
        usize,
        NonZeroI8,
        NonZeroI16,
        NonZeroI32,
        NonZeroI64,
        NonZeroI128,
        NonZeroIsize,
        NonZeroU8,
        NonZeroU16,
        NonZeroU32,
        NonZeroU64,
        NonZeroU128,
        NonZeroUsize,
        AtomicI8,
        AtomicI16,
        AtomicI32,
        AtomicIsize,
        AtomicU8,
        AtomicU16,
        AtomicU32,
        AtomicUsize,
        crate::numeric::Decimal,
    );

    #[cfg(target_has_atomic = "64")]
    numeric_kind!(AtomicI64, AtomicU64);

    impl KnownValueKind for f32 {
        const VALUE: ValueKind = ValueKind::F32;
    }

    impl KnownValueKind for f64 {
        const VALUE: ValueKind = ValueKind::F64;
    }

    impl KnownValueKind for bool {
        const VALUE: ValueKind = ValueKind::Bool;
    }

    impl KnownValueKind for AtomicBool {
        const VALUE: ValueKind = ValueKind::Bool;
    }

    impl KnownValueKind for uuid::Uuid {
        const VALUE: ValueKind = ValueKind::Uuid;
    }

    impl KnownValueKind for ulid::Ulid {
        const VALUE: ValueKind = ValueKind::Ulid;
    }

    impl KnownValueKind for IpAddr {
        const VALUE: ValueKind = ValueKind::Ip;
    }

    impl KnownValueKind for Ipv4Addr {
        const VALUE: ValueKind = ValueKind::Ip;
    }

    impl KnownValueKind for Ipv6Addr {
        const VALUE: ValueKind = ValueKind::Ip;
    }

    impl KnownValueKind for SocketAddr {
        const VALUE: ValueKind = ValueKind::SocketAddr;
    }

    impl KnownValueKind for SocketAddrV4 {
        const VALUE: ValueKind = ValueKind::SocketAddr;
    }

    impl KnownValueKind for SocketAddrV6 {
        const VALUE: ValueKind = ValueKind::SocketAddr;
    }

    impl KnownValueKind for jiff::Timestamp {
        const VALUE: ValueKind = ValueKind::Timestamp;
    }

    impl KnownValueKind for jiff::civil::Date {
        const VALUE: ValueKind = ValueKind::Date;
    }

    impl KnownValueKind for jiff::civil::DateTime {
        const VALUE: ValueKind = ValueKind::DateTime;
    }

    impl KnownValueKind for jiff::civil::Time {
        const VALUE: ValueKind = ValueKind::Time;
    }

    impl KnownValueKind for jiff::ZonedDateTime {
        const VALUE: ValueKind = ValueKind::ZonedDateTime;
    }

    impl KnownValueKind for PathBuf {
        const VALUE: ValueKind = ValueKind::Path;
    }

    impl KnownValueKind for Path {
        const VALUE: ValueKind = ValueKind::Path;
    }

    impl KnownValueKind for jiff::SignedDuration {
        const VALUE: ValueKind = ValueKind::SignedDuration;
    }

    impl KnownValueKind for std::time::Duration {
        const VALUE: ValueKind = ValueKind::Duration;
    }

    impl KnownValueKind for crate::time::ExactDuration {
        const VALUE: ValueKind = ValueKind::Duration;
    }

    macro_rules! raw_kind {
        ($($kind:ty),+ $(,)?) => {
            $(
                impl KnownValueKind for $kind {
                    const VALUE: ValueKind = ValueKind::Raw;
                }
            )+
        };
    }

    raw_kind!(
        String,
        str,
        char,
        OsString,
        OsStr,
        serde_json::Value,
        crate::http::UploadedFile,
        (),
    );

    impl KnownValueKind for crate::hash::Password {
        const VALUE: ValueKind = ValueKind::Raw;

        fn value_schema() -> Option<Schema> {
            Some(Schema::Password)
        }
    }

    impl<T: KnownValueKind> KnownValueKind for Option<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(Schema::nullable)
        }
    }

    macro_rules! wrapper_value_kind {
        ($($wrapper:ident),+ $(,)?) => {
            $(
                impl<T: KnownValueKind + ?Sized> KnownValueKind for $wrapper<T> {
                    const VALUE: ValueKind = T::VALUE;
                    const ITEM: ValueKind = T::ITEM;

                    fn value_schema() -> Option<Schema> {
                        T::value_schema()
                    }
                }
            )+
        };
    }

    wrapper_value_kind!(Box, Arc, Rc, Cell, RefCell, Mutex, RwLock);

    impl<T: KnownValueKind> KnownValueKind for Wrapping<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;

        fn value_schema() -> Option<Schema> {
            T::value_schema()
        }
    }

    impl<T: KnownValueKind> KnownValueKind for Saturating<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;

        fn value_schema() -> Option<Schema> {
            T::value_schema()
        }
    }

    impl<T: KnownValueKind + ToOwned + ?Sized> KnownValueKind for Cow<'_, T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;

        fn value_schema() -> Option<Schema> {
            T::value_schema()
        }
    }

    impl<T: KnownValueKind> KnownValueKind for super::Sometimes<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;

        fn value_schema() -> Option<Schema> {
            T::value_schema()
        }
    }

    impl<T: KnownValueKind> KnownValueKind for [T] {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind, const N: usize> KnownValueKind for [T; N] {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind> KnownValueKind for Vec<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind> KnownValueKind for VecDeque<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind> KnownValueKind for LinkedList<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind, S> KnownValueKind for HashSet<T, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::Set(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind> KnownValueKind for BTreeSet<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::Set(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind, S> KnownValueKind for IndexSet<T, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::Set(Box::new(inner)))
        }
    }

    impl<T: KnownValueKind> KnownValueKind for BinaryHeap<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;

        fn value_schema() -> Option<Schema> {
            T::value_schema().map(|inner| Schema::List(Box::new(inner)))
        }
    }

    impl<K: KnownValueKind, V: KnownValueKind, S> KnownValueKind for HashMap<K, V, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;

        fn value_schema() -> Option<Schema> {
            V::value_schema().map(|inner| Schema::Map(K::VALUE, Box::new(inner)))
        }
    }

    impl<K: KnownValueKind, V: KnownValueKind> KnownValueKind for BTreeMap<K, V> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;

        fn value_schema() -> Option<Schema> {
            V::value_schema().map(|inner| Schema::Map(K::VALUE, Box::new(inner)))
        }
    }

    impl<K: KnownValueKind, V: KnownValueKind, S> KnownValueKind for IndexMap<K, V, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;

        fn value_schema() -> Option<Schema> {
            V::value_schema().map(|inner| Schema::Map(K::VALUE, Box::new(inner)))
        }
    }

    macro_rules! tuple_value_kind {
        ($($element:ident),+ $(,)?) => {
            impl<$($element: KnownValueKind),+> KnownValueKind for ($($element,)+) {
                const VALUE: ValueKind = ValueKind::Raw;

                fn value_schema() -> Option<Schema> {
                    Some(Schema::Tuple(vec![
                        $($element::value_schema().unwrap_or(Schema::Value($element::VALUE))),+
                    ]))
                }
            }
        };
    }

    tuple_value_kind!(T0);
    tuple_value_kind!(T0, T1);
    tuple_value_kind!(T0, T1, T2);
    tuple_value_kind!(T0, T1, T2, T3);
    tuple_value_kind!(T0, T1, T2, T3, T4);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6, T7);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6, T7, T8);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
    tuple_value_kind!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);

    pub trait TypedKind {
        fn apply(&self, rules: Rules, name: &'static str) -> Rules;
        fn apply_each_item(&self, rules: Rules, name: &'static str) -> Rules;
        fn value_kind(&self) -> ValueKind;
        fn value_schema(&self) -> Option<Schema>;
    }

    impl<T: KnownValueKind + ?Sized> TypedKind for KindOf<T> {
        fn apply(&self, mut rules: Rules, name: &'static str) -> Rules {
            let definition = rules.0.entry(name.to_owned()).or_default();
            definition.value_kind = T::VALUE;
            definition.item_kind = T::ITEM;
            definition.value_schema = Some(T::value_schema);
            rules
        }

        fn apply_each_item(&self, mut rules: Rules, name: &'static str) -> Rules {
            let definition = rules.0.entry(name.to_owned()).or_default();
            definition.each_item_kind = T::ITEM;
            rules
        }

        fn value_kind(&self) -> ValueKind {
            T::VALUE
        }

        fn value_schema(&self) -> Option<Schema> {
            T::value_schema()
        }
    }

    pub trait RawKind {
        fn apply(&self, rules: Rules, name: &'static str) -> Rules;
        fn apply_each_item(&self, rules: Rules, name: &'static str) -> Rules;
        fn value_kind(&self) -> ValueKind;
        fn value_schema(&self) -> Option<Schema>;
    }

    impl<T: ?Sized> RawKind for &KindOf<T> {
        fn apply(&self, mut rules: Rules, name: &'static str) -> Rules {
            let value_kind = value_kind_from_type::<T>();
            let item_kind = item_kind_from_type::<T>();
            let has_schema = schema_from_type_name(std::any::type_name::<T>()).is_some();
            if value_kind != ValueKind::Raw || item_kind != ValueKind::Raw || has_schema {
                let definition = rules.0.entry(name.to_owned()).or_default();
                if value_kind != ValueKind::Raw {
                    definition.value_kind = value_kind;
                }
                if item_kind != ValueKind::Raw {
                    definition.item_kind = item_kind;
                }
                if has_schema && definition.value_schema.is_none() {
                    definition.value_schema = Some(schema_for_type::<T>);
                }
            }
            rules
        }

        fn apply_each_item(&self, mut rules: Rules, name: &'static str) -> Rules {
            let item_kind = item_kind_from_type::<T>();
            if item_kind != ValueKind::Raw {
                rules.0.entry(name.to_owned()).or_default().each_item_kind = item_kind;
            }
            rules
        }

        fn value_kind(&self) -> ValueKind {
            value_kind_from_type::<T>()
        }

        fn value_schema(&self) -> Option<Schema> {
            schema_for_type::<T>()
        }
    }

    fn schema_for_type<T: ?Sized>() -> Option<Schema> {
        schema_from_type_name(std::any::type_name::<T>())
    }

    fn slice_or_array_elem(name: &str) -> Option<&str> {
        let inner = name.strip_prefix('[')?.strip_suffix(']')?;
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        for (index, ch) in inner.char_indices() {
            match ch {
                '<' => angle += 1,
                '>' => angle = angle.saturating_sub(1),
                '(' => paren += 1,
                ')' => paren = paren.saturating_sub(1),
                '[' => bracket += 1,
                ']' => bracket = bracket.saturating_sub(1),
                ';' if angle == 0 && paren == 0 && bracket == 0 => {
                    return Some(inner[..index].trim());
                }
                _ => {}
            }
        }
        Some(inner.trim())
    }

    fn leaf_or_schema_from_type_name(name: &str) -> Schema {
        schema_from_type_name(name).unwrap_or(Schema::Value(ValueKind::Raw))
    }

    /// Reconstructs nested structural schemas (`Map`, `Set`, `List`, `Tuple`, `Nullable`,
    /// `Password`, and typed leaves) from `std::any::type_name::<T>()`, so type aliases over
    /// containers holding plain user enums keep their full validation and comparison semantics.
    pub(super) fn schema_from_type_name(name: &str) -> Option<Schema> {
        let mut name = name.trim();
        loop {
            if let Some(inner) = name.strip_prefix("&mut ") {
                name = inner.trim();
                continue;
            }
            if let Some(inner) = name.strip_prefix('&') {
                name = inner.trim();
                continue;
            }
            if let Some(args) = unwrap_generic(name, std::any::type_name::<Option<()>>()) {
                return schema_from_type_name(args).map(Schema::nullable);
            }
            if let Some(args) = unwrap_generic(name, std::any::type_name::<Box<()>>())
                .or_else(|| unwrap_generic(name, std::any::type_name::<Arc<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Rc<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Cell<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<RefCell<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Mutex<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<RwLock<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Wrapping<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Saturating<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Cow<'static, ()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<super::Sometimes<()>>()))
                && let Some(first_type) = split_top_level_args(args)
                    .into_iter()
                    .find(|arg| !arg.starts_with('\''))
            {
                name = first_type;
                continue;
            }
            break;
        }

        if let Some(elem) = slice_or_array_elem(name) {
            return Some(Schema::List(Box::new(leaf_or_schema_from_type_name(elem))));
        }

        if let Some(inner) = name.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            let parts = split_top_level_args(inner);
            if !parts.is_empty() {
                return Some(Schema::Tuple(
                    parts.into_iter().map(leaf_or_schema_from_type_name).collect(),
                ));
            }
            return None;
        }

        if let Some(args) = unwrap_generic(name, std::any::type_name::<Vec<()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<VecDeque<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<LinkedList<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<BinaryHeap<()>>()))
            && let Some(elem) = split_top_level_args(args).first()
        {
            return Some(Schema::List(Box::new(leaf_or_schema_from_type_name(elem))));
        }

        if let Some(args) = unwrap_generic(name, std::any::type_name::<HashSet<()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<BTreeSet<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<IndexSet<()>>()))
            && let Some(elem) = split_top_level_args(args).first()
        {
            return Some(Schema::Set(Box::new(leaf_or_schema_from_type_name(elem))));
        }

        if let Some(args) = unwrap_generic(name, std::any::type_name::<HashMap<(), ()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<BTreeMap<(), ()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<IndexMap<(), ()>>()))
        {
            let parts = split_top_level_args(args);
            if let (Some(key), Some(value)) = (parts.first(), parts.get(1)) {
                return Some(Schema::Map(
                    value_kind_from_name(key),
                    Box::new(leaf_or_schema_from_type_name(value)),
                ));
            }
        }

        if name == std::any::type_name::<crate::hash::Password>() {
            return Some(Schema::Password);
        }

        let kind = value_kind_from_name(name);
        (kind != ValueKind::Raw).then_some(Schema::Value(kind))
    }

    fn generic_prefix(example: &str) -> Option<&str> {
        let open = example.find('<')?;
        Some(&example[..=open])
    }

    fn unwrap_generic<'a>(name: &'a str, example: &str) -> Option<&'a str> {
        let prefix = generic_prefix(example)?;
        name.strip_prefix(prefix)?.strip_suffix('>')
    }

    fn split_top_level_args(args: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut start = 0usize;
        for (index, ch) in args.char_indices() {
            match ch {
                '<' => angle += 1,
                '>' => angle = angle.saturating_sub(1),
                '(' => paren += 1,
                ')' => paren = paren.saturating_sub(1),
                '[' => bracket += 1,
                ']' => bracket = bracket.saturating_sub(1),
                ',' if angle == 0 && paren == 0 && bracket == 0 => {
                    parts.push(args[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
        let tail = args[start..].trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
        parts
    }

    fn peel_type_wrappers(mut name: &str) -> &str {
        loop {
            name = name.trim();
            if let Some(inner) = name.strip_prefix("&mut ") {
                name = inner;
                continue;
            }
            if let Some(inner) = name.strip_prefix('&') {
                name = inner;
                continue;
            }
            if let Some(args) = unwrap_generic(name, std::any::type_name::<Option<()>>())
                .or_else(|| unwrap_generic(name, std::any::type_name::<Box<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Arc<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Rc<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Cell<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<RefCell<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Mutex<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<RwLock<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Wrapping<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Saturating<()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<Cow<'static, ()>>()))
                .or_else(|| unwrap_generic(name, std::any::type_name::<super::Sometimes<()>>()))
                && let Some(first_type) = split_top_level_args(args)
                    .into_iter()
                    .find(|arg| !arg.starts_with('\''))
            {
                name = first_type;
                continue;
            }
            return name;
        }
    }

    fn value_kind_from_name(name: &str) -> ValueKind {
        let name = peel_type_wrappers(name);
        if matches!(
            name,
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize"
        ) || name == std::any::type_name::<NonZeroI8>()
            || name == std::any::type_name::<NonZeroI16>()
            || name == std::any::type_name::<NonZeroI32>()
            || name == std::any::type_name::<NonZeroI64>()
            || name == std::any::type_name::<NonZeroI128>()
            || name == std::any::type_name::<NonZeroIsize>()
            || name == std::any::type_name::<NonZeroU8>()
            || name == std::any::type_name::<NonZeroU16>()
            || name == std::any::type_name::<NonZeroU32>()
            || name == std::any::type_name::<NonZeroU64>()
            || name == std::any::type_name::<NonZeroU128>()
            || name == std::any::type_name::<NonZeroUsize>()
            || name == std::any::type_name::<AtomicI8>()
            || name == std::any::type_name::<AtomicI16>()
            || name == std::any::type_name::<AtomicI32>()
            || name == std::any::type_name::<AtomicIsize>()
            || name == std::any::type_name::<AtomicU8>()
            || name == std::any::type_name::<AtomicU16>()
            || name == std::any::type_name::<AtomicU32>()
            || name == std::any::type_name::<AtomicUsize>()
            || name == std::any::type_name::<crate::numeric::Decimal>()
            || name == crate::numeric::bigdecimal_type_name()
        {
            return ValueKind::Numeric;
        }
        #[cfg(target_has_atomic = "64")]
        if name == std::any::type_name::<AtomicI64>() || name == std::any::type_name::<AtomicU64>() {
            return ValueKind::Numeric;
        }
        if name == "f32" {
            return ValueKind::F32;
        }
        if name == "f64" {
            return ValueKind::F64;
        }
        if name == "bool" || name == std::any::type_name::<AtomicBool>() {
            return ValueKind::Bool;
        }
        if name == std::any::type_name::<uuid::Uuid>() {
            return ValueKind::Uuid;
        }
        if name == std::any::type_name::<ulid::Ulid>() {
            return ValueKind::Ulid;
        }
        if name == std::any::type_name::<IpAddr>()
            || name == std::any::type_name::<Ipv4Addr>()
            || name == std::any::type_name::<Ipv6Addr>()
        {
            return ValueKind::Ip;
        }
        if name == std::any::type_name::<SocketAddr>()
            || name == std::any::type_name::<SocketAddrV4>()
            || name == std::any::type_name::<SocketAddrV6>()
        {
            return ValueKind::SocketAddr;
        }
        if name == std::any::type_name::<jiff::Timestamp>() {
            return ValueKind::Timestamp;
        }
        if name == std::any::type_name::<jiff::civil::Date>() {
            return ValueKind::Date;
        }
        if name == std::any::type_name::<jiff::civil::DateTime>() {
            return ValueKind::DateTime;
        }
        if name == std::any::type_name::<jiff::civil::Time>() {
            return ValueKind::Time;
        }
        if name == std::any::type_name::<jiff::ZonedDateTime>() {
            return ValueKind::ZonedDateTime;
        }
        if name == std::any::type_name::<PathBuf>() || name == std::any::type_name::<Path>() {
            return ValueKind::Path;
        }
        if name == std::any::type_name::<jiff::SignedDuration>() {
            return ValueKind::SignedDuration;
        }
        if name == std::any::type_name::<std::time::Duration>()
            || name == std::any::type_name::<crate::time::ExactDuration>()
        {
            return ValueKind::Duration;
        }
        ValueKind::Raw
    }

    /// Resolves `T`'s canonical [`ValueKind`] at monomorphization time, so unconstrained generic
    /// type parameters keep their scalar canonicalization without extra trait bounds.
    pub(super) fn value_kind_from_type<T: ?Sized>() -> ValueKind {
        value_kind_from_name(std::any::type_name::<T>())
    }

    pub(super) fn map_key_kind_from_type<T: ?Sized>() -> ValueKind {
        let name = peel_type_wrappers(std::any::type_name::<T>());
        let args = unwrap_generic(name, std::any::type_name::<HashMap<(), ()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<BTreeMap<(), ()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<IndexMap<(), ()>>()));
        let Some(args) = args else {
            return ValueKind::Raw;
        };
        split_top_level_args(args)
            .first()
            .map_or(ValueKind::Raw, |key| value_kind_from_name(key))
    }

    fn item_kind_from_type<T: ?Sized>() -> ValueKind {
        let name = peel_type_wrappers(std::any::type_name::<T>());
        if let Some(elem) = slice_or_array_elem(name) {
            return value_kind_from_name(elem);
        }
        if let Some(args) = unwrap_generic(name, std::any::type_name::<Vec<()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<VecDeque<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<LinkedList<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<BinaryHeap<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<HashSet<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<BTreeSet<()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<IndexSet<()>>()))
        {
            return split_top_level_args(args)
                .first()
                .map_or(ValueKind::Raw, |item| value_kind_from_name(item));
        }
        if let Some(args) = unwrap_generic(name, std::any::type_name::<HashMap<(), ()>>())
            .or_else(|| unwrap_generic(name, std::any::type_name::<BTreeMap<(), ()>>()))
            .or_else(|| unwrap_generic(name, std::any::type_name::<IndexMap<(), ()>>()))
        {
            return split_top_level_args(args)
                .get(1)
                .map_or(ValueKind::Raw, |value| value_kind_from_name(value));
        }
        ValueKind::Raw
    }

    /// Attaches a derive-generated structural schema for a container field whose leaf types may
    /// include non-`KnownValueKind` enums or manually validated structs.
    pub fn set_value_schema(mut rules: Rules, name: &'static str, schema: fn() -> Option<Schema>) -> Rules {
        rules.0.entry(name.to_owned()).or_default().value_schema = Some(schema);
        rules
    }

    /// The outcome of materializing a field's serde default for validation.
    #[derive(Clone, Debug)]
    pub enum DefaultValue {
        /// A serialized default value (including `InputValue::Null` for `Sometimes::Present(None)`).
        Value(InputValue),
        /// An intentionally absent default (`Option::None` or `Sometimes::Missing`).
        Absent,
        /// A serde default whose type doesn't implement `serde::Serialize` or failed to serialize.
        Unserializable,
    }

    impl DefaultValue {
        pub(super) fn into_option(self) -> Option<InputValue> {
            match self {
                Self::Value(value) => Some(value),
                Self::Absent | Self::Unserializable => None,
            }
        }
    }

    /// Attaches a derive-generated serde default provider for a struct field.
    pub fn set_default_value(mut rules: Rules, name: &'static str, default_value: fn() -> DefaultValue) -> Rules {
        rules.0.entry(name.to_owned()).or_default().default_value = Some(default_value);
        rules
    }

    /// Autoref detector for deduplicating set collections (`HashSet`, `BTreeSet`, `IndexSet`),
    /// without requiring the element type to implement `KnownValueKind`.
    #[derive(Debug)]
    pub struct SetOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> SetOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait SetCollection {}

    impl<T, S> SetCollection for HashSet<T, S> {}
    impl<T> SetCollection for BTreeSet<T> {}
    impl<T, S> SetCollection for IndexSet<T, S> {}
    impl<T: SetCollection> SetCollection for Option<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for Box<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for Arc<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for Rc<T> {}
    impl<T: SetCollection + ToOwned + ?Sized> SetCollection for Cow<'_, T> {}
    impl<T: SetCollection> SetCollection for super::Sometimes<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for Cell<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for RefCell<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for Mutex<T> {}
    impl<T: SetCollection + ?Sized> SetCollection for RwLock<T> {}

    pub trait KnownSet {
        fn apply_set(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: SetCollection + ?Sized> KnownSet for SetOf<T> {
        fn apply_set(&self, mut rules: Rules, name: &'static str) -> Rules {
            rules.0.entry(name.to_owned()).or_default().deduplicates = true;
            rules
        }
    }

    pub trait NotSet {
        fn apply_set(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }
    }

    impl<T: ?Sized> NotSet for &SetOf<T> {}

    /// Autoref detector for typed map keys (`HashMap<K, V>`, `BTreeMap<K, V>`, `IndexMap<K, V>`),
    /// without requiring the value type `V` to implement `KnownValueKind`.
    #[derive(Debug)]
    pub struct MapKeyOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> MapKeyOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait TypedMapKey {
        const KEY: ValueKind;
    }

    impl<K: KnownValueKind, V, S> TypedMapKey for HashMap<K, V, S> {
        const KEY: ValueKind = K::VALUE;
    }

    impl<K: KnownValueKind, V> TypedMapKey for BTreeMap<K, V> {
        const KEY: ValueKind = K::VALUE;
    }

    impl<K: KnownValueKind, V, S> TypedMapKey for IndexMap<K, V, S> {
        const KEY: ValueKind = K::VALUE;
    }

    impl<T: TypedMapKey> TypedMapKey for Option<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for Box<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for Arc<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for Rc<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ToOwned + ?Sized> TypedMapKey for Cow<'_, T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey> TypedMapKey for super::Sometimes<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for Cell<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for RefCell<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for Mutex<T> {
        const KEY: ValueKind = T::KEY;
    }

    impl<T: TypedMapKey + ?Sized> TypedMapKey for RwLock<T> {
        const KEY: ValueKind = T::KEY;
    }

    pub trait KnownMapKey {
        fn apply_map_key(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: TypedMapKey + ?Sized> KnownMapKey for MapKeyOf<T> {
        fn apply_map_key(&self, mut rules: Rules, name: &'static str) -> Rules {
            rules.0.entry(name.to_owned()).or_default().key_kind = T::KEY;
            rules
        }
    }

    pub trait RawMapKey {
        fn apply_map_key(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: ?Sized> RawMapKey for &MapKeyOf<T> {
        fn apply_map_key(&self, mut rules: Rules, name: &'static str) -> Rules {
            let key_kind = map_key_kind_from_type::<T>();
            if key_kind != ValueKind::Raw {
                rules.0.entry(name.to_owned()).or_default().key_kind = key_kind;
            }
            rules
        }
    }

    /// Autoref helper that converts a field's default value into a [`DefaultValue`] when its type
    /// implements `serde::Serialize`, and reports [`DefaultValue::Unserializable`] otherwise.
    #[derive(Debug)]
    pub struct DefaultInput<'a, T: ?Sized>(pub &'a T);

    pub trait KnownDefaultInput {
        fn to_input_value(&self) -> Option<InputValue>;
        fn to_input_value_nullable(&self) -> Option<InputValue>;
        fn to_default_value(&self) -> DefaultValue;
        fn to_default_value_nullable(&self) -> DefaultValue;
    }

    impl<T: serde::Serialize + ?Sized> KnownDefaultInput for DefaultInput<'_, T> {
        fn to_input_value(&self) -> Option<InputValue> {
            self.to_default_value().into_option()
        }

        fn to_input_value_nullable(&self) -> Option<InputValue> {
            self.to_default_value_nullable().into_option()
        }

        fn to_default_value(&self) -> DefaultValue {
            match serde_json::to_value(self.0) {
                Ok(serde_json::Value::Null) => DefaultValue::Absent,
                Ok(value) => DefaultValue::Value(InputValue::from(value)),
                Err(_) => DefaultValue::Unserializable,
            }
        }

        fn to_default_value_nullable(&self) -> DefaultValue {
            match serde_json::to_value(self.0) {
                Ok(value) => DefaultValue::Value(InputValue::from(value)),
                Err(_) => DefaultValue::Unserializable,
            }
        }
    }

    pub trait UnknownDefaultInput {
        fn to_input_value(&self) -> Option<InputValue> {
            None
        }

        fn to_input_value_nullable(&self) -> Option<InputValue> {
            None
        }

        fn to_default_value(&self) -> DefaultValue {
            DefaultValue::Unserializable
        }

        fn to_default_value_nullable(&self) -> DefaultValue {
            DefaultValue::Unserializable
        }
    }

    impl<T: ?Sized> UnknownDefaultInput for &DefaultInput<'_, T> {}

    /// Autoref helper that materializes `T::default()` as a [`DefaultValue`] when `T` implements
    /// `Default + serde::Serialize`, and reports [`DefaultValue::Unserializable`] otherwise.
    #[derive(Debug)]
    pub struct DefaultValueOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> DefaultValueOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait KnownDefaultValue {
        fn default_input(&self) -> DefaultValue;
    }

    impl<T: Default + serde::Serialize> KnownDefaultValue for DefaultValueOf<T> {
        fn default_input(&self) -> DefaultValue {
            match serde_json::to_value(T::default()) {
                Ok(serde_json::Value::Null) => DefaultValue::Absent,
                Ok(value) => DefaultValue::Value(InputValue::from(value)),
                Err(_) => DefaultValue::Unserializable,
            }
        }
    }

    pub trait UnknownDefaultValue {
        fn default_input(&self) -> DefaultValue {
            DefaultValue::Unserializable
        }
    }

    impl<T: ?Sized> UnknownDefaultValue for &DefaultValueOf<T> {}

    /// Autoref helper that constructs `T::default()` for struct-level `#[serde(default)]` without
    /// adding a `Default` bound to `Validate`.
    #[derive(Debug)]
    pub struct StructDefaultOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> StructDefaultOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait KnownStructDefault<T> {
        fn make_default(&self) -> Option<T>;
    }

    impl<T: Default> KnownStructDefault<T> for StructDefaultOf<T> {
        fn make_default(&self) -> Option<T> {
            Some(T::default())
        }
    }

    pub trait UnknownStructDefault<T> {
        fn make_default(&self) -> Option<T> {
            None
        }
    }

    impl<T> UnknownStructDefault<T> for &StructDefaultOf<T> {}

    /// Required bound for defaulted query fields referenced by cross-field rules, so missing
    /// `serde::Serialize` fails at compile time instead of silently dropping the default value.
    #[diagnostic::on_unimplemented(
        message = "query field default of type `{Self}` must implement `serde::Serialize` when referenced by a cross-field validation rule",
        label = "`{Self}` does not implement `serde::Serialize`",
        note = "derive `serde::Serialize` on `{Self}` so `#[laravel::query]` can validate cross-field rules against its default value"
    )]
    pub trait QueryDefault: serde::Serialize {}

    impl<T: serde::Serialize + ?Sized> QueryDefault for T {}

    /// Parametric wrapper over [`QueryDefault`] so generated field navigators only enforce
    /// `serde::Serialize` when a `#[laravel::query]` cross-field rule references the defaulted field.
    pub trait QueryDefaultCheck<T: ?Sized> {}

    impl<T: QueryDefault + ?Sized> QueryDefaultCheck<T> for () {}

    pub fn serialize_query_default<T: QueryDefault + ?Sized>(value: &T) -> Option<InputValue> {
        match serde_json::to_value(value).ok()? {
            serde_json::Value::Null => None,
            value => Some(InputValue::from(value)),
        }
    }

    pub fn serialize_query_default_nullable<T: QueryDefault + ?Sized>(value: &T) -> Option<InputValue> {
        serde_json::to_value(value).ok().map(InputValue::from)
    }

    /// Collects serde-resolved input segments while walking a struct's typed field navigator.
    #[derive(Debug, Default)]
    pub struct FieldPath(Vec<&'static str>);

    impl FieldPath {
        pub const fn new() -> Self {
            Self(Vec::new())
        }

        pub fn push(&mut self, segment: &'static str) {
            self.0.push(segment);
        }

        pub fn finish(self) -> String {
            self.0.join(".")
        }
    }

    /// Typed cursor for a field of type `T`. `T` only needs [`ValidateFields`] when a rule steps
    /// into one of `T`'s own fields via [`next`](Self::next).
    #[derive(Debug)]
    pub struct FieldNav<T>(PhantomData<fn() -> T>);

    impl<T> FieldNav<T> {
        pub const NEW: Self = Self(PhantomData);

        pub fn next(self) -> T::Fields
        where
            T: ValidateFields,
        {
            T::fields()
        }
    }

    #[diagnostic::on_unimplemented(
        message = "cannot reference a nested field inside `{Self}`",
        label = "`{Self}` doesn't derive `Validate`",
        note = "mark `{Self}` with `#[laravel::input]` or `#[derive(Validate)]` to reference its fields in validation rules"
    )]
    pub trait ValidateFields {
        type Fields;

        fn fields() -> Self::Fields;
    }

    impl<T: ValidateFields> ValidateFields for Option<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Box<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Arc<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Rc<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Cell<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for RefCell<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Mutex<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for RwLock<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for Wrapping<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for Saturating<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ToOwned + ?Sized> ValidateFields for Cow<'_, T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for super::Sometimes<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }
}

/// The rules an input type declares, which run on the submitted values before decoding.
///
/// Derive this trait, or implement it by hand for rules or field paths that the derive can't
/// express. Rules see the submitted values, not serde defaults. To validate a request with the
/// type, also implement [`ValidatesRequest`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't declare validation rules",
    label = "`{Self}` doesn't implement `Validate`",
    note = "derive it with `#[derive(Deserialize, Validate)]`; scalar fields and lists use rules such as `#[validate(required)]` or `#[validate(each(required))]` instead of a bare `#[validate]`"
)]
pub trait Validate {
    /// Returns the input's rules, in declaration order. A parent type applies these rules to its
    /// nested fields, list fields, and map fields of this type.
    fn declared_rules() -> Rules;

    /// Returns the name of the form the input's errors belong to: `default`, unless the derive names
    /// another with `#[validate(form = "login")]`. Errors without a form name that a handler returns
    /// after validating the input, such as with [`invalid!`], belong to this form too.
    #[must_use]
    fn form() -> &'static str {
        "default"
    }

    /// The recursive validation schema of this type. Structs validate as `Schema::Object`, while
    /// container types (`Vec`, `Option`, `Box`, `Sometimes`, `HashMap`, `BTreeMap`, `IndexMap`)
    /// use their inner type's schema.
    #[doc(hidden)]
    fn __schema() -> Schema {
        Schema::Object(Self::declared_rules())
    }
}

macro_rules! wrapper_validate {
    ($($wrapper:ident),+ $(,)?) => {
        $(
            impl<T: Validate + ?Sized> Validate for $wrapper<T> {
                fn declared_rules() -> Rules {
                    T::declared_rules()
                }

                fn form() -> &'static str {
                    T::form()
                }

                fn __schema() -> Schema {
                    T::__schema()
                }
            }
        )+
    };
}

wrapper_validate!(Box, Arc, Rc, Cell, RefCell, Mutex, RwLock);

impl<T: Validate> Validate for Wrapping<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for Saturating<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate + ToOwned + ?Sized> Validate for Cow<'_, T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for Option<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::nullable(T::__schema())
    }
}

impl<T: Validate> Validate for Sometimes<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for [T] {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate, const N: usize> Validate for [T; N] {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for VecDeque<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for LinkedList<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate, S> Validate for HashSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Set(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for BTreeSet<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Set(Box::new(T::__schema()))
    }
}

impl<T: Validate, S> Validate for IndexSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Set(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for BinaryHeap<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<K, V: Validate, S> Validate for HashMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(__private::value_kind_from_type::<K>(), Box::new(V::__schema()))
    }
}

impl<K, V: Validate> Validate for BTreeMap<K, V> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(__private::value_kind_from_type::<K>(), Box::new(V::__schema()))
    }
}

impl<K, V: Validate, S> Validate for IndexMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(__private::value_kind_from_type::<K>(), Box::new(V::__schema()))
    }
}

macro_rules! tuple_validate {
    ($($element:ident),+ $(,)?) => {
        impl<$($element: Validate),+> Validate for ($($element,)+) {
            fn declared_rules() -> Rules {
                Rules::new()
            }

            fn __schema() -> Schema {
                Schema::Tuple(vec![$($element::__schema()),+])
            }
        }
    };
}

tuple_validate!(T0);
tuple_validate!(T0, T1);
tuple_validate!(T0, T1, T2);
tuple_validate!(T0, T1, T2, T3);
tuple_validate!(T0, T1, T2, T3, T4);
tuple_validate!(T0, T1, T2, T3, T4, T5);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6, T7);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6, T7, T8);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
tuple_validate!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);

impl Validate for crate::hash::Password {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Password
    }
}

/// An input type that a request may submit: who may submit it, and the rules to validate it with.
///
/// [`Valid`], [`ValidRequest`], and [`Request::validate`] require this trait. The derive implements
/// it from one of these attributes on the type:
///
/// - `#[validate(anyone)]` lets any request submit the input.
/// - `#[validate(authenticated)]` lets any logged-in user submit the input. A guest gets the same
///   response that [`Authenticate`](crate::auth::Authenticate) gives: a redirect to the login page,
///   or a `401`.
/// - `#[validate(authorize(PostPolicy::update, route("post")))]` calls a
///   [policy](crate::auth::policy) method with the records that the route parameters name.
///
/// [`authorize`](Self::authorize) runs first, and when it returns `false`, the request fails with a
/// `403`. Then [`rules`](Self::rules) receives the declared rules and returns the rules to validate
/// with.
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel::validation::{Rules, Validate, ValidatesRequest};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct UpdateTeam {
///     #[validate(required, max_length(255))]
///     name: String,
/// }
///
/// impl ValidatesRequest for UpdateTeam {
///     async fn authorize(request: &Request) -> laravel::Result<bool> {
///         Ok(request.bearer_token().is_some())
///     }
///
///     async fn rules(request: &Request, rules: Rules) -> laravel::Result<Rules> {
///         let reserved = request.route("team").unwrap_or_default().to_owned();
///
///         Ok(rules.field("name", [laravel::validation::Rule::not_one_of([reserved])]))
///     }
/// }
/// ```
///
/// A handler can't validate a type that doesn't implement this trait, so no input type skips
/// `authorize` by accident:
///
/// ```compile_fail
/// use laravel::validation::{Valid, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct Contact {
///     #[validate(required)]
///     message: String,
/// }
///
/// async fn store(Valid(contact): Valid<Contact>) -> String {
///     contact.message
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't say who may submit it",
    label = "`{Self}` doesn't implement `ValidatesRequest`",
    note = "implement `ValidatesRequest` for `{Self}` with `async fn authorize(request: &Request) -> laravel::Result<bool>`, or add `#[validate(authorize(PostPolicy::update))]` to check a policy, or `#[validate(authenticated)]` to let any logged-in user submit it, or `#[validate(anyone)]` to let anyone submit it"
)]
pub trait ValidatesRequest: Validate {
    /// Returns whether the request may submit this input. It runs before validation.
    ///
    /// # Errors
    ///
    /// Returns an error when the check can't run, such as when the user can't be loaded.
    fn authorize(request: &Request) -> impl Future<Output = crate::Result<bool>> + Send;

    /// Returns the rules to validate the request with, given the declared rules. The default
    /// implementation returns the declared rules unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error when the rules can't be built, such as when a database lookup fails.
    fn rules(request: &Request, rules: Rules) -> impl Future<Output = crate::Result<Rules>> + Send {
        let _ = request;
        async { Ok(rules) }
    }
}

/// A submitted field passed to a validation rule.
///
/// A field inside a list uses its submitted keys in its path, such as `users.2.name`. `input` holds
/// the whole input, so a rule can compare the field with other fields.
#[derive(Debug, Clone, Copy)]
pub struct Field<'a> {
    /// The field's dotted path, such as `address.city`.
    pub name: &'a str,
    /// The submitted value, or `None` when the input doesn't have the field.
    pub value: Option<&'a InputValue>,
    /// The complete input, including fields outside the current list or map entry.
    pub input: &'a InputObject,
    /// The object declaring this rule (same as `input` at the root), so sibling lookups never
    /// split ancestor map keys on `.`.
    object: &'a InputObject,
    /// This field's key in `object` (for `confirmed`: `{key}_confirmation`), if any.
    key: Option<&'a str>,
    /// The dotted path of `object`, empty at the root.
    scope: &'a str,
    rules: &'a Rules,
    presentation: &'a Presentation,
    request: Option<&'a Request>,
    message_override: Option<&'a str>,
    /// Whether the rule being checked is one the field's type implies, as for a `Uuid` field.
    from_type: bool,
    /// How this field's scalar values decode.
    value_kind: ValueKind,
    /// How this collection field's item values decode.
    item_kind: ValueKind,
    /// How this map field's keys decode, when the field is a typed map.
    key_kind: ValueKind,
    /// Whether this collection deduplicates submitted entries (`HashSet`, `BTreeSet`, `IndexSet`).
    deduplicates: bool,
    /// The field's recursive schema for equality, hashing, and collection checks.
    schema: Option<&'a Schema>,
}

impl<'a> Field<'a> {
    /// Returns the field's label. A field without a label returns its path in words, so
    /// `lastName` and `last_name` both return `last name`. A path with a list index keeps its
    /// spelling, such as `members.0.firstName`.
    #[must_use]
    pub fn label(&self) -> String {
        self.presentation
            .label
            .clone()
            .unwrap_or_else(|| messages::display_name(self.name))
    }

    /// Returns another field's label. `name` resolves relative to the object that declares this
    /// rule, and a serde alias returns the label of the field it belongs to. Like
    /// [`label`](Self::label), a field without a label returns its full path in words.
    pub fn other_label(&self, name: &str) -> String {
        self.rules
            .label_for(name)
            .unwrap_or_else(|| messages::display_name(&self.qualify(name)))
    }

    /// Returns an error that rejects this field with a message template.
    ///
    /// The message fills in `:attribute`, `:index`, and `:position`. To fill in other
    /// placeholders, pass a [`Message`]. Unknown placeholders stay as written. When the rule has a
    /// custom message attached with [`Rule::message`], that template replaces this one.
    ///
    /// ```
    /// use laravel::validation::{Field, RuleError, ValidationRule};
    ///
    /// struct Slug;
    ///
    /// impl ValidationRule for Slug {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         Err(field.reject("The :attribute field must be a slug."))
    ///     }
    /// }
    /// ```
    pub fn reject(&self, message: impl Into<Message>) -> RuleError {
        RuleError::invalid(
            message
                .into()
                .render(self.name, self.presentation, self.message_override),
        )
    }

    fn message(&self, message: &Message) -> String {
        if self.from_type {
            message
                .clone()
                .implied_by_type()
                .render(self.name, self.presentation, self.message_override)
        } else {
            message.render(self.name, self.presentation, self.message_override)
        }
    }

    /// Returns another field's submitted value, or `None` when it's missing.
    ///
    /// `name` resolves relative to the object that declares this rule, so inside a list or map
    /// entry it stays within that entry without splitting ancestor keys on `.`. Use dots to reach
    /// nested fields. Validation follows declared objects one field at a time, honoring serde
    /// aliases without letting a literal dotted key replace a nested field.
    pub fn get(&self, name: &str) -> Option<&'a InputValue> {
        self.rules.submitted_at(self.object, name)
    }

    pub(super) fn confirmation(&self) -> Option<&'a InputValue> {
        self.key.and_then(|key| self.get(&format!("{key}_confirmation")))
    }

    pub(super) fn other_value_kind(&self, name: &str) -> ValueKind {
        self.rules.kinds_at(name).0
    }

    pub(super) fn other_schema(&self, name: &str) -> Option<Schema> {
        self.rules.schema_at(name)
    }

    fn qualify(&self, name: &str) -> String {
        child_path(self.scope, name)
    }

    /// The request being validated, for rules that read the logged-in user or the route.
    #[doc(hidden)]
    pub fn request(&self, rule: &str) -> crate::Result<&'a Request> {
        self.request.ok_or_else(|| {
            crate::error::fail(format!(
                "the `{rule}` rule needs the request: validate with `Valid` or `request.validate()`"
            ))
        })
    }
}

/// A custom validation rule, written by an application or package.
///
/// A rule doesn't run on missing values, blank strings, or null on a nullable field, unless it's
/// [`implicit`](Self::implicit). An implicit rule runs on those values too, but it doesn't make
/// the field required or stop the field's later rules.
///
/// Validation awaits a field's rules one at a time, in declared order, inside the request's
/// application context, so a rule may resolve services with [`resolve`](crate::resolve).
/// [`Rule::custom`] takes a `'static` rule, so the rule owns its configuration.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct Slug;
///
/// impl ValidationRule for Slug {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
///             _ => Err(field.reject("The :attribute field must be a slug.")),
///         }
///     }
/// }
///
/// #[derive(serde::Deserialize, laravel::validation::Validate)]
/// struct Article {
///     #[validate(required, Slug)]
///     slug: String,
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a validation rule",
    label = "`{Self}` doesn't implement `ValidationRule`",
    note = "custom rules implement `laravel::validation::ValidationRule`"
)]
pub trait ValidationRule: Send + Sync {
    /// Checks the submitted field.
    ///
    /// # Errors
    ///
    /// Return [`Field::reject`] to reject the field with a message template, or
    /// [`RuleError::invalid`] to reject it with literal text. Any other error, propagated with `?`,
    /// stops validation and reaches the error handler.
    fn validate(&self, field: &Field<'_>) -> impl Future<Output = Result<(), RuleError>> + Send;

    /// Returns whether the rule also runs on missing values, blank strings, and null on nullable
    /// fields. The default implementation returns `false`.
    fn implicit(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
enum Children {
    /// Recursive schema of a `Validate` type (`Address`, `Vec<Line>`, `BTreeMap<String, Vec<Line>>`, etc.).
    Schema(fn() -> Schema),
    /// One-level list or map of typed `Validate` items, from [`Rules::each`].
    EachTyped(fn() -> Schema),
}

#[derive(Clone, Debug, Default)]
struct Definition {
    rules: Vec<Rule>,
    nullable: bool,
    sometimes: bool,
    aliases: Vec<String>,
    children: Option<Children>,
    value_schema: Option<fn() -> Option<Schema>>,
    default_value: Option<fn() -> __private::DefaultValue>,
    each_rules: Option<Vec<Rule>>,
    list: bool,
    keyed: bool,
    deduplicates: bool,
    nullable_items: bool,
    presentation: Presentation,
    item_presentation: Presentation,
    value_kind: ValueKind,
    item_kind: ValueKind,
    each_item_kind: ValueKind,
    key_kind: ValueKind,
}

impl Definition {
    fn names<'a>(&'a self, declared: &'a str) -> impl Iterator<Item = &'a str> {
        std::iter::once(declared).chain(self.aliases.iter().map(String::as_str))
    }

    /// The first of the declared name and its aliases that `object` directly contains, with its value.
    fn submitted_direct<'a, 'v>(
        &'a self,
        declared: &'a str,
        object: &'v InputObject,
    ) -> Option<(&'a str, &'v InputValue)> {
        self.names(declared)
            .find_map(|name| object.get(name).map(|value| (name, value)))
    }

    fn has_item_settings(&self) -> bool {
        self.nullable_items || self.item_presentation.label.is_some() || self.item_presentation.invalid.is_some()
    }

    fn explicit_schema(&self) -> Option<Schema> {
        let wrap_collection = |inner: Schema| {
            let inner = if self.nullable_items {
                Schema::nullable(inner)
            } else {
                inner
            };
            if self.keyed {
                Schema::Map(self.key_kind, Box::new(inner))
            } else if self.deduplicates {
                Schema::Set(Box::new(inner))
            } else {
                Schema::List(Box::new(inner))
            }
        };

        let schema = match (&self.children, &self.each_rules) {
            (None, None) => return None,
            (None, Some(rules)) => wrap_collection(Schema::Values(rules.clone())),
            (Some(Children::EachTyped(schema)), None) => wrap_collection(schema()),
            (Some(Children::EachTyped(schema)), Some(rules)) => {
                let inner = attach_to_item(schema(), rules.clone());
                wrap_collection(inner)
            }
            (Some(Children::Schema(schema)), None) => schema(),
            (Some(Children::Schema(schema)), Some(rules)) => attach_item_rules(schema(), rules.clone()),
        };

        Some(attach_map_key_kind(schema, self.key_kind))
    }

    fn resolved_schema(&self) -> Option<Schema> {
        let explicit = self.explicit_schema();
        let typed = self.value_schema.and_then(|schema| schema());
        let combined = match (explicit, typed) {
            (Some(explicit), Some(typed)) => merge_schema(explicit, typed),
            (Some(explicit), None) => explicit,
            (None, Some(typed)) if typed.needs_validation() => typed,
            (None, _) => return None,
        };
        Some(attach_map_key_kind(combined, self.key_kind))
    }

    /// The recursive schema used for value equality, hashing, and collection comparisons: merges the
    /// validation schema with the type's structural [`KnownValueKind`] schema so nested map keys,
    /// sets, lists, and tuples keep their full semantics at every depth.
    fn comparison_schema(&self) -> Option<Schema> {
        let explicit = self.explicit_schema();
        let typed = self.value_schema.and_then(|schema| schema());
        let combined = match (explicit, typed) {
            (Some(explicit), Some(typed)) => merge_schema(explicit, typed),
            (Some(explicit), None) => explicit,
            (None, Some(typed)) => typed,
            (None, None) => return None,
        };
        Some(attach_map_key_kind(combined, self.key_kind))
    }

    fn is_collection_schema(&self) -> bool {
        self.each_rules.is_some()
            || match &self.children {
                None => false,
                Some(Children::EachTyped(_)) => true,
                Some(Children::Schema(schema)) => schema().is_collection(),
            }
    }
}

fn merge_schema(explicit: Schema, typed: Schema) -> Schema {
    match (explicit, typed) {
        (Schema::Nullable(explicit), Schema::Nullable(typed)) => Schema::nullable(merge_schema(*explicit, *typed)),
        (Schema::Nullable(explicit), typed) => Schema::nullable(merge_schema(*explicit, typed)),
        (explicit, Schema::Nullable(typed)) => Schema::nullable(merge_schema(explicit, *typed)),
        (Schema::And(rules, explicit), typed) => Schema::And(rules, Box::new(merge_schema(*explicit, typed))),
        (explicit, Schema::And(rules, typed)) => Schema::And(rules, Box::new(merge_schema(explicit, *typed))),
        (Schema::Values(rules), typed) => attach_to_item(typed, rules),
        (Schema::List(explicit), Schema::List(typed)) => Schema::List(Box::new(merge_schema(*explicit, *typed))),
        (Schema::Set(explicit) | Schema::List(explicit), Schema::Set(typed)) => {
            Schema::Set(Box::new(merge_schema(*explicit, *typed)))
        }
        (Schema::List(explicit), Schema::Tuple(typed)) => Schema::Tuple(
            typed
                .into_iter()
                .map(|elem| merge_schema(explicit.clone_schema(), elem))
                .collect(),
        ),
        (Schema::List(explicit), Schema::Map(typed_key, typed)) => {
            Schema::Map(typed_key, Box::new(merge_schema(*explicit, *typed)))
        }
        (Schema::Map(explicit_key, explicit), Schema::Map(typed_key, typed)) => {
            let key_kind = if explicit_key == ValueKind::Raw {
                typed_key
            } else {
                explicit_key
            };
            Schema::Map(key_kind, Box::new(merge_schema(*explicit, *typed)))
        }
        (Schema::Tuple(explicit), Schema::Tuple(typed)) if explicit.len() == typed.len() => Schema::Tuple(
            explicit
                .into_iter()
                .zip(typed)
                .map(|(explicit, typed)| merge_schema(explicit, typed))
                .collect(),
        ),
        (explicit, _) => explicit,
    }
}

fn peel_nullable(mut schema: &Schema) -> &Schema {
    while let Schema::Nullable(inner) = schema {
        schema = inner;
    }
    schema
}

pub(super) fn peel_wrappers(mut schema: &Schema) -> &Schema {
    loop {
        match schema {
            Schema::Nullable(inner) | Schema::And(_, inner) => schema = inner,
            _ => return schema,
        }
    }
}

fn attach_map_key_kind(schema: Schema, key_kind: ValueKind) -> Schema {
    if key_kind == ValueKind::Raw {
        return schema;
    }
    match schema {
        Schema::Nullable(inner) => Schema::nullable(attach_map_key_kind(*inner, key_kind)),
        Schema::And(rules, inner) => Schema::And(rules, Box::new(attach_map_key_kind(*inner, key_kind))),
        Schema::Map(ValueKind::Raw, inner) => Schema::Map(key_kind, inner),
        other => other,
    }
}

fn attach_item_rules(schema: Schema, rules: Vec<Rule>) -> Schema {
    match schema {
        Schema::Nullable(inner) => Schema::nullable(attach_item_rules(*inner, rules)),
        Schema::List(inner) => Schema::List(Box::new(attach_to_item(*inner, rules))),
        Schema::Set(inner) => Schema::Set(Box::new(attach_to_item(*inner, rules))),
        Schema::Map(key_kind, inner) => Schema::Map(key_kind, Box::new(attach_to_item(*inner, rules))),
        Schema::Tuple(elements) => Schema::Tuple(
            elements
                .into_iter()
                .map(|elem| attach_to_item(elem, rules.clone()))
                .collect(),
        ),
        other => attach_to_item(other, rules),
    }
}

fn attach_to_item(schema: Schema, rules: Vec<Rule>) -> Schema {
    if rules.is_empty() {
        return schema;
    }
    match schema {
        Schema::Nullable(inner) => Schema::nullable(attach_to_item(*inner, rules)),
        Schema::And(mut existing, inner) => {
            existing.extend(rules);
            Schema::And(existing, inner)
        }
        Schema::Values(mut existing) => {
            existing.extend(rules);
            Schema::Values(existing)
        }
        inner => Schema::And(rules, Box::new(inner)),
    }
}

/// A set of rules keyed by input field, with dotted paths for nested fields and list items.
///
/// ```
/// # async fn example() -> laravel::Result<()> {
/// use laravel::validation::{Rule, Rules};
/// use serde_json::json;
///
/// let rules = Rules::new().field("name", [Rule::required(), Rule::string(), Rule::max_length(100)]);
/// let input = serde_json::from_value(json!({ "name": "Taylor" }))?;
///
/// assert!(rules.validate(&input).await.is_ok());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Rules(IndexMap<String, Definition>);

/// The rules for one field, in a form that [`Rules::field`] and [`Rules::each_value`] accept.
///
/// Pass an array, `Vec`, or iterator of [`Rule`]s, or a tuple that mixes `Rule`s with rule objects
/// such as `Unique` and `Exists`. The `M` parameter tells the two forms apart. Rust infers it, so
/// you never name it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a list of validation rules",
    label = "expected an array, `Vec`, or tuple of rules",
    note = "write the rules as `[Rule::required(), Rule::email()]`, or as a tuple to mix rule types: `(Rule::required(), Rule::unique(..))`"
)]
pub trait IntoRules<M> {
    /// The rules, in order.
    fn into_rules(self) -> impl Iterator<Item = Rule>;
}

mod rule_list {
    #[derive(Debug)]
    pub enum List {}
    #[derive(Debug)]
    pub enum Tuple {}
}

impl<I: IntoIterator<Item = R>, R: Into<Rule>> IntoRules<(rule_list::List, R)> for I {
    fn into_rules(self) -> impl Iterator<Item = Rule> {
        self.into_iter().map(Into::into)
    }
}

macro_rules! tuple_rules {
    ($($rule:ident),+) => {
        impl<$($rule: Into<Rule>),+> IntoRules<(rule_list::Tuple, $($rule),+)> for ($($rule,)+) {
            fn into_rules(self) -> impl Iterator<Item = Rule> {
                #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
                let ($($rule,)+) = self;
                [$($rule.into()),+].into_iter()
            }
        }
    };
}

tuple_rules!(A, B);
tuple_rules!(A, B, C);
tuple_rules!(A, B, C, D);
tuple_rules!(A, B, C, D, E);
tuple_rules!(A, B, C, D, E, F);
tuple_rules!(A, B, C, D, E, F, G);
tuple_rules!(A, B, C, D, E, F, G, H);
tuple_rules!(A, B, C, D, E, F, G, H, I);
tuple_rules!(A, B, C, D, E, F, G, H, I, J);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K, L);

impl Rules {
    /// Returns an empty set of rules.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds rules for a field, after any rules the field already has. Pass an array or `Vec` of
    /// [`Rule`]s, or a tuple to mix them with rule objects such as `Unique`, as in
    /// `(Rule::required(), Rule::unique_in::<String>("users", "email"))`.
    #[must_use]
    pub fn field<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        self.0.entry(name.into()).or_default().rules.extend(rules.into_rules());
        self
    }

    /// Sets the field's label, which messages show for `:attribute`. The errors stay keyed by the
    /// field's path.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .field("email", [Rule::required().message("Please enter your :attribute.")])
    ///     .label("email", "email address");
    ///
    /// let input = serde_json::from_value(json!({}))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["email"], ["Please enter your email address."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.label = Some(label.into());
        self
    }

    /// Replaces the message shown when a value doesn't fit the field's type, such as text for an
    /// integer field or a malformed UUID. Failures of rules declared on the field keep their own
    /// messages.
    #[must_use]
    pub fn invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.invalid = Some(message.into());
        self
    }

    /// Sets the label that messages show for each entry of a list or map field. The field itself
    /// keeps its own [`label`](Self::label).
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .each_value("tags", [Rule::required().message("Tag #:position cannot be blank.")])
    ///     .item_label("tags", "tag");
    ///
    /// let input = serde_json::from_value(json!({ "tags": [""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["tags.0"], ["Tag #1 cannot be blank."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn item_label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.label = Some(label.into());
        self
    }

    /// Replaces the message shown when an entry of a list or map doesn't fit its item type.
    #[must_use]
    pub fn item_invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.invalid = Some(message.into());
        self
    }

    /// Allows null for a field. When the field is null, its non-implicit rules don't run.
    #[must_use]
    pub fn nullable(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable = true;
        self
    }

    /// Checks a field only when the input has it. When the field is missing, none of its rules run,
    /// including `required`. The derive calls this for a [`Sometimes`] field.
    #[must_use]
    pub fn sometimes(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().sometimes = true;
        self
    }

    /// Accepts another input name for a field, like serde's `alias`. When the input has both
    /// names, the primary name's value is used.
    #[must_use]
    pub fn alias(mut self, name: impl Into<String>, alias: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().aliases.push(alias.into());
        self
    }

    /// Validates a submitted object with the rules of its type, `T`. The rules are built when
    /// validation first needs them. This replaces the field's [`each`](Self::each) or
    /// [`each_value`](Self::each_value) rules.
    ///
    /// The nested rules don't check whether the object is present. Decoding or a `required` rule
    /// on the field reports a missing object. When a nullable object is null, its fields' rules
    /// don't run.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct Address {
    ///     #[validate(required)]
    ///     city: String,
    /// }
    ///
    /// let rules = Rules::new().nested::<Address>("address");
    /// let input = serde_json::from_value(json!({ "address": {} }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("address.city"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn nested<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        let definition = self.0.entry(name.into()).or_default();
        definition.children = Some(Children::Schema(T::__schema));
        definition.each_rules = None;
        self
    }

    /// Validates every object in a list with the rules of the item type, `T`. This replaces the
    /// field's [`nested`](Self::nested) schema and runs alongside any [`each_value`](Self::each_value)
    /// rules on the field.
    ///
    /// The item rules are built when validation first needs them, so an input type may contain a
    /// list of itself.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct LineItem {
    ///     #[validate(required, max_length(20))]
    ///     sku: String,
    /// }
    ///
    /// let rules = Rules::new().each::<LineItem>("items");
    /// let input = serde_json::from_value(json!({ "items": [{ "sku": "" }] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("items.0.sku"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().children = Some(Children::EachTyped(T::__schema));
        self
    }

    /// Applies rules to every value in a list, in declaration order. On a typed list or map, these
    /// rules run before each entry's own [`Validate`] schema; on a non-collection [`nested`](Self::nested)
    /// field, this replaces the nested schema.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new().each_value("tags", [Rule::required(), Rule::string(), Rule::max_length(20)]);
    /// let input = serde_json::from_value(json!({ "tags": ["rust", ""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("tags.1"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each_value<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        let definition = self.0.entry(name.into()).or_default();
        if matches!(
            &definition.children,
            Some(Children::Schema(schema))
                if {
                    let schema = schema();
                    !schema.is_collection() && !matches!(peel_wrappers(&schema), Schema::Tuple(_))
                }
        ) {
            definition.children = None;
        }
        definition
            .each_rules
            .get_or_insert_with(Vec::new)
            .extend(rules.into_rules());
        self
    }

    /// Treats the field as a map, so its [`each`](Self::each) and [`each_value`](Self::each_value)
    /// rules check the value under every key, such as `labels.home`, not only list indexes.
    #[must_use]
    pub fn keyed(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().keyed = true;
        self
    }

    /// Allows null entries in a list field. For a null entry, the entry's non-implicit rules don't
    /// run.
    #[must_use]
    pub fn nullable_items(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable_items = true;
        self
    }

    /// Marks the field as an indexed list so positional lookups (`items.0`) match `typed::deserialize_seq`.
    #[doc(hidden)]
    #[must_use]
    pub fn __list(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().list = true;
        self
    }

    /// Validates input without a request, collecting the errors of every field and list entry.
    ///
    /// Non-implicit rules don't run on missing fields or blank strings. They run on a submitted
    /// null unless the field is [`nullable`](Self::nullable). When a built-in presence rule such as
    /// `required` fails, the field's remaining rules don't run. With [`Rule::bail`], any failed
    /// rule stops the field's remaining rules, including the rules of its children.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when fields fail. Returns [`ValidationError::Failed`]
    /// when a custom rule's check can't run, which stops validation. It also returns `Failed` when
    /// a field has list entry settings, such as [`item_label`](Self::item_label) or
    /// [`nullable_items`](Self::nullable_items), without [`each`](Self::each) or
    /// [`each_value`](Self::each_value).
    ///
    /// Without a request, the errors don't carry old input for a form redirect, as the errors from
    /// [`Request::validate`] do. Rules that read the request, such as `current_password`, return a
    /// [`ValidationError::Failed`] with a `500`.
    pub async fn validate(&self, input: &Map<String, Value>) -> Result<(), ValidationError> {
        let input = crate::http::input::from_json_map(input.clone());
        self.validate_input(&input, None)
            .await
            .map_err(ValidationError::Failed)?
            .finish(Ok(()))
            .map_err(ValidationError::Invalid)
    }

    pub(crate) async fn validate_input(
        &self,
        input: &InputObject,
        request: Option<&Request>,
    ) -> crate::Result<Validation> {
        let mut validation = Validation::default();
        self.validate_object(input, "", input, request, &mut validation).await?;
        Ok(validation)
    }

    async fn validate_object(
        &self,
        object: &InputObject,
        prefix: &str,
        input: &InputObject,
        request: Option<&Request>,
        validation: &mut Validation,
    ) -> crate::Result<()> {
        for (declared_name, definition) in &self.0 {
            if validation.errors.is_full() {
                return Ok(());
            }
            if definition.has_item_settings() && !definition.is_collection_schema() {
                return Err(crate::error::fail(format!(
                    "the `{declared_name}` field has list entry settings but no `each` or `each_value` rules"
                )));
            }

            let (name, value) = self.submitted_for(declared_name, definition, object);
            let name = name.as_ref();
            let path = child_path(prefix, name);
            if name != declared_name {
                validation
                    .submitted_paths
                    .insert(child_path(prefix, declared_name), path.clone());
            }
            validation.remember_presentation(&path, &definition.presentation);

            let (value_kind, item_kind) = if declared_name.contains('.')
                && definition.value_kind == ValueKind::Raw
                && definition.item_kind == ValueKind::Raw
            {
                self.kinds_at(declared_name)
            } else {
                (definition.value_kind, definition.item_kind)
            };
            let comparison_schema = definition.comparison_schema().or_else(|| {
                declared_name
                    .contains('.')
                    .then(|| self.schema_at(declared_name))
                    .flatten()
            });
            let (key_kind, deduplicates) = match comparison_schema.as_ref().map(peel_wrappers) {
                Some(Schema::Map(schema_key_kind, _)) if definition.key_kind == ValueKind::Raw => {
                    (*schema_key_kind, definition.deduplicates)
                }
                Some(Schema::Set(_)) => (definition.key_kind, true),
                _ => (definition.key_kind, definition.deduplicates),
            };

            let field = Field {
                name: &path,
                value,
                input,
                object,
                key: Some(name),
                scope: prefix,
                rules: self,
                presentation: &definition.presentation,
                request,
                message_override: None,
                from_type: false,
                value_kind,
                item_kind,
                key_kind,
                deduplicates,
                schema: comparison_schema.as_ref(),
            };
            if value.is_none() && definition.sometimes {
                continue;
            }
            if !validate_rules(&definition.rules, definition.nullable, &field, validation).await? {
                continue;
            }
            let Some(value) = value else { continue };
            if value.is_null() && definition.nullable {
                continue;
            }

            if key_kind != ValueKind::Raw
                && let InputValue::Object(map) = value
            {
                if key_kind == ValueKind::Ulid {
                    for map_key in map.keys() {
                        if !text::ulid(map_key) {
                            let entry_path = format!("{path}.{map_key}");
                            add_error(
                                &mut validation.errors,
                                &entry_path,
                                Message::rule("ulid").implied_by_type().render(
                                    &entry_path,
                                    &Presentation::default(),
                                    None,
                                ),
                            );
                        }
                    }
                }
                if !validation.errors.errors().contains_key(&path) && canonical::has_colliding_keys(map, key_kind) {
                    add_error(
                        &mut validation.errors,
                        &path,
                        Message::rule("invalid").render(&path, &definition.presentation, None),
                    );
                    continue;
                }
            }

            let Some(schema) = definition.resolved_schema() else {
                continue;
            };
            // Direct `Password` and `Ulid` fields already ran their implied checks in `definition.rules`.
            if (matches!(peel_nullable(&schema), Schema::Password)
                && definition.rules.iter().any(Rule::checks_password_length))
                || (matches!(peel_nullable(&schema), Schema::Value(ValueKind::Ulid))
                    && definition.rules.iter().any(Rule::checks_ulid))
            {
                continue;
            }

            let context = SchemaContext {
                object,
                scope: prefix,
                rules: self,
                input,
                request,
            };
            schema
                .validate_value(
                    value,
                    &path,
                    Some(name),
                    &definition.presentation,
                    Some(&definition.item_presentation),
                    (value_kind, item_kind),
                    (item_kind, definition.each_item_kind),
                    comparison_schema.as_ref(),
                    &context,
                    validation,
                )
                .await?;
        }
        Ok(())
    }

    /// The submitted segment paths of the input's [`Password`](crate::hash::Password) fields, at
    /// any depth, whether or not their rules pass.
    pub(crate) fn password_paths(&self, input: &InputObject) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        let mut segments = Vec::new();
        self.collect_password_paths(input, &mut segments, &mut paths);
        paths
    }

    fn collect_password_paths(&self, object: &InputObject, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        for (declared_name, definition) in &self.0 {
            let schema = definition.resolved_schema();
            let has_password_rule = definition.rules.iter().any(Rule::is_password);
            if has_password_rule || schema.as_ref().is_some_and(Schema::is_password) {
                for name in definition.names(declared_name) {
                    if name.contains('.') {
                        for (resolved, _) in self.resolve_all_submitted(object, name, true) {
                            let mut path = segments.clone();
                            path.extend(resolved);
                            paths.push(path);
                        }
                    } else {
                        let confirmation = format!("{name}_confirmation");
                        if object.contains_key(name) || object.contains_key(&confirmation) {
                            let mut path = segments.clone();
                            path.push(name.to_owned());
                            paths.push(path);
                        }
                    }
                }
            }
            let Some(schema) = schema else {
                continue;
            };
            if matches!(peel_nullable(&schema), Schema::Password) && has_password_rule {
                continue;
            }

            // Recurse into every submitted name and alias so duplicate/aliased keys never leak passwords.
            let check_confirmation = !schema.is_password() && schema.contains_password();
            for candidate in definition.names(declared_name) {
                if candidate.contains('.') {
                    for (resolved, value) in self.resolve_all_submitted(object, candidate, false) {
                        let Some(value) = value else {
                            continue;
                        };
                        let saved = segments.len();
                        segments.extend(resolved);
                        schema.collect_password_paths(value, segments, paths);
                        segments.truncate(saved);
                    }
                    if check_confirmation {
                        let confirmation = format!("{candidate}_confirmation");
                        for (resolved, value) in self.resolve_all_submitted(object, &confirmation, false) {
                            let Some(value) = value else {
                                continue;
                            };
                            let saved = segments.len();
                            segments.extend(resolved);
                            schema.collect_password_paths(value, segments, paths);
                            segments.truncate(saved);
                        }
                    }
                } else {
                    if let Some(value) = object.get(candidate) {
                        let saved = segments.len();
                        segments.push(candidate.to_owned());
                        schema.collect_password_paths(value, segments, paths);
                        segments.truncate(saved);
                    }
                    if check_confirmation {
                        let confirmation = format!("{candidate}_confirmation");
                        if let Some(value) = object.get(&confirmation) {
                            let saved = segments.len();
                            segments.push(confirmation);
                            schema.collect_password_paths(value, segments, paths);
                            segments.truncate(saved);
                        }
                    }
                }
            }
        }
    }

    fn contains_password_inner(&self, visited: &mut HashSet<usize>) -> bool {
        for definition in self.0.values() {
            if definition.rules.iter().any(Rule::is_password)
                || definition
                    .each_rules
                    .as_ref()
                    .is_some_and(|rules| rules.iter().any(Rule::is_password))
            {
                return true;
            }
            let child_addr = match &definition.children {
                Some(Children::Schema(f) | Children::EachTyped(f)) => Some(*f as usize),
                None => None,
            };
            if let Some(addr) = child_addr
                && visited.insert(addr)
                && definition
                    .explicit_schema()
                    .is_some_and(|schema| schema.contains_password_inner(visited))
            {
                return true;
            }
            if let Some(f) = definition.value_schema
                && visited.insert(f as usize)
                && f().is_some_and(|schema| schema.contains_password_inner(visited))
            {
                return true;
            }
        }
        false
    }

    fn submitted_for<'a, 'v>(
        &self,
        declared_name: &'a str,
        definition: &'a Definition,
        object: &'v InputObject,
    ) -> (Cow<'a, str>, Option<&'v InputValue>) {
        if declared_name.contains('.') {
            definition
                .names(declared_name)
                .find_map(|candidate| self.resolve_submitted(object, candidate))
                .map_or_else(
                    || (Cow::Borrowed(declared_name), None),
                    |(name, value)| (Cow::Owned(name), Some(value)),
                )
        } else {
            definition.submitted_direct(declared_name, object).map_or_else(
                || (Cow::Borrowed(declared_name), None),
                |(name, value)| (Cow::Borrowed(name), Some(value)),
            )
        }
    }

    /// Every name of the field that `name` names, by its declared name or an alias.
    fn names<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.definition(name).map_or_else(
            || vec![name],
            |(declared, definition)| definition.names(declared).collect(),
        )
    }

    fn definition(&self, name: &str) -> Option<(&String, &Definition)> {
        self.0.get_key_value(name).or_else(|| {
            self.0
                .iter()
                .find(|(_, definition)| definition.aliases.iter().any(|alias| alias == name))
        })
    }

    fn submitted_at<'a>(&self, object: &'a InputObject, path: &str) -> Option<&'a InputValue> {
        self.resolve_submitted(object, path).map(|(_, value)| value)
    }

    /// Resolves `path` through declared objects, lists, and maps one segment at a time, honoring
    /// serde aliases and never letting a literal dotted key shadow a nested field.
    fn resolve_submitted<'a>(&self, object: &'a InputObject, path: &str) -> Option<(String, &'a InputValue)> {
        if let Some((head, tail)) = path.split_once('.') {
            return match self.definition(head) {
                Some((declared, definition)) => {
                    let (head_name, value) = definition.submitted_direct(declared, object)?;
                    let (tail_path, value) = match definition.comparison_schema() {
                        Some(schema) => schema.resolve_submitted(value, tail)?,
                        None if definition.list => {
                            let (index, rest) = tail
                                .split_once('.')
                                .map_or((tail, None), |(index, rest)| (index, Some(rest)));
                            let (submitted_key, item) = list_item(value, index)?;
                            match rest {
                                None => (submitted_key, item),
                                Some(rest) => (
                                    format!("{submitted_key}.{rest}"),
                                    crate::http::input::descend_input(item, rest.split('.'))?,
                                ),
                            }
                        }
                        None => (
                            tail.to_owned(),
                            crate::http::input::descend_input(value, tail.split('.'))?,
                        ),
                    };
                    Some((format!("{head_name}.{tail_path}"), value))
                }
                None => {
                    let value = object.get(head)?;
                    let value = crate::http::input::descend_input(value, tail.split('.'))?;
                    Some((path.to_owned(), value))
                }
            };
        }

        match self.definition(path) {
            Some((declared, definition)) => definition
                .submitted_direct(declared, object)
                .map(|(name, value)| (name.to_owned(), value)),
            None => object.get(path).map(|value| (path.to_owned(), value)),
        }
    }

    /// Resolves every submitted path matching `path`, exploring all serde aliases at each segment
    /// so password redaction cannot miss duplicate or aliased keys.
    fn resolve_all_submitted<'a>(
        &self,
        object: &'a InputObject,
        path: &str,
        include_confirmations: bool,
    ) -> Vec<(Vec<String>, Option<&'a InputValue>)> {
        let mut results = Vec::new();
        if let Some((head, tail)) = path.split_once('.') {
            match self.definition(head) {
                Some((declared, definition)) => {
                    let schema = definition.comparison_schema();
                    for candidate in definition.names(declared) {
                        let Some(value) = object.get(candidate) else {
                            continue;
                        };
                        match &schema {
                            Some(schema) => {
                                for (mut tail_segments, found) in
                                    schema.resolve_all_submitted(value, tail, include_confirmations)
                                {
                                    let mut full = Vec::with_capacity(tail_segments.len() + 1);
                                    full.push(candidate.to_owned());
                                    full.append(&mut tail_segments);
                                    results.push((full, found));
                                }
                            }
                            None if definition.list => {
                                let (index, rest) = tail
                                    .split_once('.')
                                    .map_or((tail, None), |(index, rest)| (index, Some(rest)));
                                let Some((submitted_key, item)) = list_item(value, index) else {
                                    continue;
                                };
                                match rest {
                                    None => results.push((vec![candidate.to_owned(), submitted_key], Some(item))),
                                    Some(rest) => {
                                        if let Some((mut tail_segments, found)) =
                                            descend_with_confirmation(item, rest, include_confirmations)
                                        {
                                            let mut full = Vec::with_capacity(tail_segments.len() + 2);
                                            full.push(candidate.to_owned());
                                            full.push(submitted_key);
                                            full.append(&mut tail_segments);
                                            results.push((full, found));
                                        }
                                    }
                                }
                            }
                            None => {
                                if let Some((mut tail_segments, found)) =
                                    descend_with_confirmation(value, tail, include_confirmations)
                                {
                                    let mut full = Vec::with_capacity(tail_segments.len() + 1);
                                    full.push(candidate.to_owned());
                                    full.append(&mut tail_segments);
                                    results.push((full, found));
                                }
                            }
                        }
                    }
                }
                None => {
                    if let Some(value) = object.get(head)
                        && let Some((mut tail_segments, found)) =
                            descend_with_confirmation(value, tail, include_confirmations)
                    {
                        let mut full = Vec::with_capacity(tail_segments.len() + 1);
                        full.push(head.to_owned());
                        full.append(&mut tail_segments);
                        results.push((full, found));
                    }
                }
            }
            return results;
        }

        match self.definition(path) {
            Some((declared, definition)) => {
                for candidate in definition.names(declared) {
                    if let Some(value) = object.get(candidate) {
                        results.push((vec![candidate.to_owned()], Some(value)));
                    } else if include_confirmations && object.contains_key(&format!("{candidate}_confirmation")) {
                        results.push((vec![candidate.to_owned()], None));
                    }
                }
            }
            None => {
                if let Some(value) = object.get(path) {
                    results.push((vec![path.to_owned()], Some(value)));
                } else if include_confirmations && object.contains_key(&format!("{path}_confirmation")) {
                    results.push((vec![path.to_owned()], None));
                }
            }
        }
        results
    }

    fn schema_at(&self, path: &str) -> Option<Schema> {
        if let Some((head, tail)) = path.split_once('.') {
            let (_, definition) = self.definition(head)?;
            return definition.comparison_schema()?.schema_at(tail);
        }
        self.definition(path)
            .and_then(|(_, definition)| definition.comparison_schema())
    }

    fn kinds_at(&self, path: &str) -> (ValueKind, ValueKind) {
        if let Some((head, tail)) = path.split_once('.') {
            let Some((_, definition)) = self.definition(head) else {
                return (ValueKind::Raw, ValueKind::Raw);
            };
            return match definition.comparison_schema() {
                Some(schema) => schema.kinds_at(tail, (definition.item_kind, definition.each_item_kind)),
                None if definition.list => {
                    let (index, rest) = tail
                        .split_once('.')
                        .map_or((tail, None), |(index, rest)| (index, Some(rest)));
                    if is_list_index(index) && rest.is_none() {
                        (definition.item_kind, definition.each_item_kind)
                    } else {
                        (ValueKind::Raw, ValueKind::Raw)
                    }
                }
                None => (ValueKind::Raw, ValueKind::Raw),
            };
        }
        self.definition(path)
            .map_or((ValueKind::Raw, ValueKind::Raw), |(_, definition)| {
                (definition.value_kind, definition.item_kind)
            })
    }

    /// Validates and decodes query input, stripping any present lenient top-level field that fails
    /// its rules or decoding and re-validating against materialized fallback defaults until the
    /// remaining input is valid or only strict errors remain.
    pub(crate) async fn decode_query<T>(
        &self,
        input: &InputObject,
        request: Option<&Request>,
        lenient: Lenient,
        defaults: &InputObject,
        decode: impl Fn(&InputObject, &dyn Fn(&[String], &Message) -> String) -> Result<T, InvalidInput>,
    ) -> crate::Result<Result<T, InvalidInput>> {
        let mut input = input.clone();
        loop {
            let effective = with_missing_defaults(&input, self, defaults)?;
            let validation = self.validate_input(&effective, request).await?;
            if validation.errors.is_full() {
                return Ok(Err(validation.errors));
            }
            if strip_failed_lenient(&mut input, self, lenient, validation.errors.errors().keys()) {
                continue;
            }

            let decoded = decode(&input, &|path, message| validation.decoding_message(path, message));
            if let Err(invalid) = &decoded
                && strip_failed_lenient(&mut input, self, lenient, invalid.errors().keys())
            {
                continue;
            }

            return Ok(validation.finish(decoded));
        }
    }

    fn label_for(&self, path: &str) -> Option<String> {
        for (declared_name, definition) in &self.0 {
            for name in definition.names(declared_name) {
                if path == name {
                    return definition.presentation.label.clone();
                }
                let Some(rest) = path.strip_prefix(name).and_then(|rest| rest.strip_prefix('.')) else {
                    continue;
                };
                if let Some(schema) = definition.resolved_schema()
                    && let Some(label) = schema.label_for(rest, definition.item_presentation.label.as_deref())
                {
                    return Some(label);
                }
            }
        }
        None
    }
}

struct SchemaContext<'a> {
    object: &'a InputObject,
    scope: &'a str,
    rules: &'a Rules,
    input: &'a InputObject,
    request: Option<&'a Request>,
}

impl<'a> SchemaContext<'a> {
    fn field(
        &self,
        name: &'a str,
        value: &'a InputValue,
        key: Option<&'a str>,
        presentation: &'a Presentation,
        kinds: (ValueKind, ValueKind),
        schema: Option<&'a Schema>,
    ) -> Field<'a> {
        let (key_kind, deduplicates) = match schema.map(peel_wrappers) {
            Some(Schema::Map(key_kind, _)) => (*key_kind, false),
            Some(Schema::Set(_)) => (ValueKind::Raw, true),
            _ => (ValueKind::Raw, false),
        };
        Field {
            name,
            value: Some(value),
            input: self.input,
            object: self.object,
            key,
            scope: self.scope,
            rules: self.rules,
            presentation,
            request: self.request,
            message_override: None,
            from_type: false,
            value_kind: kinds.0,
            item_kind: kinds.1,
            key_kind,
            deduplicates,
            schema,
        }
    }
}

impl Schema {
    fn clone_schema(&self) -> Self {
        match self {
            Self::Object(rules) => Self::Object(Rules(rules.0.clone())),
            Self::List(inner) => Self::List(Box::new(inner.clone_schema())),
            Self::Set(inner) => Self::Set(Box::new(inner.clone_schema())),
            Self::Map(key_kind, inner) => Self::Map(*key_kind, Box::new(inner.clone_schema())),
            Self::Tuple(elements) => Self::Tuple(elements.iter().map(Self::clone_schema).collect()),
            Self::Nullable(inner) => Self::Nullable(Box::new(inner.clone_schema())),
            Self::And(rules, inner) => Self::And(rules.clone(), Box::new(inner.clone_schema())),
            Self::Values(rules) => Self::Values(rules.clone()),
            Self::Value(kind) => Self::Value(*kind),
            Self::Password => Self::Password,
        }
    }

    fn is_collection(&self) -> bool {
        match self {
            Self::List(_) | Self::Set(_) | Self::Map(_, _) => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_collection(),
            Self::Object(_) | Self::Tuple(_) | Self::Values(_) | Self::Value(_) | Self::Password => false,
        }
    }

    fn is_password(&self) -> bool {
        match self {
            Self::Password => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_password(),
            Self::Object(_)
            | Self::List(_)
            | Self::Set(_)
            | Self::Map(_, _)
            | Self::Tuple(_)
            | Self::Values(_)
            | Self::Value(_) => false,
        }
    }

    fn needs_validation(&self) -> bool {
        match self {
            Self::Object(_) | Self::Values(_) | Self::And(_, _) | Self::Password | Self::Value(ValueKind::Ulid) => true,
            Self::Value(_) => false,
            Self::Nullable(inner) | Self::List(inner) | Self::Set(inner) => inner.needs_validation(),
            Self::Map(key_kind, inner) => *key_kind != ValueKind::Raw || inner.needs_validation(),
            Self::Tuple(schemas) => schemas.iter().any(Self::needs_validation),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "recursive schema walker carries field context")]
    fn validate_value<'a>(
        &'a self,
        value: &'a InputValue,
        path: &'a str,
        key: Option<&'a str>,
        presentation: &'a Presentation,
        item_presentation: Option<&'a Presentation>,
        kinds: (ValueKind, ValueKind),
        item_kinds: (ValueKind, ValueKind),
        comparison_schema: Option<&'a Schema>,
        context: &'a SchemaContext<'a>,
        validation: &'a mut Validation,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::Nullable(inner) => {
                    let inner = peel_nullable(inner);
                    if value.is_null() {
                        if let Self::Values(rules) | Self::And(rules, _) = inner {
                            let item = context.field(path, value, key, presentation, kinds, comparison_schema);
                            validate_rules(rules, true, &item, validation).await?;
                        }
                        return Ok(());
                    }
                    let next_comparison = comparison_schema.map(peel_nullable);
                    inner
                        .validate_value(
                            value,
                            path,
                            key,
                            presentation,
                            item_presentation,
                            kinds,
                            item_kinds,
                            next_comparison,
                            context,
                            validation,
                        )
                        .await
                }
                Self::Object(rules) => {
                    match value {
                        InputValue::Object(object) => {
                            rules
                                .validate_object(object, path, context.input, context.request, validation)
                                .await?;
                        }
                        _ if !validation.errors.errors().contains_key(path) => add_error(
                            &mut validation.errors,
                            path,
                            shape_message(value).render(path, presentation, None),
                        ),
                        _ => {}
                    }
                    Ok(())
                }
                Self::List(inner) | Self::Set(inner) | Self::Map(_, inner) => {
                    if let Self::Map(key_kind, _) = self
                        && *key_kind != ValueKind::Raw
                        && let InputValue::Object(items) = value
                    {
                        if *key_kind == ValueKind::Ulid {
                            for map_key in items.keys() {
                                if !text::ulid(map_key) {
                                    let entry_path = format!("{path}.{map_key}");
                                    add_error(
                                        &mut validation.errors,
                                        &entry_path,
                                        Message::rule("ulid").implied_by_type().render(
                                            &entry_path,
                                            &Presentation::default(),
                                            None,
                                        ),
                                    );
                                }
                            }
                        }
                        if !validation.errors.errors().contains_key(path)
                            && canonical::has_colliding_keys(items, *key_kind)
                        {
                            add_error(
                                &mut validation.errors,
                                path,
                                Message::rule("invalid").render(path, presentation, None),
                            );
                            return Ok(());
                        }
                    }
                    let entries = match value {
                        InputValue::Object(items) if matches!(self, Self::Map(_, _)) => Some(object_entries(items)),
                        _ if matches!(self, Self::List(_) | Self::Set(_)) => list_entries(value),
                        _ => None,
                    };
                    let Some(entries) = entries else {
                        if !validation.errors.errors().contains_key(path) {
                            add_error(
                                &mut validation.errors,
                                path,
                                shape_message(value).render(path, presentation, None),
                            );
                        }
                        return Ok(());
                    };
                    let default = Presentation::default();
                    let entry_presentation = item_presentation.unwrap_or(&default);
                    if !inner.needs_validation()
                        && entry_presentation.label.is_none()
                        && entry_presentation.invalid.is_none()
                    {
                        return Ok(());
                    }
                    let entry_comparison = canonical::item_schema(comparison_schema).or(Some(inner));
                    for (entry_key, entry_value) in entries {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let entry_path = format!("{path}.{entry_key}");
                        validation.remember_presentation(&entry_path, entry_presentation);
                        if !inner.needs_validation() {
                            continue;
                        }
                        let entry_kinds = if item_kinds == (ValueKind::Raw, ValueKind::Raw) {
                            inner.root_kinds()
                        } else {
                            item_kinds
                        };
                        inner
                            .validate_value(
                                entry_value,
                                &entry_path,
                                None,
                                entry_presentation,
                                None,
                                entry_kinds,
                                (ValueKind::Raw, ValueKind::Raw),
                                entry_comparison,
                                context,
                                validation,
                            )
                            .await?;
                    }
                    Ok(())
                }
                Self::Tuple(schemas) => {
                    let Some(entries) = sorted_list_entries(value) else {
                        if !validation.errors.errors().contains_key(path) {
                            add_error(
                                &mut validation.errors,
                                path,
                                shape_message(value).render(path, presentation, None),
                            );
                        }
                        return Ok(());
                    };
                    if !schemas.iter().any(Self::needs_validation) {
                        return Ok(());
                    }
                    let default = Presentation::default();
                    let entry_presentation = item_presentation.unwrap_or(&default);
                    for (position, (entry_key, entry_value)) in entries.into_iter().enumerate() {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let Some(element_schema) = schemas.get(position) else {
                            break;
                        };
                        let entry_path = format!("{path}.{entry_key}");
                        validation.remember_presentation(&entry_path, entry_presentation);
                        let element_kinds = element_schema.root_kinds();
                        element_schema
                            .validate_value(
                                entry_value,
                                &entry_path,
                                None,
                                entry_presentation,
                                None,
                                element_kinds,
                                (ValueKind::Raw, ValueKind::Raw),
                                Some(element_schema),
                                context,
                                validation,
                            )
                            .await?;
                    }
                    Ok(())
                }
                Self::And(rules, inner) => {
                    let item = context.field(path, value, key, presentation, kinds, comparison_schema.or(Some(inner)));
                    if !validate_rules(rules, false, &item, validation).await? {
                        return Ok(());
                    }
                    if (matches!(peel_nullable(inner), Self::Password)
                        && rules.iter().any(Rule::checks_password_length))
                        || (matches!(peel_nullable(inner), Self::Value(ValueKind::Ulid))
                            && rules.iter().any(Rule::checks_ulid))
                    {
                        return Ok(());
                    }
                    inner
                        .validate_value(
                            value,
                            path,
                            key,
                            presentation,
                            item_presentation,
                            kinds,
                            item_kinds,
                            comparison_schema,
                            context,
                            validation,
                        )
                        .await
                }
                Self::Values(rules) => {
                    let item = context.field(path, value, key, presentation, kinds, comparison_schema);
                    validate_rules(rules, false, &item, validation).await?;
                    Ok(())
                }
                Self::Value(ValueKind::Ulid) => {
                    let item = context.field(path, value, key, presentation, kinds, comparison_schema);
                    validate_rules(&[Rule::ulid().__implied_by_type()], false, &item, validation).await?;
                    Ok(())
                }
                Self::Value(_) => Ok(()),
                Self::Password => {
                    let item = context.field(path, value, key, presentation, kinds, comparison_schema);
                    validate_rules(&[Rule::__password()], false, &item, validation).await?;
                    Ok(())
                }
            }
        })
    }

    fn root_kinds(&self) -> (ValueKind, ValueKind) {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.root_kinds(),
            Self::Value(kind) => (*kind, ValueKind::Raw),
            Self::List(inner) | Self::Set(inner) | Self::Map(_, inner) => (ValueKind::Raw, inner.root_kinds().0),
            Self::Object(_) | Self::Tuple(_) | Self::Values(_) | Self::Password => (ValueKind::Raw, ValueKind::Raw),
        }
    }

    fn contains_password(&self) -> bool {
        let mut visited = HashSet::new();
        self.contains_password_inner(&mut visited)
    }

    fn contains_password_inner(&self, visited: &mut HashSet<usize>) -> bool {
        match self {
            Self::Password => true,
            Self::Values(rules) => rules.iter().any(Rule::is_password),
            Self::And(rules, inner) => rules.iter().any(Rule::is_password) || inner.contains_password_inner(visited),
            Self::Nullable(inner) | Self::List(inner) | Self::Set(inner) | Self::Map(_, inner) => {
                inner.contains_password_inner(visited)
            }
            Self::Tuple(schemas) => schemas.iter().any(|schema| schema.contains_password_inner(visited)),
            Self::Object(rules) => rules.contains_password_inner(visited),
            Self::Value(_) => false,
        }
    }

    fn collect_password_paths(&self, value: &InputValue, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        match self {
            Self::Nullable(inner) => {
                if !value.is_null() {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Object(rules) => match value {
                InputValue::Object(object) => rules.collect_password_paths(object, segments, paths),
                _ if self.contains_password() => paths.push(segments.clone()),
                _ => {}
            },
            Self::List(inner) | Self::Set(inner) | Self::Map(_, inner) => {
                let entries = match value {
                    InputValue::Array(items) if matches!(self, Self::List(_) | Self::Set(_)) => {
                        Some(array_entries(items))
                    }
                    InputValue::Object(items) => Some(object_entries(items)),
                    _ => None,
                };
                match entries {
                    Some(entries) => {
                        for (key, item) in entries {
                            segments.push(key);
                            inner.collect_password_paths(item, segments, paths);
                            segments.pop();
                        }
                    }
                    None if inner.contains_password() => paths.push(segments.clone()),
                    None => {}
                }
            }
            Self::Tuple(schemas) => match sorted_list_entries(value) {
                Some(entries) => {
                    for (position, (key, item)) in entries.into_iter().enumerate() {
                        let Some(element_schema) = schemas.get(position) else {
                            break;
                        };
                        segments.push(key);
                        element_schema.collect_password_paths(item, segments, paths);
                        segments.pop();
                    }
                }
                None if self.contains_password() => paths.push(segments.clone()),
                None => {}
            },
            Self::And(rules, inner) => {
                let has_password_rule = rules.iter().any(Rule::is_password);
                if has_password_rule {
                    paths.push(segments.clone());
                }
                if !(matches!(&**inner, Self::Password) && has_password_rule) {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Values(rules) => {
                if rules.iter().any(Rule::is_password) {
                    paths.push(segments.clone());
                }
            }
            Self::Value(_) => {}
            Self::Password => {
                paths.push(segments.clone());
            }
        }
    }

    fn resolve_submitted<'a>(&self, value: &'a InputValue, path: &str) -> Option<(String, &'a InputValue)> {
        match self {
            Self::Nullable(inner) => {
                if value.is_null() {
                    return None;
                }
                inner.resolve_submitted(value, path)
            }
            Self::Object(rules) => {
                let InputValue::Object(object) = value else { return None };
                rules.resolve_submitted(object, path)
            }
            Self::List(inner) | Self::Set(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                let (submitted_key, item) = list_item(value, index)?;
                match tail {
                    None => Some((submitted_key, item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{submitted_key}.{tail_path}"), value))
                    }
                }
            }
            Self::Map(_, inner) => {
                let (key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                let InputValue::Object(object) = value else { return None };
                let item = object.get(key)?;
                match tail {
                    None => Some((key.to_owned(), item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{key}.{tail_path}"), value))
                    }
                }
            }
            Self::Tuple(schemas) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                let (submitted_key, item) = list_item(value, index)?;
                let position = index.parse::<usize>().ok()?;
                let element_schema = schemas.get(position)?;
                match tail {
                    None => Some((submitted_key, item)),
                    Some(tail) => {
                        let (tail_path, value) = element_schema.resolve_submitted(item, tail)?;
                        Some((format!("{submitted_key}.{tail_path}"), value))
                    }
                }
            }
            Self::And(_, inner) => inner.resolve_submitted(value, path),
            Self::Values(_) | Self::Value(ValueKind::Raw) => {
                crate::http::input::descend_input(value, path.split('.')).map(|v| (path.to_owned(), v))
            }
            Self::Value(_) | Self::Password => None,
        }
    }

    fn resolve_all_submitted<'a>(
        &self,
        value: &'a InputValue,
        path: &str,
        include_confirmations: bool,
    ) -> Vec<(Vec<String>, Option<&'a InputValue>)> {
        match self {
            Self::Nullable(inner) => {
                if value.is_null() {
                    return Vec::new();
                }
                inner.resolve_all_submitted(value, path, include_confirmations)
            }
            Self::Object(rules) => {
                let InputValue::Object(object) = value else {
                    return Vec::new();
                };
                rules.resolve_all_submitted(object, path, include_confirmations)
            }
            Self::List(inner) | Self::Set(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                let Some((submitted_key, item)) = list_item(value, index) else {
                    return Vec::new();
                };
                match tail {
                    None => vec![(vec![submitted_key], Some(item))],
                    Some(tail) => inner
                        .resolve_all_submitted(item, tail, include_confirmations)
                        .into_iter()
                        .map(|(mut rest, found)| {
                            let mut full = Vec::with_capacity(rest.len() + 1);
                            full.push(submitted_key.clone());
                            full.append(&mut rest);
                            (full, found)
                        })
                        .collect(),
                }
            }
            Self::Map(_, inner) => {
                let (key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                let InputValue::Object(object) = value else {
                    return Vec::new();
                };
                match tail {
                    None => {
                        if let Some(item) = object.get(key) {
                            vec![(vec![key.to_owned()], Some(item))]
                        } else if include_confirmations && object.contains_key(&format!("{key}_confirmation")) {
                            vec![(vec![key.to_owned()], None)]
                        } else {
                            Vec::new()
                        }
                    }
                    Some(tail) => {
                        let Some(item) = object.get(key) else {
                            return Vec::new();
                        };
                        inner
                            .resolve_all_submitted(item, tail, include_confirmations)
                            .into_iter()
                            .map(|(mut rest, found)| {
                                let mut full = Vec::with_capacity(rest.len() + 1);
                                full.push(key.to_owned());
                                full.append(&mut rest);
                                (full, found)
                            })
                            .collect()
                    }
                }
            }
            Self::Tuple(schemas) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                let Some((submitted_key, item)) = list_item(value, index) else {
                    return Vec::new();
                };
                let Some(element_schema) = index.parse::<usize>().ok().and_then(|pos| schemas.get(pos)) else {
                    return Vec::new();
                };
                match tail {
                    None => vec![(vec![submitted_key], Some(item))],
                    Some(tail) => element_schema
                        .resolve_all_submitted(item, tail, include_confirmations)
                        .into_iter()
                        .map(|(mut rest, found)| {
                            let mut full = Vec::with_capacity(rest.len() + 1);
                            full.push(submitted_key.clone());
                            full.append(&mut rest);
                            (full, found)
                        })
                        .collect(),
                }
            }
            Self::And(_, inner) => inner.resolve_all_submitted(value, path, include_confirmations),
            Self::Values(_) | Self::Value(ValueKind::Raw) => {
                descend_with_confirmation(value, path, include_confirmations)
                    .into_iter()
                    .collect()
            }
            Self::Value(_) | Self::Password => Vec::new(),
        }
    }

    fn schema_at(self, path: &str) -> Option<Self> {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.schema_at(path),
            Self::Object(rules) => rules.schema_at(path),
            Self::List(inner) | Self::Set(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                if !is_list_index(index) {
                    return None;
                }
                match tail {
                    None => Some(*inner),
                    Some(tail) => inner.schema_at(tail),
                }
            }
            Self::Map(_, inner) => {
                let (_key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                match tail {
                    None => Some(*inner),
                    Some(tail) => inner.schema_at(tail),
                }
            }
            Self::Tuple(mut schemas) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                if !is_list_index(index) {
                    return None;
                }
                let pos = index.parse::<usize>().ok()?;
                if pos >= schemas.len() {
                    return None;
                }
                let element = schemas.swap_remove(pos);
                match tail {
                    None => Some(element),
                    Some(tail) => element.schema_at(tail),
                }
            }
            Self::Values(_) | Self::Value(_) | Self::Password => None,
        }
    }

    fn kinds_at(&self, path: &str, item_kinds: (ValueKind, ValueKind)) -> (ValueKind, ValueKind) {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.kinds_at(path, item_kinds),
            Self::Object(rules) => rules.kinds_at(path),
            Self::List(inner) | Self::Set(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                if !is_list_index(index) {
                    return (ValueKind::Raw, ValueKind::Raw);
                }
                match tail {
                    None => {
                        if item_kinds == (ValueKind::Raw, ValueKind::Raw) {
                            inner.root_kinds()
                        } else {
                            item_kinds
                        }
                    }
                    Some(tail) => inner.kinds_at(tail, (ValueKind::Raw, ValueKind::Raw)),
                }
            }
            Self::Map(_, inner) => {
                let (_key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                match tail {
                    None => {
                        if item_kinds == (ValueKind::Raw, ValueKind::Raw) {
                            inner.root_kinds()
                        } else {
                            item_kinds
                        }
                    }
                    Some(tail) => inner.kinds_at(tail, (ValueKind::Raw, ValueKind::Raw)),
                }
            }
            Self::Tuple(schemas) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                if !is_list_index(index) {
                    return (ValueKind::Raw, ValueKind::Raw);
                }
                let Some(element_schema) = index.parse::<usize>().ok().and_then(|pos| schemas.get(pos)) else {
                    return (ValueKind::Raw, ValueKind::Raw);
                };
                match tail {
                    None => element_schema.root_kinds(),
                    Some(tail) => element_schema.kinds_at(tail, (ValueKind::Raw, ValueKind::Raw)),
                }
            }
            Self::Values(_) | Self::Value(_) | Self::Password => (ValueKind::Raw, ValueKind::Raw),
        }
    }

    fn label_for(&self, path: &str, item_label: Option<&str>) -> Option<String> {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.label_for(path, item_label),
            Self::Object(rules) => rules.label_for(path),
            Self::List(inner) | Self::Set(inner) => {
                let (index, child) = path
                    .split_once('.')
                    .map_or((path, None), |(index, child)| (index, Some(child)));
                if !is_list_index(index) {
                    return None;
                }
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => inner.label_for(child, None),
                }
            }
            Self::Map(_, inner) => {
                let (_key, child) = path
                    .split_once('.')
                    .map_or((path, None), |(key, child)| (key, Some(child)));
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => inner.label_for(child, None),
                }
            }
            Self::Tuple(schemas) => {
                let (index, child) = path
                    .split_once('.')
                    .map_or((path, None), |(index, child)| (index, Some(child)));
                if !is_list_index(index) {
                    return None;
                }
                let element_schema = index.parse::<usize>().ok().and_then(|pos| schemas.get(pos))?;
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => element_schema.label_for(child, None),
                }
            }
            Self::Values(_) | Self::Value(_) | Self::Password => None,
        }
    }
}

fn descend_with_confirmation<'a>(
    value: &'a InputValue,
    path: &str,
    include_confirmations: bool,
) -> Option<(Vec<String>, Option<&'a InputValue>)> {
    if let Some(found) = crate::http::input::descend_input(value, path.split('.')) {
        return Some((path.split('.').map(str::to_owned).collect(), Some(found)));
    }
    if include_confirmations {
        let confirmation = format!("{path}_confirmation");
        if crate::http::input::descend_input(value, confirmation.split('.')).is_some() {
            return Some((path.split('.').map(str::to_owned).collect(), None));
        }
    }
    None
}

#[derive(Default)]
pub(crate) struct Validation {
    errors: InvalidInput,
    stopped: Vec<String>,
    presentations: IndexMap<String, Presentation>,
    submitted_paths: IndexMap<String, String>,
}

impl Validation {
    fn remember_presentation(&mut self, path: &str, presentation: &Presentation) {
        if presentation.label.is_some() || presentation.invalid.is_some() {
            self.presentations.insert(path.to_owned(), presentation.clone());
        }
    }

    /// Reject a segment path with the `invalid` message, after the rules ran.
    pub(crate) fn reject(&mut self, segments: &[String]) {
        let path = segments.join(".");
        let presentation = self.presentations.get(&path).cloned().unwrap_or_default();
        add_error(
            &mut self.errors,
            &path,
            Message::rule("invalid").render(&path, &presentation, None),
        );
    }

    pub(crate) fn decoding_message(&self, path: &[String], message: &Message) -> String {
        let path = if path.is_empty() {
            "input".to_owned()
        } else {
            self.submitted_path(&path.join("."))
        };
        message.render(
            &path,
            self.presentations.get(&path).unwrap_or(&Presentation::default()),
            None,
        )
    }

    /// The decoded input, or the rule errors joined by decoding errors for fields without rule
    /// errors and outside a field whose rules stopped.
    pub(crate) fn finish<T>(mut self, decoded: Result<T, InvalidInput>) -> Result<T, InvalidInput> {
        let mut errors = std::mem::take(&mut self.errors);
        if let Err(invalid) = &decoded {
            for (field, messages) in invalid.errors() {
                if errors.is_full() {
                    break;
                }
                let field = self.submitted_path(field);
                let has_rule_errors = errors.errors().contains_key(&field);
                let has_stopped_parent = self
                    .stopped
                    .iter()
                    .any(|parent| field.strip_prefix(parent).is_some_and(|rest| rest.starts_with('.')));

                if has_rule_errors || has_stopped_parent {
                    continue;
                }
                for message in messages {
                    errors.add(&field, message);
                }
            }
        }

        match decoded {
            Ok(input) if errors.is_empty() => Ok(input),
            _ => Err(errors),
        }
    }

    // Serde can name the declared field when rejecting a recovery placeholder for an alias...
    fn submitted_path(&self, path: &str) -> String {
        let mut submitted = String::new();
        for segment in path.split('.') {
            if !submitted.is_empty() {
                submitted.push('.');
            }
            submitted.push_str(segment);
            if let Some(alias) = self.submitted_paths.get(&submitted) {
                submitted.clone_from(alias);
            }
        }
        submitted
    }
}

fn collect_referenced_paths(rules: &Rules) -> HashSet<String> {
    let mut referenced = HashSet::new();
    for (declared_name, definition) in &rules.0 {
        for rule in &definition.rules {
            rule.collect_referenced_fields(declared_name, &mut referenced);
        }
        if let Some(each_rules) = &definition.each_rules {
            for rule in each_rules {
                rule.collect_referenced_fields(declared_name, &mut referenced);
            }
        }
    }
    referenced
}

fn is_field_referenced(
    prefix: &str,
    declared_name: &str,
    definition: &Definition,
    local_referenced: &HashSet<String>,
    root_referenced: &HashSet<String>,
) -> bool {
    definition.names(declared_name).any(|candidate| {
        if local_referenced.contains(candidate) {
            return true;
        }
        let full = child_path(prefix, candidate);
        root_referenced.iter().any(|reference| {
            reference == &full
                || full
                    .strip_prefix(reference.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
                || reference
                    .strip_prefix(full.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    })
}

fn with_missing_defaults(input: &InputObject, rules: &Rules, defaults: &InputObject) -> crate::Result<InputObject> {
    let mut effective = input.clone();
    let root_referenced = collect_referenced_paths(rules);
    // 1. For already-submitted top-level fields, recursively fill missing inner fields from each
    //    nested struct's own `#[serde(default)]` attributes (never from parent defaults, and never
    //    fabricating entries into submitted maps).
    for (declared_name, definition) in &rules.0 {
        let Some(existing_key) = definition
            .names(declared_name)
            .find(|candidate| effective.contains_key(*candidate))
            .map(str::to_owned)
        else {
            continue;
        };
        if let Some(schema) = definition.comparison_schema()
            && let Some(value) = effective.get_mut(&existing_key)
        {
            fill_schema_defaults(value, &schema, declared_name, &root_referenced)?;
        }
    }
    // 2. For absent top-level fields, insert the query struct's own default value.
    for (name, value) in defaults {
        let present = rules
            .names(name)
            .into_iter()
            .any(|candidate| effective.contains_key(candidate));
        let allow_null = rules
            .definition(name)
            .is_some_and(|(_, definition)| definition.sometimes);
        if !present && (!value.is_null() || allow_null) {
            effective.insert(name.clone(), value.clone());
        }
    }
    Ok(effective)
}

fn fill_schema_defaults(
    value: &mut InputValue,
    schema: &Schema,
    prefix: &str,
    root_referenced: &HashSet<String>,
) -> crate::Result<()> {
    match schema {
        Schema::Nullable(inner) => {
            if !value.is_null() {
                fill_schema_defaults(value, inner, prefix, root_referenced)?;
            }
        }
        Schema::And(_, inner) => fill_schema_defaults(value, inner, prefix, root_referenced)?,
        Schema::Object(rules) => {
            if let InputValue::Object(object) = value {
                fill_object_defaults(object, rules, prefix, root_referenced)?;
            }
        }
        Schema::List(inner) | Schema::Set(inner) => match value {
            InputValue::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let item_prefix = child_path(prefix, &index.to_string());
                    fill_schema_defaults(item, inner, &item_prefix, root_referenced)?;
                }
            }
            InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => {
                for (key, item) in items.iter_mut() {
                    let item_prefix = child_path(prefix, key);
                    fill_schema_defaults(item, inner, &item_prefix, root_referenced)?;
                }
            }
            _ => {}
        },
        Schema::Map(_, inner) => {
            if let InputValue::Object(items) = value {
                for (key, item) in items.iter_mut() {
                    let item_prefix = child_path(prefix, key);
                    fill_schema_defaults(item, inner, &item_prefix, root_referenced)?;
                }
            }
        }
        Schema::Tuple(schemas) => match value {
            InputValue::Array(items) => {
                for (index, (item, elem_schema)) in items.iter_mut().zip(schemas).enumerate() {
                    let item_prefix = child_path(prefix, &index.to_string());
                    fill_schema_defaults(item, elem_schema, &item_prefix, root_referenced)?;
                }
            }
            InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => {
                let mut keys: Vec<String> = items.keys().cloned().collect();
                keys.sort_by_key(|key| key.parse::<usize>().unwrap_or(usize::MAX));
                for (key, elem_schema) in keys.into_iter().zip(schemas) {
                    if let Some(item) = items.get_mut(&key) {
                        let item_prefix = child_path(prefix, &key);
                        fill_schema_defaults(item, elem_schema, &item_prefix, root_referenced)?;
                    }
                }
            }
            _ => {}
        },
        Schema::Values(_) | Schema::Value(_) | Schema::Password => {}
    }
    Ok(())
}

fn fill_object_defaults(
    object: &mut InputObject,
    rules: &Rules,
    prefix: &str,
    root_referenced: &HashSet<String>,
) -> crate::Result<()> {
    let local_referenced = collect_referenced_paths(rules);
    for (declared_name, definition) in &rules.0 {
        let existing_key = definition
            .names(declared_name)
            .find(|candidate| object.contains_key(*candidate))
            .map(str::to_owned);
        match existing_key {
            Some(key) => {
                if let Some(schema) = definition.comparison_schema()
                    && let Some(value) = object.get_mut(&key)
                {
                    let next_prefix = child_path(prefix, declared_name);
                    fill_schema_defaults(value, &schema, &next_prefix, root_referenced)?;
                }
            }
            None => {
                if let Some(default_fn) = definition.default_value {
                    match default_fn() {
                        __private::DefaultValue::Value(value) => {
                            if !value.is_null() || definition.sometimes {
                                object.insert(declared_name.clone(), value);
                            }
                        }
                        __private::DefaultValue::Absent => {}
                        __private::DefaultValue::Unserializable => {
                            let has_rules = !definition.rules.is_empty()
                                || definition.each_rules.is_some()
                                || definition.children.is_some();
                            if has_rules
                                || is_field_referenced(
                                    prefix,
                                    declared_name,
                                    definition,
                                    &local_referenced,
                                    root_referenced,
                                )
                            {
                                let field_path = child_path(prefix, declared_name);
                                return Err(crate::error::fail(format!(
                                    "query field default for `{field_path}` can't be serialized: derive `serde::Serialize` on its type so validation rules can check it"
                                )));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn strip_failed_lenient<'a>(
    input: &mut InputObject,
    rules: &Rules,
    lenient: Lenient,
    paths: impl Iterator<Item = &'a String>,
) -> bool {
    let mut removed = false;
    for path in paths {
        let root = path.split('.').next().unwrap_or_default();
        if lenient.contains(rules, root) {
            for name in rules.names(root) {
                if input.shift_remove(name).is_some() {
                    removed = true;
                }
            }
        }
    }
    removed
}

fn child_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Whether `key` is a canonical base-10 non-negative list index (no leading zeros or signs).
pub(super) fn is_list_index(key: &str) -> bool {
    match key.as_bytes() {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit) => key.parse::<usize>().is_ok(),
        _ => false,
    }
}

/// Resolves the `index`-th decoded element of a list, matching `typed::deserialize_seq`'s
/// sorted-index order for sparse numeric objects, returning `(submitted_key, value)`.
fn list_item<'a>(value: &'a InputValue, index: &str) -> Option<(String, &'a InputValue)> {
    if !is_list_index(index) {
        return None;
    }
    let position = index.parse::<usize>().ok()?;
    match value {
        InputValue::Array(items) => items.get(position).map(|item| (index.to_owned(), item)),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => {
            let mut entries: Vec<_> = items.iter().collect();
            entries.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
            entries.get(position).map(|(key, item)| ((*key).clone(), *item))
        }
        _ => None,
    }
}

/// The entries that a list's item rules check: an array, or an object whose keys are all canonical
/// list indexes, in submitted order.
fn list_entries(value: &InputValue) -> Option<Vec<(String, &InputValue)>> {
    match value {
        InputValue::Array(items) => Some(array_entries(items)),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => Some(object_entries(items)),
        _ => None,
    }
}

/// The entries of a list or tuple sorted in the same numeric index order `typed::deserialize_seq` uses.
fn sorted_list_entries(value: &InputValue) -> Option<Vec<(String, &InputValue)>> {
    match value {
        InputValue::Array(items) => Some(array_entries(items)),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => {
            let mut entries: Vec<_> = items.iter().collect();
            entries.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
            Some(entries.into_iter().map(|(key, value)| (key.clone(), value)).collect())
        }
        _ => None,
    }
}

fn array_entries(items: &[InputValue]) -> Vec<(String, &InputValue)> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| (index.to_string(), item))
        .collect()
}

fn object_entries(items: &InputObject) -> Vec<(String, &InputValue)> {
    items.iter().map(|(key, value)| (key.clone(), value)).collect()
}

fn shape_message(value: &InputValue) -> Message {
    if value.is_null() {
        Message::rule("required")
    } else {
        Message::rule("array").implied_by_type()
    }
}

async fn validate_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
) -> crate::Result<bool> {
    let bail = rules.iter().any(Rule::is_bail);
    for rule in rules {
        if !rule.implicit() && skips_ordinary_rules(field.value, nullable) {
            continue;
        }
        // As in Laravel Classic, a field that already failed isn't looked up, so it gets one error...
        if rule.queries_database() && validation.errors.errors().contains_key(field.name) {
            continue;
        }
        let messages = rule.failures(field).await?;
        if messages.is_empty() {
            continue;
        }
        for message in messages {
            add_error(&mut validation.errors, field.name, message);
        }
        if bail || rule.stops_on_failure() {
            validation.stopped.push(field.name.to_owned());
            return Ok(false);
        }
    }
    Ok(true)
}

fn skips_ordinary_rules(value: Option<&InputValue>, nullable: bool) -> bool {
    value.is_none_or(|value| (nullable && value.is_null()) || value.as_str().is_some_and(blank))
}

fn add_error(errors: &mut InvalidInput, path: &str, message: String) {
    if !errors
        .errors()
        .get(path)
        .is_some_and(|messages| messages.contains(&message))
    {
        errors.add(path, message);
    }
}

fn blank(value: &str) -> bool {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{b}']).is_empty()
}

/// Request input decoded and validated before the handler runs.
///
/// Take `Valid<T>` as the handler's last argument, because it reads the request body. When the
/// input is invalid, a JSON or API request gets a `422` response, and a browser form gets a
/// redirect back with the errors and old input. To render the form yourself instead, call
/// [`Request::validate`] and match its error.
#[derive(Debug)]
pub struct Valid<T: ValidatesRequest>(pub T);

impl<S, T> FromRequest<S> for Valid<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest,
{
    type Rejection = crate::Error;

    async fn from_request(request: http::Request<Body>, state: &S) -> crate::Result<Self> {
        let request = Request::from_request(request, state).await?;
        Ok(Self(request.validate().await?))
    }
}

/// Validated input together with the request it came from.
///
/// Like [`Valid<T>`], `ValidRequest<T>` validates `T` before the handler runs and reads the request
/// body, so take it as the handler's last argument. It dereferences to `T`, and
/// [`request`](Self::request) returns the request. Use it in a handler that needs both, such as one
/// that also reads the client's IP address.
///
/// ```no_run
/// use laravel::validation::{ValidRequest, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Login {
///     #[validate(required, email)]
///     email: String,
/// }
///
/// async fn login(login: ValidRequest<Login>) -> String {
///     format!("{}|{}", login.email, login.request().ip())
/// }
/// ```
#[derive(Debug)]
pub struct ValidRequest<T: ValidatesRequest> {
    input: T,
    request: Request,
}

impl<T: ValidatesRequest> ValidRequest<T> {
    /// Returns the request the input came from.
    pub const fn request(&self) -> &Request {
        &self.request
    }

    /// Returns the validated input and the request, by value.
    pub fn into_parts(self) -> (T, Request) {
        (self.input, self.request)
    }
}

impl<T: ValidatesRequest> std::ops::Deref for ValidRequest<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.input
    }
}

impl<S, T> FromRequest<S> for ValidRequest<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest,
{
    type Rejection = crate::Error;

    async fn from_request(request: http::Request<Body>, state: &S) -> crate::Result<Self> {
        let request = Request::from_request(request, state).await?;
        let input = request.validate().await?;

        Ok(Self { input, request })
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::hash::BuildHasherDefault;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use indexmap::IndexMap;

    use super::{__private, Sometimes, ValueKind};

    #[test]
    fn monomorphized_value_kind_from_type_handles_scalars_wrappers_maps_and_custom_types() {
        struct Custom;
        type CustomHasher = BuildHasherDefault<std::collections::hash_map::DefaultHasher>;

        assert_eq!(__private::value_kind_from_type::<uuid::Uuid>(), ValueKind::Uuid);
        assert_eq!(__private::value_kind_from_type::<ulid::Ulid>(), ValueKind::Ulid);
        assert_eq!(__private::value_kind_from_type::<PathBuf>(), ValueKind::Path);
        assert_eq!(__private::value_kind_from_type::<Path>(), ValueKind::Path);
        assert_eq!(
            __private::value_kind_from_type::<crate::numeric::Decimal>(),
            ValueKind::Numeric
        );
        assert_eq!(__private::value_kind_from_type::<Duration>(), ValueKind::Duration);
        assert_eq!(
            __private::value_kind_from_type::<crate::time::ExactDuration>(),
            ValueKind::Duration
        );
        assert_eq!(
            __private::value_kind_from_type::<jiff::SignedDuration>(),
            ValueKind::SignedDuration
        );
        assert_eq!(
            __private::value_kind_from_type::<Option<Box<Arc<Sometimes<uuid::Uuid>>>>>(),
            ValueKind::Uuid
        );
        assert_eq!(__private::value_kind_from_type::<Cow<'_, Path>>(), ValueKind::Path);
        assert_eq!(__private::value_kind_from_type::<&uuid::Uuid>(), ValueKind::Uuid);
        assert_eq!(__private::value_kind_from_type::<Custom>(), ValueKind::Raw);
        assert_eq!(__private::value_kind_from_type::<String>(), ValueKind::Raw);

        assert_eq!(
            __private::map_key_kind_from_type::<HashMap<uuid::Uuid, Custom>>(),
            ValueKind::Uuid
        );
        assert_eq!(
            __private::map_key_kind_from_type::<HashMap<uuid::Uuid, Vec<(u32, String)>, CustomHasher>>(),
            ValueKind::Uuid
        );
        assert_eq!(
            __private::map_key_kind_from_type::<Option<BTreeMap<PathBuf, Custom>>>(),
            ValueKind::Path
        );
        assert_eq!(
            __private::map_key_kind_from_type::<IndexMap<crate::numeric::Decimal, Custom>>(),
            ValueKind::Numeric
        );
        assert_eq!(
            __private::map_key_kind_from_type::<HashMap<Custom, uuid::Uuid>>(),
            ValueKind::Raw
        );
        assert_eq!(
            __private::map_key_kind_from_type::<HashSet<uuid::Uuid>>(),
            ValueKind::Raw
        );
    }
}

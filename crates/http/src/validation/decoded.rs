//! Live projection of decoded Rust values for single-interpreter Decode-First validation.

use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher};
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::num::{
    NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8, NonZeroU16, NonZeroU32,
    NonZeroU64, NonZeroU128, NonZeroUsize, Saturating, Wrapping,
};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{
    AtomicBool, AtomicI8, AtomicI16, AtomicI32, AtomicIsize, AtomicU8, AtomicU16, AtomicU32, AtomicUsize, Ordering,
};
#[cfg(target_has_atomic = "64")]
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::numeric::Decimal as RuleDecimal;
use super::presence::{parse_bool, parse_bool_str};
use super::typed;
use super::{Rules, Sometimes, Validate, blank, child_path, sorted_list_entries};
use crate::http::UploadedFile;
use crate::http::input::InputValue;

/// Whether validation runs on a request body (`Valid<T>`) or query parameters (`#[laravel::query]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValidationMode {
    /// Request validation: unsubmitted fields with `#[serde(default)]` don't satisfy presence rules.
    Request,
    /// Query validation: serde defaults are active values for rules and cross-field conditions.
    Query,
}

/// Shared decode metadata passed while projecting a decoded Rust value into [`Decoded`].
#[derive(Clone, Copy, Debug)]
pub struct ProjectContext {
    pub(crate) has_confirmed: bool,
}

impl ProjectContext {
    pub const fn has_confirmed(&self) -> bool {
        self.has_confirmed
    }
}

/// A borrowed [`Decoded`] node from a projected struct, or an on-the-fly [`Decoded::Raw`] /
/// [`Decoded::Missing`] node for untyped or standalone `Rules::validate` lookups.
pub(crate) enum DecodedRef<'a> {
    Borrowed(&'a Decoded<'a>),
    Owned(Decoded<'a>),
}

impl<'a> std::ops::Deref for DecodedRef<'a> {
    type Target = Decoded<'a>;

    fn deref(&self) -> &Decoded<'a> {
        match self {
            Self::Borrowed(decoded) => decoded,
            Self::Owned(decoded) => decoded,
        }
    }
}

/// A live view of a decoded Rust value (or raw [`InputValue`] in standalone `Rules::validate`).
pub enum Decoded<'a> {
    Missing,
    Null,
    Bool(bool),
    Int(i128),
    UInt(u128),
    F32(f32),
    F64(f64),
    Decimal(crate::numeric::Decimal),
    String(String),
    Uuid(uuid::Uuid),
    Ulid(ulid::Ulid),
    Ip(IpAddr),
    SocketAddr(SocketAddr),
    Timestamp(jiff::Timestamp),
    Date(jiff::civil::Date),
    DateTime(jiff::civil::DateTime),
    Time(jiff::civil::Time),
    ZonedDateTime(jiff::ZonedDateTime),
    SignedDuration(jiff::SignedDuration),
    Duration(Duration),
    Path(PathBuf),
    File(UploadedFile),
    Json(Value),
    Struct(DecodedStruct<'a>),
    List(Vec<Decoded<'a>>),
    Set(DecodedSet<'a>),
    Map(DecodedMap<'a>),
    Tuple(Vec<Decoded<'a>>),
    Opaque(OpaqueValue<'a>),
    /// Untyped input, compared as strict JSON (for [`Rules`] without a struct).
    Raw(&'a InputValue),
    /// The submitted input of a type without `PartialEq`, such as a plain enum or a tuple holding
    /// one. Equality compares the input the way decoding reads it, so `"1"` equals `1`.
    Submitted(&'a InputValue),
}

impl fmt::Debug for Decoded<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("Missing"),
            Self::Null => f.write_str("Null"),
            Self::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
            Self::Int(v) => f.debug_tuple("Int").field(v).finish(),
            Self::UInt(v) => f.debug_tuple("UInt").field(v).finish(),
            Self::F32(v) => f.debug_tuple("F32").field(v).finish(),
            Self::F64(v) => f.debug_tuple("F64").field(v).finish(),
            Self::Decimal(v) => f.debug_tuple("Decimal").field(v).finish(),
            Self::String(v) => f.debug_tuple("String").field(v).finish(),
            Self::Uuid(v) => f.debug_tuple("Uuid").field(v).finish(),
            Self::Ulid(v) => f.debug_tuple("Ulid").field(v).finish(),
            Self::Ip(v) => f.debug_tuple("Ip").field(v).finish(),
            Self::SocketAddr(v) => f.debug_tuple("SocketAddr").field(v).finish(),
            Self::Timestamp(v) => f.debug_tuple("Timestamp").field(v).finish(),
            Self::Date(v) => f.debug_tuple("Date").field(v).finish(),
            Self::DateTime(v) => f.debug_tuple("DateTime").field(v).finish(),
            Self::Time(v) => f.debug_tuple("Time").field(v).finish(),
            Self::ZonedDateTime(v) => f.debug_tuple("ZonedDateTime").field(v).finish(),
            Self::SignedDuration(v) => f.debug_tuple("SignedDuration").field(v).finish(),
            Self::Duration(v) => f.debug_tuple("Duration").field(v).finish(),
            Self::Path(v) => f.debug_tuple("Path").field(v).finish(),
            Self::File(v) => f.debug_tuple("File").field(v).finish(),
            Self::Json(v) => f.debug_tuple("Json").field(v).finish(),
            Self::Struct(s) => f.debug_struct("Struct").field("fields", &s.fields).finish(),
            Self::List(items) => f.debug_tuple("List").field(items).finish(),
            Self::Set(set) => f.debug_tuple("Set").field(set).finish(),
            Self::Map(map) => f.debug_tuple("Map").field(map).finish(),
            Self::Tuple(items) => f.debug_tuple("Tuple").field(items).finish(),
            Self::Opaque(op) => f.debug_tuple("Opaque").field(op).finish(),
            Self::Raw(v) => f.debug_tuple("Raw").field(v).finish(),
            Self::Submitted(v) => f.debug_tuple("Submitted").field(v).finish(),
        }
    }
}

pub struct DecodedStruct<'a> {
    pub rules: fn() -> Rules,
    pub fields: IndexMap<&'static str, DecodedField<'a>>,
}

impl fmt::Debug for DecodedStruct<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedStruct").field("fields", &self.fields).finish()
    }
}

pub struct DecodedField<'a> {
    pub value: Decoded<'a>,
    pub is_sometimes: bool,
    pub is_option: bool,
    pub confirm: Option<Box<dyn ConfirmOps + 'a>>,
}

impl fmt::Debug for DecodedField<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedField")
            .field("value", &self.value)
            .field("is_sometimes", &self.is_sometimes)
            .field("is_option", &self.is_option)
            .finish()
    }
}

#[derive(Debug)]
pub struct DecodedSet<'a> {
    pub len: usize,
    pub items: Vec<Decoded<'a>>,
}

#[derive(Debug)]
pub struct DecodedMap<'a> {
    pub len: usize,
    pub entries: Vec<(String, Decoded<'a>, Decoded<'a>)>,
    pub has_colliding_keys: bool,
}

/// Type-erased confirmation check that decodes `<field>_confirmation` as the exact field type `T`.
pub trait ConfirmOps: Send + Sync {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>);
}

/// Type-erased operations for user types that don't implement [`Project`].
pub trait OpaqueOps: Send + Sync {
    fn type_name(&self) -> &'static str;
    fn as_any(&self) -> &dyn Any;
    fn eq_other(&self, other: &dyn OpaqueOps) -> Option<bool>;
    fn hash_into(&self, state: &mut dyn Hasher) -> bool;
    fn is_hashable(&self) -> bool;
    fn matches_input(&self, input: &InputValue) -> Option<bool>;
    fn key_string(&self) -> Option<String>;
}

/// A value of a user type that doesn't implement [`Project`].
pub enum OpaqueValue<'a> {
    /// A type with `PartialEq`, compared through its own equality. Text and number rules read the
    /// submitted `raw` value, since the type itself has no text form.
    Comparable {
        ops: Box<dyn OpaqueOps + 'a>,
        raw: Option<&'a InputValue>,
    },
    /// A default value of a type without `PartialEq`, which no rule can compare. A submitted value
    /// of such a type projects as [`Decoded::Submitted`] instead.
    Uncomparable { type_name: &'static str },
}

impl fmt::Debug for OpaqueValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Comparable { ops, .. } => write!(f, "Comparable({})", ops.type_name()),
            Self::Uncomparable { type_name } => write!(f, "Uncomparable({type_name})"),
        }
    }
}

struct EqHashOpaque<'a, T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static>(&'a T);

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static> OpaqueOps for EqHashOpaque<'_, T> {
    fn type_name(&self) -> &'static str {
        std::any::type_name::<T>()
    }

    fn as_any(&self) -> &dyn Any {
        self.0
    }

    fn eq_other(&self, other: &dyn OpaqueOps) -> Option<bool> {
        other.as_any().downcast_ref::<T>().map(|other| self.0 == other)
    }

    fn hash_into(&self, mut state: &mut dyn Hasher) -> bool {
        self.0.hash(&mut state);
        true
    }

    fn is_hashable(&self) -> bool {
        true
    }

    fn matches_input(&self, input: &InputValue) -> Option<bool> {
        Some(typed::deserialize_value::<T>(input).is_ok_and(|expected| self.0 == &expected))
    }

    fn key_string(&self) -> Option<String> {
        self.as_any().downcast_ref::<String>().cloned()
    }
}

struct PartialEqOpaque<'a, T: PartialEq + DeserializeOwned + Sync + 'static>(&'a T);

impl<T: PartialEq + DeserializeOwned + Sync + 'static> OpaqueOps for PartialEqOpaque<'_, T> {
    fn type_name(&self) -> &'static str {
        std::any::type_name::<T>()
    }

    fn as_any(&self) -> &dyn Any {
        self.0
    }

    fn eq_other(&self, other: &dyn OpaqueOps) -> Option<bool> {
        other.as_any().downcast_ref::<T>().map(|other| self.0 == other)
    }

    fn hash_into(&self, _state: &mut dyn Hasher) -> bool {
        false
    }

    fn is_hashable(&self) -> bool {
        false
    }

    fn matches_input(&self, input: &InputValue) -> Option<bool> {
        Some(typed::deserialize_value::<T>(input).is_ok_and(|expected| self.0 == &expected))
    }

    fn key_string(&self) -> Option<String> {
        self.as_any().downcast_ref::<String>().cloned()
    }
}

struct TypedConfirm<'a, T: DeserializeOwned + Sync + 'static> {
    value: &'a T,
    eq: fn(&T, &T) -> bool,
}

impl<T: DeserializeOwned + Sync + 'static> ConfirmOps for TypedConfirm<'_, T> {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>) {
        let (decoded, passwords) = typed::deserialize_value_with_passwords::<T>(confirmation);
        let matched = decoded.is_ok_and(|other| (self.eq)(self.value, &other));
        (matched, passwords)
    }
}

struct ProjectConfirm<'a, T: Project + DeserializeOwned + Sync + 'static>(&'a T);

impl<T: Project + DeserializeOwned + Sync + 'static> ConfirmOps for ProjectConfirm<'_, T> {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>) {
        let (decoded, passwords) = typed::deserialize_value_with_passwords::<T>(confirmation);
        let ctx = ProjectContext { has_confirmed: false };
        let matched = decoded.is_ok_and(|other| {
            let left = self.0.project(None, "", &ctx);
            let right = other.project(Some(confirmation), "", &ctx);
            left == right
        });
        (matched, passwords)
    }
}

impl<'a> Decoded<'a> {
    /// Drops any borrow tied to a short-lived guard (`Cell`, `RefCell`, `Mutex`, `RwLock`) by
    /// keeping owned values and turning borrowed `Opaque`/`Raw` leaves into uncomparable markers.
    pub(crate) fn into_static(self) -> Decoded<'static> {
        match self {
            Self::Missing => Decoded::Missing,
            Self::Null => Decoded::Null,
            Self::Bool(v) => Decoded::Bool(v),
            Self::Int(v) => Decoded::Int(v),
            Self::UInt(v) => Decoded::UInt(v),
            Self::F32(v) => Decoded::F32(v),
            Self::F64(v) => Decoded::F64(v),
            Self::Decimal(v) => Decoded::Decimal(v),
            Self::String(v) => Decoded::String(v),
            Self::Uuid(v) => Decoded::Uuid(v),
            Self::Ulid(v) => Decoded::Ulid(v),
            Self::Ip(v) => Decoded::Ip(v),
            Self::SocketAddr(v) => Decoded::SocketAddr(v),
            Self::Timestamp(v) => Decoded::Timestamp(v),
            Self::Date(v) => Decoded::Date(v),
            Self::DateTime(v) => Decoded::DateTime(v),
            Self::Time(v) => Decoded::Time(v),
            Self::ZonedDateTime(v) => Decoded::ZonedDateTime(v),
            Self::SignedDuration(v) => Decoded::SignedDuration(v),
            Self::Duration(v) => Decoded::Duration(v),
            Self::Path(v) => Decoded::Path(v),
            Self::File(v) => Decoded::File(v),
            Self::Json(v) => Decoded::Json(v),
            Self::Struct(s) => Decoded::Struct(DecodedStruct {
                rules: s.rules,
                fields: s
                    .fields
                    .into_iter()
                    .map(|(k, field)| {
                        (
                            k,
                            DecodedField {
                                value: field.value.into_static(),
                                is_sometimes: field.is_sometimes,
                                is_option: field.is_option,
                                confirm: None,
                            },
                        )
                    })
                    .collect(),
            }),
            Self::List(items) => Decoded::List(items.into_iter().map(Self::into_static).collect()),
            Self::Set(set) => Decoded::Set(DecodedSet {
                len: set.len,
                items: set.items.into_iter().map(Self::into_static).collect(),
            }),
            Self::Map(map) => Decoded::Map(DecodedMap {
                len: map.len,
                entries: map
                    .entries
                    .into_iter()
                    .map(|(raw_key, key, value)| (raw_key, key.into_static(), value.into_static()))
                    .collect(),
                has_colliding_keys: map.has_colliding_keys,
            }),
            Self::Tuple(items) => Decoded::Tuple(items.into_iter().map(Self::into_static).collect()),
            Self::Opaque(OpaqueValue::Comparable { ops, .. }) => Decoded::Opaque(OpaqueValue::Uncomparable {
                type_name: ops.type_name(),
            }),
            Self::Opaque(OpaqueValue::Uncomparable { type_name }) => {
                Decoded::Opaque(OpaqueValue::Uncomparable { type_name })
            }
            Self::Raw(raw) | Self::Submitted(raw) => Decoded::Json(raw.to_json().unwrap_or(Value::Null)),
        }
    }

    /// The first type inside this value that implements `PartialEq` but not `Hash`, which
    /// `distinct` can only compare pair by pair.
    pub(crate) fn unhashable_type(&self) -> Option<&'static str> {
        match self {
            Self::Opaque(OpaqueValue::Comparable { ops, .. }) => (!ops.is_hashable()).then(|| ops.type_name()),
            Self::Struct(s) => s.fields.values().find_map(|field| field.value.unhashable_type()),
            Self::List(items) | Self::Tuple(items) => items.iter().find_map(Self::unhashable_type),
            Self::Set(set) => set.items.iter().find_map(Self::unhashable_type),
            Self::Map(map) => map
                .entries
                .iter()
                .find_map(|(_, key, value)| key.unhashable_type().or_else(|| value.unhashable_type())),
            _ => None,
        }
    }

    pub(crate) fn is_null(&self) -> bool {
        matches!(
            self,
            Self::Null | Self::Json(Value::Null) | Self::Raw(InputValue::Null) | Self::Submitted(InputValue::Null)
        )
    }

    pub(crate) fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub(crate) fn is_filled(&self) -> bool {
        match self {
            Self::Missing | Self::Null => false,
            Self::String(text) => !blank(text),
            Self::List(items) => !items.is_empty(),
            Self::Set(set) => set.len > 0,
            Self::Map(map) => map.len > 0,
            Self::Tuple(items) => !items.is_empty(),
            Self::Struct(s) => !s.fields.is_empty(),
            Self::Json(value) => match value {
                Value::Null => false,
                Value::String(text) => !blank(text),
                Value::Array(items) => !items.is_empty(),
                Value::Object(map) => !map.is_empty(),
                _ => true,
            },
            Self::Raw(value) | Self::Submitted(value) => super::presence::raw_filled(Some(value)),
            Self::Opaque(OpaqueValue::Comparable { raw: Some(raw), .. }) => super::presence::raw_filled(Some(raw)),
            _ => true,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            Self::Json(Value::String(text)) => Some(text),
            Self::Raw(InputValue::String(text)) | Self::Submitted(InputValue::String(text)) => Some(text),
            Self::Opaque(OpaqueValue::Comparable {
                raw: Some(InputValue::String(text)),
                ..
            }) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn is_string_like(&self) -> bool {
        matches!(
            self,
            Self::String(_)
                | Self::Uuid(_)
                | Self::Ulid(_)
                | Self::Ip(_)
                | Self::SocketAddr(_)
                | Self::Timestamp(_)
                | Self::Date(_)
                | Self::DateTime(_)
                | Self::Time(_)
                | Self::ZonedDateTime(_)
                | Self::SignedDuration(_)
                | Self::Path(_)
                | Self::Json(Value::String(_))
                | Self::Raw(InputValue::String(_))
                | Self::Submitted(InputValue::String(_))
        )
    }

    /// The string representation for text/format rules (`email`, `uuid`, `ip`, `regex`, etc.) on
    /// decoded string or parsed string-based Rust types.
    pub(crate) fn text_representation(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::String(text) => Some(Cow::Borrowed(text)),
            Self::Uuid(value) => Some(Cow::Owned(value.hyphenated().to_string())),
            Self::Ulid(value) => Some(Cow::Owned(value.to_string())),
            Self::Ip(value) => Some(Cow::Owned(value.to_string())),
            Self::SocketAddr(value) => Some(Cow::Owned(value.to_string())),
            Self::Timestamp(value) => Some(Cow::Owned(value.to_string())),
            Self::Date(value) => Some(Cow::Owned(value.to_string())),
            Self::DateTime(value) => Some(Cow::Owned(value.to_string())),
            Self::Time(value) => Some(Cow::Owned(value.to_string())),
            Self::ZonedDateTime(value) => Some(Cow::Owned(value.to_string())),
            Self::SignedDuration(value) => Some(Cow::Owned(value.to_string())),
            Self::Path(value) => value.to_str().map(Cow::Borrowed),
            Self::Json(Value::String(text)) => Some(Cow::Borrowed(text)),
            Self::Raw(InputValue::String(text)) | Self::Submitted(InputValue::String(text)) => {
                Some(Cow::Borrowed(text))
            }
            Self::Opaque(OpaqueValue::Comparable {
                raw: Some(InputValue::String(text)),
                ..
            }) => Some(Cow::Borrowed(text)),
            _ => None,
        }
    }

    /// Canonical text for string-or-number rules (`alpha_num`, `alpha_dash`, `regex`, `digits`,
    /// `starts_with`, `ends_with`).
    pub(crate) fn numeric_or_text(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Int(n) => Some(Cow::Owned(n.to_string())),
            Self::UInt(n) => Some(Cow::Owned(n.to_string())),
            Self::F32(n) => RuleDecimal::parse(&n.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::F64(n) => RuleDecimal::parse(&n.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::Decimal(d) => RuleDecimal::parse(&d.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::Json(Value::Number(n)) => Some(Cow::Owned(if n.is_f64() {
                super::messages::float_text(n.as_f64()?)
            } else {
                n.to_string()
            })),
            Self::Raw(InputValue::Number(n)) | Self::Submitted(InputValue::Number(n)) => {
                Some(Cow::Owned(if n.is_f64() {
                    super::messages::float_text(n.as_f64()?)
                } else {
                    n.to_string()
                }))
            }
            other => other.text_representation(),
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(1) | Self::UInt(1) => Some(true),
            Self::Int(0) | Self::UInt(0) => Some(false),
            Self::String(text) => parse_bool_str(text),
            Self::Json(value) => parse_bool(&InputValue::from(value.clone())),
            Self::Raw(value) | Self::Submitted(value) => parse_bool(value),
            Self::Opaque(OpaqueValue::Comparable { raw: Some(raw), .. }) => parse_bool(raw),
            _ => None,
        }
    }

    pub(super) fn as_rule_decimal(&self) -> Option<RuleDecimal> {
        match self {
            Self::Int(n) => RuleDecimal::parse(&n.to_string()),
            Self::UInt(n) => RuleDecimal::parse(&n.to_string()),
            Self::F32(n) => n.is_finite().then(|| RuleDecimal::parse(&n.to_string())).flatten(),
            Self::F64(n) => n.is_finite().then(|| RuleDecimal::parse(&n.to_string())).flatten(),
            Self::Decimal(d) => RuleDecimal::parse(&d.to_string()),
            Self::String(text) => RuleDecimal::parse(text),
            Self::Json(Value::Number(n)) => RuleDecimal::parse(n.as_str()),
            Self::Json(Value::String(text)) => RuleDecimal::parse(text),
            Self::Raw(value) | Self::Submitted(value) => RuleDecimal::from_value(Some(value)),
            Self::Opaque(OpaqueValue::Comparable { raw: Some(raw), .. }) => RuleDecimal::from_value(Some(raw)),
            _ => None,
        }
    }

    pub(crate) fn display_for_message(&self, raw: Option<&InputValue>) -> String {
        if let Some(raw) = raw {
            return super::messages::display_value(raw);
        }
        match self {
            Self::Missing | Self::Null => "empty".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::UInt(n) => n.to_string(),
            Self::F32(n) => super::messages::float_text(f64::from(*n)),
            Self::F64(n) => super::messages::float_text(*n),
            Self::Decimal(d) => d.to_string(),
            Self::String(s) => s.clone(),
            Self::Uuid(u) => u.to_string(),
            Self::Ulid(u) => u.to_string(),
            Self::Ip(ip) => ip.to_string(),
            Self::SocketAddr(a) => a.to_string(),
            Self::Timestamp(t) => t.to_string(),
            Self::Date(d) => d.to_string(),
            Self::DateTime(dt) => dt.to_string(),
            Self::Time(t) => t.to_string(),
            Self::ZonedDateTime(z) => z.to_string(),
            Self::SignedDuration(d) => d.to_string(),
            Self::Duration(d) => format!("{d:?}"),
            Self::Path(p) => p.display().to_string(),
            Self::File(f) => f.client_name().to_owned(),
            Self::Json(v) => super::messages::display_value(&InputValue::from(v.clone())),
            Self::Raw(v) | Self::Submitted(v) => super::messages::display_value(v),
            Self::Struct(_) | Self::List(_) | Self::Set(_) | Self::Map(_) | Self::Tuple(_) => "array".to_owned(),
            Self::Opaque(_) => "value".to_owned(),
        }
    }

    /// Checks whether this decoded value equals a choice string from `one_of` / `not_one_of`.
    pub(crate) fn matches_choice(&self, expected: &str) -> crate::Result<bool> {
        Ok(match self {
            Self::Missing => false,
            Self::Null => expected.is_empty(),
            Self::Bool(actual) => parse_bool_str(expected) == Some(*actual),
            Self::Int(_) | Self::UInt(_) | Self::Decimal(_) => {
                RuleDecimal::parse(expected).is_some_and(|exp| self.as_rule_decimal().as_ref() == Some(&exp))
            }
            Self::F32(actual) => {
                #[expect(clippy::cast_possible_truncation, reason = "matches f32 decoding")]
                let parsed = expected
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite());
                parsed.is_some_and(|exp| *actual == exp)
            }
            Self::F64(actual) => expected
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .is_some_and(|exp| *actual == exp),
            Self::String(actual) => actual == expected,
            Self::Uuid(actual) => uuid::Uuid::try_parse(expected).ok() == Some(*actual),
            Self::Ulid(actual) => {
                super::text::ulid(expected) && ulid::Ulid::from_string(expected).ok() == Some(*actual)
            }
            Self::Ip(actual) => expected.parse::<IpAddr>().ok() == Some(*actual),
            Self::SocketAddr(actual) => expected.parse::<SocketAddr>().ok() == Some(*actual),
            Self::Timestamp(actual) => expected.parse::<jiff::Timestamp>().ok() == Some(*actual),
            Self::Date(actual) => expected.parse::<jiff::civil::Date>().ok() == Some(*actual),
            Self::DateTime(actual) => expected.parse::<jiff::civil::DateTime>().ok() == Some(*actual),
            Self::Time(actual) => expected.parse::<jiff::civil::Time>().ok() == Some(*actual),
            Self::ZonedDateTime(actual) => expected.parse::<jiff::ZonedDateTime>().ok().as_ref() == Some(actual),
            Self::SignedDuration(actual) => expected.parse::<jiff::SignedDuration>().ok() == Some(*actual),
            Self::Path(actual) => Path::new(expected) == actual.as_path(),
            Self::Opaque(OpaqueValue::Comparable { ops, .. }) => ops
                .matches_input(&InputValue::String(expected.to_owned()))
                .unwrap_or(false),
            Self::Opaque(OpaqueValue::Uncomparable { type_name }) => {
                return Err(uncomparable_default_error(type_name));
            }
            Self::Raw(raw) | Self::Submitted(raw) => {
                super::text::raw_scalar_text(raw).is_some_and(|text| text == expected)
            }
            Self::Json(value) => {
                let input = InputValue::from(value.clone());
                super::text::raw_scalar_text(&input).is_some_and(|text| text == expected)
            }
            Self::Duration(_)
            | Self::File(_)
            | Self::Struct(_)
            | Self::List(_)
            | Self::Set(_)
            | Self::Map(_)
            | Self::Tuple(_) => false,
        })
    }

    /// Checks whether this decoded value matches a rule condition value (`required_if`, `prohibited_if`,
    /// `contains`, `doesnt_contain`, etc.).
    pub(crate) fn matches_condition(&self, expected: &Value) -> crate::Result<bool> {
        if let Self::Opaque(OpaqueValue::Comparable { ops, .. }) = self {
            let input = InputValue::from(expected.clone());
            return Ok(ops.matches_input(&input).unwrap_or(false));
        }
        if let Self::Opaque(OpaqueValue::Uncomparable { type_name }) = self {
            return Err(uncomparable_default_error(type_name));
        }
        if let Self::Raw(raw) | Self::Submitted(raw) = self {
            return Ok(raw_matches_condition(raw, expected));
        }
        if let Self::Json(json) = self {
            let raw = InputValue::from(json.clone());
            return Ok(raw_matches_condition(&raw, expected));
        }

        Ok(match expected {
            Value::Null => self.is_null() || self.is_missing(),
            Value::Bool(exp) => self.as_bool() == Some(*exp),
            Value::Number(exp) => match self {
                Self::Bool(actual) => match exp.as_i64() {
                    Some(1) => *actual,
                    Some(0) => !*actual,
                    _ => false,
                },
                Self::F32(actual) => {
                    #[expect(clippy::cast_possible_truncation, reason = "matches f32 decoding")]
                    let parsed = exp.as_f64().map(|n| n as f32).filter(|n| n.is_finite());
                    parsed.is_some_and(|n| *actual == n)
                }
                Self::F64(actual) => exp.as_f64().filter(|n| n.is_finite()).is_some_and(|n| *actual == n),
                Self::Int(_) | Self::UInt(_) | Self::Decimal(_) | Self::String(_) => {
                    RuleDecimal::parse(exp.as_str()).is_some_and(|n| self.as_rule_decimal().as_ref() == Some(&n))
                }
                _ => false,
            },
            Value::String(exp) => match self {
                Self::String(actual) => actual == exp,
                Self::Bool(actual) => parse_bool_str(exp) == Some(*actual),
                Self::Int(_)
                | Self::UInt(_)
                | Self::Decimal(_)
                | Self::F32(_)
                | Self::F64(_)
                | Self::Uuid(_)
                | Self::Ulid(_)
                | Self::Ip(_)
                | Self::SocketAddr(_)
                | Self::Timestamp(_)
                | Self::Date(_)
                | Self::DateTime(_)
                | Self::Time(_)
                | Self::ZonedDateTime(_)
                | Self::SignedDuration(_)
                | Self::Path(_) => self.matches_choice(exp)?,
                _ => false,
            },
            Value::Array(exp_items) => match self {
                Self::List(items) | Self::Tuple(items) => {
                    if items.len() != exp_items.len() {
                        return Ok(false);
                    }
                    for (item, exp) in items.iter().zip(exp_items) {
                        if !item.matches_condition(exp)? {
                            return Ok(false);
                        }
                    }
                    true
                }
                Self::Set(set) => {
                    let mut matched = vec![false; set.items.len()];
                    for exp in exp_items {
                        let mut found = false;
                        for (idx, item) in set.items.iter().enumerate() {
                            if item.matches_condition(exp)? {
                                matched[idx] = true;
                                found = true;
                            }
                        }
                        if !found {
                            return Ok(false);
                        }
                    }
                    matched.into_iter().all(|m| m)
                }
                _ => false,
            },
            Value::Object(exp_map) => match self {
                Self::Duration(actual) => {
                    let input = InputValue::from(expected.clone());
                    typed::deserialize_value::<Duration>(&input).ok() == Some(*actual)
                }
                Self::Struct(s) => {
                    for (name, field) in &s.fields {
                        let exp_val = exp_map.get(*name).unwrap_or(&Value::Null);
                        if !field.value.matches_condition(exp_val)? {
                            return Ok(false);
                        }
                    }
                    true
                }
                Self::Map(map) => {
                    if map.len != exp_map.len() {
                        return Ok(false);
                    }
                    for (key_str, _, val) in &map.entries {
                        let Some(exp_val) = exp_map.get(key_str) else {
                            return Ok(false);
                        };
                        if !val.matches_condition(exp_val)? {
                            return Ok(false);
                        }
                    }
                    true
                }
                _ => false,
            },
        })
    }

    /// Strict membership comparison for `contains` / `doesnt_contain` (preserves JSON types on untyped `Raw`).
    pub(crate) fn matches_member(&self, expected: &InputValue) -> crate::Result<bool> {
        match self {
            Self::Raw(raw) => Ok(raw_strict_eq(raw, expected)),
            Self::Submitted(raw) => Ok(Loose::of(raw) == Loose::of(expected)),
            Self::Json(json) => Ok(raw_strict_eq(&InputValue::from(json.clone()), expected)),
            Self::String(actual) => Ok(expected.as_str() == Some(actual.as_str())),
            Self::Opaque(OpaqueValue::Comparable { ops, .. }) => Ok(ops.matches_input(expected).unwrap_or(false)),
            Self::Opaque(OpaqueValue::Uncomparable { type_name }) => Err(uncomparable_default_error(type_name)),
            other => match expected.to_json() {
                Some(json) => other.matches_condition(&json),
                None => match (other, expected) {
                    (Self::File(a), InputValue::File(b)) => Ok(a.same(b)),
                    _ => Ok(false),
                },
            },
        }
    }

    /// Compares this decoded value against a submitted confirmation `InputValue`.
    pub(crate) fn matches_confirmation(&self, confirmation: &InputValue) -> crate::Result<bool> {
        match self {
            Self::Raw(raw) => Ok(raw_strict_eq(raw, confirmation)),
            Self::Submitted(raw) => Ok(Loose::of(raw) == Loose::of(confirmation)),
            Self::Json(json) => Ok(raw_strict_eq(&InputValue::from(json.clone()), confirmation)),
            Self::String(actual) => Ok(confirmation.as_str() == Some(actual.as_str())),
            Self::File(actual) => Ok(confirmation.as_file().is_some_and(|other| actual.same(other))),
            other => other.matches_member(confirmation),
        }
    }

    /// Looks up a child path (e.g. `shipping.country`, `items.0.sku`) inside this decoded tree.
    pub(crate) fn get_path<'s>(&'s self, path: &str, rules: &Rules) -> Option<(&'s Decoded<'a>, bool, bool)> {
        if let Some((head, tail)) = path.split_once('.') {
            let (child, _, _) = self.step_segment(head, rules)?;
            let child_rules = match child {
                Self::Struct(s) => Some((s.rules)()),
                _ => None,
            };
            let empty = Rules::new();
            return child.get_path(tail, child_rules.as_ref().unwrap_or(&empty));
        }
        self.step_segment(path, rules)
    }

    fn step_segment<'s>(&'s self, segment: &str, rules: &Rules) -> Option<(&'s Decoded<'a>, bool, bool)> {
        match self {
            Self::Struct(s) => {
                let primary = rules.primary_name(segment);
                s.fields
                    .get(primary)
                    .or_else(|| s.fields.get(segment))
                    .map(|field| (&field.value, field.is_sometimes, field.is_option))
            }
            Self::List(items) | Self::Tuple(items) => {
                if !super::is_list_index(segment) {
                    return None;
                }
                let idx = segment.parse::<usize>().ok()?;
                items.get(idx).map(|item| (item, false, false))
            }
            Self::Map(map) => map
                .entries
                .iter()
                .find(|(key, _, _)| key == segment)
                .map(|(_, _, val)| (val, false, false)),
            _ => None,
        }
    }
}

/// Submitted input in the form decoding reads it: numbers, numeric strings, and boolean words such
/// as `"on"` all become a canonical decimal, so input that decodes to the same value compares equal.
#[derive(PartialEq, Eq, Hash)]
enum Loose {
    Null,
    Number(String),
    Text(String),
    List(Vec<Self>),
    Object(Vec<(String, Self)>),
    File(String, u64),
}

impl Loose {
    fn of(value: &InputValue) -> Self {
        let number = |text: &str| RuleDecimal::parse(text).and_then(|d| d.canonical_text());
        match value {
            InputValue::Null => Self::Null,
            InputValue::Bool(b) => Self::Number(u8::from(*b).to_string()),
            InputValue::Number(n) => number(n.as_str()).map_or_else(|| Self::Text(n.to_string()), Self::Number),
            InputValue::String(text) => number(text)
                .or_else(|| parse_bool_str(text).map(|b| u8::from(b).to_string()))
                .map_or_else(|| Self::Text(text.clone()), Self::Number),
            InputValue::Array(items) => Self::List(items.iter().map(Self::of).collect()),
            InputValue::Object(map) => {
                let mut entries: Vec<_> = map.iter().map(|(k, v)| (k.clone(), Self::of(v))).collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Self::Object(entries)
            }
            InputValue::File(file) => Self::File(file.client_name().to_owned(), file.size()),
        }
    }
}

fn uncomparable_default_error(type_name: &str) -> crate::Error {
    crate::error::fail(format!(
        "default value of type `{type_name}` can't be compared: derive `PartialEq` on its type so validation rules can check it"
    ))
}

fn raw_matches_condition(actual: &InputValue, expected: &Value) -> bool {
    match expected {
        Value::Bool(expected) => parse_bool(actual) == Some(*expected),
        Value::Number(expected) => RuleDecimal::parse(expected.as_str())
            .is_some_and(|expected| RuleDecimal::from_value(Some(actual)).as_ref() == Some(&expected)),
        Value::Null => actual.is_null(),
        Value::String(expected) => actual.as_str() == Some(expected.as_str()),
        Value::Array(_) | Value::Object(_) => raw_strict_eq(actual, &InputValue::from(expected.clone())),
    }
}

pub(crate) fn raw_strict_eq(left: &InputValue, right: &InputValue) -> bool {
    match (left, right) {
        (InputValue::Null, InputValue::Null) => true,
        (InputValue::Bool(a), InputValue::Bool(b)) => a == b,
        (InputValue::Number(a), InputValue::Number(b)) => super::numeric::same_number(a, b),
        (InputValue::String(a), InputValue::String(b)) => a == b,
        (InputValue::File(a), InputValue::File(b)) => a.same(b),
        (InputValue::Array(a), InputValue::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(l, r)| raw_strict_eq(l, r))
        }
        (InputValue::Object(a), InputValue::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, lv)| b.get(k).is_some_and(|rv| raw_strict_eq(lv, rv)))
        }
        _ => false,
    }
}

fn hash_raw_input<H: Hasher>(value: &InputValue, state: &mut H) {
    match value {
        InputValue::Null => 0_u8.hash(state),
        InputValue::Bool(b) => {
            1_u8.hash(state);
            b.hash(state);
        }
        InputValue::Number(n) => {
            2_u8.hash(state);
            n.is_f64().hash(state);
            if let Some(d) = RuleDecimal::parse(n.as_str()) {
                d.hash(state);
            } else {
                n.as_str().hash(state);
            }
        }
        InputValue::String(s) => {
            3_u8.hash(state);
            s.hash(state);
        }
        InputValue::File(f) => {
            4_u8.hash(state);
            f.size().hash(state);
            f.client_name().hash(state);
        }
        InputValue::Array(items) => {
            5_u8.hash(state);
            items.len().hash(state);
            for item in items {
                hash_raw_input(item, state);
            }
        }
        InputValue::Object(map) => {
            6_u8.hash(state);
            map.len().hash(state);
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(k, _)| *k);
            for (k, v) in entries {
                k.hash(state);
                hash_raw_input(v, state);
            }
        }
    }
}

fn is_numeric_decoded(d: &Decoded<'_>) -> bool {
    matches!(
        d,
        Decoded::Int(_) | Decoded::UInt(_) | Decoded::F32(_) | Decoded::F64(_) | Decoded::Decimal(_)
    )
}

impl PartialEq for Decoded<'_> {
    fn eq(&self, other: &Self) -> bool {
        if is_numeric_decoded(self) && is_numeric_decoded(other) {
            return match (self, other) {
                (Self::F32(a), Self::F32(b)) => a == b,
                (Self::F64(a), Self::F64(b)) => a == b,
                (Self::Decimal(a), Self::Decimal(b)) => a == b,
                (Self::Int(a), Self::Int(b)) => a == b,
                (Self::UInt(a), Self::UInt(b)) => a == b,
                _ => match (self.as_rule_decimal(), other.as_rule_decimal()) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                },
            };
        }
        match (self, other) {
            (Self::Missing, Self::Missing)
            | (Self::Null, Self::Null)
            | (Self::Null, Self::Raw(InputValue::Null))
            | (Self::Raw(InputValue::Null), Self::Null)
            | (Self::Null, Self::Json(Value::Null))
            | (Self::Json(Value::Null), Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Uuid(a), Self::Uuid(b)) => a == b,
            (Self::Ulid(a), Self::Ulid(b)) => a == b,
            (Self::Ip(a), Self::Ip(b)) => a == b,
            (Self::SocketAddr(a), Self::SocketAddr(b)) => a == b,
            (Self::Timestamp(a), Self::Timestamp(b)) => a == b,
            (Self::Date(a), Self::Date(b)) => a == b,
            (Self::DateTime(a), Self::DateTime(b)) => a == b,
            (Self::Time(a), Self::Time(b)) => a == b,
            (Self::ZonedDateTime(a), Self::ZonedDateTime(b)) => a == b,
            (Self::SignedDuration(a), Self::SignedDuration(b)) => a == b,
            (Self::Duration(a), Self::Duration(b)) => a == b,
            (Self::Path(a), Self::Path(b)) => a == b,
            (Self::File(a), Self::File(b)) => a.same(b),
            (Self::Json(a), Self::Json(b)) => raw_strict_eq(&InputValue::from(a.clone()), &InputValue::from(b.clone())),
            (Self::Raw(a), Self::Raw(b)) => raw_strict_eq(a, b),
            (Self::Submitted(a), Self::Submitted(b)) => Loose::of(a) == Loose::of(b),
            (Self::Struct(a), Self::Struct(b)) => {
                a.fields.len() == b.fields.len()
                    && a.fields
                        .iter()
                        .all(|(k, fa)| b.fields.get(k).is_some_and(|fb| fa.value == fb.value))
            }
            (Self::List(a), Self::List(b)) | (Self::Tuple(a), Self::Tuple(b)) => a == b,
            // Hash lookups keep comparing large sets and maps linear...
            (Self::Set(a), Self::Set(b)) => {
                let items: HashSet<&Decoded<'_>> = b.items.iter().collect();
                a.len == b.len && a.items.iter().all(|item| items.contains(item))
            }
            (Self::Map(a), Self::Map(b)) => {
                let entries: HashSet<(&Decoded<'_>, &Decoded<'_>)> = b.entries.iter().map(|(_, k, v)| (k, v)).collect();
                a.len == b.len && a.entries.iter().all(|(_, k, v)| entries.contains(&(k, v)))
            }
            (
                Self::Opaque(OpaqueValue::Comparable { ops: a, .. }),
                Self::Opaque(OpaqueValue::Comparable { ops: b, .. }),
            ) => a.eq_other(&**b).unwrap_or(false),
            _ => false,
        }
    }
}

impl Eq for Decoded<'_> {}

impl Hash for Decoded<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if is_numeric_decoded(self) {
            10_u8.hash(state);
            if let Some(d) = self.as_rule_decimal() {
                d.hash(state);
            }
            return;
        }
        if self.is_null() {
            1_u8.hash(state);
            return;
        }
        match self {
            Self::Missing => 0_u8.hash(state),
            Self::Null => 1_u8.hash(state),
            Self::Bool(v) => {
                2_u8.hash(state);
                v.hash(state);
            }
            Self::String(v) => {
                3_u8.hash(state);
                v.hash(state);
            }
            Self::Uuid(v) => {
                4_u8.hash(state);
                v.hash(state);
            }
            Self::Ulid(v) => {
                5_u8.hash(state);
                v.hash(state);
            }
            Self::Ip(v) => {
                6_u8.hash(state);
                v.hash(state);
            }
            Self::SocketAddr(v) => {
                7_u8.hash(state);
                v.hash(state);
            }
            Self::Timestamp(v) => {
                8_u8.hash(state);
                v.hash(state);
            }
            Self::Date(v) => {
                9_u8.hash(state);
                v.hash(state);
            }
            Self::DateTime(v) => {
                11_u8.hash(state);
                v.hash(state);
            }
            Self::Time(v) => {
                12_u8.hash(state);
                v.hash(state);
            }
            Self::ZonedDateTime(v) => {
                13_u8.hash(state);
                v.hash(state);
            }
            Self::SignedDuration(v) => {
                14_u8.hash(state);
                v.hash(state);
            }
            Self::Duration(v) => {
                15_u8.hash(state);
                v.hash(state);
            }
            Self::Path(v) => {
                16_u8.hash(state);
                v.hash(state);
            }
            Self::File(v) => {
                17_u8.hash(state);
                v.size().hash(state);
                v.client_name().hash(state);
            }
            Self::Json(v) => {
                18_u8.hash(state);
                hash_raw_input(&InputValue::from(v.clone()), state);
            }
            Self::Raw(v) => {
                19_u8.hash(state);
                hash_raw_input(v, state);
            }
            Self::Submitted(v) => {
                27_u8.hash(state);
                Loose::of(v).hash(state);
            }
            Self::Struct(s) => {
                20_u8.hash(state);
                let mut entries: Vec<_> = s.fields.iter().collect();
                entries.sort_by_key(|(k, _)| *k);
                entries.len().hash(state);
                for (k, field) in entries {
                    k.hash(state);
                    field.value.hash(state);
                }
            }
            Self::List(items) => {
                21_u8.hash(state);
                items.hash(state);
            }
            Self::Set(set) => {
                22_u8.hash(state);
                let mut hashes = BTreeSet::new();
                for item in &set.items {
                    let mut h = DefaultHasher::new();
                    item.hash(&mut h);
                    hashes.insert(h.finish());
                }
                set.len.hash(state);
                hashes.hash(state);
            }
            Self::Map(map) => {
                23_u8.hash(state);
                let mut hashes = BTreeSet::new();
                for (_, k, v) in &map.entries {
                    let mut h = DefaultHasher::new();
                    k.hash(&mut h);
                    v.hash(&mut h);
                    hashes.insert(h.finish());
                }
                map.len.hash(state);
                hashes.hash(state);
            }
            Self::Tuple(items) => {
                24_u8.hash(state);
                items.hash(state);
            }
            Self::Opaque(OpaqueValue::Comparable { ops, .. }) => {
                25_u8.hash(state);
                ops.type_name().hash(state);
                let mut h = DefaultHasher::new();
                if ops.hash_into(&mut h) {
                    h.finish().hash(state);
                }
            }
            Self::Opaque(OpaqueValue::Uncomparable { type_name }) => {
                26_u8.hash(state);
                type_name.hash(state);
            }
            Self::Int(_) | Self::UInt(_) | Self::F32(_) | Self::F64(_) | Self::Decimal(_) => {
                unreachable!("handled by numeric branch above")
            }
        }
    }
}

/// Projects a decoded Rust value `&T` into a [`Decoded`] view for validation rules.
pub trait Project {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl Project for bool {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Bool(*self)
    }
}

impl Project for AtomicBool {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Bool(self.load(Ordering::Relaxed))
    }
}

macro_rules! impl_signed_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::Int(i128::from(*self))
                }
            }
        )+
    };
}

macro_rules! impl_unsigned_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::UInt(u128::from(*self))
                }
            }
        )+
    };
}

macro_rules! impl_nonzero_signed_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::Int(i128::from(self.get()))
                }
            }
        )+
    };
}

macro_rules! impl_nonzero_unsigned_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::UInt(u128::from(self.get()))
                }
            }
        )+
    };
}

macro_rules! impl_atomic_signed_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::Int(i128::from(self.load(Ordering::Relaxed)))
                }
            }
        )+
    };
}

macro_rules! impl_atomic_unsigned_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::UInt(u128::from(self.load(Ordering::Relaxed)))
                }
            }
        )+
    };
}

impl_signed_project!(i8, i16, i32, i64, i128);
impl_unsigned_project!(u8, u16, u32, u64, u128);
impl_nonzero_signed_project!(NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128);
impl_nonzero_unsigned_project!(NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU128);
impl_atomic_signed_project!(AtomicI8, AtomicI16, AtomicI32);
impl_atomic_unsigned_project!(AtomicU8, AtomicU16, AtomicU32);
#[cfg(target_has_atomic = "64")]
impl_atomic_signed_project!(AtomicI64);
#[cfg(target_has_atomic = "64")]
impl_atomic_unsigned_project!(AtomicU64);

impl Project for isize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(*self as i128)
    }
}

impl Project for usize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(*self as u128)
    }
}

impl Project for NonZeroIsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(self.get() as i128)
    }
}

impl Project for NonZeroUsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(self.get() as u128)
    }
}

impl Project for AtomicIsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(self.load(Ordering::Relaxed) as i128)
    }
}

impl Project for AtomicUsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(self.load(Ordering::Relaxed) as u128)
    }
}

impl Project for f32 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::F32(*self)
    }
}

impl Project for f64 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::F64(*self)
    }
}

impl Project for crate::numeric::Decimal {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Decimal(self.clone())
    }
}

impl Project for String {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.clone())
    }
}

impl Project for str {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_owned())
    }
}

impl Project for char {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_string())
    }
}

impl Project for OsString {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_string_lossy().into_owned())
    }
}

impl Project for OsStr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_string_lossy().into_owned())
    }
}

impl Project for crate::hash::Password {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.as_str().to_owned())
    }
}

impl Project for UploadedFile {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::File(self.clone())
    }
}

impl Project for uuid::Uuid {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Uuid(*self)
    }
}

impl Project for ulid::Ulid {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ulid(*self)
    }
}

impl Project for IpAddr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(*self)
    }
}

impl Project for Ipv4Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(IpAddr::V4(*self))
    }
}

impl Project for Ipv6Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(IpAddr::V6(*self))
    }
}

impl Project for SocketAddr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::SocketAddr(*self)
    }
}

impl Project for SocketAddrV4 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::SocketAddr(SocketAddr::V4(*self))
    }
}

impl Project for SocketAddrV6 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::SocketAddr(SocketAddr::V6(*self))
    }
}

impl Project for jiff::Timestamp {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Timestamp(*self)
    }
}

impl Project for jiff::civil::Date {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Date(*self)
    }
}

impl Project for jiff::civil::DateTime {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::DateTime(*self)
    }
}

impl Project for jiff::civil::Time {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Time(*self)
    }
}

impl Project for jiff::ZonedDateTime {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::ZonedDateTime(self.clone())
    }
}

impl Project for jiff::SignedDuration {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::SignedDuration(*self)
    }
}

impl Project for Duration {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Duration(*self)
    }
}

impl Project for crate::time::ExactDuration {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Duration(Duration::from(*self))
    }
}

impl Project for PathBuf {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Path(self.clone())
    }
}

impl Project for Path {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Path(self.to_path_buf())
    }
}

impl Project for Value {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Json(self.clone())
    }
}

impl Project for () {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Null
    }
}

impl<T: Project> Project for Option<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        match self {
            Some(inner) => inner.project(raw, path, ctx),
            None => Decoded::Null,
        }
    }
}

impl<T: Project> Project for Sometimes<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        match self {
            Self::Missing => Decoded::Missing,
            Self::Present(inner) => inner.project(raw, path, ctx),
        }
    }
}

macro_rules! impl_deref_wrapper_project {
    ($($wrapper:ident),+ $(,)?) => {
        $(
            impl<T: Project + ?Sized> Project for $wrapper<T> {
                fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                    (**self).project(raw, path, ctx)
                }
            }
        )+
    };
}

impl_deref_wrapper_project!(Box, Arc, Rc);

impl<T: Project + ToOwned + ?Sized> Project for Cow<'_, T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.as_ref().project(raw, path, ctx)
    }
}

impl<T: Project> Project for Wrapping<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.0.project(raw, path, ctx)
    }
}

impl<T: Project> Project for Saturating<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.0.project(raw, path, ctx)
    }
}

impl<T: Project + Copy> Project for Cell<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        let value = self.get();
        value.project(raw, path, ctx).into_static()
    }
}

impl<T: Project + ?Sized> Project for RefCell<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.borrow().project(raw, path, ctx).into_static()
    }
}

impl<T: Project + ?Sized> Project for Mutex<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .project(raw, path, ctx)
            .into_static()
    }
}

impl<T: Project + ?Sized> Project for RwLock<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        self.read()
            .unwrap_or_else(PoisonError::into_inner)
            .project(raw, path, ctx)
            .into_static()
    }
}

pub(crate) fn project_seq<'a, T: 'a>(
    items: impl Iterator<Item = &'a T>,
    raw: Option<&'a InputValue>,
    path: &str,
    mut project_item: impl FnMut(&'a T, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a> {
    let raw_entries = raw.and_then(sorted_list_entries);
    let mut projected = Vec::new();
    for (index, item) in items.enumerate() {
        let (entry_key, entry_raw) = match raw_entries.as_ref().and_then(|entries| entries.get(index)) {
            Some((k, v)) => (Cow::Borrowed(k.as_str()), Some(*v)),
            None => (Cow::Owned(index.to_string()), None),
        };
        let entry_path = child_path(path, &entry_key);
        projected.push(project_item(item, entry_raw, &entry_path));
    }
    Decoded::List(projected)
}

impl<T: Project> Project for [T] {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

impl<T: Project, const N: usize> Project for [T; N] {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

impl<T: Project> Project for Vec<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

impl<T: Project> Project for VecDeque<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

impl<T: Project> Project for LinkedList<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

impl<T: Project> Project for BinaryHeap<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project(r, p, ctx))
    }
}

/// Projects a set with one item per submitted entry, in submission order, so each entry's rules
/// see the stored item it decoded into. Decoding the entry again and looking it up with `get` keeps
/// this linear in the number of entries. Without input, such as for a default, the items are the
/// stored ones.
pub(crate) fn project_set<'a, T: DeserializeOwned + 'a>(
    len: usize,
    stored: impl Iterator<Item = &'a T>,
    get: impl Fn(&T) -> Option<&'a T>,
    raw: Option<&'a InputValue>,
    path: &str,
    mut project_item: impl FnMut(&'a T, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a> {
    let items = match raw.and_then(sorted_list_entries) {
        Some(entries) => entries
            .into_iter()
            .map(|(key, entry)| {
                typed::deserialize_value::<T>(entry)
                    .ok()
                    .and_then(|item| get(&item))
                    .map_or(Decoded::Missing, |item| {
                        project_item(item, Some(entry), &child_path(path, &key))
                    })
            })
            .collect(),
        None => stored
            .enumerate()
            .map(|(index, item)| project_item(item, None, &child_path(path, &index.to_string())))
            .collect(),
    };
    Decoded::Set(DecodedSet { len, items })
}

impl<T: Project + DeserializeOwned + Eq + Hash, S: BuildHasher> Project for HashSet<T, S> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, p| item.project(r, p, ctx),
        )
    }
}

impl<T: Project + DeserializeOwned + Ord> Project for BTreeSet<T> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, p| item.project(r, p, ctx),
        )
    }
}

impl<T: Project + DeserializeOwned + Eq + Hash, S: BuildHasher> Project for IndexSet<T, S> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, p| item.project(r, p, ctx),
        )
    }
}

pub(crate) fn project_hash_map<'a, K, V, S>(
    map: &'a HashMap<K, V, S>,
    raw: Option<&'a InputValue>,
    path: &str,
    _ctx: &ProjectContext,
    mut project_val: impl FnMut(&'a V, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a>
where
    K: DeserializeOwned + Eq + Hash + Sync + 'static,
    S: BuildHasher,
{
    if let Some(InputValue::Object(raw_map)) = raw {
        let mut entries = Vec::with_capacity(raw_map.len());
        let mut valid_keys = 0_usize;
        for (raw_key, raw_val) in raw_map {
            let entry_path = child_path(path, raw_key);
            if let Ok(decoded_key) = typed::deserialize_key::<K>(raw_key)
                && let Some((k_ref, v_ref)) = map.get_key_value(&decoded_key)
            {
                valid_keys += 1;
                entries.push((
                    raw_key.clone(),
                    Decoded::Opaque(OpaqueValue::Comparable {
                        ops: Box::new(EqHashOpaque(k_ref)),
                        raw: None,
                    }),
                    project_val(v_ref, Some(raw_val), &entry_path),
                ));
            }
        }
        return Decoded::Map(DecodedMap {
            len: map.len(),
            entries,
            has_colliding_keys: valid_keys > map.len(),
        });
    }
    let entries = map
        .iter()
        .map(|(k_ref, v_ref)| {
            let ops = EqHashOpaque(k_ref);
            let key_str = ops.key_string().unwrap_or_default();
            let entry_path = child_path(path, &key_str);
            (
                key_str,
                Decoded::Opaque(OpaqueValue::Comparable {
                    ops: Box::new(ops),
                    raw: None,
                }),
                project_val(v_ref, None, &entry_path),
            )
        })
        .collect();
    Decoded::Map(DecodedMap {
        len: map.len(),
        entries,
        has_colliding_keys: false,
    })
}

pub(crate) fn project_btree_map<'a, K, V>(
    map: &'a BTreeMap<K, V>,
    raw: Option<&'a InputValue>,
    path: &str,
    _ctx: &ProjectContext,
    mut project_val: impl FnMut(&'a V, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a>
where
    K: DeserializeOwned + Ord + Sync + 'static,
{
    if let Some(InputValue::Object(raw_map)) = raw {
        let mut entries = Vec::with_capacity(raw_map.len());
        let mut valid_keys = 0_usize;
        for (raw_key, raw_val) in raw_map {
            let entry_path = child_path(path, raw_key);
            if let Ok(decoded_key) = typed::deserialize_key::<K>(raw_key)
                && let Some((k_ref, v_ref)) = map.get_key_value(&decoded_key)
            {
                valid_keys += 1;
                entries.push((
                    raw_key.clone(),
                    Decoded::Opaque(OpaqueValue::Comparable {
                        ops: Box::new(PartialEqOpaque(k_ref)),
                        raw: None,
                    }),
                    project_val(v_ref, Some(raw_val), &entry_path),
                ));
            }
        }
        return Decoded::Map(DecodedMap {
            len: map.len(),
            entries,
            has_colliding_keys: valid_keys > map.len(),
        });
    }
    let entries = map
        .iter()
        .map(|(k_ref, v_ref)| {
            let ops = PartialEqOpaque(k_ref);
            let key_str = ops.key_string().unwrap_or_default();
            let entry_path = child_path(path, &key_str);
            (
                key_str,
                Decoded::Opaque(OpaqueValue::Comparable {
                    ops: Box::new(ops),
                    raw: None,
                }),
                project_val(v_ref, None, &entry_path),
            )
        })
        .collect();
    Decoded::Map(DecodedMap {
        len: map.len(),
        entries,
        has_colliding_keys: false,
    })
}

pub(crate) fn project_index_map<'a, K, V, S>(
    map: &'a IndexMap<K, V, S>,
    raw: Option<&'a InputValue>,
    path: &str,
    _ctx: &ProjectContext,
    mut project_val: impl FnMut(&'a V, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a>
where
    K: DeserializeOwned + Eq + Hash + Sync + 'static,
    S: BuildHasher,
{
    if let Some(InputValue::Object(raw_map)) = raw {
        let mut entries = Vec::with_capacity(raw_map.len());
        let mut valid_keys = 0_usize;
        for (raw_key, raw_val) in raw_map {
            let entry_path = child_path(path, raw_key);
            if let Ok(decoded_key) = typed::deserialize_key::<K>(raw_key)
                && let Some((k_ref, v_ref)) = map.get_key_value(&decoded_key)
            {
                valid_keys += 1;
                entries.push((
                    raw_key.clone(),
                    Decoded::Opaque(OpaqueValue::Comparable {
                        ops: Box::new(EqHashOpaque(k_ref)),
                        raw: None,
                    }),
                    project_val(v_ref, Some(raw_val), &entry_path),
                ));
            }
        }
        return Decoded::Map(DecodedMap {
            len: map.len(),
            entries,
            has_colliding_keys: valid_keys > map.len(),
        });
    }
    let entries = map
        .iter()
        .map(|(k_ref, v_ref)| {
            let ops = EqHashOpaque(k_ref);
            let key_str = ops.key_string().unwrap_or_default();
            let entry_path = child_path(path, &key_str);
            (
                key_str,
                Decoded::Opaque(OpaqueValue::Comparable {
                    ops: Box::new(ops),
                    raw: None,
                }),
                project_val(v_ref, None, &entry_path),
            )
        })
        .collect();
    Decoded::Map(DecodedMap {
        len: map.len(),
        entries,
        has_colliding_keys: false,
    })
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: Project, S: BuildHasher> Project for HashMap<K, V, S> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_hash_map(self, raw, path, ctx, |v, r, p| v.project(r, p, ctx))
    }
}

impl<K: DeserializeOwned + Ord + Sync + 'static, V: Project> Project for BTreeMap<K, V> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_btree_map(self, raw, path, ctx, |v, r, p| v.project(r, p, ctx))
    }
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: Project, S: BuildHasher> Project for IndexMap<K, V, S> {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_index_map(self, raw, path, ctx, |v, r, p| v.project(r, p, ctx))
    }
}

macro_rules! impl_tuple_project {
    ($(($idx:tt, $ty:ident)),+ $(,)?) => {
        impl<$($ty: Project),+> Project for ($($ty,)+) {
            fn project<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                let raw_entries = raw.and_then(sorted_list_entries);
                let mut items = Vec::new();
                $(
                    let (entry_key, entry_raw) = match raw_entries.as_ref().and_then(|entries| entries.get($idx)) {
                        Some((k, v)) => (Cow::Borrowed(k.as_str()), Some(*v)),
                        None => (Cow::Owned($idx.to_string()), None),
                    };
                    let entry_path = child_path(path, &entry_key);
                    items.push(self.$idx.project(entry_raw, &entry_path, ctx));
                )+
                Decoded::Tuple(items)
            }
        }
    };
}

impl_tuple_project!((0, T0));
impl_tuple_project!((0, T0), (1, T1));
impl_tuple_project!((0, T0), (1, T1), (2, T2));
impl_tuple_project!((0, T0), (1, T1), (2, T2), (3, T3));
impl_tuple_project!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4));
impl_tuple_project!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5));
impl_tuple_project!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6));
impl_tuple_project!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7));
impl_tuple_project!(
    (0, T0),
    (1, T1),
    (2, T2),
    (3, T3),
    (4, T4),
    (5, T5),
    (6, T6),
    (7, T7),
    (8, T8)
);
impl_tuple_project!(
    (0, T0),
    (1, T1),
    (2, T2),
    (3, T3),
    (4, T4),
    (5, T5),
    (6, T6),
    (7, T7),
    (8, T8),
    (9, T9)
);
impl_tuple_project!(
    (0, T0),
    (1, T1),
    (2, T2),
    (3, T3),
    (4, T4),
    (5, T5),
    (6, T6),
    (7, T7),
    (8, T8),
    (9, T9),
    (10, T10)
);
impl_tuple_project!(
    (0, T0),
    (1, T1),
    (2, T2),
    (3, T3),
    (4, T4),
    (5, T5),
    (6, T6),
    (7, T7),
    (8, T8),
    (9, T9),
    (10, T10),
    (11, T11)
);

/// Autoderef probe used by `#[derive(Validate)]` to project any concrete field type `T` (including
/// mixed tuples behind type aliases, containers of plain user enums, and opaque user types) with
/// zero extra trait bounds on user structs.
#[derive(Debug)]
pub struct ProjectOf<T: ?Sized>(PhantomData<fn() -> T>);

impl<T: ?Sized> ProjectOf<T> {
    pub const NEW: Self = Self(PhantomData);
}

/// Tier 0: Full [`Project`] types (primitives, `Validate` structs, and containers of them).
pub trait ProjectTier0<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T: Project + ?Sized> ProjectTier0<T> for &&&&&&&&&&ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        value.project(raw, path, ctx)
    }
}

fn project_pair<'a, A, B>(
    pair: &'a (A, B),
    raw: Option<&'a InputValue>,
    path: &str,
    project_a: impl FnOnce(&'a A, Option<&'a InputValue>, &str) -> Decoded<'a>,
    project_b: impl FnOnce(&'a B, Option<&'a InputValue>, &str) -> Decoded<'a>,
) -> Decoded<'a> {
    let raw_entries = raw.and_then(sorted_list_entries);
    let (k0, r0) = match raw_entries.as_ref().and_then(|e| e.first()) {
        Some((k, v)) => (Cow::Borrowed(k.as_str()), Some(*v)),
        None => (Cow::Borrowed("0"), None),
    };
    let (k1, r1) = match raw_entries.as_ref().and_then(|e| e.get(1)) {
        Some((k, v)) => (Cow::Borrowed(k.as_str()), Some(*v)),
        None => (Cow::Borrowed("1"), None),
    };
    let p0 = child_path(path, &k0);
    let p1 = child_path(path, &k1);
    Decoded::Tuple(vec![project_a(&pair.0, r0, &p0), project_b(&pair.1, r1, &p1)])
}

/// Tier 1: Mixed 2-tuples `(Project, Eq+Hash)` and containers of them.
pub trait ProjectTier1<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait LeftEqHashPair {
    fn project_lh<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T0: Project, T1: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static> LeftEqHashPair for (T0, T1) {
    fn project_lh<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_pair(
            self,
            raw,
            path,
            |a, r, p| a.project(r, p, ctx),
            |b, r, _| project_eq_hash_leaf(b, r),
        )
    }
}

macro_rules! impl_container_tier {
    ($tier_trait:ident, $helper_trait:ident, $method:ident, $refs:ty) => {
        impl<T: $helper_trait> $helper_trait for Option<T> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                match self {
                    Some(inner) => inner.$method(raw, path, ctx),
                    None => Decoded::Null,
                }
            }
        }

        impl<T: $helper_trait> $helper_trait for Vec<T> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_seq(self.iter(), raw, path, |item, r, p| item.$method(r, p, ctx))
            }
        }

        impl<T: $helper_trait + DeserializeOwned + Eq + Hash, S: BuildHasher> $helper_trait for HashSet<T, S> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_set(
                    self.len(),
                    self.iter(),
                    |item| self.get(item),
                    raw,
                    path,
                    |item, r, p| item.$method(r, p, ctx),
                )
            }
        }

        impl<T: $helper_trait + DeserializeOwned + Ord> $helper_trait for BTreeSet<T> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_set(
                    self.len(),
                    self.iter(),
                    |item| self.get(item),
                    raw,
                    path,
                    |item, r, p| item.$method(r, p, ctx),
                )
            }
        }

        impl<T: $helper_trait + DeserializeOwned + Eq + Hash, S: BuildHasher> $helper_trait for IndexSet<T, S> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_set(
                    self.len(),
                    self.iter(),
                    |item| self.get(item),
                    raw,
                    path,
                    |item, r, p| item.$method(r, p, ctx),
                )
            }
        }

        impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: $helper_trait, S: BuildHasher> $helper_trait
            for HashMap<K, V, S>
        {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_hash_map(self, raw, path, ctx, |v, r, p| v.$method(r, p, ctx))
            }
        }

        impl<K: DeserializeOwned + Ord + Sync + 'static, V: $helper_trait> $helper_trait for BTreeMap<K, V> {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_btree_map(self, raw, path, ctx, |v, r, p| v.$method(r, p, ctx))
            }
        }

        impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: $helper_trait, S: BuildHasher> $helper_trait
            for IndexMap<K, V, S>
        {
            fn $method<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
                project_index_map(self, raw, path, ctx, |v, r, p| v.$method(r, p, ctx))
            }
        }

        impl<T: $helper_trait> $tier_trait<T> for $refs {
            fn project<'a>(
                &self,
                value: &'a T,
                raw: Option<&'a InputValue>,
                path: &str,
                ctx: &ProjectContext,
            ) -> Decoded<'a> {
                value.$method(raw, path, ctx)
            }
        }
    };
}

impl_container_tier!(ProjectTier1, LeftEqHashPair, project_lh, &&&&&&&&&ProjectOf<T>);

/// Tier 2: Mixed 2-tuples `(Eq+Hash, Project)` (such as `(Role, Uuid)` or `(Role, Password)`) and containers of them.
pub trait ProjectTier2<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait RightEqHashPair {
    fn project_rh<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T0: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static, T1: Project> RightEqHashPair for (T0, T1) {
    fn project_rh<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_pair(
            self,
            raw,
            path,
            |a, r, _| project_eq_hash_leaf(a, r),
            |b, r, p| b.project(r, p, ctx),
        )
    }
}

impl_container_tier!(ProjectTier2, RightEqHashPair, project_rh, &&&&&&&&ProjectOf<T>);

/// Tier 3: Mixed 2-tuples `(Project, Any)` (such as `(LineItem, PlainEnum)` without `PartialEq`) and containers of them.
pub trait ProjectTier3<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait LeftAnyPair {
    fn project_la<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T0: Project, T1> LeftAnyPair for (T0, T1) {
    fn project_la<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_pair(
            self,
            raw,
            path,
            |a, r, p| a.project(r, p, ctx),
            |_, r, _| project_any_leaf::<T1>(r),
        )
    }
}

impl_container_tier!(ProjectTier3, LeftAnyPair, project_la, &&&&&&&ProjectOf<T>);

/// Tier 4: Mixed 2-tuples `(Any, Project)` and containers of them.
pub trait ProjectTier4<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait RightAnyPair {
    fn project_ra<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T0, T1: Project> RightAnyPair for (T0, T1) {
    fn project_ra<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_pair(
            self,
            raw,
            path,
            |_, r, _| project_any_leaf::<T0>(r),
            |b, r, p| b.project(r, p, ctx),
        )
    }
}

impl_container_tier!(ProjectTier4, RightAnyPair, project_ra, &&&&&&ProjectOf<T>);

/// Tier 5: Nested containers holding [`OpaqueLeafContainer`] (e.g. `Vec<HashSet<Role>>`,
/// `HashMap<String, HashMap<Uuid, Role>>`).
pub trait ProjectTier5<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait NestedOpaqueContainer {
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T: OpaqueLeafContainer> NestedOpaqueContainer for Option<T> {
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        match self {
            Some(inner) => inner.project_olc(raw, path, ctx),
            None => Decoded::Null,
        }
    }
}

impl<T: OpaqueLeafContainer> NestedOpaqueContainer for Vec<T> {
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, p| item.project_olc(r, p, ctx))
    }
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: OpaqueLeafContainer, S: BuildHasher> NestedOpaqueContainer
    for HashMap<K, V, S>
{
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_hash_map(self, raw, path, ctx, |v, r, p| v.project_olc(r, p, ctx))
    }
}

impl<K: DeserializeOwned + Ord + Sync + 'static, V: OpaqueLeafContainer> NestedOpaqueContainer for BTreeMap<K, V> {
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_btree_map(self, raw, path, ctx, |v, r, p| v.project_olc(r, p, ctx))
    }
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: OpaqueLeafContainer, S: BuildHasher> NestedOpaqueContainer
    for IndexMap<K, V, S>
{
    fn project_noc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_index_map(self, raw, path, ctx, |v, r, p| v.project_olc(r, p, ctx))
    }
}

impl<T: NestedOpaqueContainer> ProjectTier5<T> for &&&&&ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        value.project_noc(raw, path, ctx)
    }
}

/// Tier 6: Single-level containers holding opaque `Eq + Hash` leaves (`HashSet<Role>`,
/// `HashMap<Uuid, Role>`, `Vec<Role>`).
pub trait ProjectTier6<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait OpaqueLeafContainer {
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

fn project_eq_hash_leaf<'a, T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static>(
    value: &'a T,
    raw: Option<&'a InputValue>,
) -> Decoded<'a> {
    Decoded::Opaque(OpaqueValue::Comparable {
        ops: Box::new(EqHashOpaque(value)),
        raw,
    })
}

/// Projects a value of a type without `PartialEq` as its submitted input, which rules can still
/// check and compare. Only a default value, which has no input, stays uncomparable.
fn project_any_leaf<'a, T: ?Sized>(raw: Option<&'a InputValue>) -> Decoded<'a> {
    raw.map_or(
        Decoded::Opaque(OpaqueValue::Uncomparable {
            type_name: std::any::type_name::<T>(),
        }),
        Decoded::Submitted,
    )
}

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static> OpaqueLeafContainer for Option<T> {
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        match self {
            Some(inner) => project_eq_hash_leaf(inner, raw),
            None => Decoded::Null,
        }
    }
}

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static> OpaqueLeafContainer for Vec<T> {
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, _: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, _| project_eq_hash_leaf(item, r))
    }
}

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static, S: BuildHasher> OpaqueLeafContainer
    for HashSet<T, S>
{
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, _: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, _| project_eq_hash_leaf(item, r),
        )
    }
}

impl<T: PartialEq + Eq + Hash + Ord + DeserializeOwned + Sync + 'static> OpaqueLeafContainer for BTreeSet<T> {
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, _: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, _| project_eq_hash_leaf(item, r),
        )
    }
}

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static, S: BuildHasher> OpaqueLeafContainer
    for IndexSet<T, S>
{
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, _: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            path,
            |item, r, _| project_eq_hash_leaf(item, r),
        )
    }
}

impl<
    K: DeserializeOwned + Eq + Hash + Sync + 'static,
    V: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static,
    S: BuildHasher,
> OpaqueLeafContainer for HashMap<K, V, S>
{
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_hash_map(self, raw, path, ctx, |v, r, _| project_eq_hash_leaf(v, r))
    }
}

impl<K: DeserializeOwned + Ord + Sync + 'static, V: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static>
    OpaqueLeafContainer for BTreeMap<K, V>
{
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_btree_map(self, raw, path, ctx, |v, r, _| project_eq_hash_leaf(v, r))
    }
}

impl<
    K: DeserializeOwned + Eq + Hash + Sync + 'static,
    V: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static,
    S: BuildHasher,
> OpaqueLeafContainer for IndexMap<K, V, S>
{
    fn project_olc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_index_map(self, raw, path, ctx, |v, r, _| project_eq_hash_leaf(v, r))
    }
}

impl<T: OpaqueLeafContainer> ProjectTier6<T> for &&&&ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        value.project_olc(raw, path, ctx)
    }
}

/// Tier 7: Lists, options, and map values holding opaque leaves with only `PartialEq`
/// (`Vec<Money>`, `HashMap<String, Money>`), so item rules still see each item.
pub trait ProjectTier7<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

pub trait PartialEqLeafContainer {
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

fn project_partial_eq_leaf<'a, T: PartialEq + DeserializeOwned + Sync + 'static>(
    value: &'a T,
    raw: Option<&'a InputValue>,
) -> Decoded<'a> {
    Decoded::Opaque(OpaqueValue::Comparable {
        ops: Box::new(PartialEqOpaque(value)),
        raw,
    })
}

impl<T: PartialEq + DeserializeOwned + Sync + 'static> PartialEqLeafContainer for Option<T> {
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        self.as_ref()
            .map_or(Decoded::Null, |inner| project_partial_eq_leaf(inner, raw))
    }
}

impl<T: PartialEq + DeserializeOwned + Sync + 'static> PartialEqLeafContainer for Vec<T> {
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, _: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, path, |item, r, _| project_partial_eq_leaf(item, r))
    }
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: PartialEq + DeserializeOwned + Sync + 'static, S: BuildHasher>
    PartialEqLeafContainer for HashMap<K, V, S>
{
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_hash_map(self, raw, path, ctx, |v, r, _| project_partial_eq_leaf(v, r))
    }
}

impl<K: DeserializeOwned + Ord + Sync + 'static, V: PartialEq + DeserializeOwned + Sync + 'static>
    PartialEqLeafContainer for BTreeMap<K, V>
{
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_btree_map(self, raw, path, ctx, |v, r, _| project_partial_eq_leaf(v, r))
    }
}

impl<K: DeserializeOwned + Eq + Hash + Sync + 'static, V: PartialEq + DeserializeOwned + Sync + 'static, S: BuildHasher>
    PartialEqLeafContainer for IndexMap<K, V, S>
{
    fn project_pelc<'a>(&'a self, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        project_index_map(self, raw, path, ctx, |v, r, _| project_partial_eq_leaf(v, r))
    }
}

impl<T: PartialEqLeafContainer> ProjectTier7<T> for &&&ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a> {
        value.project_pelc(raw, path, ctx)
    }
}

/// Tier 8: Opaque user leaf implementing `PartialEq + Eq + Hash + DeserializeOwned`.
pub trait ProjectTier8<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T: PartialEq + Eq + Hash + DeserializeOwned + Sync + 'static> ProjectTier8<T> for &&ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        project_eq_hash_leaf(value, raw)
    }
}

/// Tier 9: Opaque user leaf implementing `PartialEq + DeserializeOwned`.
pub trait ProjectTier9<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T: PartialEq + DeserializeOwned + Sync + 'static> ProjectTier9<T> for &ProjectOf<T> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        project_partial_eq_leaf(value, raw)
    }
}

/// Tier 10: Fallback for any opaque user type without `PartialEq` (or `!Sync`).
pub trait ProjectTier10<T: ?Sized> {
    fn project<'a>(&self, value: &'a T, raw: Option<&'a InputValue>, path: &str, ctx: &ProjectContext) -> Decoded<'a>;
}

impl<T: ?Sized> ProjectTier10<T> for ProjectOf<T> {
    fn project<'a>(&self, _: &'a T, raw: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        project_any_leaf::<T>(raw)
    }
}

/// Autoderef probe for building a typed confirmation decoder for a field (used by `confirmed`).
#[derive(Debug)]
pub struct ConfirmOf<T: ?Sized>(PhantomData<fn() -> T>);

impl<T: ?Sized> ConfirmOf<T> {
    pub const NEW: Self = Self(PhantomData);
}

pub trait ConfirmTier0<T: ?Sized> {
    fn confirm<'a>(&self, value: &'a T) -> Option<Box<dyn ConfirmOps + 'a>>;
}

impl<T: Project + DeserializeOwned + Sync + 'static> ConfirmTier0<T> for &&ConfirmOf<T> {
    fn confirm<'a>(&self, value: &'a T) -> Option<Box<dyn ConfirmOps + 'a>> {
        Some(Box::new(ProjectConfirm(value)))
    }
}

pub trait ConfirmTier1<T: ?Sized> {
    fn confirm<'a>(&self, value: &'a T) -> Option<Box<dyn ConfirmOps + 'a>>;
}

impl<T: PartialEq + DeserializeOwned + Sync + 'static> ConfirmTier1<T> for &ConfirmOf<T> {
    fn confirm<'a>(&self, value: &'a T) -> Option<Box<dyn ConfirmOps + 'a>> {
        Some(Box::new(TypedConfirm {
            value,
            eq: |a, b| a == b,
        }))
    }
}

pub trait ConfirmTier2<T: ?Sized> {
    fn confirm<'a>(&self, value: &'a T) -> Option<Box<dyn ConfirmOps + 'a>>;
}

impl<T: ?Sized> ConfirmTier2<T> for ConfirmOf<T> {
    fn confirm<'a>(&self, _: &'a T) -> Option<Box<dyn ConfirmOps + 'a>> {
        None
    }
}

/// Projects any `Validate` value (for generic fields `T: Validate` inside derived structs).
pub fn project_validated<'a, T: Validate + ?Sized>(
    value: &'a T,
    raw: Option<&'a InputValue>,
    path: &str,
    ctx: &ProjectContext,
) -> Decoded<'a> {
    value.__project(raw, path, ctx)
}

/// Builder used by `#[derive(Validate)]` to construct a [`Decoded::Struct`] without exposing `indexmap`.
pub struct DecodedStructBuilder<'a> {
    rules: fn() -> Rules,
    fields: IndexMap<&'static str, DecodedField<'a>>,
}

impl fmt::Debug for DecodedStructBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedStructBuilder")
            .field("fields", &self.fields)
            .finish()
    }
}

impl<'a> DecodedStructBuilder<'a> {
    pub fn new(rules: fn() -> Rules, capacity: usize) -> Self {
        Self {
            rules,
            fields: IndexMap::with_capacity(capacity),
        }
    }

    pub fn field(
        &mut self,
        name: &'static str,
        value: Decoded<'a>,
        is_sometimes: bool,
        is_option: bool,
        confirm: Option<Box<dyn ConfirmOps + 'a>>,
    ) {
        self.fields.insert(
            name,
            DecodedField {
                value,
                is_sometimes,
                is_option,
                confirm,
            },
        );
    }

    pub fn finish(self) -> Decoded<'a> {
        Decoded::Struct(DecodedStruct {
            rules: self.rules,
            fields: self.fields,
        })
    }
}

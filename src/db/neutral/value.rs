use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use ulid::Ulid;
use uuid::Uuid;

use crate::numeric::Decimal;

/// A parameter that keeps its encoding type even when it is SQL NULL.
///
/// References and optional values convert automatically. Bytes remain binary.
/// Supported collections and JSON-derived structs bind as JSON.
///
/// ```
/// use laravel::db::Value;
/// let text: Value = "hello".into();
/// let null: Value = None::<i64>.into();
/// ```
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::{db, numeric::Decimal, time::{Timestamp, civil::Date}};
/// let day: Date = "2024-02-29".parse()?;
/// let created_at: Timestamp = "2024-02-29T15:30:00Z".parse()?;
/// let amount: Decimal = "19.99".parse()?;
/// db::query!("INSERT INTO orders (day, created_at, amount) VALUES ({day}, {created_at}, {amount})")
///     .insert().await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub enum Value<'a> {
    /// Boolean or SQL NULL.
    Boolean(Option<bool>),
    /// Signed 16-bit integer or SQL NULL.
    SmallInteger(Option<i16>),
    /// Signed 32-bit integer or SQL NULL.
    Integer(Option<i32>),
    /// Signed 64-bit integer or SQL NULL.
    BigInteger(Option<i64>),
    /// Unsigned integer or SQL NULL. PostgreSQL and SQLite reject values above `i64::MAX`.
    UnsignedInteger(Option<u64>),
    /// 32-bit floating-point value or SQL NULL.
    Real(Option<f32>),
    /// 64-bit floating-point value or SQL NULL.
    Double(Option<f64>),
    /// Unicode text or SQL NULL.
    Text(Option<Cow<'a, str>>),
    /// Binary bytes or SQL NULL.
    Binary(Option<Cow<'a, [u8]>>),
    /// A calendar date, without a time or timezone.
    Date(Option<Date>),
    /// A time of day, not an elapsed duration.
    Time(Option<Time>),
    /// A local date-time without a timezone.
    DateTime(Option<DateTime>),
    /// An instant on the UTC timeline.
    Timestamp(Option<Timestamp>),
    /// An exact decimal. SQLite encodes this as text and requires TEXT-affinity storage.
    Decimal(Option<Cow<'a, Decimal>>),
    /// JSON or SQL NULL. The query returns serialization failures when it executes.
    Json(Option<Result<serde_json::Value, Arc<serde_json::Error>>>),
    /// A UUID, native on PostgreSQL and text on MySQL and SQLite.
    Uuid(Option<Uuid>),
    /// A ULID stored as text.
    Ulid(Option<Ulid>),
    /// A serialization failure returned before query execution.
    EncodingError(Arc<serde_json::Error>),
}

impl Value<'_> {
    /// Convert any serializable value to JSON, keeping errors until query execution.
    /// Use this explicitly for JSON scalars, bytes as JSON, or structs without the `db::Json` derive.
    pub fn json(value: impl serde::Serialize) -> Self {
        Self::Json(Some(serde_json::to_value(value).map_err(Arc::new)))
    }

    /// Whether this is SQL NULL of any type.
    pub(crate) const fn is_null(&self) -> bool {
        match self {
            Self::Boolean(value) => value.is_none(),
            Self::SmallInteger(value) => value.is_none(),
            Self::Integer(value) => value.is_none(),
            Self::BigInteger(value) => value.is_none(),
            Self::UnsignedInteger(value) => value.is_none(),
            Self::Real(value) => value.is_none(),
            Self::Double(value) => value.is_none(),
            Self::Text(value) => value.is_none(),
            Self::Binary(value) => value.is_none(),
            Self::Date(value) => value.is_none(),
            Self::Time(value) => value.is_none(),
            Self::DateTime(value) => value.is_none(),
            Self::Timestamp(value) => value.is_none(),
            Self::Decimal(value) => value.is_none(),
            Self::Json(value) => value.is_none(),
            Self::Uuid(value) => value.is_none(),
            Self::Ulid(value) => value.is_none(),
            Self::EncodingError(_) => false,
        }
    }

    /// Whether this is a number that arithmetic such as `increment` can add.
    pub(crate) const fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::SmallInteger(Some(_))
                | Self::Integer(Some(_))
                | Self::BigInteger(Some(_))
                | Self::UnsignedInteger(Some(_))
                | Self::Real(Some(_))
                | Self::Double(Some(_))
                | Self::Decimal(Some(_))
        )
    }

    /// Copy any borrowed text, bytes or decimal, so the value can outlive what it borrowed.
    pub(crate) fn into_static(self) -> Value<'static> {
        match self {
            Self::Boolean(value) => Value::Boolean(value),
            Self::SmallInteger(value) => Value::SmallInteger(value),
            Self::Integer(value) => Value::Integer(value),
            Self::BigInteger(value) => Value::BigInteger(value),
            Self::UnsignedInteger(value) => Value::UnsignedInteger(value),
            Self::Real(value) => Value::Real(value),
            Self::Double(value) => Value::Double(value),
            Self::Text(value) => Value::Text(value.map(|text| Cow::Owned(text.into_owned()))),
            Self::Binary(value) => Value::Binary(value.map(|bytes| Cow::Owned(bytes.into_owned()))),
            Self::Date(value) => Value::Date(value),
            Self::Time(value) => Value::Time(value),
            Self::DateTime(value) => Value::DateTime(value),
            Self::Timestamp(value) => Value::Timestamp(value),
            Self::Decimal(value) => Value::Decimal(value.map(|decimal| Cow::Owned(decimal.into_owned()))),
            Self::Json(value) => Value::Json(value),
            Self::Uuid(value) => Value::Uuid(value),
            Self::Ulid(value) => Value::Ulid(value),
            Self::EncodingError(error) => Value::EncodingError(error),
        }
    }

    #[doc(hidden)]
    pub fn __enum(value: impl serde::Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(serde_json::Value::String(value)) => Self::Text(Some(Cow::Owned(value))),
            Ok(_) => Self::EncodingError(Arc::new(serde::ser::Error::custom(
                "db::Enum requires a Serde string representation; use db::Json for other representations",
            ))),
            Err(error) => Self::EncodingError(Arc::new(error)),
        }
    }
}

#[derive(Debug)]
pub(super) struct FailedArgument(pub Arc<serde_json::Error>);

impl<DB: sqlx::Database> sqlx::Type<DB> for FailedArgument
where
    String: sqlx::Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <String as sqlx::Type<DB>>::type_info()
    }
}

impl<DB: sqlx::Database> sqlx::Encode<'_, DB> for FailedArgument {
    fn encode_by_ref(&self, _: &mut DB::ArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        Err(Arc::clone(&self.0).into())
    }
}

macro_rules! address {
    ($($type:ty),+) => { $(
        impl Nullable for $type {
            fn null() -> Value<'static> { Value::Text(None) }
        }
        impl From<$type> for Value<'_> {
            fn from(value: $type) -> Self { Self::Text(Some(Cow::Owned(value.to_string()))) }
        }
        impl From<&$type> for Value<'_> {
            fn from(value: &$type) -> Self { (*value).into() }
        }
        impl From<&&$type> for Value<'_> {
            fn from(value: &&$type) -> Self { (**value).into() }
        }
    )+ };
}

address!(IpAddr, Ipv4Addr, Ipv6Addr);

macro_rules! primitive {
    ($type:ty, $variant:ident) => {
        impl Nullable for $type {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl From<$type> for Value<'_> {
            fn from(value: $type) -> Self {
                Self::$variant(Some(value))
            }
        }
        impl From<&$type> for Value<'_> {
            fn from(value: &$type) -> Self {
                Self::$variant(Some(*value))
            }
        }
        impl From<&&$type> for Value<'_> {
            fn from(value: &&$type) -> Self {
                Self::$variant(Some(**value))
            }
        }
    };
}

primitive!(bool, Boolean);
primitive!(i16, SmallInteger);
primitive!(i32, Integer);
primitive!(i64, BigInteger);
primitive!(f32, Real);
primitive!(f64, Double);
primitive!(Date, Date);
primitive!(Time, Time);
primitive!(DateTime, DateTime);
primitive!(Timestamp, Timestamp);
primitive!(Uuid, Uuid);
primitive!(Ulid, Ulid);

macro_rules! unsigned {
    ($($type:ty),+ => $convert:expr) => { $(
        impl Nullable for $type {
            fn null() -> Value<'static> { Value::UnsignedInteger(None) }
        }
        impl From<$type> for Value<'_> {
            fn from(value: $type) -> Self { Self::UnsignedInteger(Some(($convert)(value))) }
        }
        impl From<&$type> for Value<'_> {
            fn from(value: &$type) -> Self { (*value).into() }
        }
        impl From<&&$type> for Value<'_> {
            fn from(value: &&$type) -> Self { (**value).into() }
        }
    )+ };
}

unsigned!(u8, u16, u32, u64 => u64::from);
unsigned!(usize => |value| value as u64);

#[cfg(any(feature = "database-postgres", feature = "database-sqlite"))]
#[derive(Debug)]
pub(super) struct SignedInteger(pub u64);

#[cfg(any(feature = "database-postgres", feature = "database-sqlite"))]
impl<DB: sqlx::Database> sqlx::Type<DB> for SignedInteger
where
    i64: sqlx::Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as sqlx::Type<DB>>::type_info()
    }
}

#[cfg(any(feature = "database-postgres", feature = "database-sqlite"))]
impl<'q, DB: sqlx::Database> sqlx::Encode<'q, DB> for SignedInteger
where
    i64: sqlx::Encode<'q, DB>,
{
    fn encode_by_ref(&self, buffer: &mut DB::ArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <i64 as sqlx::Encode<'q, DB>>::encode(i64::try_from(self.0)?, buffer)
    }
}

impl Nullable for Decimal {
    fn null() -> Value<'static> {
        Value::Decimal(None)
    }
}

impl From<Decimal> for Value<'_> {
    fn from(value: Decimal) -> Self {
        Self::Decimal(Some(Cow::Owned(value)))
    }
}

impl<'a> From<&'a Decimal> for Value<'a> {
    fn from(value: &'a Decimal) -> Self {
        Self::Decimal(Some(Cow::Borrowed(value)))
    }
}

impl<'a> From<&&'a Decimal> for Value<'a> {
    fn from(value: &&'a Decimal) -> Self {
        Self::Decimal(Some(Cow::Borrowed(*value)))
    }
}

impl From<i8> for Value<'_> {
    fn from(value: i8) -> Self {
        Self::SmallInteger(Some(value.into()))
    }
}

impl From<&i8> for Value<'_> {
    fn from(value: &i8) -> Self {
        Self::SmallInteger(Some((*value).into()))
    }
}

impl From<&&i8> for Value<'_> {
    fn from(value: &&i8) -> Self {
        Self::SmallInteger(Some((**value).into()))
    }
}

impl Nullable for i8 {
    fn null() -> Value<'static> {
        Value::SmallInteger(None)
    }
}

impl<T: Nullable + Into<Self>> From<Option<T>> for Value<'_> {
    fn from(value: Option<T>) -> Self {
        if let Some(value) = value {
            return value.into();
        }

        T::null()
    }
}

impl<'a, T: Nullable> From<&'a Option<T>> for Value<'a>
where
    &'a T: Into<Self>,
{
    fn from(value: &'a Option<T>) -> Self {
        value.as_ref().map_or_else(|| T::null(), Into::into)
    }
}

/// A type whose `Option` binds as a typed SQL NULL.
///
/// Implement it alongside `From<T> for Value` so `Option<T>` binds too. Return
/// the NULL of the variant that `T` encodes as.
///
/// ```
/// use laravel::db::{Nullable, Value};
///
/// struct Email(String);
///
/// impl From<Email> for Value<'_> {
///     fn from(email: Email) -> Self {
///         email.0.into()
///     }
/// }
///
/// impl Nullable for Email {
///     fn null() -> Value<'static> {
///         Value::Text(None)
///     }
/// }
///
/// let missing: Value = None::<Email>.into();
/// ```
pub trait Nullable {
    /// SQL NULL with this type's encoding.
    fn null() -> Value<'static>;
}

impl<T: Nullable + ?Sized> Nullable for &T {
    fn null() -> Value<'static> {
        T::null()
    }
}

macro_rules! buffer {
    ($owned:ty, $borrowed:ty, $variant:ident) => {
        impl Nullable for $owned {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl Nullable for $borrowed {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl From<$owned> for Value<'_> {
            fn from(value: $owned) -> Self {
                Self::$variant(Some(Cow::Owned(value)))
            }
        }
        impl<'a> From<&'a $borrowed> for Value<'a> {
            fn from(value: &'a $borrowed) -> Self {
                Self::$variant(Some(Cow::Borrowed(value)))
            }
        }
        impl<'a> From<&'a $owned> for Value<'a> {
            fn from(value: &'a $owned) -> Self {
                Self::$variant(Some(Cow::Borrowed(value)))
            }
        }
        impl<'a> From<&&'a $borrowed> for Value<'a> {
            fn from(value: &&'a $borrowed) -> Self {
                Self::$variant(Some(Cow::Borrowed(*value)))
            }
        }
        impl<'a> From<&&'a $owned> for Value<'a> {
            fn from(value: &&'a $owned) -> Self {
                Self::$variant(Some(Cow::Borrowed(*value)))
            }
        }
    };
}

buffer!(String, str, Text);
buffer!(Vec<u8>, [u8], Binary);

impl<const N: usize> Nullable for [u8; N] {
    fn null() -> Value<'static> {
        Value::Binary(None)
    }
}

impl<'a, const N: usize> From<&'a [u8; N]> for Value<'a> {
    fn from(value: &'a [u8; N]) -> Self {
        Self::Binary(Some(Cow::Borrowed(value)))
    }
}

impl From<&Self> for Value<'_> {
    fn from(value: &Self) -> Self {
        value.clone()
    }
}

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
use sqlx::TypeInfo as _;
use sqlx::types::chrono;
use sqlx::{Column as _, Row as _, ValueRef as _};
use ulid::Ulid;
use uuid::Uuid;

use crate::Result;
use crate::numeric::Decimal;

use super::super::Json;
use super::temporal;

/// Map a driver-neutral row to an owned value without an ORM or Serde requirement.
///
/// Deriving this trait maps named fields by column name, and `#[db(rename = "column")]`
/// overrides a field's name. Extra columns are ignored. Missing columns still fail for `Option` fields.
/// `#[db(json)]` deserializes a non-NULL JSON column into a field implementing
/// `serde::de::DeserializeOwned`. Optional JSON fields accept JSON null, not SQL NULL.
/// Use `#[db(json(nullable))]` on an explicit `Option<T>` field to decode SQL NULL
/// as `None` and non-NULL JSON as `T`.
///
/// ```
/// use laravel::db;
/// #[derive(db::FromRow)]
/// struct User {
///     id: i64,
///     #[db(rename = "email_address")]
///     email: String,
///     #[db(json)]
///     roles: Vec<String>,
///     #[db(json(nullable))]
///     preferences: Option<serde_json::Value>,
/// }
/// ```
pub trait FromRow: Sized {
    /// Decode this value from a row, returning missing-column or decoding errors.
    ///
    /// # Errors
    /// Returns an error when a required column is missing or cannot be decoded.
    fn from_row(row: &AnyRow) -> Result<Self>;
}

/// A native row decoded only when a column is requested.
/// Unsupported native columns remain accessible by matching the driver's variant.
#[derive(Debug)]
#[non_exhaustive]
pub enum AnyRow {
    /// A native PostgreSQL row.
    #[cfg(feature = "database-postgres")]
    Postgres(sqlx::postgres::PgRow),
    /// A native MySQL row.
    #[cfg(feature = "database-mysql")]
    MySql(sqlx::mysql::MySqlRow),
    /// A native SQLite row.
    #[cfg(feature = "database-sqlite")]
    Sqlite(sqlx::sqlite::SqliteRow),
}

native_from!(
    AnyRow,
    sqlx::postgres::PgRow,
    sqlx::mysql::MySqlRow,
    sqlx::sqlite::SqliteRow
);

/// A column's zero-based position or name.
#[derive(Debug)]
pub enum ColumnIndex<'a> {
    /// A zero-based position.
    Position(usize),
    /// A column name, resolved using the native driver's lookup rules.
    Name(Cow<'a, str>),
}

impl From<usize> for ColumnIndex<'_> {
    fn from(value: usize) -> Self {
        Self::Position(value)
    }
}

impl<'a> From<&'a str> for ColumnIndex<'a> {
    fn from(value: &'a str) -> Self {
        Self::Name(value.into())
    }
}

impl From<String> for ColumnIndex<'_> {
    fn from(value: String) -> Self {
        Self::Name(value.into())
    }
}

impl AnyRow {
    /// Decode a supported column by name or zero-based position, using checked integer conversions.
    ///
    /// # Errors
    /// Fails for missing columns, SQL NULL without `Option`, incompatible types or integer overflow.
    /// Decoding errors identify the column as requested, by name or position.
    pub fn try_get<'a, T: Decode>(&self, index: impl Into<ColumnIndex<'a>>) -> Result<T> {
        let (index, name) = match index.into() {
            ColumnIndex::Position(index) => (dispatch!(self, AnyRow, row => row.try_column(index)?.ordinal()), None),
            ColumnIndex::Name(name) => (
                dispatch!(self, AnyRow, row => row.try_column(name.as_ref())?.ordinal()),
                Some(name),
            ),
        };

        self.decode(index).map_err(|error| match (error, name) {
            (sqlx::Error::ColumnDecode { source, .. }, Some(name)) => sqlx::Error::ColumnDecode {
                index: name.into_owned(),
                source,
            }
            .into(),
            (error, _) => error.into(),
        })
    }

    fn decode<T: Decode>(&self, index: usize) -> sqlx::Result<T> {
        // Reject SQL NULL before native decoders can substitute an empty value...
        if !T::NULLABLE && dispatch!(self, AnyRow, row => row.try_get_raw(index)?.is_null()) {
            return Err(conversion_error(index, sqlx::error::UnexpectedNullError));
        }
        T::decode(self, index)
    }

    /// The number of columns, without decoding their values.
    pub fn len(&self) -> usize {
        dispatch!(self, AnyRow, row => row.len())
    }

    /// Whether this row contains no columns.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The names of columns in their native result order, without decoding values.
    pub fn column_names(&self) -> Vec<&str> {
        dispatch!(self, AnyRow, row => row.columns().iter().map(sqlx::Column::name).collect())
    }
}

/// A value supported by the driver-neutral row interface.
/// The trait is implemented for primitives, temporal types, decimals, JSON, identifiers and nullable forms.
pub trait Decode: private::Sealed + Sized {
    #[doc(hidden)]
    const NULLABLE: bool = false;
    #[doc(hidden)]
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self>;
}

mod private {
    #[doc(hidden)]
    pub trait Sealed {}
}

#[doc(hidden)]
pub use private::Sealed as __DecodeSealed;

#[doc(hidden)]
pub fn __decode_enum<T: serde::de::DeserializeOwned>(row: &AnyRow, index: usize) -> sqlx::Result<T> {
    let value = String::decode(row, index)?;
    serde_json::from_value(serde_json::Value::String(value)).map_err(|error| conversion_error(index, error))
}

pub(super) fn conversion_error(index: usize, error: impl Into<sqlx::error::BoxDynError>) -> sqlx::Error {
    sqlx::Error::ColumnDecode {
        index: index.to_string(),
        source: error.into(),
    }
}

impl private::Sealed for i64 {}
impl Decode for i64 {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        match row {
            #[cfg(feature = "database-postgres")]
            AnyRow::Postgres(row) => match row.try_get_raw(index)?.type_info().name() {
                "INT2" => row.try_get::<i16, _>(index).map(Self::from),
                "INT4" => row.try_get::<i32, _>(index).map(Self::from),
                _ => row.try_get(index),
            },
            #[cfg(feature = "database-mysql")]
            AnyRow::MySql(row) => {
                if row.try_get_raw(index)?.type_info().name().contains("UNSIGNED") {
                    let value = row.try_get::<u64, _>(index)?;
                    return Self::try_from(value).map_err(|error| conversion_error(index, error));
                }
                row.try_get(index)
            }
            #[cfg(feature = "database-sqlite")]
            AnyRow::Sqlite(row) => row.try_get(index),
        }
    }
}

macro_rules! integer {
    ($($type:ty),+) => { $(
        impl private::Sealed for $type {}
        impl Decode for $type {
            fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
                Self::try_from(i64::decode(row, index)?).map_err(|error| conversion_error(index, error))
            }
        }
    )+ };
}

integer!(i8, i16, i32);

impl private::Sealed for u64 {}
impl Decode for u64 {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        match row {
            #[cfg(feature = "database-mysql")]
            AnyRow::MySql(native) if native.try_get_raw(index)?.type_info().name().contains("UNSIGNED") => {
                native.try_get(index)
            }
            _ => Self::try_from(i64::decode(row, index)?).map_err(|error| conversion_error(index, error)),
        }
    }
}

macro_rules! unsigned {
    ($($type:ty),+) => { $(
        impl private::Sealed for $type {}
        impl Decode for $type {
            fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
                Self::try_from(u64::decode(row, index)?).map_err(|error| conversion_error(index, error))
            }
        }
    )+ };
}

unsigned!(u8, u16, u32, usize);

impl private::Sealed for f64 {}
impl Decode for f64 {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        match row {
            #[cfg(feature = "database-postgres")]
            AnyRow::Postgres(row) if row.try_get_raw(index)?.type_info().name() == "FLOAT4" => {
                row.try_get::<f32, _>(index).map(Self::from)
            }
            _ => dispatch!(row, AnyRow, row => row.try_get(index)),
        }
    }
}

macro_rules! native {
    ($($type:ty),+) => { $(
        impl private::Sealed for $type {}
        impl Decode for $type {
            fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
                dispatch!(row, AnyRow, row => row.try_get(index))
            }
        }
    )+ };
}

native!(bool, f32, String, Vec<u8>);

macro_rules! address {
    ($($type:ty),+) => { $(
        impl private::Sealed for $type {}
        impl Decode for $type {
            fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
                String::decode(row, index)?.parse().map_err(|error| conversion_error(index, error))
            }
        }
    )+ };
}

address!(IpAddr, Ipv4Addr, Ipv6Addr);

impl<T: serde::de::DeserializeOwned> private::Sealed for Json<T> {}
impl<T: serde::de::DeserializeOwned> Decode for Json<T> {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        dispatch!(row, AnyRow, row => row.try_get(index))
    }
}

impl private::Sealed for serde_json::Value {}
impl Decode for serde_json::Value {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        Json::<Self>::decode(row, index).map(|value| value.0)
    }
}

impl private::Sealed for Uuid {}
impl Decode for Uuid {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        match row {
            #[cfg(feature = "database-postgres")]
            AnyRow::Postgres(native) if native.try_get_raw(index)?.type_info().name() == "UUID" => {
                native.try_get(index)
            }
            _ => String::decode(row, index)?
                .parse()
                .map_err(|error| conversion_error(index, error)),
        }
    }
}

impl private::Sealed for Ulid {}
impl Decode for Ulid {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        String::decode(row, index)?
            .parse()
            .map_err(|error| conversion_error(index, error))
    }
}

macro_rules! temporal {
    ($type:ty, $native:ty, $convert:ident) => {
        temporal!(
            $type,
            $native,
            $convert,
            |row: &sqlx::mysql::MySqlRow, index| row.try_get::<$native, _>(index),
            |row: &sqlx::sqlite::SqliteRow, index| row.try_get::<$native, _>(index)
        );
    };
    ($type:ty, $native:ty, $convert:ident, $mysql:expr, $sqlite:expr) => {
        impl private::Sealed for $type {}
        impl Decode for $type {
            fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
                let value = match row {
                    #[cfg(feature = "database-postgres")]
                    AnyRow::Postgres(row) => {
                        temporal::guard_postgres(row, index)?;
                        row.try_get::<$native, _>(index)
                    }
                    #[cfg(feature = "database-mysql")]
                    AnyRow::MySql(row) => ($mysql)(row, index),
                    #[cfg(feature = "database-sqlite")]
                    AnyRow::Sqlite(row) => ($sqlite)(row, index),
                }?;
                temporal::$convert(value).map_err(|error| conversion_error(index, error))
            }
        }
    };
}

temporal!(Date, chrono::NaiveDate, from_date);
temporal!(
    Time,
    chrono::NaiveTime,
    from_time,
    temporal::mysql_time,
    |row: &sqlx::sqlite::SqliteRow, index| row.try_get::<chrono::NaiveTime, _>(index)
);
temporal!(
    DateTime,
    chrono::NaiveDateTime,
    from_datetime,
    |row: &sqlx::mysql::MySqlRow, index| row.try_get::<chrono::NaiveDateTime, _>(index),
    temporal::sqlite_datetime
);
temporal!(
    Timestamp,
    chrono::DateTime<chrono::Utc>,
    from_timestamp,
    |row: &sqlx::mysql::MySqlRow, index| row.try_get::<chrono::DateTime<chrono::Utc>, _>(index),
    temporal::sqlite_timestamp
);

impl private::Sealed for Decimal {}
impl Decode for Decimal {
    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        match row {
            #[cfg(feature = "database-postgres")]
            AnyRow::Postgres(row) => row.try_get(index),
            #[cfg(feature = "database-mysql")]
            AnyRow::MySql(row) => row.try_get(index),
            #[cfg(feature = "database-sqlite")]
            AnyRow::Sqlite(row) => row
                .try_get::<String, _>(index)?
                .parse()
                .map_err(|error| conversion_error(index, error)),
        }
    }
}

impl<T: Decode> private::Sealed for Option<T> {}
impl<T: Decode> Decode for Option<T> {
    const NULLABLE: bool = true;

    fn decode(row: &AnyRow, index: usize) -> sqlx::Result<Self> {
        if dispatch!(row, AnyRow, row => row.try_get_raw(index)?.is_null()) {
            return Ok(None);
        }
        T::decode(row, index).map(Some)
    }
}

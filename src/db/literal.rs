use std::borrow::Cow;

use crate::{Error, Result};

use super::{Backend, Connection};

/// A primitive SQL literal. Prefer query bindings; escaping is for SQL that cannot accept a parameter.
#[derive(Clone, Debug)]
pub enum Literal<'a> {
    /// SQL NULL.
    Null,
    /// A boolean.
    Boolean(bool),
    /// A signed integer.
    Integer(i64),
    /// An unsigned integer.
    Unsigned(u64),
    /// A finite floating-point number.
    Float(f64),
    /// Unicode text, without NUL characters.
    Text(Cow<'a, str>),
    /// Arbitrary bytes.
    Binary(Cow<'a, [u8]>),
}

impl<'a> From<&'a str> for Literal<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value.into())
    }
}

impl From<String> for Literal<'_> {
    fn from(value: String) -> Self {
        Self::Text(value.into())
    }
}

impl<'a> From<&'a [u8]> for Literal<'a> {
    fn from(value: &'a [u8]) -> Self {
        Self::Binary(value.into())
    }
}

impl From<Vec<u8>> for Literal<'_> {
    fn from(value: Vec<u8>) -> Self {
        Self::Binary(value.into())
    }
}

impl<'a, T: Into<Literal<'a>>> From<Option<T>> for Literal<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

macro_rules! numbers {
    ($variant:ident: $($type:ty),+) => {
        $(impl From<$type> for Literal<'_> {
            fn from(value: $type) -> Self { Self::$variant(value.into()) }
        })+
    };
}

numbers!(Integer: i8, i16, i32, i64);
numbers!(Unsigned: u8, u16, u32, u64);
numbers!(Float: f32, f64);
numbers!(Boolean: bool);

impl<DB: Backend> Connection<DB> {
    /// Escape a primitive as driver-specific, SQLx-safe SQL without opening a connection.
    /// MySQL text uses a UTF-8 hex expression, independent of backslash-escaping SQL modes.
    /// PostgreSQL text explicitly escapes backslashes, independent of `standard_conforming_strings`.
    /// This escapes values, not identifiers. Prefer `.bind` whenever SQL accepts a parameter.
    ///
    /// # Errors
    /// Rejects non-finite floats and NUL-containing text; use binary values for arbitrary bytes.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let literal = connection.escape("O'Reilly")?;
    /// assert_eq!(literal.as_str(), "'O''Reilly'");
    /// # Ok(()) }
    /// ```
    pub fn escape<'a>(&self, value: impl Into<Literal<'a>>) -> Result<sqlx::SqlStr> {
        let sql = match value.into() {
            Literal::Null => "NULL".into(),
            Literal::Boolean(value) if DB::NAME == "PostgreSQL" => if value { "TRUE" } else { "FALSE" }.into(),
            Literal::Boolean(value) => if value { "1" } else { "0" }.into(),
            Literal::Integer(value) => value.to_string(),
            Literal::Unsigned(value) => value.to_string(),
            Literal::Float(value) if value.is_finite() => value.to_string(),
            Literal::Float(_) => return Err(Error::msg(500, "Cannot escape a non-finite database literal")),
            Literal::Text(value) => {
                if value.contains('\0') {
                    return Err(Error::msg(
                        500,
                        "Cannot escape NUL-containing text; bind or escape binary bytes",
                    ));
                }
                match DB::NAME {
                    "MySQL" => format!("CONVERT(X'{}' USING utf8mb4)", hex::encode(value.as_bytes())),
                    "PostgreSQL" => format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
                    _ => format!("'{}'", value.replace('\'', "''")),
                }
            }
            Literal::Binary(value) => {
                let hex = hex::encode(value);
                match DB::NAME {
                    "PostgreSQL" => format!("E'\\\\x{hex}'::pg_catalog.bytea"),
                    _ => format!("X'{hex}'"),
                }
            }
        };
        Ok(sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(sql)))
    }
}

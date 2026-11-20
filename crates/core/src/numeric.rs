//! Numeric values for application and domain code, independent of database support.

/// An arbitrary-precision decimal: [`bigdecimal::BigDecimal`], re-exported.
/// Serde accepts decimal strings and JSON numbers. Serialization produces a string
/// to preserve precision in clients. Prefer parsing text over converting a float.
/// Laravel's request decoding preserves numeric text for ordinary `Decimal` fields.
/// With direct Serde decoding, or with `untagged` or `flatten` buffering, use strings
/// to avoid floats.
///
/// ```
/// use laravel::numeric::Decimal;
///
/// let amount: Decimal = "19.99".parse()?;
/// let fee: Decimal = "0.01".parse()?;
/// assert_eq!((amount + fee).to_string(), "20.00");
/// # Ok::<_, laravel::Error>(())
/// ```
pub use bigdecimal::BigDecimal as Decimal;

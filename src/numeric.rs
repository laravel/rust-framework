//! Numeric values for application and domain code, independent of database support.

/// An arbitrary-precision decimal: [`bigdecimal::BigDecimal`], re-exported.
/// Serde accepts decimal strings and JSON numbers; serialization produces a string
/// to preserve precision in clients. Prefer parsing text over converting a float.
/// Omega request decoding preserves numeric text for ordinary Decimal fields. Use
/// strings with direct Serde decoding or `untagged`/`flatten` buffering to avoid floats.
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

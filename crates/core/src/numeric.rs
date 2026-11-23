//! `laravel::numeric`, which the `laravel-rust` package documents.

/// An arbitrary-precision decimal, re-exported from [`bigdecimal::BigDecimal`].
///
/// A `Decimal` deserializes from a decimal string or a JSON number, and serializes as a string so
/// that clients keep its precision. Create one by parsing text rather than converting a float.
///
/// Laravel's request decoding keeps the exact numeric text for ordinary `Decimal` fields. If you
/// decode with Serde directly, or through `untagged` or `flatten`, which buffer the input, send
/// decimals as strings so they never pass through a float.
///
/// ```
/// use laravel::numeric::Decimal;
///
/// let amount: Decimal = "19.99".parse()?;
/// let fee: Decimal = "0.01".parse()?;
///
/// assert_eq!((amount + fee).to_string(), "20.00");
/// # Ok::<_, laravel::Error>(())
/// ```
pub use bigdecimal::BigDecimal as Decimal;

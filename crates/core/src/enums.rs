//! The trait that `#[derive(laravel::Enum)]` implements.

/// A fieldless enum whose variants are known, implemented by `#[derive(laravel::Enum)]`.
///
/// Bound a generic function by it to work with any such enum, such as to build a select field's
/// options:
///
/// ```
/// use std::fmt::Display;
///
/// fn options<E: laravel::Enum + Display>() -> Vec<(String, String)> {
///     E::VARIANTS.iter().map(|variant| (variant.name(), variant.to_string())).collect()
/// }
///
/// #[derive(serde::Serialize, serde::Deserialize, laravel::Enum)]
/// #[serde(rename_all = "snake_case")]
/// enum Status { Pending, OnHold }
///
/// impl Display for Status {
///     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
///         f.write_str(match self { Status::Pending => "Pending", Status::OnHold => "On hold" })
///     }
/// }
///
/// assert_eq!(
///     options::<Status>(),
///     [("pending".into(), "Pending".into()), ("on_hold".into(), "On hold".into())],
/// );
/// ```
pub trait Enum: serde::Serialize + Sized + 'static {
    /// Every variant of the enum, in declaration order.
    const VARIANTS: &'static [Self];

    /// The variant's Serde name: the value the database stores and validation rules compare.
    ///
    /// # Panics
    ///
    /// Panics if the enum doesn't serialize as a string, such as with `#[serde(untagged)]`.
    fn name(&self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(name)) => name,
            _ => panic!("Enum requires a Serde string representation"),
        }
    }
}

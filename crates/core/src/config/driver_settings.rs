//! Settings of a driver's own type, for a driver that several stores or connections use differently.

use std::any::{Any, type_name};
use std::fmt;
use std::sync::Arc;

use crate::Result;

/// A custom driver's settings, of the driver's own type. Clones share them.
///
/// Give a custom store, mailer, or queue connection its settings with its `settings` method,
/// such as [`CustomStore::settings`](crate::config::cache::CustomStore::settings). The driver's
/// factory reads them back as their type.
///
/// Two settings are equal only when they're the same settings or clones of them, not when they
/// hold equal values, since the settings' type needn't implement `PartialEq`.
#[derive(Clone)]
pub struct DriverSettings {
    value: Arc<dyn Settings>,
    type_name: &'static str,
}

/// Settings that can be read back as their own type, and shown in debug output.
trait Settings: Any + fmt::Debug + Send + Sync {}

impl<T: Any + fmt::Debug + Send + Sync> Settings for T {}

impl DriverSettings {
    pub(crate) fn new<T: fmt::Debug + Send + Sync + 'static>(settings: T) -> Self {
        Self {
            value: Arc::new(settings),
            type_name: type_name::<T>(),
        }
    }

    /// The settings as the driver's own type. `owner` names whose settings they are in errors, such as
    /// ``cache store `files` ``.
    ///
    /// # Errors
    ///
    /// Fails when there are no settings, or they're of another type.
    #[doc(hidden)]
    pub fn downcast<T: 'static>(settings: Option<&Self>, owner: impl fmt::Display) -> Result<&T> {
        let expected = type_name::<T>();
        let Some(settings) = settings else {
            return Err(crate::error::fail(format!(
                "{owner} has no settings, but its driver expects `{expected}`"
            )));
        };
        let value: &dyn Any = &*settings.value;

        value.downcast_ref().ok_or_else(|| {
            crate::error::fail(format!(
                "{owner} has settings of type `{}`, but its driver expects `{expected}`",
                settings.type_name,
            ))
        })
    }
}

impl fmt::Debug for DriverSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

impl PartialEq for DriverSettings {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.value, &other.value)
    }
}

impl Eq for DriverSettings {}

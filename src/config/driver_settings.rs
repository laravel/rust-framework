//! Settings of a driver's own type, for a driver that several stores or connections use differently.

use std::any::{Any, type_name};
use std::fmt;
use std::sync::Arc;

/// A custom driver's settings, of the driver's own type. Clones share them.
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

    /// The settings as a `T`, or `None` when they're of another type.
    #[must_use]
    pub fn get<T: 'static>(&self) -> Option<&T> {
        let value: &dyn Any = &*self.value;

        value.downcast_ref()
    }

    /// The name of the settings' type, for error messages.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        self.type_name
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

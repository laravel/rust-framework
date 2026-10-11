//! Values keyed by their type: config sections and services.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// A value of any type, shared by its consumers.
pub(crate) type Shared = Arc<dyn Any + Send + Sync>;

/// Shared values keyed by their type, at most one per type, with the type's
/// name for messages.
#[derive(Clone, Default)]
pub(crate) struct TypeMap(HashMap<TypeId, (&'static str, Shared)>);

impl TypeMap {
    /// The value of type `T`.
    pub(crate) fn get<T: 'static>(&self) -> Option<&T> {
        self.0.get(&TypeId::of::<T>())?.1.downcast_ref()
    }

    /// The type names, sorted, for `Debug` output.
    pub(crate) fn names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.0.values().map(|(name, _)| *name).collect();
        names.sort_unstable();

        names
    }

    /// Set the value of type `T`, replacing any other.
    pub(crate) fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.0.insert(TypeId::of::<T>(), (type_name::<T>(), Arc::new(value)));
    }

    /// The value of type `T`, to keep.
    pub(crate) fn shared<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.0.get(&TypeId::of::<T>())?.1).downcast().ok()
    }

    /// The service handle keyed by `T`, including an unsized trait object.
    pub(crate) fn service<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.0.get(&TypeId::of::<T>())?.1.downcast_ref::<Arc<T>>().cloned()
    }

    /// The value of type `T`, to change, as `Arc::make_mut` gives it: in
    /// place when nothing else shares it, or else a copy, so what shares it
    /// doesn't see it change.
    pub(crate) fn make_mut<T: Clone + Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        let (_, value) = self.0.get_mut(&TypeId::of::<T>())?;

        if Arc::get_mut(value).is_none() {
            let copy = value.downcast_ref::<T>()?.clone();
            *value = Arc::new(copy);
        }

        Arc::get_mut(value)?.downcast_mut()
    }
}

/// Values that are already erased, with their type's ID and name.
impl FromIterator<(TypeId, &'static str, Shared)> for TypeMap {
    fn from_iter<I: IntoIterator<Item = (TypeId, &'static str, Shared)>>(values: I) -> Self {
        Self(
            values
                .into_iter()
                .map(|(type_id, name, value)| (type_id, (name, value)))
                .collect(),
        )
    }
}

impl fmt::Debug for TypeMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_found_by_type() {
        let mut map = TypeMap::default();
        map.insert(1_u8);
        map.insert("one");

        assert_eq!(map.get::<u8>(), Some(&1));
        assert_eq!(map.get::<&str>(), Some(&"one"));
        assert_eq!(map.get::<u16>(), None);
    }
}

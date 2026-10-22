//! Context values attached to log lines.

use std::sync::{Arc, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::Context;

/// A context's values, both those its log lines carry and hidden ones.
#[derive(Debug, Clone, Default)]
pub struct Values {
    pub(crate) logged: Map<String, Value>,
    hidden: Map<String, Value>,
}

/// Add a value to the current context, such as the user or tenant a
/// request is for. Every log line written in the context from then on
/// carries it, including the error reported if the request fails:
///
/// ```no_run
/// use laravel::http::{Middleware, Next, Request, Response};
///
/// # fn tenant_of(request: &Request) -> &'static str { "acme" }
/// struct IdentifyTenant;
///
/// impl Middleware for IdentifyTenant {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         laravel::context::add("tenant", tenant_of(&request));
///
///         Ok(next.run(request).await)
///     }
/// }
/// ```
///
/// If a value can't be serialized as JSON, `add` logs an error and doesn't
/// add the value, as the session does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn add(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add()").add_value(key, value, false);
}

/// Add a value to the current context that log lines don't carry, such as
/// one only the application's own code reads.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn add_hidden(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add_hidden()").add_value(key, value, true);
}

/// A value added to the current context, or `None` if the key has no
/// value or the value isn't a `T`.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
#[must_use]
pub fn get<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get()").value(key, false)
}

/// A value added to the current context with [`add_hidden`].
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
#[must_use]
pub fn get_hidden<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get_hidden()").value(key, true)
}

/// Whether a value was added to the current context with [`add`].
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
#[must_use]
pub fn has(key: &str) -> bool {
    Context::expect("laravel::context::has()")
        .values()
        .logged
        .contains_key(key)
}

/// Remove a value added with [`add`], so later log lines don't carry it.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn forget(key: &str) {
    Context::expect("laravel::context::forget()").change_values(|values| values.logged.remove(key));
}

/// Remove a value added with [`add_hidden`].
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn forget_hidden(key: &str) {
    Context::expect("laravel::context::forget_hidden()").change_values(|values| values.hidden.remove(key));
}

/// Every value added to the current context with [`add`].
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
#[must_use]
pub fn all() -> Map<String, Value> {
    Context::expect("laravel::context::all()").values().logged.clone()
}

impl Context {
    /// The context's values, as they are now.
    pub(crate) fn values(&self) -> Arc<Values> {
        Arc::clone(&self.state.values.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn add_value(&self, key: &str, value: impl Serialize, hidden: bool) {
        // Serialize before locking because serialization may log and read these values...
        let value = match serde_json::to_value(value) {
            Ok(value) => value,
            Err(error) => {
                tracing::error!(key, %error, "the context value can't be serialized as JSON, so it wasn't added");
                return;
            }
        };

        self.change_values(|values| {
            let values = if hidden { &mut values.hidden } else { &mut values.logged };

            values.insert(key.to_owned(), value);
        });
    }

    fn value<T: DeserializeOwned>(&self, key: &str, hidden: bool) -> Option<T> {
        // Deserialize from a snapshot outside the lock so deserialization can reenter...
        let snapshot = self.values();
        let values = if hidden { &snapshot.hidden } else { &snapshot.logged };

        T::deserialize(values.get(key)?).ok()
    }

    /// Change the values, copying them only while a log line still holds
    /// the last version.
    fn change_values<R>(&self, change: impl FnOnce(&mut Values) -> R) -> R {
        let mut values = self.state.values.lock().unwrap_or_else(PoisonError::into_inner);

        change(Arc::make_mut(&mut values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Shared;

    fn context() -> Context {
        Context::new(Shared::empty(), None)
    }

    #[test]
    fn values_are_added_read_and_forgotten() {
        context().sync_scope(|| {
            add("user_id", 42);
            add_hidden("token", "secret");

            assert_eq!(get::<u64>("user_id"), Some(42));
            assert_eq!(get::<String>("user_id"), None, "not a `String`");
            assert_eq!(get::<String>("token"), None, "hidden");
            assert_eq!(get_hidden::<String>("token").as_deref(), Some("secret"));
            assert!(has("user_id"));
            assert_eq!(
                all(),
                serde_json::json!({ "user_id": 42 }).as_object().cloned().unwrap()
            );

            forget("user_id");
            forget_hidden("token");
            assert!(!has("user_id"));
            assert_eq!(get_hidden::<String>("token"), None);
        });
    }

    #[test]
    fn each_context_has_values_of_its_own() {
        context().sync_scope(|| add("user_id", 42));

        context().sync_scope(|| assert!(!has("user_id")));
    }

    #[test]
    fn a_value_can_add_values_while_its_serialized() {
        struct Tenant;

        impl Serialize for Tenant {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                add("serialized", true);
                serializer.serialize_str("acme")
            }
        }

        context().sync_scope(|| {
            add("tenant", Tenant);

            assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
            assert!(has("serialized"));
        });
    }
}

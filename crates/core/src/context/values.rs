use std::sync::{Arc, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::Context;
use crate::context::Internals;

/// A context's values, both those its log lines carry and hidden ones.
#[derive(Debug, Clone, Default)]
pub struct Values {
    #[doc(hidden)]
    pub logged: Map<String, Value>,
    pub(super) hidden: Map<String, Value>,
}

/// Adds a value to the current context, such as the user or tenant that a request is for.
///
/// Every log line written in the context from then on carries the value, including the report of
/// an error that fails the request. Adding a key again replaces its value.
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
/// If the value can't be serialized as JSON, `add` logs an error and leaves
/// the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn add(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add()").add_value(key, value, false);
}

/// Adds a value to the current context that log lines don't carry, such as a token that only
/// your own code reads.
///
/// Read the value with [`get_hidden`].
///
/// If the value can't be serialized as JSON, `add_hidden` logs an error and
/// leaves the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn add_hidden(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add_hidden()").add_value(key, value, true);
}

/// Returns the value added to the current context with [`add`], or `None` if
/// the key has no value or the value doesn't deserialize as a `T`.
///
/// ```no_run
/// # fn example() {
/// let tenant: Option<String> = laravel::context::get("tenant");
/// # }
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn get<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get()").value(key, false)
}

/// Returns the value added to the current context with [`add_hidden`], or
/// `None` if the key has no hidden value or the value doesn't deserialize as
/// a `T`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn get_hidden<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get_hidden()").value(key, true)
}

/// Returns whether the current context has a value for `key`, added with
/// [`add`]. Hidden values don't count.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn has(key: &str) -> bool {
    Context::expect("laravel::context::has()")
        .values()
        .logged
        .contains_key(key)
}

/// Removes the value added with [`add`] for `key`, so later log lines don't
/// carry it.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn forget(key: &str) {
    Context::expect("laravel::context::forget()").change_values(|values| values.logged.remove(key));
}

/// Removes the value added with [`add_hidden`] for `key`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn forget_hidden(key: &str) {
    Context::expect("laravel::context::forget_hidden()").change_values(|values| values.hidden.remove(key));
}

/// Returns every value added to the current context with [`add`], without
/// the hidden ones.
///
/// A `tracing` layer also receives events written outside the application, such as at startup,
/// so check for a context before calling `all`:
///
/// ```
/// use laravel::context::{self, Context};
///
/// let values = Context::current().map(|_| context::all()).unwrap_or_default();
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn all() -> Map<String, Value> {
    Context::expect("laravel::context::all()").values().logged.clone()
}

/// Returns the value added to the current context with [`add`] and removes it, so later log lines
/// don't carry it. Returns `None` if the key has no value or the value doesn't deserialize as a
/// `T`; the value is removed either way.
///
/// ```no_run
/// # fn example() {
/// let coupon: Option<String> = laravel::context::pull("coupon");
/// # }
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn pull<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::pull()").pull_value(key, false)
}

/// Returns the value added to the current context with [`add_hidden`] and removes it. Returns
/// `None` if the key has no hidden value or the value doesn't deserialize as a `T`; the value is
/// removed either way.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn pull_hidden<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::pull_hidden()").pull_value(key, true)
}

/// Pushes a value onto the stack under `key` in the current context, such as each step a request
/// takes. The first push starts the stack.
///
/// Every log line written in the context from then on carries the whole stack, in the order its
/// values were pushed.
///
/// ```no_run
/// # fn example() {
/// laravel::context::push("breadcrumbs", "cart");
/// laravel::context::push("breadcrumbs", "checkout");
///
/// let breadcrumbs: Option<Vec<String>> = laravel::context::get("breadcrumbs");
/// # }
/// ```
///
/// If the key holds a value that isn't a stack, or the value can't be serialized as JSON, `push`
/// logs an error and leaves the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn push(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::push()").push_value(key, value, false);
}

/// Pushes a value onto the hidden stack under `key`, which log lines don't carry.
///
/// Read the stack with [`get_hidden`].
///
/// If the key holds a hidden value that isn't a stack, or the value can't be serialized as JSON,
/// `push_hidden` logs an error and leaves the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn push_hidden(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::push_hidden()").push_value(key, value, true);
}

/// Removes the last value pushed onto the stack under `key` with [`push`] and returns it.
///
/// Returns `None` and leaves the context unchanged if the key has no value, its stack is empty,
/// or its value isn't a stack. If the last value doesn't deserialize as a `T`, `pop` removes it
/// and returns `None`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn pop<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::pop()").pop_value(key, false)
}

/// Removes the last value pushed onto the hidden stack under `key` with [`push_hidden`] and
/// returns it, or `None` in the cases that [`pop`] does.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn pop_hidden<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::pop_hidden()").pop_value(key, true)
}

/// Returns whether the stack under `key`, pushed with [`push`], holds `value`.
///
/// Values are compared as JSON, so the number `1` isn't the string `"1"`. Returns `false` if the
/// key has no value, its value isn't a stack, or `value` can't be serialized as JSON.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn stack_contains(key: &str, value: impl Serialize) -> bool {
    Context::expect("laravel::context::stack_contains()").contains_value(key, value, false)
}

/// Returns whether the hidden stack under `key`, pushed with [`push_hidden`], holds `value`,
/// compared as [`stack_contains`] compares.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn hidden_stack_contains(key: &str, value: impl Serialize) -> bool {
    Context::expect("laravel::context::hidden_stack_contains()").contains_value(key, value, true)
}

/// Adds `amount` to the counter under `key` in the current context, such as the number of
/// queries a request has run. A key with no value counts from 0.
///
/// ```no_run
/// # fn example() {
/// laravel::context::increment("queries", 1);
/// # }
/// ```
///
/// A fractional number counts as its whole part, and a value that isn't a number counts from 0.
/// The counter stops at `i64::MAX`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn increment(key: &str, amount: i64) {
    Context::expect("laravel::context::increment()").count_value(key, |count| count.saturating_add(amount));
}

/// Subtracts `amount` from the counter under `key`, which counts as [`increment`] counts. The
/// counter stops at `i64::MIN`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn decrement(key: &str, amount: i64) {
    Context::expect("laravel::context::decrement()").count_value(key, |count| count.saturating_sub(amount));
}

impl Values {
    pub const fn hidden(&self) -> &Map<String, Value> {
        &self.hidden
    }

    const fn map(&self, hidden: bool) -> &Map<String, Value> {
        if hidden { &self.hidden } else { &self.logged }
    }

    const fn map_mut(&mut self, hidden: bool) -> &mut Map<String, Value> {
        if hidden { &mut self.hidden } else { &mut self.logged }
    }
}

/// A value as JSON, or `None` after logging that it has none.
fn serialized(key: &str, value: impl Serialize) -> Option<Value> {
    match serde_json::to_value(value) {
        Ok(value) => Some(value),
        Err(error) => {
            crate::foundation::telemetry::logging(
                &error,
                || tracing::error!(key, %error, "the context value can't be serialized as JSON, so it wasn't added"),
            );
            None
        }
    }
}

/// What a counter counts from: a number's whole part, within `i64`, and 0 for any other value.
fn count_of(value: &Value) -> i64 {
    let Value::Number(number) = value else { return 0 };

    #[expect(
        clippy::cast_possible_truncation,
        reason = "a float is truncated toward zero and stops at the bounds of `i64`"
    )]
    number
        .as_i64()
        .or_else(|| number.as_f64().map(|float| float as i64))
        .unwrap_or_default()
}

impl Context {
    fn add_value(&self, key: &str, value: impl Serialize, hidden: bool) {
        // Serialize before locking because serialization may log and read these values...
        let Some(value) = serialized(key, value) else { return };

        self.change_values(|values| values.map_mut(hidden).insert(key.to_owned(), value));
    }

    fn pull_value<T: DeserializeOwned>(&self, key: &str, hidden: bool) -> Option<T> {
        let value = self.change_values(|values| values.map_mut(hidden).remove(key))?;

        // Deserialize outside the lock so deserialization can reenter...
        T::deserialize(value).ok()
    }

    fn push_value(&self, key: &str, value: impl Serialize, hidden: bool) {
        let Some(value) = serialized(key, value) else { return };
        let pushed = self.change_values(|values| {
            let stack = values
                .map_mut(hidden)
                .entry(key)
                .or_insert_with(|| Value::Array(Vec::new()));
            let Value::Array(stack) = stack else { return false };
            stack.push(value);

            true
        });

        // A hidden stack takes this path too, so the line names the key and neither value...
        if !pushed {
            tracing::error!(key, "the context value isn't a list, so nothing was pushed onto it");
        }
    }

    fn pop_value<T: DeserializeOwned>(&self, key: &str, hidden: bool) -> Option<T> {
        let value = self.change_values(|values| match values.map_mut(hidden).get_mut(key) {
            Some(Value::Array(stack)) => stack.pop(),
            _ => None,
        })?;

        T::deserialize(value).ok()
    }

    fn contains_value(&self, key: &str, value: impl Serialize, hidden: bool) -> bool {
        let Ok(value) = serde_json::to_value(value) else {
            return false;
        };

        matches!(self.values().map(hidden).get(key), Some(Value::Array(stack)) if stack.contains(&value))
    }

    fn count_value(&self, key: &str, change: impl FnOnce(i64) -> i64) {
        self.change_values(|values| {
            let count = values.logged.get(key).map_or(0, count_of);

            values.logged.insert(key.to_owned(), Value::from(change(count)));
        });
    }

    fn value<T: DeserializeOwned>(&self, key: &str, hidden: bool) -> Option<T> {
        // Deserialize from a snapshot outside the lock so deserialization can reenter...
        let snapshot = self.values();

        T::deserialize(snapshot.map(hidden).get(key)?).ok()
    }

    pub(super) fn change_values<R>(&self, change: impl FnOnce(&mut Values) -> R) -> R {
        let mut values = self.state.cold().values.lock().unwrap_or_else(PoisonError::into_inner);

        change(Arc::make_mut(&mut values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::App;

    fn context() -> Context {
        Context::new(App::empty(), None)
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

    /// Records the fields of every event, as a log channel would write them.
    #[derive(Clone, Default)]
    struct Events(Arc<std::sync::Mutex<Vec<Fields>>>);

    type Fields = Vec<(String, String)>;

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
        fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
            struct Visitor(Fields);

            impl tracing::field::Visit for Visitor {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    self.0.push((field.name().to_owned(), format!("{value:?}")));
                }

                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    self.0.push((field.name().to_owned(), value.to_owned()));
                }
            }

            let mut fields = Visitor(vec![("level".to_owned(), event.metadata().level().to_string())]);
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
    }

    struct Unserializable;

    impl Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("this value has no JSON form"))
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        let Value::Object(object) = value else {
            panic!("{value} isn't an object")
        };

        object
    }

    #[test]
    fn values_are_pushed_onto_a_stack_in_order() {
        context().sync_scope(|| {
            push("breadcrumbs", "login");
            push("breadcrumbs", "checkout");
            push_hidden("tokens", "first");
            push_hidden("tokens", "second");

            assert_eq!(
                all(),
                object(serde_json::json!({ "breadcrumbs": ["login", "checkout"] })),
                "without the hidden stack"
            );
            assert_eq!(
                get_hidden::<Vec<String>>("tokens"),
                Some(vec!["first".to_owned(), "second".to_owned()])
            );
            assert_eq!(get_hidden::<Vec<String>>("breadcrumbs"), None);
        });
    }

    #[test]
    fn pushing_onto_a_value_that_isnt_a_list_leaves_it_and_logs_the_key_alone() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let events = Events::default();

        tracing::subscriber::with_default(tracing_subscriber::registry().with(events.clone()), || {
            context().sync_scope(|| {
                add("tenant", "acme");
                add_hidden("token", "held-secret");

                push("tenant", "globex");
                push_hidden("token", "pushed-secret");

                assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
                assert_eq!(get_hidden::<String>("token").as_deref(), Some("held-secret"));
            });
        });

        let line = |key: &str| {
            vec![
                ("level".to_owned(), "ERROR".to_owned()),
                (
                    "message".to_owned(),
                    "the context value isn't a list, so nothing was pushed onto it".to_owned(),
                ),
                ("key".to_owned(), key.to_owned()),
            ]
        };
        assert_eq!(*events.0.lock().unwrap(), [line("tenant"), line("token")]);
    }

    #[test]
    fn pushing_a_value_that_cant_be_serialized_changes_nothing() {
        context().sync_scope(|| {
            push("breadcrumbs", "login");
            push_hidden("tokens", "first");

            push("breadcrumbs", Unserializable);
            push("new", Unserializable);
            push_hidden("tokens", Unserializable);

            assert_eq!(all(), object(serde_json::json!({ "breadcrumbs": ["login"] })));
            assert_eq!(get_hidden::<Vec<String>>("tokens"), Some(vec!["first".to_owned()]));
        });
    }

    #[test]
    fn the_last_value_is_popped_off_a_stack() {
        context().sync_scope(|| {
            push("breadcrumbs", "login");
            push("breadcrumbs", "checkout");
            push_hidden("tokens", "first");
            add("tenant", "acme");

            assert_eq!(pop::<String>("breadcrumbs").as_deref(), Some("checkout"));
            assert_eq!(get::<Vec<String>>("breadcrumbs"), Some(vec!["login".to_owned()]));
            assert_eq!(pop::<String>("tokens"), None, "hidden");
            assert_eq!(pop_hidden::<String>("tokens").as_deref(), Some("first"));
            assert_eq!(pop_hidden::<String>("tokens"), None, "empty");
            assert_eq!(get_hidden::<Vec<String>>("tokens"), Some(Vec::new()));

            assert_eq!(pop::<String>("missing"), None);
            assert!(!has("missing"));
            assert_eq!(pop::<String>("tenant"), None, "not a list");
            assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));

            add_hidden("plan", "pro");
            assert_eq!(pop_hidden::<String>("missing"), None);
            assert_eq!(get_hidden::<Value>("missing"), None);
            assert_eq!(pop_hidden::<String>("plan"), None, "not a list");
            assert_eq!(get_hidden::<String>("plan").as_deref(), Some("pro"));
        });
    }

    #[test]
    fn popping_a_value_of_another_type_still_removes_it() {
        context().sync_scope(|| {
            push("breadcrumbs", "login");
            push("breadcrumbs", "checkout");

            push_hidden("tokens", "first");
            push_hidden("tokens", "second");

            assert_eq!(pop::<u64>("breadcrumbs"), None);
            assert_eq!(get::<Vec<String>>("breadcrumbs"), Some(vec!["login".to_owned()]));
            assert_eq!(pop_hidden::<u64>("tokens"), None);
            assert_eq!(get_hidden::<Vec<String>>("tokens"), Some(vec!["first".to_owned()]));
        });
    }

    #[test]
    fn a_stack_contains_the_values_equal_to_the_serialized_one() {
        context().sync_scope(|| {
            push("ids", "1");
            push("ids", 2);
            push_hidden("tokens", "first");
            add("tenant", "acme");

            assert!(stack_contains("ids", "1"));
            assert!(stack_contains("ids", 2));
            assert!(!stack_contains("ids", 1), "`1` isn't `\"1\"`");
            assert!(!stack_contains("ids", 3));
            assert!(!stack_contains("ids", Unserializable));
            assert!(!stack_contains("missing", 2));
            assert!(!stack_contains("tenant", "acme"), "not a list");
            assert!(!stack_contains("tokens", "first"), "hidden");

            assert!(hidden_stack_contains("tokens", "first"));
            assert!(!hidden_stack_contains("tokens", "second"));
            assert!(!hidden_stack_contains("ids", 2));
            assert!(!hidden_stack_contains("tokens", Unserializable));
            assert!(!hidden_stack_contains("missing", "first"));
            add_hidden("plan", "pro");
            assert!(!hidden_stack_contains("plan", "pro"), "not a list");
        });
    }

    #[test]
    fn counters_add_to_the_number_under_a_key() {
        context().sync_scope(|| {
            let counts = |value: Value, amount: i64| {
                add("count", value);
                increment("count", amount);

                get::<i64>("count")
            };

            increment("requests", 2);
            increment("requests", 3);
            decrement("requests", 1);
            assert_eq!(get::<i64>("requests"), Some(4));
            decrement("misses", 2);
            assert_eq!(get::<i64>("misses"), Some(-2), "a missing key counts from 0");

            assert_eq!(counts(serde_json::json!(41), 1), Some(42));
            assert_eq!(counts(serde_json::json!(1.9), 1), Some(2), "truncated toward zero");
            assert_eq!(counts(serde_json::json!(-1.9), 1), Some(0));
            assert_eq!(counts(serde_json::json!(1e300), 0), Some(i64::MAX));
            assert_eq!(counts(serde_json::json!(u64::MAX), 0), Some(i64::MAX));
            for value in [
                serde_json::json!("5"),
                serde_json::json!(true),
                serde_json::json!([1]),
                serde_json::json!({ "count": 1 }),
                Value::Null,
            ] {
                assert_eq!(counts(value.clone(), 7), Some(7), "{value} counts from 0");
            }

            assert_eq!(counts(serde_json::json!(i64::MAX), 1), Some(i64::MAX));
            add("count", i64::MIN);
            decrement("count", 1);
            assert_eq!(get::<i64>("count"), Some(i64::MIN));
        });
    }

    #[test]
    fn a_pulled_value_is_removed() {
        context().sync_scope(|| {
            add("tenant", "acme");
            add("user_id", 42);
            add_hidden("token", "secret");

            assert_eq!(pull::<String>("token"), None, "hidden");
            assert_eq!(pull::<String>("tenant").as_deref(), Some("acme"));
            assert!(!has("tenant"));
            assert_eq!(pull::<String>("tenant"), None);
            assert_eq!(pull::<String>("user_id"), None, "not a `String`");
            assert!(!has("user_id"), "removed all the same");

            assert_eq!(pull_hidden::<String>("token").as_deref(), Some("secret"));
            assert_eq!(get_hidden::<String>("token"), None);
            add_hidden("attempts", 3);
            assert_eq!(pull_hidden::<String>("attempts"), None, "not a `String`");
            assert_eq!(get_hidden::<u64>("attempts"), None, "removed all the same");
        });
    }

    #[test]
    fn values_are_serialized_and_deserialized_outside_the_lock() {
        struct Tenant;

        impl Serialize for Tenant {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                add("serialized", true);
                serializer.serialize_str("acme")
            }
        }

        #[derive(Debug, PartialEq)]
        struct Name(String);

        impl<'de> serde::Deserialize<'de> for Name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                assert!(has("tenants"));
                String::deserialize(deserializer).map(Self)
            }
        }

        context().sync_scope(|| {
            push("tenants", Tenant);
            assert!(has("serialized"));
            assert!(stack_contains("tenants", Tenant));

            add("tenant", Tenant);
            assert_eq!(pull::<Name>("tenant"), Some(Name("acme".to_owned())));
            assert_eq!(pop::<Name>("tenants"), Some(Name("acme".to_owned())));
        });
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

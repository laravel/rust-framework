//! Request sessions and flash data.
//!
//! The `web` middleware group starts a session for every request with
//! [`StartSession`]. Take it as a handler argument:
//!
//! ```no_run
//! use laravel::Redirect;
//! use laravel::session::Session;
//!
//! async fn store(session: Session) -> Redirect {
//!     session.put("theme", "dark");
//!     session.flash("status", "Saved!");
//!
//!     Redirect::back()
//! }
//! ```
//!
//! Data is kept by the configured [driver](crate::config::session::Driver):
//! in the encrypted session cookie itself, in files, in a database table, or
//! in memory.

#[cfg(feature = "database")]
mod database;
mod drivers;
mod middleware;
mod store;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::FromRequestParts;
use cookie::{Cookie, CookieBuilder};
use http::request::Parts;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use self::drivers::Drivers;
pub use self::middleware::StartSession;
pub use self::store::{FileStore, Identity, MemoryStore, SessionStore};
use crate::config::Config;
use crate::error::{Error, Result};

/// Data a response asks to flash to the session, such as with
/// [`Redirect::with`](crate::Redirect::with): flashed by `StartSession` on
/// the way out.
#[derive(Debug, Clone)]
pub(crate) struct Flash(pub(crate) Vec<(String, Value)>);

/// Values a test request starts its session with: the test client's
/// `with_session`.
#[derive(Debug, Clone)]
pub(crate) struct SessionSeed(pub(crate) Map<String, Value>);

/// Marks a test request, whose session is kept on the response, as it was
/// saved, for the test client's session assertions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordSession;

/// The session as a test request saved it.
#[derive(Debug, Clone)]
pub(crate) struct SavedSession(pub(crate) Map<String, Value>);

/// The length of session IDs and CSRF tokens.
const ID_LENGTH: usize = 40;

/// The current request's session. Clones share it.
///
/// Changes are kept in memory and saved when the response is sent.
///
/// As a handler or middleware argument, it's the request's session. On a
/// route without one, outside the `web` group, the request fails with a
/// server error.
#[derive(Clone)]
pub struct Session {
    store: Arc<Mutex<Store>>,
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        parts.extensions.get::<Self>().cloned().ok_or_else(missing)
    }
}

/// The error for a request without a session.
pub(crate) fn missing() -> Error {
    crate::abort_with(
        http::StatusCode::INTERNAL_SERVER_ERROR,
        "There's no session: only routes in the `web` group have one, started by StartSession",
    )
}

#[derive(Debug)]
struct Store {
    id: String,
    attributes: Map<String, Value>,
    /// The ID the session was started with, whose stored data is the one
    /// to destroy when it's invalidated, however many new IDs it's had
    /// since: those were never stored.
    started_as: String,
    invalidated: bool,
}

impl Session {
    /// Start a session with stored attributes, making sure it has a CSRF token.
    ///
    /// # Errors
    ///
    /// Fails when a CSRF token is needed and the operating system can't
    /// provide random bytes.
    pub(crate) fn start(id: String, attributes: Map<String, Value>) -> Result<Self> {
        let mut store = Store {
            started_as: id.clone(),
            id,
            attributes,
            invalidated: false,
        };

        if store.get("_token").is_none_or(Value::is_null) {
            store.put("_token", Value::String(random_string(ID_LENGTH)?));
        }

        Ok(Self {
            store: Arc::new(Mutex::new(store)),
        })
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session ID, which lasts across requests until the session is
    /// regenerated or invalidated, whatever the driver.
    #[must_use]
    pub fn id(&self) -> String {
        self.store().id.clone()
    }

    /// A value, by dot-notation key: `get::<String>("user.name")`.
    #[must_use]
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        // Clone the value and release the lock before Deserialize can reenter the session...
        let value = self.store().get(key)?.clone();

        T::deserialize(value).ok()
    }

    /// Input flashed after a previous form submission, such as one that
    /// failed validation, by dotted path, without consuming it. `None`
    /// when the field wasn't submitted.
    ///
    /// ```
    /// # fn form(session: &laravel::session::Session) {
    /// let email = session.old("email");
    /// let city = session.old("address.city");
    /// # }
    /// ```
    #[must_use]
    pub fn old(&self, path: &str) -> Option<Value> {
        let input = self.get::<Map<String, Value>>("_old_input")?;

        crate::http::input::get(&input, path).cloned()
    }

    /// Whether the session has a non-null value for the key.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.store().get(key).is_some_and(|value| !value.is_null())
    }

    /// Whether the session has the key, even with a null value.
    #[must_use]
    pub fn exists(&self, key: &str) -> bool {
        self.store().get(key).is_some()
    }

    /// Store a value, by dot-notation key.
    ///
    /// A value that can't be serialized as JSON, such as a map with
    /// non-string keys, is logged as an error and not stored.
    pub fn put(&self, key: &str, value: impl Serialize) {
        if let Some(value) = to_json(key, value) {
            self.store().put(key, value);
        }
    }

    /// Get a value and remove it.
    pub fn pull<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = self.store().remove(key)?;
        serde_json::from_value(value).ok()
    }

    /// Remove a value.
    pub fn forget(&self, key: &str) {
        self.store().remove(key);
    }

    /// Remove every value.
    pub fn flush(&self) {
        self.store().attributes.clear();
    }

    /// All values.
    #[must_use]
    pub fn all(&self) -> Map<String, Value> {
        self.store().attributes.clone()
    }

    /// Store a value for the next request only, such as a status message.
    /// Values that can't be serialized are handled like [`Session::put`]'s.
    pub fn flash(&self, key: &str, value: impl Serialize) {
        let Some(value) = to_json(key, value) else {
            return;
        };

        let mut store = self.store();
        store.put(key, value);
        store.update_flash("new", |keys| push_unique(keys, key));
        store.update_flash("old", |keys| keys.retain(|old| old != key));
    }

    /// Store a value for the current request only.
    pub fn now(&self, key: &str, value: impl Serialize) {
        let Some(value) = to_json(key, value) else {
            return;
        };

        let mut store = self.store();
        store.put(key, value);
        store.update_flash("old", |keys| push_unique(keys, key));
    }

    /// Keep all of the current flash data for another request.
    pub fn reflash(&self) {
        let mut store = self.store();
        let old = store.flash_keys("old");
        store.update_flash("new", |keys| old.iter().for_each(|key| push_unique(keys, key)));
        store.update_flash("old", Vec::clear);
    }

    /// Keep some of the current flash data for another request.
    pub fn keep(&self, keep: &[&str]) {
        let mut store = self.store();
        store.update_flash("new", |keys| keep.iter().for_each(|key| push_unique(keys, key)));
        store.update_flash("old", |keys| keys.retain(|key| !keep.contains(&key.as_str())));
    }

    /// The CSRF token.
    #[must_use]
    pub fn token(&self) -> String {
        self.get("_token").unwrap_or_default()
    }

    /// Generate a new CSRF token.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn regenerate_token(&self) -> Result<()> {
        let token = random_string(ID_LENGTH)?;
        self.store().put("_token", Value::String(token));
        Ok(())
    }

    /// Give the session a new ID and CSRF token, keeping its data. Do this
    /// when a user logs in, to prevent session fixation.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn regenerate(&self) -> Result<()> {
        let (id, token) = (random_string(ID_LENGTH)?, random_string(ID_LENGTH)?);

        let mut store = self.store();
        store.id = id;
        store.put("_token", Value::String(token));
        Ok(())
    }

    /// Remove all data and give the session a new ID, like when a user logs
    /// out. The old ID's stored data is destroyed.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn invalidate(&self) -> Result<()> {
        let (id, token) = (random_string(ID_LENGTH)?, random_string(ID_LENGTH)?);

        let mut store = self.store();
        store.attributes.clear();
        store.id = id;
        store.invalidated = true;
        store.put("_token", Value::String(token));
        Ok(())
    }

    /// The URL of the previous page.
    #[must_use]
    pub fn previous_url(&self) -> Option<String> {
        self.get("_previous.url")
    }

    pub(crate) fn set_previous_url(&self, url: &str) {
        self.store().put("_previous.url", Value::String(url.to_owned()));
    }

    /// Age the flash data, and take what to store.
    pub(crate) fn save(&self) -> Saved {
        let mut store = self.store();

        for key in store.flash_keys("old") {
            store.remove(&key);
        }
        let new = store.flash_keys("new");
        store.update_flash("old", |old| *old = new);
        store.update_flash("new", Vec::clear);

        Saved {
            id: store.id.clone(),
            attributes: store.attributes.clone(),
            destroy: std::mem::take(&mut store.invalidated).then(|| store.started_as.clone()),
        }
    }
}

/// A session as a request leaves it, to be stored.
pub(crate) struct Saved {
    pub(crate) id: String,
    pub(crate) attributes: Map<String, Value>,
    /// The ID whose stored data to destroy, when the session was invalidated.
    pub(crate) destroy: Option<String>,
}

impl Store {
    fn get(&self, key: &str) -> Option<&Value> {
        lookup(&self.attributes, key)
    }

    fn put(&mut self, key: &str, value: Value) {
        insert(&mut self.attributes, key, value);
    }

    fn remove(&mut self, key: &str) -> Option<Value> {
        remove(&mut self.attributes, key)
    }

    fn flash_keys(&self, which: &str) -> Vec<String> {
        self.get(&format!("_flash.{which}"))
            .and_then(|keys| Vec::deserialize(keys).ok())
            .unwrap_or_default()
    }

    fn update_flash(&mut self, which: &str, update: impl FnOnce(&mut Vec<String>)) {
        let mut keys = self.flash_keys(which);
        update(&mut keys);
        self.put(&format!("_flash.{which}"), Value::from(keys));
    }
}

/// A value as JSON, or `None` (logged) when it can't be serialized.
fn to_json(key: &str, value: impl Serialize) -> Option<Value> {
    serde_json::to_value(value)
        .inspect_err(
            |error| tracing::error!(key, %error, "the session value can't be serialized as JSON, so it wasn't stored"),
        )
        .ok()
}

/// A session ID is as good as the user's password, so it isn't shown.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// A cookie with the session's attributes: path, domain, `Secure` and `SameSite`.
pub(crate) fn session_cookie(app: &Config, name: &str, value: String) -> CookieBuilder<'static> {
    let config = &app.session;
    let mut cookie = Cookie::build((name.to_owned(), value))
        .path(config.path.clone())
        .http_only(config.http_only)
        .secure(crate::cookie::secure(app))
        .same_site(config.same_site.into());

    if !config.expire_on_close {
        cookie = cookie.max_age(config.lifetime.try_into().unwrap_or(cookie::time::Duration::MAX));
    }

    if let Some(domain) = &config.domain {
        cookie = cookie.domain(domain.clone());
    }

    cookie
}

/// A random alphanumeric string, for session IDs and tokens.
///
/// # Errors
///
/// Fails when the operating system can't provide random bytes.
pub(crate) fn random_string(length: usize) -> std::result::Result<String, getrandom::Error> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    let mut bytes = vec![0; length];
    getrandom::fill(&mut bytes)?;

    Ok(bytes
        .iter()
        .map(|byte| ALPHABET[usize::from(*byte) % ALPHABET.len()] as char)
        .collect())
}

fn push_unique(keys: &mut Vec<String>, key: &str) {
    if !keys.iter().any(|existing| existing == key) {
        keys.push(key.to_owned());
    }
}

fn lookup<'a>(attributes: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    let mut segments = key.split('.');
    let mut value = attributes.get(segments.next()?)?;

    for segment in segments {
        value = value.as_object()?.get(segment)?;
    }

    Some(value)
}

fn insert(attributes: &mut Map<String, Value>, key: &str, value: Value) {
    let mut segments: Vec<&str> = key.split('.').collect();
    let last = segments.pop().unwrap_or_default();
    let mut map = attributes;

    for segment in segments {
        let entry = map.entry(segment).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let Value::Object(child) = entry else {
            unreachable!("the entry was just made an object")
        };
        map = child;
    }

    map.insert(last.to_owned(), value);
}

fn remove(attributes: &mut Map<String, Value>, key: &str) -> Option<Value> {
    let mut segments: Vec<&str> = key.split('.').collect();
    let last = segments.pop()?;
    let mut map = attributes;

    for segment in segments {
        map = map.get_mut(segment)?.as_object_mut()?;
    }

    map.remove(last)
}

/// The current session's CSRF token, for a form's `_token` field or the
/// `X-CSRF-TOKEN` header of JavaScript requests.
///
/// # Errors
///
/// Fails with a server error when the request has no session: outside of
/// the `web` group's routes, which start one.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn csrf_token() -> Result<String> {
    let context = crate::context::Context::expect("laravel::session::csrf_token()");
    context.session().map(|session| session.token()).ok_or_else(|| {
        Error::msg(
            http::StatusCode::INTERNAL_SERVER_ERROR,
            "`csrf_token()` needs a session: use it in routes of the `web` group, which start one",
        )
    })
}

/// A hidden form field with the session's CSRF token.
///
/// # Errors
///
/// Fails as [`csrf_token`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn csrf_field() -> Result<crate::view::Html> {
    let token = csrf_token()?;
    Ok(crate::view::Html::raw(format!(
        r#"<input type="hidden" name="_token" value="{}" autocomplete="off">"#,
        crate::html::escape(&token)
    )))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    fn session() -> Session {
        Session::start("a".repeat(ID_LENGTH), Map::new()).unwrap()
    }

    /// The session of the next request, after this one is saved.
    fn next_request(session: &Session) -> Session {
        let saved = session.save();
        Session::start(saved.id, saved.attributes).unwrap()
    }

    #[test]
    fn gets_values_by_dot_notation() {
        let session = session();
        session.put("user.name", "Taylor");

        assert_eq!(session.get::<String>("user.name").as_deref(), Some("Taylor"));
    }

    #[test]
    fn dot_notation_nests_values() {
        let session = session();
        session.put("user.name", "Taylor");

        assert_eq!(session.get::<Value>("user"), Some(json!({ "name": "Taylor" })));
    }

    #[test]
    fn pulling_removes_the_value() {
        let session = session();
        session.put("user.name", "Taylor");
        let _ = session.pull::<String>("user.name");

        assert!(!session.has("user.name"));
    }

    #[test]
    fn unserializable_values_are_not_stored() {
        let session = session();
        session.put("map", HashMap::from([((1, 2), "tuple keys aren't JSON")]));

        assert!(!session.exists("map"));
    }

    #[test]
    fn flash_data_is_there_on_the_next_request() {
        let session = session();
        session.flash("status", "Saved!");

        assert_eq!(
            next_request(&session).get::<String>("status").as_deref(),
            Some("Saved!")
        );
    }

    #[test]
    fn flash_data_is_gone_the_request_after() {
        let session = session();
        session.flash("status", "Saved!");

        assert!(!next_request(&next_request(&session)).has("status"));
    }

    #[test]
    fn reflashing_keeps_flash_data() {
        let session = session();
        session.flash("status", "Saved!");
        let next = next_request(&session);
        next.reflash();

        assert!(next_request(&next).has("status"));
    }

    #[test]
    fn starts_with_a_csrf_token() {
        assert_eq!(session().token().len(), ID_LENGTH);
    }

    #[test]
    fn regenerating_the_token_changes_it() {
        let session = session();
        let token = session.token();
        session.regenerate_token().unwrap();

        assert_ne!(session.token(), token);
    }

    #[test]
    fn regenerating_keeps_the_data() {
        let session = session();
        session.put("user", 1);
        session.regenerate().unwrap();

        assert!(session.has("user"));
    }

    #[test]
    fn regenerating_changes_the_id_and_token() {
        let session = session();
        let (id, token) = (session.id(), session.token());
        session.regenerate().unwrap();

        assert_ne!(session.id(), id);
        assert_ne!(session.token(), token);
        assert_eq!(session.id().len(), ID_LENGTH);
    }

    #[test]
    fn forgetting_and_flushing_remove_values() {
        let session = session();
        session.put("a", 1);
        session.put("b", 2);
        session.forget("a");

        assert!(!session.has("a"));
        assert!(session.has("b"));
        assert_eq!(session.all().get("b"), Some(&Value::from(2)));

        session.flush();
        assert!(session.all().is_empty());
    }

    #[test]
    fn exists_counts_null_values_and_has_doesnt() {
        let session = session();
        session.put("nothing", Value::Null);

        assert!(session.exists("nothing"));
        assert!(!session.has("nothing"));
        assert!(!session.exists("missing"));
    }

    #[test]
    fn now_data_is_there_for_this_request_only() {
        let session = session();
        session.now("status", "Saved");

        assert_eq!(session.get::<String>("status").as_deref(), Some("Saved"));
        assert!(!next_request(&session).has("status"));
    }

    #[test]
    fn kept_flash_data_lasts_another_request() {
        let session = session();
        session.flash("status", "Saved");
        session.flash("other", "Gone");
        let next = next_request(&session);
        next.keep(&["status"]);
        let after = next_request(&next);

        assert!(after.has("status"));
        assert!(!after.has("other"));
    }

    #[test]
    fn flashing_again_keeps_the_value_for_the_next_request() {
        let session = session();
        session.flash("status", "First");
        let next = next_request(&session);
        next.flash("status", "Second");
        let after = next_request(&next);

        assert_eq!(after.get::<String>("status").as_deref(), Some("Second"));
        assert_eq!(after.store().flash_keys("new"), Vec::<String>::new());
        assert_eq!(after.store().flash_keys("old"), ["status"]);
    }

    #[test]
    fn flash_keys_are_listed_once() {
        let session = session();
        session.flash("status", "One");
        session.flash("status", "Two");

        assert_eq!(session.store().flash_keys("new"), ["status"]);
    }

    #[test]
    fn session_cookies_last_the_lifetime_unless_they_expire_on_close() {
        let mut config = Config::default();
        let lasting = session_cookie(&config, "s", String::new()).build();
        config.session.expire_on_close = true;
        let closing = session_cookie(&config, "s", String::new()).build();

        assert_eq!(lasting.max_age(), Some(cookie::time::Duration::minutes(120)));
        assert_eq!(closing.max_age(), None);
    }

    #[test]
    fn random_strings_use_letters_and_digits() {
        let string = random_string(400).unwrap();

        assert_eq!(string.len(), 400);
        assert!(string.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert!(string.contains(|c: char| c.is_ascii_digit()));
        assert!(string.contains(|c: char| c.is_ascii_uppercase()));
        assert!(string.contains(|c: char| c.is_ascii_lowercase()));
    }

    #[test]
    fn invalidating_changes_the_id() {
        let session = session();
        let old = session.id();
        session.invalidate().unwrap();

        assert_ne!(session.id(), old);
    }

    #[test]
    fn invalidating_destroys_the_old_session() {
        let session = session();
        let old = session.id();
        session.invalidate().unwrap();

        assert_eq!(session.save().destroy, Some(old));
    }

    #[test]
    fn invalidating_after_new_ids_destroys_the_stored_session() {
        let session = session();
        let stored = session.id();
        session.regenerate().unwrap();
        session.invalidate().unwrap();
        session.invalidate().unwrap();

        assert_eq!(session.save().destroy, Some(stored));
    }

    #[test]
    fn values_can_use_the_session_as_theyre_read() {
        thread_local! {
            static SESSION: std::cell::RefCell<Option<Session>> = const { std::cell::RefCell::new(None) };
        }

        /// Reads the CSRF token as it's deserialized.
        struct WithToken(String);

        impl<'de> Deserialize<'de> for WithToken {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                let _ = Value::deserialize(deserializer)?;
                Ok(Self(SESSION.with_borrow(|session| session.as_ref().unwrap().token())))
            }
        }

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let session = session();
            session.put("value", 1);
            SESSION.set(Some(session.clone()));

            let _ = done.send(session.get::<WithToken>("value").map(|value| value.0) == Some(session.token()));
        });

        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn values_can_use_the_session_as_theyre_stored() {
        thread_local! {
            static SESSION: std::cell::RefCell<Option<Session>> = const { std::cell::RefCell::new(None) };
        }

        /// Reads the CSRF token as it's serialized.
        struct WithToken;

        impl Serialize for WithToken {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&SESSION.with_borrow(|session| session.as_ref().unwrap().token()))
            }
        }

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let session = session();
            SESSION.set(Some(session.clone()));
            session.put("stored", WithToken);
            session.flash("flashed", WithToken);
            session.now("now", WithToken);

            let token = Some(session.token());
            let _ = done.send(["stored", "flashed", "now"].map(|key| session.get::<String>(key) == token));
        });

        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)), Ok([true; 3]));
    }

    #[test]
    fn session_cookies_are_secure_as_configured_or_as_the_app_url_is() {
        let secure = |url: &str, secure: Option<bool>| {
            let mut config = Config::default();
            config.app.url = url.to_owned();
            config.session.secure = secure;

            session_cookie(&config, "s", String::new()).build().secure()
        };

        assert_eq!(secure("https://example.com", None), Some(true));
        assert_eq!(secure("http://localhost", None), Some(false));
        assert_eq!(secure("https://example.com", Some(false)), Some(false));
        assert_eq!(secure("http://localhost", Some(true)), Some(true));
    }

    #[test]
    fn old_input_is_read_by_dotted_path_without_being_consumed() {
        let session = session();
        session.flash(
            "_old_input",
            serde_json::json!({ "address": { "city": "Little Rock" } }),
        );

        assert_eq!(session.old("address.city"), Some(Value::from("Little Rock")));
        assert_eq!(session.old("address.city"), Some(Value::from("Little Rock")));
        assert_eq!(session.old("email"), None);
    }

    #[test]
    fn debug_output_leaves_the_id_out() {
        let session = session();

        assert!(!format!("{session:?}").contains(&session.id()));
    }

    #[test]
    fn regenerating_destroys_nothing() {
        let session = session();
        session.regenerate().unwrap();

        assert_eq!(session.save().destroy, None);
    }

    #[test]
    fn invalidating_removes_the_data() {
        let session = session();
        session.put("user", 1);
        session.invalidate().unwrap();

        assert!(!session.has("user"));
    }
}

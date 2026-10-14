//! Starting and saving request sessions.

use std::time::UNIX_EPOCH;

use http::{Method, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::store::{ErasedStore, Identity, SessionStore};
use super::{
    Flash, ID_LENGTH, RecordSession, Saved, SavedSession, Session, SessionSeed, random_string, session_cookie,
};
use crate::config::session::Session as SessionConfig;
use crate::context::Context;
use crate::cookie::CookiesDecrypted;
use crate::crypt::Encrypter;
use crate::error::Result;
use crate::http::middleware::{Middleware, Next};
use crate::http::{Request, Response};

/// The size of session data above which the cookie driver warns that its
/// cookie is close to browsers' 4 KB limit: encrypting the data makes the
/// cookie almost twice as long.
const COOKIE_SIZE_WARNING: usize = 1800;

/// Starts the session before the request is handled, and saves it after,
/// with the configured driver.
///
/// To keep sessions in a store of your own, such as a package's Redis
/// store, replace it in the application's middleware:
///
/// ```
/// # use laravel::session::{MemoryStore as RedisStore, StartSession};
/// # use laravel::http::MiddlewareConfig;
/// # fn configure(middleware: &mut MiddlewareConfig) {
/// middleware.replace(StartSession::with_store(RedisStore::default()));
/// # }
/// ```
#[derive(Default)]
pub struct StartSession {
    /// A directly supplied store, overriding the container's selected backend.
    store: Option<Backend>,
}

/// Where the selected driver keeps sessions.
pub(super) enum Backend {
    /// In the session cookie itself.
    Cookie,
    /// In a store, by the session ID the session cookie holds.
    Store(Box<dyn ErasedStore>),
}

/// The cookie driver's cookie: the session's ID and data, and when it expires.
#[derive(Serialize, Deserialize)]
struct CookiePayload {
    /// Empty in a cookie without one, which starts a new ID.
    #[serde(default)]
    id: String,
    data: Map<String, Value>,
    expires: u64,
}

impl StartSession {
    /// Keep sessions in this store, whatever the configured driver.
    pub fn with_store(store: impl SessionStore) -> Self {
        Self {
            store: Some(Backend::Store(Box::new(store))),
        }
    }
}

impl std::fmt::Debug for StartSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartSession").finish_non_exhaustive()
    }
}

impl Middleware for StartSession {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let shared = request.shared_config();
        let config = &shared.session;
        let resolved;
        let backend = if let Some(backend) = &self.store {
            backend
        } else {
            resolved = crate::resolve::<Backend>().await?;
            &resolved
        };
        let encrypter = config.encrypt.then(|| request.encrypter().cloned()).transpose()?;

        if matches!(backend, Backend::Cookie) {
            ensure_cookie_is_encrypted(&request, &config.cookie)?;
        }

        let incoming = request.cookie(&config.cookie);
        let session = backend.start(incoming, config, encrypter.as_ref()).await?;
        if let Some(SessionSeed(values)) = request.extension::<SessionSeed>().cloned() {
            for (key, value) in values {
                session.put(&key, value);
            }
        }
        let record = request.extension::<RecordSession>().is_some();

        request.extensions_mut().insert(session.clone());
        if let Some(context) = Context::current() {
            context.set_session(session.clone());
        }

        // Save the URL after handling, so redirects still see the previous page...
        let remember = *request.method() == Method::GET
            && request.current_route().is_some()
            && !request.ajax()
            && !request.prefetch();
        let current_url = remember.then(|| request.full_url());
        let identity = Identity::from_request(&request);

        let mut response = next.run(request).await;

        if let Some(url) = current_url {
            session.set_previous_url(&url);
        }

        if let Some(Flash(data)) = response.extensions_mut().remove::<Flash>() {
            for (key, value) in data {
                session.flash(&key, value);
            }
        }

        // Version reloads haven't rendered a page; preserve validation data until the following full-page visit...
        if response.status() == http::StatusCode::CONFLICT && response.headers().contains_key("x-inertia-location") {
            session.keep(&["errors", "_old_input"]);
        }

        let saved = session.save();
        if record {
            response.extensions_mut().insert(SavedSession(saved.attributes.clone()));
        }

        let value = backend.save(saved, config, encrypter.as_ref(), &identity).await?;
        let cookie = session_cookie(&shared, &config.cookie, value).build();
        if let Some(value) = crate::cookie::to_header(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        } else {
            tracing::error!(cookie = cookie.name(), "the session cookie isn't a valid header")
        }

        Ok(response)
    }
}

impl Backend {
    /// The session the request's session cookie carries, with its data.
    async fn start(
        &self,
        incoming: Option<String>,
        config: &SessionConfig,
        encrypter: Option<&Encrypter>,
    ) -> Result<Session> {
        match self {
            Self::Store(store) => {
                let id = id_or_new(incoming)?;
                let attributes = match store.read(&id, config.lifetime).await? {
                    Some(payload) => decode(&payload, encrypter),
                    None => Map::new(),
                };

                if config.lottery.draw()
                    && let Err(error) = store.collect_garbage(config.lifetime).await
                {
                    tracing::warn!(%error, "cleaning up expired sessions failed");
                }

                Session::start(id, attributes)
            }
            Self::Cookie => {
                let (id, attributes) = match incoming.and_then(|cookie| unexpired(&cookie, now())) {
                    Some(payload) => (Some(payload.id), payload.data),
                    None => (None, Map::new()),
                };

                Session::start(id_or_new(id)?, attributes)
            }
        }
    }

    /// Keep a saved session, and return the session cookie's value.
    async fn save(
        &self,
        saved: Saved,
        config: &SessionConfig,
        encrypter: Option<&Encrypter>,
        identity: &Identity,
    ) -> Result<String> {
        match self {
            Self::Store(store) => {
                if let Some(old) = saved.destroy {
                    store.destroy(&old).await?;
                }

                let payload = encode(&saved.attributes, encrypter)?;
                store.write(&saved.id, payload, config.lifetime, identity).await?;

                Ok(saved.id)
            }
            Self::Cookie => {
                let payload = CookiePayload {
                    id: saved.id,
                    data: saved.attributes,
                    expires: now().saturating_add(config.lifetime.as_secs()),
                };
                let value = serde_json::to_string(&payload)?;

                if value.len() > COOKIE_SIZE_WARNING {
                    tracing::warn!(
                        bytes = value.len(),
                        "the session cookie is close to browsers' 4 KB limit; consider another session driver"
                    );
                }

                Ok(value)
            }
        }
    }
}

/// The cookie driver keeps the data in the session cookie, so `EncryptCookies` must encrypt it.
fn ensure_cookie_is_encrypted(request: &Request, cookie: &str) -> Result<()> {
    match request.extension::<CookiesDecrypted>() {
        None => crate::abort!(500, "The cookie session driver requires the EncryptCookies middleware"),
        Some(cookies) if !cookies.decrypted(cookie) => crate::abort!(
            500,
            "The cookie session driver requires the `{cookie}` cookie to be encrypted: remove it from `EncryptCookies::except`"
        ),
        Some(_) => Ok(()),
    }
}

/// The stored attributes. Data that can't be decrypted or parsed, such as
/// data written before encryption was enabled or with another key, starts
/// an empty session.
fn decode(payload: &str, encrypter: Option<&Encrypter>) -> Map<String, Value> {
    let payload = match encrypter {
        Some(encrypter) => match encrypter.decrypt_string(payload) {
            Ok(payload) => payload,
            Err(_) => return Map::new(),
        },
        None => payload.to_owned(),
    };

    serde_json::from_str(&payload).unwrap_or_default()
}

fn encode(attributes: &Map<String, Value>, encrypter: Option<&Encrypter>) -> Result<String> {
    let json = serde_json::to_string(attributes)?;

    match encrypter {
        Some(encrypter) => Ok(encrypter.encrypt_string(&json)?),
        None => Ok(json),
    }
}

/// A cookie session, unless it has expired by the given time.
fn unexpired(cookie: &str, now: u64) -> Option<CookiePayload> {
    serde_json::from_str::<CookiePayload>(cookie)
        .ok()
        .filter(|payload| payload.expires > now)
}

/// The session ID, or a new one when there's none or it isn't one this middleware makes.
fn id_or_new(id: Option<String>) -> Result<String> {
    match id.filter(|id| is_valid_id(id)) {
        Some(id) => Ok(id),
        None => Ok(random_string(ID_LENGTH)?),
    }
}

fn is_valid_id(id: &str) -> bool {
    id.len() == ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn now() -> u64 {
    crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::crypt::Cipher;

    #[rstest]
    fn cookie_sessions_too_small_to_warn_fit_in_a_cookie(
        #[values(Cipher::Aes128Cbc, Cipher::Aes256Cbc, Cipher::Aes128Gcm, Cipher::Aes256Gcm)] cipher: Cipher,
    ) {
        let encrypter = Encrypter::new(&[7; 32][..cipher.key_size()], cipher).unwrap();
        let name = "laravel_session";

        // Encrypt the largest session that doesn't warn as EncryptCookies does...
        let plaintext = format!(
            "{}{}",
            crate::cookie::prefix(name, encrypter.key()),
            "x".repeat(COOKIE_SIZE_WARNING)
        );
        let cookie = cookie::Cookie::new(name, encrypter.encrypt_string(&plaintext).unwrap());
        let header = crate::cookie::to_header(&cookie).unwrap();

        assert!(header.len() < 4096, "a {}-byte cookie", header.len());
    }

    #[test]
    fn cookie_sessions_last_until_they_expire() {
        let cookie = r#"{"data":{"name":"Taylor"},"expires":1000}"#;

        assert_eq!(unexpired(cookie, 999).unwrap().data["name"], "Taylor");
        assert!(unexpired(cookie, 1000).is_none());
        assert!(unexpired(cookie, 1001).is_none());
        assert!(unexpired("not json", 0).is_none());
    }

    #[test]
    fn only_ids_this_store_could_have_made_are_valid() {
        assert!(is_valid_id(&"aZ9".repeat(13).chars().chain(['x']).collect::<String>()));

        // An ID names the session's file, so nothing else may reach the store...
        for id in [
            "../../../../../../../../../../../etc/passwd",
            &format!("{}/", "a".repeat(ID_LENGTH - 1)),
            &format!("{}.", "a".repeat(ID_LENGTH - 1)),
            &"a".repeat(ID_LENGTH - 1),
            &"a".repeat(ID_LENGTH + 1),
            "",
        ] {
            assert!(!is_valid_id(id), "{id}");
        }
    }
}

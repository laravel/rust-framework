//! Starting and saving request sessions.

use std::time::UNIX_EPOCH;

use http::{Method, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::Backend;
use super::store::SessionStore;
use super::{Flash, ID_LENGTH, RecordSession, SavedSession, Session, SessionSeed, random_string, session_cookie};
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
            store: Some(Backend {
                store: Some(Box::new(store)),
            }),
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
        let secure = shared.app.url.starts_with("https://");
        let lifetime = config.lifetime;
        let resolved;
        let backend = match &self.store {
            Some(backend) => backend,
            None => {
                resolved = crate::resolve::<Backend>();
                &resolved
            }
        };
        let store = backend.store.as_deref();
        let incoming = request.cookie(&config.cookie);

        let session = match store {
            Some(store) => {
                let id = id_or_new(incoming)?;
                let attributes = match store.read(&id, lifetime).await? {
                    Some(payload) => decode(&payload, config.encrypt.then(|| request.encrypter()).transpose()?),
                    None => Map::new(),
                };

                if config.lottery.draw()
                    && let Err(error) = store.collect_garbage(lifetime).await
                {
                    tracing::warn!(%error, "cleaning up expired sessions failed");
                }

                Session::start(id, attributes)?
            }
            None => {
                // The cookie driver keeps the data in the cookie, so it must be encrypted...
                if request.extension::<CookiesDecrypted>().is_none() {
                    crate::abort!(500, "The cookie session driver requires the EncryptCookies middleware");
                }

                let (id, attributes) = match incoming.and_then(|cookie| unexpired(&cookie, now())) {
                    Some(payload) => (Some(payload.id), payload.data),
                    None => (None, Map::new()),
                };

                Session::start(id_or_new(id)?, attributes)?
            }
        };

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

        let encrypter = config.encrypt.then(|| request.encrypter().cloned()).transpose()?;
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

        let (id, attributes, destroy) = session.save();
        if record {
            response.extensions_mut().insert(SavedSession(attributes.clone()));
        }

        let value = match store {
            Some(store) => {
                if let Some(old) = destroy {
                    store.destroy(&old).await?;
                }

                store
                    .write(&id, encode(&attributes, encrypter.as_ref())?, lifetime)
                    .await?;

                id
            }
            None => {
                let payload = CookiePayload {
                    id,
                    data: attributes,
                    expires: now().saturating_add(lifetime.as_secs()),
                };
                let value = serde_json::to_string(&payload)?;

                if value.len() > COOKIE_SIZE_WARNING {
                    tracing::warn!(
                        bytes = value.len(),
                        "the session cookie is close to browsers' 4 KB limit; consider another session driver"
                    );
                }

                value
            }
        };

        let cookie = session_cookie(config, secure, &config.cookie, value).build();
        match crate::cookie::to_header(&cookie) {
            Some(value) => {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            None => tracing::error!(cookie = cookie.name(), "the session cookie isn't a valid header"),
        }

        Ok(response)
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
    fn now_is_the_unix_time() {
        let unix = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        assert!(now().abs_diff(unix) <= 1);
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

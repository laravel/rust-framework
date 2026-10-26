use std::time::UNIX_EPOCH;

use http::{Method, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::store::{ErasedStore, Identity, Write};
use super::{Flash, ID_LENGTH, RecordSession, Saved, SavedSession, Session, SessionSeed, session_cookie};
use crate::config::session::Session as SessionConfig;
use crate::context::Context;
use crate::cookie::CookiesDecrypted;
use crate::crypt::Encrypter;
use crate::error::Result;
use crate::http::middleware::{Middleware, Next};
use crate::http::{Request, Response};
use crate::str::try_random;

/// The size of session data above which the cookie driver warns that its
/// cookie is close to browsers' 4 KB limit. Encrypting the data makes the
/// cookie almost twice as long.
const COOKIE_SIZE_WARNING: usize = 1800;

/// Starts the session before the request is handled, and saves it after,
/// with the configured driver.
///
/// To keep sessions in a store of your own, such as a package's Memcached
/// store, register it as a driver with [`Drivers::extend`](super::Drivers::extend)
/// and select it with `SESSION_DRIVER`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StartSession;

pub(super) enum Backend {
    Cookie,
    Store(Box<dyn ErasedStore>),
}

#[derive(Serialize, Deserialize)]
struct CookiePayload {
    #[serde(default)]
    id: String,
    data: Map<String, Value>,
    expires: u64,
}

impl Middleware for StartSession {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let shared = request.shared_config();
        let config = &shared.session;
        let backend = crate::resolve::<Backend>().await?;
        let encrypter = config.encrypt.then(|| request.shared_encrypter()).transpose()?;

        if matches!(*backend, Backend::Cookie) {
            ensure_cookie_is_encrypted(&request, &config.cookie)?;
        }

        let incoming = request.cookie(&config.cookie);
        let (session, stored) = backend.start(incoming, config, encrypter.as_deref()).await?;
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

        let remember = *request.method() == Method::GET
            && request.current_route().is_some()
            && !request.ajax()
            && !request.prefetch();
        let current_url = remember.then(|| request.full_url());
        let mut identity = Identity::from_request(&request);
        let user_key = crate::resolve::<crate::auth::Registry>().await?.default_user_key();

        let mut response = next.run(request).await;

        if let Some(url) = current_url {
            session.set_previous_url(&url);
        }

        if let Some(Flash(data)) = response.extensions_mut().remove::<Flash>() {
            for (key, value) in data {
                session.flash(&key, value);
            }
        }

        // Version reloads haven't rendered a page, so keep flash data for the following full-page visit...
        if response.status() == http::StatusCode::CONFLICT && response.headers().contains_key("x-inertia-location") {
            session.reflash();
        }

        let saved = session.save();
        let destroy_others = saved.destroy_others.is_some() && saved.destroy_others == user_key;
        identity.user_id = user_key
            .and_then(|key| super::lookup(&saved.attributes, &key).cloned())
            .filter(|id| !id.is_null());
        if record {
            response.extensions_mut().insert(SavedSession(saved.attributes.clone()));
        }

        let value = backend
            .save(saved, stored, config, encrypter.as_deref(), &identity, destroy_others)
            .await?;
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
    async fn start(
        &self,
        incoming: Option<String>,
        config: &SessionConfig,
        encrypter: Option<&Encrypter>,
    ) -> Result<(Session, bool)> {
        match self {
            Self::Store(store) => {
                let id = id_or_new(incoming)?;
                let payload = store.read(&id, config.lifetime).await?;
                let stored = payload.is_some();
                let attributes = payload.map_or_else(Map::new, |payload| decode(&payload, encrypter));

                if config.lottery.draw()
                    && let Err(error) = store.collect_garbage(config.lifetime).await
                {
                    tracing::warn!(%error, "cleaning up expired sessions failed");
                }

                Ok((Session::start(id, attributes)?, stored))
            }
            Self::Cookie => {
                let (id, attributes) = match incoming.and_then(|cookie| unexpired(&cookie, now())) {
                    Some(payload) => (Some(payload.id), payload.data),
                    None => (None, Map::new()),
                };

                Ok((Session::start(id_or_new(id)?, attributes)?, false))
            }
        }
    }

    async fn save(
        &self,
        saved: Saved,
        stored: bool,
        config: &SessionConfig,
        encrypter: Option<&Encrypter>,
        identity: &Identity,
        destroy_others: bool,
    ) -> Result<String> {
        match self {
            Self::Store(store) => {
                // A regenerated ID has never been stored...
                let write = match saved.destroy {
                    Some(old) => {
                        store.destroy(&old).await?;
                        Write::New
                    }
                    None if stored => Write::Existing,
                    None => Write::New,
                };

                let payload = encode(&saved.attributes, encrypter)?;
                store
                    .write(&saved.id, payload, config.lifetime, identity, write)
                    .await?;

                // The password fingerprint already logs the other sessions out, so a failure here leaves them
                // stored but unusable...
                if destroy_others
                    && let Some(user_id) = identity.user_id()
                    && let Err(error) = store.destroy_others(user_id, &saved.id).await
                {
                    tracing::warn!(%error, "destroying the user's other sessions failed");
                }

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

fn ensure_cookie_is_encrypted(request: &Request, cookie: &str) -> Result<()> {
    match request.extension::<CookiesDecrypted>() {
        None => crate::abort!(
            500,
            "the `cookie` session driver requires the EncryptCookies middleware"
        ),
        Some(cookies) if !cookies.decrypted(cookie) => crate::abort!(
            500,
            "the `cookie` session driver requires the `{cookie}` cookie to be encrypted: remove it from `EncryptCookies::except`"
        ),
        Some(_) => Ok(()),
    }
}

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

fn unexpired(cookie: &str, now: u64) -> Option<CookiePayload> {
    serde_json::from_str::<CookiePayload>(cookie)
        .ok()
        .filter(|payload| payload.expires > now)
}

fn id_or_new(id: Option<String>) -> Result<String> {
    match id.filter(|id| is_valid_id(id)) {
        Some(id) => Ok(id),
        None => Ok(try_random(ID_LENGTH)?),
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

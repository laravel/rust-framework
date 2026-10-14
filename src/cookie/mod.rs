//! Cookie attributes and encryption. Read cookies with
//! [`Request::cookie`](crate::Request::cookie) and send them with
//! [`Response::with_cookie`](crate::Response::with_cookie).
//!
//! ```no_run
//! use laravel::{Request, Response};
//! use laravel::cookie::Cookie;
//! use laravel::time::ToSpan;
//!
//! async fn toggle_theme(request: Request) -> Response {
//!     let theme = match request.cookie("theme").as_deref() {
//!         Some("dark") => "light",
//!         _ => "dark",
//!     };
//!
//!     Response::new(theme)
//!         .with_cookie(("theme", theme))
//!         .with_cookie(Cookie::new("remember", "1").max_age(30.days()))
//!         .without_cookie("tour")
//! }
//! ```

mod builder;

use std::borrow::Cow;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use http::{HeaderMap, HeaderValue, header};
use sha1::Sha1;

pub use self::builder::Cookie;
pub use crate::config::session::SameSite;
use crate::crypt::Encrypter;
use crate::error::{Error, Result};
use crate::http::middleware::{Middleware, Next};
use crate::http::{Request, Response};

/// Encrypts cookies present on the outgoing response, and decrypts the
/// ones the browser sends back, except the given cookies. Cookies added
/// after this middleware returns are not encrypted.
///
/// Cookie values are bound to their name, so an encrypted value can't be
/// moved to another cookie. Values that fail to decrypt are dropped, as if
/// the browser hadn't sent them.
#[derive(Debug, Clone, Default)]
pub struct EncryptCookies {
    except: Arc<[String]>,
}

/// Marks a request whose cookies were decrypted, with the cookies left as sent.
#[derive(Debug, Clone)]
pub(crate) struct CookiesDecrypted {
    except: Arc<[String]>,
}

impl CookiesDecrypted {
    /// Whether a cookie was decrypted, rather than excepted from encryption.
    pub(crate) fn decrypted(&self, name: &str) -> bool {
        !excepts(&self.except, name)
    }
}

/// The cookies a test request sends as plain text, which `EncryptCookies`
/// passes on as they are.
#[derive(Debug, Clone)]
pub(crate) struct PlaintextCookies(pub(crate) Vec<(String, String)>);

impl PlaintextCookies {
    fn contains(&self, name: &str, value: &str) -> bool {
        self.0
            .iter()
            .any(|(sent, sent_value)| sent == name && sent_value == value)
    }
}

/// Whether a cookie is among those excepted from encryption.
fn excepts(except: &[String], name: &str) -> bool {
    except.iter().any(|except| except == name)
}

impl EncryptCookies {
    /// Encrypt every cookie except these.
    pub fn except<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            except: names.into_iter().map(Into::into).collect(),
        }
    }

    fn is_excepted(&self, name: &str) -> bool {
        excepts(&self.except, name)
    }

    /// Decrypt the request's cookies.
    fn decrypt(&self, request: &mut Request, encrypter: &Encrypter) {
        let plaintext = request.extension::<PlaintextCookies>();
        let cookies: Vec<(String, String)> = parse(request.headers())
            .filter_map(|cookie| {
                let (name, value) = cookie.name_value();
                let value = if plaintext.is_some_and(|plaintext| plaintext.contains(name, value)) {
                    value.to_owned()
                } else {
                    self.decrypt_value(name, value, encrypter)?
                };

                Some((name.to_owned(), value))
            })
            .collect();

        // Encode again so a decrypted `;` can't split a value in two...
        let header = cookies
            .iter()
            .map(|(name, value)| {
                ::cookie::Cookie::new(name.as_str(), value.as_str())
                    .encoded()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("; ");

        let headers = request.headers_mut();
        headers.remove(header::COOKIE);

        if !cookies.is_empty()
            && let Ok(value) = HeaderValue::try_from(header)
        {
            headers.insert(header::COOKIE, value);
        }
    }

    fn decrypt_value(&self, name: &str, value: &str, encrypter: &Encrypter) -> Option<String> {
        if self.is_excepted(name) {
            return Some(value.to_owned());
        }

        let decrypted = encrypter.decrypt_string(value).ok()?;

        validate_prefix(name, &decrypted, encrypter).map(str::to_owned)
    }

    fn encrypt(&self, headers: &mut HeaderMap, encrypter: &Encrypter) -> Result<()> {
        let header::Entry::Occupied(entry) = headers.entry(header::SET_COOKIE) else {
            return Ok(());
        };

        let (_, cookies) = entry.remove_entry_mult();
        let cookies: Vec<HeaderValue> = cookies.collect();

        for value in cookies {
            // Drop unparseable cookies because sending them unchanged could leak a value requiring encryption...
            let Some(mut cookie) = parse_set_cookie(&value) else {
                tracing::error!(header = ?value, "a cookie that can't be parsed wasn't sent");
                continue;
            };

            if self.is_excepted(cookie.name()) {
                headers.append(header::SET_COOKIE, value);
                continue;
            }

            let plaintext = format!("{}{}", prefix(cookie.name(), encrypter.key()), cookie.value());
            cookie.set_value(encrypter.encrypt_string(&plaintext)?);

            let encrypted = to_header(&cookie).ok_or_else(|| {
                Error::msg(
                    http::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("The encrypted `{}` cookie isn't a valid header", cookie.name()),
                )
            })?;

            headers.append(header::SET_COOKIE, encrypted);
        }

        Ok(())
    }
}

impl Middleware for EncryptCookies {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let encrypter = request.encrypter()?.clone();

        self.decrypt(&mut request, &encrypter);
        request.extensions_mut().insert(CookiesDecrypted {
            except: Arc::clone(&self.except),
        });

        let mut response = next.run(request).await;
        self.encrypt(response.headers_mut(), &encrypter)?;

        Ok(response)
    }
}

/// Attach a cookie to this response, replacing one with the same name,
/// path and domain while preserving other `Set-Cookie` headers.
pub(crate) fn attach(target: &mut impl crate::http::response_headers::HeaderTarget, cookie: Cookie, removal: bool) {
    let mut cookie = ::cookie::Cookie::from(cookie);
    let context = crate::context::Context::current();
    let config = context.as_ref().map_or_else(
        || Cow::Owned(crate::config::Config::default()),
        |context| Cow::Borrowed(context.config().as_ref()),
    );

    apply_defaults(&mut cookie, &config);

    if removal {
        cookie.make_removal();
    }

    let Some(value) = to_header(&cookie) else {
        target.fail(format!("The `{}` cookie isn't a valid header", cookie.name()));
        return;
    };

    let target_headers = target.header_map();
    let retained: Vec<_> = target_headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|value| {
            parse_set_cookie(value).is_none_or(|existing| {
                existing.name() != cookie.name()
                    || existing.path() != cookie.path()
                    || existing.domain() != cookie.domain()
            })
        })
        .cloned()
        .collect();

    target_headers.remove(header::SET_COOKIE);

    for value in retained {
        target_headers.append(header::SET_COOKIE, value);
    }

    target_headers.append(header::SET_COOKIE, value);
}

/// Whether the application's cookies are only sent over HTTPS: as the
/// session section says, or else when `APP_URL` is `https://`.
pub(crate) fn secure(config: &crate::config::Config) -> bool {
    config
        .session
        .secure
        .unwrap_or_else(|| config.app.url.starts_with("https://"))
}

fn apply_defaults(cookie: &mut ::cookie::Cookie<'_>, config: &crate::config::Config) {
    let session = &config.session;

    if cookie.path().is_none() {
        cookie.set_path(session.path.clone());
    }

    if cookie.domain().is_none()
        && let Some(domain) = &session.domain
    {
        cookie.set_domain(domain.clone());
    }

    if cookie.secure().is_none() {
        cookie.set_secure(secure(config));
    }

    if cookie.http_only().is_none() {
        cookie.set_http_only(true);
    }

    if cookie.same_site().is_none() {
        cookie.set_same_site(::cookie::SameSite::from(session.same_site));
    }
}

/// The `Set-Cookie` header for a cookie. Values are percent-encoded, so a
/// `;` or non-ASCII text survives the trip through the headers.
pub(crate) fn to_header(cookie: &::cookie::Cookie<'_>) -> Option<HeaderValue> {
    HeaderValue::try_from(cookie.encoded().to_string()).ok()
}

/// The cookie a `Set-Cookie` header sets, with its value decoded.
pub(crate) fn parse_set_cookie(value: &HeaderValue) -> Option<::cookie::Cookie<'static>> {
    let value = std::str::from_utf8(value.as_bytes()).ok()?;

    ::cookie::Cookie::parse_encoded(value)
        .ok()
        .map(::cookie::Cookie::into_owned)
}

/// The cookies in a request's `Cookie` headers, with their values decoded.
pub(crate) fn parse(headers: &HeaderMap) -> impl Iterator<Item = ::cookie::Cookie<'static>> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| std::str::from_utf8(value.as_bytes()).ok())
        .flat_map(::cookie::Cookie::split_parse_encoded)
        .filter_map(Result::ok)
        .map(::cookie::Cookie::into_owned)
}

/// The prefix binding a cookie's value to its name.
pub(crate) fn prefix(name: &str, key: &[u8]) -> String {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(name.as_bytes());
    mac.update(b"v2");

    format!("{}|", hex::encode(mac.finalize().into_bytes()))
}

/// The decrypted value without its prefix, if the prefix is the name's,
/// under any of the application's keys.
pub(crate) fn validate_prefix<'a>(name: &str, value: &'a str, encrypter: &Encrypter) -> Option<&'a str> {
    encrypter
        .keys()
        .find_map(|key| value.strip_prefix(prefix(name, key).as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypt::Cipher;

    fn encrypter() -> Encrypter {
        Encrypter::new(&[1; 32], Cipher::Aes256Cbc).unwrap()
    }

    #[test]
    fn values_survive_a_trip_through_the_headers() {
        let value = r#"{"url":"/a?x;y","name":"café"}"#;
        let header = to_header(&::cookie::Cookie::new("session", value)).expect("an encoded cookie is a valid header");

        assert_eq!(parse_set_cookie(&header).expect("a cookie").value(), value);
    }

    #[test]
    fn cookies_that_cant_be_parsed_arent_sent() {
        let mut headers = HeaderMap::new();
        headers.append(header::SET_COOKIE, HeaderValue::from_static("no-equals-sign"));
        headers.append(header::SET_COOKIE, HeaderValue::from_bytes(b"name=caf\xc3").unwrap());

        EncryptCookies::default().encrypt(&mut headers, &encrypter()).unwrap();

        assert!(headers.get(header::SET_COOKIE).is_none());
    }

    #[test]
    fn non_ascii_values_are_encrypted() {
        let encrypter = encrypter();
        let mut headers = HeaderMap::new();
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_bytes("name=café".as_bytes()).unwrap(),
        );

        EncryptCookies::default().encrypt(&mut headers, &encrypter).unwrap();

        let header = headers.get(header::SET_COOKIE).expect("the cookie is sent");
        let cookie = parse_set_cookie(header).expect("a cookie");
        let decrypted = encrypter.decrypt_string(cookie.value()).unwrap();
        assert_eq!(validate_prefix("name", &decrypted, &encrypter), Some("café"));
    }

    #[test]
    fn prefixes_are_laravels_length() {
        assert_eq!(prefix("theme", encrypter().key()).len(), 41);
    }

    #[test]
    fn values_with_their_cookies_prefix_are_valid() {
        let encrypter = encrypter();
        let value = format!("{}hello", prefix("theme", encrypter.key()));

        assert_eq!(validate_prefix("theme", &value, &encrypter), Some("hello"));
    }

    #[test]
    fn values_moved_to_another_cookie_are_invalid() {
        let encrypter = encrypter();
        let value = format!("{}hello", prefix("theme", encrypter.key()));

        assert_eq!(validate_prefix("other", &value, &encrypter), None);
    }
}

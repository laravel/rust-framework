//! Cookies, for small values the browser keeps between requests, such as a theme or a
//! dismissed banner.
//!
//! Read cookies with [`Request::cookie`](crate::http::Request::cookie), and send them with
//! [`Response::with_cookie`](crate::http::Response::with_cookie), as a `("name", "value")` pair
//! or a [`Cookie`] with attributes. On routes in the `web` group, [`EncryptCookies`] encrypts
//! every cookie you send and decrypts the ones the browser sends back. See the
//! [cookies guide](https://github.com/laravel/rust-framework/blob/1.x/docs/cookies.md).
//!
//! ```no_run
//! use laravel::http::{Request, Response};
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
pub(crate) use laravel_core::cookie::same_site;

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};

use hmac::{Hmac, KeyInit, Mac};
use http::{HeaderMap, HeaderValue, header};
use sha1::Sha1;

pub use self::builder::{Cookie, Removal};
pub use self::same_site::SameSite;
use crate::crypt::Encrypter;
use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Encrypts the cookies on outgoing responses, and decrypts the ones the browser sends back,
/// except the cookies you name. It's the first middleware in the `web` group.
///
/// Each encrypted value is bound to its cookie's name, so it can't move to another cookie. The
/// middleware drops values that fail to decrypt, as if the browser hadn't sent them. It doesn't
/// encrypt cookies that middleware outside it adds to the response.
///
/// ```
/// use laravel::cookie::EncryptCookies;
/// use laravel::http::MiddlewareConfig;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(EncryptCookies::except(["analytics_consent"]));
/// }
/// ```
///
/// When the application has no valid encryption key, every request through it fails with that
/// error.
#[derive(Debug, Clone, Default)]
pub struct EncryptCookies {
    except: Arc<[String]>,
}

/// Cookies to attach to the response, from code that doesn't return it, such as
/// [`Auth`](crate::auth::Auth)'s remember cookie. `EncryptCookies` attaches them
/// before it encrypts the response's cookies.
#[derive(Debug, Clone, Default)]
pub(crate) struct QueuedCookies(Arc<Mutex<Vec<Cookie>>>);

impl QueuedCookies {
    pub(crate) fn queue(&self, cookie: Cookie) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(cookie);
    }

    fn attach_to(&self, response: &mut Response) {
        let cookies = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));

        for cookie in cookies {
            attach(response, cookie);
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PlaintextCookies(pub(crate) Vec<(String, String)>);

impl PlaintextCookies {
    fn contains(&self, name: &str, value: &str) -> bool {
        self.0
            .iter()
            .any(|(sent, sent_value)| sent == name && sent_value == value)
    }
}

impl EncryptCookies {
    /// Encrypt every cookie except the ones with these names, which pass through unchanged.
    pub fn except<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            except: names.into_iter().map(Into::into).collect(),
        }
    }

    /// Whether the middleware encrypts the cookie with this name.
    pub(crate) fn encrypts(&self, name: &str) -> bool {
        !self.except.iter().any(|except| except == name)
    }

    fn decrypt(&self, request: &mut Request, encrypter: &Encrypter) {
        let plaintext = request.extension::<PlaintextCookies>();
        // Encode again so a decrypted `;` can't split a value in two...
        let cookies: Vec<String> = parse(request.headers())
            .filter_map(|cookie| {
                let (name, value) = cookie.name_value();
                let value =
                    if !self.encrypts(name) || plaintext.is_some_and(|plaintext| plaintext.contains(name, value)) {
                        value.to_owned()
                    } else {
                        decrypt_value(name, value, encrypter)?
                    };

                Some(::cookie::Cookie::new(name, value).encoded().to_string())
            })
            .collect();

        let headers = request.headers_mut();
        headers.remove(header::COOKIE);

        if !cookies.is_empty()
            && let Ok(value) = HeaderValue::try_from(cookies.join("; "))
        {
            headers.insert(header::COOKIE, value);
        }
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

            if !self.encrypts(cookie.name()) {
                headers.append(header::SET_COOKIE, value);
                continue;
            }

            cookie.set_value(encrypt_value(cookie.name(), cookie.value(), encrypter)?);

            let encrypted = to_header(&cookie).ok_or_else(|| {
                crate::error::fail(format!("the encrypted `{}` cookie isn't a valid header", cookie.name()))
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
        request.extensions_mut().insert(self.clone());

        let queued = QueuedCookies::default();
        request.extensions_mut().insert(queued.clone());

        let mut response = next.run(request).await;
        queued.attach_to(&mut response);
        self.encrypt(response.headers_mut(), &encrypter)?;

        Ok(response)
    }
}

#[track_caller]
pub(crate) fn attach(target: &mut impl crate::http::response_headers::HeaderTarget, cookie: Cookie) {
    let mut cookie = ::cookie::Cookie::from(cookie);
    let context = crate::context::Context::current();
    let config = context.as_ref().map_or_else(
        || Cow::Owned(crate::config::Config::default()),
        |context| Cow::Borrowed(context.config().as_ref()),
    );

    apply_defaults(&mut cookie, &config);

    let Some(value) = to_header(&cookie) else {
        target.fail(crate::http::response_headers::invalid(format!(
            "the `{}` cookie isn't a valid header",
            cookie.name()
        )));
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

pub(crate) fn to_header(cookie: &::cookie::Cookie<'_>) -> Option<HeaderValue> {
    HeaderValue::try_from(cookie.encoded().to_string()).ok()
}

pub(crate) fn parse_set_cookie(value: &HeaderValue) -> Option<::cookie::Cookie<'static>> {
    let value = std::str::from_utf8(value.as_bytes()).ok()?;

    ::cookie::Cookie::parse_encoded(value)
        .ok()
        .map(::cookie::Cookie::into_owned)
}

pub(crate) fn parse(headers: &HeaderMap) -> impl Iterator<Item = ::cookie::Cookie<'static>> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| std::str::from_utf8(value.as_bytes()).ok())
        .flat_map(::cookie::Cookie::split_parse_encoded)
        .filter_map(Result::ok)
        .map(::cookie::Cookie::into_owned)
}

/// Encrypt a cookie's value, prefixed with a MAC of its name so it can't move to another cookie.
pub(crate) fn encrypt_value(name: &str, value: &str, encrypter: &Encrypter) -> Result<String> {
    Ok(encrypter.encrypt_string(&format!("{}{value}", prefix(name, encrypter.key())))?)
}

/// Decrypt a cookie's value, or `None` when it fails to decrypt or was encrypted for another cookie.
pub(crate) fn decrypt_value(name: &str, value: &str, encrypter: &Encrypter) -> Option<String> {
    let decrypted = encrypter.decrypt_string(value).ok()?;

    encrypter
        .keys()
        .find_map(|key| decrypted.strip_prefix(prefix(name, key).as_str()))
        .map(str::to_owned)
}

fn prefix(name: &str, key: &[u8]) -> String {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(name.as_bytes());
    mac.update(b"v2");

    format!("{}|", hex::encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypt::Cipher;

    fn encrypter() -> Encrypter {
        Encrypter::new([1; 32], Cipher::Aes256Cbc).unwrap()
    }

    #[test]
    fn same_site_parses() {
        assert_eq!("strict".parse::<SameSite>(), Ok(SameSite::Strict));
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
        assert_eq!(
            decrypt_value("name", cookie.value(), &encrypter).as_deref(),
            Some("café")
        );
    }

    #[test]
    fn prefixes_are_laravels_length() {
        assert_eq!(prefix("theme", encrypter().key()).len(), 41);
    }

    #[test]
    fn values_moved_to_another_cookie_are_invalid() {
        let encrypter = encrypter();
        let value = encrypt_value("theme", "hello", &encrypter).unwrap();

        assert_eq!(decrypt_value("theme", &value, &encrypter).as_deref(), Some("hello"));
        assert_eq!(decrypt_value("other", &value, &encrypter), None);
    }

    /// The `theme` cookie with the value `dark`, as Laravel Classic's `EncryptCookies` sets it with the key `[7; 32]`.
    const LARAVEL_COOKIE: &str = "eyJpdiI6InFmNWt0T1ArMnBpRDdmQjZ4eVdzWFE9PSIsInZhbHVlIjoiQzJ1VkMwSmNQSFlvYldrdU1hd1RuVW9ZMTI2S1FGN2JEUlhKaXZxaXBMaEJkOUpnYWg5ZTUxd3VTcDFoS0lrYiIsIm1hYyI6IjQ1OWUzNmM2ZDBkMDFhYWU3YzM5ODAzMjZhYjc2MWY4OGFlODMyMWQyNTU5YTE5Y2Q2MmExZWEwZTQ4ZTQ4NzYiLCJ0YWciOiIifQ==";

    #[test]
    fn decrypts_laravel_cookies() {
        let encrypter = Encrypter::new([7; 32], Cipher::Aes256Cbc).unwrap();

        assert_eq!(
            decrypt_value("theme", LARAVEL_COOKIE, &encrypter).as_deref(),
            Some("dark")
        );
    }
}

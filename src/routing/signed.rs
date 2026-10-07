//! Signed URLs: links that prove they were made by the application, such as
//! an unsubscribe link in an email, which work without a session.
//!
//! Signatures are PHP Laravel's: an HMAC-SHA256 of the URL, keyed with the raw
//! `APP_KEY`, so absolute links signed by a PHP Laravel application sharing
//! the key validate here, and the other way around. PHP Laravel's relative
//! signatures (`absolute: false`) aren't supported.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use http::StatusCode;
use sha2::Sha256;

use super::handler::{HandlerId, RouteHandler};
use super::url::RouteParams;
use crate::config::app::App;
use crate::context::Context;
use crate::error::{Error, Result};

type HmacSha256 = Hmac<Sha256>;

/// The query parameters signing adds, so routes can't use them for their own.
pub(crate) const SIGNATURE: &str = "signature";
pub(crate) const EXPIRES: &str = "expires";

/// The signed absolute URL of the route a handler handles. Changing any
/// part of it, such as a parameter, invalidates the signature.
///
/// Protect the route with [`ValidateSignature`](crate::http::middleware::ValidateSignature):
///
/// ```no_run
/// # mod newsletter { pub async fn unsubscribe() {} }
/// # fn handler() -> laravel::Result<()> {
/// let url = laravel::url::signed_route(newsletter::unsubscribe, 1)?;  // http://localhost/unsubscribe/1?signature=…
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails like [`url::route`](crate::url::route), when there's no `APP_KEY` to sign
/// with, or when a parameter is named `signature` or `expires`.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn signed_route<H, T>(handler: H, parameters: impl RouteParams) -> Result<String>
where
    H: RouteHandler<T>,
{
    sign_route(
        &Context::expect("laravel::url::signed_route()"),
        handler,
        parameters,
        None,
    )
}

/// A signed URL that stops working after a while, given as a [`Duration`]
/// from now or as the [`SystemTime`] it expires at.
///
/// ```no_run
/// # use std::time::Duration;
/// # mod invoices { pub async fn download() {} }
/// # fn handler() -> laravel::Result<()> {
/// let url = laravel::url::temporary_signed_route(invoices::download, Duration::from_secs(30 * 60), 1)?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails like [`signed_route`].
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn temporary_signed_route<H, T>(
    handler: H,
    expiration: impl Expiration,
    parameters: impl RouteParams,
) -> Result<String>
where
    H: RouteHandler<T>,
{
    let context = Context::expect("laravel::url::temporary_signed_route()");
    sign_route(&context, handler, parameters, Some(expiration.expires_at()))
}

/// When a [temporary signed URL](temporary_signed_route) expires.
pub trait Expiration {
    /// The time it expires at.
    fn expires_at(self) -> SystemTime;
}

/// That long from now.
impl Expiration for Duration {
    fn expires_at(self) -> SystemTime {
        // A duration too long to add never expires, as a span's doesn't.
        crate::clock::system_now()
            .checked_add(self)
            .unwrap_or_else(|| jiff::Timestamp::MAX.into())
    }
}

impl Expiration for SystemTime {
    fn expires_at(self) -> SystemTime {
        self
    }
}

/// That long from now, such as `30.minutes()` or `1.day()`, with
/// [`ToSpan`](crate::time::ToSpan) in scope: calendar units count in the
/// application's timezone.
impl Expiration for jiff::Span {
    fn expires_at(self) -> SystemTime {
        // A span too long to add never expires, rather than already having.
        crate::now()
            .checked_add(self)
            .map_or(jiff::Timestamp::MAX, |expires| expires.timestamp())
            .into()
    }
}

impl Expiration for jiff::Timestamp {
    fn expires_at(self) -> SystemTime {
        self.into()
    }
}

impl Expiration for jiff::Zoned {
    fn expires_at(self) -> SystemTime {
        self.timestamp().into()
    }
}

impl Expiration for &jiff::Zoned {
    fn expires_at(self) -> SystemTime {
        self.timestamp().into()
    }
}

fn sign_route<H, T>(
    context: &Context,
    handler: H,
    parameters: impl RouteParams,
    expires: Option<SystemTime>,
) -> Result<String>
where
    H: RouteHandler<T>,
{
    let mut params = parameters.into_params();

    if let Some((name, _)) = params
        .named
        .iter()
        .find(|(name, _)| [SIGNATURE, EXPIRES].contains(&name.as_str()))
    {
        return Err(Error::msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("`{name}` is reserved in signed URLs: give the parameter another name"),
        ));
    }

    if let Some(expires) = expires {
        params
            .named
            .push((EXPIRES.to_owned(), unix_seconds(expires).to_string()));
    }

    let path = context.routes().path(HandlerId::of(handler), params)?;
    let (path, query) = path
        .split_once('?')
        .map_or((path.as_str(), None), |(path, query)| (path, Some(query)));

    let key = signing_key(&context.config().app).ok_or_else(|| {
        Error::msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "URLs can't be signed without an `APP_KEY`: run `cargo run -- key:generate`",
        )
    })?;
    let signature = hex::encode(mac(key, &payload(context.root(), path, query)).finalize().into_bytes());

    let query = query.map_or_else(String::new, |query| format!("{query}&"));
    Ok(format!("{}{path}?{query}{SIGNATURE}={signature}", context.root()))
}

/// Why a request's signature isn't valid. Both are `403 Forbidden`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSignature {
    /// The signature is missing, or doesn't match the URL: it was changed,
    /// or never signed.
    #[error("Invalid signature.")]
    Incorrect,
    /// The signature is correct, but its time has passed.
    #[error("This link has expired.")]
    Expired,
}

/// Check a request's signature: its URL, as it arrived, against the
/// application's keys, current and previous.
///
/// The query string is checked as it arrived, never re-encoded, so a URL
/// signed elsewhere validates however it encoded its parameters. `ignore`
/// names parameters that may be added or changed, such as `utm_source`,
/// along with the application's `signed_url_ignore`. Unlike PHP Laravel's,
/// that list applies to `has_valid_signature()` too, not only the middleware.
pub(crate) fn verify(
    app: &App,
    root: &str,
    path: &str,
    query: Option<&str>,
    ignore: &[String],
    now: SystemTime,
) -> std::result::Result<(), InvalidSignature> {
    let mut signatures = Vec::new();
    let mut expires = Vec::new();
    let mut signed = Vec::new();

    for part in query.unwrap_or_default().split('&') {
        let (name, value) = decode(part);

        // `expires` is always checked: ignoring it would let anyone extend a
        // link, which PHP Laravel allows.
        match name.as_str() {
            SIGNATURE => signatures.push(value),
            EXPIRES => {
                expires.push(value);
                signed.push(part);
            }
            name if ignore
                .iter()
                .chain(&app.signed_url_ignore)
                .any(|ignored| ignored == name) => {}
            _ => signed.push(part),
        }
    }

    // One of each: a second `expires` would leave which one counts to the
    // reader. PHP Laravel reads the last, from a different parse than it signs.
    let ([signature], [] | [_]) = (signatures.as_slice(), expires.as_slice()) else {
        return Err(InvalidSignature::Incorrect);
    };
    let Ok(signature) = hex::decode(signature) else {
        return Err(InvalidSignature::Incorrect);
    };

    let signed = signed.join("&");
    let payload = payload(root, path, Some(&signed));

    if !keys(app).any(|key| mac(key, &payload).verify_slice(&signature).is_ok()) {
        return Err(InvalidSignature::Incorrect);
    }

    // Only trusted now that the signature covers it.
    match expires.first().map(|expires| expires.parse::<u64>()) {
        None => Ok(()),
        Some(Ok(expires)) if unix_seconds(now) <= expires => Ok(()),
        Some(Ok(_)) => Err(InvalidSignature::Expired),
        Some(Err(_)) => Err(InvalidSignature::Incorrect),
    }
}

/// What's signed: the URL without its signature, as PHP Laravel signs it. The
/// root is normalized, since hosts aren't case-sensitive and default ports
/// are often left out.
fn payload(root: &str, path: &str, query: Option<&str>) -> String {
    let root = root.to_ascii_lowercase();
    let root = root
        .strip_suffix(":80")
        .filter(|root| root.starts_with("http://"))
        .or_else(|| root.strip_suffix(":443").filter(|root| root.starts_with("https://")))
        .unwrap_or(&root);

    let url = format!("{root}{path}");
    let mut payload = url.trim_end_matches('/').to_owned();

    if let Some(query) = query.filter(|query| !query.is_empty()) {
        payload.push('?');
        payload.push_str(query);
    }

    payload
}

/// The key URLs are signed with: the current one alone, as in PHP Laravel,
/// since previous keys only check links signed before it was rotated. It's
/// the raw string, `base64:` and all. A missing or empty key signs nothing,
/// where PHP Laravel would sign with an empty key that anyone can reproduce.
fn signing_key(app: &App) -> Option<&[u8]> {
    app.key.as_deref().map(str::as_bytes).filter(|key| !key.is_empty())
}

/// The keys signatures are checked with: the current one, then previous ones.
fn keys(app: &App) -> impl Iterator<Item = &[u8]> {
    app.key
        .iter()
        .chain(&app.previous_keys)
        .map(String::as_bytes)
        .filter(|key| !key.is_empty())
}

fn mac(key: &[u8], payload: &str) -> HmacSha256 {
    let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(payload.as_bytes());
    mac
}

/// A query string's parameter, decoded: `utm%5Fsource=a+b` is `utm_source`, `a b`.
fn decode(part: &str) -> (String, String) {
    serde_urlencoded::from_str::<Vec<(String, String)>>(part)
        .ok()
        .and_then(|pairs| pairs.into_iter().next())
        .unwrap_or_default()
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "base64:2fl+Ktvkfl+Fuz4Qp/A75G2RTiWVA/ZoKZvp6fiiM10=";

    fn app() -> App {
        App {
            key: Some(KEY.to_owned()),
            ..App::default()
        }
    }

    fn check(url: &str, ignore: &[&str], now: u64) -> std::result::Result<(), InvalidSignature> {
        let uri: http::Uri = url.parse().unwrap();
        let root = format!("{}://{}", uri.scheme_str().unwrap(), uri.authority().unwrap());
        let ignore: Vec<String> = ignore.iter().map(ToString::to_string).collect();

        verify(
            &app(),
            &root,
            uri.path(),
            uri.query(),
            &ignore,
            UNIX_EPOCH + Duration::from_secs(now),
        )
    }

    /// Signed as PHP Laravel's `URL::temporarySignedRoute()` signs, with the
    /// same key: `hash_hmac('sha256', $url, $key)`.
    const LARAVEL: &str = "http://localhost/invoices/1?expires=2000000000\
                           &signature=f3721b4dfac03380e99b29a5e9cf416e4d307bfcec9972cfbc5d55bb419cdb7f";

    #[test]
    fn laravel_signatures_validate() {
        assert_eq!(check(LARAVEL, &[], 1_900_000_000), Ok(()));
    }

    #[test]
    fn signatures_expire() {
        assert_eq!(check(LARAVEL, &[], 2_000_000_000), Ok(()));
        assert_eq!(check(LARAVEL, &[], 2_000_000_001), Err(InvalidSignature::Expired));
    }

    #[test]
    fn changed_urls_are_incorrect() {
        let changed = [
            LARAVEL.replace("/1?", "/2?"),
            LARAVEL.replace("expires=2000000000", "expires=2100000000"),
            LARAVEL.replace("localhost", "evil.test"),
            LARAVEL.replace("http:", "https:"),
            format!("{LARAVEL}&admin=1"),
            LARAVEL.replace("&signature=f3", "&signature=f4"),
            LARAVEL.split("&signature").next().unwrap().to_owned(),
        ];

        for url in changed {
            assert_eq!(check(&url, &[], 0), Err(InvalidSignature::Incorrect), "{url}");
        }
    }

    #[test]
    fn ignored_parameters_may_be_added() {
        let url = format!("{LARAVEL}&utm_source=newsletter");

        assert_eq!(check(&url, &[], 0), Err(InvalidSignature::Incorrect));
        assert_eq!(check(&url, &["utm_source"], 0), Ok(()));
    }

    #[test]
    fn the_application_may_ignore_parameters_everywhere() {
        let app = App {
            signed_url_ignore: vec!["fbclid".to_owned()],
            ..app()
        };
        let uri: http::Uri = format!("{LARAVEL}&fbclid=abc").parse().unwrap();

        assert_eq!(
            verify(&app, "http://localhost", uri.path(), uri.query(), &[], UNIX_EPOCH),
            Ok(())
        );
    }

    #[test]
    fn expires_cant_be_ignored() {
        let url = LARAVEL.replace("expires=2000000000", "expires=2100000000");

        assert_eq!(check(&url, &["expires"], 0), Err(InvalidSignature::Incorrect));
    }

    #[test]
    fn a_second_signature_or_expiry_is_incorrect() {
        assert_eq!(
            check(&format!("{LARAVEL}&signature=00"), &[], 0),
            Err(InvalidSignature::Incorrect)
        );
        assert_eq!(
            check(&format!("{LARAVEL}&expires=1"), &["expires"], 0),
            Err(InvalidSignature::Incorrect)
        );
    }

    #[test]
    fn hosts_are_compared_without_case_or_default_ports() {
        assert_eq!(check(&LARAVEL.replace("localhost", "LOCALHOST:80"), &[], 0), Ok(()));
    }

    #[test]
    fn previous_keys_validate() {
        let app = App {
            key: Some("base64:a-new-key".to_owned()),
            previous_keys: vec![KEY.to_owned()],
            ..App::default()
        };
        let uri: http::Uri = LARAVEL.parse().unwrap();

        assert_eq!(
            verify(&app, "http://localhost", uri.path(), uri.query(), &[], UNIX_EPOCH),
            Ok(())
        );
    }

    #[test]
    fn only_the_current_key_signs() {
        let retired = App {
            previous_keys: vec![KEY.to_owned()],
            ..App::default()
        };
        let rotated = App {
            key: Some("base64:a-new-key".to_owned()),
            ..retired.clone()
        };

        assert_eq!(signing_key(&retired), None);
        assert_eq!(signing_key(&rotated), Some("base64:a-new-key".as_bytes()));
    }

    #[test]
    fn nothing_validates_without_a_key() {
        let uri: http::Uri = LARAVEL.parse().unwrap();

        assert_eq!(
            verify(
                &App::default(),
                "http://localhost",
                uri.path(),
                uri.query(),
                &[],
                UNIX_EPOCH
            ),
            Err(InvalidSignature::Incorrect)
        );
    }

    #[test]
    fn payloads_ignore_case_default_ports_and_trailing_slashes() {
        assert_eq!(payload("HTTPS://Example.com:443", "/", None), "https://example.com");
        assert_eq!(
            payload("http://example.com:80", "/users/", Some("a=1")),
            "http://example.com/users?a=1"
        );
        assert_eq!(
            payload("http://example.com:8080", "/", Some("")),
            "http://example.com:8080"
        );
    }
}

//! Application maintenance mode: state storage, bypass cookies, events, and middleware.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64_URL;
use http::{HeaderValue, StatusCode, header};
use laravel_core::cookie::Cookie;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::cache::Repository;
use crate::config::Config;
use crate::config::app::{App, MaintenanceDriver};
use crate::crypt::{KeyError, hmac};
use crate::error::{Error, Result};
use crate::http::{IntoResponse, Middleware, Next, Redirect, Request, Response};

/// The name of the signed cookie that lets a visitor bypass maintenance mode.
pub const BYPASS_COOKIE: &str = "laravel_maintenance";

const CACHE_KEY: &str = "laravel:foundation:down";
const BYPASS_COOKIE_TTL_SECS: i64 = 12 * 60 * 60;
const BYPASS_COOKIE_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const CACHE_TTL: Duration = Duration::from_secs(5 * 365 * 24 * 60 * 60);
const DEFAULT_STATUS: u16 = 503;

/// Dispatched when the application enters maintenance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceModeEnabled;

/// Dispatched when the application leaves maintenance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceModeDisabled;

/// The error returned for requests blocked while the application is in maintenance mode.
///
/// The error handler skips reporting this error and renders a clean maintenance response—even when
/// `APP_DEBUG` is enabled—so maintenance mode never leaks stack traces or spams error trackers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Service Unavailable")]
pub struct DownForMaintenance;

/// The serialized maintenance mode state written to `storage/framework/down` or the cache store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenancePayload {
    /// The HTTP status code returned while in maintenance mode. Defaults to `503`.
    #[serde(default = "default_status")]
    pub status: u16,
    /// Optional `Retry-After` header value, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u64>,
    /// Optional `Refresh` header value, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<u64>,
    /// Optional path or URL to redirect visitors to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
    /// Optional secret token that grants a signed bypass cookie when visited at `/<secret>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// Unix timestamp (seconds) when maintenance mode was enabled.
    #[serde(default)]
    pub time: i64,
}

const fn default_status() -> u16 {
    DEFAULT_STATUS
}

impl Default for MaintenancePayload {
    fn default() -> Self {
        Self {
            status: DEFAULT_STATUS,
            retry: None,
            refresh: None,
            redirect: None,
            secret: None,
            time: 0,
        }
    }
}

/// Blocks incoming HTTP requests while the application is in maintenance mode.
///
/// `PreventRequestsDuringMaintenance` runs as default global middleware. When the application is
/// online, it returns immediately with minimal overhead. While the application is down:
///
/// - The configured health endpoint (such as `/up`) remains reachable because the kernel serves it
///   before global middleware.
/// - Requests whose path matches an [`except`](Self::except) pattern pass through.
/// - When maintenance mode has a `--secret` (or `--with-secret`), visiting `/<secret>` sets a
///   signed `HttpOnly` bypass cookie (`laravel_maintenance`) and redirects to `/`. Subsequent
///   requests carrying a valid, unexpired bypass cookie for the active secret pass through.
/// - When `--redirect` is configured, requests to any other path receive a `302` redirect to that
///   path (avoiding a redirect loop on the target path itself).
/// - All other requests receive the configured status (default `503`), with `Retry-After` and
///   `Refresh` headers when configured.
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::PreventRequestsDuringMaintenance;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(PreventRequestsDuringMaintenance::except(["status", "webhooks/*"]));
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct PreventRequestsDuringMaintenance {
    except: Arc<[String]>,
}

impl PreventRequestsDuringMaintenance {
    /// Block every request while the application is in maintenance mode. This is the default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allow requests whose path matches any of these patterns while the application is in
    /// maintenance mode. A `*` is a wildcard, as in `webhooks/*`. Leading and trailing slashes
    /// don't matter.
    #[must_use]
    pub fn except<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            except: paths.into_iter().map(Into::into).collect(),
        }
    }

    fn is_excepted(&self, request: &Request) -> bool {
        self.except.iter().any(|pattern| request.resembles(pattern))
    }
}

impl Middleware for PreventRequestsDuringMaintenance {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let config = request.shared_config();
        let Some(payload) = data(&config).await? else {
            return Ok(next.run(request).await);
        };

        if let Some(secret) = payload
            .secret
            .as_deref()
            .map(|s| s.trim_matches('/'))
            .filter(|s| !s.is_empty())
        {
            let request_path = request.path().trim_matches('/');
            if bool::from(request_path.as_bytes().ct_eq(secret.as_bytes())) {
                let cookie = create_bypass_cookie(&config, secret)?;
                return Ok(Redirect::to("/").with_cookie(cookie).into_response());
            }

            if request
                .cookie(BYPASS_COOKIE)
                .is_some_and(|cookie| has_valid_bypass_cookie(&config, &cookie, secret))
            {
                return Ok(next.run(request).await);
            }
        }

        if self.is_excepted(&request) {
            return Ok(next.run(request).await);
        }

        if let Some(redirect) = payload.redirect.as_deref().filter(|target| !target.is_empty())
            && should_redirect(request.path(), redirect)
        {
            let mut response = Redirect::to(redirect).into_response();
            attach_headers(&mut response, &payload);
            return Ok(response);
        }

        let status = StatusCode::from_u16(payload.status)
            .ok()
            .filter(|code| (200..=599).contains(&code.as_u16()))
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);

        let mut error = Error::new(status, DownForMaintenance);
        if let Some(retry) = payload.retry {
            error = error.with_header(header::RETRY_AFTER, retry.to_string());
        }
        if let Some(refresh) = payload.refresh {
            error = error.with_header("refresh", refresh.to_string());
        }

        Err(error)
    }
}

/// The path of the maintenance file used by the `file` driver: `storage/framework/down`.
#[must_use]
pub fn down_file_path(config: &Config) -> PathBuf {
    config.app.storage_path("framework/down")
}

/// Returns whether the application is currently in maintenance mode.
///
/// # Errors
///
/// Fails when the configured maintenance store can't be read.
pub async fn is_active(config: &Config) -> Result<bool> {
    match config.app.maintenance_driver {
        MaintenanceDriver::File => match std::fs::metadata(down_file_path(config)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        },
        MaintenanceDriver::Cache => cache_repository(config)?.has(CACHE_KEY).await,
    }
}

/// Returns the active maintenance mode payload, or `None` when the application is online.
///
/// # Errors
///
/// Fails when the configured maintenance store can't be read.
pub async fn data(config: &Config) -> Result<Option<MaintenancePayload>> {
    match config.app.maintenance_driver {
        MaintenanceDriver::File => read_file_payload(config).await,
        MaintenanceDriver::Cache => cache_repository(config)?.get(CACHE_KEY).await,
    }
}

/// Writes the maintenance mode payload to the configured driver.
///
/// # Errors
///
/// Fails when the payload can't be serialized or written to the file or cache store.
pub async fn activate(config: &Config, payload: &MaintenancePayload) -> Result<()> {
    match config.app.maintenance_driver {
        MaintenanceDriver::File => write_file_payload(config, payload).await,
        MaintenanceDriver::Cache => cache_repository(config)?.put(CACHE_KEY, payload, CACHE_TTL).await,
    }
}

/// Removes the maintenance mode payload from the configured driver.
///
/// Returns `true` if the application was in maintenance mode and is now live, or `false` if it was
/// already live.
///
/// # Errors
///
/// Fails when the maintenance file or cache entry can't be removed.
pub async fn deactivate(config: &Config) -> Result<bool> {
    match config.app.maintenance_driver {
        MaintenanceDriver::File => match tokio::fs::remove_file(down_file_path(config)).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        },
        MaintenanceDriver::Cache => cache_repository(config)?.forget(CACHE_KEY).await,
    }
}

/// Generates a random UUID v4 secret token for bypassing maintenance mode.
///
/// # Errors
///
/// Fails when the operating system can't provide random bytes.
pub fn generate_secret() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| crate::error::fail(format!("couldn't generate a maintenance secret: {error}")))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    Ok(uuid::Uuid::from_bytes(bytes).to_string())
}

/// Creates the signed `HttpOnly` bypass cookie for `secret`, valid for 12 hours.
///
/// # Errors
///
/// Fails when `APP_KEY` is missing or empty.
pub fn create_bypass_cookie(config: &Config, secret: &str) -> Result<Cookie> {
    let key = config
        .app
        .key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or(KeyError::Missing)?;

    let now = crate::clock::system_timestamp().as_second();
    let expires_at = now.saturating_add(BYPASS_COOKIE_TTL_SECS);
    let mac = bypass_mac(key.as_bytes(), secret, expires_at);
    let encoded = BASE64_URL.encode(serde_json::to_vec(&BypassCookiePayload { expires_at, mac })?);

    Ok(Cookie::new(BYPASS_COOKIE, encoded)
        .path("/")
        .max_age(BYPASS_COOKIE_TTL)
        .http_only(true))
}

/// Returns whether `cookie_value` is a valid, unexpired bypass cookie signed for `secret` under
/// `APP_KEY` (or any key in `APP_PREVIOUS_KEYS`).
#[must_use]
pub fn has_valid_bypass_cookie(config: &Config, cookie_value: &str, secret: &str) -> bool {
    let Ok(decoded) = BASE64_URL.decode(cookie_value.as_bytes()) else {
        return false;
    };
    let Ok(payload) = serde_json::from_slice::<BypassCookiePayload>(&decoded) else {
        return false;
    };

    let now = crate::clock::system_timestamp().as_second();
    if payload.expires_at <= now {
        return false;
    }

    signing_keys(&config.app).any(|key| verify_bypass_mac(key, secret, payload.expires_at, &payload.mac))
}

#[derive(Serialize, Deserialize)]
struct BypassCookiePayload {
    expires_at: i64,
    mac: String,
}

fn cache_repository(config: &Config) -> Result<Repository> {
    match config.app.maintenance_store.as_deref() {
        Some(store) => crate::cache::store(store),
        None => crate::cache::manager().default_store(),
    }
}

async fn read_file_payload(config: &Config) -> Result<Option<MaintenancePayload>> {
    let path = down_file_path(config);
    // Avoid spawning a blocking task on every request when the app is online...
    match std::fs::metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }

    match tokio::fs::read_to_string(&path).await {
        Ok(contents) => Ok(Some(parse_payload(&contents))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn write_file_payload(config: &Config, payload: &MaintenancePayload) -> Result<()> {
    let path = down_file_path(config);
    let parent = path
        .parent()
        .ok_or_else(|| crate::error::fail("maintenance file path has no parent directory"))?;
    tokio::fs::create_dir_all(parent).await?;

    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix)
        .map_err(|error| crate::error::fail(format!("couldn't generate a temporary filename: {error}")))?;
    let tmp = parent.join(format!(".down.tmp.{}.{}", std::process::id(), hex::encode(suffix)));
    let json = serde_json::to_vec(payload)?;

    tokio::fs::write(&tmp, &json).await?;
    if let Err(error) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(error.into());
    }

    Ok(())
}

fn parse_payload(contents: &str) -> MaintenancePayload {
    serde_json::from_str(contents).unwrap_or_else(|error| {
        tracing::warn!(%error, "maintenance file couldn't be parsed; falling back to default 503 payload");
        MaintenancePayload::default()
    })
}

fn attach_headers(response: &mut Response, payload: &MaintenancePayload) {
    if let Some(retry) = payload.retry
        && let Ok(value) = HeaderValue::from_str(&retry.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    if let Some(refresh) = payload.refresh
        && let Ok(value) = HeaderValue::from_str(&refresh.to_string())
    {
        response.headers_mut().insert("refresh", value);
    }
}

fn should_redirect(request_path: &str, redirect: &str) -> bool {
    if redirect.starts_with("http://") || redirect.starts_with("https://") {
        return true;
    }

    let target_path = redirect.split(['?', '#']).next().unwrap_or(redirect).trim_matches('/');

    request_path.trim_matches('/') != target_path
}

fn signing_keys(app: &App) -> impl Iterator<Item = &[u8]> {
    app.key
        .iter()
        .chain(&app.previous_keys)
        .map(String::as_bytes)
        .filter(|key| !key.is_empty())
}

fn bypass_mac(key: &[u8], secret: &str, expires_at: i64) -> String {
    let secret_len = (secret.len() as u64).to_be_bytes();
    let expires = expires_at.to_be_bytes();
    hmac::sign(
        key,
        [
            b"laravel_maintenance".as_slice(),
            &secret_len,
            secret.as_bytes(),
            &expires,
        ],
    )
}

fn verify_bypass_mac(key: &[u8], secret: &str, expires_at: i64, mac: &str) -> bool {
    let secret_len = (secret.len() as u64).to_be_bytes();
    let expires = expires_at.to_be_bytes();
    hmac::verify(
        key,
        [
            b"laravel_maintenance".as_slice(),
            &secret_len,
            secret.as_bytes(),
            &expires,
        ],
        mac,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_key(key: &str) -> Config {
        let mut config = Config::default();
        config.app.key = Some(key.to_owned());
        config
    }

    fn cookie_value(cookie: Cookie) -> String {
        ::cookie::Cookie::from(cookie).value().to_owned()
    }

    #[test]
    fn bypass_cookie_validates_for_matching_secret_and_key() {
        let config = config_with_key("base64:test-signing-key-value");
        let cookie = create_bypass_cookie(&config, "my-secret").unwrap();
        let value = cookie_value(cookie);

        assert!(has_valid_bypass_cookie(&config, &value, "my-secret"));
        assert!(!has_valid_bypass_cookie(&config, &value, "other-secret"));
        assert!(!has_valid_bypass_cookie(
            &config_with_key("base64:different-key"),
            &value,
            "my-secret"
        ));
    }

    #[test]
    fn bypass_cookie_rejects_tampered_and_expired_payloads() {
        let config = config_with_key("base64:test-signing-key-value");

        let expired = BypassCookiePayload {
            expires_at: 1,
            mac: bypass_mac(b"base64:test-signing-key-value", "my-secret", 1),
        };
        let expired_cookie = BASE64_URL.encode(serde_json::to_vec(&expired).unwrap());
        assert!(!has_valid_bypass_cookie(&config, &expired_cookie, "my-secret"));

        let future = crate::clock::system_timestamp().as_second() + 3600;
        let tampered = BypassCookiePayload {
            expires_at: future + 60,
            mac: bypass_mac(b"base64:test-signing-key-value", "my-secret", future),
        };
        let tampered_cookie = BASE64_URL.encode(serde_json::to_vec(&tampered).unwrap());
        assert!(!has_valid_bypass_cookie(&config, &tampered_cookie, "my-secret"));
        assert!(!has_valid_bypass_cookie(&config, "not-valid-base64!!!", "my-secret"));
    }

    #[test]
    fn bypass_cookie_supports_previous_keys_and_fails_without_key() {
        let old = config_with_key("base64:old-key");
        let value = cookie_value(create_bypass_cookie(&old, "secret").unwrap());

        let mut rotated = config_with_key("base64:new-key");
        rotated.app.previous_keys = vec!["base64:old-key".to_owned()];
        assert!(has_valid_bypass_cookie(&rotated, &value, "secret"));

        let keyless = Config::default();
        assert!(create_bypass_cookie(&keyless, "secret").is_err());
        assert!(!has_valid_bypass_cookie(&keyless, &value, "secret"));
    }

    #[test]
    fn redirect_avoids_loops_on_matching_path() {
        assert!(should_redirect("/", "/maintenance"));
        assert!(should_redirect("/about", "/maintenance"));
        assert!(!should_redirect("/maintenance", "/maintenance"));
        assert!(!should_redirect("/maintenance/", "/maintenance"));
        assert!(!should_redirect("/maintenance", "maintenance"));
        assert!(!should_redirect("/maintenance", "/maintenance?retry=1"));
        assert!(should_redirect("/about", "/"));
        assert!(!should_redirect("/", "/"));
        assert!(should_redirect("/", "https://status.example.com"));
    }

    #[test]
    fn generate_secret_produces_distinct_uuids() {
        let first = generate_secret().unwrap();
        let second = generate_secret().unwrap();

        assert_ne!(first, second);
        assert!(uuid::Uuid::parse_str(&first).is_ok());
    }
}

//! The `broadcasting` configuration section, which holds the named broadcast connections and
//! the queue that delivers broadcast events.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::Env;
use crate::time::ExactDuration;

/// The named broadcast connections, and the queue that delivers broadcast events.
///
/// The defaults define the `reverb`, `mercure`, `log`, and `discard` connections, and select
/// `discard`, which delivers nothing. The application refuses to start in these cases:
///
/// - The default connection isn't defined.
/// - The default connection is a Reverb or Mercure connection with invalid settings.
/// - `queue_connection` names a queue connection that isn't defined.
#[derive(Clone, Debug)]
pub struct Broadcasting {
    /// The name of the connection that broadcasts use, read from `BROADCAST_CONNECTION`. The
    /// default is `discard`, which delivers nothing.
    pub default: String,
    /// The connections, keyed by the names the application gives them.
    pub connections: BTreeMap<String, ConnectionConfig>,
    /// The queue connection for broadcast jobs, read from `BROADCAST_QUEUE_CONNECTION`. `None`
    /// uses the default queue connection.
    pub queue_connection: Option<String>,
    /// The queue for broadcast jobs, read from `BROADCAST_QUEUE`. `None` uses the queue
    /// connection's default queue.
    pub queue: Option<String>,
}

impl Default for Broadcasting {
    fn default() -> Self {
        Self {
            default: "discard".into(),
            connections: BTreeMap::from([
                ("reverb".into(), Reverb::default().into()),
                ("mercure".into(), Mercure::default().into()),
                ("log".into(), ConnectionConfig::Log),
                ("discard".into(), ConnectionConfig::Discard),
            ]),
            queue_connection: None,
            queue: None,
        }
    }
}

impl Broadcasting {
    /// Reads the section from `BROADCAST_CONNECTION`, `BROADCAST_QUEUE_CONNECTION`, and
    /// `BROADCAST_QUEUE`, reads the `reverb` connection with [`Reverb::from_env`], and reads the
    /// `mercure` connection with [`Mercure::from_env`]. A missing or empty
    /// `BROADCAST_CONNECTION` selects `discard`.
    pub fn from_env(env: &Env) -> Self {
        let mut config = Self {
            default: env.get("BROADCAST_CONNECTION").unwrap_or_else(|| "discard".into()),
            queue_connection: env.get("BROADCAST_QUEUE_CONNECTION"),
            queue: env.get("BROADCAST_QUEUE"),
            ..Self::default()
        };
        config.add_connection("reverb", Reverb::from_env(env));
        config.add_connection("mercure", Mercure::from_env(env));

        config
    }

    /// Adds a named connection, replacing any connection with that name.
    ///
    /// ```
    /// use laravel::config::broadcasting::{Broadcasting, Reverb};
    ///
    /// let mut broadcasting = Broadcasting::default();
    /// broadcasting.add_connection("reverb", Reverb::new("app", "key", "secret"));
    /// broadcasting.default = "reverb".into();
    /// ```
    pub fn add_connection(&mut self, name: impl Into<String>, connection: impl Into<ConnectionConfig>) -> &mut Self {
        self.connections.insert(name.into(), connection.into());

        self
    }

    /// Returns the named connection, or an error when it isn't defined or its Reverb or Mercure
    /// settings are invalid.
    #[doc(hidden)]
    pub fn connection(&self, name: &str) -> Result<&ConnectionConfig, String> {
        let connection = self
            .connections
            .get(name)
            .ok_or_else(|| format!("broadcast connection `{name}` isn't configured"))?;
        match connection {
            ConnectionConfig::Reverb(settings) => validate(settings)?,
            ConnectionConfig::Mercure(settings) => settings.validate()?,
            ConnectionConfig::Log | ConnectionConfig::Discard => {}
        }

        Ok(connection)
    }
}

/// The transport settings of a named broadcast connection.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ConnectionConfig {
    /// Publishes events to a Reverb server.
    Reverb(Reverb),
    /// Publishes events to a Mercure hub.
    Mercure(Mercure),
    /// Logs each event's name, channels, payload, and excluded socket at the `info` level, and
    /// publishes nothing.
    Log,
    /// Delivers nothing, and logs nothing.
    Discard,
}

impl From<Reverb> for ConnectionConfig {
    fn from(settings: Reverb) -> Self {
        Self::Reverb(settings)
    }
}

/// The credentials and HTTP endpoint of a Reverb server.
///
/// [`Reverb::default`] and [`Reverb::new`] don't read the environment, and the default
/// credentials are empty. When the default connection is a Reverb connection, the application
/// refuses to start unless the connection meets these conditions:
///
/// - Its app ID, key, and secret are set.
/// - Its endpoint is an HTTP or HTTPS origin.
/// - Its timeout is nonzero.
///
/// The `Debug` output never includes the credentials or the endpoint.
#[derive(Clone)]
pub struct Reverb {
    /// The application ID, which may contain only ASCII letters, digits, underscores, and hyphens.
    pub app_id: String,
    /// The application key that authenticates requests.
    pub key: String,
    /// The secret that signs requests.
    pub secret: String,
    /// The server's HTTP or HTTPS origin, without a path, query, fragment, or credentials.
    pub endpoint: String,
    /// How long each request to the server may take. The default is ten seconds, and the timeout
    /// must be nonzero.
    pub timeout: ExactDuration,
}

impl Default for Reverb {
    fn default() -> Self {
        Self::new("", "", "")
    }
}

impl fmt::Debug for Reverb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reverb")
            .field("app_id", &"[redacted]")
            .field("key", &"[redacted]")
            .field("secret", &"[redacted]")
            .field("endpoint", &"[redacted]")
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Reverb {
    /// Returns a connection with the given credentials, the endpoint `http://localhost:8080`, and
    /// a ten-second timeout.
    pub fn new(app_id: impl Into<String>, key: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            key: key.into(),
            secret: secret.into(),
            endpoint: "http://localhost:8080".into(),
            timeout: Duration::from_secs(10).into(),
        }
    }

    /// Reads the connection from `REVERB_APP_ID`, `REVERB_APP_KEY`, `REVERB_APP_SECRET`,
    /// `REVERB_HOST`, `REVERB_PORT`, and `REVERB_SCHEME`. The host defaults to `localhost`, the
    /// port to `8080`, and the scheme to `http`. You may write an IPv6 host without brackets,
    /// such as `REVERB_HOST=::1`.
    pub fn from_env(env: &Env) -> Self {
        let host = env.get::<String>("REVERB_HOST").unwrap_or_else(|| "localhost".into());
        let host = if host.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host
        };
        let port = env.get::<u16>("REVERB_PORT").unwrap_or(8080);
        let scheme = env.get::<String>("REVERB_SCHEME").unwrap_or_else(|| "http".into());

        Self::new(
            env.get::<String>("REVERB_APP_ID").unwrap_or_default(),
            env.get::<String>("REVERB_APP_KEY").unwrap_or_default(),
            env.get::<String>("REVERB_APP_SECRET").unwrap_or_default(),
        )
        .endpoint(format!("{scheme}://{host}:{port}"))
    }

    /// Sets the HTTP or HTTPS origin that events are published to.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();

        self
    }
}

fn validate(settings: &Reverb) -> Result<(), String> {
    if settings.app_id.is_empty()
        || !settings
            .app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(
            "Reverb requires an application ID containing only ASCII letters, digits, underscores, or hyphens".into(),
        );
    }

    if settings.key.is_empty() || settings.secret.is_empty() {
        return Err("Reverb requires an application key and secret".into());
    }

    let endpoint = url::Url::parse(&settings.endpoint).map_err(|_| "Reverb requires a valid HTTP or HTTPS origin")?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.path() != "/"
    {
        return Err(
            "Reverb endpoint must be an HTTP or HTTPS origin without credentials, path, query, or fragment".into(),
        );
    }

    if settings.timeout.is_zero() || std::time::Instant::now().checked_add(*settings.timeout).is_none() {
        return Err("Reverb requires a finite, nonzero request timeout".into());
    }

    Ok(())
}

impl From<Mercure> for ConnectionConfig {
    fn from(settings: Mercure) -> Self {
        Self::Mercure(settings)
    }
}

/// The algorithm that signs a Mercure connection's tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MercureAlgorithm {
    /// HMAC with SHA-256, which needs a secret of at least 32 bytes.
    #[default]
    Hs256,
    /// HMAC with SHA-384, which needs a secret of at least 48 bytes.
    Hs384,
    /// HMAC with SHA-512, which needs a secret of at least 64 bytes.
    Hs512,
}

impl MercureAlgorithm {
    /// The algorithm's name in a token's header, such as `HS256`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hs256 => "HS256",
            Self::Hs384 => "HS384",
            Self::Hs512 => "HS512",
        }
    }

    const fn min_secret_len(self) -> usize {
        match self {
            Self::Hs256 => 32,
            Self::Hs384 => 48,
            Self::Hs512 => 64,
        }
    }
}

/// The hub URLs, credentials, and cookie of a [Mercure](https://mercure.rocks) hub.
///
/// [`Mercure::default`] and [`Mercure::new`] don't read the environment, and the default secret
/// is empty. When the default connection is a Mercure connection, the application refuses to
/// start unless the connection meets these conditions:
///
/// - Its URLs are HTTP or HTTPS URLs without credentials, a query, or a fragment.
/// - Its secrets are at least as long as the algorithm requires: 32 bytes for `HS256`.
/// - Its cookie name starts with `__Secure-` or `__Host-` only when browsers reach the hub over
///   HTTPS.
/// - Its durations are nonzero.
///
/// The `Debug` output never includes the secrets.
#[derive(Clone)]
pub struct Mercure {
    /// The hub URL that the application publishes to. The default is
    /// `http://localhost:3000/.well-known/mercure`.
    pub url: String,
    /// The hub URL that browsers subscribe to, when it differs from `url`, such as a public
    /// domain in front of an internal one.
    pub public_url: Option<String>,
    /// The secret that signs publish and subscribe tokens, unless a side has its own.
    pub secret: String,
    /// The secret that signs publish tokens instead of `secret`.
    pub publish_secret: Option<String>,
    /// The secret that signs subscriber cookies instead of `secret`.
    pub subscribe_secret: Option<String>,
    /// The algorithm that signs both kinds of tokens.
    pub algorithm: MercureAlgorithm,
    /// The tokens' `iss` claim, which the hub must list as a trusted issuer. `None` uses
    /// `app.url`.
    pub issuer: Option<String>,
    /// The tokens' `aud` claim, for a hub that pins its `resource_identifier`. `None` uses what the
    /// hub derives from each request: the origin of the URL a token is sent to, `url` for
    /// publishing or the public URL for the cookie, followed by `/.well-known/mercure`.
    pub audience: Option<String>,
    /// How long a subscriber cookie and its token last. The default is five minutes, and Echo
    /// renews the cookie before it expires.
    pub subscribe_expiration: ExactDuration,
    /// The prefix of every topic. The default, `https://laravel.alt/echo/`, keeps the topics
    /// apart from other publishers' on a shared hub. Change it when several applications share a
    /// hub and its secret.
    pub topic_prefix: String,
    /// Whether subscribers may send client events, which Echo calls whispers, to each other
    /// through the hub. The default is `true`. Browsers publish whispers with their cookie, signed
    /// with the subscribe secret, so the hub's publisher keys must accept that secret too.
    pub client_events: bool,
    /// The name of the subscriber cookie, which the hub must read. `None` uses
    /// `__Secure-mercure_access_token` when browsers reach the hub over HTTPS, and
    /// `mercure_access_token` otherwise.
    pub cookie_name: Option<String>,
    /// How long each publish request may take. The default is ten seconds.
    pub timeout: ExactDuration,
}

impl Default for Mercure {
    fn default() -> Self {
        Self::new("")
    }
}

impl fmt::Debug for Mercure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mercure")
            .field("url", &self.url)
            .field("public_url", &self.public_url)
            .field("secret", &"[redacted]")
            .field("publish_secret", &self.publish_secret.as_ref().map(|_| "[redacted]"))
            .field(
                "subscribe_secret",
                &self.subscribe_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("algorithm", &self.algorithm)
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("subscribe_expiration", &self.subscribe_expiration)
            .field("topic_prefix", &self.topic_prefix)
            .field("client_events", &self.client_events)
            .field("cookie_name", &self.cookie_name)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Mercure {
    /// Returns a connection that signs its tokens with `secret` and publishes to
    /// `http://localhost:3000/.well-known/mercure`.
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            url: "http://localhost:3000/.well-known/mercure".into(),
            public_url: None,
            secret: secret.into(),
            publish_secret: None,
            subscribe_secret: None,
            algorithm: MercureAlgorithm::Hs256,
            issuer: None,
            audience: None,
            subscribe_expiration: Duration::from_secs(5 * 60).into(),
            topic_prefix: "https://laravel.alt/echo/".into(),
            client_events: true,
            cookie_name: None,
            timeout: Duration::from_secs(10).into(),
        }
    }

    /// Reads the connection from `MERCURE_URL`, `MERCURE_PUBLIC_URL`, and `MERCURE_JWT_SECRET`.
    pub fn from_env(env: &Env) -> Self {
        let mut settings = Self::new(env.get::<String>("MERCURE_JWT_SECRET").unwrap_or_default());
        if let Some(url) = env.get::<String>("MERCURE_URL") {
            settings.url = url;
        }
        settings.public_url = env.get("MERCURE_PUBLIC_URL");

        settings
    }

    /// Sets the hub URL that the application publishes to.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();

        self
    }

    /// Sets the hub URL that browsers subscribe to.
    #[must_use]
    pub fn public_url(mut self, url: impl Into<String>) -> Self {
        self.public_url = Some(url.into());

        self
    }

    /// The hub URL that browsers subscribe to.
    pub fn subscribe_url(&self) -> &str {
        self.public_url.as_deref().unwrap_or(&self.url)
    }

    /// The name of the subscriber cookie.
    pub fn cookie(&self) -> &str {
        match &self.cookie_name {
            Some(name) => name,
            None if self.subscribe_url().starts_with("https://") => "__Secure-mercure_access_token",
            None => "mercure_access_token",
        }
    }

    /// The secret that signs publish tokens.
    pub fn publish_key(&self) -> &str {
        self.publish_secret.as_deref().unwrap_or(&self.secret)
    }

    /// The secret that signs subscriber cookies.
    pub fn subscribe_key(&self) -> &str {
        self.subscribe_secret.as_deref().unwrap_or(&self.secret)
    }

    fn validate(&self) -> Result<(), String> {
        validate_hub_url(&self.url, "url")?;
        let public_url = validate_hub_url(self.subscribe_url(), "public URL")?;

        for (side, secret) in [("publish", self.publish_key()), ("subscribe", self.subscribe_key())] {
            let minimum = self.algorithm.min_secret_len();
            if secret.len() < minimum {
                return Err(format!(
                    "Mercure requires a {side} secret of at least {minimum} bytes to sign {} tokens",
                    self.algorithm.name()
                ));
            }
        }

        // Other token characters are percent-encoded on the wire, so the hub wouldn't find the cookie.
        let cookie = self.cookie();
        if cookie.is_empty()
            || !cookie
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        {
            return Err("Mercure requires a cookie name made of ASCII letters, digits, `-`, `_`, or `.`".into());
        }
        if cookie.starts_with("__Host-") {
            return Err(format!(
                "the Mercure `{cookie}` cookie can't use the `__Host-` prefix, since it's scoped to the hub's path"
            ));
        }
        if cookie.starts_with("__Secure-") && public_url.scheme() != "https" {
            return Err(format!(
                "the Mercure `{cookie}` cookie requires an HTTPS public URL; use HTTPS, or a cookie name without the `__Secure-` prefix"
            ));
        }

        if self.topic_prefix.is_empty() {
            return Err("Mercure requires a topic prefix".into());
        }

        for (name, duration) in [
            ("subscribe expiration", self.subscribe_expiration),
            ("request timeout", self.timeout),
        ] {
            if duration.is_zero() || std::time::Instant::now().checked_add(*duration).is_none() {
                return Err(format!("Mercure requires a finite, nonzero {name}"));
            }
        }
        // Tokens count in whole seconds, so a shorter lifetime would expire when issued.
        if self.subscribe_expiration.as_secs() == 0 {
            return Err("Mercure requires a subscribe expiration of at least one second".into());
        }

        Ok(())
    }
}

fn validate_hub_url(url: &str, name: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(url).map_err(|_| format!("Mercure requires a valid HTTP or HTTPS hub {name}"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!(
            "the Mercure hub {name} must be an HTTP or HTTPS URL without credentials, query, or fragment"
        ));
    }

    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_broadcast_and_reverb_environment_settings() {
        let env = Env::from_iter([
            ("BROADCAST_CONNECTION", "reverb"),
            ("BROADCAST_QUEUE_CONNECTION", "redis"),
            ("BROADCAST_QUEUE", "broadcasts"),
            ("REVERB_APP_ID", "app-1"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "secret"),
            ("REVERB_HOST", "::1"),
            ("REVERB_PORT", "8443"),
            ("REVERB_SCHEME", "https"),
        ]);
        let broadcasting = Broadcasting::from_env(&env);
        let ConnectionConfig::Reverb(settings) = &broadcasting.connections["reverb"] else {
            panic!("expected Reverb settings");
        };

        assert_eq!(broadcasting.default, "reverb");
        assert_eq!(broadcasting.queue_connection.as_deref(), Some("redis"));
        assert_eq!(broadcasting.queue.as_deref(), Some("broadcasts"));
        assert_eq!(settings.app_id, "app-1");
        assert_eq!(settings.key, "key");
        assert_eq!(settings.secret, "secret");
        assert_eq!(settings.endpoint, "https://[::1]:8443");
        assert!(validate(settings).is_ok());
    }

    #[test]
    fn rejects_unsafe_endpoints_and_app_ids_without_exposing_them() {
        for endpoint in [
            "ftp://localhost",
            "https://key:secret@localhost",
            "https://localhost/path",
            "https://localhost?secret=value",
            "https://localhost#secret",
        ] {
            let settings = Reverb::new("app", "key", "secret").endpoint(endpoint);
            let error = validate(&settings).unwrap_err();
            assert!(!error.contains(endpoint));
        }

        for app_id in ["", "../app", "app/id", "app?query", "äpp"] {
            assert!(validate(&Reverb::new(app_id, "key", "secret")).is_err());
        }

        let mut settings = Reverb::new("app", "key", "secret");
        settings.timeout = Duration::ZERO.into();
        assert!(validate(&settings).is_err());
    }

    const SECRET: &str = "a-mercure-secret-of-at-least-32-bytes";

    #[test]
    fn reads_mercure_environment_settings() {
        let env = Env::from_iter([
            ("BROADCAST_CONNECTION", "mercure"),
            ("MERCURE_URL", "http://mercure/.well-known/mercure"),
            ("MERCURE_PUBLIC_URL", "https://example.com/.well-known/mercure"),
            ("MERCURE_JWT_SECRET", SECRET),
        ]);
        let broadcasting = Broadcasting::from_env(&env);
        let ConnectionConfig::Mercure(settings) = &broadcasting.connections["mercure"] else {
            panic!("expected Mercure settings");
        };

        assert_eq!(settings.url, "http://mercure/.well-known/mercure");
        assert_eq!(settings.subscribe_url(), "https://example.com/.well-known/mercure");
        assert_eq!(settings.publish_key(), SECRET);
        assert_eq!(settings.subscribe_key(), SECRET);
        assert_eq!(settings.cookie(), "__Secure-mercure_access_token");
        assert!(broadcasting.connection("mercure").is_ok());
    }

    #[test]
    fn mercure_cookie_name_follows_the_public_scheme() {
        assert_eq!(Mercure::new(SECRET).cookie(), "mercure_access_token");

        let mut settings = Mercure::new(SECRET);
        settings.cookie_name = Some("__Secure-mercure".into());
        let error = settings.validate().unwrap_err();
        assert!(error.contains("HTTPS public URL"), "{error}");

        assert!(
            settings
                .public_url("https://example.com/.well-known/mercure")
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn rejects_invalid_mercure_settings() {
        assert!(Mercure::new("short").validate().unwrap_err().contains("32 bytes"));

        let mut settings = Mercure::new(SECRET);
        settings.algorithm = MercureAlgorithm::Hs512;
        assert!(settings.validate().unwrap_err().contains("64 bytes"));

        for url in [
            "ftp://localhost/.well-known/mercure",
            "https://user:pass@localhost/.well-known/mercure",
            "https://localhost/.well-known/mercure?jwt=secret",
        ] {
            assert!(Mercure::new(SECRET).url(url).validate().is_err());
            assert!(Mercure::new(SECRET).public_url(url).validate().is_err());
        }

        let mut settings = Mercure::new(SECRET);
        settings.subscribe_expiration = Duration::ZERO.into();
        assert!(settings.validate().is_err());
        settings.subscribe_expiration = Duration::from_millis(500).into();
        assert!(settings.validate().unwrap_err().contains("one second"));

        for name in ["", "mercure%token", "mercure#token", "__Host-mercure"] {
            let mut settings = Mercure::new(SECRET).public_url("https://example.com/.well-known/mercure");
            settings.cookie_name = Some(name.into());
            assert!(settings.validate().is_err(), "{name}");
        }
    }

    #[test]
    fn mercure_debug_redacts_secrets() {
        let mut settings = Mercure::new("unique-shared-secret-of-32-bytes-at-least");
        settings.publish_secret = Some("unique-publish-secret".into());
        let debug = format!("{settings:?}");

        assert!(!debug.contains("unique-shared"));
        assert!(!debug.contains("unique-publish"));
    }

    #[test]
    fn debug_redacts_credentials_including_an_invalid_endpoint() {
        let settings = Reverb::new("unique-app", "unique-key", "unique-secret")
            .endpoint("https://unique-user:unique-password@localhost");
        let debug = format!("{settings:?}");

        for credential in [
            "unique-app",
            "unique-key",
            "unique-secret",
            "unique-user",
            "unique-password",
        ] {
            assert!(!debug.contains(credential));
        }
    }
}

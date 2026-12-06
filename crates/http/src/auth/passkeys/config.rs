use std::fmt;
use std::time::Duration;

use webauthn_rs::prelude::{Url, Webauthn, WebauthnBuilder};

use crate::error::{Result, fail};
use crate::rate_limit::Limit;

/// The relying party, origins, lifetimes, and limits used for passkey ceremonies.
#[derive(Clone)]
pub struct PasskeyConfig {
    pub(super) rp_id: String,
    pub(super) rp_name: String,
    pub(super) origins: Vec<Url>,
    user_handle_secret: ArcSecret,
    pub(super) timeout: Duration,
    pub(super) recent_authentication: Duration,
    pub(super) authentication_limit: Limit,
    pub(super) registration_limit: Limit,
    pub(super) cache_store: Option<String>,
}

#[derive(Clone)]
struct ArcSecret(std::sync::Arc<[u8]>);

impl PasskeyConfig {
    /// Creates configuration for one browser origin.
    ///
    /// `rp_id` is normally the origin's host. The user-handle secret must remain stable: changing it
    /// prevents existing discoverable credentials from identifying their users.
    ///
    /// # Errors
    ///
    /// Fails when the origin, RP ID, or secret is invalid.
    pub fn new(
        rp_id: impl Into<String>,
        rp_name: impl Into<String>,
        origin: &str,
        user_handle_secret: impl AsRef<[u8]>,
    ) -> Result<Self> {
        let origin = Url::parse(origin).map_err(|_| fail("the passkey origin is not a valid URL"))?;
        let secret = user_handle_secret.as_ref();
        if secret.len() < 32 {
            return Err(fail("the passkey user-handle secret must contain at least 32 bytes"));
        }

        let config = Self {
            rp_id: rp_id.into(),
            rp_name: rp_name.into(),
            origins: vec![origin],
            user_handle_secret: ArcSecret(std::sync::Arc::from(secret)),
            timeout: Duration::from_secs(300),
            recent_authentication: Duration::from_secs(15 * 60),
            authentication_limit: Limit::per_minute(10),
            registration_limit: Limit::per_minute(5),
            cache_store: None,
        };
        config.webauthn()?;

        Ok(config)
    }

    /// Allows another exact browser origin.
    ///
    /// # Errors
    ///
    /// Fails when the origin is invalid or incompatible with the RP ID.
    pub fn allow_origin(mut self, origin: &str) -> Result<Self> {
        let origin = Url::parse(origin).map_err(|_| fail("the passkey origin is not a valid URL"))?;
        self.origins.push(origin);
        self.webauthn()?;
        Ok(self)
    }

    /// Sets how long a browser may take to finish a ceremony.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets how recently a user must have authenticated to register or revoke a credential.
    #[must_use]
    pub fn recent_authentication(mut self, lifetime: Duration) -> Self {
        self.recent_authentication = lifetime;
        self
    }

    /// Sets the authentication and identity-confirmation rate limit.
    #[must_use]
    pub fn authentication_limit(mut self, limit: Limit) -> Self {
        self.authentication_limit = limit;
        self
    }

    /// Sets the registration and credential-management rate limit.
    #[must_use]
    pub fn registration_limit(mut self, limit: Limit) -> Self {
        self.registration_limit = limit;
        self
    }

    /// Stores ceremonies in this named cache store instead of the default store.
    #[must_use]
    pub fn cache_store(mut self, store: impl Into<String>) -> Self {
        self.cache_store = Some(store.into());
        self
    }

    pub(super) fn webauthn(&self) -> Result<Webauthn> {
        let Some((first, rest)) = self.origins.split_first() else {
            return Err(fail("passkeys need at least one allowed origin"));
        };
        for origin in &self.origins {
            validate_origin(&self.rp_id, origin)?;
        }
        let mut builder = WebauthnBuilder::new(&self.rp_id, first)
            .map_err(|_| fail("the passkey RP ID is incompatible with its allowed origin"))?
            .rp_name(&self.rp_name)
            .timeout(self.timeout);
        for origin in rest {
            builder = builder.append_allowed_origin(origin);
        }
        builder
            .build()
            .map_err(|_| fail("the passkey relying-party configuration is invalid"))
    }

    pub(super) fn secret(&self) -> &[u8] {
        &self.user_handle_secret.0
    }
}

fn validate_origin(rp_id: &str, origin: &Url) -> Result<()> {
    let localhost = origin.domain() == Some("localhost");
    if origin.scheme() != "https" && !(localhost && origin.scheme() == "http") {
        return Err(fail(
            "passkey origins must use HTTPS, except for http://localhost development",
        ));
    }
    if !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(fail(
            "a passkey origin may not contain credentials, a path, a query, or a fragment",
        ));
    }
    WebauthnBuilder::new(rp_id, origin)
        .map(|_| ())
        .map_err(|_| fail("the passkey RP ID is incompatible with an allowed origin"))
}

impl fmt::Debug for PasskeyConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PasskeyConfig")
            .field("rp_id", &self.rp_id)
            .field("rp_name", &self.rp_name)
            .field("origins", &self.origins)
            .field("user_handle_secret", &"[REDACTED]")
            .field("timeout", &self.timeout)
            .field("recent_authentication", &self.recent_authentication)
            .field("authentication_limit", &self.authentication_limit)
            .field("registration_limit", &self.registration_limit)
            .field("cache_store", &self.cache_store)
            .finish()
    }
}

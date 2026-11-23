//! The `social` configuration section, which holds the OAuth credentials that
//! [social login](crate::auth::social) uses for each provider.

use std::fmt;

use super::Env;

/// Each social login provider's OAuth client, and the Microsoft tenant that users log in through.
///
/// | Field | Variables | Default |
/// | --- | --- | --- |
/// | `google` | `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`, `GOOGLE_REDIRECT_URI` | None |
/// | `github` | `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `GITHUB_REDIRECT_URI` | None |
/// | `microsoft` | `MICROSOFT_CLIENT_ID`, `MICROSOFT_CLIENT_SECRET`, `MICROSOFT_REDIRECT_URI` | None |
/// | `microsoft_tenant` | `MICROSOFT_TENANT` | `common` |
///
/// A provider is configured only when both its client ID and its client secret are set. The
/// `Debug` output never includes a secret.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::social::Social;
///
/// let social = Social::from_env(&Env::from_iter([
///     ("GITHUB_CLIENT_ID", "Iv1.8a61f9b3a7aba766"),
///     ("GITHUB_CLIENT_SECRET", "secret"),
/// ]));
///
/// assert_eq!(social.github.unwrap().client_id, "Iv1.8a61f9b3a7aba766");
/// assert!(social.google.is_none());
/// assert_eq!(social.microsoft_tenant, "common");
/// ```
#[derive(Debug, Clone)]
pub struct Social {
    /// Google's OAuth client.
    pub google: Option<Credentials>,
    /// GitHub's OAuth app client.
    pub github: Option<Credentials>,
    /// Microsoft's app registration client.
    pub microsoft: Option<Credentials>,
    /// The Microsoft tenant that users log in through. Use `common` for work and personal
    /// accounts, `organizations` for work accounts, `consumers` for personal accounts, or a
    /// tenant's ID or domain.
    pub microsoft_tenant: String,
}

impl Default for Social {
    fn default() -> Self {
        Self {
            google: None,
            github: None,
            microsoft: None,
            microsoft_tenant: "common".to_owned(),
        }
    }
}

impl Social {
    /// Reads the section from the environment, starting from its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            google: Credentials::from_env(env, "GOOGLE"),
            github: Credentials::from_env(env, "GITHUB"),
            microsoft: Credentials::from_env(env, "MICROSOFT"),
            microsoft_tenant: env.get("MICROSOFT_TENANT").unwrap_or_else(|| "common".to_owned()),
        }
    }
}

/// One provider's OAuth client.
#[derive(Clone)]
pub struct Credentials {
    /// The client ID, read from `{PROVIDER}_CLIENT_ID`.
    pub client_id: String,
    /// The client secret, read from `{PROVIDER}_CLIENT_SECRET`. The `Debug` output never includes
    /// it.
    pub client_secret: String,
    /// The callback URL registered with the provider, read from `{PROVIDER}_REDIRECT_URI`. A path,
    /// such as `/login/google/callback`, is relative to the application's URL. When it's `None`,
    /// the callback URL is `/auth/{provider}/callback`.
    pub redirect: Option<String>,
}

impl Credentials {
    fn from_env(env: &Env, prefix: &str) -> Option<Self> {
        Some(Self {
            client_id: env.get(&format!("{prefix}_CLIENT_ID"))?,
            client_secret: env.get(&format!("{prefix}_CLIENT_SECRET"))?,
            redirect: env.get(&format!("{prefix}_REDIRECT_URI")),
        })
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("redirect", &self.redirect)
            .finish()
    }
}

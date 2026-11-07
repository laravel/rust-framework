//! The `nightwatch` configuration section. Needs the `nightwatch` feature.

use std::fmt;
use std::str::FromStr;

use super::Env;

/// Reporting to [Laravel Nightwatch](https://nightwatch.laravel.com), read from the environment by
/// [`Nightwatch::from_env`].
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `token` | `NIGHTWATCH_TOKEN` | None |
/// | `deployment` | `NIGHTWATCH_DEPLOY`, or else `LARAVEL_CLOUD_DEPLOY_UUID` | Empty |
/// | `server` | `NIGHTWATCH_SERVER`, or else the host's name | Empty |
/// | `sampling` | `NIGHTWATCH_REQUEST_SAMPLE_RATE`, `NIGHTWATCH_COMMAND_SAMPLE_RATE`, `NIGHTWATCH_EXCEPTION_SAMPLE_RATE` | `1.0` each |
/// | `ingest_uri` | `NIGHTWATCH_INGEST_URI` | `127.0.0.1:2407` |
///
/// The application reports only when it has a token. Debug output never includes the token.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::nightwatch::Nightwatch;
///
/// let nightwatch = Nightwatch::from_env(&Env::from_iter([
///     ("NIGHTWATCH_TOKEN", "secret"),
///     ("NIGHTWATCH_REQUEST_SAMPLE_RATE", "0.1"),
/// ]));
///
/// assert_eq!(nightwatch.sampling.requests, 0.1);
/// ```
#[derive(Clone, PartialEq)]
pub struct Nightwatch {
    /// The environment's token, from the application's settings in Nightwatch. The agent needs
    /// the same token.
    pub token: Option<String>,
    /// The deployment that records belong to, such as a commit or release.
    pub deployment: String,
    /// The name of the server that records come from.
    pub server: String,
    /// How many of each kind of execution to report.
    pub sampling: Sampling,
    /// The agent's address.
    pub ingest_uri: String,
}

/// How many of each kind of execution to report, from `0.0` (none) to `1.0` (all).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    /// HTTP requests.
    pub requests: f64,
    /// Console commands.
    pub commands: f64,
    /// Executions that a failure was reported in and that weren't sampled already.
    pub exceptions: f64,
}

impl Default for Nightwatch {
    fn default() -> Self {
        Self {
            token: None,
            deployment: String::new(),
            server: String::new(),
            sampling: Sampling::default(),
            ingest_uri: "127.0.0.1:2407".to_owned(),
        }
    }
}

impl Default for Sampling {
    fn default() -> Self {
        Self {
            requests: 1.0,
            commands: 1.0,
            exceptions: 1.0,
        }
    }
}

impl Nightwatch {
    /// Reads the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();
        let rate = |key, default| env.get::<Rate>(key).map_or(default, |rate| rate.0);

        Self {
            token: env.get("NIGHTWATCH_TOKEN"),
            deployment: env
                .get("NIGHTWATCH_DEPLOY")
                .or_else(|| env.get("LARAVEL_CLOUD_DEPLOY_UUID"))
                .unwrap_or_default(),
            server: env
                .get("NIGHTWATCH_SERVER")
                .unwrap_or_else(|| gethostname::gethostname().to_string_lossy().into_owned()),
            sampling: Sampling {
                requests: rate("NIGHTWATCH_REQUEST_SAMPLE_RATE", default.sampling.requests),
                commands: rate("NIGHTWATCH_COMMAND_SAMPLE_RATE", default.sampling.commands),
                exceptions: rate("NIGHTWATCH_EXCEPTION_SAMPLE_RATE", default.sampling.exceptions),
            },
            ingest_uri: env.get("NIGHTWATCH_INGEST_URI").unwrap_or(default.ingest_uri),
        }
    }
}

impl fmt::Debug for Nightwatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nightwatch")
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("deployment", &self.deployment)
            .field("server", &self.server)
            .field("sampling", &self.sampling)
            .field("ingest_uri", &self.ingest_uri)
            .finish()
    }
}

/// A sample rate, from `0.0` to `1.0`.
struct Rate(f64);

impl FromStr for Rate {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.parse::<f64>() {
            Ok(rate) if (0.0..=1.0).contains(&rate) => Ok(Self(rate)),
            _ => Err("a sample rate is from 0.0 to 1.0"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_rates_outside_zero_to_one_are_invalid() {
        let env = Env::from_iter([("NIGHTWATCH_REQUEST_SAMPLE_RATE", "2")]);

        assert_eq!(Nightwatch::from_env(&env).sampling.requests, 1.0);
        assert!(env.validate().is_err());
    }

    #[test]
    fn the_token_is_never_printed() {
        let nightwatch = Nightwatch::from_env(&Env::from_iter([("NIGHTWATCH_TOKEN", "secret")]));

        assert!(!format!("{nightwatch:?}").contains("secret"));
    }
}

//! The `health` configuration section.

use super::Section;
use crate::time::ExactDuration;

/// Health checks, read from the environment by [`Health::from_env`].
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::health::Health;
///
/// let health = Health::from_env(&Env::from_iter([("HEALTH_TIMEOUT", "5")]));
/// assert_eq!(health.timeout, std::time::Duration::from_secs(5));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Health {
    /// How long a [health check](crate::health) may run before it fails, from `HEALTH_TIMEOUT` in seconds.
    #[env("HEALTH_TIMEOUT", seconds, default = 2)]
    pub timeout: ExactDuration,
}

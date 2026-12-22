//! The `cloud` configuration section, which [Laravel Cloud](https://cloud.laravel.com) sets.

use std::str::FromStr;

use serde::Deserialize;

use super::Section;

/// Where the application sends Laravel Cloud its log lines and events, and how Laravel Cloud
/// monitors its errors.
///
/// Laravel Cloud sets these variables, so an application doesn't set them itself.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `socket` | `LARAVEL_CLOUD_LOG_SOCKET` | `unix:///tmp/cloud-init.sock` |
/// | `error_monitoring` | `LARAVEL_CLOUD_ERROR_MONITORING` | `None` |
///
/// The [`laravel-cloud-socket`](super::logging::LogChannel::laravel_cloud_socket) log channel
/// writes JSON log lines to this socket.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Cloud {
    /// The socket where Laravel Cloud receives log lines and events, such as
    /// `unix:///tmp/cloud-init.sock` or `tcp://127.0.0.1:9000`.
    #[env("LARAVEL_CLOUD_LOG_SOCKET", default = "unix:///tmp/cloud-init.sock")]
    pub socket: String,
    /// Laravel Cloud's error monitoring settings, or `None` while monitoring is off. While it's on,
    /// server errors and panics record their stack traces even when `APP_DEBUG` is off.
    #[env("LARAVEL_CLOUD_ERROR_MONITORING")]
    pub error_monitoring: Option<ErrorMonitoring>,
}

/// The error monitoring settings that Laravel Cloud sets as JSON in
/// `LARAVEL_CLOUD_ERROR_MONITORING`.
///
/// A setting the JSON leaves out takes its default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ErrorMonitoring {
    /// Whether Laravel stops reporting an error once its report reaches Laravel Cloud. The
    /// application's reporters run first either way; stopping means the error isn't also logged.
    /// Defaults to `true`.
    pub stop: bool,
    /// The request headers that reports redact. Defaults to `Authorization`, `Cookie`,
    /// `Proxy-Authorization`, `X-CSRF-TOKEN`, and `X-XSRF-TOKEN`.
    pub redact_headers: Vec<String>,
}

impl Default for ErrorMonitoring {
    fn default() -> Self {
        Self {
            stop: true,
            redact_headers: [
                "Authorization",
                "Cookie",
                "Proxy-Authorization",
                "X-CSRF-TOKEN",
                "X-XSRF-TOKEN",
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }
}

impl FromStr for ErrorMonitoring {
    type Err = serde_json::Error;

    fn from_str(json: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;

    #[test]
    fn socket_defaults_and_reads_from_the_environment() {
        assert_eq!(Cloud::from_env(&Env::default()).socket, "unix:///tmp/cloud-init.sock");

        let env = Env::from_iter([("LARAVEL_CLOUD_LOG_SOCKET", "tcp://127.0.0.1:9000")]);
        assert_eq!(Cloud::from_env(&env).socket, "tcp://127.0.0.1:9000");
    }

    #[test]
    fn error_monitoring_is_off_unless_laravel_cloud_sets_its_settings() {
        assert_eq!(Cloud::from_env(&Env::default()).error_monitoring, None);

        let env = Env::from_iter([(
            "LARAVEL_CLOUD_ERROR_MONITORING",
            r#"{"stop":false,"capture_request_payload":true}"#,
        )]);
        assert_eq!(
            Cloud::from_env(&env).error_monitoring,
            Some(ErrorMonitoring {
                stop: false,
                ..ErrorMonitoring::default()
            })
        );
        env.validate().unwrap();
    }
}

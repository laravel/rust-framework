//! The `server` configuration section.

use std::time::Duration;

use super::Env;

/// Serving the application.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `host` | `SERVER_HOST` | `127.0.0.1` |
/// | `port` | `SERVER_PORT` | `8000` |
/// | `shutdown_timeout` | `SERVER_SHUTDOWN_TIMEOUT`, in seconds | 20 seconds |
/// | `max_file_uploads` | `SERVER_MAX_FILE_UPLOADS` | `20` |
/// | `max_input_vars` | `SERVER_MAX_INPUT_VARS` | `1000` |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The address to listen on: `0.0.0.0` listens on every interface, as a
    /// container needs.
    pub host: String,
    /// The port to listen on.
    pub port: u16,
    /// How long requests in progress may take to finish when the server is
    /// told to stop. Keep it under your platform's own limit, such as
    /// Kubernetes' 30 second grace period.
    pub shutdown_timeout: Duration,
    /// How many files one request may upload.
    /// The body limit caps their size, but not how many there are, and each
    /// is a temporary file. A request with more is a `413`.
    pub max_file_uploads: usize,
    /// How many fields, other than files, one form may send, as a
    /// URL-encoded or multipart body. A request with more is a `413`.
    pub max_input_vars: usize,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 8000,
            shutdown_timeout: Duration::from_secs(20),
            max_file_uploads: 20,
            max_input_vars: 1000,
        }
    }
}

impl Server {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            host: env.get("SERVER_HOST").unwrap_or(default.host),
            port: env.get("SERVER_PORT").unwrap_or(default.port),
            shutdown_timeout: env
                .get("SERVER_SHUTDOWN_TIMEOUT")
                .map_or(default.shutdown_timeout, Duration::from_secs),
            max_file_uploads: env.get("SERVER_MAX_FILE_UPLOADS").unwrap_or(default.max_file_uploads),
            max_input_vars: env.get("SERVER_MAX_INPUT_VARS").unwrap_or(default.max_input_vars),
        }
    }
}

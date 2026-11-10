//! The `server` configuration section.

use std::num::NonZeroU16;

use super::{Env, Section};
use crate::time::ExactDuration;

/// Serving the application, read from the environment by [`Server::from_env`].
///
/// On [Laravel Cloud](https://cloud.laravel.com), whose pods are IPv6-only, the
/// server listens on `::` and Cloud's `PORT` unless `SERVER_HOST` or
/// `SERVER_PORT` say otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Server {
    /// The address to listen on. `0.0.0.0` listens on every interface, as a
    /// container needs. On Laravel Cloud, the default is `::`.
    #[env(with = host_from_env, default = "127.0.0.1")]
    pub host: String,
    /// The port to listen on. On Laravel Cloud, the default is `PORT`.
    #[env(with = port_from_env, default = 8000)]
    pub port: u16,
    /// How long requests in progress may take to finish when the server is
    /// told to stop. Keep it under your platform's own limit, such as
    /// Kubernetes' 30 second grace period.
    #[env("SERVER_SHUTDOWN_TIMEOUT", seconds, default = 20)]
    pub shutdown_timeout: ExactDuration,
    /// How long the server keeps accepting requests after it is told to stop, while its
    /// [readiness check](crate::routing::Routing::ready) answers `503`, so load balancers stop
    /// sending it requests before it closes its listener. Keep it plus the shutdown timeout under
    /// your platform's grace period.
    #[env("SERVER_SHUTDOWN_DELAY", seconds, default = 0)]
    pub shutdown_delay: ExactDuration,
    /// How many files one request may upload. The body limit caps the files'
    /// size but not their number, and each upload is written to a temporary
    /// file. A request with more fails with a `413`.
    #[env("SERVER_MAX_FILE_UPLOADS", default = 20)]
    pub max_file_uploads: usize,
    /// How many fields, other than files, one form may send, as a
    /// URL-encoded or multipart body. A request with more fails with a `413`.
    #[env("SERVER_MAX_INPUT_VARS", default = 1000)]
    pub max_input_vars: usize,
}

fn host_from_env(env: &Env) -> Option<String> {
    env.get("SERVER_HOST")
        .or_else(|| is_laravel_cloud(env).then(|| "::".to_owned()))
}

fn port_from_env(env: &Env) -> Option<u16> {
    if !is_laravel_cloud(env) || env.get::<String>("SERVER_PORT").is_some() {
        return env.get("SERVER_PORT");
    }

    // An invalid `PORT` is Cloud's to set, not the application's, so it keeps the default...
    env.get::<String>("PORT")?
        .parse::<NonZeroU16>()
        .ok()
        .map(NonZeroU16::get)
}

fn is_laravel_cloud(env: &Env) -> bool {
    env.get("LARAVEL_CLOUD").unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv6Addr, SocketAddr, ToSocketAddrs};

    use rstest::rstest;

    use super::*;

    fn server(vars: &[(&str, &str)]) -> (Server, Env) {
        let env = Env::from_iter(vars.iter().copied());

        (Server::from_env(&env), env)
    }

    #[rstest]
    #[case::cloud_with_port(&[("LARAVEL_CLOUD", "1"), ("PORT", "8080")], "::", 8080)]
    #[case::cloud_without_port(&[("LARAVEL_CLOUD", "1")], "::", 8000)]
    #[case::cloud_with_invalid_port(&[("LARAVEL_CLOUD", "true"), ("PORT", "http")], "::", 8000)]
    #[case::cloud_with_port_zero(&[("LARAVEL_CLOUD", "1"), ("PORT", "0")], "::", 8000)]
    #[case::cloud_with_explicit_host(
        &[("LARAVEL_CLOUD", "1"), ("PORT", "8080"), ("SERVER_HOST", "0.0.0.0")],
        "0.0.0.0",
        8080
    )]
    #[case::cloud_with_explicit_port(
        &[("LARAVEL_CLOUD", "1"), ("PORT", "8080"), ("SERVER_PORT", "9000")],
        "::",
        9000
    )]
    #[case::cloud_with_both_explicit(
        &[("LARAVEL_CLOUD", "1"), ("PORT", "8080"), ("SERVER_HOST", "127.0.0.1"), ("SERVER_PORT", "9000")],
        "127.0.0.1",
        9000
    )]
    #[case::cloud_switched_off(&[("LARAVEL_CLOUD", "0"), ("PORT", "8080")], "127.0.0.1", 8000)]
    #[case::not_cloud(&[("PORT", "8080")], "127.0.0.1", 8000)]
    #[case::not_cloud_with_explicit(&[("SERVER_HOST", "0.0.0.0"), ("SERVER_PORT", "9000")], "0.0.0.0", 9000)]
    fn laravel_cloud_defaults_to_its_host_and_port(
        #[case] vars: &[(&str, &str)],
        #[case] host: &str,
        #[case] port: u16,
    ) {
        let (server, env) = server(vars);

        assert_eq!((server.host.as_str(), server.port), (host, port));
        assert!(env.validate().is_ok());
    }

    #[test]
    fn an_invalid_server_port_on_cloud_is_still_reported() {
        let (server, env) = server(&[("LARAVEL_CLOUD", "1"), ("PORT", "8080"), ("SERVER_PORT", "eighty")]);

        assert_eq!(server.port, 8000);
        assert!(env.validate().is_err());
    }

    #[test]
    fn the_cloud_host_is_every_ipv6_address() {
        let (server, _) = server(&[("LARAVEL_CLOUD", "1"), ("PORT", "8080")]);
        let addresses: Vec<SocketAddr> = (server.host.as_str(), server.port).to_socket_addrs().unwrap().collect();

        assert_eq!(addresses, [SocketAddr::from((Ipv6Addr::UNSPECIFIED, 8080))]);
    }
}

//! Host validation.

use super::{Middleware, Next};
use crate::config::app::Environment;
use crate::error::Result;
use crate::http::{Request, Response};

/// Rejects requests for hosts the application isn't served at, with a
/// `400 Bad Request`.
///
/// Laravel Omega builds absolute URLs, such as those in a password reset email,
/// from the host a request was made to. Without this check, a request with
/// a forged `Host` header could make those links point at another site.
///
/// By default, it trusts the host in `APP_URL` and its subdomains.
/// It doesn't check anything in the `local` and `testing`
/// environments, so the application can be reached however is convenient.
///
/// ```
/// use laravel::http::middleware::MiddlewareConfig;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.trust_hosts(["example.com", "*.example.com"]);
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct TrustHosts {
    hosts: Hosts,
}

#[derive(Debug, Clone, Default)]
enum Hosts {
    /// The host in `APP_URL`, and its subdomains.
    #[default]
    AppUrl,
    /// Hosts such as `example.com`, or `*.example.com` for its subdomains.
    Only(Vec<String>),
    Any,
}

impl TrustHosts {
    /// Trust the host in `APP_URL`, and its subdomains: the default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Trust these hosts only: names such as `example.com`, or
    /// `*.example.com` for every subdomain of it. `*` trusts any host.
    pub fn only<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let hosts: Vec<String> = hosts.into_iter().map(Into::into).collect();

        if hosts.iter().any(|host| host == "*") {
            return Self { hosts: Hosts::Any };
        }

        Self {
            hosts: Hosts::Only(hosts.into_iter().map(|host| host.to_ascii_lowercase()).collect()),
        }
    }

    fn trusts(&self, host: &str, app_url: &str) -> bool {
        match &self.hosts {
            Hosts::Any => true,
            Hosts::Only(hosts) => hosts.iter().any(|pattern| matches(pattern, host)),
            Hosts::AppUrl => {
                let app_host = host_of(app_url).to_ascii_lowercase();
                host == app_host || is_subdomain(host, &app_host)
            }
        }
    }
}

impl Middleware for TrustHosts {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let config = request.shared_config();
        let checks = !matches!(config.app.env, Environment::Local | Environment::Testing);
        let host = host_of(&request.root()).to_ascii_lowercase();

        if checks && !self.trusts(&host, &config.app.url) {
            crate::abort!(400, "The host `{host}` isn't trusted.");
        }

        Ok(next.run(request).await)
    }
}

/// Whether a host matches a pattern: exactly, or as a subdomain of a
/// `*.example.com` pattern.
fn matches(pattern: &str, host: &str) -> bool {
    pattern
        .strip_prefix("*.")
        .map_or_else(|| pattern == host, |parent| is_subdomain(host, parent))
}

/// Whether a host is a subdomain of another, such as `api.example.com` of
/// `example.com`.
fn is_subdomain(host: &str, parent: &str) -> bool {
    host.strip_suffix(parent)
        .and_then(|subdomain| subdomain.strip_suffix('.'))
        .is_some_and(|subdomain| !subdomain.is_empty())
}

/// The host of a URL or a request's root, without its scheme or port:
/// `https://example.com:8443` is `example.com`, and `http://[::1]:8000`
/// is `[::1]`.
pub fn host_of(url: &str) -> &str {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();

    authority.strip_prefix('[').map_or_else(
        || authority.split(':').next().unwrap_or_default(),
        |rest| {
            rest.split_once(']')
                .map_or(authority, |(ip, _)| &authority[..ip.len() + 2])
        },
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::exact("example.com", "example.com", true)]
    #[case::other("example.com", "evil.com", false)]
    #[case::subdomain("*.example.com", "app.example.com", true)]
    #[case::deep_subdomain("*.example.com", "a.b.example.com", true)]
    #[case::not_the_parent("*.example.com", "example.com", false)]
    #[case::not_a_lookalike("*.example.com", "evilexample.com", false)]
    fn hosts_match_patterns(#[case] pattern: &str, #[case] host: &str, #[case] expected: bool) {
        assert_eq!(matches(pattern, host), expected);
    }

    #[rstest]
    #[case::with_port("https://example.com:8443/path", "example.com")]
    #[case::without_scheme("example.com", "example.com")]
    #[case::ipv6("http://[::1]:8000", "[::1]")]
    fn hosts_are_found_in_urls(#[case] url: &str, #[case] host: &str) {
        assert_eq!(host_of(url), host);
    }

    #[test]
    fn listed_hosts_replace_the_app_urls() {
        let trust = TrustHosts::only(["Shop.test", "*.example.com"]);

        assert!(trust.trusts("shop.test", "https://app.test"));
        assert!(trust.trusts("api.example.com", "https://app.test"));
        assert!(!trust.trusts("example.com", "https://app.test"));
        assert!(!trust.trusts("app.test", "https://app.test"));
        assert!(TrustHosts::only(["*"]).trusts("anything.test", "https://app.test"));
    }

    #[rstest]
    #[case::subdomain("api.example.com", true)]
    #[case::nested("a.b.example.com", true)]
    #[case::bare_dot(".example.com", false)]
    #[case::suffix_only("evilexample.com", false)]
    #[case::itself("example.com", false)]
    fn wildcards_match_subdomains_only(#[case] host: &str, #[case] trusted: bool) {
        assert_eq!(matches("*.example.com", host), trusted);
    }

    #[test]
    fn the_app_url_trusts_its_host_and_subdomains() {
        let trust = TrustHosts::new();

        assert!(trust.trusts("example.com", "https://example.com"));
        assert!(trust.trusts("api.example.com", "https://example.com"));
        assert!(!trust.trusts("evil.com", "https://example.com"));
    }
}

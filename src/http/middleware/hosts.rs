//! Host validation.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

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
/// By default, it trusts the host in `APP_URL` and its subdomains. Like
/// PHP Laravel's, it doesn't check anything in the `local` and `testing`
/// environments, so the application can be reached however is convenient.
///
/// Rejecting a host logs a warning naming it and `APP_URL`, such as after
/// the application's domain changes, at most once a minute.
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
    warnings: Arc<Warnings>,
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
            return Self {
                hosts: Hosts::Any,
                ..Self::default()
            };
        }

        Self {
            hosts: Hosts::Only(hosts.into_iter().map(|host| host.to_ascii_lowercase()).collect()),
            ..Self::default()
        }
    }

    fn trusts(&self, host: &str, app_url: &str) -> bool {
        match &self.hosts {
            Hosts::Any => true,
            Hosts::Only(hosts) => hosts.iter().any(|pattern| matches(pattern, host)),
            Hosts::AppUrl => {
                let app_host = host_of(app_url).to_ascii_lowercase();
                matches(&app_host, host) || matches(&format!("*.{app_host}"), host)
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
            if let Some(suppressed) = self.warnings.take(Instant::now()) {
                warn(&host, &config.app.url, suppressed);
            }
            crate::abort!(400, "The host `{host}` isn't trusted.");
        }

        Ok(next.run(request).await)
    }
}

/// How often a rejected host is logged, so a flood of them can't flood the log.
const WARNING_INTERVAL: Duration = Duration::from_mins(1);

/// When a rejected host was last logged, and how many weren't since.
#[derive(Debug, Default)]
struct Warnings(Mutex<(Option<Instant>, u64)>);

impl Warnings {
    /// Whether to log a rejected host now, with how many weren't logged
    /// since the last one that was.
    fn take(&self, now: Instant) -> Option<u64> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (last, suppressed) = &mut *state;

        if last.is_some_and(|last| now.saturating_duration_since(last) < WARNING_INTERVAL) {
            *suppressed += 1;
            return None;
        }

        *last = Some(now);
        Some(std::mem::take(suppressed))
    }
}

fn warn(host: &str, app_url: &str, suppressed: u64) {
    let others = match suppressed {
        0 => String::new(),
        1 => " (and 1 other since the last warning)".to_owned(),
        count => format!(" (and {count} others since the last warning)"),
    };

    tracing::warn!(
        target: "laravel::http",
        host,
        app_url,
        suppressed,
        "Rejected a request for the untrusted host `{host}`{others}: APP_URL is `{app_url}`. \
         Set APP_URL to the URL the application is served at, or trust more hosts with `trust_hosts`."
    );
}

/// Whether a host matches a pattern: exactly, or as a subdomain of a
/// `*.example.com` pattern.
fn matches(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(parent) => host
            .strip_suffix(parent)
            .is_some_and(|sub| sub.ends_with('.') && sub.len() > 1),
        None => pattern == host,
    }
}

/// The host of a URL or a request's root, without its scheme or port:
/// `https://example.com:8443` is `example.com`, and `http://[::1]:8000`
/// is `[::1]`.
pub(crate) fn host_of(url: &str) -> &str {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();

    match authority.strip_prefix('[') {
        Some(rest) => rest
            .split_once(']')
            .map_or(authority, |(ip, _)| &authority[..ip.len() + 2]),
        None => authority.split(':').next().unwrap_or_default(),
    }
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
    fn rejected_hosts_are_logged_once_a_minute() {
        let warnings = Warnings::default();
        let start = Instant::now();

        assert_eq!(warnings.take(start), Some(0));
        assert_eq!(warnings.take(start), None);
        assert_eq!(warnings.take(start + Duration::from_secs(59)), None);
        assert_eq!(warnings.take(start + Duration::from_secs(60)), Some(2));
        assert_eq!(warnings.take(start + Duration::from_secs(61)), None);
        assert_eq!(warnings.take(start + Duration::from_secs(120)), Some(1));
    }

    #[test]
    fn the_app_url_trusts_its_host_and_subdomains() {
        let trust = TrustHosts::new();

        assert!(trust.trusts("example.com", "https://example.com"));
        assert!(trust.trusts("api.example.com", "https://example.com"));
        assert!(!trust.trusts("evil.com", "https://example.com"));
    }
}

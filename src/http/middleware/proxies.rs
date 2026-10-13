//! Trusted proxy headers.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

use axum::extract::ConnectInfo;
use http::HeaderName;
use ipnet::IpNet;

/// Which proxies' `X-Forwarded-*` headers to believe.
///
/// Behind a load balancer, the client's IP address, scheme and host arrive
/// in `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host`. Any
/// client can send those headers, so they're only trusted from the
/// configured proxies, and removed from every other request.
///
/// Configure it with [`MiddlewareConfig::trust_proxies`](super::MiddlewareConfig::trust_proxies).
/// It runs first, before any other middleware.
///
/// An application that doesn't say which proxies to
/// trust trusts every one on [Laravel Cloud](crate::config::App::laravel_cloud),
/// whose load balancers' addresses it can't know.
#[derive(Debug, Clone, Default)]
pub struct TrustProxies {
    proxies: Proxies,
    laravel_cloud: bool,
}

#[derive(Debug, Clone, Default)]
enum Proxies {
    /// None, since the application didn't say.
    #[default]
    Unset,
    All,
    Networks(Vec<IpNet>),
}

/// The client's IP address, as reported by a trusted proxy.
#[derive(Debug, Clone, Copy)]
pub struct TrustedClient(pub(crate) IpAddr);

const FORWARDED_HEADERS: [&str; 6] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-proto",
];

impl TrustProxies {
    /// Trust the given proxies: IP addresses, networks such as `10.0.0.0/8`,
    /// or `*` for any proxy.
    ///
    /// # Panics
    ///
    /// Panics when a proxy isn't an IP address or network.
    #[track_caller]
    pub(crate) fn at<I, S>(proxies: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut networks = Vec::new();

        for proxy in proxies {
            let proxy = proxy.as_ref().trim();

            if proxy == "*" {
                return Self {
                    proxies: Proxies::All,
                    laravel_cloud: false,
                };
            }

            let Ok(network) = IpNet::from_str(proxy).or_else(|_| IpAddr::from_str(proxy).map(IpNet::from)) else {
                panic!("`{proxy}` isn't an IP address or network, such as `10.0.0.0/8`")
            };
            networks.push(network);
        }

        Self {
            proxies: Proxies::Networks(networks),
            laravel_cloud: false,
        }
    }

    /// Note whether the application runs on Laravel Cloud.
    pub(crate) const fn on_laravel_cloud(mut self, laravel_cloud: bool) -> Self {
        self.laravel_cloud = laravel_cloud;
        self
    }

    /// Keep the forwarded headers of a trusted proxy, recording the client's
    /// IP address; remove them from anyone else.
    pub(crate) fn apply<B>(&self, request: &mut http::Request<B>) {
        let proxies = match &self.proxies {
            Proxies::Unset if self.laravel_cloud => &Proxies::All,
            proxies => proxies,
        };

        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip().to_canonical());

        if !peer.is_some_and(|peer| proxies.trust(peer)) {
            for header in FORWARDED_HEADERS {
                request.headers_mut().remove(HeaderName::from_static(header));
            }
            return;
        }

        let forwarded: Vec<IpAddr> = request
            .headers()
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(forwarded_address)
            .collect();

        // Use the last untrusted address, or the furthest when all are trusted, including with wildcard trust...
        let client = forwarded
            .iter()
            .rev()
            .find(|address| !proxies.trust(**address))
            .or_else(|| forwarded.first())
            .copied();

        if let Some(client) = client {
            request.extensions_mut().insert(TrustedClient(client));
        }
    }
}

/// An `X-Forwarded-For` entry's address. Proxies such as Azure's Application
/// Gateway add the client's port, so it's removed:
/// `203.0.113.5:54321`, or `[2001:db8::1]:443`. An IPv4 address
/// written as IPv6 (`::ffff:203.0.113.5`) is read as IPv4, so it's in IPv4
/// networks; a server listening on `::` sees IPv4 clients that way.
///
/// Entries that aren't addresses are skipped.
fn forwarded_address(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();

    let address = IpAddr::from_str(entry)
        .or_else(|_| SocketAddr::from_str(entry).map(|address| address.ip()))
        .or_else(|_| {
            let bracketed = entry.strip_prefix('[').and_then(|entry| entry.strip_suffix(']'));
            IpAddr::from_str(bracketed.unwrap_or_default())
        })
        .ok()?;

    Some(address.to_canonical())
}

impl Proxies {
    fn trust(&self, ip: IpAddr) -> bool {
        match self {
            Self::Unset => false,
            Self::All => true,
            Self::Networks(networks) => networks.iter().any(|network| network.contains(&ip)),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::*;

    fn request(peer: &str) -> http::Request<Body> {
        let mut request = http::Request::get("/")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "203.0.113.7, 10.0.0.2")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 4000)));
        request
    }

    #[test]
    fn untrusted_peers_lose_their_forwarded_headers() {
        let mut untrusted = request("198.51.100.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        assert!(untrusted.headers().get("x-forwarded-proto").is_none());
    }

    #[test]
    fn untrusted_peers_dont_report_the_client() {
        let mut untrusted = request("198.51.100.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        assert!(untrusted.extensions().get::<TrustedClient>().is_none());
    }

    #[test]
    fn nothing_is_trusted_by_default() {
        let mut request = request("10.0.0.1");
        TrustProxies::default().apply(&mut request);

        assert!(request.headers().get("x-forwarded-for").is_none());
    }

    #[test]
    fn trusted_peers_report_the_client() {
        let mut trusted = request("10.0.0.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut trusted);

        assert_eq!(trusted.headers()["x-forwarded-proto"], "https");
        assert_eq!(
            trusted.extensions().get::<TrustedClient>().unwrap().0.to_string(),
            "203.0.113.7"
        );
    }

    fn client(proxies: &[&str], peer: &str, forwarded_for: &str) -> Option<String> {
        let mut request = request(peer);
        request
            .headers_mut()
            .insert("x-forwarded-for", forwarded_for.parse().unwrap());
        TrustProxies::at(proxies).apply(&mut request);

        request
            .extensions()
            .get::<TrustedClient>()
            .map(|client| client.0.to_string())
    }

    #[test]
    fn trusting_any_proxy_reports_the_furthest_address() {
        assert_eq!(
            client(&["*"], "10.0.0.1", "203.0.113.7").as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(
            client(&["*"], "10.0.0.1", "198.51.100.9, 203.0.113.7").as_deref(),
            Some("198.51.100.9")
        );
    }

    #[test]
    fn trusted_hops_are_skipped() {
        assert_eq!(
            client(
                &["10.0.0.0/8"],
                "10.0.0.1",
                "198.51.100.9, 203.0.113.7, 10.0.0.3, 10.0.0.2"
            )
            .as_deref(),
            Some("203.0.113.7")
        );
    }

    #[test]
    fn when_every_hop_is_trusted_the_furthest_is_the_client() {
        assert_eq!(
            client(&["10.0.0.0/8"], "10.0.0.1", "10.0.0.9, 10.0.0.2").as_deref(),
            Some("10.0.0.9")
        );
    }

    fn reported_client(request: &http::Request<Body>) -> Option<String> {
        request
            .extensions()
            .get::<TrustedClient>()
            .map(|client| client.0.to_string())
    }

    #[test]
    fn every_proxy_is_trusted_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        TrustProxies::default().on_laravel_cloud(true).apply(&mut request);

        assert_eq!(reported_client(&request).as_deref(), Some("203.0.113.7"));
        assert_eq!(request.headers()["x-forwarded-proto"], "https");
    }

    #[test]
    fn the_applications_proxies_win_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        TrustProxies::at(["192.168.0.0/16"])
            .on_laravel_cloud(true)
            .apply(&mut request);

        assert!(reported_client(&request).is_none());
        assert!(request.headers().get("x-forwarded-proto").is_none());
    }

    #[test]
    #[should_panic(expected = "isn't an IP address or network")]
    fn invalid_proxies_are_rejected() {
        let _ = TrustProxies::at(["not-an-ip"]);
    }

    #[test]
    fn ports_are_removed_from_forwarded_addresses() {
        assert_eq!(
            client(&["10.0.0.0/8"], "10.0.0.1", "198.51.100.9, 203.0.113.7:54321").as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(
            client(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]:443").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(
            client(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]").as_deref(),
            Some("2001:db8::1")
        );
    }

    #[test]
    fn ipv4_addresses_written_as_ipv6_are_ipv4() {
        // A server listening on `::` sees an IPv4 proxy this way...
        assert_eq!(
            client(&["10.0.0.0/8"], "::ffff:10.0.0.1", "::ffff:203.0.113.7, 10.0.0.2").as_deref(),
            Some("203.0.113.7")
        );
    }
}

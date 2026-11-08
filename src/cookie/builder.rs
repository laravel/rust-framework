use std::str::FromStr;

use cookie::time::{Duration, OffsetDateTime};
use jiff::{Timestamp, ZonedArithmetic};

use crate::config::UnknownValue;

/// A cookie with attributes, to send with
/// [`Response::with_cookie`](crate::http::Response::with_cookie):
///
/// ```no_run
/// use laravel::cookie::Cookie;
/// use laravel::http::Response;
/// use laravel::time::ToSpan;
///
/// # fn example() {
/// let response = Response::new("Saved")
///     .with_cookie(Cookie::new("remember", "1").max_age(30.days()))
///     .with_cookie(Cookie::new("theme", "dark").forever().http_only(false));
/// # }
/// ```
///
/// A cookie without a lifetime lasts until the browser closes. A `("name", "value")` pair
/// converts to such a cookie. Each attribute you don't set comes from the session config: the
/// session cookie's `Path`, `Domain`, `Secure`, and `SameSite`. Cookies are `HttpOnly` unless you
/// say otherwise. Outside an application, the defaults are `Path=/`, `SameSite=Lax`, and
/// `HttpOnly`.
#[derive(Debug, Clone)]
#[must_use = "a cookie does nothing unless it's attached to a response"]
pub struct Cookie(cookie::Cookie<'static>);

impl Cookie {
    /// A cookie with a name and value, which lasts until the browser closes.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self(cookie::Cookie::new(name.into(), value.into()))
    }

    /// Keep the cookie for this long by setting its `Max-Age`, such as `30.days()`. Calendar
    /// units count from [`laravel::now()`](crate::now) in UTC, or from the system's time outside
    /// an application.
    pub fn max_age(mut self, lifetime: impl Into<ZonedArithmetic>) -> Self {
        let lifetime = crate::clock::exact_duration(lifetime);
        self.0
            .set_max_age(Duration::try_from(lifetime).unwrap_or(Duration::MAX));
        self
    }

    /// Keep the cookie until a time, such as a [`Zoned`](crate::time::Zoned) from
    /// [`laravel::now()`](crate::now), by setting its `Expires`, to the second.
    pub fn expires(mut self, at: impl Into<Timestamp>) -> Self {
        let at = OffsetDateTime::from_unix_timestamp(at.into().as_second()).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        self.0.set_expires(at);
        self
    }

    /// Keep the cookie for 400 days, the longest that browsers allow, by setting its `Max-Age`.
    pub fn forever(mut self) -> Self {
        self.0.set_max_age(Duration::days(400));
        self
    }

    /// Send the cookie only with requests for this path and the paths under it.
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.0.set_path(path.into());
        self
    }

    /// Send the cookie to this domain and its subdomains.
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.0.set_domain(domain.into());
        self
    }

    /// Send the cookie only over HTTPS, or, with `false`, over any connection. Without this, the
    /// cookie follows the session's `secure` setting, or else whether `APP_URL` uses `https`.
    pub fn secure(mut self, secure: bool) -> Self {
        self.0.set_secure(secure);
        self
    }

    /// Hide the cookie from JavaScript, or, with `false`, let scripts read it. Cookies are
    /// `HttpOnly` by default.
    pub fn http_only(mut self, http_only: bool) -> Self {
        self.0.set_http_only(http_only);
        self
    }

    /// When the browser sends the cookie with requests from other sites. Without this, the cookie
    /// follows the session's `same_site` setting.
    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.0.set_same_site(cookie::SameSite::from(same_site));
        self
    }
}

impl<N: Into<String>, V: Into<String>> From<(N, V)> for Cookie {
    fn from((name, value): (N, V)) -> Self {
        Self::new(name, value)
    }
}

impl From<Cookie> for cookie::Cookie<'static> {
    fn from(cookie: Cookie) -> Self {
        cookie.0
    }
}

/// The cookie [`without_cookie`](crate::http::Response::without_cookie)
/// removes: a name as a string literal, an owned string, or a borrowed string, which uses the
/// default path and domain, or a [`Cookie`] with the path and domain it was set with.
///
/// ```
/// let name = String::from("theme");
///
/// let response = laravel::http::Response::new("Saved").without_cookie(&name);
/// ```
///
/// [`with_cookie`](crate::http::Response::with_cookie) needs a value, so a bare
/// name doesn't compile there:
///
/// ```compile_fail
/// laravel::http::Response::new("Saved").with_cookie("theme");
/// ```
#[derive(Debug, Clone)]
#[must_use = "a removal does nothing unless it's attached to a response"]
pub struct Removal(pub(crate) Cookie);

impl From<&str> for Removal {
    fn from(name: &str) -> Self {
        Self::from(Cookie::new(name, ""))
    }
}

impl From<String> for Removal {
    fn from(name: String) -> Self {
        Self::from(Cookie::new(name, ""))
    }
}

impl From<&String> for Removal {
    fn from(name: &String) -> Self {
        Self::from(name.as_str())
    }
}

impl From<Cookie> for Removal {
    fn from(mut cookie: Cookie) -> Self {
        cookie.0.make_removal();
        Self(cookie)
    }
}

/// The `SameSite` attribute of a cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Sent with top-level navigations from other sites.
    #[default]
    Lax,
    /// Sent only with requests from the same site.
    Strict,
    /// Sent with every request, including those from other sites. Browsers reject a cookie with
    /// this value unless it's [`secure`](Cookie::secure).
    None,
}

impl From<SameSite> for cookie::SameSite {
    fn from(same_site: SameSite) -> Self {
        match same_site {
            SameSite::Lax => Self::Lax,
            SameSite::Strict => Self::Strict,
            SameSite::None => Self::None,
        }
    }
}

impl FromStr for SameSite {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "lax" => Ok(Self::Lax),
            "strict" => Ok(Self::Strict),
            "none" => Ok(Self::None),
            _ => Err(UnknownValue::new(value, "lax, strict, none")),
        }
    }
}

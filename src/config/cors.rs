//! The `cors` configuration section.

use std::fmt;
use std::time::Duration;

use http::{HeaderName, HeaderValue, Method};

/// Cross-origin resource sharing: which other origins' browsers may call
/// the application, such as a single-page app on another domain calling
/// its API.
///
/// | Field | Default |
/// | --- | --- |
/// | `paths` | `api/*` |
/// | `origins` | any |
/// | `origin_patterns` | none |
/// | `methods` | any |
/// | `headers` | any |
/// | `exposed_headers` | none |
/// | `max_age` | none |
/// | `credentials` | `false` |
///
/// ```
/// use laravel::config::Config;
/// use laravel::config::cors::Allowed;
///
/// fn configure(config: &mut Config) {
///     config.cors.origins = Allowed::only(["https://app.example.com", "https://*.example.org"]);
///     config.cors.credentials = true;
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cors {
    /// The paths that answer cross-origin requests, where `*` is a wildcard.
    pub paths: Vec<String>,
    /// The origins allowed to call the application, where `*` is a
    /// wildcard: `https://*.example.com`.
    pub origins: Allowed<HeaderValue>,
    /// Regular expressions for other origins allowed to call the
    /// application.
    pub origin_patterns: Vec<OriginPattern>,
    /// The methods they may use.
    pub methods: Allowed<Method>,
    /// The request headers they may send.
    pub headers: Allowed<HeaderName>,
    /// The response headers their JavaScript may read.
    pub exposed_headers: Vec<HeaderName>,
    /// How long browsers may cache the answer to a preflight request.
    pub max_age: Option<Duration>,
    /// Whether requests may carry cookies and credentials.
    pub credentials: bool,
}

impl Default for Cors {
    fn default() -> Self {
        Self {
            paths: vec!["api/*".to_owned()],
            origins: Allowed::Any,
            origin_patterns: Vec::new(),
            methods: Allowed::Any,
            headers: Allowed::Any,
            exposed_headers: Vec::new(),
            max_age: None,
            credentials: false,
        }
    }
}

/// What's allowed: anything, or only the given values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allowed<T> {
    /// Anything. With [`Cors::credentials`], the request's own origin,
    /// method or headers are allowed instead, since browsers refuse a
    /// wildcard alongside credentials.
    Any,
    /// Only these.
    Only(Vec<T>),
}

impl<T> Allowed<T> {
    /// Only these values: `Allowed::only(["https://app.example.com"])`.
    ///
    /// # Panics
    ///
    /// Panics when a value isn't valid, such as a header name with a space.
    /// Config files run when the application starts, so it never panics
    /// while serving.
    #[track_caller]
    pub fn only<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: TryInto<T> + fmt::Debug + Clone,
        S::Error: fmt::Debug,
    {
        // Avoid a closure so panics report the caller's location...
        let mut allowed = Vec::new();
        for value in values {
            match value.clone().try_into() {
                Ok(converted) => allowed.push(converted),
                Err(error) => panic!("`{value:?}` isn't allowed in CORS: {error:?}"),
            }
        }
        Self::Only(allowed)
    }
}

/// A regular expression for the origins allowed to call the application:
/// `OriginPattern::new(r"https://(.+\.)?example\.com")`.
///
/// It matches the whole origin, as if it began with `^` and ended with `$`.
/// A pattern for `https://example\.com` won't allow `https://example.com.attacker.dev`.
#[derive(Clone)]
pub struct OriginPattern {
    pattern: String,
    regex: regex::Regex,
}

impl OriginPattern {
    /// A pattern, in the [`regex`](https://docs.rs/regex) crate's syntax.
    ///
    /// # Panics
    ///
    /// Panics when the pattern isn't a valid regular expression. Config
    /// files run when the application starts, so it never panics while
    /// serving.
    #[track_caller]
    #[must_use]
    pub fn new(pattern: &str) -> Self {
        match regex::Regex::new(&format!("^(?:{pattern})$")) {
            Ok(regex) => Self {
                pattern: pattern.to_owned(),
                regex,
            },
            Err(error) => panic!("`{pattern}` isn't a valid origin pattern: {error}"),
        }
    }

    /// A pattern for an origin with `*` wildcards, which match anything.
    pub(crate) fn wildcard(origin: &str) -> Self {
        let pattern = regex::escape(origin).replace(r"\*", ".*");
        Self::new(&pattern)
    }

    /// Whether an origin matches.
    #[must_use]
    pub fn matches(&self, origin: &str) -> bool {
        self.regex.is_match(origin)
    }

    /// The pattern, as it was given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.pattern
    }
}

impl PartialEq for OriginPattern {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern
    }
}

impl Eq for OriginPattern {}

impl fmt::Debug for OriginPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OriginPattern").field(&self.pattern).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_parses_values() {
        assert_eq!(
            Allowed::<Method>::only(["GET", "POST"]),
            Allowed::Only(vec![Method::GET, Method::POST])
        );
    }

    #[test]
    fn patterns_match_whole_origins() {
        let pattern = OriginPattern::new(r"https://(.+\.)?example\.com");

        assert!(pattern.matches("https://example.com"));
        assert!(pattern.matches("https://app.example.com"));
        assert!(!pattern.matches("https://example.com.attacker.dev"));
        assert!(!pattern.matches("http://example.com"));
    }

    #[test]
    fn wildcards_match_anything_else_exactly() {
        let wildcard = OriginPattern::wildcard("https://*.example.com");

        assert!(wildcard.matches("https://app.example.com"));
        assert!(!wildcard.matches("https://appxexample.com"));
        assert!(!wildcard.matches("https://app.example.com.attacker.dev"));
    }

    #[test]
    #[should_panic(expected = "isn't a valid origin pattern")]
    fn invalid_patterns_are_mistakes() {
        let _ = OriginPattern::new("https://(example.com");
    }

    #[test]
    #[should_panic(expected = "isn't allowed in CORS")]
    fn invalid_values_are_mistakes() {
        let _ = Allowed::<HeaderName>::only(["not a header"]);
    }
}

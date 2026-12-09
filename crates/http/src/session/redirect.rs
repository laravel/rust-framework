use super::Session;
use super::SessionInternals as _;
use crate::context::{Context, Internals};
use crate::http::Redirect;

impl Redirect {
    /// Redirect back to the previous page. That's the request's `Referer` when it's on the
    /// application's origin, or else the last page the session saw, or else the application's URL.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn back() -> Self {
        Self::to(previous_url(&Context::expect("Redirect::back()")))
    }
}

pub(crate) fn previous_url(context: &Context) -> String {
    context
        .request()
        .and_then(|request| request.referer())
        .map(str::trim)
        .filter(|referer| is_same_origin(referer, context.origin()))
        .map(str::to_owned)
        .or_else(|| Session::of(context)?.previous_url())
        .unwrap_or_else(|| format!("{}/", context.origin()))
}

fn is_same_origin(url: &str, origin: &str) -> bool {
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    let parsed = if url.starts_with('/') {
        origin.join(url)
    } else if let Some((scheme, rest)) = url.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !scheme.eq_ignore_ascii_case(origin.scheme()) || authority.contains('\\') {
            return false;
        }
        url::Url::parse(url)
    } else {
        return false;
    };
    parsed.is_ok_and(|url| url.origin() == origin.origin())
}

#[cfg(test)]
mod tests {
    use super::is_same_origin;

    #[test]
    fn accepts_same_origin_paths_and_urls() {
        let origin = "http://localhost";
        assert!(is_same_origin("/", origin));
        assert!(is_same_origin("/users/1", origin));
        assert!(is_same_origin("/users/1?tab=profile#bio", origin));
        assert!(is_same_origin("http://localhost/users/1", origin));
        assert!(is_same_origin("HTTP://localhost/users/1", origin));
        assert!(is_same_origin(
            "http://localhost/users/1?next=https://example.com",
            origin
        ));
        assert!(is_same_origin("http://localhost/users/1?path=a\\b", origin));
    }

    #[test]
    fn rejects_empty_relative_malformed_and_cross_origin_referers() {
        let origin = "http://localhost";
        for referer in [
            "",
            "   ",
            "https://evil.example/phish",
            "http://localhost.evil.example/phish",
            "http://localhost@evil.example/phish",
            "http://localhost\\@evil.example/phish",
            "https://localhost/users/1",
            "http://localhost:8080/users/1",
            "//evil.example/phish",
            "/\\evil.example/phish",
            "http:evil.example/phish",
            "http:localhost/users/1",
            "http:localhost/users?next=https://example.com",
            "http:localhost://foo",
            "evil.example/phish",
            "javascript:alert(1)",
        ] {
            assert!(!is_same_origin(referer, origin), "expected `{referer}` to be rejected");
        }
    }
}

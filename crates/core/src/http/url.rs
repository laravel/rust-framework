//! Absolute URLs from paths.

/// A path's absolute URL against a origin, as `laravel::url::to` makes it.
pub fn join(origin: &str, path: &str) -> String {
    if is_url(path) {
        return path.to_owned();
    }

    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let path = path.trim_matches('/');
    let mut url = origin.to_owned();
    if !path.is_empty() {
        url.push('/');
        url.push_str(path);
    }
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    url
}

fn is_url(path: &str) -> bool {
    ["#", "//", "http://", "https://", "mailto:", "tel:", "sms:"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
        || path.split_once("://").is_some_and(|(scheme, _)| {
            !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
        })
}

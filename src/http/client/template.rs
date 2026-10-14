use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, utf8_percent_encode};

/// Everything but unreserved characters, so a value stays within one path segment.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// Only what a URL can't contain, so a `{+name}` value keeps its slashes, query and existing
/// percent-encoding.
const RESERVED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Fill a URL's `{name}` and `{+name}` placeholders from its parameters, where later values win.
pub(super) fn expand(url: &str, parameters: &[(String, String)]) -> Result<String, String> {
    if parameters.is_empty() {
        return Ok(url.to_owned());
    }

    let mut expanded = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(start) = rest.find('{') {
        let Some(length) = rest[start..].find('}') else {
            break;
        };
        expanded.push_str(&rest[..start]);

        let placeholder = &rest[start + 1..start + length];
        let (name, reserved) = match placeholder.strip_prefix('+') {
            Some(name) => (name, true),
            None => (placeholder, false),
        };
        let Some((_, value)) = parameters.iter().rev().find(|(key, _)| key == name) else {
            return Err(format!(
                "The HTTP request's URL has a `{{{placeholder}}}` placeholder without a value: give it one with \
                 `url_parameters`"
            ));
        };

        if reserved {
            expanded.extend(utf8_percent_encode(value, RESERVED));
        } else {
            // Parsing resolves `.` and `..` path segments, even encoded, and an empty one changes the path...
            if value == "." || value == ".." || value.is_empty() {
                return Err(format!("The URL parameter `{name}` can't be `{value}`"));
            }
            expanded.extend(utf8_percent_encode(value, SEGMENT));
        }

        rest = &rest[start + length + 1..];
    }
    expanded.push_str(rest);

    Ok(expanded)
}

#[cfg(test)]
mod tests {
    use super::expand;

    fn parameters(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn values_are_encoded_as_one_path_segment() {
        let url = expand(
            "https://example.com/users/{login}/posts",
            &parameters(&[("login", "../admin?x=1 #y")]),
        );

        assert_eq!(
            url.unwrap(),
            "https://example.com/users/..%2Fadmin%3Fx%3D1%20%23y/posts"
        );
    }

    #[test]
    fn reserved_placeholders_keep_url_characters() {
        let url = expand(
            "{+endpoint}/{page}",
            &parameters(&[("endpoint", "https://laravel.com/docs"), ("page", "13.x")]),
        );

        assert_eq!(url.unwrap(), "https://laravel.com/docs/13.x");
    }

    #[test]
    fn later_values_win_and_unknown_or_dot_values_fail() {
        let later = expand("/{a}", &parameters(&[("a", "1"), ("a", "2")]));
        assert_eq!(later.unwrap(), "/2");

        let missing = expand("/{a}/{b}", &parameters(&[("a", "1")])).unwrap_err();
        assert!(missing.contains("`{b}` placeholder without a value"), "{missing}");

        for value in [".", "..", ""] {
            let error = expand("/users/{login}", &parameters(&[("login", value)])).unwrap_err();
            assert!(error.contains("`login` can't be"), "{error}");
        }
    }

    #[test]
    fn urls_are_left_alone_without_parameters() {
        assert_eq!(expand("/search/{literal}", &[]).unwrap(), "/search/{literal}");
        assert_eq!(
            expand("/unclosed/{a", &parameters(&[("a", "1")])).unwrap(),
            "/unclosed/{a"
        );
    }
}

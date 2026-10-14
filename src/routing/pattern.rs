//! Check a route's URI pattern, and expand trailing optional segments while
//! retaining the logical route's URI.

pub(super) fn paths(uri: &str) -> Result<Vec<String>, String> {
    // Report other routers' parameter syntax, such as `:id`, which Axum refuses to register...
    if let Some(segment) = uri.split('/').find(|segment| segment.starts_with([':', '*'])) {
        return Err(format!(
            "`{segment}` isn't a parameter: parameters are written in braces, such as `{{id}}` or `{{*path}}`"
        ));
    }
    if !uri.contains('?') {
        return Ok(vec![uri.to_owned()]);
    }
    let mut segments = Vec::new();
    let mut first_optional = None;
    for segment in uri.trim_start_matches('/').split('/') {
        if segment.contains('?') {
            let Some(name) = segment
                .strip_prefix('{')
                .and_then(|name| name.strip_suffix("?}"))
                .filter(|name| !name.is_empty() && !name.contains(['{', '}', '*', '?']))
            else {
                return Err("optional parameters must occupy a whole trailing segment: `{name?}`".to_owned());
            };
            first_optional.get_or_insert(segments.len());
            segments.push(format!("{{{name}}}"));
        } else {
            if first_optional.is_some() {
                return Err("only trailing parameters may be optional".to_owned());
            }
            segments.push(segment.to_owned());
        }
    }
    let minimum = first_optional.unwrap_or(segments.len());
    Ok((minimum..=segments.len())
        .rev()
        .map(|length| format!("/{}", segments[..length].join("/")))
        .collect())
}

/// The concrete paths used to select and compile a scoped fallback.
pub(super) fn fallback_paths(uri: &str) -> Result<Vec<String>, String> {
    if uri.contains('?') {
        return Err("fallback prefixes cannot contain optional parameters".to_owned());
    }
    let prefix = uri.trim_end_matches("{fallback}").trim_end_matches('/');
    if prefix.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![prefix.to_owned(), format!("{prefix}/{{*fallback}}")])
    }
}

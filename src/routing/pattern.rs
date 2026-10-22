//! Check a route's URI pattern, and expand trailing optional segments while
//! retaining the logical route's URI. Paths have their static text percent-encoded,
//! as clients send it.

use super::table::Segment;

pub(super) fn paths(uri: &str) -> Result<Vec<String>, String> {
    if let Some(segment) = uri.split('/').find(|segment| segment.starts_with([':', '*'])) {
        return Err(format!(
            "`{segment}` isn't a parameter: parameters are written in braces, such as `{{id}}` or `{{*path}}`"
        ));
    }
    if let Some(segment) = uri.split('/').find(|segment| has_text_after_parameter(segment)) {
        return Err(format!(
            "`{segment}` has text after a parameter: a parameter must end its segment, \
             though text may come before it, as in `post-{{id}}`"
        ));
    }
    if let Some(segment) = uri.split('/').find(|segment| has_unmatched_brace(segment)) {
        return Err(format!(
            "`{segment}` has an unmatched brace: write `{{{{` or `}}}}` for a literal brace"
        ));
    }
    if !uri.contains('?') {
        return Ok(vec![encode(uri)]);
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
        .map(|length| encode(&format!("/{}", segments[..length].join("/"))))
        .collect())
}

/// The path with each segment's static text percent-encoded.
fn encode(uri: &str) -> String {
    uri.split('/')
        .map(|segment| Segment::parse(segment).encoded())
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether a segment has a `}` that closes nothing, or a `{` that's never closed.
fn has_unmatched_brace(segment: &str) -> bool {
    let mut characters = segment.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        match character {
            '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => {}
            '{' => return !segment[index..].contains('}'),
            '}' => return true,
            _ => {}
        }
    }

    false
}

/// Whether a segment continues after a parameter, as in `{post}.html` or
/// `{name}-{size}`. The router can't match such segments.
fn has_text_after_parameter(segment: &str) -> bool {
    let mut characters = segment.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        match character {
            '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => {}
            '{' => {
                return segment[index..]
                    .find('}')
                    .is_some_and(|end| index + end + 1 < segment.len());
            }
            _ => {}
        }
    }

    false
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
        let prefix = encode(prefix);
        Ok(vec![prefix.clone(), format!("{prefix}/{{*fallback}}")])
    }
}

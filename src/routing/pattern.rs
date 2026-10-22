use super::table::Segment;

pub(super) fn paths(uri: &str) -> Result<Vec<String>, String> {
    if let Some(segment) = uri.split('/').find(|segment| segment.starts_with([':', '*'])) {
        return Err(format!(
            "`{segment}` isn't a parameter: parameters are written in braces, such as `{{id}}` or `{{*path}}`"
        ));
    }
    for segment in uri.split('/') {
        validate_segment(segment)?;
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

fn encode(uri: &str) -> String {
    uri.split('/')
        .map(|segment| Segment::parse(segment).encoded())
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_segment(segment: &str) -> Result<(), String> {
    let mut characters = segment.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        let end = match character {
            '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => continue,
            '{' => segment[index..].find('}'),
            '}' => None,
            _ => continue,
        };
        let Some(end) = end else {
            return Err(format!(
                "`{segment}` has an unmatched brace: write `{{{{` or `}}}}` for a literal brace"
            ));
        };
        if index + end + 1 < segment.len() {
            return Err(format!(
                "`{segment}` has text after a parameter: a parameter must end its segment, \
                 though text may come before it, as in `post-{{id}}`"
            ));
        }

        return Ok(());
    }

    Ok(())
}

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

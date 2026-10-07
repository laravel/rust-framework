//! Host patterns for routing and URL generation.

use super::url::Params;
use crate::error::{Error, Result};

#[derive(Clone)]
pub(crate) struct Domain {
    labels: Vec<Label>,
}

/// A label of a domain pattern: text, or a `{parameter}`.
#[derive(Clone)]
pub(crate) enum Label {
    Literal(String),
    Parameter(String),
}

impl Domain {
    pub(crate) fn parse(pattern: &str) -> std::result::Result<Self, String> {
        let mut labels = Vec::new();
        let mut names = Vec::new();
        for label in pattern.split('.') {
            if let Some(name) = label.strip_prefix('{').and_then(|name| name.strip_suffix('}')) {
                if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                    return Err(format!("invalid domain parameter `{name}`"));
                }
                if names.contains(&name) {
                    return Err(format!("duplicate domain parameter `{name}`"));
                }
                names.push(name);
                labels.push(Label::Parameter(name.to_owned()));
            } else if is_label(label) {
                labels.push(Label::Literal(label.to_ascii_lowercase()));
            } else {
                return Err("domains must contain host labels or `{parameters}`, without a scheme or port".to_owned());
            }
        }
        Ok(Self { labels })
    }

    /// The labels, from the left.
    pub(crate) fn labels(&self) -> &[Label] {
        &self.labels
    }

    pub(super) fn parameters(&self) -> impl Iterator<Item = &str> {
        self.labels.iter().filter_map(|label| match label {
            Label::Parameter(name) => Some(name.as_str()),
            Label::Literal(_) => None,
        })
    }

    pub(super) fn captures(&self, host: &str) -> Option<Vec<(String, String)>> {
        let host: Vec<_> = host.split('.').collect();
        if host.len() != self.labels.len() {
            return None;
        }
        let mut params = Vec::new();
        for (label, value) in self.labels.iter().zip(host) {
            match label {
                Label::Literal(label) if label.eq_ignore_ascii_case(value) => {}
                Label::Parameter(name) if is_label(value) => params.push((name.clone(), value.to_ascii_lowercase())),
                _ => return None,
            }
        }
        Some(params)
    }

    pub(super) fn root(&self, root: &str, params: &mut Params) -> Result<String> {
        let mut labels = Vec::new();
        for label in &self.labels {
            let value = match label {
                Label::Literal(value) => value.clone(),
                Label::Parameter(name) => {
                    let value = params
                        .take(name)
                        .ok_or_else(|| Error::msg(500, format!("Missing domain parameter `{name}`")))?;
                    if !is_label(&value) {
                        return Err(Error::msg(
                            500,
                            format!("Domain parameter `{name}` must be a single host label"),
                        ));
                    }
                    value.to_ascii_lowercase()
                }
            };
            labels.push(value);
        }
        let uri: http::Uri = root.parse().map_err(|error| Error::new(500, error))?;
        let scheme = uri.scheme_str().unwrap_or("http");
        let port = uri.port_u16().map_or_else(String::new, |port| format!(":{port}"));
        Ok(format!("{scheme}://{}{port}", labels.join(".")))
    }
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

use std::fmt;

use serde::Serialize;

use super::{IntoResponse, Response};

/// HTML markup, sent as `text/html`: a rendered [`View`](crate::view::View), or markup of your own from
/// [`Html::raw`].
///
/// In a view's data, it's a string, so a template escapes it unless it's marked safe, as with
/// `MiniJinja`'s `|safe`. To pass it unescaped, use [`View::with_html`](crate::view::View::with_html).
#[must_use = "rendered markup does nothing unless it's sent or used"]
#[derive(Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Html(String);

impl Html {
    /// Markup to send as it is, without escaping. Use it only for markup you trust, since other
    /// markup could inject scripts into the page.
    pub fn raw(markup: impl Into<String>) -> Self {
        Self(markup.into())
    }

    /// The markup.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The markup, as a `String`.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Html").field(&self.0).finish()
    }
}

impl From<Html> for String {
    fn from(html: Html) -> Self {
        html.0
    }
}

impl IntoResponse for Html {
    fn into_response(self) -> Response {
        axum::response::Html(self.0).into_response()
    }
}

/// Whether a name is an attribute name, as HTML defines it. The name may hold
/// anything except controls, spaces, quotes, `>`, `/`, `=` and noncharacters.
pub(crate) fn is_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            let code = character as u32;
            !character.is_control()
                && !matches!(character, ' ' | '"' | '\'' | '>' | '/' | '=')
                && !(0xFDD0..=0xFDEF).contains(&code)
                && code & 0xFFFE != 0xFFFE
        })
}

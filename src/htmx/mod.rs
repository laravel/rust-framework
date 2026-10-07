//! [htmx](https://htmx.org): reading its requests, answering them with
//! fragments of views, and the response headers that steer it.
//!
//! ```no_run
//! use laravel::htmx::Htmx;
//! use laravel::view::{View, data, view};
//!
//! async fn index(htmx: Htmx) -> View {
//!     let users = vec!["Taylor", "Abigail"];
//!
//!     // The search box's requests, swapped into `#results`, get the
//!     // results; everything else, the whole page.
//!     view("users.index", data! { users }).fragment_if(htmx.is_targeting("results"), "results")
//! }
//! ```
//!
//! The `web` group's [`HandleHtmx`] middleware does the rest: it adds the
//! `Vary` header that keeps caches from mixing fragments and pages up, and
//! turns redirects into `HX-Redirect`, which htmx can see.

pub(crate) mod headers;
mod middleware;
pub(crate) mod oob;
pub(crate) mod response;

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use http::HeaderMap;
use http::request::Parts;

pub use self::middleware::HandleHtmx;
pub use self::oob::Oob;
pub use self::response::{Location, location, redirect, refresh};
use crate::context::Context;
use crate::html::escape;
use crate::view::Html;

/// The request headers the response depends on, as flags for `Vary`.
pub(crate) mod vary {
    pub(crate) const REQUEST: u8 = 1;
    pub(crate) const BOOSTED: u8 = 1 << 1;
    pub(crate) const HISTORY_RESTORE: u8 = 1 << 2;
    pub(crate) const TARGET: u8 = 1 << 3;
    pub(crate) const TRIGGER: u8 = 1 << 4;
    pub(crate) const TRIGGER_NAME: u8 = 1 << 5;
    pub(crate) const CURRENT_URL: u8 = 1 << 6;
    pub(crate) const PROMPT: u8 = 1 << 7;

    /// The headers, by flag.
    pub(crate) const HEADERS: [(u8, &str); 8] = [
        (REQUEST, "HX-Request"),
        (BOOSTED, "HX-Boosted"),
        (HISTORY_RESTORE, "HX-History-Restore-Request"),
        (TARGET, "HX-Target"),
        (TRIGGER, "HX-Trigger"),
        (TRIGGER_NAME, "HX-Trigger-Name"),
        (CURRENT_URL, "HX-Current-URL"),
        (PROMPT, "HX-Prompt"),
    ];
}

/// What htmx says about a request, from its `HX-*` headers: a handler
/// argument, or [`Request::htmx`](crate::Request::htmx).
///
/// Reading something here notes that the response depends on it, so
/// [`HandleHtmx`] adds the header to the response's `Vary`.
#[derive(Debug, Clone, Default)]
pub struct Htmx {
    request: bool,
    boosted: bool,
    history_restore: bool,
    target: Option<String>,
    trigger: Option<String>,
    trigger_name: Option<String>,
    current_url: Option<String>,
    prompt: Option<String>,
}

impl Htmx {
    /// What the headers say.
    pub(crate) fn from_headers(headers: &HeaderMap) -> Self {
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let flag = |name: &str| headers.get(name).is_some_and(|value| value == "true");

        Self {
            request: flag("hx-request"),
            boosted: flag("hx-boosted"),
            history_restore: flag("hx-history-restore-request"),
            target: text("hx-target"),
            trigger: text("hx-trigger"),
            trigger_name: text("hx-trigger-name"),
            current_url: text("hx-current-url"),
            prompt: text("hx-prompt"),
        }
    }

    /// Whether htmx made the request (`HX-Request`).
    pub fn is_request(&self) -> bool {
        varies(vary::REQUEST);
        self.request
    }

    /// Whether htmx made the request, and it's neither a boosted link or
    /// form nor a history restore, which want the whole page. It's also true
    /// when htmx loads a whole page some other way, such as an
    /// [`location`], so to choose between a fragment and the page, ask
    /// [`is_targeting`](Self::is_targeting) instead.
    pub fn is_partial(&self) -> bool {
        varies(vary::REQUEST | vary::BOOSTED | vary::HISTORY_RESTORE);
        self.request && !self.boosted && !self.history_restore
    }

    /// Whether a boosted link or form made the request (`HX-Boosted`).
    pub fn is_boosted(&self) -> bool {
        varies(vary::BOOSTED);
        self.boosted
    }

    /// Whether htmx is restoring a page missing from its history cache
    /// (`HX-History-Restore-Request`), which wants the whole page.
    pub fn is_history_restore(&self) -> bool {
        varies(vary::HISTORY_RESTORE);
        self.history_restore
    }

    /// The `id` of the element the response will be swapped into
    /// (`HX-Target`), or `None` when that element has no `id`, as for a
    /// whole page. To ask whether it's a particular element, as when choosing
    /// between a fragment and the page, use [`is_targeting`](Self::is_targeting).
    pub fn target(&self) -> Option<&str> {
        varies(vary::TARGET);
        self.target.as_deref()
    }

    /// Whether the response will be swapped into the element with this `id`
    /// (`HX-Target`): the usual question when choosing between a fragment
    /// and the page, `fragment_if(htmx.is_targeting("results"), "results")`.
    /// A leading `#` is ignored, so it takes `hx-target`'s selector too.
    pub fn is_targeting(&self, id: &str) -> bool {
        self.target() == Some(id.strip_prefix('#').unwrap_or(id))
    }

    /// The `id` of the element that made the request (`HX-Trigger`).
    pub fn trigger(&self) -> Option<&str> {
        varies(vary::TRIGGER);
        self.trigger.as_deref()
    }

    /// The `name` of the element that made the request (`HX-Trigger-Name`).
    pub fn trigger_name(&self) -> Option<&str> {
        varies(vary::TRIGGER_NAME);
        self.trigger_name.as_deref()
    }

    /// The browser's URL when the request was made (`HX-Current-URL`).
    pub fn current_url(&self) -> Option<&str> {
        varies(vary::CURRENT_URL);
        self.current_url.as_deref()
    }

    /// The answer to an `hx-prompt` (`HX-Prompt`).
    pub fn prompt(&self) -> Option<&str> {
        varies(vary::PROMPT);
        self.prompt.as_deref()
    }
}

/// Note that the response depends on these headers.
fn varies(headers: u8) {
    if let Some(context) = Context::current() {
        context.vary_on_htmx(headers);
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Htmx {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_headers(&parts.headers))
    }
}

/// `Some` when htmx made the request.
impl<S: Send + Sync> OptionalFromRequestParts<S> for Htmx {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Option<Self>, Self::Rejection> {
        let htmx = Self::from_headers(&parts.headers);
        Ok(htmx.is_request().then_some(htmx))
    }
}

/// htmx's configuration, and how pages answer its error responses: tags for a
/// page's `<head>`, in templates `{{ htmx_config() }}`.
///
/// - `422 Unprocessable Content` responses are swapped like successful ones,
///   so a form re-rendered with its errors replaces the form.
/// - Other error pages open in a dialog over the page, which Escape or a
///   click outside closes, since swapping them in would look like a new page
///   without being one. After a boosted link or form, which is a visit, the
///   error page replaces the page instead, at its URL.
/// - Before either, a `laravel:error` event is dispatched, which a listener
///   may cancel to handle the error itself.
/// - History restores aren't htmx requests, so they get the whole page.
/// - Requests to the page's own origin send the CSRF token from the
///   `XSRF-TOKEN` cookie, in an `X-XSRF-TOKEN` header, as Axios does.
/// - htmx's styles for `hx-indicator` are part of the page rather than added
///   by htmx as it starts, so head-support's merge, which removes what the
///   next page's `<head>` doesn't have, keeps them.
pub fn config() -> Html {
    const CONFIG: &str = concat!(
        r#"{"historyRestoreAsHxRequest":false,"includeIndicatorStyles":false,"responseHandling":["#,
        r#"{"code":"204","swap":false},"#,
        r#"{"code":"[23]..","swap":true},"#,
        r#"{"code":"422","swap":true},"#,
        r#"{"code":"[45]..","swap":false,"error":true},"#,
        r#"{"code":"...","swap":false}]}"#,
    );

    // The styles htmx 2 adds itself, with its default class names.
    const INDICATOR_STYLES: &str = concat!(
        ".htmx-indicator{opacity:0;visibility:hidden}",
        ".htmx-request .htmx-indicator,.htmx-request.htmx-indicator",
        "{opacity:1;visibility:visible;transition:opacity 200ms ease-in}",
    );

    Html::raw(format!(
        r#"<meta name="htmx-config" content="{}"><style>{INDICATOR_STYLES}</style><script>{}{}{}</script>"#,
        escape(CONFIG),
        include_str!("errors.js"),
        include_str!("csrf.js"),
        include_str!("oob.js")
    ))
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, HeaderValue};

    use super::Htmx;

    #[test]
    fn targets_are_ids_with_or_without_a_hash() {
        let mut headers = HeaderMap::new();
        headers.insert("hx-request", HeaderValue::from_static("true"));
        headers.insert("hx-target", HeaderValue::from_static("results"));
        let htmx = Htmx::from_headers(&headers);

        assert!(htmx.is_targeting("results"));
        assert!(htmx.is_targeting("#results"));
        assert!(!htmx.is_targeting("result"));
        assert!(!Htmx::from_headers(&HeaderMap::new()).is_targeting("results"));
    }
}

//! htmx's response headers, as every response's `with_hx_*` methods send
//! them, and responses that only steer htmx: [`location`], [`redirect`] and
//! [`refresh`].

use axum::response::IntoResponse;
use http::HeaderName;
use serde::Serialize;
use serde_json::{Map, Value};

use super::headers;
use crate::http::response_headers::{HeaderTarget, PendingHeaders, header_methods, pending_headers};
use crate::error::Result;
use crate::http::{HttpResponse, Response};
use crate::routing::RouteHandler;
use crate::url::RouteParams;

/// When the browser triggers an event.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Timing {
    Received,
    AfterSwap,
    AfterSettle,
}

impl Timing {
    fn header(self) -> &'static str {
        match self {
            Self::Received => "hx-trigger",
            Self::AfterSwap => "hx-trigger-after-swap",
            Self::AfterSettle => "hx-trigger-after-settle",
        }
    }
}

/// Set a header, or fail the response when the value can't be sent.
fn set(target: &mut impl HeaderTarget, name: &'static str, value: &str) {
    match headers::value(name, value) {
        Ok(value) => {
            target.header_map().insert(HeaderName::from_static(name), value);
        }
        Err(error) => target.fail(error.to_string()),
    }
}

/// A header of text, such as a CSS selector.
pub(crate) fn text(target: &mut impl HeaderTarget, name: &'static str, value: &str) {
    set(target, name, value);
}

/// A header of a URL, percent-encoded beyond ASCII.
pub(crate) fn url(target: &mut impl HeaderTarget, name: &'static str, url: &str) {
    set(target, name, &headers::url(url));
}

/// Add an event to the trigger header for its timing, keeping those it has.
pub(crate) fn trigger(target: &mut impl HeaderTarget, timing: Timing, name: String, detail: Option<impl Serialize>) {
    let header = timing.header();
    let detail = match detail.map(serde_json::to_value).transpose() {
        Ok(detail) => detail.unwrap_or(Value::Null),
        Err(error) => {
            return target.fail(format!("the `{header}` header's `{name}` can't be serialized: {error}"));
        }
    };

    let mut events = target
        .header_map()
        .get(header)
        .and_then(|value| value.to_str().ok())
        .map(events)
        .unwrap_or_default();
    events.insert(name, detail);

    // Names alone are a list. Any detail, or a name the list can't carry
    // intact, needs the JSON form.
    let listable = events
        .iter()
        .all(|(name, detail)| detail.is_null() && name.is_ascii() && !name.contains(','));
    let value = if listable {
        events.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
    } else {
        headers::json(&Value::Object(events))
    };
    set(target, header, &value);
}

/// The events a trigger header already has, in either of its forms.
fn events(value: &str) -> Map<String, Value> {
    if value.starts_with('{') {
        return serde_json::from_str(value).unwrap_or_default();
    }
    value
        .split(", ")
        .filter(|name| !name.is_empty())
        .map(|name| (name.to_owned(), Value::Null))
        .collect()
}

/// A response that has htmx load a path like a boosted link, without a full
/// page load: `HX-Location`, with an empty body. Use it where a redirect
/// would reload the whole page, such as after an `hx-post`:
///
/// ```
/// use laravel::htmx;
///
/// async fn store() -> htmx::Location {
///     htmx::location("/tasks").target("#main").with("status", "Task created!")
/// }
/// ```
///
/// Like every response, it takes `with_header` and the other `with_hx_*`
/// methods, and `with` flashes data to the session, as a redirect does.
pub fn location(path: impl Into<String>) -> Location {
    Location {
        path: path.into(),
        options: Map::new(),
        flash: Vec::new(),
        headers: PendingHeaders::default(),
    }
}

/// A response that navigates the browser to a URL with a full page load:
/// `HX-Redirect`, with an empty body. After an htmx request, the `web`
/// group turns a `Redirect` into this, so it's for responses that need to
/// be one regardless.
pub fn redirect(url: impl AsRef<str>) -> Response {
    Response::new(()).with_hx_redirect(url)
}

/// A response that reloads the whole page: `HX-Refresh`, with an empty body.
pub fn refresh() -> Response {
    Response::new(()).with_hx_refresh()
}

/// A response of [`location`]: a path for htmx to load, with its options.
#[derive(Debug, Clone)]
#[must_use = "a response does nothing unless it's returned"]
pub struct Location {
    path: String,
    options: Map<String, Value>,
    flash: Vec<(String, Value)>,
    headers: PendingHeaders,
}

pending_headers!(Location);

impl Location {
    header_methods!();

    /// Load the route a handler handles, as [`Redirect::route`](crate::Redirect::route)
    /// redirects to it:
    ///
    /// ```no_run
    /// use laravel::htmx;
    ///
    /// # mod tasks { pub async fn show() {} }
    /// async fn store() -> laravel::Result<htmx::Location> {
    ///     // ...
    ///     Ok(htmx::Location::route(tasks::show, 1)?.target("#main"))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`route`](crate::url::route) does: when the handler handles
    /// no route, or routes with different URIs, or when a parameter is
    /// missing.
    ///
    /// # Panics
    ///
    /// Panics outside of the application: see [`Context`](crate::context::Context).
    #[track_caller]
    pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Result<Self>
    where
        H: RouteHandler<T>,
    {
        crate::url::route(handler, parameters).map(location)
    }

    /// Swap the page into this element, by CSS selector, rather than the
    /// `<body>`.
    pub fn target(mut self, selector: impl Into<String>) -> Self {
        self.options.insert("target".to_owned(), Value::String(selector.into()));
        self
    }

    /// Swap the page in this way, such as `outerHTML`.
    pub fn swap(mut self, swap: impl Into<String>) -> Self {
        self.options.insert("swap".to_owned(), Value::String(swap.into()));
        self
    }

    /// Swap in only part of the page, by CSS selector.
    pub fn select(mut self, selector: impl Into<String>) -> Self {
        self.options.insert("select".to_owned(), Value::String(selector.into()));
        self
    }

    /// Values to send with the request for the page. Values that can't be
    /// serialized fail the response.
    pub fn values(mut self, values: impl Serialize) -> Self {
        match serde_json::to_value(values) {
            Ok(values) => {
                self.options.insert("values".to_owned(), values);
            }
            Err(error) => self
                .headers
                .fail(format!("`HX-Location`'s values can't be serialized: {error}")),
        }
        self
    }

    /// Flash data to the session for the page htmx loads, as
    /// [`Redirect::with`](crate::Redirect::with) does.
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        let key = key.into();
        match serde_json::to_value(value) {
            Ok(value) => self.flash.push((key, value)),
            Err(error) => tracing::error!(%error, key, "failed to serialize data flashed with a response"),
        }
        self
    }
}

impl IntoResponse for Location {
    fn into_response(mut self) -> HttpResponse {
        let location = if self.options.is_empty() {
            headers::url(&self.path).into_owned()
        } else {
            let mut location = std::mem::take(&mut self.options);
            location.insert("path".to_owned(), Value::String(std::mem::take(&mut self.path)));
            headers::json(&Value::Object(location))
        };
        set(&mut self, "hx-location", &location);

        let mut response = Response::new(());
        for (key, value) in self.flash {
            response = response.with(key, value);
        }
        self.headers.finish(response.into_http())
    }
}

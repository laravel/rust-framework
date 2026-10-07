//! Cookies and headers sent with a response: `with_cookie`, `without_cookie`,
//! `with_header`, `with_headers` and htmx's
//! `with_hx_*`, on every response type of Laravel Omega's, and through
//! [`ResponseExt`] on the rest.

use std::fmt;
use std::sync::Arc;

use axum::response::IntoResponse;
use http::{HeaderMap, HeaderName, HeaderValue};

use super::{HttpResponse, Response};
use crate::error::Error;

/// A header from anything that converts to one.
///
/// # Panics
///
/// Panics when the name or value isn't a valid header.
#[track_caller]
pub(crate) fn header<K, V>(name: K, value: V) -> (HeaderName, HeaderValue)
where
    K: TryInto<HeaderName>,
    K::Error: fmt::Debug,
    V: TryInto<HeaderValue>,
    V::Error: fmt::Debug,
{
    (
        name.try_into().expect("a valid header name"),
        value.try_into().expect("a valid header value"),
    )
}

/// Send `headers` in `target`, replacing any of the same names it has, as
/// PHP Laravel's `header` does.
pub(crate) fn apply(target: &mut HeaderMap, headers: &HeaderMap) {
    for name in headers.keys() {
        target.remove(name);
    }
    for (name, value) in headers {
        target.append(name, value.clone());
    }
}

/// What a response type holds of the headers it's given: the headers, and
/// the first that couldn't be sent, which fails the response, as data a
/// view can't serialize does.
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingHeaders {
    map: HeaderMap,
    failure: Option<Arc<str>>,
}

impl PendingHeaders {
    pub(crate) fn map(&self) -> &HeaderMap {
        &self.map
    }

    pub(crate) fn map_mut(&mut self) -> &mut HeaderMap {
        &mut self.map
    }

    /// Fail the response, unless it failed already.
    pub(crate) fn fail(&mut self, failure: String) {
        self.failure.get_or_insert_with(|| failure.into());
    }

    /// Why the response fails, if a header couldn't be sent.
    pub(crate) fn failure(&self) -> Option<Error> {
        self.failure
            .as_deref()
            .map(|failure| Error::msg(500, failure.to_owned()))
    }

    /// Send the headers with the response, or fail it.
    pub(crate) fn finish(&self, mut response: HttpResponse) -> HttpResponse {
        if let Some(error) = self.failure() {
            return error.into_response();
        }
        apply(response.headers_mut(), &self.map);
        response
    }
}

/// A response type's headers, written by the methods [`header_methods`]
/// gives it.
pub(crate) trait HeaderTarget {
    /// The headers to send.
    fn header_map(&mut self) -> &mut HeaderMap;

    /// The policy for cookies added after encryption middleware returned.
    fn cookie_encryption(&self) -> Option<&crate::cookie::CookieEncryption> {
        None
    }

    /// Fail the response: a header's value couldn't be sent.
    fn fail(&mut self, failure: String);
}

/// [`HeaderTarget`] for a type whose `headers` field is [`PendingHeaders`].
macro_rules! pending_headers {
    ($type:ty) => {
        impl $crate::http::response_headers::HeaderTarget for $type {
            fn header_map(&mut self) -> &mut ::http::HeaderMap {
                self.headers.map_mut()
            }

            fn fail(&mut self, failure: String) {
                self.headers.fail(failure);
            }
        }
    };
}

pub(crate) use pending_headers;

/// Cookie, header and `with_hx_*` methods for a response
/// type that is a [`HeaderTarget`], so every one of Laravel Omega's has the
/// same methods, which return the type itself and so chain with its own in
/// any order.
macro_rules! header_methods {
    () => {
        /// Send a cookie with this response. A `(name, value)` pair uses
        /// the default attributes; [`Cookie`](crate::cookie::Cookie) sets its own.
        /// Replaces a cookie with the same name, path and domain.
        ///
        /// ```
        /// use laravel::{Redirect, Response};
        ///
        /// let response = Response::new("Saved").with_cookie(("theme", "dark"));
        /// let redirect = Redirect::to("/").with_cookie(("theme", "dark"));
        /// ```
        pub fn with_cookie(mut self, cookie: impl Into<$crate::cookie::Cookie>) -> Self {
            $crate::cookie::attach(&mut self, cookie.into(), false);
            self
        }

        /// Remove a browser cookie by sending an expired cookie. A name
        /// uses the default path and domain; pass a [`Cookie`](crate::cookie::Cookie)
        /// to match a custom scope. Incoming request values stay unchanged.
        ///
        /// ```
        /// use laravel::Response;
        /// use laravel::cookie::Cookie;
        ///
        /// let response = Response::new("Signed out")
        ///     .without_cookie("remember")
        ///     .without_cookie(Cookie::new("tour", "").path("/admin"));
        /// ```
        pub fn without_cookie(mut self, cookie: impl Into<$crate::cookie::Cookie>) -> Self {
            $crate::cookie::attach(&mut self, cookie.into(), true);
            self
        }

        /// Send a header with the response, like PHP Laravel's `header`. It
        /// replaces any of the same name, including one the response would
        /// otherwise have:
        ///
        /// ```
        /// use laravel::view::{View, view};
        ///
        /// async fn report() -> View {
        ///     view("reports.show", ()).with_header("cache-control", "no-store")
        /// }
        /// ```
        ///
        /// # Panics
        ///
        /// Panics when the name or value isn't a valid header.
        #[track_caller]
        pub fn with_header<K, V>(mut self, name: K, value: V) -> Self
        where
            K: TryInto<::http::HeaderName>,
            K::Error: ::std::fmt::Debug,
            V: TryInto<::http::HeaderValue>,
            V::Error: ::std::fmt::Debug,
        {
            let (name, value) = $crate::http::response_headers::header(name, value);
            $crate::http::response_headers::HeaderTarget::header_map(&mut self).insert(name, value);
            self
        }

        /// Send several headers with the response, like PHP Laravel's
        /// `withHeaders`: `.with_headers([("x-one", "1"), ("x-two", "2")])`.
        ///
        /// # Panics
        ///
        /// Panics when a name or value isn't a valid header.
        #[track_caller]
        pub fn with_headers<K, V>(mut self, headers: impl IntoIterator<Item = (K, V)>) -> Self
        where
            K: TryInto<::http::HeaderName>,
            K::Error: ::std::fmt::Debug,
            V: TryInto<::http::HeaderValue>,
            V::Error: ::std::fmt::Debug,
        {
            for (name, value) in headers {
                let (name, value) = $crate::http::response_headers::header(name, value);
                $crate::http::response_headers::HeaderTarget::header_map(&mut self).insert(name, value);
            }
            self
        }

        /// Trigger an event in the browser as the response arrives, for an
        /// `hx-trigger` or a script to listen for (`HX-Trigger`). Events add
        /// up: `.with_hx_trigger("saved").with_hx_trigger("refresh-count")`.
        pub fn with_hx_trigger(mut self, event: impl Into<String>) -> Self {
            $crate::htmx::response::trigger(
                &mut self,
                $crate::htmx::response::Timing::Received,
                event.into(),
                None::<()>,
            );
            self
        }

        /// Trigger an event with a detail, any `Serialize` value, which a
        /// script reads from `event.detail` (`HX-Trigger`):
        /// `.with_hx_trigger_detail("toast", "Saved!")`. A detail that can't
        /// be serialized fails the response.
        pub fn with_hx_trigger_detail(mut self, event: impl Into<String>, detail: impl ::serde::Serialize) -> Self {
            $crate::htmx::response::trigger(
                &mut self,
                $crate::htmx::response::Timing::Received,
                event.into(),
                Some(detail),
            );
            self
        }

        /// Trigger an event once the response is swapped in
        /// (`HX-Trigger-After-Swap`).
        pub fn with_hx_trigger_after_swap(mut self, event: impl Into<String>) -> Self {
            $crate::htmx::response::trigger(
                &mut self,
                $crate::htmx::response::Timing::AfterSwap,
                event.into(),
                None::<()>,
            );
            self
        }

        /// Trigger an event once the swapped content settles
        /// (`HX-Trigger-After-Settle`).
        pub fn with_hx_trigger_after_settle(mut self, event: impl Into<String>) -> Self {
            $crate::htmx::response::trigger(
                &mut self,
                $crate::htmx::response::Timing::AfterSettle,
                event.into(),
                None::<()>,
            );
            self
        }

        /// Swap the response into another element than the request's target,
        /// by CSS selector (`HX-Retarget`): `.with_hx_retarget("#errors")`.
        pub fn with_hx_retarget(mut self, selector: impl AsRef<str>) -> Self {
            $crate::htmx::response::text(&mut self, "hx-retarget", selector.as_ref());
            self
        }

        /// Swap the response another way, such as `outerHTML`, `beforeend`
        /// or `none` (`HX-Reswap`).
        pub fn with_hx_reswap(mut self, swap: impl AsRef<str>) -> Self {
            $crate::htmx::response::text(&mut self, "hx-reswap", swap.as_ref());
            self
        }

        /// Swap in only part of the response, by CSS selector (`HX-Reselect`).
        pub fn with_hx_reselect(mut self, selector: impl AsRef<str>) -> Self {
            $crate::htmx::response::text(&mut self, "hx-reselect", selector.as_ref());
            self
        }

        /// Push a URL onto the browser's history (`HX-Push-Url`), or, with
        /// `"false"`, keep htmx from pushing one.
        pub fn with_hx_push_url(mut self, url: impl AsRef<str>) -> Self {
            $crate::htmx::response::url(&mut self, "hx-push-url", url.as_ref());
            self
        }

        /// Replace the browser's URL without a history entry
        /// (`HX-Replace-Url`), or, with `"false"`, keep htmx from replacing it.
        pub fn with_hx_replace_url(mut self, url: impl AsRef<str>) -> Self {
            $crate::htmx::response::url(&mut self, "hx-replace-url", url.as_ref());
            self
        }

        /// Have htmx load a path like a boosted link, without a full page
        /// load (`HX-Location`). [`htmx::location`](crate::htmx::location)
        /// makes a response of just that, with htmx's options.
        pub fn with_hx_location(mut self, path: impl AsRef<str>) -> Self {
            $crate::htmx::response::url(&mut self, "hx-location", path.as_ref());
            self
        }

        /// Navigate to a URL with a full page load (`HX-Redirect`). After an
        /// htmx request, the `web` group turns a redirect into this, so a
        /// `Redirect` usually does it for you.
        pub fn with_hx_redirect(mut self, url: impl AsRef<str>) -> Self {
            $crate::htmx::response::url(&mut self, "hx-redirect", url.as_ref());
            self
        }

        /// Reload the whole page (`HX-Refresh`).
        pub fn with_hx_refresh(mut self) -> Self {
            $crate::htmx::response::text(&mut self, "hx-refresh", "true");
            self
        }
    };
}

pub(crate) use header_methods;

/// Cookie, header and `with_hx_*` methods for responses
/// that aren't Laravel Omega's, such as `Json`, strings and tuples: each
/// makes the response a [`Response`], which has the rest of the methods.
/// Laravel Omega's own responses have these methods themselves, returning
/// their own type.
///
/// ```
/// use laravel::http::{Json, ResponseExt};
///
/// async fn status() -> laravel::Response {
///     Json(["ok"]).with_header("cache-control", "no-store")
/// }
/// ```
///
/// It's in [`laravel::prelude`](crate::prelude).
pub trait ResponseExt: IntoResponse + Sized {
    /// Send a cookie with this response, replacing the same name, path and domain.
    ///
    /// ```
    /// use laravel::http::{Json, ResponseExt};
    ///
    /// let response = Json(["ok"]).with_cookie(("theme", "dark"));
    /// ```
    fn with_cookie(self, cookie: impl Into<crate::cookie::Cookie>) -> Response {
        Response::new(self).with_cookie(cookie)
    }

    /// Remove a browser cookie. Pass a name, or a [`Cookie`](crate::cookie::Cookie)
    /// with the path and domain used when setting it.
    ///
    /// ```
    /// use laravel::http::ResponseExt;
    ///
    /// let response = "Signed out".without_cookie("remember");
    /// ```
    fn without_cookie(self, cookie: impl Into<crate::cookie::Cookie>) -> Response {
        Response::new(self).without_cookie(cookie)
    }

    /// Send a header with the response. It replaces any of the same name.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    fn with_header<K, V>(self, name: K, value: V) -> Response
    where
        K: TryInto<HeaderName>,
        K::Error: fmt::Debug,
        V: TryInto<HeaderValue>,
        V::Error: fmt::Debug,
    {
        Response::new(self).with_header(name, value)
    }

    /// Send several headers with the response.
    ///
    /// # Panics
    ///
    /// Panics when a name or value isn't a valid header.
    #[track_caller]
    fn with_headers<K, V>(self, headers: impl IntoIterator<Item = (K, V)>) -> Response
    where
        K: TryInto<HeaderName>,
        K::Error: fmt::Debug,
        V: TryInto<HeaderValue>,
        V::Error: fmt::Debug,
    {
        Response::new(self).with_headers(headers)
    }

    /// Trigger an event in the browser (`HX-Trigger`).
    fn with_hx_trigger(self, event: impl Into<String>) -> Response {
        Response::new(self).with_hx_trigger(event)
    }

    /// Trigger an event with a detail (`HX-Trigger`).
    fn with_hx_trigger_detail(self, event: impl Into<String>, detail: impl serde::Serialize) -> Response {
        Response::new(self).with_hx_trigger_detail(event, detail)
    }

    /// Trigger an event once the response is swapped in (`HX-Trigger-After-Swap`).
    fn with_hx_trigger_after_swap(self, event: impl Into<String>) -> Response {
        Response::new(self).with_hx_trigger_after_swap(event)
    }

    /// Trigger an event once the swapped content settles (`HX-Trigger-After-Settle`).
    fn with_hx_trigger_after_settle(self, event: impl Into<String>) -> Response {
        Response::new(self).with_hx_trigger_after_settle(event)
    }

    /// Swap the response into another element (`HX-Retarget`).
    fn with_hx_retarget(self, selector: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_retarget(selector)
    }

    /// Swap the response another way (`HX-Reswap`).
    fn with_hx_reswap(self, swap: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_reswap(swap)
    }

    /// Swap in only part of the response (`HX-Reselect`).
    fn with_hx_reselect(self, selector: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_reselect(selector)
    }

    /// Push a URL onto the browser's history (`HX-Push-Url`).
    fn with_hx_push_url(self, url: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_push_url(url)
    }

    /// Replace the browser's URL (`HX-Replace-Url`).
    fn with_hx_replace_url(self, url: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_replace_url(url)
    }

    /// Have htmx load a path like a boosted link (`HX-Location`).
    fn with_hx_location(self, path: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_location(path)
    }

    /// Navigate to a URL with a full page load (`HX-Redirect`).
    fn with_hx_redirect(self, url: impl AsRef<str>) -> Response {
        Response::new(self).with_hx_redirect(url)
    }

    /// Reload the whole page (`HX-Refresh`).
    fn with_hx_refresh(self) -> Response {
        Response::new(self).with_hx_refresh()
    }
}

impl<T: IntoResponse> ResponseExt for T {}

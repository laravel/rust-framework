use std::fmt;
use std::panic::Location;
use std::sync::Arc;

use axum::response::IntoResponse;
use http::{HeaderMap, HeaderName, HeaderValue, header};

use super::{HttpResponse, Response};
use crate::error::Error;

/// Send a header in `target`, replacing any of the same name, or fail the
/// response when the name or value isn't a valid header.
#[track_caller]
pub fn insert<K, V>(target: &mut impl HeaderTarget, name: K, value: V)
where
    K: TryInto<HeaderName>,
    V: TryInto<HeaderValue>,
{
    let Ok(name) = name.try_into() else {
        target.fail(format!("a header name given at {} isn't valid", Location::caller()));
        return;
    };
    let Ok(value) = value.try_into() else {
        target.fail(format!("the `{name}` header's value isn't valid"));
        return;
    };

    target.header_map().insert(name, value);
}

/// Send `headers` in `target`, replacing any of the same names it has.
pub fn apply(target: &mut HeaderMap, headers: &HeaderMap) {
    for name in headers.keys() {
        target.remove(name);
    }
    for (name, value) in headers {
        target.append(name, value.clone());
    }
}

/// The headers a response type was given, and the first header that couldn't
/// be sent. That header fails the response, as data a view can't serialize does.
#[derive(Debug, Clone, Default)]
pub struct PendingHeaders {
    map: HeaderMap,
    failure: Option<Arc<str>>,
}

impl PendingHeaders {
    pub(crate) const fn map(&self) -> &HeaderMap {
        &self.map
    }

    pub(crate) const fn map_mut(&mut self) -> &mut HeaderMap {
        &mut self.map
    }

    pub(crate) fn content_type(&mut self, content_type: &str) {
        match HeaderValue::from_str(content_type) {
            Ok(value) => {
                self.map.insert(header::CONTENT_TYPE, value);
            }
            Err(_) => self.fail(format!("the content type `{content_type}` isn't a valid header")),
        }
    }

    pub(crate) fn fail(&mut self, failure: String) {
        self.failure.get_or_insert_with(|| failure.into());
    }

    pub(crate) fn failure(&self) -> Option<Error> {
        self.failure
            .as_deref()
            .map(|failure| Error::msg(500, failure.to_owned()))
    }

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
pub trait HeaderTarget {
    /// The headers to send.
    fn header_map(&mut self) -> &mut HeaderMap;

    /// Fail the response because a header's value couldn't be sent.
    fn fail(&mut self, failure: String);
}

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

macro_rules! header_methods {
    () => {
        /// Send a cookie with this response. A `(name, value)` pair uses
        /// the default attributes. A [`Cookie`](crate::cookie::Cookie) sets its own.
        /// Replaces a cookie with the same name, path and domain.
        ///
        /// ```
        /// use laravel::http::{Redirect, Response};
        ///
        /// let response = Response::new("Saved").with_cookie(("theme", "dark"));
        /// let redirect = Redirect::to("/").with_cookie(("theme", "dark"));
        /// ```
        pub fn with_cookie(mut self, cookie: impl Into<$crate::cookie::Cookie>) -> Self {
            $crate::cookie::attach(&mut self, cookie.into(), false);
            self
        }

        /// Remove a browser cookie by sending an expired cookie. A name
        /// uses the default path and domain. Pass a [`Cookie`](crate::cookie::Cookie)
        /// to match a custom path or domain. Incoming request values stay unchanged.
        ///
        /// ```
        /// use laravel::http::Response;
        /// use laravel::cookie::Cookie;
        ///
        /// let response = Response::new("Signed out")
        ///     .without_cookie("remember")
        ///     .without_cookie(Cookie::new("tour", "").path("/admin"));
        /// ```
        pub fn without_cookie(mut self, cookie: impl Into<$crate::cookie::Removal>) -> Self {
            $crate::cookie::attach(&mut self, cookie.into().0, true);
            self
        }

        /// Send a header with the response, replacing any of the same name,
        /// including one the response would otherwise have:
        ///
        /// ```
        /// use laravel::view::{View, view};
        ///
        /// async fn report() -> View {
        ///     view("reports.show", ()).with_header("cache-control", "no-store")
        /// }
        /// ```
        ///
        /// A name or value that isn't a valid header fails the response with
        /// a `500` error when it's sent.
        #[track_caller]
        pub fn with_header<K, V>(mut self, name: K, value: V) -> Self
        where
            K: TryInto<::http::HeaderName>,
            K::Error: ::std::fmt::Debug,
            V: TryInto<::http::HeaderValue>,
            V::Error: ::std::fmt::Debug,
        {
            $crate::http::response_headers::insert(&mut self, name, value);
            self
        }

        /// Send several headers with the response:
        /// `.with_headers([("x-one", "1"), ("x-two", "2")])`.
        ///
        /// A name or value that isn't a valid header fails the response with
        /// a `500` error when it's sent.
        #[track_caller]
        pub fn with_headers<K, V>(mut self, headers: impl IntoIterator<Item = (K, V)>) -> Self
        where
            K: TryInto<::http::HeaderName>,
            K::Error: ::std::fmt::Debug,
            V: TryInto<::http::HeaderValue>,
            V::Error: ::std::fmt::Debug,
        {
            for (name, value) in headers {
                $crate::http::response_headers::insert(&mut self, name, value);
            }
            self
        }
    };
}

pub(crate) use header_methods;

/// Cookie and header methods for responses that aren't Laravel Omega's,
/// such as `Json`, strings and tuples. Each method turns the response into a
/// [`Response`], which has the rest of the methods. Laravel Omega's own
/// responses have these methods themselves, returning their own type.
///
/// ```
/// use laravel::http::{Json, ResponseExt};
///
/// async fn status() -> laravel::http::Response {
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
    fn without_cookie(self, cookie: impl Into<crate::cookie::Removal>) -> Response {
        Response::new(self).without_cookie(cookie)
    }

    /// Send a header with the response. It replaces any of the same name.
    /// A name or value that isn't a valid header makes the response a `500` error.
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
    /// A name or value that isn't a valid header makes the response a `500` error.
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
}

impl<T: IntoResponse> ResponseExt for T {}

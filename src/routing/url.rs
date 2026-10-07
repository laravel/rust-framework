//! Generating URLs.

use std::fmt::Write;

use super::handler::{HandlerId, RouteHandler};
use crate::context::Context;
use crate::error::Result;

/// The absolute URL of the route a handler handles.
///
/// Parameters fill domain placeholders first, then the path: a single value, a tuple of
/// values in order, or `[("name", value)]` pairs. Named parameters that
/// aren't in the domain or URI are added to the query string. Trailing optional
/// parameters may be omitted.
///
/// ```no_run
/// # mod users { pub async fn index() {} pub async fn show() {} }
/// # mod comments { pub async fn show() {} }
/// # fn handler() -> laravel::Result<()> {
/// let url = laravel::url::route(users::show, 1)?;                     // http://localhost/users/1
/// let url = laravel::url::route(comments::show, (1, 2))?;             // http://localhost/posts/1/comments/2
/// let url = laravel::url::route(users::index, [("page", 2)])?;        // http://localhost/users?page=2
/// # Ok(())
/// # }
/// ```
///
/// Links follow a route when its URI changes, and renaming or removing
/// its handler is a compile error.
///
/// # Errors
///
/// Fails when the handler handles no route, or routes with different URIs or domains,
/// or when a parameter is missing.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
/// Outside of a request, URLs start with `APP_URL`.
#[track_caller]
pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Result<String>
where
    H: RouteHandler<T>,
{
    let context = Context::expect("laravel::url::route()");
    let destination = context
        .routes()
        .destination(HandlerId::of(handler), parameters.into_params(), context.root())?;

    Ok(destination.url())
}

/// The absolute URL of the route whose handler's path ends with `name`, such
/// as `posts::show`: templates' `route(..)`, since they can't name the
/// handler itself.
#[cfg(feature = "minijinja")]
pub(crate) fn route_named(name: &str, params: Params) -> Result<String> {
    let context = Context::expect("route()");
    let destination = context.routes().destination_named(name, params, context.root())?;

    Ok(destination.url())
}

/// The absolute URL of a path: `url("/about")` is `http://localhost/about`.
/// Outside of a request, it starts with `APP_URL`.
///
/// As with PHP Laravel's `url()`, a URL is returned as it is, such as
/// `https://laravel.com` or `mailto:taylor@laravel.com`, and trailing
/// slashes are trimmed: `url("/")` is `http://localhost`.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn to(path: &str) -> String {
    let context = Context::expect("laravel::url::to()");

    if is_url(path) {
        return path.to_owned();
    }

    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let path = path.trim_matches('/');
    let mut url = context.root().to_owned();
    if !path.is_empty() {
        url.push('/');
        url.push_str(path);
    }
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    url
}

/// Whether a path is a URL already, as PHP Laravel's `isValidUrl` decides.
fn is_url(path: &str) -> bool {
    ["#", "//", "http://", "https://", "mailto:", "tel:", "sms:"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
        || path.split_once("://").is_some_and(|(scheme, _)| {
            !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
        })
}

/// The URL of a package's asset, registered with
/// [`Routing::assets`](crate::foundation::Routing::assets):
/// `vendor_asset("inspire", "inspire.css")` is
/// `http://localhost/vendor/inspire/inspire.css?id=3f9a…`.
///
/// The `id` is a hash of the file, so the URL changes when the file does,
/// and browsers may cache it for good. A missing asset's URL has none.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn vendor_asset(namespace: &str, path: &str) -> String {
    let context = Context::expect("laravel::url::vendor_asset()");
    let url = format!("{}/vendor/{namespace}/{}", context.root(), path.trim_start_matches('/'));

    match context.assets().hash(namespace, path.trim_start_matches('/')) {
        Some(hash) => format!("{url}?id={hash}"),
        None => url,
    }
}

/// A value that can fill a route parameter.
///
/// Implement it for your own types, such as models, to pass them directly:
/// `route(users::show, &user)`.
pub trait RouteParam {
    /// The value, as it appears in the URL (before encoding).
    fn to_route_param(&self) -> String;
}

macro_rules! display_route_param {
    ($($type:ty),*) => {
        $(impl RouteParam for $type {
            fn to_route_param(&self) -> String {
                self.to_string()
            }
        })*
    };
}

display_route_param!(
    str, String, u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
);

impl<T: RouteParam + ?Sized> RouteParam for &T {
    fn to_route_param(&self) -> String {
        (**self).to_route_param()
    }
}

/// Route parameters, by position and by name.
#[derive(Debug, Default)]
pub struct Params {
    pub(crate) positional: Vec<String>,
    pub(crate) named: Vec<(String, String)>,
}

impl Params {
    pub(super) fn take(&mut self, name: &str) -> Option<String> {
        match self.named.iter().position(|(key, _)| key == name) {
            Some(index) => Some(self.named.remove(index).1),
            None if !self.positional.is_empty() => Some(self.positional.remove(0)),
            None => None,
        }
    }
}

/// Conversion into route [`Params`]: implemented for `()`, a single
/// [`RouteParam`], tuples of them, and arrays or vectors of `(name, value)` pairs.
pub trait RouteParams {
    /// Convert into parameters.
    fn into_params(self) -> Params;
}

impl RouteParams for () {
    fn into_params(self) -> Params {
        Params::default()
    }
}

impl<T: RouteParam> RouteParams for T {
    fn into_params(self) -> Params {
        Params {
            positional: vec![self.to_route_param()],
            named: Vec::new(),
        }
    }
}

macro_rules! tuple_route_params {
    ($($name:ident),+) => {
        impl<$($name: RouteParam),+> RouteParams for ($($name,)+) {
            #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
            fn into_params(self) -> Params {
                let ($($name,)+) = self;
                Params { positional: vec![$($name.to_route_param()),+], named: Vec::new() }
            }
        }
    };
}

tuple_route_params!(A, B);
tuple_route_params!(A, B, C);
tuple_route_params!(A, B, C, D);

impl<K: AsRef<str>, V: RouteParam, const N: usize> RouteParams for [(K, V); N] {
    fn into_params(self) -> Params {
        named(self)
    }
}

impl<K: AsRef<str>, V: RouteParam> RouteParams for Vec<(K, V)> {
    fn into_params(self) -> Params {
        named(self)
    }
}

fn named<K: AsRef<str>, V: RouteParam>(pairs: impl IntoIterator<Item = (K, V)>) -> Params {
    Params {
        positional: Vec::new(),
        named: pairs
            .into_iter()
            .map(|(key, value)| (key.as_ref().to_owned(), value.to_route_param()))
            .collect(),
    }
}

/// Percent-encode a path segment.
pub(crate) fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());

    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }

    encoded
}

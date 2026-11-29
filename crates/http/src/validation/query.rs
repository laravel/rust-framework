use std::ops::{Deref, DerefMut};

use axum::body::Body;
use axum::extract::FromRequestParts;
use http::request::Parts;
use serde::de::DeserializeOwned;

use super::{Rules, Validate};
use crate::http::Request;

/// Which top-level fields of a [`QueryInput`] have a fallback value (`Option`, `Sometimes`,
/// `#[default]`, or `#[serde(default)]`) and are dropped when missing, blank, or invalid.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub enum Lenient {
    /// Every field has a fallback (from a struct-level `#[serde(default)]`).
    All,
    /// The named top-level fields (by primary serde name) have a fallback.
    Fields(&'static [&'static str]),
}

impl Lenient {
    pub(crate) fn contains(self, rules: &Rules, field: &str) -> bool {
        match self {
            Self::All => true,
            Self::Fields(fields) => fields.iter().any(|declared| rules.names(declared).contains(&field)),
        }
    }
}

/// A struct that can be read from a request's query string with [`Query`] or
/// [`Request::query`].
///
/// Mark a struct with `#[laravel::query]` to implement this trait together with `Deserialize` and
/// [`Validate`]. Fields with a fallback (`Option<T>`, `Sometimes<T>`, `#[default]`,
/// `#[default = expr]`, or `#[serde(default)]`) are lenient: missing, blank, or invalid values
/// fall back to `None`, `Missing`, or their default. Fields without a fallback are required and
/// fail with `400 Bad Request` when missing or invalid.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be read from a query string",
    label = "`{Self}` doesn't implement `QueryInput`",
    note = "mark `{Self}` with `#[laravel::query]`"
)]
pub trait QueryInput: Validate {
    /// The fields of this query struct that have a fallback and are dropped when invalid.
    #[doc(hidden)]
    fn __lenient() -> Lenient {
        Lenient::Fields(&[])
    }
}

/// Request query string parameters parsed into `T`.
///
/// Mark `T` with `#[laravel::query]`. `Query<T>` reads only the query string (ignoring the body)
/// and doesn't consume the request body, so it may appear in any position in a handler's arguments,
/// including before [`Valid`](super::Valid) or [`Request`].
///
/// Fields with a fallback (`Option<T>`, `#[default]`, `#[default = expr]`, or `#[serde(default)]`)
/// are lenient: missing, blank (`?q=`), or invalid (`?page=abc`) values fall back to `None` or
/// their default. Fields without a fallback are required and fail with `400 Bad Request`.
///
/// ```
/// use laravel::prelude::*;
///
/// #[laravel::query]
/// pub struct Search {
///     #[default]
///     q: String,
///     #[default = 1]
///     page: u32,
/// }
///
/// pub async fn index(Query(search): Query<Search>) -> String {
///     format!("Searching for '{}' on page {}", search.q, search.page)
/// }
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Query<T: QueryInput>(pub T);

impl<T: QueryInput> Deref for Query<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: QueryInput> DerefMut for Query<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<S, T> FromRequestParts<S> for Query<T>
where
    S: Send + Sync,
    T: DeserializeOwned + QueryInput,
{
    type Rejection = crate::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> crate::Result<Self> {
        // Move `parts` into a temporary body-less `Request` so `Query<T>` shares the exact same
        // implementation as `Request::query::<T>()` (including route/user rules), and always
        // restore `parts` on completion or cancellation.
        struct RestoreParts<'a> {
            slot: &'a mut Parts,
            request: Option<Request>,
        }

        impl Drop for RestoreParts<'_> {
            fn drop(&mut self) {
                if let Some(request) = self.request.take() {
                    let (restored, _) = request.into_http().into_parts();
                    *self.slot = restored;
                }
            }
        }

        let placeholder = http::Request::new(()).into_parts().0;
        let owned = std::mem::replace(parts, placeholder);
        let guard = RestoreParts {
            slot: parts,
            request: Some(Request::from_http(http::Request::from_parts(owned, Body::empty()))),
        };
        let query = guard
            .request
            .as_ref()
            .expect("request stays present until drop")
            .query::<T>()
            .await?;
        drop(guard);

        Ok(Self(query))
    }
}

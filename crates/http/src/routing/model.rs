use std::any::type_name;
use std::future::Future;
use std::ops::{Deref, DerefMut};

use axum::extract::FromRequestParts;
use http::request::Parts;
use serde::de::DeserializeOwned;

use super::CurrentRoute;
use super::params::parse;
use crate::OrAbort;
use crate::error::{Error, Result};

/// A record that a route parameter names, such as the post in `/posts/{post}`.
///
/// Implement this trait to take the record as a handler argument with [`Bound`], or to find it
/// with [`Request::model`](crate::http::Request::model). `#[model]` implements it for database
/// models. For other types, implement it yourself:
///
/// ```no_run
/// # #[derive(Clone)] pub struct Post { pub id: i64, pub user_id: i64, pub title: String }
/// # pub struct Posts;
/// # impl Posts { async fn find(&self, id: i64) -> laravel::Result<Option<Post>> { Ok(None) } }
/// use laravel::routing::{Bound, Parent, RouteModel, Scoped};
///
/// impl RouteModel for Post {
///     const PARAMETER: &'static str = "post";
///     type Key = i64;
///
///     async fn find(id: i64) -> laravel::Result<Option<Self>> {
///         laravel::resolve::<Posts>().await?.find(id).await
///     }
///
///     // Under `/users/{user}/posts/{post}`, only the user's posts match. Under any other
///     // parent, none do, so a scoped route responds with a 404.
///     async fn find_scoped(id: i64, parent: Parent<'_>) -> laravel::Result<Scoped<Self>> {
///         let user_id = match parent.name() {
///             "user" => parent.value().parse::<i64>().ok(),
///             _ => None,
///         };
///         let Some(user_id) = user_id else {
///             return Ok(Scoped::Found(None));
///         };
///
///         Ok(Scoped::Found(Self::find(id).await?.filter(|post| post.user_id == user_id)))
///     }
/// }
///
/// // GET /posts/{post}
/// pub async fn show(Bound(post): Bound<Post>) -> String {
///     post.title
/// }
/// ```
///
/// A request finds each record once. [`Bound`], `Request::model`, and a form type's
/// [`authorize`](crate::validation::ValidatesRequest::authorize) share the record that whichever
/// runs first finds.
pub trait RouteModel: Clone + Send + Sync + 'static {
    /// The route parameter that [`Bound`] finds the record by, such as `"post"` for
    /// `/posts/{post}`.
    const PARAMETER: &'static str;

    /// The type of the parameter's value, such as `i64` or `String`.
    type Key: DeserializeOwned + Send + 'static;

    /// The record with this key, or `None` when no record has it.
    ///
    /// # Errors
    ///
    /// Fails when the record can't be looked up, such as when the database is down.
    fn find(key: Self::Key) -> impl Future<Output = Result<Option<Self>>> + Send;

    /// The record with this key among the records that `parent` owns, for a route that scopes
    /// its bindings, as [`scope_bindings`](crate::routing::Route::scope_bindings) does.
    ///
    /// This method has no default, so every implementation decides how it behaves under a
    /// scoped route: return [`Scoped::Found`] with the result of a lookup narrowed to `parent`,
    /// or [`Scoped::Unscoped`] to find the record by [`find`](Self::find) alone. `#[model]`
    /// implements it from the model's relationships.
    ///
    /// # Errors
    ///
    /// Fails when the record or its parent can't be looked up.
    fn find_scoped(key: Self::Key, parent: Parent<'_>) -> impl Future<Output = Result<Scoped<Self>>> + Send;

    /// The record that `param` names, among the records owned by `parents`, which are the
    /// parameters before it. By default, this parses the key and calls
    /// [`find_scoped`](Self::find_scoped) when there are parents, or [`find`](Self::find)
    /// otherwise. `#[model]` also finds the record by the field the route names, as
    /// `{post:slug}` does.
    #[doc(hidden)]
    fn __find_in_route<'a>(
        param: &'a __Parameter,
        parents: &'a [__Parameter],
    ) -> impl Future<Output = Result<Option<Self>>> + Send + 'a {
        async move {
            let Some((parent, ancestors)) = parents.split_last() else {
                return Self::find(route_key::<Self>(param)?).await;
            };
            let parent = Parent {
                child: param,
                param: parent,
                ancestors,
            };
            match Self::find_scoped(route_key::<Self>(param)?, parent).await? {
                Scoped::Found(found) => Ok(found),
                Scoped::Unscoped => Self::find(route_key::<Self>(param)?).await,
            }
        }
    }
}

/// What [`RouteModel::find_scoped`] found under a scoped route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scoped<T> {
    /// The result of a lookup narrowed to the parent: `None` when the parent owns no record with
    /// the key, which responds with a `404`.
    Found(Option<T>),
    /// The record doesn't belong to the parent, so the route finds it by
    /// [`RouteModel::find`] alone, as if the route didn't scope its bindings.
    Unscoped,
}

/// The route parameter before the one being bound, under a route that scopes its bindings, such
/// as `{user}` in `/users/{user}/posts/{post}`.
#[derive(Debug, Clone, Copy)]
pub struct Parent<'a> {
    child: &'a __Parameter,
    param: &'a __Parameter,
    ancestors: &'a [__Parameter],
}

impl<'a> Parent<'a> {
    /// The parent's parameter name, such as `"user"`.
    #[must_use]
    pub fn name(&self) -> &'a str {
        &self.param.name
    }

    /// The parent's raw parameter value, as the URL holds it.
    #[must_use]
    pub fn value(&self) -> &'a str {
        &self.param.value
    }

    /// Whether the parent is the parameter that `P` binds, as `{user}` is for a `User`.
    #[must_use]
    pub fn is<P: RouteModel>(&self) -> bool {
        self.param.name == P::PARAMETER
    }

    /// The parent's record, found once per request and scoped to its own parents in turn.
    ///
    /// # Errors
    ///
    /// Fails with a `404` when no record matches, or when loading it fails.
    pub async fn find<P: RouteModel>(&self) -> Result<P> {
        find_at(self.param, self.ancestors).await
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __parts(&self) -> (&'a __Parameter, &'a __Parameter, &'a [__Parameter]) {
        (self.child, self.param, self.ancestors)
    }
}

fn route_key<T: RouteModel>(param: &__Parameter) -> Result<T::Key> {
    match &param.field {
        Some(field) => Err(crate::error::fail(format!(
            "can't find a `{}` by `{field}`: only a `#[model]` is found by the field a route names, as in `{{post:slug}}`",
            type_name::<T>()
        ))),
        None => parse::<T::Key>(&[(param.name.clone(), param.value.clone())], |error| {
            format!(
                "the `{}` route parameter doesn't fit `{}`: {error}",
                param.name,
                type_name::<T::Key>()
            )
        }),
    }
}

/// A route parameter, and the field that route model binding uses to find its record when the
/// route names one, as `{post:slug}` names `slug`.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct __Parameter {
    pub name: String,
    pub value: String,
    pub field: Option<String>,
    /// Whether the route calls `scope_bindings`, rather than scoping only parameters with a
    /// custom key.
    pub scope_bindings: bool,
}

/// A handler argument that holds the record named by the route's [`RouteModel::PARAMETER`]. It
/// dereferences to the record.
///
/// A key that doesn't parse, such as `/posts/laravel` for an `i64` key, responds with a `404`, and so
/// does a key that names no record. An error from [`RouteModel::find`] becomes the response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Bound<T>(pub T);

impl<T: RouteModel, S: Send + Sync> FromRequestParts<S> for Bound<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        find(parts, T::PARAMETER).await.map(Self)
    }
}

impl<T> Deref for Bound<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Bound<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// The `T` that the route parameter `name` holds the key of, found once per request.
///
/// # Errors
///
/// Fails when no route matched, the parameter is missing, loading the model fails, or no record
/// exists.
pub async fn find<T: RouteModel>(parts: &Parts, name: &str) -> Result<T> {
    let (param, parents) = located(parts, name, type_name::<T>())?;

    find_at(&param, &parents).await
}

/// The route parameter `name`, and the parameters before it when the route scopes its binding to
/// them. `model` names the type to find, for error messages. This function isn't generic, so it
/// compiles once for every model.
fn located(parts: &Parts, name: &str, model: &str) -> Result<(__Parameter, Vec<__Parameter>)> {
    CurrentRoute::with_from_parts(parts, |route| {
        let mut params: Vec<__Parameter> = route
            .params()
            .iter()
            .map(|(name, value)| __Parameter {
                name: name.clone(),
                value: value.clone(),
                field: route.field(name).map(str::to_owned),
                scope_bindings: route.scopes_all_bindings(),
            })
            .collect();
        let Some(index) = params.iter().position(|param| param.name == name) else {
            return Err(crate::error::fail(format!(
                "can't find a `{model}`: the route has no `{name}` parameter; to find it by another parameter, \
                 call `request.model(\"...\")`"
            )));
        };
        let param = params.remove(index);
        params.truncate(index);
        if !route.scopes_binding(&param) {
            params.clear();
        } else if let Some(unscoped) = params.iter().rposition(|parent| !route.scopes_binding(parent)) {
            // Stop the ancestor chain at the nearest parent that binds independently...
            params.drain(..unscoped);
        }

        Ok((param, params))
    })
    .ok_or_else(|| crate::error::fail(format!("can't find a `{model}`: no route has matched")))?
}

/// The `T` that `param` names, among the records owned by `parents`, which are the parameters
/// before it.
///
/// # Errors
///
/// Fails with a `404` when no matching record exists, or when loading the model fails.
pub async fn find_at<T: RouteModel>(param: &__Parameter, parents: &[__Parameter]) -> Result<T> {
    let found = crate::once_for((param.clone(), parents.to_vec()), |(param, parents)| async move {
        T::__find_in_route(&param, &parents).await
    })
    .await?;

    found.or_abort(404)
}

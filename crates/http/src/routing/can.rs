use std::future::Future;
use std::marker::PhantomData;

use super::RouteModel;
use crate::auth::{Ability, Authenticatable};
use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

/// The route parameters that a route's [`can`](super::Route::can) reads, one name per model
/// argument of the policy method: `"post"`, `("post", "category")`, or `()` when the method takes
/// no model.
///
/// [`Route::can`](super::Route::can) and [`RouteGroup::can`](super::RouteGroup::can) take this
/// trait's implementations, so you never name it.
pub trait RouteParameters {
    /// The parameter names, in the policy method's argument order.
    #[doc(hidden)]
    fn route_parameters(self) -> Vec<&'static str>;
}

impl RouteParameters for &'static str {
    fn route_parameters(self) -> Vec<&'static str> {
        vec![self]
    }
}

impl RouteParameters for () {
    fn route_parameters(self) -> Vec<&'static str> {
        vec![]
    }
}

impl RouteParameters for (&'static str, &'static str) {
    fn route_parameters(self) -> Vec<&'static str> {
        vec![self.0, self.1]
    }
}

impl RouteParameters for (&'static str, &'static str, &'static str) {
    fn route_parameters(self) -> Vec<&'static str> {
        vec![self.0, self.1, self.2]
    }
}

/// The records that a policy method takes, loaded from the route parameters that
/// [`RouteParameters`] names. Each policy method's argument type has one implementation, so a
/// route's `can` knows which models to load without naming them.
#[doc(hidden)]
pub trait RouteModels: Sized {
    /// Finds the records in the matched route's parameters.
    fn load(request: &Request, parameters: &[&'static str]) -> impl Future<Output = Result<Self>> + Send;
}

impl RouteModels for () {
    async fn load(_: &Request, _: &[&'static str]) -> Result<Self> {
        Ok(())
    }
}

impl<M: RouteModel> RouteModels for (M,) {
    async fn load(request: &Request, parameters: &[&'static str]) -> Result<Self> {
        Ok((find(request, parameters[0]).await?,))
    }
}

impl<M: RouteModel, N: RouteModel> RouteModels for (M, N) {
    async fn load(request: &Request, parameters: &[&'static str]) -> Result<Self> {
        Ok((find(request, parameters[0]).await?, find(request, parameters[1]).await?))
    }
}

impl<M: RouteModel, N: RouteModel, O: RouteModel> RouteModels for (M, N, O) {
    async fn load(request: &Request, parameters: &[&'static str]) -> Result<Self> {
        Ok((
            find(request, parameters[0]).await?,
            find(request, parameters[1]).await?,
            find(request, parameters[2]).await?,
        ))
    }
}

/// The record that `name` binds, or a `404` when the route has no such parameter rather than the
/// `500` that [`Request::model`] gives: the URL names no page either way.
async fn find<M: RouteModel>(request: &Request, name: &str) -> Result<M> {
    if request.route(name).is_none() {
        return Err(crate::abort(404));
    }

    request.model(name).await
}

/// A policy method that a route checks with [`Route::can`](super::Route::can), including the
/// records that its arguments come from route parameters.
///
/// The implementations follow a policy method's arguments, and `Models` records the record types
/// in a tuple, such as `(Post,)`, so [`Route::can`](super::Route::can) can load them before it
/// calls [`Request::authorize`]. You never name this trait.
#[doc(hidden)]
pub trait RouteAbility<U, Models, Marker>: Copy + Send + Sync {
    /// How many route parameters the method's records come from.
    const PARAMETERS: usize;

    /// Checks the request against the policy method, returning the denial as `authorize` does.
    fn authorize<'a>(
        self,
        request: &'a Request,
        parameters: &'a [&'static str],
    ) -> impl Future<Output = Result<()>> + Send + 'a;
}

impl<U, Marker, F> RouteAbility<U, (), Marker> for F
where
    U: Authenticatable,
    Marker: 'static,
    F: Ability<U, (), Marker> + Copy + Send + Sync + 'static,
{
    const PARAMETERS: usize = 0;

    async fn authorize(self, request: &Request, _: &[&'static str]) -> Result<()> {
        request.authorize(self, ()).await
    }
}

impl<U, M, Marker, F> RouteAbility<U, (M,), Marker> for F
where
    U: Authenticatable,
    M: RouteModel,
    Marker: 'static,
    F: for<'a> Ability<U, &'a M, Marker> + Copy + Send + Sync + 'static,
{
    const PARAMETERS: usize = 1;

    async fn authorize(self, request: &Request, parameters: &[&'static str]) -> Result<()> {
        let (model,) = <(M,) as RouteModels>::load(request, parameters).await?;

        request.authorize(self, &model).await
    }
}

impl<U, M, N, Marker, F> RouteAbility<U, (M, N), Marker> for F
where
    U: Authenticatable,
    M: RouteModel,
    N: RouteModel,
    Marker: 'static,
    F: for<'a, 'b> Ability<U, (&'a M, &'b N), Marker> + Copy + Send + Sync + 'static,
{
    const PARAMETERS: usize = 2;

    async fn authorize(self, request: &Request, parameters: &[&'static str]) -> Result<()> {
        let (first, second) = <(M, N) as RouteModels>::load(request, parameters).await?;

        request.authorize(self, (&first, &second)).await
    }
}

impl<U, M, N, O, Marker, F> RouteAbility<U, (M, N, O), Marker> for F
where
    U: Authenticatable,
    M: RouteModel,
    N: RouteModel,
    O: RouteModel,
    Marker: 'static,
    F: for<'a, 'b, 'c> Ability<U, (&'a M, &'b N, &'c O), Marker> + Copy + Send + Sync + 'static,
{
    const PARAMETERS: usize = 3;

    async fn authorize(self, request: &Request, parameters: &[&'static str]) -> Result<()> {
        let (first, second, third) = <(M, N, O) as RouteModels>::load(request, parameters).await?;

        request.authorize(self, (&first, &second, &third)).await
    }
}

/// The middleware behind [`Route::can`](super::Route::can): loads the policy method's records
/// from the route parameters and checks the request before the handler runs.
struct Can<F, U, Models, Marker> {
    ability: F,
    parameters: Box<[&'static str]>,
    #[expect(
        clippy::type_complexity,
        reason = "the phantom ties the middleware to the types that its ability was checked with"
    )]
    marker: PhantomData<fn() -> (U, Models, Marker)>,
}

impl<F, U, Models, Marker> Can<F, U, Models, Marker>
where
    U: Authenticatable,
    Models: RouteModels + 'static,
    Marker: 'static,
    F: RouteAbility<U, Models, Marker> + 'static,
{
    fn of(ability: F, parameters: impl RouteParameters) -> Self {
        let parameters = parameters.route_parameters();

        assert_eq!(
            parameters.len(),
            <F as RouteAbility<U, Models, Marker>>::PARAMETERS,
            "`can` takes one route parameter per model argument of the policy method"
        );

        Self {
            ability,
            parameters: parameters.into_boxed_slice(),
            marker: PhantomData,
        }
    }
}

impl<F, U, Models, Marker> Middleware for Can<F, U, Models, Marker>
where
    U: Authenticatable,
    Models: RouteModels + 'static,
    Marker: 'static,
    F: RouteAbility<U, Models, Marker> + 'static,
{
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        self.ability.authorize(&request, &self.parameters).await?;

        Ok(next.run(request).await)
    }
}

/// The middleware that [`Route::can`](super::Route::can) and
/// [`RouteGroup::can`](super::RouteGroup::can) attach.
pub(super) fn middleware<U, Models, Marker, F>(ability: F, parameters: impl RouteParameters) -> impl Middleware
where
    U: Authenticatable,
    Models: RouteModels + 'static,
    Marker: 'static,
    F: RouteAbility<U, Models, Marker> + 'static,
{
    Can::of(ability, parameters)
}

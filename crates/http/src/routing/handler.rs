use std::any::{TypeId, type_name};

use axum::extract::{FromRequest, FromRequestParts};
use axum::routing::{MethodFilter, MethodRouter};

use crate::http::IntoResponse;

/// A function that identifies the routes it handles, such as `users::show`, so you can link to
/// those routes with [`url::route`](crate::url::route).
///
/// Every function and closure with up to sixteen arguments implements this trait. Unlike
/// [`Handler`], it doesn't check the arguments or the return type, so a handler can link to its
/// own route, such as to the route's next page.
pub trait RouteHandler<T>: 'static {}

macro_rules! route_handler {
    ($($arg:ident),*) => {
        impl<F, R, $($arg),*> RouteHandler<($($arg,)*)> for F where F: FnOnce($($arg),*) -> R + 'static {}
    };
}

route_handler!();
route_handler!(A1);
route_handler!(A1, A2);
route_handler!(A1, A2, A3);
route_handler!(A1, A2, A3, A4);
route_handler!(A1, A2, A3, A4, A5);
route_handler!(A1, A2, A3, A4, A5, A6);
route_handler!(A1, A2, A3, A4, A5, A6, A7);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);
route_handler!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16);

/// A handler's identity: its type, and its path for error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandlerId {
    type_id: TypeId,
    pub(crate) name: &'static str,
}

impl HandlerId {
    pub fn of<H: RouteHandler<T>, T>(handler: H) -> Self {
        drop(handler);
        Self::of_type::<H>()
    }

    pub(super) fn of_type<H: 'static>() -> Self {
        Self {
            type_id: TypeId::of::<H>(),
            name: type_name::<H>(),
        }
    }
}

/// A function or closure that can handle requests: an async function whose arguments are
/// extractors, such as `Inject<T>`, `Params<T>`, or `Session`, and which returns a response.
///
/// An argument that reads the request body, such as `Valid<T>`, `ValidRequest<T>`, `Json<T>`, or
/// `Request`, must come last. When a function isn't a handler, add
/// [`#[debug_handler]`](macro@crate::routing::debug_handler) to it to see which part is wrong.
///
/// Methods that take `&self` are also handlers when the controller type implements
/// [`StatefulHandler`]. The router resolves the controller from the container as
/// [`Inject<Self>`](crate::container::Inject), then calls the method with `&self` and the remaining
/// extractor arguments.
///
/// ```
/// use laravel::routing::{Router, StatefulHandler};
///
/// struct HomeController;
///
/// impl StatefulHandler for HomeController {}
///
/// impl HomeController {
///     pub async fn index(&self) -> &'static str {
///         "ok"
///     }
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/index", HomeController::index);
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "this function can't handle requests",
    label = "not a handler",
    note = "an argument that reads the request body, such as `Valid<T>`, `ValidRequest<T>`, `Json<T>` or `Request`, must be the last argument",
    note = "every argument must be an extractor, such as `Inject<T>`, `Params<T>`, `Session` or `Auth<T>`, and the handler must be async and return a response",
    note = "add `#[laravel::routing::debug_handler]` to the handler to see which part is wrong"
)]
pub trait Handler<T>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn into_method_router(self, filter: MethodFilter) -> MethodRouter;
}

/// A marker trait for controller structs that handle requests through `&self` methods.
///
/// Registering `route.get("/path", MyController::index)` resolves `MyController` from the container
/// as [`Inject<MyController>`](crate::container::Inject) and calls the method with `&self`.
/// Implement `StatefulHandler` manually, or apply `#[laravel::routing::stateful_handler]` to
/// generate the `impl`. The controller must also be registered in the container (for example with
/// `#[singleton]`) so it can be resolved at request time.
///
/// A controller can hold several services as fields. Register the controller and its services in
/// the container, for example with `#[singleton]` (or `#[bind]`).
///
/// ```
/// use laravel::http::Json;
/// use std::sync::Arc;
///
/// enum Day { TODAY }
///
/// #[derive(serde::Serialize)]
/// struct UserMetricData {
///     total: u32,
///     day: &'static str,
/// }
///
/// #[laravel::container::singleton]
/// struct UserService;
///
/// impl UserService {
///     fn metrics(&self, _day: Day) -> UserMetricData {
///         UserMetricData { total: 10, day: "today" }
///     }
/// }
///
/// #[laravel::container::singleton]
/// struct BillingService;
///
/// #[laravel::container::singleton]
/// struct NotificationService;
///
/// #[laravel::container::singleton]
/// #[laravel::routing::stateful_handler]
/// struct HomeController {
///     #[inject]
///     users: Arc<UserService>,
///     #[inject]
///     billing: Arc<BillingService>,
///     #[inject]
///     notifications: Arc<NotificationService>,
/// }
///
/// impl HomeController {
///     pub async fn index(&self) -> laravel::Result<Json<UserMetricData>> {
///         let metrics = self.users.metrics(Day::TODAY);
///         Ok(Json(metrics))
///         // return json: { "total": 10, "day": "today" }
///     }
/// }
/// ```
///
/// A method's future must be `Send`, as for any handler, so a `!Send` value can't be held across an
/// `.await`:
///
/// ```compile_fail
/// use std::rc::Rc;
/// use laravel::routing::{Router, StatefulHandler};
///
/// struct HomeController;
///
/// impl StatefulHandler for HomeController {}
///
/// impl HomeController {
///     pub async fn index(&self) -> &'static str {
///         let local = Rc::new(1);
///         std::future::ready(()).await;
///         let _ = local;
///         "ok"
///     }
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/", HomeController::index);
/// }
/// ```
///
/// The same applies to a `std::sync::MutexGuard`, which is `!Send`:
///
/// ```compile_fail
/// use std::sync::Mutex;
/// use laravel::routing::{Router, StatefulHandler};
///
/// struct HomeController {
///     value: Mutex<u32>,
/// }
///
/// impl StatefulHandler for HomeController {}
///
/// impl HomeController {
///     pub async fn index(&self) -> &'static str {
///         let guard = self.value.lock().unwrap();
///         std::future::ready(()).await;
///         let _ = *guard;
///         "ok"
///     }
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/", HomeController::index);
/// }
/// ```
///
/// This trait only checks that the type is marked as a stateful handler. It does not prove that the
/// container can resolve it or that its injected fields are configured.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be used as a stateful handler",
    label = "not a stateful handler",
    note = "implement `laravel::routing::StatefulHandler` for `{Self}` and register it in the container"
)]
pub trait StatefulHandler: Send + Sync + 'static {}

// Marker type for `Handler` impls of `&self` methods; keeps them distinct from free-function impls.
#[doc(hidden)]
#[derive(Debug)]
pub struct StatefulHandlerMarker<T>(std::marker::PhantomData<fn() -> T>);

impl<F, Fut> Handler<()> for F
where
    F: FnOnce() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output: IntoResponse> + Send,
{
    fn into_method_router(self, filter: MethodFilter) -> MethodRouter {
        axum::routing::on(filter, move || async move { self().await.into_response().into_http() })
    }
}

// Calls a `&self` method with a borrowed controller. Naming the lifetime in a trait, instead of
// bounding the method with `AsyncFn`, lets the compiler see that the returned future is `Send`.
#[doc(hidden)]
pub trait StatefulMethod<'c, C, Args>: Clone + Send + Sync + 'static {
    type Output;
    type Future: Future<Output = Self::Output> + Send + 'c;

    fn call(&self, controller: &'c C, args: Args) -> Self::Future;
}

impl<'c, F, Fut, C> StatefulMethod<'c, C, ()> for F
where
    F: Fn(&'c C) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future + Send + 'c,
    C: 'c,
{
    type Output = Fut::Output;
    type Future = Fut;

    fn call(&self, controller: &'c C, (): ()) -> Fut {
        self(controller)
    }
}

impl<F, C> Handler<StatefulHandlerMarker<((), C)>> for F
where
    F: for<'c> StatefulMethod<'c, C, ()>,
    for<'c> <F as StatefulMethod<'c, C, ()>>::Output: IntoResponse + 'static,
    C: StatefulHandler,
{
    fn into_method_router(self, filter: MethodFilter) -> MethodRouter {
        axum::routing::on(filter, move |c: crate::container::Inject<C>| async move {
            self.call(&*c, ()).await.into_response().into_http()
        })
    }
}

macro_rules! handler {
    ($($part:ident: $Part:ident),* ; $last:ident: $Last:ident) => {
        impl<F, Fut, M, $($Part,)* $Last> Handler<(M, $($Part,)* $Last)> for F
        where
            F: FnOnce($($Part,)* $Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output: IntoResponse> + Send,
            $($Part: FromRequestParts<()> + Send + 'static,)*
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            fn into_method_router(self, filter: MethodFilter) -> MethodRouter {
                axum::routing::on(filter, move |$($part: $Part,)* $last: $Last| async move {
                    self($($part,)* $last).await.into_response().into_http()
                })
            }
        }

        impl<'c, F, Fut, C, $($Part,)* $Last> StatefulMethod<'c, C, ($($Part,)* $Last,)> for F
        where
            F: Fn(&'c C, $($Part,)* $Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future + Send + 'c,
            C: 'c,
        {
            type Output = Fut::Output;
            type Future = Fut;

            fn call(&self, controller: &'c C, ($($part,)* $last,): ($($Part,)* $Last,)) -> Fut {
                self(controller, $($part,)* $last)
            }
        }

        impl<F, C, M, $($Part,)* $Last> Handler<StatefulHandlerMarker<(M, C, $($Part,)* $Last)>> for F
        where
            F: for<'c> StatefulMethod<'c, C, ($($Part,)* $Last,)>,
            for<'c> <F as StatefulMethod<'c, C, ($($Part,)* $Last,)>>::Output: IntoResponse + 'static,
            C: StatefulHandler,
            $($Part: FromRequestParts<()> + Send + 'static,)*
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            fn into_method_router(self, filter: MethodFilter) -> MethodRouter {
                axum::routing::on(filter, move |c: crate::container::Inject<C>, $($part: $Part,)* $last: $Last| async move {
                    self.call(&*c, ($($part,)* $last,)).await.into_response().into_http()
                })
            }
        }
    };
}

handler!(; a1: A1);
handler!(a1: A1; a2: A2);
handler!(a1: A1, a2: A2; a3: A3);
handler!(a1: A1, a2: A2, a3: A3; a4: A4);
handler!(a1: A1, a2: A2, a3: A3, a4: A4; a5: A5);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5; a6: A6);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6; a7: A7);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7; a8: A8);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8; a9: A9);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9; a10: A10);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10; a11: A11);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11; a12: A12);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12; a13: A13);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12, a13: A13; a14: A14);
handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11, a12: A12, a13: A13, a14: A14; a15: A15);
impl<F, Fut, M, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16>
    Handler<(M, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16)> for F
where
    F: FnOnce(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16) -> Fut
        + Clone
        + Send
        + Sync
        + 'static,
    Fut: Future<Output: IntoResponse> + Send,
    A1: FromRequestParts<()> + Send + 'static,
    A2: FromRequestParts<()> + Send + 'static,
    A3: FromRequestParts<()> + Send + 'static,
    A4: FromRequestParts<()> + Send + 'static,
    A5: FromRequestParts<()> + Send + 'static,
    A6: FromRequestParts<()> + Send + 'static,
    A7: FromRequestParts<()> + Send + 'static,
    A8: FromRequestParts<()> + Send + 'static,
    A9: FromRequestParts<()> + Send + 'static,
    A10: FromRequestParts<()> + Send + 'static,
    A11: FromRequestParts<()> + Send + 'static,
    A12: FromRequestParts<()> + Send + 'static,
    A13: FromRequestParts<()> + Send + 'static,
    A14: FromRequestParts<()> + Send + 'static,
    A15: FromRequestParts<()> + Send + 'static,
    A16: FromRequest<(), M> + Send + 'static,
    M: 'static,
{
    fn into_method_router(self, filter: MethodFilter) -> MethodRouter {
        axum::routing::on(
            filter,
            move |a1: A1,
                  a2: A2,
                  a3: A3,
                  a4: A4,
                  a5: A5,
                  a6: A6,
                  a7: A7,
                  a8: A8,
                  a9: A9,
                  a10: A10,
                  a11: A11,
                  a12: A12,
                  a13: A13,
                  a14: A14,
                  a15: A15,
                  a16: A16| async move {
                self(a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16)
                    .await
                    .into_response()
                    .into_http()
            },
        )
    }
}

#[doc(hidden)]
pub mod __debug {
    use axum::extract::{FromRequest, FromRequestParts};

    use crate::http::IntoResponse;

    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't come before a handler's last argument",
        label = "this argument",
        note = "only the last argument may read the request body; if `{Self}` reads it, move it to the end"
    )]
    pub trait Argument: FromRequestParts<()> {}

    impl<T: FromRequestParts<()>> Argument for T {}

    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a handler argument",
        label = "this argument",
        note = "a handler's arguments are extractors, such as `Inject<T>`, `Params<T>`, `Session`, `Valid<T>` or `Request`"
    )]
    pub trait LastArgument<M>: FromRequest<(), M> {}

    impl<T: FromRequest<(), M>, M> LastArgument<M> for T {}

    #[diagnostic::on_unimplemented(
        message = "a handler can't return `{Self}`",
        label = "this return type",
        note = "return a response, such as a `String`, `Json<T>`, `View`, `Redirect`, or `laravel::Result<T>` of one"
    )]
    pub trait Output: IntoResponse {}

    impl<T: IntoResponse> Output for T {}

    #[diagnostic::on_unimplemented(
        message = "this handler's future isn't `Send`",
        label = "called here",
        note = "the handler holds a value that isn't `Send`, such as an `Rc` or a `std::sync::MutexGuard`, across an `.await`; drop it before the `.await`"
    )]
    pub trait SendFuture: Future + Send {}

    impl<F: Future + Send> SendFuture for F {}

    pub const fn argument<T: Argument>() {}

    pub const fn last_argument<T: LastArgument<M>, M>() {}

    pub const fn output<T: Output>() {}

    pub fn send<F: SendFuture>(_future: F) {}

    pub fn value<T>() -> T {
        unreachable!("debug_handler checks are never run")
    }
}

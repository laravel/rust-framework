use std::any::{TypeId, type_name};
use std::panic::Location;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Inject;
use crate::Result;
use crate::context::Context;

/// An async function or closure whose arguments are services the container
/// injects when it's called.
///
/// Implemented for functions and reusable closures taking up to sixteen
/// `Inject<T>` arguments. Scheduled tasks and their hooks, and
/// [ticks](crate::task::Ticks), take callbacks.
///
/// ```
/// use laravel::container::Inject;
/// # pub struct Mailer;
///
/// async fn send_digest(mailer: Inject<Mailer>) -> laravel::Result<()> {
///     Ok(())
/// }
///
/// laravel::Application::configure().with_schedule(|schedule, _| {
///     schedule.call(send_digest).daily();
/// });
/// ```
pub trait Callback<Args>: Send + Sync + 'static {
    /// The callback's return value.
    type Output;

    /// Resolve services and invoke the callback in the current application context.
    fn call(&self) -> impl Future<Output = Result<Self::Output>> + Send;

    /// The services the callback injects, to check that they're registered before it runs.
    #[doc(hidden)]
    fn dependencies() -> Vec<Requirement>
    where
        Self: Sized;
}

/// Return values accepted by callbacks that run for their effect: `()` or `laravel::Result<()>`.
pub trait CallbackResult: sealed::Result {
    /// Normalize a callback's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}

impl CallbackResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl CallbackResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

/// A callback that runs for its effect, with its result normalized and its type erased.
pub(crate) type BoxedCall = Box<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Erase a callback, sharing it between the futures it creates.
pub(crate) fn boxed<H, Args>(callback: H) -> BoxedCall
where
    H: Callback<Args>,
    H::Output: CallbackResult,
{
    let callback = Arc::new(callback);
    Box::new(move || {
        let callback = Arc::clone(&callback);
        Box::pin(async move { callback.call().await?.into_result() })
    })
}

/// A callback as listings and logs name it: a function by its path, and a closure by
/// where it's registered, such as `Closure at: src/app.rs:12`.
pub(crate) fn describe<H>(location: &Location<'_>) -> String {
    match type_name::<H>() {
        name if name.ends_with("{{closure}}") => format!("Closure at: {}:{}", location.file(), location.line()),
        name => name.to_owned(),
    }
}

/// A service a callback injects: its type, and its name for error messages.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Requirement {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
}

#[doc(hidden)]
pub trait Dependency: sealed::Dependency + Sized + Send + 'static {
    fn resolve(callback: &'static str) -> impl Future<Output = Result<Self>> + Send;

    fn requirement() -> Requirement;
}

impl<T: ?Sized + Send + Sync + 'static> Dependency for Inject<T> {
    fn resolve(callback: &'static str) -> impl Future<Output = Result<Self>> + Send {
        let context = Context::expect("callback injection");

        async move {
            super::inject(context.services())
                .await
                .map_err(|error| error.for_boot(format!("Injecting callback `{callback}` failed")))
        }
    }

    fn requirement() -> Requirement {
        Requirement {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
        }
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
    pub trait Dependency {}
    impl<T: ?Sized + Send + Sync + 'static> Dependency for crate::container::Inject<T> {}
}

macro_rules! callback {
    ($($arg:ident),*) => {
        impl<H, F, R, $($arg,)*> Callback<($($arg,)*)> for H
        where
            H: Fn($($arg),*) -> F + Send + Sync + 'static,
            F: Future<Output = R> + Send,
            R: Send,
            $($arg: Dependency,)*
        {
            type Output = R;

            async fn call(&self) -> Result<R> {
                Ok(self($($arg::resolve(type_name::<H>()).await?),*).await)
            }

            fn dependencies() -> Vec<Requirement> {
                vec![$($arg::requirement()),*]
            }
        }
    };
}

callback!();
callback!(A1);
callback!(A1, A2);
callback!(A1, A2, A3);
callback!(A1, A2, A3, A4);
callback!(A1, A2, A3, A4, A5);
callback!(A1, A2, A3, A4, A5, A6);
callback!(A1, A2, A3, A4, A5, A6, A7);
callback!(A1, A2, A3, A4, A5, A6, A7, A8);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16);

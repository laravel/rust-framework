use std::any::type_name;
use std::sync::Arc;

use super::{Call, Filter};
use crate::Result;
use crate::container::{self, Inject};
use crate::context::Context;

/// An async scheduled callback or predicate with optional injected services.
///
/// Implemented for functions and reusable closures taking up to sixteen
/// `Inject<T>` arguments. Use with [`Schedule::call`](super::Schedule::call),
/// [`Task::when`](super::Task::when), and task hooks.
pub trait Callback<Args>: Send + Sync + 'static {
    /// The callback's return value.
    type Output;

    /// Resolve services and invoke the callback in the current application context.
    fn call(&self) -> impl Future<Output = Result<Self::Output>> + Send;
}

/// Return values accepted by scheduled tasks and before hooks.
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

/// Return values accepted by scheduled task predicates.
pub trait FilterResult: sealed::Filter {
    /// Normalize a predicate's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<bool>;
}

impl FilterResult for bool {
    fn into_result(self) -> Result<bool> {
        Ok(self)
    }
}

impl FilterResult for Result<bool> {
    fn into_result(self) -> Result<bool> {
        self
    }
}

/// Erase a task or before-hook callback, sharing it between the futures it creates.
pub(super) fn boxed_call<H, Args>(callback: H) -> Call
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

/// Erase a `when` or `skip` predicate, sharing it between the futures it creates.
pub(super) fn boxed_filter<H, Args>(filter: H) -> Filter
where
    H: Callback<Args>,
    H::Output: FilterResult,
{
    let filter = Arc::new(filter);
    Box::new(move || {
        let filter = Arc::clone(&filter);
        Box::pin(async move { filter.call().await?.into_result() })
    })
}

#[doc(hidden)]
pub trait Dependency: sealed::Dependency + Sized + Send + 'static {
    fn resolve(callback: &'static str) -> impl Future<Output = Result<Self>> + Send;
}

impl<T: ?Sized + Send + Sync + 'static> Dependency for Inject<T> {
    fn resolve(callback: &'static str) -> impl Future<Output = Result<Self>> + Send {
        let context = Context::expect("scheduled callback injection");

        async move {
            container::inject(context.services())
                .await
                .map_err(|error| error.for_boot(format!("Injecting scheduled callback `{callback}` failed")))
        }
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
    pub trait Filter {}
    impl Filter for bool {}
    impl Filter for crate::Result<bool> {}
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

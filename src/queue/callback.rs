use std::any::type_name;
use std::collections::HashMap;
use std::future::Future;
use std::sync::LazyLock;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Batch;
use crate::context::Context;
use crate::{Error, Result};

/// A type a batch or chain calls once it reaches a point, rather than queueing: a serializable
/// struct with `then`, `catch` or `finally` methods.
///
/// Implement it with [`#[callback]`](macro@super::callback) on the struct's `impl`. The struct's
/// fields are stored with the batch or chain until the callback runs, so they must be
/// `Serialize` and `Deserialize`.
pub trait Callback: Serialize + DeserializeOwned + Send + 'static {
    /// The name the batch or chain stores the callback under, and finds it by.
    const NAME: &'static str;
}

/// A callback with a `then` method, which a batch calls once every job has succeeded.
pub trait Then: Callback {
    #[doc(hidden)]
    fn then(self, batch: &Batch) -> impl Future<Output = Result<()>> + Send;
}

/// A callback with a `catch` method, which a batch calls when its first job fails for good.
pub trait Catch: Callback {
    #[doc(hidden)]
    fn catch(self, batch: Option<&Batch>, error: &Error) -> impl Future<Output = Result<()>> + Send;
}

/// A `catch` callback that doesn't take a `&Batch`, so a chain can call it too.
pub trait ChainCatch: Catch {}

/// A callback with a `finally` method, which a batch calls once every job has run.
pub trait Finally: Callback {
    #[doc(hidden)]
    fn finally(self, batch: &Batch) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct EncodedCallback {
    pub(crate) callback: String,
    pub(crate) data: Value,
}

impl EncodedCallback {
    pub(crate) fn new<C: Callback>(callback: C) -> Result<Self> {
        let data = serde_json::to_value(callback)
            .map_err(|error| Error::msg(500, format!("the callback `{}` couldn't be encoded: {error}", C::NAME)))?;

        Ok(Self {
            callback: C::NAME.to_owned(),
            data,
        })
    }

    pub(crate) async fn call(&self, point: Point<'_>, context: &Context) {
        let called = match registry().get(self.callback.as_str()) {
            Some(registration) => registration.call(self.data.clone(), point),
            None => Err(Error::msg(
                500,
                format!(
                    "no callback named `{}` is registered: was it renamed, or removed, after it was dispatched?",
                    self.callback
                ),
            )),
        };
        let result = match called {
            Ok(future) => super::catch(future).await,
            Err(error) => Err(error),
        };

        if let Err(error) = result {
            context.report(error);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Point<'a> {
    Then(&'a Batch),
    Catch(Option<&'a Batch>, &'a Error),
    Finally(&'a Batch),
}

type OnBatch = for<'a> fn(Value, &'a Batch) -> Result<BoxFuture<'a, Result<()>>>;
type OnCatch = for<'a> fn(Value, Option<&'a Batch>, &'a Error) -> Result<BoxFuture<'a, Result<()>>>;

/// A callback type a batch or chain can call by name, registered by [`#[callback]`](macro@super::callback).
#[doc(hidden)]
#[derive(Debug)]
pub struct __CallbackRegistration {
    name: &'static str,
    type_name: fn() -> &'static str,
    then: Option<OnBatch>,
    catch: Option<OnCatch>,
    finally: Option<OnBatch>,
}

impl __CallbackRegistration {
    #[must_use]
    pub const fn new<C: Callback>() -> Self {
        Self {
            name: C::NAME,
            type_name: type_name::<C>,
            then: None,
            catch: None,
            finally: None,
        }
    }

    #[must_use]
    pub const fn then<C: Then>(mut self) -> Self {
        self.then = Some(then::<C>);
        self
    }

    #[must_use]
    pub const fn catch<C: Catch>(mut self) -> Self {
        self.catch = Some(catch::<C>);
        self
    }

    #[must_use]
    pub const fn finally<C: Finally>(mut self) -> Self {
        self.finally = Some(finally::<C>);
        self
    }

    fn call<'a>(&self, data: Value, point: Point<'a>) -> Result<BoxFuture<'a, Result<()>>> {
        let (method, called) = match point {
            Point::Then(batch) => ("then", self.then.map(|then| then(data, batch))),
            Point::Catch(batch, error) => ("catch", self.catch.map(|catch| catch(data, batch, error))),
            Point::Finally(batch) => ("finally", self.finally.map(|finally| finally(data, batch))),
        };

        called.unwrap_or_else(|| {
            Err(Error::msg(
                500,
                format!("the callback `{}` has no `{method}` method", self.name),
            ))
        })
    }
}

inventory::collect!(__CallbackRegistration);

fn then<C: Then>(data: Value, batch: &Batch) -> Result<BoxFuture<'_, Result<()>>> {
    let callback = decode::<C>(data)?;

    Ok(Box::pin(callback.then(batch)))
}

fn catch<'a, C: Catch>(data: Value, batch: Option<&'a Batch>, error: &'a Error) -> Result<BoxFuture<'a, Result<()>>> {
    let callback = decode::<C>(data)?;

    Ok(Box::pin(callback.catch(batch, error)))
}

fn finally<C: Finally>(data: Value, batch: &Batch) -> Result<BoxFuture<'_, Result<()>>> {
    let callback = decode::<C>(data)?;

    Ok(Box::pin(callback.finally(batch)))
}

fn decode<C: Callback>(data: Value) -> Result<C> {
    serde_json::from_value(data)
        .map_err(|error| Error::msg(500, format!("the callback `{}` couldn't be decoded: {error}", C::NAME)))
}

fn registry() -> &'static HashMap<&'static str, &'static __CallbackRegistration> {
    static REGISTRY: LazyLock<HashMap<&'static str, &'static __CallbackRegistration>> = LazyLock::new(|| {
        inventory::iter::<__CallbackRegistration>
            .into_iter()
            .map(|registration| (registration.name, registration))
            .collect()
    });

    &REGISTRY
}

pub(crate) fn check_names() -> Result<(), String> {
    super::job::duplicate_names(
        "callbacks",
        "#[callback(name = \"..\")]",
        inventory::iter::<__CallbackRegistration>
            .into_iter()
            .map(|registration| (registration.name, (registration.type_name)())),
    )
}

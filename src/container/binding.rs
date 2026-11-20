//! A registered service: its type, who registered it, and how it's built.

use std::any::TypeId;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::{Container, Lazy};
use crate::error::Result;
use crate::type_map::Erased;

pub(super) type Factory = Arc<dyn Fn(Container) -> BoxFuture<'static, Result<Erased>> + Send + Sync>;

pub(super) enum Kind {
    Instance(Erased),
    Singleton(Factory, Lazy<Erased>),
    Transient(Factory),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Lifetime {
    Singleton,
    Transient,
}

pub(crate) struct Binding {
    pub(super) type_id: TypeId,
    pub(super) name: &'static str,
    /// The provider that registered it, or `None` for the application.
    pub(super) provider: Option<&'static str>,
    pub(super) kind: Kind,
}

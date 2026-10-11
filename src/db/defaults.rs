use std::sync::Arc;

use super::diagnostics::Diagnostics;

#[derive(Clone, Default)]
pub(crate) struct Defaults(Vec<(Arc<Diagnostics>, String)>);

tokio::task_local! {
    static CURRENT: Defaults;
}

pub(crate) fn current() -> Defaults {
    CURRENT.try_with(Clone::clone).unwrap_or_default()
}

pub(super) fn name(manager: &Arc<Diagnostics>) -> Option<String> {
    CURRENT
        .try_with(|defaults| {
            defaults
                .0
                .iter()
                .find(|(id, _)| Arc::ptr_eq(id, manager))
                .map(|(_, name)| name.clone())
        })
        .ok()
        .flatten()
}

pub(super) async fn using<F: Future>(manager: Arc<Diagnostics>, name: String, future: F) -> F::Output {
    let mut defaults = current();
    defaults.0.retain(|(id, _)| !Arc::ptr_eq(id, &manager));
    defaults.0.push((manager, name));
    scope(defaults, future).await
}

pub(crate) fn scope<F: Future>(defaults: Defaults, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(defaults, future)
}

pub(crate) fn sync_scope<T>(defaults: Defaults, function: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(defaults, function)
}

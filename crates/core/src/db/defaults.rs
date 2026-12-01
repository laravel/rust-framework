use std::sync::Arc;

/// The default connection each database manager uses in this scope, by manager ID. Every context clones
/// it, so it's shared rather than copied.
#[derive(Debug, Clone, Default)]
pub struct Defaults(Arc<[(u64, String)]>);

tokio::task_local! {
    static CURRENT: Defaults;
}

pub fn current() -> Defaults {
    CURRENT.try_with(Clone::clone).unwrap_or_default()
}

pub fn name(manager: u64) -> Option<String> {
    CURRENT
        .try_with(|defaults| {
            defaults
                .0
                .iter()
                .find(|(id, _)| *id == manager)
                .map(|(_, name)| name.clone())
        })
        .ok()
        .flatten()
}

pub async fn using<F: Future>(manager: u64, name: String, future: F) -> F::Output {
    let defaults = current()
        .0
        .iter()
        .filter(|(id, _)| *id != manager)
        .cloned()
        .chain([(manager, name)])
        .collect();
    scope(Defaults(defaults), future).await
}

pub fn scope<F: Future>(defaults: Defaults, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(defaults, future)
}

pub fn sync_scope<T>(defaults: Defaults, function: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(defaults, function)
}

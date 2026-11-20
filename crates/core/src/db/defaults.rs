#[derive(Debug, Clone, Default)]
pub struct Defaults(Vec<(u64, String)>);

tokio::task_local! {
    static CURRENT: Defaults;
}

pub fn current() -> Defaults {
    CURRENT.try_with(Clone::clone).unwrap_or_default()
}

#[doc(hidden)]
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

#[doc(hidden)]
pub async fn using<F: Future>(manager: u64, name: String, future: F) -> F::Output {
    let mut defaults = current();
    defaults.0.retain(|(id, _)| *id != manager);
    defaults.0.push((manager, name));
    scope(defaults, future).await
}

pub fn scope<F: Future>(defaults: Defaults, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(defaults, future)
}

pub fn sync_scope<T>(defaults: Defaults, function: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(defaults, function)
}

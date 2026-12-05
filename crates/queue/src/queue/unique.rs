use std::time::Duration;

use super::job::__Registration;
use super::payload::Payload;
use crate::Error;

pub(super) async fn acquire(payload: &mut Payload) -> crate::Result<bool> {
    let unique_for = __Registration::find(&payload.job)
        .map(|registered| registered.options())
        .unwrap_or_default()
        .unique_for;
    let (Some(id), Some(unique_for), None) = (payload.unique_id.as_deref(), unique_for, payload.batch) else {
        return Ok(true);
    };
    let lock = crate::cache::lock(&key(&payload.job, id), Duration::from(unique_for))?;
    if !lock.acquire().await? {
        return Ok(false);
    }
    payload.unique_owner = Some(lock.owner().to_owned());

    Ok(true)
}

pub(super) async fn release(payload: &Payload) {
    let (Some(id), Some(owner)) = (payload.unique_id.as_deref(), payload.unique_owner.as_deref()) else {
        return;
    };
    let released = async {
        crate::cache::restore_lock(&key(&payload.job, id), owner)?
            .release()
            .await
    };

    if let Err(error) = released.await {
        cache_failed(&error);
    }
}

fn key(job: &str, id: &str) -> String {
    format!("laravel:unique:{job}:{id}")
}

fn cache_failed(error: &Error) {
    crate::foundation::telemetry::logging(
        error,
        || tracing::warn!(target: "laravel::queue", %error, "A unique job's key couldn't be released in the cache"),
    );
}

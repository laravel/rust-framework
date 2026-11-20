//! The job tail that email, text messages, and notification channel messages share when queued:
//! where the job goes, how often it retries, and which errors end it.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use super::{Attempt, Job, JobOptions};
use crate::time::Moment;
use crate::{Error, Result};

/// Where a delivery job goes and how long it waits, as `on_connection`, `on_queue`, and `delay`
/// set them. A sender's own defaults, such as `MAIL_QUEUE`, fill in what they leave out.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct Placement {
    #[doc(hidden)]
    pub connection: Option<String>,
    #[doc(hidden)]
    pub queue: Option<String>,
    #[doc(hidden)]
    pub delay: Option<Moment>,
}

impl Placement {
    /// The connection and queue: these, then the given defaults, then the queue's own defaults.
    #[doc(hidden)]
    pub fn resolve(
        &self,
        services: &crate::container::Services,
        connection: Option<&str>,
        queue: Option<&str>,
    ) -> Result<(String, String)> {
        super::QueueManager::of(services).route(
            self.connection.as_deref().or(connection),
            self.queue.as_deref().or(queue),
        )
    }
}

/// A delivery job's options: three tries, 10 seconds and then a minute apart.
#[doc(hidden)]
pub fn options() -> JobOptions {
    JobOptions::new()
        .tries(3)
        .backoff([Duration::from_secs(10), Duration::from_secs(60)])
}

/// End a delivery attempt. An error that [`refused`] picks out fails the job for good, and any
/// other error retries it.
#[doc(hidden)]
pub fn settle<T>(attempt: &Attempt, delivered: Result<T>) -> Result<()> {
    match delivered {
        Ok(_) => Ok(()),
        Err(error) if refused(&error) => {
            attempt.fail(error);
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Whether a provider refused the message in a way that retrying can't change: a [`Refused`], or
/// a 4xx response other than a timeout, a conflict, or a rate limit.
pub(crate) fn refused(error: &Error) -> bool {
    error.chain().any(|source| {
        source.is::<Refused>()
            || source
                .downcast_ref::<crate::http::client::Error>()
                .is_some_and(crate::http::client::Error::is_permanent)
    })
}

/// A message that sending again can't deliver, without an HTTP error that says so, such as an
/// email over the size limit or Slack's `channel_not_found`. A queued delivery fails without
/// another attempt.
#[derive(Debug)]
#[doc(hidden)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Push a delivery job to `connection` and `queue`, after `delay`, shown as what it delivers.
#[doc(hidden)]
pub async fn dispatch<J: Job>(
    job: J,
    display_name: Option<&str>,
    connection: String,
    queue: String,
    delay: Option<Moment>,
) -> Result<()> {
    let mut dispatch = super::dispatch(job).on_connection(connection).on_queue(queue);
    if let Some(name) = display_name {
        dispatch = dispatch.display_name(name);
    }
    if let Some(delay) = delay {
        dispatch = dispatch.delay(delay);
    }

    dispatch.await.map(drop)
}

/// Record a faked delivery when a real one would reach the queue: once the active transaction
/// commits.
#[doc(hidden)]
pub async fn record<F, Fut>(record: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    #[cfg(feature = "database")]
    return crate::db::after_commit(record).await;
    #[cfg(not(feature = "database"))]
    return record().await;
}

#[cfg(test)]
mod tests {
    use super::refused;
    use crate::http::client;

    #[tokio::test]
    async fn only_permanent_provider_rejections_skip_retries() {
        crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .create()
            .scope(async || {
                for (status, permanent) in [
                    (400, true),
                    (404, true),
                    (422, true),
                    (409, false),
                    (429, false),
                    (503, false),
                ] {
                    let _http = client::fake().with("hooks.example.com/*", client::response().status(status));

                    let error = client::post("https://hooks.example.com/1")
                        .ensure_successful()
                        .await
                        .unwrap_err();

                    assert_eq!(refused(&error.into()), permanent, "HTTP {status}");
                }
            })
            .await;
    }
}

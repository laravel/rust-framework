//! Observations of application infrastructure.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;

use crate::context::Context;

/// A message observed by the application's installed logger.
///
/// Listeners run in the background; their errors cannot fail the logging caller. Messages produced
/// by a listener, its injected services, or its framework-spawned tasks are still logged but do not
/// recursively dispatch this event. Notifications require an application context and Tokio runtime,
/// and are dropped during shutdown or when 256 notifications are already outstanding. Delivery
/// order between messages is not guaranteed. This observes logging, not persistence by a log sink.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MessageLogged {
    /// The message's severity.
    pub level: Level,
    /// The tracing target, usually the module that logged the message.
    pub target: String,
    /// The formatted message, or an empty string for a fields-only log entry.
    pub message: String,
    /// Structured fields attached to the log entry, excluding its message.
    pub fields: Map<String, Value>,
    /// Public context values captured when the message was logged. Hidden values are excluded.
    pub context: Map<String, Value>,
}

pub(super) struct LogEvents {
    outstanding: Arc<Semaphore>,
}

impl Default for LogEvents {
    fn default() -> Self {
        Self {
            outstanding: Arc::new(Semaphore::new(256)),
        }
    }
}

impl<S: Subscriber> Layer<S> for LogEvents {
    fn on_event(&self, event: &Event<'_>, _subscriber: tracing_subscriber::layer::Context<'_, S>) {
        let Some(context) = Context::current().filter(|context| !context.log_events_suppressed()) else {
            return;
        };
        if !crate::event::observed::<MessageLogged>() {
            return;
        }
        let Ok(permit) = self.outstanding.clone().try_acquire_owned() else {
            return;
        };

        let mut fields = Fields::default();
        event.record(&mut fields);
        let message = fields
            .0
            .remove("message")
            .and_then(|value| value.as_str().map(str::to_owned));
        let notification = MessageLogged {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            message: message.unwrap_or_default(),
            fields: fields.0,
            context: context.values().logged.clone(),
        };

        let notification = crate::event::Event::capture(notification, &context);
        // Keep suppression active through listener resolution, execution, and failure reporting...
        context.without_log_events().sync_scope(|| {
            let context = Context::expect("log event dispatch");
            let _ = crate::task::background(async move {
                let _permit = permit;
                crate::event::notify_captured(notification, &context).await;
                Ok(())
            });
        });
    }
}

#[derive(Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), Value::String(format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), Value::String(value.to_owned()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), Value::Bool(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().to_owned(), value.into());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::Application;
    use crate::config::Env;
    use crate::event;

    #[tokio::test]
    async fn log_listeners_do_not_observe_their_own_logs_or_failure_reports() {
        struct Noisy;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Application::configure()
            .replace_env(Env::default())
            .with_services(|services| {
                services.singleton(|_| async {
                    tracing::warn!("factory log");
                    Ok(Noisy)
                });
            })
            .with_events({
                let seen = seen.clone();
                move |events, _| {
                    let continued = Arc::clone(&seen);
                    events.listen(
                        move |event: event::Event<MessageLogged>, _: crate::container::Inject<Noisy>| {
                            let seen = seen.clone();
                            async move {
                                seen.lock().unwrap().push(event.message.clone());
                                tracing::warn!("listener log");
                                crate::task::spawn(async {
                                    tracing::warn!("descendant log");
                                })
                                .await
                                .unwrap();
                                assert_ne!(event.message, "first", "listener panic");
                                Err::<(), _>(crate::Error::msg(500, "listener failure"))
                            }
                        },
                    );
                    events.listen(move |event: event::Event<MessageLogged>| {
                        let continued = Arc::clone(&continued);
                        async move {
                            continued.lock().unwrap().push(format!("continued:{}", event.message));
                            tracing::warn!("later listener log");
                        }
                    });
                }
            })
            .create();
        let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(LogEvents::default()));

        app.scope(async {
            tracing::info!("first");
            tracing::warn!("independent");
            tokio::time::timeout(Duration::from_secs(2), app.shared.shutdown.background_finished())
                .await
                .unwrap();
        })
        .await;

        let mut seen = seen.lock().unwrap().clone();
        seen.sort();
        assert_eq!(
            seen,
            ["continued:first", "continued:independent", "first", "independent"]
        );
    }

    #[tokio::test]
    async fn log_backlog_is_bounded_and_admits_new_notifications_after_draining() {
        let app = Application::configure().replace_env(Env::default()).create();
        let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(LogEvents::default()));

        app.scope(async {
            let events = event::fake();
            for index in 0..300 {
                tracing::warn!(index, "busy");
            }
            tokio::time::timeout(Duration::from_secs(2), app.shared.shutdown.background_finished())
                .await
                .unwrap();
            events.assert_dispatched_times::<MessageLogged>(256);
            tracing::warn!("available again");
            tokio::time::timeout(Duration::from_secs(2), app.shared.shutdown.background_finished())
                .await
                .unwrap();
            events.assert_dispatched_times::<MessageLogged>(257);
            events.assert_dispatched_where::<MessageLogged>(|event| event.message == "available again");
        })
        .await;
    }
}
